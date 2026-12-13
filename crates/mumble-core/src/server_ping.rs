//! Asking a server for its user count and ping time without connecting,
//! for the favourites and public server lists.
//!
//! This is the unencrypted UDP "extended ping". Like the desktop client's
//! server list, a query sends it in both formats, because the server's
//! version is not known beforehand:
//!
//! - Legacy (before 1.5): 12 bytes, four zero bytes and an 8-byte
//!   timestamp. The reply has 24 bytes: the server version (v1, big-endian),
//!   the timestamp echoed unchanged, then the user count, maximum users and
//!   maximum bandwidth per user (big-endian `u32`s).
//! - Protobuf (1.5+): header byte `1`, then `MumbleUDP.Ping` with
//!   `request_extended_information` set. The reply fills in the
//!   `server_version_v2`, `user_count`, `max_user_count` and
//!   `max_bandwidth_per_user` fields.
//!
//! Servers can turn these replies off (`allowping=false`); a query then
//! times out.

use std::hash::{BuildHasher, RandomState};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use prost::Message;
use tokio::net::UdpSocket;
use tokio::time::{interval, timeout};

use crate::Version;
use crate::proto::udp as pbu;

const LEGACY_REQUEST_LEN: usize = 12;
const LEGACY_REPLY_LEN: usize = 24;
const PROTOBUF_PING: u8 = 1;
const RESEND_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerInfo {
    pub version: Version,
    /// Connected users, not counting bots on servers that track them.
    pub users: u32,
    pub max_users: u32,
    /// Bits per second each client may send.
    pub max_bandwidth: u32,
    pub ping: Duration,
}

/// The request in the legacy format.
pub fn encode_legacy_request(timestamp: u64) -> [u8; LEGACY_REQUEST_LEN] {
    let mut out = [0u8; LEGACY_REQUEST_LEN];
    // The server echoes these bytes as they are, so their order is ours to pick.
    out[4..].copy_from_slice(&timestamp.to_le_bytes());
    out
}

/// The request in the 1.5+ protobuf format.
pub fn encode_protobuf_request(timestamp: u64) -> Vec<u8> {
    let mut out = vec![PROTOBUF_PING];
    pbu::Ping { timestamp, request_extended_information: true, ..Default::default() }.encode(&mut out).unwrap();
    out
}

/// A reply without the round-trip time, which only the caller can know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reply {
    pub timestamp: u64,
    pub version: Version,
    pub users: u32,
    pub max_users: u32,
    pub max_bandwidth: u32,
}

/// Decodes a reply in either format.
pub fn decode_reply(buf: &[u8]) -> Option<Reply> {
    if buf.len() == LEGACY_REPLY_LEN {
        let be = |i: usize| u32::from_be_bytes(buf[i..i + 4].try_into().unwrap());
        return Some(Reply {
            version: Version::from_v1(be(0)),
            timestamp: u64::from_le_bytes(buf[4..12].try_into().unwrap()),
            users: be(12),
            max_users: be(16),
            max_bandwidth: be(20),
        });
    }
    if buf.first() != Some(&PROTOBUF_PING) {
        return None;
    }
    let m = pbu::Ping::decode(&buf[1..]).ok()?;
    // A reply without version information is a plain echo, not an answer.
    (m.server_version_v2 != 0).then(|| Reply {
        timestamp: m.timestamp,
        version: Version::from_v2(m.server_version_v2),
        users: m.user_count,
        max_users: m.max_user_count,
        max_bandwidth: m.max_bandwidth_per_user,
    })
}

/// What a server reports to an unauthenticated server-list ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerStatus {
    pub version: Version,
    pub users: u32,
    pub max_users: u32,
    pub max_bandwidth: u32,
}

/// Server side: if `buf` is a server-list ping (legacy 12-byte or protobuf
/// with `request_extended_information`), returns the reply to send back.
/// Anything else (such as encrypted voice) returns `None`.
pub fn answer_request(buf: &[u8], status: &ServerStatus) -> Option<Vec<u8>> {
    if buf.len() == LEGACY_REQUEST_LEN && buf[..4] == [0, 0, 0, 0] {
        let mut out = Vec::with_capacity(LEGACY_REPLY_LEN);
        out.extend_from_slice(&status.version.to_v1().to_be_bytes());
        out.extend_from_slice(&buf[4..12]);
        out.extend_from_slice(&status.users.to_be_bytes());
        out.extend_from_slice(&status.max_users.to_be_bytes());
        out.extend_from_slice(&status.max_bandwidth.to_be_bytes());
        return Some(out);
    }
    if buf.first() != Some(&PROTOBUF_PING) {
        return None;
    }
    let m = pbu::Ping::decode(&buf[1..]).ok()?;
    if !m.request_extended_information {
        return None;
    }
    let mut out = vec![PROTOBUF_PING];
    pbu::Ping {
        timestamp: m.timestamp,
        server_version_v2: status.version.to_v2(),
        user_count: status.users,
        max_user_count: status.max_users,
        max_bandwidth_per_user: status.max_bandwidth,
        ..Default::default()
    }
    .encode(&mut out)
    .ok()?;
    Some(out)
}

#[derive(Debug, thiserror::Error)]
pub enum PingError {
    #[error("could not resolve {0}")]
    Resolve(String),
    #[error("no reply (the server may be down or may not answer pings)")]
    Timeout,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Pings `host:port` and waits up to `wait` for a reply, resending every
/// second in case a packet was lost.
pub async fn query(host: &str, port: u16, wait: Duration) -> Result<ServerInfo, PingError> {
    let addr = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| PingError::Resolve(format!("{host}:{port} ({e})")))?
        .next()
        .ok_or_else(|| PingError::Resolve(format!("{host}:{port}")))?;
    query_addr(addr, wait).await
}

pub async fn query_addr(addr: SocketAddr, wait: Duration) -> Result<ServerInfo, PingError> {
    let local: SocketAddr = if addr.is_ipv4() { "0.0.0.0:0".parse().unwrap() } else { "[::]:0".parse().unwrap() };
    let sock = UdpSocket::bind(local).await?;
    sock.connect(addr).await?;

    // Like the desktop client, scramble the timestamp so a server cannot
    // fake a better ping by answering with a later one.
    let key = RandomState::new().hash_one(addr);
    let start = Instant::now();
    let mut resend = interval(RESEND_EVERY);
    let mut buf = [0u8; 256];

    timeout(wait, async {
        loop {
            tokio::select! {
                _ = resend.tick() => {
                    let ts = start.elapsed().as_micros() as u64 ^ key;
                    // Errors such as "port unreachable" are retried until the timeout.
                    let _ = sock.send(&encode_legacy_request(ts)).await;
                    let _ = sock.send(&encode_protobuf_request(ts)).await;
                }
                r = sock.recv(&mut buf) => {
                    let Ok(n) = r else { continue };
                    let Some(reply) = decode_reply(&buf[..n]) else { continue };
                    let sent = Duration::from_micros(reply.timestamp ^ key);
                    let now = start.elapsed();
                    if sent > now {
                        continue; // not our timestamp
                    }
                    return ServerInfo {
                        version: reply.version,
                        users: reply.users,
                        max_users: reply.max_users,
                        max_bandwidth: reply.max_bandwidth,
                        ping: now - sent,
                    };
                }
            }
        }
    })
    .await
    .map_err(|_| PingError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_answers_both_request_formats() {
        let status = ServerStatus { version: Version::new(1, 5, 0), users: 3, max_users: 50, max_bandwidth: 72_000 };
        for req in [encode_legacy_request(0xDEAD_BEEF).to_vec(), encode_protobuf_request(0xDEAD_BEEF)] {
            let reply = decode_reply(&answer_request(&req, &status).unwrap()).unwrap();
            assert_eq!(reply.timestamp, 0xDEAD_BEEF);
            assert_eq!(reply.version, status.version);
            assert_eq!((reply.users, reply.max_users, reply.max_bandwidth), (3, 50, 72_000));
        }
        // An encrypted voice packet is not a ping.
        assert!(answer_request(&[0x17, 1, 2, 3, 4, 5], &status).is_none());
    }

    #[test]
    fn legacy_round_trip() {
        let req = encode_legacy_request(0x0102_0304_0506_0708);
        assert_eq!(&req[..4], &[0; 4]);

        // What a server sends back: version 1.4.287 clamps to 1.4.255 in v1.
        let mut reply = Vec::new();
        reply.extend_from_slice(&Version::new(1, 4, 255).to_v1().to_be_bytes());
        reply.extend_from_slice(&req[4..]);
        for v in [3u32, 100, 72000] {
            reply.extend_from_slice(&v.to_be_bytes());
        }
        assert_eq!(
            decode_reply(&reply),
            Some(Reply {
                timestamp: 0x0102_0304_0506_0708,
                version: Version::new(1, 4, 255),
                users: 3,
                max_users: 100,
                max_bandwidth: 72000,
            })
        );
    }

    #[test]
    fn protobuf_round_trip() {
        let req = encode_protobuf_request(42);
        assert_eq!(req[0], 1);
        let m = pbu::Ping::decode(&req[1..]).unwrap();
        assert!(m.request_extended_information);

        // A plain echo without server information is not a reply.
        assert_eq!(decode_reply(&req), None);

        let mut reply = vec![1];
        pbu::Ping {
            timestamp: 42,
            request_extended_information: false,
            server_version_v2: Version::new(1, 6, 1).to_v2(),
            user_count: 5,
            max_user_count: 50,
            max_bandwidth_per_user: 558000,
        }
        .encode(&mut reply)
        .unwrap();
        let r = decode_reply(&reply).unwrap();
        assert_eq!((r.timestamp, r.version, r.users, r.max_users), (42, Version::new(1, 6, 1), 5, 50));
    }

    #[test]
    fn garbage_is_ignored() {
        assert_eq!(decode_reply(&[]), None);
        assert_eq!(decode_reply(&[0x20, 1, 2]), None);
        assert_eq!(decode_reply(&[1, 0xff, 0xff]), None);
    }

    /// Answers like a Murmur server of `version`.
    async fn fake_responder(version: Version, protobuf_only: bool) -> SocketAddr {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 256];
            while let Ok((n, from)) = sock.recv_from(&mut buf).await {
                let reply = if n == LEGACY_REQUEST_LEN && buf[..4] == [0; 4] {
                    if protobuf_only {
                        continue;
                    }
                    let mut r = version.to_v1().to_be_bytes().to_vec();
                    r.extend_from_slice(&buf[4..12]);
                    for v in [2u32, 10, 40000] {
                        r.extend_from_slice(&v.to_be_bytes());
                    }
                    r
                } else if buf[0] == PROTOBUF_PING {
                    let m = pbu::Ping::decode(&buf[1..n]).unwrap();
                    let mut r = vec![PROTOBUF_PING];
                    pbu::Ping {
                        timestamp: m.timestamp,
                        server_version_v2: version.to_v2(),
                        user_count: 2,
                        max_user_count: 10,
                        max_bandwidth_per_user: 40000,
                        ..Default::default()
                    }
                    .encode(&mut r)
                    .unwrap();
                    r
                } else {
                    continue;
                };
                let _ = sock.send_to(&reply, from).await;
            }
        });
        addr
    }

    #[tokio::test]
    async fn query_either_format() {
        for (version, protobuf_only) in [(Version::new(1, 4, 0), false), (Version::new(1, 6, 0), true)] {
            let addr = fake_responder(version, protobuf_only).await;
            let info = query_addr(addr, Duration::from_secs(3)).await.unwrap();
            assert_eq!((info.version, info.users, info.max_users, info.max_bandwidth), (version, 2, 10, 40000));
            assert!(info.ping < Duration::from_secs(1));
        }
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let r = query_addr(addr, Duration::from_millis(300)).await;
        assert!(matches!(r, Err(PingError::Timeout)), "{r:?}");
        drop(sock);
    }
}
