//! End-to-end tests of `Client` against a small in-process server that speaks
//! the real protocol: TLS with a self-signed certificate, the login sequence,
//! OCB2-encrypted UDP, and TCP tunnelling, in both voice formats.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use mumble_core::client::{DisconnectReason, RejectKind};
use mumble_core::control::{ControlMessage, read_message, write_message};
use mumble_core::crypt::CryptState;
use mumble_core::proto::{mumble as pb, udp as pbu};
use mumble_core::{AudioFrame, Client, ConnectOptions, Error, Event, Version, VoiceTransport, cert, perm, varint};
use sha1::{Digest, Sha1};
use prost::Message as _;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{Mutex, mpsc};
use tokio::time::timeout;

const KEY: [u8; 16] = [7; 16];
const CLIENT_NONCE: [u8; 16] = [1; 16];
const SERVER_NONCE: [u8; 16] = [2; 16];
const OWN_SESSION: u32 = 2;
const OTHER_COMMENT: &str = "a long comment the server only sends on request";
/// Permissions the fake server grants in every channel.
const PERMS: u32 = perm::TRAVERSE | perm::ENTER | perm::SPEAK | perm::TEXT_MESSAGE | perm::LISTEN;

struct FakeServer {
    addr: SocketAddr,
    sha256: String,
}

#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

async fn start(version: Version) -> FakeServer {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap().self_signed(&key).unwrap();
    let sha256 = cert::sha256_hex(cert.der());
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let udp = Arc::new(UdpSocket::bind(addr).await.unwrap());

    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else { return };
            let acceptor = acceptor.clone();
            let udp = udp.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(tcp).await {
                    serve(tls, udp, version).await;
                }
            });
        }
    });
    FakeServer { addr, sha256 }
}

/// Rewrites a client voice packet as the server's echo of it, from `OWN_SESSION`.
fn echo_audio(packet: &[u8], protobuf: bool) -> Option<Vec<u8>> {
    if protobuf {
        if packet.first() != Some(&0) {
            return None;
        }
        let mut m = pbu::Audio::decode(&packet[1..]).ok()?;
        m.sender_session = OWN_SESSION;
        m.header = Some(pbu::audio::Header::Context(0));
        let mut out = vec![0];
        m.encode(&mut out).unwrap();
        Some(out)
    } else {
        if packet.first()? >> 5 != 4 {
            return None;
        }
        let mut out = vec![packet[0] & 0xE0];
        varint::encode(OWN_SESSION as u64, &mut out);
        out.extend_from_slice(&packet[1..]);
        Some(out)
    }
}

fn is_ping(packet: &[u8], protobuf: bool) -> bool {
    if protobuf { packet.first() == Some(&1) } else { packet.first().map(|b| b >> 5) == Some(1) }
}

async fn serve(tls: tokio_rustls::server::TlsStream<tokio::net::TcpStream>, udp: Arc<UdpSocket>, version: Version) {
    let protobuf = version.uses_protobuf_udp();
    let (mut rd, wr) = tokio::io::split(tls);
    let wr = Arc::new(Mutex::new(wr));
    let send = |m: ControlMessage| {
        let wr = wr.clone();
        async move { write_message(&mut *wr.lock().await, &m).await.is_ok() }
    };

    // The client sends Version then Authenticate.
    let mut username = String::new();
    for _ in 0..2 {
        match read_message(&mut rd).await {
            Ok(ControlMessage::Authenticate(a)) => username = a.username.unwrap_or_default(),
            Ok(_) => {}
            Err(_) => return,
        }
    }
    if username == "reject-me" {
        send(pb::Reject { r#type: Some(5), reason: Some("name taken".into()) }.into()).await;
        return;
    }

    let answer_pings = username != "silent";
    // "held": like TheaterTalk's loss fallback, TCP pings 3 to 7 find the
    // client held on TCP: UDP pings go unanswered and Ping reports zero UDP.
    // "zero-good": UDP pings are answered but Ping always reports zero UDP.
    let held_mode = username == "held";
    let zero_good = username == "zero-good";
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut tcp_pings = 0u32;
    let login: Vec<ControlMessage> = vec![
        pb::Version { version_v1: Some(version.to_v1()), version_v2: Some(version.to_v2()), ..Default::default() }
            .into(),
        pb::CryptSetup {
            key: Some(KEY.to_vec()),
            client_nonce: Some(CLIENT_NONCE.to_vec()),
            server_nonce: Some(SERVER_NONCE.to_vec()),
        }
        .into(),
        pb::ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() }.into(),
        pb::ChannelState { channel_id: Some(1), parent: Some(0), name: Some("Lobby".into()), ..Default::default() }
            .into(),
        pb::UserState {
            session: Some(1),
            name: Some("other".into()),
            channel_id: Some(1),
            comment_hash: Some(Sha1::digest(OTHER_COMMENT).to_vec()),
            ..Default::default()
        }
        .into(),
        pb::UserState { session: Some(OWN_SESSION), name: Some(username), channel_id: Some(0), ..Default::default() }
            .into(),
        pb::ServerSync { session: Some(OWN_SESSION), welcome_text: Some("Welcome!".into()), ..Default::default() }
            .into(),
        // Like Murmur: root permissions, then the config, right after sync.
        pb::PermissionQuery { channel_id: Some(0), permissions: Some(PERMS), flush: None }.into(),
        pb::ServerConfig { recording_allowed: Some(false), message_length: Some(5000), ..Default::default() }.into(),
    ];
    for m in login {
        send(m).await;
    }

    // UDP: echo pings and audio, encrypted with the server-side state.
    let crypt = Arc::new(std::sync::Mutex::new(CryptState::new()));
    crypt.lock().unwrap().set_key(&KEY, &SERVER_NONCE, &CLIENT_NONCE);
    let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);
    {
        let crypt = crypt.clone();
        let held = held.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                tokio::select! {
                    _ = stop_rx.recv() => return,
                    r = udp.recv_from(&mut buf) => {
                        let Ok((n, from)) = r else { return };
                        let reply = {
                            let mut c = crypt.lock().unwrap();
                            let Some(plain) = c.decrypt(&buf[..n]) else { continue };
                            let reply = if !is_ping(&plain, protobuf) {
                                echo_audio(&plain, protobuf)
                            } else if held.load(std::sync::atomic::Ordering::SeqCst) {
                                None
                            } else {
                                Some(plain)
                            };
                            reply.and_then(|r| c.encrypt(&r))
                        };
                        if let Some(r) = reply {
                            let _ = udp.send_to(&r, from).await;
                        }
                    }
                }
            }
        });
    }

    while let Ok(msg) = read_message(&mut rd).await {
        let reply: Option<ControlMessage> = match msg {
            ControlMessage::Ping(p) if answer_pings => {
                tcp_pings += 1;
                let is_held = held_mode && (3..8).contains(&tcp_pings);
                held.store(is_held, std::sync::atomic::Ordering::SeqCst);
                let good = if is_held || zero_good { 0 } else { crypt.lock().unwrap().stats.good };
                Some(pb::Ping { timestamp: p.timestamp, good: Some(good), ..Default::default() }.into())
            }
            ControlMessage::RequestBlob(b) if b.session_comment.contains(&1) => {
                Some(pb::UserState { session: Some(1), comment: Some(OTHER_COMMENT.into()), ..Default::default() }.into())
            }
            ControlMessage::PermissionQuery(q) => {
                Some(pb::PermissionQuery { channel_id: q.channel_id, permissions: Some(PERMS), flush: None }.into())
            }
            ControlMessage::UdpTunnel(packet) => echo_audio(&packet, protobuf).map(ControlMessage::UdpTunnel),
            ControlMessage::UserState(mut u) => {
                u.actor = Some(OWN_SESSION);
                Some(u.into())
            }
            ControlMessage::TextMessage(mut t) => {
                t.actor = Some(OWN_SESSION);
                Some(t.into())
            }
            _ => None,
        };
        if let Some(r) = reply
            && !send(r).await
        {
            break;
        }
    }
    let _ = stop_tx.send(()).await;
}

#[tokio::test]
async fn blobs_permissions_and_listening() {
    let server = start(Version::new(1, 6, 0)).await;
    let mut o = options(&server, "carol");
    o.enable_udp = false;
    let (client, mut events) = Client::connect(o).await.expect("connects");

    // Root permissions and the config arrive right after sync; they may be
    // applied before connect() returns or shortly after.
    timeout(Duration::from_secs(5), async {
        while client.state().channels[&0].permissions.is_none() || client.state().recording_allowed {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("root permissions and server config");
    assert_eq!(client.state().max_message_length, Some(5000));

    // The other user's comment is known only by its hash until requested.
    let other = client.state().users[&1].clone();
    assert!(other.comment.is_empty() && other.comment_hash.is_some());
    client.request_user_comments(vec![1]).unwrap();
    let Event::UserChanged(u) = next_event(&mut events, |e| matches!(e, Event::UserChanged(u) if u.session == 1)).await
    else {
        unreachable!()
    };
    assert_eq!(u.comment, OTHER_COMMENT);
    assert_eq!(u.comment_hash, other.comment_hash, "hash of the fetched comment matches");

    client.query_permissions(1).unwrap();
    next_event(&mut events, |e| matches!(e, Event::PermissionsChanged { channel: Some(1), .. })).await;
    let lobby = client.state().channels[&1].clone();
    assert!(lobby.may(perm::LISTEN) && !lobby.may(perm::MAKE_CHANNEL));

    client.start_listening(vec![1]).unwrap();
    next_event(&mut events, |e| matches!(e, Event::UserChanged(u) if u.listening_channels.contains(&1))).await;
    assert_eq!(client.state().listeners_of(1).len(), 1);
    client.stop_listening(vec![1]).unwrap();
    next_event(&mut events, |e| matches!(e, Event::UserChanged(u) if u.session == OWN_SESSION && u.listening_channels.is_empty())).await;
}

#[tokio::test]
async fn unanswered_pings_end_the_connection() {
    let server = start(Version::new(1, 5, 0)).await;
    let mut o = options(&server, "silent");
    o.enable_udp = false;
    o.ping_interval = Duration::from_millis(50);
    let (client, mut events) = Client::connect(o).await.expect("connects");
    let e = next_event(&mut events, |e| matches!(e, Event::Disconnected(_))).await;
    assert!(matches!(e, Event::Disconnected(DisconnectReason::ConnectionLost(_))), "{e:?}");
    assert!(!client.is_connected());

    // A server that answers keeps the connection alive at the same rate.
    let mut o = options(&server, "dave");
    o.enable_udp = false;
    o.ping_interval = Duration::from_millis(50);
    let (client, _events) = Client::connect(o).await.expect("connects");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(client.is_connected());
    assert!(client.stats().tcp_ping.count >= 5);
}

fn options(server: &FakeServer, user: &str) -> ConnectOptions {
    let mut o = ConnectOptions::new("127.0.0.1", user);
    o.port = server.addr.port();
    o.trusted_certificates = vec![server.sha256.clone()];
    o
}

async fn next_event(events: &mut mpsc::UnboundedReceiver<Event>, pred: impl Fn(&Event) -> bool) -> Event {
    timeout(Duration::from_secs(10), async {
        loop {
            let e = events.recv().await.expect("event stream ended");
            if pred(&e) {
                return e;
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

fn frame(n: u64, opus: &[u8]) -> AudioFrame {
    AudioFrame { target: 0, frame_number: n, opus: opus.to_vec(), is_terminator: false, position: None }
}

#[tokio::test]
async fn untrusted_certificate_reports_fingerprint() {
    let server = start(Version::new(1, 5, 0)).await;
    let mut o = options(&server, "alice");
    o.trusted_certificates.clear();
    match Client::connect(o).await {
        Err(Error::UntrustedCertificate { certificate, .. }) => assert_eq!(certificate.sha256, server.sha256),
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => panic!("connected to an untrusted server"),
    }
}

#[tokio::test]
async fn protobuf_server_with_udp_voice() {
    let server = start(Version::new(1, 5, 0)).await;
    let mut o = options(&server, "alice");
    o.identity = Some(mumble_core::Identity::generate("alice").unwrap());
    let (client, mut events) = Client::connect(o).await.expect("connects");

    let state = client.state();
    assert!(state.synced);
    assert_eq!(state.server_version, Version::new(1, 5, 0));
    assert_eq!(state.welcome_text, "Welcome!");
    assert_eq!(state.own_user().unwrap().name, "alice");
    assert_eq!(state.find_channel("lobby").unwrap().id, 1);
    assert_eq!(client.peer_certificate().unwrap().sha256, server.sha256);

    // The first ping tick goes out immediately, so UDP comes up quickly.
    next_event(&mut events, |e| matches!(e, Event::VoiceTransport(VoiceTransport::Udp))).await;

    client.send_audio(frame(10, b"opus-bytes")).unwrap();
    let Event::Audio(a) = next_event(&mut events, |e| matches!(e, Event::Audio(_))).await else { unreachable!() };
    assert_eq!(a.session, OWN_SESSION);
    assert_eq!(a.frame_number, 10);
    assert_eq!(a.opus, b"opus-bytes");
    assert!(client.stats().udp_packets >= 2);

    client.disconnect();
    let e = next_event(&mut events, |e| matches!(e, Event::Disconnected(_))).await;
    assert_eq!(e, Event::Disconnected(DisconnectReason::Requested));
}

/// Waits up to `secs` for an event; `None` if none came.
async fn event_within(events: &mut mpsc::UnboundedReceiver<Event>, secs: f32, pred: impl Fn(&Event) -> bool) -> Option<Event> {
    timeout(Duration::from_secs_f32(secs), async {
        loop {
            let e = events.recv().await.expect("event stream ended");
            if pred(&e) {
                return e;
            }
        }
    })
    .await
    .ok()
}

fn transport(e: &Event, t: VoiceTransport) -> bool {
    matches!(e, Event::VoiceTransport(x) if *x == t)
}

#[tokio::test]
async fn server_reporting_no_udp_moves_voice_to_tcp_at_once() {
    let server = start(Version::new(1, 5, 0)).await;
    let mut o = options(&server, "held");
    o.ping_interval = Duration::from_millis(100);
    let (_client, mut events) = Client::connect(o).await.expect("connects");
    next_event(&mut events, |e| transport(e, VoiceTransport::Udp)).await;

    // Well inside the 12 s UDP timeout: the server's report alone does it.
    event_within(&mut events, 2.0, |e| transport(e, VoiceTransport::TcpTunnel))
        .await
        .expect("moved to TCP on the server's report");

    // Once the server lets go, voice returns to UDP.
    event_within(&mut events, 3.0, |e| transport(e, VoiceTransport::Udp))
        .await
        .expect("back on UDP after the server released it");
}

#[tokio::test]
async fn server_reporting_no_udp_keeps_voice_on_tcp() {
    // UDP pings are answered, but the server says our UDP never arrives:
    // voice must stay on TCP rather than flip back on every pong.
    let server = start(Version::new(1, 5, 0)).await;
    let mut o = options(&server, "zero-good");
    o.ping_interval = Duration::from_millis(100);
    let (client, mut events) = Client::connect(o).await.expect("connects");
    next_event(&mut events, |e| transport(e, VoiceTransport::Udp)).await;
    event_within(&mut events, 2.0, |e| transport(e, VoiceTransport::TcpTunnel))
        .await
        .expect("moved to TCP on the server's report");
    let flip = event_within(&mut events, 1.0, |e| transport(e, VoiceTransport::Udp)).await;
    assert!(flip.is_none(), "flipped back to UDP: {flip:?}");

    // Voice still gets through, tunnelled.
    client.send_audio(frame(3, b"tunnelled")).unwrap();
    let Event::Audio(a) = next_event(&mut events, |e| matches!(e, Event::Audio(_))).await else { unreachable!() };
    assert_eq!(a.opus, b"tunnelled");
    assert!(client.stats().tcp_packets >= 1);
}

#[tokio::test]
async fn legacy_server_with_tcp_tunnel() {
    let server = start(Version::new(1, 4, 287)).await;
    let mut o = options(&server, "bob");
    o.enable_udp = false;
    let (client, mut events) = Client::connect(o).await.expect("connects");

    client.send_audio(frame(3, &[9; 40])).unwrap();
    let Event::Audio(a) = next_event(&mut events, |e| matches!(e, Event::Audio(_))).await else { unreachable!() };
    assert_eq!((a.session, a.frame_number, a.opus.as_slice()), (OWN_SESSION, 3, &[9u8; 40][..]));

    client.join_channel(1).unwrap();
    let Event::UserChanged(u) = next_event(&mut events, |e| matches!(e, Event::UserChanged(_))).await else {
        unreachable!()
    };
    assert_eq!((u.session, u.channel_id), (OWN_SESSION, 1));
    assert_eq!(client.state().own_user().unwrap().channel_id, 1);

    client.send_text_to_channel(1, "hello").unwrap();
    let Event::TextMessage { message, channels, .. } =
        next_event(&mut events, |e| matches!(e, Event::TextMessage { .. })).await
    else {
        unreachable!()
    };
    assert_eq!((message.as_str(), channels.as_slice()), ("hello", &[1][..]));
}

#[tokio::test]
async fn rejected_login() {
    let server = start(Version::new(1, 5, 0)).await;
    match Client::connect(options(&server, "reject-me")).await {
        Err(Error::Rejected { kind, reason }) => {
            assert_eq!(kind, RejectKind::UsernameInUse);
            assert_eq!(reason, "name taken");
        }
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => panic!("login should be rejected"),
    }
}
