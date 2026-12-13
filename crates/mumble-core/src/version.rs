//! Mumble version numbers in both wire formats.

/// A Mumble protocol version (major.minor.patch).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl Version {
    /// The first version whose UDP packets are protobuf-encoded.
    pub const PROTOBUF_UDP: Version = Version::new(1, 5, 0);
    /// The protocol version this client implements.
    pub const CLIENT: Version = Version::new(1, 5, 0);

    pub const fn new(major: u16, minor: u16, patch: u16) -> Self {
        Self { major, minor, patch }
    }

    /// The v2 format: `u64` with 16 bits each for major, minor and patch.
    pub const fn to_v2(self) -> u64 {
        (self.major as u64) << 48 | (self.minor as u64) << 32 | (self.patch as u64) << 16
    }

    pub const fn from_v2(v: u64) -> Self {
        Self::new((v >> 48) as u16, (v >> 32) as u16, (v >> 16) as u16)
    }

    /// The legacy v1 format: `u32` with 16 bits major, 8 bits minor and 8 bits
    /// patch. Components that do not fit are clamped.
    pub fn to_v1(self) -> u32 {
        (self.major as u32) << 16 | (self.minor.min(255) as u32) << 8 | self.patch.min(255) as u32
    }

    pub const fn from_v1(v: u32) -> Self {
        Self::new((v >> 16) as u16, ((v >> 8) & 0xFF) as u16, (v & 0xFF) as u16)
    }

    /// Reads a `Version` message, preferring the v2 field.
    pub fn from_message(v1: Option<u32>, v2: Option<u64>) -> Self {
        match (v2, v1) {
            (Some(v2), _) if v2 != 0 => Self::from_v2(v2),
            (_, Some(v1)) => Self::from_v1(v1),
            _ => Self::default(),
        }
    }

    pub fn uses_protobuf_udp(self) -> bool {
        self >= Self::PROTOBUF_UDP
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let v = Version::new(1, 5, 634);
        assert_eq!(Version::from_v2(v.to_v2()), v);
        assert_eq!(v.to_v1(), 0x0001_05FF);
        assert_eq!(Version::from_v1(0x0001_0204), Version::new(1, 2, 4));
        assert_eq!(Version::from_message(Some(0x0001_0204), None), Version::new(1, 2, 4));
        assert_eq!(Version::from_message(Some(0x0001_0204), Some(v.to_v2())), v);
        assert!(v.uses_protobuf_udp());
        assert!(!Version::new(1, 4, 287).uses_protobuf_udp());
    }
}
