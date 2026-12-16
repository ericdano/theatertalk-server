//! Headless server for testing: `mumble-server --name "Test" --channel Games`.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use mumble_server::{ChannelSpec, ServerHandle, Settings, load_or_create_certificate};

#[derive(Parser, Debug)]
#[command(version, about = "TheaterTalk Server without the app: a small Mumble-protocol server for local networks")]
struct Args {
    #[arg(long, default_value = "TheaterTalk")]
    name: String,
    #[arg(long, default_value_t = mumble_server::DEFAULT_PORT)]
    port: u16,
    #[arg(long)]
    password: Option<String>,
    #[arg(long, default_value = "")]
    welcome: String,
    /// A channel under the root (repeatable).
    #[arg(long = "channel")]
    channels: Vec<String>,
    /// Serve only on this network interface, e.g. en0 (repeatable; default: all).
    #[arg(long = "interface")]
    interfaces: Vec<String>,
    /// Move a client's voice from UDP to TCP for a while when it loses more
    /// than this percentage of packets (0: never).
    #[arg(long, default_value_t = 3.0)]
    tcp_fallback_loss: f32,
    /// Where the server certificate is kept.
    #[arg(long, default_value = "~/.theatertalk-server")]
    data_dir: String,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let a = Args::parse();
    let dir = match a.data_dir.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var("HOME")?).join(rest),
        None => PathBuf::from(&a.data_dir),
    };
    let identity = load_or_create_certificate(&dir, &a.name)?;
    let settings = Settings {
        name: a.name,
        port: a.port,
        password: a.password,
        welcome_text: a.welcome,
        channels: a.channels.into_iter().map(|name| ChannelSpec { id: None, parent: 0, name }).collect(),
        interfaces: a.interfaces,
        tcp_fallback_loss: a.tcp_fallback_loss / 100.0,
        ..Default::default()
    };
    let settings_interfaces_empty = settings.interfaces.is_empty();
    let server = ServerHandle::start(settings, identity)?;
    println!("Listening on port {} (certificate SHA-256 {})", server.port(), server.certificate_fingerprint());
    if !settings_interfaces_empty {
        let addrs: Vec<String> = server.listening_addresses().iter().map(ToString::to_string).collect();
        println!("Only on: {}", addrs.join(", "));
    }
    println!("Press Ctrl-C to stop.");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(5));
        let s = server.snapshot();
        tracing::debug!(users = s.users.len(), "status");
    }
}
