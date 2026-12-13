//! Mumble protocol core shared by the clients and the server.
//!
//! This crate holds everything that does not depend on the platform: the TLS
//! control channel, the encrypted UDP voice channel with TCP fallback, the
//! server state model, and client certificates. It has no UI and no audio
//! device code; the app layer supplies those.

pub mod cert;
pub mod client;
pub mod control;
pub mod crypt;
pub mod server_ping;
pub mod state;
pub mod text;
pub mod varint;
pub mod version;
pub mod voice;

/// Generated protobuf types.
pub mod proto {
    /// Control-channel messages (`Mumble.proto`).
    pub mod mumble {
        include!(concat!(env!("OUT_DIR"), "/mumble_proto.rs"));
    }
    /// 1.5+ voice-channel messages (`MumbleUDP.proto`).
    pub mod udp {
        include!(concat!(env!("OUT_DIR"), "/mumble_udp.rs"));
    }
}

pub use cert::Identity;
pub use client::{AudioFrame, Client, ConnectOptions, Error, Event, VoiceTransport};
pub use server_ping::ServerInfo;
pub use state::{Channel, ServerState, User, perm};
pub use version::Version;
