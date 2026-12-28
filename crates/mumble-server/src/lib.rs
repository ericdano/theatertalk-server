//! A small Mumble-protocol server for devices on one local network. It is
//! the engine of TheaterTalk Server (the macOS app in `macos/`).
//!
//! It speaks the same protocol as the official server (`murmurd`), so the
//! official desktop and mobile clients and this project's app can connect,
//! but leaves out what a home or classroom network does not need: there are
//! no accounts, ACLs, bans or database. Everyone may talk, whisper, message
//! and listen; channels are managed by whoever runs the server, through
//! [`ServerHandle`].

mod bonjour;
mod conn;
mod fallback;
mod net;
mod state;
mod udp;

use std::net::{Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use mumble_core::Identity;
use mumble_core::proto::mumble as pb;
use mumble_core::version::Version;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use state::Inner;

/// The protocol version the server speaks (1.5: protobuf UDP).
pub const SERVER_VERSION: Version = Version::new(1, 5, 0);
pub const DEFAULT_PORT: u16 = 64738;

/// A channel to create at start-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSpec {
    /// Keeps ids stable across restarts when given.
    pub id: Option<u32>,
    pub parent: u32,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// Shown as the root channel's name.
    pub name: String,
    pub port: u16,
    /// Needed to connect when set.
    pub password: Option<String>,
    /// Other passwords that also let a client in when `password` is set
    /// (Theater Show View: the edit passcode, besides the view passcode).
    pub also_accepted: Vec<String>,
    pub welcome_text: String,
    pub max_users: u32,
    /// Bits per second each client may send.
    pub max_bandwidth: u32,
    pub channels: Vec<ChannelSpec>,
    /// Network interfaces to serve on, by name (`en0`); empty serves all.
    pub interfaces: Vec<String>,
    /// Voice loss (0.03 = 3 %) at which a client is moved from UDP to TCP
    /// for a while; 0 never moves anyone. See `fallback.rs`.
    pub tcp_fallback_loss: f32,
    /// Announce the server on the local network (Bonjour, `_mumble._tcp`)
    /// so clients find it without an address, on `interfaces` when set.
    /// Off by default: the Mac app announces through Apple's DNS-SD itself.
    pub advertise: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: "TheaterTalk".into(),
            port: DEFAULT_PORT,
            password: None,
            also_accepted: Vec::new(),
            welcome_text: String::new(),
            max_users: 50,
            max_bandwidth: 558_000,
            channels: Vec::new(),
            interfaces: Vec::new(),
            tcp_fallback_loss: 0.03,
            advertise: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("port {port} is in use or not allowed: {source}")]
    Bind { port: u16, source: std::io::Error },
    #[error("certificate: {0}")]
    Certificate(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// A user, as the server app shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct UserInfo {
    pub session: u32,
    pub name: String,
    pub channel: u32,
    pub talking: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub server_mute: bool,
    pub server_deaf: bool,
    pub address: String,
    /// Client name and version, e.g. "Mumble 1.5.735 (macOS)".
    pub client: String,
    pub voice_over_udp: bool,
    /// Kept on TCP by the loss fallback because its UDP was losing packets.
    pub voice_held_on_tcp: bool,
    pub online_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelInfo {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub channels: Vec<ChannelInfo>,
    pub users: Vec<UserInfo>,
}

/// The TLS certificate the server presents. Clients pin it on first
/// connection, so it must stay the same across restarts: keep it on disk.
pub fn load_or_create_certificate(dir: &Path, name: &str) -> Result<Identity, StartError> {
    let cert = dir.join("server-cert.der");
    let key = dir.join("server-key.der");
    if let (Ok(cert_der), Ok(key_der)) = (std::fs::read(&cert), std::fs::read(&key)) {
        return Ok(Identity { cert_der, key_der });
    }
    std::fs::create_dir_all(dir)?;
    let id = Identity::generate(name).map_err(|e| StartError::Certificate(e.to_string()))?;
    std::fs::write(&cert, &id.cert_der)?;
    std::fs::write(&key, &id.key_der)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(id)
}

/// A running server. Dropping it stops the server.
pub struct ServerHandle {
    shared: Arc<Mutex<Inner>>,
    shutdown: watch::Sender<bool>,
    runtime: Option<tokio::runtime::Runtime>,
    sockets: Arc<net::Sockets>,
    port: u16,
    cert_sha256: String,
    bonjour: Option<bonjour::Advertiser>,
}

impl ServerHandle {
    /// Binds TCP and UDP (IPv4 and IPv6) on all interfaces, or on the
    /// addresses of `settings.interfaces`, and starts serving on a private
    /// runtime.
    pub fn start(settings: Settings, identity: Identity) -> Result<Self, StartError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mumble-server")
            .enable_all()
            .build()?;
        // Sockets register with the runtime they are created in.
        let started = {
            let _guard = runtime.enter();
            let mut tries = 0;
            loop {
                let r = Self::start_in_runtime(settings.clone(), identity.clone());
                // Port 0 takes a free TCP port and UDP must get the same
                // number, which something else may hold: pick another.
                match r {
                    Err(StartError::Bind { source, .. })
                        if settings.port == 0 && source.kind() == std::io::ErrorKind::AddrInUse && tries < 20 =>
                    {
                        tries += 1;
                    }
                    r => break r,
                }
            }
        };
        match started {
            Ok(mut server) => {
                server.runtime = Some(runtime);
                Ok(server)
            }
            Err(e) => {
                // Dropping a runtime blocks, which panics when the caller
                // is async code (tests, embedding apps).
                runtime.shutdown_background();
                Err(e)
            }
        }
    }

    fn start_in_runtime(settings: Settings, identity: Identity) -> Result<Self, StartError> {
        let port = settings.port;
        let settings_port = port;
        let only = settings.interfaces.clone();
        let announce = settings.advertise.then(|| (settings.name.clone(), settings.interfaces.clone()));
        let (wildcard, port) = if only.is_empty() {
            let (tcp, udp) = bind(port)?;
            let port = tcp.local_addr()?.port();
            (Some((tcp, udp)), port)
        } else if port == 0 {
            (None, net::free_port().map_err(|source| StartError::Bind { port, source })?)
        } else {
            (None, port)
        };

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| StartError::Certificate(e.to_string()))?
            .with_no_client_auth()
            .with_single_cert(
                vec![identity.cert_der.clone().into()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(identity.key_der.clone().into()),
            )
            .map_err(|e| StartError::Certificate(e.to_string()))?;
        let acceptor = TlsAcceptor::from(Arc::new(config));

        let shared = Arc::new(Mutex::new(Inner::new(settings)));
        let (shutdown, shutdown_rx) = watch::channel(false);
        let fixed_port = settings_port != 0;
        let sockets = net::Sockets::start(port, only, wildcard, shared.clone(), acceptor, shutdown_rx, fixed_port)
            .map_err(|source| StartError::Bind { port, source })?;
        tracing::info!(port, "server started");
        // Serving matters more than being found: a failed announcement only
        // means typing the address.
        let bonjour = announce.and_then(|(name, interfaces)| match bonjour::Advertiser::start(&name, port, &interfaces) {
            Ok(a) => Some(a),
            Err(e) => {
                tracing::warn!("Bonjour announcement failed; clients must enter the address: {e}");
                None
            }
        });
        Ok(Self {
            shared,
            shutdown,
            runtime: None,
            sockets,
            port,
            cert_sha256: mumble_core::cert::sha256_hex(&identity.cert_der),
            bonjour,
        })
    }

    /// Local addresses with their own sockets. With chosen interfaces these
    /// are the only addresses the server answers on.
    pub fn listening_addresses(&self) -> Vec<std::net::IpAddr> {
        self.sockets.addresses()
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// SHA-256 fingerprint of the server certificate, which clients show
    /// on first connection.
    pub fn certificate_fingerprint(&self) -> &str {
        &self.cert_sha256
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.shared.lock().unwrap();
        Snapshot {
            channels: inner
                .channels_in_tree_order()
                .into_iter()
                .map(|c| ChannelInfo { id: c.id, parent: c.parent, name: c.name.clone() })
                .collect(),
            users: inner
                .peers
                .values()
                .map(|p| UserInfo {
                    session: p.session,
                    name: p.name.clone(),
                    channel: p.channel,
                    talking: p.talking(),
                    self_mute: p.self_mute,
                    self_deaf: p.self_deaf,
                    server_mute: p.mute,
                    server_deaf: p.deaf,
                    address: p.tcp_ip.to_canonical().to_string(),
                    client: describe_client(&p.release, p.version, &p.os),
                    voice_over_udp: p.udp_ok,
                    voice_held_on_tcp: p.loss.forced(),
                    online_secs: p.connected_at.elapsed().as_secs(),
                })
                .collect(),
        }
    }

    /// Disconnects a user with a reason they will see.
    pub fn kick(&self, session: u32, reason: &str) -> bool {
        let mut inner = self.shared.lock().unwrap();
        if !inner.peers.contains_key(&session) {
            return false;
        }
        let reason = (!reason.is_empty()).then(|| reason.to_string());
        inner.remove_peer(session, reason);
        true
    }

    pub fn set_server_mute(&self, session: u32, mute: bool) -> bool {
        self.update_user(session, |p, m| {
            p.mute = mute;
            m.mute = Some(mute);
        })
    }

    pub fn set_server_deaf(&self, session: u32, deaf: bool) -> bool {
        self.update_user(session, |p, m| {
            p.deaf = deaf;
            m.deaf = Some(deaf);
            if deaf {
                p.mute = true;
                m.mute = Some(true);
            }
        })
    }

    fn update_user(&self, session: u32, f: impl FnOnce(&mut state::Peer, &mut pb::UserState)) -> bool {
        let mut inner = self.shared.lock().unwrap();
        let Some(p) = inner.peers.get_mut(&session) else { return false };
        let mut m = pb::UserState { session: Some(session), ..Default::default() };
        f(p, &mut m);
        inner.broadcast(m, None);
        true
    }

    pub fn move_user(&self, session: u32, channel: u32) -> bool {
        self.shared.lock().unwrap().move_user(session, channel, None)
    }

    pub fn add_channel(&self, parent: u32, name: &str) -> Option<u32> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.shared.lock().unwrap().add_channel(parent, name.to_string())
    }

    pub fn rename_channel(&self, id: u32, name: &str) -> bool {
        let name = name.trim();
        !name.is_empty() && self.shared.lock().unwrap().rename_channel(id, name.to_string())
    }

    /// Removes a channel and its sub-channels. The root cannot be removed.
    pub fn remove_channel(&self, id: u32) -> bool {
        self.shared.lock().unwrap().remove_channel(id)
    }

    /// Sends a message from the server to everyone.
    pub fn broadcast_message(&self, text: &str) {
        let inner = self.shared.lock().unwrap();
        let m = pb::TextMessage { message: text.to_string(), session: inner.peers.keys().copied().collect(), ..Default::default() };
        inner.broadcast(m, None);
    }

    /// Applies to new connections.
    pub fn set_password(&self, password: Option<String>) {
        self.shared.lock().unwrap().settings.password = password.filter(|p| !p.is_empty());
    }

    /// Applies to new connections.
    pub fn set_welcome_text(&self, text: &str) {
        self.shared.lock().unwrap().settings.welcome_text = text.to_string();
    }

    /// Disconnects everyone and closes the sockets.
    pub fn stop(&mut self) {
        // Say goodbye first, so clients stop listing the server.
        self.bonjour = None;
        let _ = self.shutdown.send(true);
        if let Some(rt) = self.runtime.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                // Called from async code (tests, embedding apps): blocking
                // here is not allowed.
                rt.shutdown_background();
            } else {
                // Give connections a moment to close cleanly.
                rt.shutdown_timeout(std::time::Duration::from_millis(500));
            }
        }
        let mut inner = self.shared.lock().unwrap();
        inner.peers.clear();
        inner.udp_owner.clear();
        tracing::info!("server stopped");
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn describe_client(release: &str, version: Version, os: &str) -> String {
    let name = if release.is_empty() { format!("Mumble {version}") } else { release.to_string() };
    if os.is_empty() { name } else { format!("{name} ({os})") }
}

/// Dual-stack sockets, so IPv4 and IPv6 clients share one port.
fn bind(port: u16) -> Result<(TcpListener, UdpSocket), StartError> {
    use socket2::{Domain, Protocol, Socket, Type};
    let err = |source| StartError::Bind { port, source };

    // Address reuse lets a fixed port be bound again straight after a
    // restart. But on macOS a wildcard socket can share a port that another
    // program holds on 127.0.0.1 only, and that program then gets every
    // loopback connection. A port of 0 (any free one, used by tests) is
    // chosen so that nobody holds it on loopback, and bound without reuse.
    let reuse = port != 0;
    let port = if port == 0 { net::free_port().map_err(err)? } else { port };
    let addr: SocketAddr = (Ipv6Addr::UNSPECIFIED, port).into();
    let tcp = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)).map_err(err)?;
    tcp.set_only_v6(false).map_err(err)?;
    tcp.set_reuse_address(reuse).map_err(err)?;
    tcp.bind(&addr.into()).map_err(err)?;
    tcp.listen(128).map_err(err)?;
    tcp.set_nonblocking(true).map_err(err)?;
    let udp_addr: SocketAddr = (Ipv6Addr::UNSPECIFIED, port).into();

    let udp = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)).map_err(err)?;
    udp.set_only_v6(false).map_err(err)?;
    // Per-address sockets share the port (see net.rs); they set reuse
    // themselves, so the wildcard socket only needs it for a fixed port.
    udp.set_reuse_address(reuse).map_err(err)?;
    udp.bind(&udp_addr.into()).map_err(err)?;
    udp.set_nonblocking(true).map_err(err)?;

    Ok((TcpListener::from_std(tcp.into()).map_err(err)?, UdpSocket::from_std(udp.into()).map_err(err)?))
}
