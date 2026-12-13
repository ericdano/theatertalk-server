//! OCB2-AES128 authenticated encryption for the UDP voice channel.
//!
//! Ported from `CryptStateOCB2.cpp` in the desktop client, including the
//! countermeasures against the XEX* attack from <https://eprint.iacr.org/2019/311>.
//! OCB2 is no longer considered secure in general, but it is what every Mumble
//! server speaks, so it must be implemented exactly. Do not reuse this code
//! outside the Mumble protocol.

use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};

pub const KEY_SIZE: usize = 16;
pub const BLOCK_SIZE: usize = 16;
/// Bytes added to every encrypted packet: one IV byte plus a 3-byte tag.
pub const HEADER_SIZE: usize = 4;

type Block = [u8; BLOCK_SIZE];

/// Packet counters, reported to the server in TCP `Ping` messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CryptStats {
    pub good: u32,
    pub late: u32,
    pub lost: u32,
    pub resync: u32,
}

/// Encryption state for one direction pair of the voice channel.
///
/// On a client, `encrypt_iv` is the *client nonce* and `decrypt_iv` the
/// *server nonce* from the server's `CryptSetup` message.
pub struct CryptState {
    cipher: Option<Aes128>,
    raw_key: [u8; KEY_SIZE],
    encrypt_iv: Block,
    decrypt_iv: Block,
    decrypt_history: [u8; 256],
    pub stats: CryptStats,
}

impl Default for CryptState {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CryptState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print key material.
        f.debug_struct("CryptState")
            .field("valid", &self.is_valid())
            .field("stats", &self.stats)
            .finish()
    }
}

impl CryptState {
    pub fn new() -> Self {
        Self {
            cipher: None,
            raw_key: [0; KEY_SIZE],
            encrypt_iv: [0; BLOCK_SIZE],
            decrypt_iv: [0; BLOCK_SIZE],
            decrypt_history: [0; 256],
            stats: CryptStats::default(),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.cipher.is_some()
    }

    /// Sets the key and both IVs. Returns `false` if any length is wrong.
    pub fn set_key(&mut self, key: &[u8], encrypt_iv: &[u8], decrypt_iv: &[u8]) -> bool {
        if key.len() != KEY_SIZE || encrypt_iv.len() != BLOCK_SIZE || decrypt_iv.len() != BLOCK_SIZE {
            return false;
        }
        self.raw_key.copy_from_slice(key);
        self.encrypt_iv.copy_from_slice(encrypt_iv);
        self.decrypt_iv.copy_from_slice(decrypt_iv);
        self.cipher = Some(Aes128::new(GenericArray::from_slice(key)));
        true
    }

    pub fn set_decrypt_iv(&mut self, iv: &[u8]) -> bool {
        if iv.len() != BLOCK_SIZE {
            return false;
        }
        self.decrypt_iv.copy_from_slice(iv);
        true
    }

    pub fn set_encrypt_iv(&mut self, iv: &[u8]) -> bool {
        if iv.len() != BLOCK_SIZE {
            return false;
        }
        self.encrypt_iv.copy_from_slice(iv);
        true
    }

    pub fn raw_key(&self) -> &[u8] {
        &self.raw_key
    }

    pub fn encrypt_iv(&self) -> &[u8] {
        &self.encrypt_iv
    }

    pub fn decrypt_iv(&self) -> &[u8] {
        &self.decrypt_iv
    }

    /// Encrypts one packet. The output is `plain.len() + HEADER_SIZE` bytes.
    /// Returns `None` if no key is set.
    pub fn encrypt(&mut self, plain: &[u8]) -> Option<Vec<u8>> {
        let cipher = self.cipher.as_ref()?;
        increment(&mut self.encrypt_iv);
        let mut out = vec![0u8; plain.len() + HEADER_SIZE];
        let tag = ocb_encrypt(cipher, plain, &mut out[HEADER_SIZE..], &self.encrypt_iv, true).1;
        out[0] = self.encrypt_iv[0];
        out[1..4].copy_from_slice(&tag[..3]);
        Some(out)
    }

    /// Decrypts and authenticates one packet, handling reordered, lost and
    /// replayed packets the way the reference implementation does. Returns
    /// `None` for anything that must be dropped.
    pub fn decrypt(&mut self, source: &[u8]) -> Option<Vec<u8>> {
        let cipher = self.cipher.as_ref()?;
        if source.len() < HEADER_SIZE {
            return None;
        }
        let saved_iv = self.decrypt_iv;
        let iv_byte = source[0];
        let mut restore = false;
        let mut lost: i32 = 0;
        let mut late: i32 = 0;
        let cur = self.decrypt_iv[0];

        if cur.wrapping_add(1) == iv_byte {
            // In order, as expected.
            if iv_byte > cur {
                self.decrypt_iv[0] = iv_byte;
            } else if iv_byte < cur {
                self.decrypt_iv[0] = iv_byte;
                increment_from(&mut self.decrypt_iv, 1);
            } else {
                return None;
            }
        } else {
            // Out of order or a repeat.
            let mut diff = iv_byte as i32 - cur as i32;
            if diff > 128 {
                diff -= 256;
            } else if diff < -128 {
                diff += 256;
            }

            if iv_byte < cur && diff > -30 && diff < 0 {
                // Late packet, no wraparound.
                late = 1;
                lost = -1;
                self.decrypt_iv[0] = iv_byte;
                restore = true;
            } else if iv_byte > cur && diff > -30 && diff < 0 {
                // Late packet from before a wraparound.
                late = 1;
                lost = -1;
                self.decrypt_iv[0] = iv_byte;
                decrement_from(&mut self.decrypt_iv, 1);
                restore = true;
            } else if iv_byte > cur && diff > 0 {
                // Lost a few packets, no wraparound.
                lost = iv_byte as i32 - cur as i32 - 1;
                self.decrypt_iv[0] = iv_byte;
            } else if iv_byte < cur && diff > 0 {
                // Lost a few packets across a wraparound.
                lost = 256 - cur as i32 + iv_byte as i32 - 1;
                self.decrypt_iv[0] = iv_byte;
                increment_from(&mut self.decrypt_iv, 1);
            } else {
                return None;
            }

            if self.decrypt_history[self.decrypt_iv[0] as usize] == self.decrypt_iv[1] {
                // Replay.
                self.decrypt_iv = saved_iv;
                return None;
            }
        }

        let mut plain = vec![0u8; source.len() - HEADER_SIZE];
        let (ok, tag) = ocb_decrypt(cipher, &source[HEADER_SIZE..], &mut plain, &self.decrypt_iv);
        if !ok || tag[..3] != source[1..4] {
            self.decrypt_iv = saved_iv;
            return None;
        }

        self.decrypt_history[self.decrypt_iv[0] as usize] = self.decrypt_iv[1];
        if restore {
            self.decrypt_iv = saved_iv;
        }

        self.stats.good += 1;
        if late > 0 {
            self.stats.late += late as u32;
        } else if self.stats.late as i32 > late.abs() {
            self.stats.late -= late.unsigned_abs();
        }
        if lost > 0 {
            self.stats.lost += lost as u32;
        } else if self.stats.lost as i32 > lost.abs() {
            self.stats.lost -= lost.unsigned_abs();
        }
        Some(plain)
    }
}

fn increment(iv: &mut Block) {
    increment_from(iv, 0);
}

/// Little-endian increment with carry, starting at byte `start`.
fn increment_from(iv: &mut Block, start: usize) {
    for b in iv.iter_mut().skip(start) {
        *b = b.wrapping_add(1);
        if *b != 0 {
            break;
        }
    }
}

/// Little-endian decrement with borrow, starting at byte `start`.
fn decrement_from(iv: &mut Block, start: usize) {
    for b in iv.iter_mut().skip(start) {
        let was = *b;
        *b = b.wrapping_sub(1);
        if was != 0 {
            break;
        }
    }
}

fn aes_enc(cipher: &Aes128, block: &Block) -> Block {
    let mut b = GenericArray::clone_from_slice(block);
    cipher.encrypt_block(&mut b);
    b.into()
}

fn aes_dec(cipher: &Aes128, block: &Block) -> Block {
    let mut b = GenericArray::clone_from_slice(block);
    cipher.decrypt_block(&mut b);
    b.into()
}

fn xor(a: &Block, b: &Block) -> Block {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// Doubling in GF(2^128), treating the block as a big-endian number.
fn times2(block: &Block) -> Block {
    let carry = block[0] >> 7;
    let mut out = [0u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE - 1 {
        out[i] = (block[i] << 1) | (block[i + 1] >> 7);
    }
    out[BLOCK_SIZE - 1] = (block[BLOCK_SIZE - 1] << 1) ^ (carry * 0x87);
    out
}

fn times3(block: &Block) -> Block {
    xor(block, &times2(block))
}

fn block_at(data: &[u8], offset: usize) -> Block {
    data[offset..offset + BLOCK_SIZE].try_into().unwrap()
}

/// Raw OCB2 encryption. Writes `plain.len()` bytes to `encrypted` and returns
/// `(success, tag)`. With `modify_plain_on_xexstar` set, a plaintext that
/// would enable the XEX* attack is altered by one bit instead of rejected,
/// which is what the reference client does for outgoing voice.
pub(crate) fn ocb_encrypt(
    cipher: &Aes128,
    plain: &[u8],
    encrypted: &mut [u8],
    nonce: &Block,
    modify_plain_on_xexstar: bool,
) -> (bool, Block) {
    debug_assert_eq!(plain.len(), encrypted.len());
    let mut success = true;
    let mut delta = aes_enc(cipher, nonce);
    let mut checksum = [0u8; BLOCK_SIZE];
    let mut len = plain.len();
    let mut off = 0;

    while len > BLOCK_SIZE {
        let mut flip = false;
        if len - BLOCK_SIZE <= BLOCK_SIZE {
            // This is the second-to-last block. If all but its last byte are
            // zero, the XEX* attack applies.
            if plain[off..off + BLOCK_SIZE - 1].iter().all(|&b| b == 0) {
                if modify_plain_on_xexstar {
                    flip = true;
                } else {
                    success = false;
                }
            }
        }
        delta = times2(&delta);
        let p = block_at(plain, off);
        let mut tmp = xor(&delta, &p);
        if flip {
            tmp[0] ^= 1;
        }
        tmp = aes_enc(cipher, &tmp);
        encrypted[off..off + BLOCK_SIZE].copy_from_slice(&xor(&delta, &tmp));
        checksum = xor(&checksum, &p);
        if flip {
            checksum[0] ^= 1;
        }
        len -= BLOCK_SIZE;
        off += BLOCK_SIZE;
    }

    delta = times2(&delta);
    let mut tmp = [0u8; BLOCK_SIZE];
    tmp[BLOCK_SIZE - 1] = (len * 8) as u8;
    let pad = aes_enc(cipher, &xor(&tmp, &delta));
    tmp[..len].copy_from_slice(&plain[off..off + len]);
    tmp[len..].copy_from_slice(&pad[len..]);
    checksum = xor(&checksum, &tmp);
    let tmp = xor(&pad, &tmp);
    encrypted[off..off + len].copy_from_slice(&tmp[..len]);

    delta = times3(&delta);
    let tag = aes_enc(cipher, &xor(&delta, &checksum));
    (success, tag)
}

/// Raw OCB2 decryption. Writes `encrypted.len()` bytes to `plain` and returns
/// `(success, tag)`. The caller must compare the tag.
pub(crate) fn ocb_decrypt(cipher: &Aes128, encrypted: &[u8], plain: &mut [u8], nonce: &Block) -> (bool, Block) {
    debug_assert_eq!(plain.len(), encrypted.len());
    let mut success = true;
    let mut delta = aes_enc(cipher, nonce);
    let mut checksum = [0u8; BLOCK_SIZE];
    let mut len = encrypted.len();
    let mut off = 0;

    while len > BLOCK_SIZE {
        delta = times2(&delta);
        let tmp = aes_dec(cipher, &xor(&delta, &block_at(encrypted, off)));
        let p = xor(&delta, &tmp);
        plain[off..off + BLOCK_SIZE].copy_from_slice(&p);
        checksum = xor(&checksum, &p);
        len -= BLOCK_SIZE;
        off += BLOCK_SIZE;
    }

    delta = times2(&delta);
    let mut tmp = [0u8; BLOCK_SIZE];
    tmp[BLOCK_SIZE - 1] = (len * 8) as u8;
    let pad = aes_enc(cipher, &xor(&tmp, &delta));
    let mut tmp = [0u8; BLOCK_SIZE];
    tmp[..len].copy_from_slice(&encrypted[off..off + len]);
    let tmp = xor(&tmp, &pad);
    checksum = xor(&checksum, &tmp);
    plain[off..off + len].copy_from_slice(&tmp[..len]);

    // XEX* countermeasure (section 9 of the paper): reject if the decrypted
    // final block equals delta in all but its last byte.
    if tmp[..BLOCK_SIZE - 1] == delta[..BLOCK_SIZE - 1] {
        success = false;
    }

    delta = times3(&delta);
    let tag = aes_enc(cipher, &xor(&delta, &checksum));
    (success, tag)
}

#[cfg(test)]
mod tests {
    //! Ported from `src/tests/TestCrypt/TestCrypt.cpp` in the desktop client.
    use super::*;

    const RAWKEY: Block = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    const NONCE: Block = [
        0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
    ];

    fn cipher() -> Aes128 {
        Aes128::new(GenericArray::from_slice(&RAWKEY))
    }

    /// A pair of states sharing a random key, with the sender's IV forced to
    /// 0x55.. as in the reference tests.
    fn pair() -> (CryptState, CryptState) {
        let key: [u8; 16] = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let other_iv: [u8; 16] = std::array::from_fn(|i| (i as u8).wrapping_mul(91).wrapping_add(3));
        let enc_iv = [0x55u8; 16];
        let mut enc = CryptState::new();
        let mut dec = CryptState::new();
        assert!(enc.set_key(&key, &enc_iv, &other_iv));
        assert!(dec.set_key(&key, &other_iv, &enc_iv));
        (enc, dec)
    }

    #[test]
    fn test_vectors() {
        // From draft-krovetz-ocb-00.txt.
        let c = cipher();
        let (ok, tag) = ocb_encrypt(&c, &[], &mut [], &RAWKEY, true);
        assert!(ok);
        assert_eq!(
            tag,
            [0xBF, 0x31, 0x08, 0x13, 0x07, 0x73, 0xAD, 0x5E, 0xC7, 0x0E, 0xC6, 0x9E, 0x78, 0x75, 0xA7, 0xB0]
        );

        let source: Vec<u8> = (0..40).collect();
        let mut crypt = [0u8; 40];
        let (ok, tag) = ocb_encrypt(&c, &source, &mut crypt, &RAWKEY, true);
        assert!(ok);
        assert_eq!(
            tag,
            [0x9D, 0xB0, 0xCD, 0xF8, 0x80, 0xF7, 0x3E, 0x3E, 0x10, 0xD4, 0xEB, 0x32, 0x17, 0x76, 0x66, 0x88]
        );
        assert_eq!(
            crypt,
            [
                0xF7, 0x5D, 0x6B, 0xC8, 0xB4, 0xDC, 0x8D, 0x66, 0xB8, 0x36, 0xA2, 0xB0, 0x8B, 0x32, 0xA6, 0x36,
                0x9F, 0x1C, 0xD3, 0xC5, 0x22, 0x8D, 0x79, 0xFD, 0x6C, 0x26, 0x7F, 0x5F, 0x6A, 0xA7, 0xB2, 0x31,
                0xC7, 0xDF, 0xB9, 0xD5, 0x99, 0x51, 0xAE, 0x9C
            ]
        );
    }

    #[test]
    fn authcrypt() {
        let c = cipher();
        for len in 0..128usize {
            let src: Vec<u8> = (0..len).map(|i| (i + 1) as u8).collect();
            let mut enc = vec![0u8; len];
            let mut dec = vec![0u8; len];
            let (ok_e, tag_e) = ocb_encrypt(&c, &src, &mut enc, &NONCE, true);
            let (ok_d, tag_d) = ocb_decrypt(&c, &enc, &mut dec, &NONCE);
            assert!(ok_e && ok_d, "len {len}");
            assert_eq!(tag_e, tag_d, "len {len}");
            assert_eq!(src, dec, "len {len}");
        }
    }

    #[test]
    fn xexstar_attack() {
        let c = cipher();
        let mut src = vec![0u8; 32];
        src[15] = 128;
        src[16..].fill(42);
        let mut enc = vec![0u8; 32];
        let (ok_e, mut tag_e) = ocb_encrypt(&c, &src, &mut enc, &NONCE, false);

        enc[15] ^= 128;
        for i in 0..16 {
            tag_e[i] = src[16 + i] ^ enc[16 + i];
        }
        let mut dec = vec![0u8; 16];
        let (ok_d, tag_d) = ocb_decrypt(&c, &enc[..16], &mut dec, &NONCE);
        assert_eq!(tag_e, tag_d, "forged tag should match if the attack is reproduced");
        assert!(!ok_e, "encrypt should detect the attack");
        assert!(!ok_d, "decrypt should detect the attack");

        // With modification enabled, the packet is altered instead.
        let (ok_e, tag_e) = ocb_encrypt(&c, &src, &mut enc, &NONCE, true);
        let mut dec = vec![0u8; 32];
        let (ok_d, tag_d) = ocb_decrypt(&c, &enc, &mut dec, &NONCE);
        assert!(ok_e && ok_d);
        assert_eq!(tag_e, tag_d);
        assert_eq!(src[0], 0);
        assert_eq!(dec[0], 1);
    }

    #[test]
    fn iv_recovery() {
        let (mut enc, mut dec) = pair();
        let secret = b"abcdefghi\0";

        let crypted = enc.encrypt(secret).unwrap();
        assert_eq!(dec.decrypt(&crypted).as_deref(), Some(&secret[..]));
        // The same IV is refused the second time.
        assert!(dec.decrypt(&crypted).is_none());

        // Recover from lost packets.
        let mut crypted = Vec::new();
        for _ in 0..16 {
            crypted = enc.encrypt(secret).unwrap();
        }
        assert!(dec.decrypt(&crypted).is_some());

        // Wraparound.
        for _ in 0..128 {
            dec.stats.lost = 0;
            for _ in 0..15 {
                crypted = enc.encrypt(secret).unwrap();
            }
            assert!(dec.decrypt(&crypted).is_some());
            assert_eq!(dec.stats.lost, 14);
        }
        assert_eq!(enc.encrypt_iv(), dec.decrypt_iv());

        // Wrapped too far.
        for _ in 0..257 {
            crypted = enc.encrypt(secret).unwrap();
        }
        assert!(dec.decrypt(&crypted).is_none());

        // Resync.
        dec.set_decrypt_iv(enc.encrypt_iv());
        let crypted = enc.encrypt(secret).unwrap();
        assert!(dec.decrypt(&crypted).is_some());
    }

    #[test]
    fn reverse_recovery() {
        let (mut enc, mut dec) = pair();
        let secret = b"abcdefghi\0";

        // Out-of-order recovery up to 30 packets, but not beyond.
        let crypted: Vec<Vec<u8>> = (0..128).map(|_| enc.encrypt(secret).unwrap()).collect();
        let mut i = 0;
        while i < 30 {
            assert!(dec.decrypt(&crypted[127 - i]).is_some(), "i={i}");
            i += 1;
        }
        while i < 128 {
            assert!(dec.decrypt(&crypted[127 - i]).is_none(), "i={i}");
            i += 1;
        }
        for i in 0..30 {
            assert!(dec.decrypt(&crypted[127 - i]).is_none(), "replay i={i}");
        }

        // Replay attack.
        let crypted: Vec<Vec<u8>> = (0..512).map(|_| enc.encrypt(secret).unwrap()).collect();
        for c in &crypted {
            assert!(dec.decrypt(c).is_some());
        }
        for c in &crypted {
            assert!(dec.decrypt(c).is_none());
        }
    }

    #[test]
    fn tamper() {
        let mut cs = CryptState::new();
        assert!(cs.set_key(&RAWKEY, &NONCE, &NONCE));
        let msg = b"It was a funky funky town!\0";
        let mut encrypted = cs.encrypt(msg).unwrap();
        for i in 0..msg.len() * 8 {
            encrypted[i / 8] ^= 1 << (i % 8);
            assert!(cs.decrypt(&encrypted).is_none(), "bit {i}");
            encrypted[i / 8] ^= 1 << (i % 8);
        }
        assert_eq!(cs.decrypt(&encrypted).as_deref(), Some(&msg[..]));
    }

    #[test]
    fn no_key_means_no_crypto() {
        let mut cs = CryptState::new();
        assert!(cs.encrypt(b"x").is_none());
        assert!(cs.decrypt(&[0, 0, 0, 0, 1]).is_none());
        assert!(!cs.set_key(&[0; 15], &NONCE, &NONCE));
    }
}
