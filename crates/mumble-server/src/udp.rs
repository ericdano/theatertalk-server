//! Serving one UDP socket: server-list pings, voice pings and voice. The
//! sockets themselves are managed in `net.rs`.

use std::sync::{Arc, Mutex};

use mumble_core::server_ping;
use mumble_core::voice::{self, ClientPacket};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::state::Inner;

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
            let Some((session, plain)) = inner.decrypt_udp(from, data) else {
                tracing::debug!(%from, len = data.len(), known = inner.udp_owner.contains_key(&from), "UDP packet did not decrypt");
                continue;
            };
            let Some(peer) = inner.peers.get_mut(&session) else { continue };
            // A client kept on TCP for losing packets still pings over UDP;
            // that must not move it back.
            if !peer.udp_ok && !peer.loss.forced() {
                tracing::info!(user = %peer.name, %from, local = ?sock.local_addr().ok(), "voice -> UDP");
                peer.udp_ok = true;
            }
            peer.udp_sock = Some(sock.clone());
            match voice::decode_from_client(&plain, peer.format()) {
                // Voice pings are echoed back as they came, except while the
                // client is kept on TCP: a client that hears no UDP pongs
                // tunnels its voice (TheaterTalk's client after 12 s).
                Ok(ClientPacket::Ping(_)) if peer.loss.forced() => Vec::new(),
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
