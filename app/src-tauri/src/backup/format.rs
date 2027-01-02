//! The DSB (Dewako Secure Backup) binary layout, version 1.0. docs/DSB-FORMAT.md is the
//! specification; this file is its implementation, and every parser here checks lengths
//! and ranges before it allocates or indexes, so a malformed or hostile archive gives an
//! error, never a crash or an outsized allocation.
//!
//! An archive is one logical byte stream:
//!
//! ```text
//! Header | Record (manifest) | Record (chunk) … | Record (index) | Record (results) | Trailer
//! ```
//!
//! which may be split across part files. Every integer is little-endian.
use super::crypto::{KEY, NONCE, TAG};

pub const MAGIC: [u8; 8] = *b"\x89DSB\r\n\x1a\n";
pub const MAJOR: u16 = 1;
pub const MINOR: u16 = 0;

/// Features a reader must understand to read the archive. Unknown bits: refuse.
pub mod required {
    /// Records are sealed with XChaCha20-Poly1305.
    pub const ENCRYPTED: u64 = 1 << 0;
    /// The archive is split across part files.
    pub const SPLIT: u64 = 1 << 1;
    pub const KNOWN: u64 = ENCRYPTED | SPLIT;
}
/// Features a reader may ignore. Unknown bits: ignore.
pub mod optional {
    /// A recovery-key slot is present.
    pub const RECOVERY_KEY: u64 = 1 << 0;
}

pub const FIXED: usize = 80;
pub const SLOT: usize = 128;
pub const MAX_SLOTS: usize = 4;
pub const MAX_PUBLIC: usize = 64 * 1024;
pub const RECORD: usize = 40;
pub const TRAILER: usize = 160;
pub const PART_HEADER: usize = 64;
pub const PRELUDE: usize = 56;
pub const INDEX_ENTRY: usize = 80;
/// The largest chunk of original data: 64 MiB.
pub const MAX_CHUNK: u32 = 64 << 20;
/// Payload limits per record kind, checked before anything is read or allocated.
pub fn max_payload(kind: Kind) -> u64 {
    match kind {
        Kind::Chunk => (PRELUDE + MAX_CHUNK as usize + NONCE + TAG + 64) as u64,
        Kind::Manifest | Kind::Results => 64 << 20,
        Kind::Index => 1 << 30,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Manifest = 1,
    Chunk = 2,
    Index = 3,
    Results = 4,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Manifest,
            2 => Kind::Chunk,
            3 => Kind::Index,
            4 => Kind::Results,
            _ => return None,
        })
    }
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn arr<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    b[at..at + N].try_into().unwrap()
}

// ---------------------------------------------------------------- header

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SlotKind {
    Password = 1,
    RecoveryKey = 2,
}

/// The DEK sealed under one key-encryption key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub kind: SlotKind,
    pub kdf: super::crypto::Kdf,
    pub salt: [u8; 32],
    /// nonce ‖ sealed DEK ‖ tag.
    pub wrapped: [u8; NONCE + KEY + TAG],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub major: u16,
    pub minor: u16,
    pub required: u64,
    pub optional: u64,
    pub archive_id: [u8; 16],
    pub created: u64,
    /// Bytes of the logical stream per part file; 0 = not split.
    pub split: u64,
    pub chunk_size: u32,
    pub slots: Vec<Slot>,
    /// Never secret: tool version, creation time, whether it is encrypted.
    pub public: Vec<u8>,
    /// Keyed BLAKE3 of the header under the archive's MAC key; zeros if not encrypted.
    pub mac: [u8; 32],
}

impl Header {
    pub fn encrypted(&self) -> bool {
        self.required & required::ENCRYPTED != 0
    }

    /// The bytes covered by the hash and the MAC.
    fn body(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(self.len());
        b.extend_from_slice(&MAGIC);
        b.extend_from_slice(&self.major.to_le_bytes());
        b.extend_from_slice(&self.minor.to_le_bytes());
        b.extend_from_slice(&(self.len() as u32).to_le_bytes());
        b.extend_from_slice(&self.required.to_le_bytes());
        b.extend_from_slice(&self.optional.to_le_bytes());
        b.extend_from_slice(&self.archive_id);
        b.extend_from_slice(&self.created.to_le_bytes());
        b.extend_from_slice(&self.split.to_le_bytes());
        b.extend_from_slice(&self.chunk_size.to_le_bytes());
        b.push(if self.encrypted() { 1 } else { 0 }); // cipher: XChaCha20-Poly1305
        b.push(if self.slots.iter().any(|s| s.kind == SlotKind::Password) { 1 } else { 0 }); // KDF: Argon2id
        b.push(self.slots.len() as u8);
        b.push(0);
        b.extend_from_slice(&(self.public.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        debug_assert_eq!(b.len(), FIXED);
        for s in &self.slots {
            let start = b.len();
            b.push(s.kind as u8);
            b.extend_from_slice(&[0; 3]);
            b.extend_from_slice(&s.kdf.m_cost.to_le_bytes());
            b.extend_from_slice(&s.kdf.t_cost.to_le_bytes());
            b.extend_from_slice(&s.kdf.p_cost.to_le_bytes());
            b.extend_from_slice(&s.salt);
            b.extend_from_slice(&s.wrapped);
            b.resize(start + SLOT, 0);
        }
        b.extend_from_slice(&self.public);
        b
    }

    pub fn len(&self) -> usize {
        FIXED + self.slots.len() * SLOT + self.public.len() + 64
    }

    /// What the MAC covers: everything but the MAC itself.
    pub fn authenticated(&self) -> Vec<u8> {
        let mut b = self.body();
        b.extend_from_slice(blake3::hash(&b).as_bytes());
        b
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.authenticated();
        b.extend_from_slice(&self.mac);
        b
    }

    /// The length a header starting with these bytes claims, after the cheap checks.
    pub fn claimed_len(start: &[u8]) -> Result<usize, String> {
        if start.len() < FIXED {
            return Err("The file is too short to be a DSB archive.".into());
        }
        if start[..8] != MAGIC {
            return Err("This is not a DSB archive (its first bytes are not the DSB signature).".into());
        }
        let len = le32(start, 12) as usize;
        if !(FIXED + 64..=FIXED + MAX_SLOTS * SLOT + MAX_PUBLIC + 64).contains(&len) {
            return Err("The archive header has an impossible length.".into());
        }
        Ok(len)
    }

    pub fn decode(b: &[u8]) -> Result<Header, String> {
        let len = Header::claimed_len(b)?;
        if b.len() < len {
            return Err("The archive header is cut short.".into());
        }
        let (major, minor) = (le16(b, 8), le16(b, 10));
        if major != MAJOR {
            return Err(format!(
                "This archive is DSB version {major}.{minor}; this app reads version {MAJOR}.x. A newer version of Dewako Storage Suite is needed."
            ));
        }
        let hash_at = len - 64;
        if blake3::hash(&b[..hash_at]).as_bytes() != &b[hash_at..hash_at + 32] {
            return Err("The archive header is damaged (its checksum does not match).".into());
        }
        let required = le64(b, 16);
        if required & !required::KNOWN != 0 {
            return Err("The archive uses a required feature this version does not know.".into());
        }
        let slots_n = b[70] as usize;
        let public_len = le32(b, 72) as usize;
        if slots_n > MAX_SLOTS || public_len > MAX_PUBLIC || FIXED + slots_n * SLOT + public_len + 64 != len {
            return Err("The archive header's parts do not add up to its length.".into());
        }
        let mut slots = Vec::new();
        for i in 0..slots_n {
            let s = &b[FIXED + i * SLOT..FIXED + (i + 1) * SLOT];
            let kind = match s[0] {
                1 => SlotKind::Password,
                2 => SlotKind::RecoveryKey,
                _ => return Err("The archive has a key slot of an unknown kind.".into()),
            };
            let kdf = super::crypto::Kdf { m_cost: le32(s, 4), t_cost: le32(s, 8), p_cost: le32(s, 12) };
            if kind == SlotKind::Password {
                kdf.check()?;
            }
            slots.push(Slot { kind, kdf, salt: arr(s, 16), wrapped: arr(s, 48) });
        }
        let encrypted = required & required::ENCRYPTED != 0;
        if encrypted != !slots.is_empty() {
            return Err("The archive's encryption flag and key slots disagree.".into());
        }
        let p = FIXED + slots_n * SLOT;
        Ok(Header {
            major,
            minor,
            required,
            optional: le64(b, 24),
            archive_id: arr(b, 32),
            created: le64(b, 48),
            split: le64(b, 56),
            chunk_size: le32(b, 64),
            slots,
            public: b[p..p + public_len].to_vec(),
            mac: arr(b, hash_at + 32),
        })
    }
}

// ---------------------------------------------------------------- records

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordHeader {
    pub kind: Kind,
    pub sealed: bool,
    pub seq: u64,
    pub payload_len: u32,
    /// BLAKE3 of the stored payload, first 16 bytes: finds damage without a password.
    pub payload_hash: [u8; 16],
}

impl RecordHeader {
    pub fn new(kind: Kind, sealed: bool, seq: u64, payload: &[u8]) -> RecordHeader {
        RecordHeader { kind, sealed, seq, payload_len: payload.len() as u32, payload_hash: arr(blake3::hash(payload).as_bytes(), 0) }
    }

    pub fn encode(&self) -> [u8; RECORD] {
        let mut b = [0u8; RECORD];
        b[..4].copy_from_slice(b"DSBR");
        b[4] = self.kind as u8;
        b[5] = u8::from(self.sealed);
        b[8..16].copy_from_slice(&self.seq.to_le_bytes());
        b[16..20].copy_from_slice(&self.payload_len.to_le_bytes());
        b[20..36].copy_from_slice(&self.payload_hash);
        let crc = crate::storage::crc32(&b[..36]);
        b[36..40].copy_from_slice(&crc.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Result<RecordHeader, String> {
        if b.len() < RECORD || &b[..4] != b"DSBR" {
            return Err("missing record signature".into());
        }
        if crate::storage::crc32(&b[..36]) != le32(b, 36) {
            return Err("record header checksum mismatch".into());
        }
        let kind = Kind::from_u8(b[4]).ok_or("unknown record kind")?;
        if b[5] > 1 || b[6] != 0 || b[7] != 0 {
            return Err("record flags not understood".into());
        }
        let payload_len = le32(b, 16);
        if u64::from(payload_len) > max_payload(kind) {
            return Err("record longer than its kind allows".into());
        }
        Ok(RecordHeader { kind, sealed: b[5] == 1, seq: le64(b, 8), payload_len, payload_hash: arr(b, 20) })
    }

    pub fn payload_ok(&self, payload: &[u8]) -> bool {
        payload.len() == self.payload_len as usize && blake3::hash(payload).as_bytes()[..16] == self.payload_hash
    }
}

/// Associated data for a sealed record: it ties the record to its archive, kind and
/// place in the sequence, so records cannot be swapped, reordered or moved between
/// archives without the authentication failing.
pub fn aad(archive_id: &[u8; 16], kind: Kind, seq: u64) -> [u8; 25] {
    let mut a = [0u8; 25];
    a[..16].copy_from_slice(archive_id);
    a[16] = kind as u8;
    a[17..25].copy_from_slice(&seq.to_le_bytes());
    a
}

/// Where a chunk's data belongs and what it should hash to. Inside the (sealed)
/// payload, so a chunk can be restored even without the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prelude {
    /// Disk byte offset, or for file archives the file's number.
    pub source: u64,
    /// Byte offset inside the file (file archives); 0 for disk data.
    pub object_offset: u64,
    pub length: u32,
    pub encoding: u8,
    /// The partition (index into the manifest's list); NO_PART for disk-level data.
    pub part: u16,
    pub hash: [u8; 32],
}

pub const NO_PART: u16 = 0xFFFF;

impl Prelude {
    pub fn encode(&self) -> [u8; PRELUDE] {
        let mut b = [0u8; PRELUDE];
        b[..8].copy_from_slice(&self.source.to_le_bytes());
        b[8..16].copy_from_slice(&self.object_offset.to_le_bytes());
        b[16..20].copy_from_slice(&self.length.to_le_bytes());
        b[20] = self.encoding;
        b[22..24].copy_from_slice(&self.part.to_le_bytes());
        b[24..56].copy_from_slice(&self.hash);
        b
    }
    pub fn decode(b: &[u8]) -> Result<Prelude, String> {
        if b.len() < PRELUDE {
            return Err("chunk shorter than its prelude".into());
        }
        let p = Prelude {
            source: le64(b, 0),
            object_offset: le64(b, 8),
            length: le32(b, 16),
            encoding: b[20],
            part: le16(b, 22),
            hash: arr(b, 24),
        };
        if p.length == 0 || p.length > MAX_CHUNK || super::codec::Encoding::from_u8(p.encoding).is_none() || b[21] != 0 {
            return Err("chunk prelude out of range".into());
        }
        Ok(p)
    }
}

/// One chunk in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub seq: u64,
    /// Logical offset of the record header.
    pub at: u64,
    /// Record header + payload.
    pub record_len: u32,
    pub stored_len: u32,
    pub prelude: Prelude,
}

impl IndexEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.at.to_le_bytes());
        out.extend_from_slice(&self.record_len.to_le_bytes());
        out.extend_from_slice(&self.stored_len.to_le_bytes());
        out.extend_from_slice(&self.prelude.encode());
    }
    pub fn decode_all(b: &[u8]) -> Result<Vec<IndexEntry>, String> {
        if b.len() % INDEX_ENTRY != 0 {
            return Err("The index has a partial entry.".into());
        }
        b.chunks_exact(INDEX_ENTRY)
            .map(|e| {
                Ok(IndexEntry {
                    seq: le64(e, 0),
                    at: le64(e, 8),
                    record_len: le32(e, 16),
                    stored_len: le32(e, 20),
                    prelude: Prelude::decode(&e[24..])?,
                })
            })
            .collect()
    }
}

// ---------------------------------------------------------------- trailer

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Trailer {
    pub archive_id: [u8; 16],
    pub manifest_at: u64,
    pub index_at: u64,
    pub results_at: u64,
    pub chunks: u64,
    pub original_bytes: u64,
    /// Length of the logical stream, trailer included.
    pub stream_len: u64,
    pub records: u64,
    pub parts: u32,
    /// BLAKE3 over every record header in order.
    pub records_root: [u8; 32],
    /// Keyed BLAKE3 (encrypted archives) or plain BLAKE3 of the bytes before it.
    pub mac: [u8; 32],
}

impl Trailer {
    pub fn body(&self) -> [u8; TRAILER - 32] {
        let mut b = [0u8; TRAILER - 32];
        b[..8].copy_from_slice(b"DSBTRAIL");
        b[8..10].copy_from_slice(&MAJOR.to_le_bytes());
        b[10..12].copy_from_slice(&MINOR.to_le_bytes());
        b[16..32].copy_from_slice(&self.archive_id);
        for (i, v) in [self.manifest_at, self.index_at, self.results_at, self.chunks, self.original_bytes, self.stream_len, self.records]
            .iter()
            .enumerate()
        {
            b[32 + i * 8..40 + i * 8].copy_from_slice(&v.to_le_bytes());
        }
        b[88..92].copy_from_slice(&self.parts.to_le_bytes());
        b[96..128].copy_from_slice(&self.records_root);
        b
    }
    pub fn encode(&self) -> [u8; TRAILER] {
        let mut b = [0u8; TRAILER];
        b[..TRAILER - 32].copy_from_slice(&self.body());
        b[TRAILER - 32..].copy_from_slice(&self.mac);
        b
    }
    pub fn decode(b: &[u8]) -> Result<Trailer, String> {
        if b.len() != TRAILER || &b[..8] != b"DSBTRAIL" {
            return Err("no trailer".into());
        }
        if le16(b, 8) != MAJOR {
            return Err("trailer from another format version".into());
        }
        Ok(Trailer {
            archive_id: arr(b, 16),
            manifest_at: le64(b, 32),
            index_at: le64(b, 40),
            results_at: le64(b, 48),
            chunks: le64(b, 56),
            original_bytes: le64(b, 64),
            stream_len: le64(b, 72),
            records: le64(b, 80),
            parts: le32(b, 88),
            records_root: arr(b, 96),
            mac: arr(b, 128),
        })
    }
}

// ---------------------------------------------------------------- parts

/// The header at the start of every part file after the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartHeader {
    pub archive_id: [u8; 16],
    /// 2 for the second file, and so on.
    pub number: u32,
    pub logical_start: u64,
}

impl PartHeader {
    pub fn encode(&self) -> [u8; PART_HEADER] {
        let mut b = [0u8; PART_HEADER];
        b[..8].copy_from_slice(b"DSBPART1");
        b[8..24].copy_from_slice(&self.archive_id);
        b[24..28].copy_from_slice(&self.number.to_le_bytes());
        b[32..40].copy_from_slice(&self.logical_start.to_le_bytes());
        let crc = crate::storage::crc32(&b[..60]);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8]) -> Result<PartHeader, String> {
        if b.len() < PART_HEADER || &b[..8] != b"DSBPART1" || crate::storage::crc32(&b[..60]) != le32(b, 60) {
            return Err("not a DSB part file".into());
        }
        Ok(PartHeader { archive_id: arr(b, 8), number: le32(b, 24), logical_start: le64(b, 32) })
    }
}

/// File name of part `number` (1-based) for an archive named `base` ("X.dsb"): the first
/// part is X.dsb itself, the next X.dsb.002, X.dsb.003, … `partial` asks for the ending
/// older versions gave a part being written.
pub fn part_name(base: &str, number: u32, partial: bool) -> String {
    let name = if number <= 1 { base.to_string() } else { format!("{base}.{number:03}") };
    if partial { format!("{name}.partial") } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::crypto::Kdf;

    fn header(slots: Vec<Slot>) -> Header {
        Header {
            major: MAJOR,
            minor: MINOR,
            required: if slots.is_empty() { 0 } else { required::ENCRYPTED },
            optional: 0,
            archive_id: [7; 16],
            created: 1_800_000_000,
            split: 0,
            chunk_size: 4 << 20,
            slots,
            public: br#"{"tool":"test"}"#.to_vec(),
            mac: [0; 32],
        }
    }

    #[test]
    fn header_round_trip_and_damage() {
        let slot = Slot { kind: SlotKind::Password, kdf: Kdf::TEST, salt: [1; 32], wrapped: [2; 72] };
        for h in [header(vec![]), header(vec![slot])] {
            let b = h.encode();
            assert_eq!(b.len(), h.len());
            assert_eq!(Header::decode(&b).unwrap(), h);
            for at in [0, 9, 20, 40, 75, b.len() - 40] {
                let mut bad = b.clone();
                bad[at] ^= 0x10;
                assert!(Header::decode(&bad).is_err(), "byte {at}");
            }
            assert!(Header::decode(&b[..b.len() - 1]).is_err());
        }
    }

    #[test]
    fn unknown_versions_and_features_are_refused() {
        let mut h = header(vec![]);
        h.major = 2;
        assert!(Header::decode(&h.encode()).unwrap_err().contains("version 2"));
        let mut h = header(vec![]);
        h.required |= 1 << 40;
        assert!(Header::decode(&h.encode()).is_err());
        let mut h = header(vec![]);
        h.optional |= 1 << 40; // optional: ignored
        assert!(Header::decode(&h.encode()).is_ok());
        // A hostile length claim is refused before anything is allocated.
        let mut b = header(vec![]).encode();
        b[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Header::decode(&b).is_err());
    }

    #[test]
    fn records_and_index() {
        let r = RecordHeader::new(Kind::Chunk, true, 5, b"payload");
        let b = r.encode();
        assert_eq!(RecordHeader::decode(&b).unwrap(), r);
        assert!(r.payload_ok(b"payload") && !r.payload_ok(b"payloaD"));
        let mut bad = b;
        bad[10] ^= 1;
        assert!(RecordHeader::decode(&bad).is_err());
        // An oversized payload claim is refused even with a valid checksum.
        let mut huge = RecordHeader::new(Kind::Chunk, false, 1, b"x");
        huge.payload_len = u32::MAX;
        assert!(RecordHeader::decode(&huge.encode()).is_err());

        let p = Prelude { source: 1 << 40, object_offset: 0, length: 4096, encoding: 2, part: 3, hash: [9; 32] };
        let e = IndexEntry { seq: 2, at: 1000, record_len: 200, stored_len: 160, prelude: p };
        let mut out = Vec::new();
        e.encode(&mut out);
        assert_eq!(out.len(), INDEX_ENTRY);
        assert_eq!(IndexEntry::decode_all(&out).unwrap(), vec![e]);
        assert!(IndexEntry::decode_all(&out[1..]).is_err());
        let mut zero_len = out.clone();
        zero_len[40..44].fill(0);
        assert!(IndexEntry::decode_all(&zero_len).is_err());
    }

    #[test]
    fn trailer_and_parts() {
        let t = Trailer { archive_id: [3; 16], chunks: 9, stream_len: 12345, parts: 2, records_root: [4; 32], mac: [5; 32], ..Default::default() };
        assert_eq!(Trailer::decode(&t.encode()).unwrap(), t);
        let p = PartHeader { archive_id: [1; 16], number: 3, logical_start: 1 << 30 };
        assert_eq!(PartHeader::decode(&p.encode()).unwrap(), p);
        assert_eq!(part_name("X.dsb", 1, false), "X.dsb");
        assert_eq!(part_name("X.dsb", 12, true), "X.dsb.012.partial");
    }
}
