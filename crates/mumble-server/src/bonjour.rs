//! Announces the server on the local network as `_mumble._tcp`, so Mumble
//! clients (TheaterTalk's among them) list it without anyone typing an
//! address. Used where the system has no Bonjour of its own for us: the
//! headless server and Windows. The Mac app uses Apple's DNS-SD instead and
//! turns this off (`Settings::advertise`).

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};

const SERVICE_TYPE: &str = "_mumble._tcp.local.";

/// A running announcement. Dropping it says goodbye on the network, so
/// clients remove the server from their lists straight away.
pub struct Advertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertiser {
    /// Announces `name` on `port`, on the named network interfaces only
    /// (as `if-addrs` names them: `en0`, `Ethernet`), or on all of them
    /// when `interfaces` is empty.
    pub fn start(name: &str, port: u16, interfaces: &[String]) -> Result<Self, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        // Loopback is on by default; clients given 127.0.0.1 would connect
        // to themselves.
        daemon.disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])?;
        if !interfaces.is_empty() {
            daemon.disable_interface(IfKind::All)?;
            daemon.enable_interface(interfaces.iter().cloned().map(IfKind::Name).collect::<Vec<_>>())?;
        }
        // IPv4 only. Answers go out per socket, and an answer from an IPv6
        // socket carries only IPv6 addresses: Android (NsdManager) resolves
        // the service from whichever answer comes first, and TheaterTalk for
        // Android, which connects by IPv4, then dropped the server. Phones on
        // the show's network all reach it by IPv4; it still accepts IPv6.
        daemon.disable_interface(IfKind::IPv6)?;
        let info = ServiceInfo::new(SERVICE_TYPE, name, &host_name(name), (), port, None)?.enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        daemon.register(info)?;
        tracing::info!(%name, port, "announced on the local network (Bonjour)");
        Ok(Self { daemon, fullname })
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        // The goodbye goes out from the daemon's thread. Wait for it
        // (briefly): a process that exits first never sends it, and clients
        // would list the server until their caches expire.
        if let Ok(done) = self.daemon.unregister(&self.fullname) {
            let _ = done.recv_timeout(std::time::Duration::from_secs(1));
        }
        let _ = self.daemon.shutdown();
    }
}

/// A host name for the announcement's address records, e.g.
/// `theatertalk-3f9a.local.`. It is answered by this announcer alone, so it
/// must not be the computer's own name, which the system may also answer;
/// the random part keeps two servers on one network apart.
fn host_name(name: &str) -> String {
    let mut label: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    label.truncate(40);
    if label.is_empty() {
        label = "theatertalk".into();
    }
    let mut suffix = [0u8; 2];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut suffix);
    format!("{label}-{:02x}{:02x}.local.", suffix[0], suffix[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_are_dns_labels() {
        let h = host_name("Stage Crew (Main)");
        assert!(h.starts_with("stage-crew-main-"), "{h}");
        assert!(h.ends_with(".local."), "{h}");
        assert_eq!(h.len(), "stage-crew-main-0000.local.".len(), "{h}");
        assert!(host_name("!!!").starts_with("theatertalk-"));
    }
}
