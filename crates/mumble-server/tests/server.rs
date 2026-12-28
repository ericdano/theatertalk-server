//! End-to-end tests: the real client from `mumble-core` against the server.

use std::time::Duration;

use mumble_core::client::{DisconnectReason, RejectKind};
use mumble_core::voice::TARGET_LOOPBACK;
use mumble_core::{AudioFrame, Client, ConnectOptions, Error, Event, Identity, VoiceTransport, server_ping};
use mumble_server::{ChannelSpec, ServerHandle, Settings};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(5);

fn start(settings: Settings) -> ServerHandle {
    let id = Identity::generate("test server").unwrap();
    ServerHandle::start(Settings { port: 0, ..settings }, id).unwrap()
}

fn default_server() -> ServerHandle {
    start(Settings {
        name: "Test".into(),
        welcome_text: "hello".into(),
        channels: vec![ChannelSpec { id: Some(5), parent: 0, name: "Games".into() }],
        ..Default::default()
    })
}

async fn connect(server: &ServerHandle, name: &str, udp: bool) -> (Client, UnboundedReceiver<Event>) {
    try_connect(server, name, udp, None).await.unwrap()
}

async fn try_connect(
    server: &ServerHandle,
    name: &str,
    udp: bool,
    password: Option<&str>,
) -> Result<(Client, UnboundedReceiver<Event>), Error> {
    connect_from("127.0.0.1", server, name, udp, password).await
}

/// Connects through `host` (127.0.0.1 or ::1: different client addresses).
async fn connect_from(
    host: &str,
    server: &ServerHandle,
    name: &str,
    udp: bool,
    password: Option<&str>,
) -> Result<(Client, UnboundedReceiver<Event>), Error> {
    let mut opts = ConnectOptions::new(host, name);
    opts.port = server.port();
    opts.trusted_certificates = vec![server.certificate_fingerprint().to_string()];
    opts.enable_udp = udp;
    opts.password = password.map(str::to_string);
    opts.ping_interval = Duration::from_millis(200);
    Client::connect(opts).await
}

/// Waits for the first event matching `f`.
async fn wait_for<T>(rx: &mut UnboundedReceiver<Event>, mut f: impl FnMut(&Event) -> Option<T>) -> T {
    timeout(WAIT, async {
        loop {
            let ev = rx.recv().await.expect("event stream ended");
            if let Some(t) = f(&ev) {
                return t;
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

fn frame(n: u64, target: u8) -> AudioFrame {
    AudioFrame { target, frame_number: n, opus: vec![0xF8, 0xFF, 0xFE, n as u8], is_terminator: false, position: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn login_sees_channels_users_and_welcome() {
    let server = default_server();
    let (alice, _a) = connect(&server, "alice", true).await;
    let (bob, _b) = connect(&server, "bob", true).await;

    let state = bob.state();
    assert_eq!(state.channels[&0].name, "Test");
    assert_eq!(state.channels[&5].name, "Games");
    assert_eq!(state.welcome_text, "hello");
    assert_eq!(state.server_version, mumble_server::SERVER_VERSION);
    let names: Vec<_> = state.users.values().map(|u| u.name.as_str()).collect();
    assert!(names.contains(&"alice") && names.contains(&"bob"), "{names:?}");
    assert!(state.channels[&0].permissions.is_none() || state.channels[&0].may(mumble_core::perm::SPEAK));

    let snap = server.snapshot();
    assert_eq!(snap.users.len(), 2);
    assert_eq!(snap.channels.len(), 2);
    drop(alice);
}

async fn voice_between(udp: bool) {
    voice_on(&default_server(), udp).await;
}

/// Alice talks until Bob hears her.
async fn voice_on(server: &ServerHandle, udp: bool) {
    let (alice, mut a_events) = connect(server, "alice", udp).await;
    let (_bob, mut b_events) = connect(server, "bob", udp).await;
    if udp {
        wait_for(&mut a_events, |e| matches!(e, Event::VoiceTransport(VoiceTransport::Udp)).then_some(())).await;
    }
    let alice_session = alice.state().own_session.unwrap();

    // Keep sending until bob hears it (UDP needs a moment to be confirmed both ways).
    let sender = {
        let alice = alice.clone();
        tokio::spawn(async move {
            for n in 0..100u64 {
                let _ = alice.send_audio(frame(n, 0));
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };
    let heard = wait_for(&mut b_events, |e| match e {
        Event::Audio(a) => Some(a.clone()),
        _ => None,
    })
    .await;
    sender.abort();
    assert_eq!(heard.session, alice_session);
    assert_eq!(heard.opus[..3], [0xF8, 0xFF, 0xFE]);
    let snap = server.snapshot();
    let a = snap.users.iter().find(|u| u.name == "alice").unwrap();
    assert!(a.talking);
    assert_eq!(a.voice_over_udp, udp);
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_relayed_over_udp() {
    voice_between(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_relayed_over_tcp_tunnel() {
    voice_between(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_not_heard_in_other_channel_but_loopback_works() {
    let server = default_server();
    let (alice, mut a_events) = connect(&server, "alice", false).await;
    let (bob, mut b_events) = connect(&server, "bob", false).await;
    bob.join_channel(5).unwrap();
    wait_for(&mut a_events, |e| match e {
        Event::UserChanged(u) if u.name == "bob" && u.channel_id == 5 => Some(()),
        _ => None,
    })
    .await;

    for n in 0..5 {
        alice.send_audio(frame(n, TARGET_LOOPBACK)).unwrap();
    }
    let echoed = wait_for(&mut a_events, |e| match e {
        Event::Audio(a) => Some(a.session),
        _ => None,
    })
    .await;
    assert_eq!(echoed, alice.state().own_session.unwrap());
    for n in 5..10 {
        alice.send_audio(frame(n, 0)).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(ev) = b_events.try_recv() {
        assert!(!matches!(ev, Event::Audio(_)), "bob is in another channel and must not hear alice");
    }
}

/// Puts bob in channel 5 (Games) and waits until alice has seen it.
async fn bob_to_games(bob: &Client, a_events: &mut UnboundedReceiver<Event>) {
    bob.join_channel(5).unwrap();
    wait_for(a_events, |e| match e {
        Event::UserChanged(u) if u.name == "bob" && u.channel_id == 5 => Some(()),
        _ => None,
    })
    .await;
}

/// The all call (TheaterTalk and Theater Show View): voice target 1 is the
/// root channel and its children, so someone in another channel hears it.
#[tokio::test(flavor = "multi_thread")]
async fn all_call_reaches_every_channel() {
    use mumble_core::proto::mumble::voice_target::Target;
    let server = default_server();
    let (alice, mut a_events) = connect(&server, "alice", false).await;
    let (bob, mut b_events) = connect(&server, "bob", false).await;
    bob_to_games(&bob, &mut a_events).await;
    let everyone = Target { channel_id: Some(0), children: Some(true), ..Default::default() };
    alice.set_voice_target(1, vec![everyone]).unwrap();
    // Give the server the target before the voice.
    tokio::time::sleep(Duration::from_millis(200)).await;
    for n in 0..5 {
        alice.send_audio(frame(n, 1)).unwrap();
    }
    let heard = wait_for(&mut b_events, |e| match e {
        Event::Audio(a) => Some(a.session),
        _ => None,
    })
    .await;
    assert_eq!(heard, alice.state().own_session.unwrap());
}

/// Listening: bob stays in Games but hears the root channel too, and stops
/// hearing it when he stops listening.
#[tokio::test(flavor = "multi_thread")]
async fn listening_hears_another_channel() {
    let server = default_server();
    let (alice, mut a_events) = connect(&server, "alice", false).await;
    let (bob, mut b_events) = connect(&server, "bob", false).await;
    bob_to_games(&bob, &mut a_events).await;
    bob.start_listening(vec![0]).unwrap();
    wait_for(&mut a_events, |e| match e {
        Event::UserChanged(u) if u.name == "bob" && u.listening_channels.contains(&0) => Some(()),
        _ => None,
    })
    .await;
    for n in 0..5 {
        alice.send_audio(frame(n, 0)).unwrap();
    }
    let heard = wait_for(&mut b_events, |e| match e {
        Event::Audio(a) => Some(a.session),
        _ => None,
    })
    .await;
    assert_eq!(heard, alice.state().own_session.unwrap());

    bob.stop_listening(vec![0]).unwrap();
    wait_for(&mut a_events, |e| match e {
        Event::UserChanged(u) if u.name == "bob" && u.listening_channels.is_empty() => Some(()),
        _ => None,
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    while b_events.try_recv().is_ok() {}
    for n in 5..10 {
        alice.send_audio(frame(n, 0)).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    while let Ok(ev) = b_events.try_recv() {
        assert!(!matches!(ev, Event::Audio(_)), "bob stopped listening and must not hear alice");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn text_messages_reach_the_channel_and_users() {
    let server = default_server();
    let (alice, _a) = connect(&server, "alice", false).await;
    let (_bob, mut b_events) = connect(&server, "bob", false).await;
    alice.send_text_to_channel(0, "hi all").unwrap();
    let (actor, msg) = wait_for(&mut b_events, |e| match e {
        Event::TextMessage { actor, message, .. } => Some((*actor, message.clone())),
        _ => None,
    })
    .await;
    assert_eq!(actor, alice.state().own_session);
    assert_eq!(msg, "hi all");

    let bob_session = alice.state().users.values().find(|u| u.name == "bob").unwrap().session;
    alice.send_text_to_user(bob_session, "psst").unwrap();
    let msg = wait_for(&mut b_events, |e| match e {
        Event::TextMessage { message, .. } => Some(message.clone()),
        _ => None,
    })
    .await;
    assert_eq!(msg, "psst");

    server.broadcast_message("from the server");
    let (actor, msg) = wait_for(&mut b_events, |e| match e {
        Event::TextMessage { actor, message, .. } => Some((*actor, message.clone())),
        _ => None,
    })
    .await;
    assert_eq!((actor, msg.as_str()), (None, "from the server"));
}

#[tokio::test(flavor = "multi_thread")]
async fn self_mute_and_deaf_are_broadcast() {
    let server = default_server();
    let (alice, _a) = connect(&server, "alice", false).await;
    let (_bob, mut b_events) = connect(&server, "bob", false).await;
    alice.set_self_deaf(true).unwrap();
    wait_for(&mut b_events, |e| match e {
        Event::UserChanged(u) if u.name == "alice" && u.self_deaf && u.self_mute => Some(()),
        _ => None,
    })
    .await;
    let snap = server.snapshot();
    let a = snap.users.iter().find(|u| u.name == "alice").unwrap();
    assert!(a.self_deaf && a.self_mute);
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_channel_and_user_actions() {
    let server = default_server();
    let (alice, mut a_events) = connect(&server, "alice", false).await;
    let session = alice.state().own_session.unwrap();

    let id = server.add_channel(0, "Homework").unwrap();
    wait_for(&mut a_events, |e| match e {
        Event::ChannelChanged(c) if c.id == id && c.name == "Homework" => Some(()),
        _ => None,
    })
    .await;

    assert!(server.move_user(session, id));
    wait_for(&mut a_events, |e| match e {
        Event::UserChanged(u) if u.session == session && u.channel_id == id => Some(()),
        _ => None,
    })
    .await;

    assert!(server.set_server_mute(session, true));
    wait_for(&mut a_events, |e| match e {
        Event::UserChanged(u) if u.session == session && u.mute => Some(()),
        _ => None,
    })
    .await;

    // Removing the channel moves alice back to the root.
    assert!(server.remove_channel(id));
    wait_for(&mut a_events, |e| matches!(e, Event::ChannelRemoved(c) if *c == id).then_some(())).await;
    assert_eq!(alice.state().own_user().unwrap().channel_id, 0);
    assert!(!server.remove_channel(0), "the root stays");

    assert!(server.kick(session, "bye now"));
    let reason = wait_for(&mut a_events, |e| match e {
        Event::Disconnected(r) => Some(r.clone()),
        _ => None,
    })
    .await;
    match reason {
        DisconnectReason::Removed { reason, ban, .. } => assert_eq!((reason.as_str(), ban), ("bye now", false)),
        other => panic!("unexpected {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(server.snapshot().users.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_is_broadcast() {
    let server = default_server();
    let (alice, _a) = connect(&server, "alice", false).await;
    let (_bob, mut b_events) = connect(&server, "bob", false).await;
    let session = alice.state().own_session.unwrap();
    alice.disconnect();
    wait_for(&mut b_events, |e| matches!(e, Event::UserRemoved { session: s, .. } if *s == session).then_some(()))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_bad_logins() {
    let server = start(Settings { password: Some("secret".into()), ..Default::default() });
    let err = try_connect(&server, "alice", false, Some("wrong")).await.err().expect("should be rejected");
    assert!(matches!(err, Error::Rejected { kind: RejectKind::WrongServerPassword, .. }), "{err:?}");
    let Ok((_alice, mut first)) = try_connect(&server, "alice", false, Some("secret")).await else {
        panic!("right password refused")
    };
    // The name is taken for anyone else (another address)...
    let err = connect_from("::1", &server, "ALICE", false, Some("secret")).await.err().expect("should be rejected");
    assert!(matches!(err, Error::Rejected { kind: RejectKind::UsernameInUse, .. }), "{err:?}");
    // ...but the same device reconnecting replaces its old session.
    let Ok(_again) = try_connect(&server, "alice", false, Some("secret")).await else { panic!("reconnect refused") };
    wait_for(&mut first, |e| matches!(e, Event::Disconnected(DisconnectReason::Removed { .. })).then_some(())).await;
    assert_eq!(server.snapshot().users.len(), 1);
    let err = try_connect(&server, "   ", false, Some("secret")).await.err().expect("should be rejected");
    assert!(matches!(err, Error::Rejected { kind: RejectKind::InvalidUsername, .. }), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn accepts_the_other_passwords() {
    let server = start(Settings { password: Some("view".into()), also_accepted: vec!["edit".into()], ..Default::default() });
    assert!(try_connect(&server, "alice", false, Some("view")).await.is_ok());
    assert!(try_connect(&server, "bob", false, Some("edit")).await.is_ok());
    let err = try_connect(&server, "carol", false, Some("nope")).await.err().expect("should be rejected");
    assert!(matches!(err, Error::Rejected { kind: RejectKind::WrongServerPassword, .. }), "{err:?}");
    let err = try_connect(&server, "dave", false, None).await.err().expect("should be rejected");
    assert!(matches!(err, Error::Rejected { kind: RejectKind::WrongServerPassword, .. }), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_server_list_pings() {
    let server = default_server();
    let (_alice, _a) = connect(&server, "alice", false).await;
    let info = server_ping::query("127.0.0.1", server.port(), WAIT).await.unwrap();
    assert_eq!(info.version, mumble_server::SERVER_VERSION);
    assert_eq!((info.users, info.max_users), (1, 50));
}

#[tokio::test(flavor = "multi_thread")]
async fn certificate_persists() {
    let dir = std::env::temp_dir().join(format!("mumble-server-test-{}", std::process::id()));
    let a = mumble_server::load_or_create_certificate(&dir, "x").unwrap();
    let b = mumble_server::load_or_create_certificate(&dir, "x").unwrap();
    assert_eq!(a.cert_der, b.cert_der);
    let _ = std::fs::remove_dir_all(dir);
}

/// Serving only the loopback interface: clients on 127.0.0.1 get full
/// service (TCP, UDP voice, pings); the machine's other addresses refuse.
#[tokio::test(flavor = "multi_thread")]
async fn serves_only_the_chosen_interfaces() {
    let addrs = if_addrs::get_if_addrs().unwrap();
    let lo = addrs.iter().find(|i| i.ip() == std::net::Ipv4Addr::LOCALHOST).expect("loopback").name.clone();
    let server = start(Settings { interfaces: vec![lo.clone()], ..Default::default() });
    let listening = server.listening_addresses();
    assert!(listening.contains(&std::net::Ipv4Addr::LOCALHOST.into()), "{listening:?}");
    assert!(addrs.iter().filter(|i| i.name != lo).all(|i| !listening.contains(&i.ip())), "{listening:?}");

    voice_on(&server, true).await;
    server_ping::query("127.0.0.1", server.port(), WAIT).await.unwrap();

    let other = addrs.iter().find(|i| i.name != lo && i.ip().is_ipv4());
    if let Some(other) = other {
        let refused = tokio::net::TcpStream::connect((other.ip(), server.port())).await;
        assert!(refused.is_err(), "{} should not accept connections", other.ip());
    }
}

