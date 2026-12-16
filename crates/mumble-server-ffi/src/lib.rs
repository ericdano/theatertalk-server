//! The API the macOS server app calls, exported to Swift with UniFFI.
//!
//! Swift polls [`LocalServer::status`] a few times a second for the live
//! view; everything else is a direct call.

use std::sync::{Arc, Mutex, Once};

use mumble_server::{ChannelSpec, ServerHandle, Settings};

uniffi::setup_scaffolding!();

#[derive(uniffi::Record)]
pub struct ChannelConfig {
    pub id: u32,
    pub parent: u32,
    pub name: String,
}

#[derive(uniffi::Record)]
pub struct ServerConfig {
    pub name: String,
    pub port: u16,
    pub password: Option<String>,
    pub welcome_text: String,
    pub max_users: u32,
    pub channels: Vec<ChannelConfig>,
    /// Network interfaces to serve on, by BSD name (`en0`); empty serves all.
    pub interfaces: Vec<String>,
}

#[derive(uniffi::Record)]
pub struct ChannelRow {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: String,
}

#[derive(uniffi::Record)]
pub struct UserRow {
    pub session: u32,
    pub name: String,
    pub channel: u32,
    pub talking: bool,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub server_mute: bool,
    pub server_deaf: bool,
    pub address: String,
    pub client: String,
    pub voice_over_udp: bool,
    /// Kept on TCP because its UDP was losing packets (weak Wi-Fi).
    pub voice_held_on_tcp: bool,
    pub online_secs: u64,
}

#[derive(uniffi::Record)]
pub struct ServerStatus {
    /// Parent-first order, root first.
    pub channels: Vec<ChannelRow>,
    pub users: Vec<UserRow>,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum ServerError {
    #[error("{0}")]
    Start(String),
}

/// Sends the server's log to stderr (visible in Xcode and Console).
#[uniffi::export]
pub fn init_logging() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .with_ansi(false)
            .try_init();
    });
}

#[derive(uniffi::Object)]
pub struct LocalServer {
    handle: Mutex<Option<ServerHandle>>,
    port: u16,
    fingerprint: String,
}

#[uniffi::export]
impl LocalServer {
    /// Starts serving. `data_dir` holds the server certificate, which must
    /// stay the same so clients keep trusting it.
    #[uniffi::constructor]
    pub fn start(config: ServerConfig, data_dir: String) -> Result<Arc<Self>, ServerError> {
        let identity = mumble_server::load_or_create_certificate(std::path::Path::new(&data_dir), &config.name)
            .map_err(|e| ServerError::Start(e.to_string()))?;
        let settings = Settings {
            name: config.name,
            port: config.port,
            password: config.password.filter(|p| !p.is_empty()),
            welcome_text: config.welcome_text,
            max_users: config.max_users.max(1),
            channels: config
                .channels
                .into_iter()
                .map(|c| ChannelSpec { id: Some(c.id), parent: c.parent, name: c.name })
                .collect(),
            interfaces: config.interfaces,
            ..Default::default()
        };
        let handle = ServerHandle::start(settings, identity).map_err(|e| ServerError::Start(e.to_string()))?;
        Ok(Arc::new(Self {
            port: handle.port(),
            fingerprint: handle.certificate_fingerprint().to_string(),
            handle: Mutex::new(Some(handle)),
        }))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn certificate_fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    /// Addresses with their own sockets; with chosen interfaces, the only
    /// addresses the server answers on.
    pub fn listening_addresses(&self) -> Vec<String> {
        self.with(|h| h.listening_addresses().iter().map(ToString::to_string).collect()).unwrap_or_default()
    }

    pub fn status(&self) -> ServerStatus {
        self.with(|h| {
            let s = h.snapshot();
            ServerStatus {
                channels: s.channels.into_iter().map(|c| ChannelRow { id: c.id, parent: c.parent, name: c.name }).collect(),
                users: s
                    .users
                    .into_iter()
                    .map(|u| UserRow {
                        session: u.session,
                        name: u.name,
                        channel: u.channel,
                        talking: u.talking,
                        self_mute: u.self_mute,
                        self_deaf: u.self_deaf,
                        server_mute: u.server_mute,
                        server_deaf: u.server_deaf,
                        address: u.address,
                        client: u.client,
                        voice_over_udp: u.voice_over_udp,
                        voice_held_on_tcp: u.voice_held_on_tcp,
                        online_secs: u.online_secs,
                    })
                    .collect(),
            }
        })
        .unwrap_or(ServerStatus { channels: Vec::new(), users: Vec::new() })
    }

    pub fn kick(&self, session: u32, reason: String) -> bool {
        self.with(|h| h.kick(session, &reason)).unwrap_or(false)
    }

    pub fn set_server_mute(&self, session: u32, mute: bool) -> bool {
        self.with(|h| h.set_server_mute(session, mute)).unwrap_or(false)
    }

    pub fn set_server_deaf(&self, session: u32, deaf: bool) -> bool {
        self.with(|h| h.set_server_deaf(session, deaf)).unwrap_or(false)
    }

    pub fn move_user(&self, session: u32, channel: u32) -> bool {
        self.with(|h| h.move_user(session, channel)).unwrap_or(false)
    }

    pub fn add_channel(&self, parent: u32, name: String) -> Option<u32> {
        self.with(|h| h.add_channel(parent, &name)).flatten()
    }

    pub fn rename_channel(&self, id: u32, name: String) -> bool {
        self.with(|h| h.rename_channel(id, &name)).unwrap_or(false)
    }

    pub fn remove_channel(&self, id: u32) -> bool {
        self.with(|h| h.remove_channel(id)).unwrap_or(false)
    }

    pub fn broadcast_message(&self, text: String) {
        self.with(|h| h.broadcast_message(&text));
    }

    pub fn set_password(&self, password: Option<String>) {
        self.with(|h| h.set_password(password));
    }

    pub fn set_welcome_text(&self, text: String) {
        self.with(|h| h.set_welcome_text(&text));
    }

    /// Disconnects everyone and frees the port. The object is unusable after.
    pub fn stop(&self) {
        if let Some(mut h) = self.handle.lock().unwrap().take() {
            h.stop();
        }
    }
}

impl LocalServer {
    fn with<T>(&self, f: impl FnOnce(&ServerHandle) -> T) -> Option<T> {
        self.handle.lock().unwrap().as_ref().map(f)
    }
}
