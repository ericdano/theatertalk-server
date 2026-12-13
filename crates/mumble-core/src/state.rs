//! The client's copy of the server's channels and users.
//!
//! The server sends partial `ChannelState` and `UserState` updates: only the
//! fields that changed are present. This module merges them.

use std::collections::{BTreeMap, BTreeSet};

use sha1::{Digest, Sha1};

use crate::Version;
use crate::proto::mumble as pb;

pub const ROOT_CHANNEL: u32 = 0;

/// Channel permission bits (`ChanACL::Perm` in the desktop source), as sent
/// in `PermissionQuery`.
pub mod perm {
    pub const WRITE: u32 = 0x1;
    pub const TRAVERSE: u32 = 0x2;
    pub const ENTER: u32 = 0x4;
    pub const SPEAK: u32 = 0x8;
    pub const MUTE_DEAFEN: u32 = 0x10;
    pub const MOVE: u32 = 0x20;
    pub const MAKE_CHANNEL: u32 = 0x40;
    pub const LINK_CHANNEL: u32 = 0x80;
    pub const WHISPER: u32 = 0x100;
    pub const TEXT_MESSAGE: u32 = 0x200;
    pub const MAKE_TEMP_CHANNEL: u32 = 0x400;
    pub const LISTEN: u32 = 0x800;
    /// Root channel only.
    pub const KICK: u32 = 0x10000;
    pub const BAN: u32 = 0x20000;
    pub const REGISTER: u32 = 0x40000;
    pub const SELF_REGISTER: u32 = 0x80000;
    pub const RESET_USER_CONTENT: u32 = 0x100000;
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Channel {
    pub id: u32,
    /// `None` only for the root channel.
    pub parent: Option<u32>,
    pub name: String,
    /// Empty while only [`Self::description_hash`] is known; fetch it with
    /// `Client::request_channel_description`.
    pub description: String,
    /// SHA-1 of the description. Servers send this instead of long
    /// descriptions.
    pub description_hash: Option<Vec<u8>>,
    pub position: i32,
    pub temporary: bool,
    pub links: BTreeSet<u32>,
    /// 0 means no limit.
    pub max_users: u32,
    pub is_enter_restricted: bool,
    pub can_enter: bool,
    /// This client's permissions here (`perm` bits), once queried with
    /// `Client::query_permissions`.
    pub permissions: Option<u32>,
}

impl Channel {
    /// True if the description is known only by its hash and must be fetched.
    pub fn description_missing(&self) -> bool {
        self.description.is_empty() && self.description_hash.is_some()
    }

    /// Whether this client may do `perm` here. Unknown permissions count as
    /// allowed, so the UI does not hide actions the server would accept.
    pub fn may(&self, perm: u32) -> bool {
        self.permissions.is_none_or(|p| p & perm != 0)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct User {
    pub session: u32,
    /// Set for registered users.
    pub user_id: Option<u32>,
    pub name: String,
    pub channel_id: u32,
    pub mute: bool,
    pub deaf: bool,
    pub suppress: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub priority_speaker: bool,
    pub recording: bool,
    /// Empty while only [`Self::comment_hash`] is known; fetch it with
    /// `Client::request_user_comment`.
    pub comment: String,
    /// SHA-1 of the comment. Servers send this instead of long comments.
    pub comment_hash: Option<Vec<u8>>,
    /// Avatar image (PNG/JPEG), empty while only the hash is known.
    pub texture: Vec<u8>,
    pub texture_hash: Option<Vec<u8>>,
    /// Channels this user listens to without being in them (Mumble 1.4+).
    pub listening_channels: BTreeSet<u32>,
    /// Volume factors the server applies to listened channels. Only sent for
    /// this client's own user.
    pub listening_volume: BTreeMap<u32, f32>,
    /// SHA-1 of the user's certificate.
    pub cert_hash: String,
}

#[derive(Debug, Clone)]
pub struct ServerState {
    pub channels: BTreeMap<u32, Channel>,
    pub users: BTreeMap<u32, User>,
    pub own_session: Option<u32>,
    pub server_version: Version,
    pub server_release: String,
    pub welcome_text: String,
    pub max_bandwidth: Option<u32>,
    pub max_message_length: Option<u32>,
    pub allow_html: bool,
    pub max_image_message_length: Option<u32>,
    /// False if the server forbids recording.
    pub recording_allowed: bool,
    /// True once `ServerSync` arrived.
    pub synced: bool,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            channels: BTreeMap::new(),
            users: BTreeMap::new(),
            own_session: None,
            server_version: Version::default(),
            server_release: String::new(),
            welcome_text: String::new(),
            max_bandwidth: None,
            max_message_length: None,
            allow_html: false,
            max_image_message_length: None,
            recording_allowed: true,
            synced: false,
        }
    }
}

impl ServerState {
    pub fn own_user(&self) -> Option<&User> {
        self.users.get(&self.own_session?)
    }

    /// Merges a `ChannelState` and returns the channel's id.
    pub fn apply_channel_state(&mut self, m: &pb::ChannelState) -> Option<u32> {
        let id = m.channel_id?;
        let ch = self.channels.entry(id).or_insert_with(|| Channel { id, can_enter: true, ..Default::default() });
        if let Some(p) = m.parent {
            ch.parent = (id != ROOT_CHANNEL).then_some(p);
        }
        if let Some(n) = &m.name {
            ch.name.clone_from(n);
        }
        if let Some(h) = &m.description_hash {
            set_hash(&mut ch.description_hash, &mut ch.description, h);
        }
        if let Some(d) = &m.description {
            ch.description.clone_from(d);
            ch.description_hash = (!d.is_empty()).then(|| sha1(d.as_bytes()));
        }
        if let Some(p) = m.position {
            ch.position = p;
        }
        if let Some(t) = m.temporary {
            ch.temporary = t;
        }
        if let Some(mu) = m.max_users {
            ch.max_users = mu;
        }
        if let Some(r) = m.is_enter_restricted {
            ch.is_enter_restricted = r;
        }
        if let Some(c) = m.can_enter {
            ch.can_enter = c;
        }
        // `links` is the full list; `links_add`/`links_remove` are deltas.
        if !m.links.is_empty() {
            ch.links = m.links.iter().copied().collect();
        }
        ch.links.extend(m.links_add.iter().copied());
        for l in &m.links_remove {
            ch.links.remove(l);
        }
        Some(id)
    }

    pub fn remove_channel(&mut self, id: u32) -> Option<Channel> {
        let removed = self.channels.remove(&id);
        for ch in self.channels.values_mut() {
            ch.links.remove(&id);
        }
        for u in self.users.values_mut() {
            u.listening_channels.remove(&id);
            u.listening_volume.remove(&id);
        }
        removed
    }

    /// Applies a `PermissionQuery`. With `flush`, every cached permission is
    /// stale (the ACLs changed) and is forgotten first.
    pub fn apply_permission_query(&mut self, m: &pb::PermissionQuery) {
        if m.flush.unwrap_or(false) {
            for ch in self.channels.values_mut() {
                ch.permissions = None;
            }
        }
        if let (Some(id), Some(p)) = (m.channel_id, m.permissions)
            && let Some(ch) = self.channels.get_mut(&id)
        {
            ch.permissions = Some(p);
        }
    }

    pub fn apply_server_config(&mut self, m: &pb::ServerConfig) {
        if let Some(b) = m.max_bandwidth {
            self.max_bandwidth = Some(b);
        }
        if let Some(t) = &m.welcome_text {
            self.welcome_text.clone_from(t);
        }
        if let Some(h) = m.allow_html {
            self.allow_html = h;
        }
        if let Some(l) = m.message_length {
            self.max_message_length = Some(l);
        }
        if let Some(l) = m.image_message_length {
            self.max_image_message_length = Some(l);
        }
        if let Some(r) = m.recording_allowed {
            self.recording_allowed = r;
        }
    }

    /// Users listening to `channel` without being in it.
    pub fn listeners_of(&self, channel: u32) -> Vec<&User> {
        let mut v: Vec<&User> = self.users.values().filter(|u| u.listening_channels.contains(&channel)).collect();
        v.sort_by_key(|u| u.name.to_lowercase());
        v
    }

    /// Merges a `UserState` and returns the user's session.
    pub fn apply_user_state(&mut self, m: &pb::UserState) -> Option<u32> {
        let session = m.session?;
        let u = self.users.entry(session).or_insert_with(|| User { session, ..Default::default() });
        if let Some(n) = &m.name {
            u.name.clone_from(n);
        }
        if let Some(id) = m.user_id {
            u.user_id = Some(id);
        }
        if let Some(c) = m.channel_id {
            u.channel_id = c;
        }
        macro_rules! flag {
            ($($f:ident),*) => { $(if let Some(v) = m.$f { u.$f = v; })* };
        }
        flag!(mute, deaf, suppress, self_mute, self_deaf, priority_speaker, recording);
        if let Some(h) = &m.comment_hash {
            set_hash(&mut u.comment_hash, &mut u.comment, h);
        }
        if let Some(c) = &m.comment {
            u.comment.clone_from(c);
            u.comment_hash = (!c.is_empty()).then(|| sha1(c.as_bytes()));
        }
        if let Some(h) = &m.texture_hash {
            set_hash(&mut u.texture_hash, &mut u.texture, h);
        }
        if let Some(t) = &m.texture {
            u.texture.clone_from(t);
            u.texture_hash = (!t.is_empty()).then(|| sha1(t));
        }
        u.listening_channels.extend(m.listening_channel_add.iter().copied());
        for c in &m.listening_channel_remove {
            u.listening_channels.remove(c);
            u.listening_volume.remove(c);
        }
        for adj in &m.listening_volume_adjustment {
            if let (Some(c), Some(v)) = (adj.listening_channel, adj.volume_adjustment) {
                u.listening_volume.insert(c, v);
            }
        }
        if let Some(h) = &m.hash {
            u.cert_hash.clone_from(h);
        }
        Some(session)
    }

    pub fn remove_user(&mut self, session: u32) -> Option<User> {
        self.users.remove(&session)
    }

    /// Sub-channels of `parent`, in display order (position, then name).
    pub fn children(&self, parent: u32) -> Vec<&Channel> {
        let mut v: Vec<&Channel> = self.channels.values().filter(|c| c.parent == Some(parent)).collect();
        v.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        v
    }

    /// Users in `channel`, sorted by name.
    pub fn users_in(&self, channel: u32) -> Vec<&User> {
        let mut v: Vec<&User> = self.users.values().filter(|u| u.channel_id == channel).collect();
        v.sort_by_key(|u| u.name.to_lowercase());
        v
    }

    /// Finds a channel by name (case-insensitive) or by a `/`-separated path
    /// from the root, such as `Games/Minecraft`.
    pub fn find_channel(&self, query: &str) -> Option<&Channel> {
        if query.contains('/') {
            let mut cur = ROOT_CHANNEL;
            for part in query.split('/').filter(|p| !p.is_empty()) {
                cur = self.children(cur).into_iter().find(|c| c.name.eq_ignore_ascii_case(part))?.id;
            }
            return self.channels.get(&cur);
        }
        self.channels.values().find(|c| c.name.eq_ignore_ascii_case(query))
    }
}

fn sha1(data: &[u8]) -> Vec<u8> {
    Sha1::digest(data).to_vec()
}

/// Records a new content hash. Content that no longer matches is dropped so
/// the UI fetches the new version.
fn set_hash<T: Default>(stored: &mut Option<Vec<u8>>, content: &mut T, hash: &[u8]) {
    if stored.as_deref() != Some(hash) {
        *stored = Some(hash.to_vec());
        *content = T::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chan(id: u32, parent: Option<u32>, name: &str) -> pb::ChannelState {
        pb::ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() }
    }

    #[test]
    fn partial_updates_merge() {
        let mut s = ServerState::default();
        s.apply_channel_state(&chan(0, None, "Root"));
        s.apply_channel_state(&chan(1, Some(0), "Lobby"));
        s.apply_channel_state(&pb::ChannelState {
            channel_id: Some(1),
            description: Some("hi".into()),
            links_add: vec![0],
            ..Default::default()
        });
        let lobby = &s.channels[&1];
        assert_eq!(lobby.name, "Lobby");
        assert_eq!(lobby.description, "hi");
        assert_eq!(lobby.parent, Some(0));
        assert!(lobby.links.contains(&0));

        s.apply_user_state(&pb::UserState {
            session: Some(5),
            name: Some("alice".into()),
            channel_id: Some(1),
            ..Default::default()
        });
        s.apply_user_state(&pb::UserState { session: Some(5), self_mute: Some(true), ..Default::default() });
        let alice = &s.users[&5];
        assert_eq!(alice.name, "alice");
        assert_eq!(alice.channel_id, 1);
        assert!(alice.self_mute);

        s.remove_channel(0);
        assert!(s.channels[&1].links.is_empty());
    }

    #[test]
    fn content_hashes() {
        let mut s = ServerState::default();
        let hash = sha1(b"long comment");
        s.apply_user_state(&pb::UserState { session: Some(1), comment_hash: Some(hash.clone()), ..Default::default() });
        assert_eq!(s.users[&1].comment, "");
        assert_eq!(s.users[&1].comment_hash.as_deref(), Some(&hash[..]));

        // The fetched blob arrives as a full comment.
        s.apply_user_state(&pb::UserState { session: Some(1), comment: Some("long comment".into()), ..Default::default() });
        assert_eq!(s.users[&1].comment, "long comment");

        // The same hash again keeps the comment; a new one drops it.
        s.apply_user_state(&pb::UserState { session: Some(1), comment_hash: Some(hash), ..Default::default() });
        assert_eq!(s.users[&1].comment, "long comment");
        s.apply_user_state(&pb::UserState { session: Some(1), comment_hash: Some(vec![1]), ..Default::default() });
        assert_eq!(s.users[&1].comment, "");

        // Clearing the comment clears the hash.
        s.apply_user_state(&pb::UserState { session: Some(1), comment: Some(String::new()), ..Default::default() });
        assert_eq!(s.users[&1].comment_hash, None);

        s.apply_channel_state(&pb::ChannelState {
            channel_id: Some(0),
            description_hash: Some(vec![9]),
            ..Default::default()
        });
        assert!(s.channels[&0].description_missing());
    }

    #[test]
    fn listeners_and_permissions() {
        let mut s = ServerState::default();
        s.apply_channel_state(&chan(0, None, "Root"));
        s.apply_channel_state(&chan(1, Some(0), "Lobby"));
        s.apply_user_state(&pb::UserState {
            session: Some(7),
            name: Some("bob".into()),
            listening_channel_add: vec![1],
            listening_volume_adjustment: vec![pb::user_state::VolumeAdjustment {
                listening_channel: Some(1),
                volume_adjustment: Some(0.5),
            }],
            ..Default::default()
        });
        assert_eq!(s.listeners_of(1).len(), 1);
        assert_eq!(s.users[&7].listening_volume[&1], 0.5);
        s.apply_user_state(&pb::UserState { session: Some(7), listening_channel_remove: vec![1], ..Default::default() });
        assert!(s.listeners_of(1).is_empty());
        assert!(s.users[&7].listening_volume.is_empty());

        assert!(s.channels[&1].may(perm::SPEAK), "unknown permissions count as allowed");
        s.apply_permission_query(&pb::PermissionQuery {
            channel_id: Some(1),
            permissions: Some(perm::ENTER | perm::TRAVERSE),
            flush: None,
        });
        assert!(s.channels[&1].may(perm::ENTER));
        assert!(!s.channels[&1].may(perm::SPEAK));
        s.apply_permission_query(&pb::PermissionQuery { channel_id: Some(0), permissions: Some(0), flush: Some(true) });
        assert_eq!(s.channels[&1].permissions, None);
        assert_eq!(s.channels[&0].permissions, Some(0));

        assert!(s.recording_allowed);
        s.apply_server_config(&pb::ServerConfig { recording_allowed: Some(false), ..Default::default() });
        assert!(!s.recording_allowed);
    }

    #[test]
    fn tree_queries() {
        let mut s = ServerState::default();
        s.apply_channel_state(&chan(0, None, "Root"));
        s.apply_channel_state(&chan(2, Some(0), "b"));
        s.apply_channel_state(&chan(1, Some(0), "A"));
        s.apply_channel_state(&chan(3, Some(2), "Deep"));
        let names: Vec<_> = s.children(0).iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["A", "b"]);
        assert_eq!(s.find_channel("b/deep").map(|c| c.id), Some(3));
        assert_eq!(s.find_channel("DEEP").map(|c| c.id), Some(3));
        assert!(s.find_channel("a/deep").is_none());
    }
}
