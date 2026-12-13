//! The TCP control channel: message framing and typed messages.
//!
//! Every message on the TLS stream is a 6-byte header (big-endian `u16`
//! type, big-endian `u32` payload length) followed by the payload. The payload
//! is a protobuf message, except for `UDPTunnel` (type 1), whose payload is a raw
//! voice packet.

use prost::Message as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::proto::mumble as pb;

/// Largest payload we accept. The server caps messages well below this; it
/// stops a misbehaving peer from making us allocate gigabytes.
pub const MAX_PAYLOAD: u32 = 8 * 1024 * 1024;

macro_rules! control_messages {
    ($($name:ident = $id:literal),* $(,)?) => {
        /// A message on the control channel.
        #[derive(Debug, Clone, PartialEq)]
        pub enum ControlMessage {
            /// A voice packet tunnelled over TCP (same bytes as a UDP packet,
            /// unencrypted).
            UdpTunnel(Vec<u8>),
            $($name(pb::$name),)*
            /// A message type this client does not know. Kept so it can be
            /// logged; never an error.
            Unknown { kind: u16, payload: Vec<u8> },
        }

        impl ControlMessage {
            pub fn kind(&self) -> u16 {
                match self {
                    ControlMessage::UdpTunnel(_) => 1,
                    $(ControlMessage::$name(_) => $id,)*
                    ControlMessage::Unknown { kind, .. } => *kind,
                }
            }

            pub fn encode_payload(&self) -> Vec<u8> {
                match self {
                    ControlMessage::UdpTunnel(p) => p.clone(),
                    $(ControlMessage::$name(m) => m.encode_to_vec(),)*
                    ControlMessage::Unknown { payload, .. } => payload.clone(),
                }
            }

            pub fn decode(kind: u16, payload: &[u8]) -> Result<Self, prost::DecodeError> {
                Ok(match kind {
                    1 => ControlMessage::UdpTunnel(payload.to_vec()),
                    $($id => ControlMessage::$name(pb::$name::decode(payload)?),)*
                    _ => ControlMessage::Unknown { kind, payload: payload.to_vec() },
                })
            }
        }

        $(
            impl From<pb::$name> for ControlMessage {
                fn from(m: pb::$name) -> Self {
                    ControlMessage::$name(m)
                }
            }
        )*
    };
}

// Numbering from `MumbleProtocol.h` in the desktop client.
control_messages! {
    Version = 0,
    Authenticate = 2,
    Ping = 3,
    Reject = 4,
    ServerSync = 5,
    ChannelRemove = 6,
    ChannelState = 7,
    UserRemove = 8,
    UserState = 9,
    BanList = 10,
    TextMessage = 11,
    PermissionDenied = 12,
    Acl = 13,
    QueryUsers = 14,
    CryptSetup = 15,
    ContextActionModify = 16,
    ContextAction = 17,
    UserList = 18,
    VoiceTarget = 19,
    PermissionQuery = 20,
    CodecVersion = 21,
    UserStats = 22,
    RequestBlob = 23,
    ServerConfig = 24,
    SuggestConfig = 25,
    PluginDataTransmission = 26,
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("message of {0} bytes exceeds the limit")]
    TooLarge(u32),
    #[error("malformed message of type {kind}: {source}")]
    Decode {
        kind: u16,
        #[source]
        source: prost::DecodeError,
    },
}

/// Encodes a message with its header.
pub fn encode_frame(msg: &ControlMessage) -> Vec<u8> {
    let payload = msg.encode_payload();
    let mut out = Vec::with_capacity(6 + payload.len());
    out.extend_from_slice(&msg.kind().to_be_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

pub async fn write_message<W: AsyncWrite + Unpin>(w: &mut W, msg: &ControlMessage) -> Result<(), FrameError> {
    w.write_all(&encode_frame(msg)).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_message<R: AsyncRead + Unpin>(r: &mut R) -> Result<ControlMessage, FrameError> {
    let mut header = [0u8; 6];
    r.read_exact(&mut header).await?;
    let kind = u16::from_be_bytes([header[0], header[1]]);
    let len = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    if len > MAX_PAYLOAD {
        return Err(FrameError::TooLarge(len));
    }
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload).await?;
    ControlMessage::decode(kind, &payload).map_err(|source| FrameError::Decode { kind, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frame_roundtrip() {
        let msgs = vec![
            ControlMessage::Version(pb::Version {
                version_v1: Some(0x0001_0500),
                version_v2: Some(crate::version::Version::new(1, 5, 0).to_v2()),
                release: Some("test".into()),
                os: None,
                os_version: None,
            }),
            ControlMessage::UdpTunnel(vec![0x80, 1, 2, 3]),
            ControlMessage::Ping(pb::Ping { timestamp: Some(42), ..Default::default() }),
            ControlMessage::Unknown { kind: 999, payload: vec![9, 9] },
        ];
        let mut buf = Vec::new();
        for m in &msgs {
            write_message(&mut buf, m).await.unwrap();
        }
        let mut cursor = std::io::Cursor::new(buf);
        for m in &msgs {
            assert_eq!(&read_message(&mut cursor).await.unwrap(), m);
        }
    }

    #[test]
    fn header_layout() {
        let frame = encode_frame(&ControlMessage::UdpTunnel(vec![0xAA; 3]));
        assert_eq!(frame, [0, 1, 0, 0, 0, 3, 0xAA, 0xAA, 0xAA]);
    }

    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let mut frame = vec![0u8, 3];
        frame.extend_from_slice(&(MAX_PAYLOAD + 1).to_be_bytes());
        let err = read_message(&mut std::io::Cursor::new(frame)).await.unwrap_err();
        assert!(matches!(err, FrameError::TooLarge(_)));
    }
}
