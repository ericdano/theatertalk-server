//! One client connection: TLS, login, then control messages until it ends.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mumble_core::control::{ControlMessage, read_message, write_message};
use mumble_core::crypt::CryptState;
use mumble_core::proto::mumble as pb;
use mumble_core::version::Version;
use mumble_core::voice::{self, ClientPacket};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::AsyncWrite;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;

use crate::fallback::{Change, Counts};
use crate::net::Sockets;
use crate::state::{Inner, Peer, ROOT, USER_PERMISSIONS};

/// Clients ping every 5–10 s; one that is silent this long is gone.
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_NAME_LEN: usize = 128;
/// CELT 0.7.0's codec id, which servers always advertise alongside Opus.
const CELT_ALPHA: i32 = 0x8000_000bu32 as i32;

// Reject reasons (`Reject.RejectType`).
const REJECT_INVALID_USERNAME: i32 = 2;
const REJECT_WRONG_SERVER_PW: i32 = 4;
const REJECT_USERNAME_IN_USE: i32 = 5;
const REJECT_SERVER_FULL: i32 = 6;

pub async fn handle(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    shared: Arc<Mutex<Inner>>,
    udp: Arc<Sockets>,
    mut shutdown: watch::Receiver<bool>,
) {
    let Ok(peer_addr) = tcp.peer_addr() else { return };
    // The client sends UDP to the address it connected to; make sure a
    // socket answers from exactly that address.
    if let Ok(local) = tcp.local_addr() {
        udp.ensure(local.ip());
    }
    let _ = tcp.set_nodelay(true);
    let tls = match timeout(LOGIN_TIMEOUT, acceptor.accept(tcp)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            tracing::debug!(%peer_addr, "TLS handshake failed: {e}");
            return;
        }
        Err(_) => return,
    };
    let (mut rd, wr) = tokio::io::split(tls);
    let (tx, rx) = mpsc::unbounded_channel::<ControlMessage>();
    let writer = tokio::spawn(writer_task(wr, rx));

    let _ = tx.send(server_version().into());

    // Wait for Authenticate (Version usually comes first).
    let mut version = Version::default();
    let mut release = String::new();
    let mut os = String::new();
    let auth = loop {
        let msg = tokio::select! {
            m = timeout(LOGIN_TIMEOUT, read_message(&mut rd)) => m,
            _ = shutdown.changed() => return,
        };
        match msg {
            Ok(Ok(ControlMessage::Version(v))) => {
                version = Version::from_message(v.version_v1, v.version_v2);
                release = v.release.unwrap_or_default();
                os = [v.os.unwrap_or_default(), v.os_version.unwrap_or_default()].join(" ").trim().to_string();
            }
            Ok(Ok(ControlMessage::Authenticate(a))) => break a,
            Ok(Ok(ControlMessage::Ping(p))) => {
                let _ = tx.send(pb::Ping { timestamp: p.timestamp, ..Default::default() }.into());
            }
            Ok(Ok(_)) => {}
            _ => return,
        }
    };

    let (kick_tx, mut kick_rx) = oneshot::channel();
    let session = match login(&shared, auth, version, release, os, peer_addr.ip(), tx.clone(), kick_tx) {
        Ok(s) => s,
        Err((kind, reason)) => {
            tracing::info!(%peer_addr, "rejected: {reason}");
            let _ = tx.send(pb::Reject { r#type: Some(kind), reason: Some(reason) }.into());
            drop(tx);
            let _ = timeout(Duration::from_secs(2), writer).await;
            return;
        }
    };
    drop(tx);

    loop {
        let msg = tokio::select! {
            m = timeout(IDLE_TIMEOUT, read_message(&mut rd)) => m,
            _ = &mut kick_rx => break,
            _ = shutdown.changed() => break,
        };
        match msg {
            Ok(Ok(m)) => {
                let udp_sends = handle_message(&shared, session, m);
                for (sock, addr, data) in udp_sends {
                    let _ = sock.send_to(&data, addr).await;
                }
            }
            Ok(Err(e)) => {
                tracing::debug!(session, "connection closed: {e}");
                break;
            }
            Err(_) => {
                tracing::info!(session, "timed out");
                break;
            }
        }
    }
    shared.lock().unwrap().remove_peer(session, None);
    // The writer ends when the peer (and its sender) is gone; let it flush.
    let _ = timeout(Duration::from_secs(2), writer).await;
}

async fn writer_task<W: AsyncWrite + Unpin>(mut wr: W, mut rx: mpsc::UnboundedReceiver<ControlMessage>) {
    while let Some(m) = rx.recv().await {
        if write_message(&mut wr, &m).await.is_err() {
            return;
        }
    }
    let _ = tokio::io::AsyncWriteExt::shutdown(&mut wr).await;
}

fn server_version() -> pb::Version {
    let v = crate::SERVER_VERSION;
    pb::Version {
        version_v1: Some(v.to_v1()),
        version_v2: Some(v.to_v2()),
        release: Some(concat!("TheaterTalk Server ", env!("CARGO_PKG_VERSION")).into()),
        os: Some(std::env::consts::OS.into()),
        os_version: None,
    }
}

fn random_block() -> [u8; 16] {
    let mut b = [0u8; 16];
    SystemRandom::new().fill(&mut b).expect("system random source");
    b
}

/// Checks the login, registers the peer and sends it the server state.
#[allow(clippy::too_many_arguments)]
fn login(
    shared: &Mutex<Inner>,
    auth: pb::Authenticate,
    version: Version,
    release: String,
    os: String,
    ip: std::net::IpAddr,
    tx: mpsc::UnboundedSender<ControlMessage>,
    kick: oneshot::Sender<()>,
) -> Result<u32, (i32, String)> {
    let name = auth.username.unwrap_or_default().trim().to_string();
    let mut inner = shared.lock().unwrap();
    if name.is_empty() || name.len() > MAX_NAME_LEN || name.chars().any(char::is_control) {
        return Err((REJECT_INVALID_USERNAME, "Invalid user name.".into()));
    }
    if let Some(pw) = inner.settings.password.as_deref().filter(|p| !p.is_empty())
        && auth.password.as_deref() != Some(pw)
        && !auth.password.as_ref().is_some_and(|given| inner.settings.also_accepted.iter().any(|a| a == given))
    {
        return Err((REJECT_WRONG_SERVER_PW, "Wrong server password.".into()));
    }
    if let Some(old) = inner.peers.values().find(|p| p.name.eq_ignore_ascii_case(&name)) {
        // The same name from the same address is that device reconnecting
        // after its connection dropped; the old session is a ghost that
        // would otherwise linger until it times out.
        if old.tcp_ip.to_canonical() != ip.to_canonical() {
            return Err((REJECT_USERNAME_IN_USE, "That user name is already in use.".into()));
        }
        let old = old.session;
        tracing::info!(session = old, "replaced by a reconnect from the same address");
        inner.remove_peer(old, Some("Reconnected.".into()));
    }
    if inner.peers.len() as u32 >= inner.settings.max_users {
        return Err((REJECT_SERVER_FULL, "The server is full.".into()));
    }

    let session = inner.allocate_session();
    let (key, server_nonce, client_nonce) = (random_block(), random_block(), random_block());
    let mut crypt = CryptState::new();
    crypt.set_key(&key, &server_nonce, &client_nonce);
    let now = Instant::now();
    let peer = Peer {
        session,
        name: name.clone(),
        channel: ROOT,
        version,
        release,
        os,
        self_mute: false,
        self_deaf: false,
        mute: false,
        deaf: false,
        comment: String::new(),
        listening: BTreeSet::new(),
        voice_targets: Default::default(),
        tx,
        kick: Some(kick),
        crypt,
        tcp_ip: ip,
        udp_addr: None,
        udp_sock: None,
        udp_ok: false,
        loss: Default::default(),
        connected_at: now,
        last_voice: None,
        last_activity: now,
    };

    // The same order as the official server.
    peer.send(pb::CryptSetup {
        key: Some(key.to_vec()),
        server_nonce: Some(server_nonce.to_vec()),
        client_nonce: Some(client_nonce.to_vec()),
    });
    peer.send(pb::CodecVersion { alpha: CELT_ALPHA, beta: 0, prefer_alpha: true, opus: Some(true) });
    for c in inner.channels_in_tree_order() {
        peer.send(inner.channel_state(c));
    }
    let own_state = peer.full_state();
    for other in inner.peers.values() {
        peer.send(other.full_state());
    }
    inner.peers.insert(session, peer);
    inner.broadcast(own_state, None);
    let s = &inner.settings;
    let p = &inner.peers[&session];
    p.send(pb::ServerSync {
        session: Some(session),
        max_bandwidth: Some(s.max_bandwidth),
        welcome_text: (!s.welcome_text.is_empty()).then(|| s.welcome_text.clone()),
        permissions: Some(USER_PERMISSIONS as u64),
    });
    p.send(pb::ServerConfig {
        allow_html: Some(true),
        message_length: Some(5000),
        image_message_length: Some(1024 * 1024),
        max_users: Some(s.max_users),
        recording_allowed: Some(true),
        ..Default::default()
    });
    let (release, os) = (&inner.peers[&session].release, &inner.peers[&session].os);
    tracing::info!(session, name, ip = %ip.to_canonical(), release, os, "{name} connected");
    Ok(session)
}

fn deny(p: &Peer, reason: &str) {
    p.send(pb::PermissionDenied { r#type: Some(0), reason: Some(reason.into()), ..Default::default() });
}

/// Handles a message from a logged-in client. Returns UDP datagrams to send.
fn handle_message(shared: &Mutex<Inner>, session: u32, msg: ControlMessage) -> Vec<crate::state::UdpSend> {
    let mut inner = shared.lock().unwrap();
    let threshold = inner.settings.tcp_fallback_loss;
    let Some(me) = inner.peers.get_mut(&session) else { return Vec::new() };
    me.last_activity = Instant::now();
    match msg {
        ControlMessage::Ping(p) => {
            let s = me.crypt.stats;
            tracing::debug!(
                user = %me.name,
                udp_ok = me.udp_ok,
                client_good = p.good.unwrap_or(0),
                client_late = p.late.unwrap_or(0),
                client_lost = p.lost.unwrap_or(0),
                client_resync = p.resync.unwrap_or(0),
                client_udp_pkts = p.udp_packets.unwrap_or(0),
                client_tcp_pkts = p.tcp_packets.unwrap_or(0),
                udp_ping_ms = p.udp_ping_avg.unwrap_or(0.0),
                tcp_ping_ms = p.tcp_ping_avg.unwrap_or(0.0),
                server_good = s.good,
                server_late = s.late,
                server_lost = s.lost,
                server_resync = s.resync,
                "ping stats"
            );
            let up = Counts { good: s.good, lost: s.lost };
            let down = Counts { good: p.good.unwrap_or(0), lost: p.lost.unwrap_or(0) };
            match me.loss.update(Instant::now(), threshold, up, down) {
                Change::None => {}
                Change::ToTcp { from_client, to_client, for_ } => {
                    tracing::info!(
                        user = %me.name,
                        loss_from_client = format!("{:.1}%", from_client * 100.0),
                        loss_to_client = format!("{:.1}%", to_client * 100.0),
                        secs = for_.as_secs(),
                        "voice -> TCP (UDP losing packets)"
                    );
                    me.udp_ok = false;
                }
                Change::BackToUdp => tracing::info!(user = %me.name, "letting voice try UDP again"),
            }
            // While the client is kept on TCP, saying none of its UDP arrived
            // makes it tunnel its voice too.
            let s = if me.loss.forced() { Default::default() } else { s };
            me.send(pb::Ping {
                timestamp: p.timestamp,
                good: Some(s.good),
                late: Some(s.late),
                lost: Some(s.lost),
                resync: Some(s.resync),
                ..Default::default()
            });
        }
        ControlMessage::UdpTunnel(packet) => {
            // The client is tunnelling, so its UDP does not work: reply in kind.
            if me.udp_ok {
                tracing::info!(user = %me.name, "voice -> TCP (client sent tunnelled audio)");
            }
            me.udp_ok = false;
            if let Ok(ClientPacket::Audio(a)) = voice::decode_from_client(&packet, me.format()) {
                return inner.route_audio(session, a);
            }
        }
        ControlMessage::CryptSetup(c) => match c.client_nonce {
            Some(nonce) if nonce.len() == 16 => {
                me.crypt.set_decrypt_iv(&nonce);
                me.crypt.stats.resync += 1;
            }
            _ => me.send(pb::CryptSetup { server_nonce: Some(me.crypt.encrypt_iv().to_vec()), ..Default::default() }),
        },
        ControlMessage::UserState(u) => return user_state(&mut inner, session, u),
        ControlMessage::TextMessage(t) => text_message(&inner, session, t),
        ControlMessage::PermissionQuery(q) => {
            let channel_id = q.channel_id.unwrap_or(ROOT);
            me.send(pb::PermissionQuery { channel_id: Some(channel_id), permissions: Some(USER_PERMISSIONS), flush: None });
        }
        ControlMessage::VoiceTarget(v) => {
            if let Some(id) = v.id.filter(|id| (1..=30).contains(id)) {
                if v.targets.is_empty() {
                    me.voice_targets.remove(&id);
                } else {
                    me.voice_targets.insert(id, v.targets);
                }
            }
        }
        ControlMessage::RequestBlob(b) => {
            let me = &inner.peers[&session];
            for s in b.session_comment {
                if let Some(p) = inner.peers.get(&s) {
                    me.send(pb::UserState { session: Some(s), comment: Some(p.comment.clone()), ..Default::default() });
                }
            }
            for c in b.channel_description {
                if let Some(ch) = inner.channels.get(&c) {
                    me.send(pb::ChannelState {
                        channel_id: Some(c),
                        description: Some(ch.description.clone()),
                        ..Default::default()
                    });
                }
            }
        }
        ControlMessage::UserStats(q) => {
            let target = q.session.unwrap_or(session);
            if let Some(p) = inner.peers.get(&target) {
                let v = p.version;
                let reply = pb::UserStats {
                    session: Some(target),
                    stats_only: q.stats_only,
                    version: Some(pb::Version {
                        version_v1: Some(v.to_v1()),
                        version_v2: Some(v.to_v2()),
                        release: Some(p.release.clone()),
                        os: Some(p.os.clone()),
                        os_version: None,
                    }),
                    onlinesecs: Some(p.connected_at.elapsed().as_secs() as u32),
                    idlesecs: Some(p.last_voice.unwrap_or(p.connected_at).elapsed().as_secs() as u32),
                    opus: Some(true),
                    ..Default::default()
                };
                inner.peers[&session].send(reply);
            }
        }
        ControlMessage::PluginDataTransmission(mut d) => {
            d.sender_session = Some(session);
            for r in std::mem::take(&mut d.receiver_sessions) {
                if let Some(p) = inner.peers.get(&r) {
                    p.send(d.clone());
                }
            }
        }
        ControlMessage::ChannelState(_) | ControlMessage::ChannelRemove(_) => {
            deny(me, "Channels are managed in the server app.")
        }
        ControlMessage::UserRemove(_) | ControlMessage::BanList(_) | ControlMessage::Acl(_) => {
            deny(me, "This is a local server without admin accounts. Use the server app instead.")
        }
        ControlMessage::QueryUsers(_) | ControlMessage::UserList(_) | ControlMessage::ContextActionModify(_) => {
            deny(me, "Not available on this server.")
        }
        // Version updates, codec negotiation, token changes: nothing to do.
        _ => {}
    }
    Vec::new()
}

fn user_state(inner: &mut Inner, session: u32, u: pb::UserState) -> Vec<crate::state::UdpSend> {
    if u.session.is_some_and(|s| s != session) {
        deny(&inner.peers[&session], "You can only change your own state.");
        return Vec::new();
    }
    if let Some(c) = u.channel_id
        && c != inner.peers[&session].channel
        && !inner.move_user(session, c, Some(session))
    {
        deny(&inner.peers[&session], "That channel does not exist.");
    }
    let me = inner.peers.get_mut(&session).expect("checked by caller");
    let mut out = pb::UserState { session: Some(session), actor: Some(session), ..Default::default() };
    let mut changed = false;
    if let Some(deaf) = u.self_deaf {
        me.self_deaf = deaf;
        out.self_deaf = Some(deaf);
        if deaf {
            me.self_mute = true;
            out.self_mute = Some(true);
        }
        changed = true;
    }
    if let Some(mute) = u.self_mute {
        me.self_mute = mute;
        out.self_mute = Some(mute);
        if !mute && me.self_deaf {
            me.self_deaf = false;
            out.self_deaf = Some(false);
        }
        changed = true;
    }
    if let Some(comment) = u.comment {
        me.comment = comment.clone();
        out.comment = Some(comment);
        changed = true;
    }
    for c in u.listening_channel_add {
        if inner_has_channel(&inner.channels, c) && me.listening.insert(c) {
            out.listening_channel_add.push(c);
            changed = true;
        }
    }
    for c in u.listening_channel_remove {
        if me.listening.remove(&c) {
            out.listening_channel_remove.push(c);
            changed = true;
        }
    }
    if u.recording.is_some() {
        out.recording = u.recording;
        changed = true;
    }
    if changed {
        inner.broadcast(out, None);
    }
    Vec::new()
}

fn inner_has_channel(channels: &std::collections::BTreeMap<u32, crate::state::Channel>, id: u32) -> bool {
    channels.contains_key(&id)
}

fn text_message(inner: &Inner, session: u32, mut t: pb::TextMessage) {
    t.actor = Some(session);
    let mut to: BTreeSet<u32> = t.session.iter().copied().collect();
    let mut channels: BTreeSet<u32> = t.channel_id.iter().copied().collect();
    for tree in &t.tree_id {
        channels.extend(inner.subtree(*tree));
    }
    for p in inner.peers.values() {
        if channels.contains(&p.channel) {
            to.insert(p.session);
        }
    }
    to.remove(&session);
    for s in to {
        if let Some(p) = inner.peers.get(&s) {
            p.send(t.clone());
        }
    }
}
