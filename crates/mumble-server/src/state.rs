//! Everything the server knows, behind one mutex.
//!
//! A local server has a handful of users, so a single lock is simpler than
//! fine-grained locking and fast enough: holding it never involves I/O. TCP
//! messages go out through each peer's unbounded channel; UDP datagrams are
//! returned to the caller to send after the lock is released.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mumble_core::control::ControlMessage;
use mumble_core::crypt::CryptState;
use mumble_core::perm;
use mumble_core::proto::mumble as pb;
use mumble_core::version::Version;
use mumble_core::voice::{self, AudioContext, ClientAudio, Format, IncomingAudio, TARGET_LOOPBACK, TARGET_NORMAL};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

use crate::Settings;

pub const ROOT: u32 = 0;
/// What every user may do. There are no accounts or ACLs on a local server.
pub const USER_PERMISSIONS: u32 =
    perm::TRAVERSE | perm::ENTER | perm::SPEAK | perm::WHISPER | perm::TEXT_MESSAGE | perm::LISTEN;
/// A user counts as talking for this long after their last voice packet.
const TALK_HOLD: Duration = Duration::from_millis(300);

#[derive(Debug, Clone)]
pub struct Channel {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub description: String,
    pub position: i32,
}

pub struct Peer {
    pub session: u32,
    pub name: String,
    pub channel: u32,
    pub version: Version,
    pub release: String,
    pub os: String,
    pub self_mute: bool,
    pub self_deaf: bool,
    /// Muted / deafened by the server admin.
    pub mute: bool,
    pub deaf: bool,
    pub comment: String,
    pub listening: BTreeSet<u32>,
    pub voice_targets: HashMap<u32, Vec<pb::voice_target::Target>>,
    pub tx: mpsc::UnboundedSender<ControlMessage>,
    /// Fires to close the connection (kick, shutdown).
    pub kick: Option<oneshot::Sender<()>>,
    pub crypt: CryptState,
    pub tcp_ip: IpAddr,
    pub udp_addr: Option<SocketAddr>,
    /// The socket the client's UDP arrives on; replies leave from it.
    pub udp_sock: Option<Arc<UdpSocket>>,
    /// Voice goes over UDP while the client's UDP works; otherwise it is
    /// tunnelled over TCP.
    pub udp_ok: bool,
    /// Moves the client to TCP while its UDP voice loses too much.
    pub loss: crate::fallback::LossWatch,
    pub connected_at: Instant,
    pub last_voice: Option<Instant>,
    pub last_activity: Instant,
}

impl Peer {
    pub fn format(&self) -> Format {
        if self.version.uses_protobuf_udp() { Format::Protobuf } else { Format::Legacy }
    }

    pub fn send(&self, m: impl Into<ControlMessage>) {
        let _ = self.tx.send(m.into());
    }

    pub fn talking(&self) -> bool {
        self.last_voice.is_some_and(|t| t.elapsed() < TALK_HOLD)
    }

    /// The full `UserState` other clients need to show this user.
    pub fn full_state(&self) -> pb::UserState {
        pb::UserState {
            session: Some(self.session),
            name: Some(self.name.clone()),
            channel_id: Some(self.channel),
            mute: self.mute.then_some(true),
            deaf: self.deaf.then_some(true),
            self_mute: self.self_mute.then_some(true),
            self_deaf: self.self_deaf.then_some(true),
            comment: (!self.comment.is_empty()).then(|| self.comment.clone()),
            listening_channel_add: self.listening.iter().copied().collect(),
            ..Default::default()
        }
    }
}

/// A datagram to send once the lock is released.
pub type UdpSend = (Arc<UdpSocket>, SocketAddr, Vec<u8>);

pub struct Inner {
    pub settings: Settings,
    pub channels: BTreeMap<u32, Channel>,
    next_channel: u32,
    pub peers: BTreeMap<u32, Peer>,
    next_session: u32,
    pub udp_owner: HashMap<SocketAddr, u32>,
}

impl Inner {
    pub fn new(settings: Settings) -> Self {
        let mut channels = BTreeMap::new();
        channels.insert(
            ROOT,
            Channel { id: ROOT, parent: None, name: settings.name.clone(), description: String::new(), position: 0 },
        );
        let mut inner =
            Self { settings, channels, next_channel: 1, peers: BTreeMap::new(), next_session: 1, udp_owner: HashMap::new() };
        for c in inner.settings.channels.clone() {
            let parent = if inner.channels.contains_key(&c.parent) { c.parent } else { ROOT };
            let id = c.id.filter(|id| *id != ROOT && !inner.channels.contains_key(id)).unwrap_or(inner.next_channel);
            inner.channels.insert(id, Channel { id, parent: Some(parent), name: c.name, description: String::new(), position: 0 });
            inner.next_channel = inner.next_channel.max(id + 1);
        }
        inner
    }

    pub fn allocate_session(&mut self) -> u32 {
        let s = self.next_session;
        self.next_session += 1;
        s
    }

    pub fn broadcast(&self, m: impl Into<ControlMessage>, except: Option<u32>) {
        let m = m.into();
        for p in self.peers.values() {
            if Some(p.session) != except {
                p.send(m.clone());
            }
        }
    }

    pub fn channel_state(&self, c: &Channel) -> pb::ChannelState {
        pb::ChannelState {
            channel_id: Some(c.id),
            parent: c.parent,
            name: Some(c.name.clone()),
            description: (!c.description.is_empty()).then(|| c.description.clone()),
            position: Some(c.position),
            can_enter: Some(true),
            is_enter_restricted: Some(false),
            max_users: Some(0),
            ..Default::default()
        }
    }

    /// Channels parent-first (as clients need them), root first.
    pub fn channels_in_tree_order(&self) -> Vec<&Channel> {
        let mut out = Vec::with_capacity(self.channels.len());
        let mut queue = std::collections::VecDeque::from([ROOT]);
        while let Some(id) = queue.pop_front() {
            if let Some(c) = self.channels.get(&id) {
                out.push(c);
                queue.extend(self.channels.values().filter(|ch| ch.parent == Some(id)).map(|ch| ch.id));
            }
        }
        out
    }

    /// `id` and all channels below it.
    pub fn subtree(&self, id: u32) -> BTreeSet<u32> {
        let mut set = BTreeSet::from([id]);
        let mut grew = true;
        while grew {
            grew = false;
            for c in self.channels.values() {
                if c.parent.is_some_and(|p| set.contains(&p)) && set.insert(c.id) {
                    grew = true;
                }
            }
        }
        set
    }

    pub fn add_channel(&mut self, parent: u32, name: String) -> Option<u32> {
        if !self.channels.contains_key(&parent) {
            return None;
        }
        let id = self.next_channel;
        self.next_channel += 1;
        let c = Channel { id, parent: Some(parent), name, description: String::new(), position: 0 };
        self.broadcast(self.channel_state(&c), None);
        self.channels.insert(id, c);
        Some(id)
    }

    /// Removes a channel and everything below it; users in them move to the
    /// removed channel's parent.
    pub fn remove_channel(&mut self, id: u32) -> bool {
        let Some(parent) = self.channels.get(&id).and_then(|c| c.parent) else { return false };
        let doomed = self.subtree(id);
        let movers: Vec<u32> = self.peers.values().filter(|p| doomed.contains(&p.channel)).map(|p| p.session).collect();
        for s in movers {
            self.move_user(s, parent, None);
        }
        for p in self.peers.values_mut() {
            p.listening.retain(|c| !doomed.contains(c));
        }
        // Children first, so clients never see an orphan.
        let mut order: Vec<u32> = doomed.into_iter().collect();
        order.sort_by_key(|c| std::cmp::Reverse(self.depth(*c)));
        for c in order {
            self.channels.remove(&c);
            self.broadcast(pb::ChannelRemove { channel_id: c }, None);
        }
        true
    }

    fn depth(&self, mut id: u32) -> usize {
        let mut d = 0;
        while let Some(p) = self.channels.get(&id).and_then(|c| c.parent) {
            d += 1;
            id = p;
        }
        d
    }

    pub fn rename_channel(&mut self, id: u32, name: String) -> bool {
        let Some(c) = self.channels.get_mut(&id) else { return false };
        c.name = name.clone();
        self.broadcast(pb::ChannelState { channel_id: Some(id), name: Some(name), ..Default::default() }, None);
        true
    }

    pub fn move_user(&mut self, session: u32, channel: u32, actor: Option<u32>) -> bool {
        if !self.channels.contains_key(&channel) {
            return false;
        }
        let Some(p) = self.peers.get_mut(&session) else { return false };
        p.channel = channel;
        let m = pb::UserState { session: Some(session), actor, channel_id: Some(channel), ..Default::default() };
        self.broadcast(m, None);
        true
    }

    /// Removes a peer and tells everyone, including the peer itself (which
    /// is how a kicked client learns why).
    pub fn remove_peer(&mut self, session: u32, reason: Option<String>) {
        let Some(mut p) = self.peers.remove(&session) else { return };
        if let Some(addr) = p.udp_addr {
            self.udp_owner.remove(&addr);
        }
        let m = pb::UserRemove { session, reason, ..Default::default() };
        p.send(m.clone());
        // Closes the connection once the writer has flushed the message.
        if let Some(k) = p.kick.take() {
            let _ = k.send(());
        }
        self.broadcast(m, None);
    }

    pub fn ping_status(&self) -> mumble_core::server_ping::ServerStatus {
        mumble_core::server_ping::ServerStatus {
            version: crate::SERVER_VERSION,
            users: self.peers.len() as u32,
            max_users: self.settings.max_users,
            max_bandwidth: self.settings.max_bandwidth,
        }
    }

    /// Finds which user a UDP datagram is from. Known addresses map directly;
    /// for a new address, every user connected from the same IP is tried
    /// (decryption fails harmlessly for the wrong key), as the official
    /// server does.
    pub fn decrypt_udp(&mut self, from: SocketAddr, data: &[u8]) -> Option<(u32, Vec<u8>)> {
        if let Some(&s) = self.udp_owner.get(&from) {
            let p = self.peers.get_mut(&s)?;
            return p.crypt.decrypt(data).map(|plain| (s, plain));
        }
        let ip = from.ip().to_canonical();
        let candidates: Vec<u32> =
            self.peers.values().filter(|p| p.tcp_ip.to_canonical() == ip).map(|p| p.session).collect();
        for s in candidates {
            let p = self.peers.get_mut(&s)?;
            if let Some(plain) = p.crypt.decrypt(data) {
                if let Some(old) = p.udp_addr.replace(from) {
                    self.udp_owner.remove(&old);
                }
                self.udp_owner.insert(from, s);
                return Some((s, plain));
            }
        }
        None
    }

    /// Delivers one voice packet from `sender`. TCP-tunnelled copies are
    /// queued directly; encrypted UDP copies are returned.
    pub fn route_audio(&mut self, sender: u32, audio: ClientAudio) -> Vec<UdpSend> {
        let Some(src) = self.peers.get_mut(&sender) else { return Vec::new() };
        if src.mute || src.self_mute || src.self_deaf || src.deaf {
            return Vec::new();
        }
        src.last_voice = Some(Instant::now());
        src.last_activity = Instant::now();
        let src_channel = src.channel;

        // Receivers and the context each hears it in.
        let mut receivers: BTreeMap<u32, AudioContext> = BTreeMap::new();
        match audio.target {
            TARGET_LOOPBACK => {
                receivers.insert(sender, AudioContext::Normal);
            }
            TARGET_NORMAL => {
                for p in self.peers.values() {
                    if p.session != sender && p.channel == src_channel {
                        receivers.insert(p.session, AudioContext::Normal);
                    }
                }
                for p in self.peers.values() {
                    if p.session != sender && p.listening.contains(&src_channel) {
                        receivers.entry(p.session).or_insert(AudioContext::Listen);
                    }
                }
            }
            id => {
                let targets = self.peers[&sender].voice_targets.get(&(id as u32)).cloned().unwrap_or_default();
                for t in targets {
                    for s in &t.session {
                        receivers.entry(*s).or_insert(AudioContext::Whisper);
                    }
                    if let Some(c) = t.channel_id {
                        let set = if t.children.unwrap_or(false) { self.subtree(c) } else { BTreeSet::from([c]) };
                        for p in self.peers.values() {
                            if set.contains(&p.channel) {
                                receivers.entry(p.session).or_insert(AudioContext::Shout);
                            }
                        }
                    }
                }
                if audio.target != TARGET_LOOPBACK {
                    receivers.remove(&sender);
                }
            }
        }

        let mut udp = Vec::new();
        for (session, context) in receivers {
            let Some(dst) = self.peers.get_mut(&session) else { continue };
            if dst.deaf || dst.self_deaf {
                continue;
            }
            let out = IncomingAudio {
                session: sender,
                context,
                frame_number: audio.frame_number,
                opus: audio.opus.clone(),
                is_terminator: audio.is_terminator,
                position: audio.position,
                volume_adjustment: 1.0,
            };
            let Ok(plain) = voice::encode_for_client(&out, dst.format()) else { continue };
            match (dst.udp_ok, dst.udp_addr, &dst.udp_sock) {
                (true, Some(addr), Some(sock)) => {
                    if let Some(enc) = dst.crypt.encrypt(&plain) {
                        udp.push((sock.clone(), addr, enc));
                    }
                }
                _ => dst.send(ControlMessage::UdpTunnel(plain)),
            }
        }
        udp
    }
}
