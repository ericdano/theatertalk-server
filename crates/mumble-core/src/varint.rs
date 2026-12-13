//! Mumble's variable-length integer encoding, used by the legacy (pre-1.5)
//! UDP voice packet format.
//!
//! This is *not* protobuf's varint. The length is given by a prefix in the
//! first byte and the value follows big-endian. Ported from
//! `PacketDataStream.h` in the desktop client.

/// Appends the encoding of `value` to `out`.
///
/// Values with the top bit set whose bitwise complement fits in 32 bits are
/// treated as negative numbers (two's complement), as in the reference code.
pub fn encode(value: u64, out: &mut Vec<u8>) {
    let mut i = value;
    if (i & 0x8000_0000_0000_0000) != 0 && !i < 0x1_0000_0000 {
        i = !i;
        if i <= 0x3 {
            out.push(0xFC | i as u8);
            return;
        }
        out.push(0xF8);
    }
    if i < 0x80 {
        out.push(i as u8);
    } else if i < 0x4000 {
        out.extend_from_slice(&[(i >> 8) as u8 | 0x80, i as u8]);
    } else if i < 0x20_0000 {
        out.extend_from_slice(&[(i >> 16) as u8 | 0xC0, (i >> 8) as u8, i as u8]);
    } else if i < 0x1000_0000 {
        out.extend_from_slice(&[(i >> 24) as u8 | 0xE0, (i >> 16) as u8, (i >> 8) as u8, i as u8]);
    } else if i < 0x1_0000_0000 {
        out.push(0xF0);
        out.extend_from_slice(&(i as u32).to_be_bytes());
    } else {
        out.push(0xF4);
        out.extend_from_slice(&i.to_be_bytes());
    }
}

/// Decodes one varint from the start of `buf`, returning the value and the
/// number of bytes consumed. Returns `None` on truncated or malformed input.
pub fn decode(buf: &[u8]) -> Option<(u64, usize)> {
    decode_inner(buf, 0)
}

fn decode_inner(buf: &[u8], depth: usize) -> Option<(u64, usize)> {
    let v = *buf.first()? as u64;
    let take = |n: usize| -> Option<u64> {
        let bytes = buf.get(1..1 + n)?;
        Some(bytes.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64))
    };

    if v & 0x80 == 0x00 {
        Some((v & 0x7F, 1))
    } else if v & 0xC0 == 0x80 {
        Some(((v & 0x3F) << 8 | take(1)?, 2))
    } else if v & 0xF0 == 0xF0 {
        match v & 0xFC {
            0xF0 => Some((take(4)?, 5)),
            0xF4 => Some((take(8)?, 9)),
            0xF8 => {
                // A negative number: a nested varint holding its complement.
                // The reference implementation caps recursion the same way.
                if depth >= 8 {
                    return None;
                }
                let (inner, used) = decode_inner(&buf[1..], depth + 1)?;
                Some((!inner, used + 1))
            }
            0xFC => Some((!(v & 0x03), 1)),
            _ => None,
        }
    } else if v & 0xF0 == 0xE0 {
        Some(((v & 0x0F) << 24 | take(3)?, 4))
    } else if v & 0xE0 == 0xC0 {
        Some(((v & 0x1F) << 16 | take(2)?, 3))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(v: u64) -> usize {
        let mut buf = Vec::new();
        encode(v, &mut buf);
        let (decoded, used) = decode(&buf).expect("decodes");
        assert_eq!(decoded, v, "value {v:#x}");
        assert_eq!(used, buf.len());
        buf.len()
    }

    #[test]
    fn sizes_match_reference_boundaries() {
        assert_eq!(roundtrip(0), 1);
        assert_eq!(roundtrip(0x7F), 1);
        assert_eq!(roundtrip(0x80), 2);
        assert_eq!(roundtrip(0x3FFF), 2);
        assert_eq!(roundtrip(0x4000), 3);
        assert_eq!(roundtrip(0x1F_FFFF), 3);
        assert_eq!(roundtrip(0x20_0000), 4);
        assert_eq!(roundtrip(0x0FFF_FFFF), 4);
        assert_eq!(roundtrip(0x1000_0000), 5);
        assert_eq!(roundtrip(0xFFFF_FFFF), 5);
        assert_eq!(roundtrip(0x1_0000_0000), 9);
        assert_eq!(roundtrip(0x7FFF_FFFF_FFFF_FFFF), 9);
    }

    #[test]
    fn negative_numbers() {
        assert_eq!(roundtrip(-1i64 as u64), 1);
        assert_eq!(roundtrip(-4i64 as u64), 1);
        assert_eq!(roundtrip(-5i64 as u64), 2);
        assert_eq!(roundtrip(-100_000i64 as u64), 4);
    }

    #[test]
    fn known_encodings() {
        let mut buf = Vec::new();
        encode(0x1234, &mut buf);
        assert_eq!(buf, [0x92, 0x34]);
    }

    #[test]
    fn truncated_input_is_rejected() {
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&[0x92]), None);
        assert_eq!(decode(&[0xF0, 1, 2, 3]), None);
        assert_eq!(decode(&[0xF8; 16]), None);
    }
}
