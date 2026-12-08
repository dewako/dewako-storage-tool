//! Keys and sealing for DSB archives. Nothing here is home-made cryptography: Argon2id
//! (RFC 9106, `argon2` crate) turns a password into a key-encryption key, XChaCha20-
//! Poly1305 (`chacha20poly1305` crate) seals the data-encryption key and every record,
//! and keyed BLAKE3 authenticates the header and the trailer.
//!
//! Each archive gets a random 256-bit data-encryption key (DEK). Key slots hold the DEK
//! sealed under a password-derived key or under a recovery key. Nonces are 192-bit
//! random values from the operating system's generator; with that size, random choice
//! makes a repeat negligible (well below 2^-64 for any archive this app can write).
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload, rand_core::RngCore};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::{Zeroize, Zeroizing};

pub const NONCE: usize = 24;
pub const TAG: usize = 16;
pub const KEY: usize = 32;

/// Argon2id cost settings, stored in each password slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Kdf {
    /// Memory in KiB.
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Kdf {
    /// 256 MiB, 3 passes, 4 lanes: about a second on a current laptop (measured in the
    /// benchmark report), and costly to guess at scale.
    pub const DEFAULT: Kdf = Kdf { m_cost: 256 * 1024, t_cost: 3, p_cost: 4 };
    /// Cheap settings for tests only.
    #[cfg(test)]
    pub const TEST: Kdf = Kdf { m_cost: 64, t_cost: 1, p_cost: 1 };

    /// Rejects settings an attacker could use in a crafted archive to exhaust memory or
    /// time, and settings too weak to be worth anything.
    pub fn check(&self) -> Result<(), String> {
        let ok = (8..=4 * 1024 * 1024).contains(&self.m_cost) && (1..=64).contains(&self.t_cost) && (1..=64).contains(&self.p_cost);
        if ok { Ok(()) } else { Err("The archive's password settings are outside the accepted range.".into()) }
    }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    OsRng.fill_bytes(&mut b);
    b
}

/// A key that is wiped from memory when dropped.
pub type Key = Zeroizing<[u8; KEY]>;

pub fn new_key() -> Key {
    Zeroizing::new(random::<KEY>())
}

/// The key-encryption key for a password.
pub fn password_key(password: &str, salt: &[u8; 32], kdf: Kdf) -> Result<Key, String> {
    kdf.check()?;
    let params = Params::new(kdf.m_cost, kdf.t_cost, kdf.p_cost, Some(KEY)).map_err(|e| e.to_string())?;
    let mut out = Zeroizing::new([0u8; KEY]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, out.as_mut())
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// The key-encryption key for a recovery key. A recovery key is 256 random bits, so it
/// needs no slow derivation, only domain separation.
pub fn recovery_kek(recovery: &[u8; KEY]) -> Key {
    Zeroizing::new(blake3::derive_key("Dewako DSB v1 recovery key slot", recovery))
}

/// The subkeys used under one DEK: record encryption and archive authentication.
#[derive(Clone)]
pub struct Keys {
    pub records: Key,
    pub mac: Key,
}

impl Keys {
    pub fn from_dek(dek: &[u8; KEY]) -> Keys {
        Keys {
            records: Zeroizing::new(blake3::derive_key("Dewako DSB v1 record encryption", dek)),
            mac: Zeroizing::new(blake3::derive_key("Dewako DSB v1 archive authentication", dek)),
        }
    }
    pub fn mac(&self, data: &[u8]) -> [u8; 32] {
        *blake3::keyed_hash(&self.mac, data).as_bytes()
    }
}

/// Seals `plain` with a fresh random nonce: nonce ‖ ciphertext ‖ tag.
pub fn seal(key: &[u8; KEY], aad: &[u8], plain: &[u8]) -> Vec<u8> {
    let nonce = random::<NONCE>();
    let cipher = XChaCha20Poly1305::new(key.into());
    let body = cipher
        .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad })
        .expect("XChaCha20-Poly1305 encryption cannot fail for in-memory buffers");
    let mut out = Vec::with_capacity(NONCE + body.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    out
}

/// Opens what `seal` made. Fails, without returning anything, if the key is wrong or a
/// single bit of the nonce, ciphertext, tag or associated data changed.
pub fn open(key: &[u8; KEY], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, ()> {
    if sealed.len() < NONCE + TAG {
        return Err(());
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    cipher.decrypt(XNonce::from_slice(&sealed[..NONCE]), Payload { msg: &sealed[NONCE..], aad }).map_err(|_| ())
}

/// The DEK sealed under a key-encryption key: always NONCE + KEY + TAG = 72 bytes.
pub fn wrap(kek: &[u8; KEY], aad: &[u8], dek: &[u8; KEY]) -> [u8; NONCE + KEY + TAG] {
    seal(kek, aad, dek).try_into().expect("72 bytes")
}

pub fn unwrap(kek: &[u8; KEY], aad: &[u8], wrapped: &[u8]) -> Option<Key> {
    let mut plain = open(kek, aad, wrapped).ok()?;
    let key = plain.as_slice().try_into().ok().map(Zeroizing::new);
    plain.zeroize();
    key
}

// ---- Recovery keys as text ----

const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// 256 bits as 52 characters of an unambiguous alphabet (no 0/O, 1/I) in groups of
/// four, then a 4-character BLAKE3 check so a typing mistake is caught before use.
pub fn recovery_text(key: &[u8; KEY]) -> String {
    let check = blake3::hash(key);
    let mut bits = key.to_vec();
    bits.extend_from_slice(&check.as_bytes()[..3]); // 280 bits = 56 characters
    let mut out = String::new();
    let (mut acc, mut n) = (0u32, 0);
    for b in bits {
        acc = (acc << 8) | u32::from(b);
        n += 8;
        while n >= 5 {
            n -= 5;
            out.push(ALPHABET[((acc >> n) & 31) as usize] as char);
        }
    }
    out.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

pub fn recovery_parse(text: &str) -> Result<Key, String> {
    let clean: Vec<u8> = text
        .bytes()
        .filter(|c| !matches!(c, b'-' | b' ' | b'\r' | b'\n' | b'\t'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if clean.len() != 56 {
        return Err("A recovery key has 56 characters (14 groups of 4).".into());
    }
    let mut bytes = Vec::with_capacity(35);
    let (mut acc, mut n) = (0u32, 0);
    for c in clean {
        let v = ALPHABET.iter().position(|a| *a == c).ok_or("The recovery key contains a character it cannot have.")?;
        acc = (acc << 5) | v as u32;
        n += 5;
        if n >= 8 {
            n -= 8;
            bytes.push((acc >> n) as u8);
        }
    }
    let mut key = Zeroizing::new([0u8; KEY]);
    key.copy_from_slice(&bytes[..KEY]);
    if blake3::hash(key.as_ref()).as_bytes()[..3] != bytes[KEY..KEY + 3] {
        return Err("The recovery key has a typing mistake (its check characters do not match).".into());
    }
    Ok(key)
}

/// A rough strength estimate for the screen: bits from length and character classes,
/// with common patterns penalised. Labelled an estimate on screen.
pub fn strength(password: &str) -> (u32, &'static str) {
    let classes = [
        password.chars().any(|c| c.is_ascii_lowercase()),
        password.chars().any(|c| c.is_ascii_uppercase()),
        password.chars().any(|c| c.is_ascii_digit()),
        password.chars().any(|c| !c.is_ascii_alphanumeric()),
    ];
    let pool: u32 = [26, 26, 10, 33].iter().zip(classes).filter(|(_, on)| *on).map(|(n, _)| n).sum();
    let unique = password.chars().collect::<std::collections::HashSet<_>>().len() as f64;
    let length = (password.chars().count() as f64).min(unique * 2.0);
    let mut bits = (length * f64::from(pool.max(1)).log2()) as u32;
    let lower = password.to_lowercase();
    if ["password", "123456", "qwerty", "letmein", "admin", "dewako", "backup"].iter().any(|w| lower.contains(w)) {
        bits = bits.saturating_sub(30);
    }
    let label = match bits {
        0..40 => "weak",
        40..60 => "fair",
        60..80 => "good",
        _ => "strong",
    };
    (bits, label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_and_tamper() {
        let key = new_key();
        let s = seal(&key, b"aad", b"hello");
        assert_eq!(open(&key, b"aad", &s).unwrap(), b"hello");
        assert!(open(&key, b"other", &s).is_err());
        let mut bad = s.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(open(&key, b"aad", &bad).is_err());
        assert!(open(&new_key(), b"aad", &s).is_err());
        // Two seals of the same text differ (fresh nonces).
        assert_ne!(seal(&key, b"aad", b"hello"), s);
    }

    #[test]
    fn password_wrap() {
        let salt = random::<32>();
        let dek = new_key();
        let kek = password_key("correct horse", &salt, Kdf::TEST).unwrap();
        let w = wrap(&kek, b"id", &dek);
        assert_eq!(*unwrap(&kek, b"id", &w).unwrap(), *dek);
        let wrong = password_key("correct hors", &salt, Kdf::TEST).unwrap();
        assert!(unwrap(&wrong, b"id", &w).is_none());
        assert!(Kdf { m_cost: u32::MAX, t_cost: 1, p_cost: 1 }.check().is_err());
    }

    #[test]
    fn recovery_text_round_trip_and_typos() {
        let k = new_key();
        let t = recovery_text(&k);
        assert_eq!(t.len(), 56 + 13);
        assert_eq!(*recovery_parse(&t).unwrap(), *k);
        assert_eq!(*recovery_parse(&t.to_lowercase().replace('-', " ")).unwrap(), *k);
        let mut typo = t.clone().into_bytes();
        typo[5] = if typo[5] == b'A' { b'B' } else { b'A' };
        assert!(recovery_parse(std::str::from_utf8(&typo).unwrap()).is_err());
    }

    #[test]
    fn strength_estimate() {
        assert_eq!(strength("password1").1, "weak");
        assert_eq!(strength("aaaaaaaaaaaaaaaaaaaa").1, "weak");
        assert_eq!(strength("Tr4in-Lamp-Violet-92!").1, "strong");
    }
}
