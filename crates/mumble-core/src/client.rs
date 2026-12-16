//! A connection to one Mumble server.
//!
//! [`Client::connect`] performs the TLS handshake and authentication and
//! returns once the server has finished sending its state (`ServerSync`).
//! After that, a background task keeps the connection alive. It reports
//! changes as [`Event`]s and takes commands through the [`Client`] handle.
//!
//! Voice uses UDP once the server answers a UDP ping. While UDP does not work,
//! voice is tunnelled through TCP. UDP pings keep running, so voice moves back
//! to UDP when it recovers. Voice also moves to TCP at once when the server's
//! Ping reports that none of our UDP arrived (as the desktop client does), and
//! stays there until the server reports UDP arriving again.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::Version;
use crate::cert::{Identity, PeerCertificate, PinningVerifier};
use crate::control::{ControlMessage, FrameError, read_message, write_message};
use crate::crypt::{CryptState, CryptStats};
use crate::proto::mumble as pb;
use crate::state::{Channel, ServerState, User};
use crate::voice::{self, Format, IncomingAudio, OutgoingAudio, Packet};

pub const DEFAULT_PORT: u16 = 64738;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SYNC_TIMEOUT: Duration = Duration::from_secs(20);
const PING_INTERVAL: Duration = Duration::from_secs(5);
/// UDP counts as down when no ping reply arrived for this long.
const UDP_TIMEOUT: Duration = Duration::from_secs(12);
/// How long decryption may fail before asking the server to resync IVs.
const RESYNC_AFTER: Duration = Duration::from_secs(5);
/// Unanswered TCP pings before the connection counts as dead (desktop
/// default). Mobile networks often drop a socket without closing it, so
/// without this the app would sit "connected" to nothing.
const MAX_IN_FLIGHT_TCP_PINGS: u32 = 4;
/// DSCP/ToS for voice, as in the desktop client: 0xe0 (CS7), falling back
/// to 0x80 (CS4) where the OS refuses the first.
const UDP_TOS: [u32; 2] = [0xe0, 0x80];
/// ToS for the control connection: 0xa0 (CS5), falling back to 0x60 (CS3).
const TCP_TOS: [u32; 2] = [0xa0, 0x60];

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    /// Access tokens for ACL groups.
    pub tokens: Vec<String>,
    /// Client certificate. Without one, the user cannot register.
    pub identity: Option<Identity>,
    /// SHA-256 fingerprints of server certificates the user chose to trust.
    pub trusted_certificates: Vec<String>,
    /// Set false to always tunnel voice over TCP.
    pub enable_udp: bool,
    pub release: String,
    pub os: String,
    pub os_version: String,
    /// How often to ping the server (desktop default: 5 s). The connection
    /// counts as lost after 4 pings without a reply.
    pub ping_interval: Duration,
}

impl ConnectOptions {
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: DEFAULT_PORT,
            username: username.into(),
            password: None,
            tokens: Vec::new(),
            identity: None,
            trusted_certificates: Vec::new(),
            enable_udp: true,
            release: concat!("TheaterTalk ", env!("CARGO_PKG_VERSION")).into(),
            os: std::env::consts::OS.into(),
            os_version: String::new(),
            ping_interval: PING_INTERVAL,
        }
    }
}

/// Why the server refused the login (`Reject.RejectType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectKind {
    None,
    WrongVersion,
    InvalidUsername,
    WrongUserPassword,
    WrongServerPassword,
    UsernameInUse,
    ServerFull,
    NoCertificate,
    AuthenticatorFail,
    NoNewConnections,
    Other(i32),
}

impl From<i32> for RejectKind {
    fn from(v: i32) -> Self {
        use RejectKind::*;
        match v {
            0 => None,
            1 => WrongVersion,
            2 => InvalidUsername,
            3 => WrongUserPassword,
            4 => WrongServerPassword,
            5 => UsernameInUse,
            6 => ServerFull,
            7 => NoCertificate,
            8 => AuthenticatorFail,
            9 => NoNewConnections,
            n => Other(n),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not resolve or reach {0}")]
    Unreachable(String),
    #[error("timed out")]
    Timeout,
    #[error("the server's certificate is not trusted (SHA-256 {}): {reason}", .certificate.sha256)]
    UntrustedCertificate { certificate: PeerCertificate, reason: String },
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("the server rejected the connection ({kind:?}): {reason}")]
    Rejected { kind: RejectKind, reason: String },
    #[error("connection error: {0}")]
    Frame(#[from] FrameError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("the connection is closed")]
    Closed,
}

/// Which transport carries voice right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceTransport {
    Udp,
    TcpTunnel,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DisconnectReason {
    /// [`Client::disconnect`] was called.
    Requested,
    /// Kicked or banned (`ban`), by `actor` if known.
    Removed { actor: Option<u32>, reason: String, ban: bool },
    Rejected { kind: RejectKind, reason: String },
    ConnectionLost(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    ChannelChanged(Channel),
    ChannelRemoved(u32),
    UserChanged(User),
    /// Another user left. If it was this client, a `Disconnected` follows.
    UserRemoved { session: u32, actor: Option<u32>, reason: String, ban: bool },
    TextMessage { actor: Option<u32>, sessions: Vec<u32>, channels: Vec<u32>, trees: Vec<u32>, message: String },
    PermissionDenied { kind: i32, reason: String },
    /// This client's permissions in `channel` changed, or (`flushed`) all
    /// cached permissions were dropped. Read them from the state.
    PermissionsChanged { channel: Option<u32>, flushed: bool },
    /// `ServerConfig` arrived after login (limits, recording policy, ...).
    ServerConfigChanged,
    /// The admin suggests client settings; show them if unmet.
    SuggestConfig { version: Option<Version>, positional: Option<bool>, push_to_talk: Option<bool> },
    /// Reply to [`Client::request_user_stats`].
    UserStats(Box<pb::UserStats>),
    Audio(IncomingAudio),
    VoiceTransport(VoiceTransport),
    Disconnected(DisconnectReason),
}

/// Round-trip times and packet statistics.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// Latest round-trip times.
    pub tcp_ping_ms: Option<f32>,
    pub udp_ping_ms: Option<f32>,
    /// Mean and variance over the connection, as reported to the server.
    pub tcp_ping: RunningStats,
    pub udp_ping: RunningStats,
    /// UDP packets this client received from the server.
    pub crypt: CryptStats,
    /// UDP packets the server received from this client, from its pings.
    pub remote_crypt: CryptStats,
    pub udp_packets: u32,
    pub tcp_packets: u32,
}

/// Running mean and variance (Welford's algorithm), like the desktop
/// client's ping accumulators.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RunningStats {
    pub count: u32,
    pub mean: f64,
    m2: f64,
}

impl RunningStats {
    pub fn add(&mut self, x: f64) {
        self.count += 1;
        let d = x - self.mean;
        self.mean += d / self.count as f64;
        self.m2 += d * (x - self.mean);
    }

    /// Population variance, matching boost's `variance` accumulator.
    pub fn variance(&self) -> f64 {
        if self.count == 0 { 0.0 } else { self.m2 / self.count as f64 }
    }

    fn mean_opt(&self) -> Option<f32> {
        (self.count > 0).then_some(self.mean as f32)
    }

    fn variance_opt(&self) -> Option<f32> {
        (self.count > 0).then_some(self.variance() as f32)
    }
}

/// Owned audio frame to send; see [`OutgoingAudio`].
#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub target: u8,
    pub frame_number: u64,
    pub opus: Vec<u8>,
    pub is_terminator: bool,
    pub position: Option<[f32; 3]>,
}

enum Command {
    // Boxed: audio frames are the hot path and should not pay for the size of
    // the largest control message.
    Send(Box<ControlMessage>),
    Audio(AudioFrame),
    Disconnect,
}

/// Handle to a live connection. Cheap to clone; all clones control the same
/// connection.
#[derive(Clone)]
pub struct Client {
    cmd: mpsc::UnboundedSender<Command>,
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<ServerState>,
    stats: Mutex<Stats>,
    peer_certificate: Option<PeerCertificate>,
}

type TlsRead = ReadHalf<TlsStream<TcpStream>>;
type TlsWrite = WriteHalf<TlsStream<TcpStream>>;

impl Client {
    /// Connects, authenticates and waits for the server state.
    pub async fn connect(opts: ConnectOptions) -> Result<(Client, mpsc::UnboundedReceiver<Event>), Error> {
        let started = Instant::now();
        let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect((opts.host.as_str(), opts.port)))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| Error::Unreachable(format!("{}:{} ({e})", opts.host, opts.port)))?;
        tcp.set_nodelay(true)?;
        let server_addr = tcp.peer_addr()?;
        set_tos(socket2::SockRef::from(&tcp), server_addr, TCP_TOS, "TCP");

        let provider = crate::cert::crypto_provider();
        let verifier = Arc::new(PinningVerifier::new(&provider, &opts.trusted_certificates).map_err(tls_err)?);
        let seen = verifier.seen.clone();
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(tls_err)?
            .dangerous()
            .with_custom_certificate_verifier(verifier);
        let config = match &opts.identity {
            Some(id) => {
                let (chain, key) = id.rustls_parts();
                builder.with_client_auth_cert(chain, key).map_err(tls_err)?
            }
            None => builder.with_no_client_auth(),
        };
        let server_name = rustls::pki_types::ServerName::try_from(opts.host.clone())
            .map_err(|_| Error::Unreachable(format!("invalid host name {}", opts.host)))?;

        let tls = match timeout(CONNECT_TIMEOUT, TlsConnector::from(Arc::new(config)).connect(server_name, tcp)).await {
            Err(_) => return Err(Error::Timeout),
            Ok(Ok(tls)) => tls,
            Ok(Err(e)) => {
                let rustls_err = e.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>());
                if let (Some(rustls::Error::InvalidCertificate(reason)), Some(certificate)) =
                    (rustls_err, seen.lock().unwrap().clone())
                {
                    return Err(Error::UntrustedCertificate { certificate, reason: format!("{reason:?}") });
                }
                return Err(Error::Tls(e.to_string()));
            }
        };
        let peer_certificate = seen.lock().unwrap().clone();
        let (mut rd, mut wr) = tokio::io::split(tls);

        let v = Version::CLIENT;
        write_message(
            &mut wr,
            &pb::Version {
                version_v1: Some(v.to_v1()),
                version_v2: Some(v.to_v2()),
                release: Some(opts.release.clone()),
                os: Some(opts.os.clone()),
                os_version: Some(opts.os_version.clone()),
            }
            .into(),
        )
        .await?;
        write_message(
            &mut wr,
            &pb::Authenticate {
                username: Some(opts.username.clone()),
                password: opts.password.clone(),
                tokens: opts.tokens.clone(),
                celt_versions: Vec::new(),
                opus: Some(true),
                client_type: Some(0),
            }
            .into(),
        )
        .await?;

        // Read until ServerSync; everything before it is the initial state.
        let mut state = ServerState::default();
        let mut crypt = CryptState::new();
        let sync = timeout(SYNC_TIMEOUT, async {
            loop {
                match read_message(&mut rd).await? {
                    ControlMessage::ServerSync(m) => {
                        state.own_session = m.session;
                        state.welcome_text = m.welcome_text.unwrap_or_default();
                        state.max_bandwidth = m.max_bandwidth;
                        state.synced = true;
                        return Ok::<_, Error>(());
                    }
                    ControlMessage::Reject(m) => {
                        return Err(Error::Rejected {
                            kind: m.r#type.unwrap_or(0).into(),
                            reason: m.reason.unwrap_or_default(),
                        });
                    }
                    other => apply_initial(&mut state, &mut crypt, other),
                }
            }
        });
        sync.await.map_err(|_| Error::Timeout)??;
        tracing::info!(
            server = %state.server_version,
            session = ?state.own_session,
            channels = state.channels.len(),
            users = state.users.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "connected"
        );

        let udp = if opts.enable_udp { bind_udp(server_addr).await } else { None };
        let format = if state.server_version.uses_protobuf_udp() { Format::Protobuf } else { Format::Legacy };

        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            stats: Mutex::new(Stats::default()),
            peer_certificate,
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let conn = Connection {
            shared: shared.clone(),
            events: event_tx,
            crypt,
            udp,
            format,
            epoch: started,
            udp_last_pong: None,
            udp_since: None,
            server_drops_udp: false,
            transport: VoiceTransport::TcpTunnel,
            last_good_decrypt: Instant::now(),
            last_resync_request: None,
            in_flight_tcp_pings: 0,
            ping_interval: opts.ping_interval,
        };
        tokio::spawn(conn.run(rd, wr, cmd_rx));
        Ok((Client { cmd: cmd_tx, shared }, event_rx))
    }

    /// A copy of the current server state.
    pub fn state(&self) -> ServerState {
        self.shared.state.lock().unwrap().clone()
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats.lock().unwrap().clone()
    }

    /// The certificate the server presented, for display and pinning.
    pub fn peer_certificate(&self) -> Option<&PeerCertificate> {
        self.shared.peer_certificate.as_ref()
    }

    pub fn is_connected(&self) -> bool {
        !self.cmd.is_closed()
    }

    fn own_session(&self) -> Option<u32> {
        self.shared.state.lock().unwrap().own_session
    }

    /// Sends a raw control message.
    pub fn send(&self, msg: ControlMessage) -> Result<(), Error> {
        self.cmd.send(Command::Send(Box::new(msg))).map_err(|_| Error::Closed)
    }

    pub fn join_channel(&self, channel_id: u32) -> Result<(), Error> {
        self.send(
            pb::UserState { session: self.own_session(), channel_id: Some(channel_id), ..Default::default() }.into(),
        )
    }

    /// Sets self-mute. Like the desktop client, unmuting also undeafens.
    pub fn set_self_mute(&self, mute: bool) -> Result<(), Error> {
        let mut m = pb::UserState { session: self.own_session(), self_mute: Some(mute), ..Default::default() };
        if !mute {
            m.self_deaf = Some(false);
        }
        self.send(m.into())
    }

    /// Sets self-deafen. Deafening also mutes.
    pub fn set_self_deaf(&self, deaf: bool) -> Result<(), Error> {
        let mut m = pb::UserState { session: self.own_session(), self_deaf: Some(deaf), ..Default::default() };
        if deaf {
            m.self_mute = Some(true);
        }
        self.send(m.into())
    }

    pub fn send_text_to_channel(&self, channel_id: u32, message: impl Into<String>) -> Result<(), Error> {
        self.send(pb::TextMessage { channel_id: vec![channel_id], message: message.into(), ..Default::default() }.into())
    }

    pub fn send_text_to_user(&self, session: u32, message: impl Into<String>) -> Result<(), Error> {
        self.send(pb::TextMessage { session: vec![session], message: message.into(), ..Default::default() }.into())
    }

    /// Registers whisper/shout target `id` (1–30).
    pub fn set_voice_target(&self, id: u32, targets: Vec<pb::voice_target::Target>) -> Result<(), Error> {
        self.send(pb::VoiceTarget { id: Some(id), targets }.into())
    }

    /// Fetches the full comment of each user whose state has only a
    /// `comment_hash`. The answer arrives as a `UserChanged` event.
    pub fn request_user_comments(&self, sessions: Vec<u32>) -> Result<(), Error> {
        self.send(pb::RequestBlob { session_comment: sessions, ..Default::default() }.into())
    }

    /// Fetches users' avatars (`texture`).
    pub fn request_user_textures(&self, sessions: Vec<u32>) -> Result<(), Error> {
        self.send(pb::RequestBlob { session_texture: sessions, ..Default::default() }.into())
    }

    /// Fetches channel descriptions known only by hash.
    pub fn request_channel_descriptions(&self, channels: Vec<u32>) -> Result<(), Error> {
        self.send(pb::RequestBlob { channel_description: channels, ..Default::default() }.into())
    }

    /// Sets this user's comment (HTML allowed if the server allows it).
    pub fn set_comment(&self, comment: impl Into<String>) -> Result<(), Error> {
        self.send(pb::UserState { session: self.own_session(), comment: Some(comment.into()), ..Default::default() }.into())
    }

    /// Starts hearing `channels` without joining them (Mumble 1.4+ servers;
    /// needs the Listen permission).
    pub fn start_listening(&self, channels: Vec<u32>) -> Result<(), Error> {
        self.send(
            pb::UserState { session: self.own_session(), listening_channel_add: channels, ..Default::default() }.into(),
        )
    }

    pub fn stop_listening(&self, channels: Vec<u32>) -> Result<(), Error> {
        self.send(
            pb::UserState { session: self.own_session(), listening_channel_remove: channels, ..Default::default() }
                .into(),
        )
    }

    /// Sets how loud a listened channel plays (factor; 1.0 = unchanged). The
    /// server stores it and applies it to the audio it sends.
    pub fn set_listening_volume(&self, channel: u32, factor: f32) -> Result<(), Error> {
        self.send(
            pb::UserState {
                session: self.own_session(),
                listening_volume_adjustment: vec![pb::user_state::VolumeAdjustment {
                    listening_channel: Some(channel),
                    volume_adjustment: Some(factor),
                }],
                ..Default::default()
            }
            .into(),
        )
    }

    /// Asks for this client's permissions in `channel`. The answer updates
    /// [`Channel::permissions`] and emits `PermissionsChanged`.
    pub fn query_permissions(&self, channel: u32) -> Result<(), Error> {
        self.send(pb::PermissionQuery { channel_id: Some(channel), ..Default::default() }.into())
    }

    /// Asks for connection statistics of `session`; answered by
    /// [`Event::UserStats`].
    pub fn request_user_stats(&self, session: u32, stats_only: bool) -> Result<(), Error> {
        self.send(pb::UserStats { session: Some(session), stats_only: Some(stats_only), ..Default::default() }.into())
    }

    /// Replaces the access tokens (passwords for ACL groups) for this
    /// connection, like the desktop client's token editor.
    pub fn set_access_tokens(&self, tokens: Vec<String>) -> Result<(), Error> {
        self.send(pb::Authenticate { tokens, ..Default::default() }.into())
    }

    /// Queues one encoded Opus frame for sending.
    pub fn send_audio(&self, frame: AudioFrame) -> Result<(), Error> {
        self.cmd.send(Command::Audio(frame)).map_err(|_| Error::Closed)
    }

    pub fn disconnect(&self) {
        let _ = self.cmd.send(Command::Disconnect);
    }
}

fn tls_err(e: rustls::Error) -> Error {
    Error::Tls(e.to_string())
}

async fn bind_udp(server: SocketAddr) -> Option<UdpSocket> {
    let local: SocketAddr = if server.is_ipv4() { "0.0.0.0:0".parse().unwrap() } else { "[::]:0".parse().unwrap() };
    let sock = match UdpSocket::bind(local).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("UDP unavailable, voice will use TCP: {e}");
            return None;
        }
    };
    if let Err(e) = sock.connect(server).await {
        tracing::warn!("UDP connect failed, voice will use TCP: {e}");
        return None;
    }
    set_tos(socket2::SockRef::from(&sock), server, UDP_TOS, "UDP");
    Some(sock)
}

/// Marks packets for QoS, best effort: networks may ignore or strip it.
fn set_tos(sock: socket2::SockRef<'_>, peer: SocketAddr, values: [u32; 2], what: &str) {
    let ok = values.iter().any(|&v| match peer {
        SocketAddr::V4(_) => sock.set_tos_v4(v).is_ok(),
        SocketAddr::V6(_) => set_tclass_v6(&sock, v).is_ok(),
    });
    if !ok {
        tracing::debug!("could not set {what} ToS");
    }
}

// socket2 leaves IPv6 traffic class out on iOS although Darwin supports it.
#[cfg(any(target_os = "ios", target_os = "tvos", target_os = "watchos", target_os = "visionos"))]
fn set_tclass_v6(sock: &socket2::SockRef<'_>, v: u32) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let v = v as libc::c_int;
    // SAFETY: a valid socket descriptor and a pointer to a live c_int of the given size.
    let r = unsafe {
        libc::setsockopt(
            sock.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_TCLASS,
            (&v as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if r == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(all(unix, not(any(target_os = "ios", target_os = "tvos", target_os = "watchos", target_os = "visionos"))))]
fn set_tclass_v6(sock: &socket2::SockRef<'_>, v: u32) -> std::io::Result<()> {
    sock.set_tclass_v6(v)
}

#[cfg(not(unix))]
fn set_tclass_v6(_: &socket2::SockRef<'_>, _: u32) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Applies a message that arrived before `ServerSync`.
fn apply_initial(state: &mut ServerState, crypt: &mut CryptState, msg: ControlMessage) {
    match msg {
        ControlMessage::Version(m) => {
            state.server_version = Version::from_message(m.version_v1, m.version_v2);
            state.server_release = m.release.unwrap_or_default();
        }
        ControlMessage::ChannelState(m) => {
            state.apply_channel_state(&m);
        }
        ControlMessage::ChannelRemove(m) => {
            state.remove_channel(m.channel_id);
        }
        ControlMessage::UserState(m) => {
            state.apply_user_state(&m);
        }
        ControlMessage::UserRemove(m) => {
            state.remove_user(m.session);
        }
        ControlMessage::CryptSetup(m) => {
            if let (Some(k), Some(c), Some(s)) = (&m.key, &m.client_nonce, &m.server_nonce)
                && !crypt.set_key(k, c, s)
            {
                tracing::warn!("server sent an invalid CryptSetup");
            }
        }
        ControlMessage::ServerConfig(m) => state.apply_server_config(&m),
        ControlMessage::PermissionQuery(m) => state.apply_permission_query(&m),
        other => tracing::debug!(kind = other.kind(), "ignored before sync"),
    }
}

/// The background task that owns the sockets.
struct Connection {
    shared: Arc<Shared>,
    events: mpsc::UnboundedSender<Event>,
    crypt: CryptState,
    udp: Option<UdpSocket>,
    format: Format,
    /// Ping timestamps are microseconds since this instant.
    epoch: Instant,
    udp_last_pong: Option<Instant>,
    /// When voice last moved to UDP, in ping-timestamp microseconds.
    udp_since: Option<u64>,
    /// The server said it received none of our UDP: stay on TCP until it
    /// reports UDP arriving again, even if our UDP pings are answered.
    server_drops_udp: bool,
    transport: VoiceTransport,
    last_good_decrypt: Instant,
    last_resync_request: Option<Instant>,
    /// TCP pings sent since the last reply.
    in_flight_tcp_pings: u32,
    ping_interval: Duration,
}

impl Connection {
    async fn run(mut self, rd: TlsRead, wr: TlsWrite, mut cmds: mpsc::UnboundedReceiver<Command>) {
        // Separate tasks for reading and writing, so a slow TLS write never
        // delays UDP voice handling.
        let (in_tx, mut incoming) = mpsc::channel::<Result<ControlMessage, FrameError>>(256);
        let reader = tokio::spawn(reader_task(rd, in_tx));
        let (out_tx, out_rx) = mpsc::unbounded_channel::<ControlMessage>();
        let writer = tokio::spawn(writer_task(wr, out_rx));

        let mut ticker = interval(self.ping_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut udp_buf = vec![0u8; 2048];

        let reason = loop {
            tokio::select! {
                msg = incoming.recv() => match msg {
                    Some(Ok(msg)) => {
                        if let Some(reason) = self.handle_control(msg, &out_tx) {
                            break reason;
                        }
                    }
                    Some(Err(e)) => break DisconnectReason::ConnectionLost(e.to_string()),
                    None => break DisconnectReason::ConnectionLost("connection closed by server".into()),
                },
                cmd = cmds.recv() => match cmd {
                    Some(Command::Send(m)) => { let _ = out_tx.send(*m); }
                    Some(Command::Audio(f)) => self.send_audio(&f, &out_tx).await,
                    Some(Command::Disconnect) | None => break DisconnectReason::Requested,
                },
                _ = ticker.tick() => {
                    if self.in_flight_tcp_pings >= MAX_IN_FLIGHT_TCP_PINGS {
                        break DisconnectReason::ConnectionLost("the server is not responding to pings".into());
                    }
                    self.ping(&out_tx).await;
                }
                res = recv_udp(&self.udp, &mut udp_buf) => match res {
                    Ok(n) => self.handle_udp(n, &udp_buf, &out_tx),
                    // ICMP errors (e.g. port unreachable) surface here on a
                    // connected socket. They are transient: keep pinging.
                    Err(e) if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
                    ) => tracing::debug!("UDP: {e}"),
                    Err(e) => {
                        tracing::warn!("UDP receive failed, using TCP for voice: {e}");
                        self.udp = None;
                        self.set_transport(VoiceTransport::TcpTunnel);
                    }
                },
            }
            if self.transport == VoiceTransport::Udp
                && self.udp_last_pong.is_none_or(|t| t.elapsed() > UDP_TIMEOUT)
            {
                self.set_transport(VoiceTransport::TcpTunnel);
            }
        };

        tracing::info!(?reason, "disconnected");
        drop(out_tx);
        // Let the writer flush (it ends when the channel closes), then stop reading.
        let _ = timeout(Duration::from_secs(2), writer).await;
        reader.abort();
        let _ = self.events.send(Event::Disconnected(reason));
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn set_transport(&mut self, t: VoiceTransport) {
        if self.transport != t {
            tracing::info!(transport = ?t, "voice transport changed");
            if t == VoiceTransport::Udp {
                self.udp_since = Some(self.now_micros());
            }
            self.transport = t;
            self.emit(Event::VoiceTransport(t));
        }
    }

    fn now_micros(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    fn rtt_ms(&self, timestamp: u64) -> Option<f32> {
        let now = self.now_micros();
        (timestamp <= now).then(|| (now - timestamp) as f32 / 1000.0)
    }

    async fn ping(&mut self, out: &mpsc::UnboundedSender<ControlMessage>) {
        let ts = self.now_micros();
        let stats = {
            let mut s = self.shared.stats.lock().unwrap();
            s.crypt = self.crypt.stats;
            s.clone()
        };
        let _ = out.send(
            pb::Ping {
                timestamp: Some(ts),
                good: Some(stats.crypt.good),
                late: Some(stats.crypt.late),
                lost: Some(stats.crypt.lost),
                resync: Some(stats.crypt.resync),
                udp_packets: Some(stats.udp_packets),
                tcp_packets: Some(stats.tcp_packets),
                udp_ping_avg: stats.udp_ping.mean_opt(),
                udp_ping_var: stats.udp_ping.variance_opt(),
                tcp_ping_avg: stats.tcp_ping.mean_opt(),
                tcp_ping_var: stats.tcp_ping.variance_opt(),
            }
            .into(),
        );
        self.in_flight_tcp_pings += 1;
        if self.udp.is_some() && self.crypt.is_valid() {
            let packet = voice::encode_ping(voice::Ping { timestamp: ts }, self.format);
            self.send_udp(&packet).await;
        }
    }

    async fn send_udp(&mut self, plain: &[u8]) {
        let (Some(sock), Some(encrypted)) = (&self.udp, self.crypt.encrypt(plain)) else { return };
        if let Err(e) = sock.send(&encrypted).await {
            tracing::debug!("UDP send failed: {e}");
        }
    }

    async fn send_audio(&mut self, f: &AudioFrame, out: &mpsc::UnboundedSender<ControlMessage>) {
        let audio = OutgoingAudio {
            target: f.target,
            frame_number: f.frame_number,
            opus: &f.opus,
            is_terminator: f.is_terminator,
            position: f.position,
        };
        let packet = match voice::encode_audio(&audio, self.format) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("dropping audio frame: {e}");
                return;
            }
        };
        match self.transport {
            VoiceTransport::Udp => self.send_udp(&packet).await,
            VoiceTransport::TcpTunnel => {
                let _ = out.send(ControlMessage::UdpTunnel(packet));
            }
        }
    }

    fn handle_udp(&mut self, n: usize, buf: &[u8], out: &mpsc::UnboundedSender<ControlMessage>) {
        let Some(plain) = self.crypt.decrypt(&buf[..n]) else {
            // Decryption keeps failing: the IVs may be out of sync. Ask the
            // server to resend its nonce, at most every RESYNC_AFTER.
            if self.last_good_decrypt.elapsed() > RESYNC_AFTER
                && self.last_resync_request.is_none_or(|t| t.elapsed() > RESYNC_AFTER)
            {
                tracing::debug!("requesting crypt resync");
                self.last_resync_request = Some(Instant::now());
                let _ = out.send(pb::CryptSetup::default().into());
            }
            return;
        };
        self.last_good_decrypt = Instant::now();
        self.shared.stats.lock().unwrap().udp_packets += 1;
        match voice::decode(&plain, self.format) {
            Ok(Packet::Ping(p)) => {
                self.udp_last_pong = Some(Instant::now());
                if let Some(rtt) = self.rtt_ms(p.timestamp) {
                    let mut s = self.shared.stats.lock().unwrap();
                    s.udp_ping_ms = Some(rtt);
                    s.udp_ping.add(rtt as f64);
                }
                if !self.server_drops_udp {
                    self.set_transport(VoiceTransport::Udp);
                }
            }
            Ok(Packet::Audio(a)) => self.emit(Event::Audio(a)),
            Err(e) => tracing::debug!("bad UDP voice packet: {e}"),
        }
    }

    /// Acts on the server's count of our UDP packets from a Ping reply.
    /// `sent` is the reply's timestamp: when we sent the ping it answers.
    fn check_server_udp(&mut self, good: Option<u32>, sent: Option<u64>) {
        match good {
            // A server that leaves the field out tells us nothing.
            None => {}
            Some(0) => {
                // Only a ping sent after voice moved to UDP counts: an earlier
                // one may have reached the server before our first UDP ping.
                let after_switch = matches!((self.udp_since, sent), (Some(since), Some(sent)) if sent > since);
                if self.transport == VoiceTransport::Udp && after_switch {
                    tracing::info!("server receives none of our UDP: using TCP for voice");
                    self.server_drops_udp = true;
                    self.set_transport(VoiceTransport::TcpTunnel);
                }
            }
            Some(_) if self.server_drops_udp => {
                tracing::info!("server receives our UDP again");
                self.server_drops_udp = false;
            }
            Some(_) => {}
        }
    }

    /// Handles one control message. Returns a reason to stop, if any.
    fn handle_control(
        &mut self,
        msg: ControlMessage,
        out: &mpsc::UnboundedSender<ControlMessage>,
    ) -> Option<DisconnectReason> {
        match msg {
            ControlMessage::UdpTunnel(packet) => {
                self.shared.stats.lock().unwrap().tcp_packets += 1;
                match voice::decode(&packet, self.format) {
                    Ok(Packet::Audio(a)) => self.emit(Event::Audio(a)),
                    Ok(Packet::Ping(_)) => {}
                    Err(e) => tracing::debug!("bad tunnelled voice packet: {e}"),
                }
            }
            ControlMessage::Ping(m) => {
                self.in_flight_tcp_pings = 0;
                {
                    let mut s = self.shared.stats.lock().unwrap();
                    if let Some(rtt) = m.timestamp.and_then(|t| self.rtt_ms(t)) {
                        s.tcp_ping_ms = Some(rtt);
                        s.tcp_ping.add(rtt as f64);
                    }
                    // The server's view of our UDP packets.
                    s.remote_crypt = CryptStats {
                        good: m.good.unwrap_or(0),
                        late: m.late.unwrap_or(0),
                        lost: m.lost.unwrap_or(0),
                        resync: m.resync.unwrap_or(0),
                    };
                }
                self.check_server_udp(m.good, m.timestamp);
            }
            ControlMessage::ChannelState(m) => {
                let ch = {
                    let mut s = self.shared.state.lock().unwrap();
                    s.apply_channel_state(&m).and_then(|id| s.channels.get(&id).cloned())
                };
                if let Some(ch) = ch {
                    self.emit(Event::ChannelChanged(ch));
                }
            }
            ControlMessage::ChannelRemove(m) => {
                self.shared.state.lock().unwrap().remove_channel(m.channel_id);
                self.emit(Event::ChannelRemoved(m.channel_id));
            }
            ControlMessage::UserState(m) => {
                let user = {
                    let mut s = self.shared.state.lock().unwrap();
                    s.apply_user_state(&m).and_then(|id| s.users.get(&id).cloned())
                };
                if let Some(u) = user {
                    self.emit(Event::UserChanged(u));
                }
            }
            ControlMessage::UserRemove(m) => {
                let own = {
                    let mut s = self.shared.state.lock().unwrap();
                    s.remove_user(m.session);
                    s.own_session == Some(m.session)
                };
                let reason = m.reason.unwrap_or_default();
                let ban = m.ban.unwrap_or(false);
                self.emit(Event::UserRemoved { session: m.session, actor: m.actor, reason: reason.clone(), ban });
                if own {
                    return Some(DisconnectReason::Removed { actor: m.actor, reason, ban });
                }
            }
            ControlMessage::TextMessage(m) => self.emit(Event::TextMessage {
                actor: m.actor,
                sessions: m.session,
                channels: m.channel_id,
                trees: m.tree_id,
                message: m.message,
            }),
            ControlMessage::PermissionDenied(m) => self.emit(Event::PermissionDenied {
                kind: m.r#type.unwrap_or(0),
                reason: m.reason.unwrap_or_default(),
            }),
            ControlMessage::CryptSetup(m) => {
                if let (Some(k), Some(c), Some(s)) = (&m.key, &m.client_nonce, &m.server_nonce) {
                    if !self.crypt.set_key(k, c, s) {
                        tracing::warn!("server sent an invalid CryptSetup");
                    }
                } else if let Some(s) = &m.server_nonce {
                    // The server resynchronised its nonce.
                    if self.crypt.set_decrypt_iv(s) {
                        self.crypt.stats.resync += 1;
                    }
                } else {
                    // The server asks for our nonce.
                    let _ = out.send(
                        pb::CryptSetup { client_nonce: Some(self.crypt.encrypt_iv().to_vec()), ..Default::default() }
                            .into(),
                    );
                }
            }
            ControlMessage::ServerConfig(m) => {
                self.shared.state.lock().unwrap().apply_server_config(&m);
                self.emit(Event::ServerConfigChanged);
            }
            ControlMessage::PermissionQuery(m) => {
                self.shared.state.lock().unwrap().apply_permission_query(&m);
                self.emit(Event::PermissionsChanged { channel: m.channel_id, flushed: m.flush.unwrap_or(false) });
            }
            ControlMessage::SuggestConfig(m) => self.emit(Event::SuggestConfig {
                version: (m.version_v1.is_some() || m.version_v2.is_some())
                    .then(|| Version::from_message(m.version_v1, m.version_v2)),
                positional: m.positional,
                push_to_talk: m.push_to_talk,
            }),
            ControlMessage::UserStats(m) => self.emit(Event::UserStats(Box::new(m))),
            ControlMessage::Reject(m) => {
                return Some(DisconnectReason::Rejected {
                    kind: m.r#type.unwrap_or(0).into(),
                    reason: m.reason.unwrap_or_default(),
                });
            }
            ControlMessage::CodecVersion(m) => {
                if !m.opus.unwrap_or(false) {
                    tracing::warn!("server does not select Opus; other clients may not hear this one");
                }
            }
            other => tracing::debug!(kind = other.kind(), "unhandled control message"),
        }
        None
    }
}

async fn recv_udp(sock: &Option<UdpSocket>, buf: &mut [u8]) -> std::io::Result<usize> {
    match sock {
        Some(s) => s.recv(buf).await,
        None => std::future::pending().await,
    }
}

async fn reader_task(mut rd: TlsRead, tx: mpsc::Sender<Result<ControlMessage, FrameError>>) {
    loop {
        let msg = read_message(&mut rd).await;
        let stop = msg.is_err();
        if tx.send(msg).await.is_err() || stop {
            return;
        }
    }
}

async fn writer_task(mut wr: TlsWrite, mut rx: mpsc::UnboundedReceiver<ControlMessage>) {
    use tokio::io::AsyncWriteExt;
    while let Some(m) = rx.recv().await {
        if let Err(e) = write_message(&mut wr, &m).await {
            tracing::debug!("control write failed: {e}");
            return;
        }
    }
    let _ = wr.shutdown().await;
}
