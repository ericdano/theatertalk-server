//! The UDP sockets: server-list pings, voice pings and voice.
//!
//! Besides the wildcard socket, one socket is bound to each of the
//! machine's own addresses. A Mac on both Ethernet and Wi-Fi has two
//! addresses on the same network; replies from the wildcard socket would
//! leave from whichever one the routing table prefers, and clients ignore
//! voice that comes from an address other than the one they sent to. A
//! socket bound to the address the client used always answers from it.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mumble_core::server_ping;
use mumble_core::voice::{self, ClientPacket};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::state::Inner;

/// How often to look for new local addresses (DHCP, a cable plugged in).
const RESCAN: Duration = Duration::from_secs(10);

pub struct UdpSockets {
    port: u16,
    bound: Mutex<HashMap<IpAddr, tokio::task::AbortHandle>>,
    shared: Arc<Mutex<Inner>>,
    shutdown: watch::Receiver<bool>,
}

impl UdpSockets {
    /// Serves `wildcard` and a socket per local address. Must be called
    /// inside the server's runtime.
    pub fn start(wildcard: UdpSocket, port: u16, shared: Arc<Mutex<Inner>>, shutdown: watch::Receiver<bool>) -> Arc<Self> {
        let me = Arc::new(Self { port, bound: Mutex::default(), shared: shared.clone(), shutdown: shutdown.clone() });
        tokio::spawn(run(Arc::new(wildcard), shared, shutdown.clone()));
        me.scan();
        let weak = Arc::downgrade(&me);
        let mut stop = shutdown;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(RESCAN);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = stop.changed() => return,
                }
                let Some(me) = weak.upgrade() else { return };
                me.scan();
            }
        });
        me
    }

    /// Binds new local addresses and closes sockets for addresses that
    /// went away (temporary IPv6 addresses rotate daily).
    fn scan(&self) {
        let list: Vec<IpAddr> = match if_addrs::get_if_addrs() {
            Ok(list) => list.into_iter().map(|i| i.ip().to_canonical()).collect(),
            Err(e) => {
                tracing::debug!("listing local addresses: {e}");
                return;
            }
        };
        self.bound.lock().unwrap().retain(|ip, task| {
            let keep = list.contains(ip);
            if !keep {
                tracing::debug!(%ip, "UDP closed");
                task.abort();
            }
            keep
        });
        list.into_iter().for_each(|ip| self.ensure(ip));
    }

    /// Binds a socket to `ip` (a local address) unless one exists.
    pub fn ensure(&self, ip: IpAddr) {
        let ip = ip.to_canonical();
        if ip.is_unspecified() || matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()) {
            return; // link-local IPv6 needs a scope id; the wildcard socket serves it
        }
        let mut bound = self.bound.lock().unwrap();
        if bound.contains_key(&ip) {
            return;
        }
        match bind_to(SocketAddr::new(ip, self.port)) {
            Ok(sock) => {
                tracing::debug!(%ip, "UDP bound");
                let task = tokio::spawn(run(Arc::new(sock), self.shared.clone(), self.shutdown.clone()));
                bound.insert(ip, task.abort_handle());
            }
            Err(e) => tracing::debug!(%ip, "UDP bind: {e}"),
        }
    }
}

fn bind_to(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    // Shares the port with the wildcard socket.
    s.set_reuse_address(true)?;
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    s.bind(&addr.into())?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

pub async fn run(sock: Arc<UdpSocket>, shared: Arc<Mutex<Inner>>, mut shutdown: watch::Receiver<bool>) {
    let mut buf = vec![0u8; 2048];
    loop {
        let (n, from) = tokio::select! {
            r = sock.recv_from(&mut buf) => match r {
                Ok(r) => r,
                // ICMP errors from earlier sends surface here; they are not fatal.
                Err(e) => {
                    tracing::debug!("UDP receive: {e}");
                    continue;
                }
            },
            _ = shutdown.changed() => return,
        };
        let data = &buf[..n];

        // Server-list pings are unencrypted and come from anyone.
        let status = shared.lock().unwrap().ping_status();
        if let Some(reply) = server_ping::answer_request(data, &status) {
            let _ = sock.send_to(&reply, from).await;
            continue;
        }

        let sends = {
            let mut inner = shared.lock().unwrap();
            let Some((session, plain)) = inner.decrypt_udp(from, data) else { continue };
            let Some(peer) = inner.peers.get_mut(&session) else { continue };
            peer.udp_ok = true;
            peer.udp_sock = Some(sock.clone());
            match voice::decode_from_client(&plain, peer.format()) {
                // Voice pings are echoed back as they came.
                Ok(ClientPacket::Ping(_)) => peer.crypt.encrypt(&plain).map(|e| vec![(sock.clone(), from, e)]).unwrap_or_default(),
                Ok(ClientPacket::Audio(a)) => inner.route_audio(session, a),
                Err(e) => {
                    tracing::debug!(session, "bad voice packet: {e}");
                    Vec::new()
                }
            }
        };
        for (out, addr, d) in sends {
            let _ = out.send_to(&d, addr).await;
        }
    }
}
