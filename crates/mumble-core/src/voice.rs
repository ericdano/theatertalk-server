//! Voice-channel packets (UDP datagrams, or `UDPTunnel` payloads on TCP).
//!
//! Two wire formats exist, and the server's version decides which one is used:
//!
//! * **Legacy** (before 1.5): a header byte `type << 5 | target`, Mumble varints,
//!   and an Opus frame prefixed with a length/terminator varint.
//! * **Protobuf** (1.5 and later): a header byte (0 = audio, 1 = ping) followed by
//!   a `MumbleUDP.Audio` or `MumbleUDP.Ping` message.
//!
//! Only Opus is supported. Speex and CELT were superseded in 2013.

use prost::Message as _;

use crate::proto::udp as pb;
use crate::varint;

/// Largest voice packet before encryption (1020 bytes, so encrypted packets
/// fit in a 1024-byte buffer).
pub const MAX_PACKET_SIZE: usize = 1020;

/// Target 0: talk to the current channel.
pub const TARGET_NORMAL: u8 = 0;
/// Target 31: the server echoes audio back to the sender, for testing.
pub const TARGET_LOOPBACK: u8 = 31;

const LEGACY_TYPE_PING: u8 = 1;
const LEGACY_TYPE_OPUS: u8 = 4;
const PROTO_TYPE_AUDIO: u8 = 0;
const PROTO_TYPE_PING: u8 = 1;
const OPUS_TERMINATOR: u64 = 0x2000;
const OPUS_LENGTH_MASK: u64 = 0x1FFF;

/// Which packet format to use, from the server's version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Legacy,
    Protobuf,
}

/// Why audio arrived (from the server's point of view).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioContext {
    Normal,
    Shout,
    Whisper,
    Listen,
    Other(u32),
}

impl From<u32> for AudioContext {
    fn from(v: u32) -> Self {
        match v {
            0 => Self::Normal,
            1 => Self::Shout,
            2 => Self::Whisper,
            3 => Self::Listen,
            n => Self::Other(n),
        }
    }
}

impl AudioContext {
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Normal => 0,
            Self::Shout => 1,
            Self::Whisper => 2,
            Self::Listen => 3,
            Self::Other(n) => n,
        }
    }
}

/// Audio sent by the server.
#[derive(Debug, Clone, PartialEq)]
pub struct IncomingAudio {
    pub session: u32,
    pub context: AudioContext,
    /// Position of the first frame in the sender's stream, counted in 10 ms units.
    pub frame_number: u64,
    pub opus: Vec<u8>,
    pub is_terminator: bool,
    pub position: Option<[f32; 3]>,
    /// Server-requested gain factor; 1.0 when none was sent.
    pub volume_adjustment: f32,
}

/// Audio to send to the server.
#[derive(Debug, Clone, Copy)]
pub struct OutgoingAudio<'a> {
    /// 0 = normal, 1–30 = a registered `VoiceTarget`, 31 = loopback.
    pub target: u8,
    pub frame_number: u64,
    pub opus: &'a [u8],
    pub is_terminator: bool,
    pub position: Option<[f32; 3]>,
}

/// A UDP ping, echoed back by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ping {
    pub timestamp: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    Audio(IncomingAudio),
    Ping(Ping),
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum VoiceError {
    #[error("empty packet")]
    Empty,
    #[error("truncated packet")]
    Truncated,
    #[error("unsupported codec or packet type {0}")]
    Unsupported(u8),
    #[error("malformed protobuf: {0}")]
    Protobuf(String),
    #[error("Opus frame of {0} bytes is too large")]
    TooLarge(usize),
}

pub fn encode_audio(audio: &OutgoingAudio<'_>, format: Format) -> Result<Vec<u8>, VoiceError> {
    if audio.opus.len() as u64 > OPUS_LENGTH_MASK {
        return Err(VoiceError::TooLarge(audio.opus.len()));
    }
    let out = match format {
        Format::Legacy => {
            let mut out = Vec::with_capacity(audio.opus.len() + 16);
            out.push(LEGACY_TYPE_OPUS << 5 | (audio.target & 0x1F));
            varint::encode(audio.frame_number, &mut out);
            let mut header = audio.opus.len() as u64;
            if audio.is_terminator {
                header |= OPUS_TERMINATOR;
            }
            varint::encode(header, &mut out);
            out.extend_from_slice(audio.opus);
            if let Some(pos) = audio.position {
                for v in pos {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            out
        }
        Format::Protobuf => {
            let msg = pb::Audio {
                header: Some(pb::audio::Header::Target(audio.target as u32)),
                sender_session: 0,
                frame_number: audio.frame_number,
                opus_data: audio.opus.to_vec(),
                positional_data: audio.position.map(|p| p.to_vec()).unwrap_or_default(),
                volume_adjustment: 0.0,
                is_terminator: audio.is_terminator,
            };
            let mut out = Vec::with_capacity(msg.encoded_len() + 1);
            out.push(PROTO_TYPE_AUDIO);
            msg.encode(&mut out).expect("Vec has capacity");
            out
        }
    };
    if out.len() > MAX_PACKET_SIZE {
        return Err(VoiceError::TooLarge(audio.opus.len()));
    }
    Ok(out)
}

pub fn encode_ping(ping: Ping, format: Format) -> Vec<u8> {
    match format {
        Format::Legacy => {
            let mut out = vec![LEGACY_TYPE_PING << 5];
            varint::encode(ping.timestamp, &mut out);
            out
        }
        Format::Protobuf => {
            let msg = pb::Ping { timestamp: ping.timestamp, ..Default::default() };
            let mut out = vec![PROTO_TYPE_PING];
            msg.encode(&mut out).expect("Vec has capacity");
            out
        }
    }
}

/// Decodes a packet received from the server.
pub fn decode(buf: &[u8], format: Format) -> Result<Packet, VoiceError> {
    let (&header, rest) = buf.split_first().ok_or(VoiceError::Empty)?;
    match format {
        Format::Legacy => decode_legacy(header, rest),
        Format::Protobuf => match header {
            PROTO_TYPE_AUDIO => {
                let m = pb::Audio::decode(rest).map_err(|e| VoiceError::Protobuf(e.to_string()))?;
                let context = match m.header {
                    Some(pb::audio::Header::Context(c)) => c.into(),
                    _ => AudioContext::Normal,
                };
                let position = (m.positional_data.len() >= 3)
                    .then(|| [m.positional_data[0], m.positional_data[1], m.positional_data[2]]);
                Ok(Packet::Audio(IncomingAudio {
                    session: m.sender_session,
                    context,
                    frame_number: m.frame_number,
                    opus: m.opus_data,
                    is_terminator: m.is_terminator,
                    position,
                    volume_adjustment: if m.volume_adjustment == 0.0 { 1.0 } else { m.volume_adjustment },
                }))
            }
            PROTO_TYPE_PING => {
                let m = pb::Ping::decode(rest).map_err(|e| VoiceError::Protobuf(e.to_string()))?;
                Ok(Packet::Ping(Ping { timestamp: m.timestamp }))
            }
            other => Err(VoiceError::Unsupported(other)),
        },
    }
}

fn decode_legacy(header: u8, mut rest: &[u8]) -> Result<Packet, VoiceError> {
    let next_varint = |rest: &mut &[u8]| -> Result<u64, VoiceError> {
        let (v, used) = varint::decode(rest).ok_or(VoiceError::Truncated)?;
        *rest = &rest[used..];
        Ok(v)
    };
    match header >> 5 {
        LEGACY_TYPE_PING => Ok(Packet::Ping(Ping { timestamp: next_varint(&mut rest)? })),
        LEGACY_TYPE_OPUS => {
            let session = next_varint(&mut rest)? as u32;
            let frame_number = next_varint(&mut rest)?;
            let opus_header = next_varint(&mut rest)?;
            let len = (opus_header & OPUS_LENGTH_MASK) as usize;
            if rest.len() < len {
                return Err(VoiceError::Truncated);
            }
            let (opus, tail) = rest.split_at(len);
            let position = (tail.len() >= 12).then(|| {
                std::array::from_fn(|i| f32::from_le_bytes(tail[i * 4..i * 4 + 4].try_into().unwrap()))
            });
            // For incoming legacy audio, the target bits carry the context.
            Ok(Packet::Audio(IncomingAudio {
                session,
                context: ((header & 0x1F) as u32).into(),
                frame_number,
                opus: opus.to_vec(),
                is_terminator: opus_header & OPUS_TERMINATOR != 0,
                position,
                volume_adjustment: 1.0,
            }))
        }
        other => Err(VoiceError::Unsupported(other)),
    }
}

// ------------------------------------------------------------ server side

/// Audio as a client sends it (decoded by a server).
#[derive(Debug, Clone, PartialEq)]
pub struct ClientAudio {
    /// 0 = normal, 1–30 = a registered `VoiceTarget`, 31 = loopback.
    pub target: u8,
    pub frame_number: u64,
    pub opus: Vec<u8>,
    pub is_terminator: bool,
    pub position: Option<[f32; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientPacket {
    Audio(ClientAudio),
    Ping(Ping),
}

/// Decodes a packet received from a client, in the format the client's
/// version implies.
pub fn decode_from_client(buf: &[u8], format: Format) -> Result<ClientPacket, VoiceError> {
    let (&header, mut rest) = buf.split_first().ok_or(VoiceError::Empty)?;
    match format {
        Format::Legacy => {
            let mut next_varint = || -> Result<u64, VoiceError> {
                let (v, used) = varint::decode(rest).ok_or(VoiceError::Truncated)?;
                rest = &rest[used..];
                Ok(v)
            };
            match header >> 5 {
                LEGACY_TYPE_PING => Ok(ClientPacket::Ping(Ping { timestamp: next_varint()? })),
                LEGACY_TYPE_OPUS => {
                    let frame_number = next_varint()?;
                    let opus_header = next_varint()?;
                    let len = (opus_header & OPUS_LENGTH_MASK) as usize;
                    if rest.len() < len {
                        return Err(VoiceError::Truncated);
                    }
                    let (opus, tail) = rest.split_at(len);
                    let position = (tail.len() >= 12).then(|| {
                        std::array::from_fn(|i| f32::from_le_bytes(tail[i * 4..i * 4 + 4].try_into().unwrap()))
                    });
                    Ok(ClientPacket::Audio(ClientAudio {
                        target: header & 0x1F,
                        frame_number,
                        opus: opus.to_vec(),
                        is_terminator: opus_header & OPUS_TERMINATOR != 0,
                        position,
                    }))
                }
                other => Err(VoiceError::Unsupported(other)),
            }
        }
        Format::Protobuf => match header {
            PROTO_TYPE_AUDIO => {
                let m = pb::Audio::decode(rest).map_err(|e| VoiceError::Protobuf(e.to_string()))?;
                let target = match m.header {
                    Some(pb::audio::Header::Target(t)) => t.min(31) as u8,
                    _ => TARGET_NORMAL,
                };
                let position = (m.positional_data.len() >= 3)
                    .then(|| [m.positional_data[0], m.positional_data[1], m.positional_data[2]]);
                Ok(ClientPacket::Audio(ClientAudio {
                    target,
                    frame_number: m.frame_number,
                    opus: m.opus_data,
                    is_terminator: m.is_terminator,
                    position,
                }))
            }
            PROTO_TYPE_PING => {
                let m = pb::Ping::decode(rest).map_err(|e| VoiceError::Protobuf(e.to_string()))?;
                Ok(ClientPacket::Ping(Ping { timestamp: m.timestamp }))
            }
            other => Err(VoiceError::Unsupported(other)),
        },
    }
}

/// Encodes audio for one receiving client, in the format its version needs.
pub fn encode_for_client(audio: &IncomingAudio, format: Format) -> Result<Vec<u8>, VoiceError> {
    if audio.opus.len() as u64 > OPUS_LENGTH_MASK {
        return Err(VoiceError::TooLarge(audio.opus.len()));
    }
    let out = match format {
        Format::Legacy => {
            let mut out = Vec::with_capacity(audio.opus.len() + 24);
            out.push(LEGACY_TYPE_OPUS << 5 | (audio.context.as_u32() & 0x1F) as u8);
            varint::encode(audio.session as u64, &mut out);
            varint::encode(audio.frame_number, &mut out);
            let mut header = audio.opus.len() as u64;
            if audio.is_terminator {
                header |= OPUS_TERMINATOR;
            }
            varint::encode(header, &mut out);
            out.extend_from_slice(&audio.opus);
            if let Some(pos) = audio.position {
                for v in pos {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            out
        }
        Format::Protobuf => {
            let msg = pb::Audio {
                header: Some(pb::audio::Header::Context(audio.context.as_u32())),
                sender_session: audio.session,
                frame_number: audio.frame_number,
                opus_data: audio.opus.clone(),
                positional_data: audio.position.map(|p| p.to_vec()).unwrap_or_default(),
                volume_adjustment: if audio.volume_adjustment == 1.0 { 0.0 } else { audio.volume_adjustment },
                is_terminator: audio.is_terminator,
            };
            let mut out = Vec::with_capacity(msg.encoded_len() + 1);
            out.push(PROTO_TYPE_AUDIO);
            msg.encode(&mut out).expect("Vec has capacity");
            out
        }
    };
    Ok(out)
}

/// Turns a client-encoded packet into what the server would send back for
/// it. Only needed in tests: the server adds the sender's session.
#[cfg(test)]
fn as_server_echo(client_packet: &[u8], session: u32, format: Format) -> Vec<u8> {
    match format {
        Format::Legacy => {
            let mut out = vec![client_packet[0]];
            varint::encode(session as u64, &mut out);
            out.extend_from_slice(&client_packet[1..]);
            out
        }
        Format::Protobuf => {
            let mut m = pb::Audio::decode(&client_packet[1..]).unwrap();
            m.sender_session = session;
            m.header = Some(pb::audio::Header::Context(0));
            let mut out = vec![PROTO_TYPE_AUDIO];
            m.encode(&mut out).unwrap();
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_roundtrip_both_formats() {
        for format in [Format::Legacy, Format::Protobuf] {
            for (pos, term) in [(None, false), (Some([1.5, -2.0, 3.25]), true)] {
                let opus = vec![0xAB; 120];
                let out = OutgoingAudio { target: 0, frame_number: 4242, opus: &opus, is_terminator: term, position: pos };
                let encoded = encode_audio(&out, format).unwrap();
                let echoed = as_server_echo(&encoded, 7, format);
                let Packet::Audio(a) = decode(&echoed, format).unwrap() else { panic!("not audio") };
                assert_eq!(a.session, 7, "{format:?}");
                assert_eq!(a.frame_number, 4242);
                assert_eq!(a.opus, opus);
                assert_eq!(a.is_terminator, term);
                assert_eq!(a.position, pos);
                assert_eq!(a.context, AudioContext::Normal);
                assert_eq!(a.volume_adjustment, 1.0);
            }
        }
    }

    #[test]
    fn server_relay_roundtrip_both_formats() {
        for format in [Format::Legacy, Format::Protobuf] {
            for (pos, term, target) in [(None, false, TARGET_NORMAL), (Some([1.0, 2.0, 3.0]), true, TARGET_LOOPBACK)] {
                let opus = vec![0x5A; 90];
                let out = OutgoingAudio { target, frame_number: 77, opus: &opus, is_terminator: term, position: pos };
                let from_client = encode_audio(&out, format).unwrap();
                let ClientPacket::Audio(a) = decode_from_client(&from_client, format).unwrap() else { panic!() };
                assert_eq!((a.target, a.frame_number, a.is_terminator, a.position), (target, 77, term, pos));
                let relayed = IncomingAudio {
                    session: 9,
                    context: AudioContext::Normal,
                    frame_number: a.frame_number,
                    opus: a.opus,
                    is_terminator: a.is_terminator,
                    position: a.position,
                    volume_adjustment: 1.0,
                };
                let Packet::Audio(got) = decode(&encode_for_client(&relayed, format).unwrap(), format).unwrap() else {
                    panic!()
                };
                assert_eq!(got, relayed, "{format:?}");
            }
            let ping = encode_ping(Ping { timestamp: 99 }, format);
            assert_eq!(decode_from_client(&ping, format).unwrap(), ClientPacket::Ping(Ping { timestamp: 99 }));
        }
    }

    #[test]
    fn legacy_header_byte() {
        let opus = [1u8, 2, 3];
        let out = OutgoingAudio { target: TARGET_LOOPBACK, frame_number: 1, opus: &opus, is_terminator: true, position: None };
        let encoded = encode_audio(&out, Format::Legacy).unwrap();
        // 100_11111, seq 1, length 3 | terminator (0x2003 as a 2-byte varint), data.
        assert_eq!(encoded, [0x9F, 0x01, 0xA0, 0x03, 1, 2, 3]);
    }

    #[test]
    fn ping_roundtrip_both_formats() {
        for format in [Format::Legacy, Format::Protobuf] {
            let p = Ping { timestamp: 0x1234_5678_9ABC };
            assert_eq!(decode(&encode_ping(p, format), format).unwrap(), Packet::Ping(p));
        }
        assert_eq!(encode_ping(Ping { timestamp: 5 }, Format::Legacy), [0x20, 5]);
    }

    #[test]
    fn rejects_bad_packets() {
        assert_eq!(decode(&[], Format::Legacy), Err(VoiceError::Empty));
        assert_eq!(decode(&[0x40, 0], Format::Legacy), Err(VoiceError::Unsupported(2)));
        assert_eq!(decode(&[0x80, 1, 1, 10, 0], Format::Legacy), Err(VoiceError::Truncated));
        assert_eq!(decode(&[7], Format::Protobuf), Err(VoiceError::Unsupported(7)));
        let big = vec![0u8; 0x2000];
        let out = OutgoingAudio { target: 0, frame_number: 0, opus: &big, is_terminator: false, position: None };
        assert!(encode_audio(&out, Format::Legacy).is_err());
    }
}
