//! Compression of chunks, done while the backup is written. Each chunk is compressed on
//! its own, so any chunk can be restored without the others.
//!
//! Adaptive: a chunk is stored as it is when compressing did not make it smaller, and
//! compression is skipped for chunks a byte histogram shows to be near-random (already
//! compressed or encrypted data), where trying costs time and saves nothing. A chunk of
//! zeros is stored as a marker only.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Algorithm {
    None,
    Lz4,
    Zstd,
}

/// How a stored chunk was encoded. Stored in each chunk's record and index entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Encoding {
    Raw = 0,
    Lz4 = 1,
    Zstd = 2,
    /// All zeros: nothing stored.
    Zero = 3,
}

impl Encoding {
    pub fn from_u8(v: u8) -> Option<Encoding> {
        Some(match v {
            0 => Encoding::Raw,
            1 => Encoding::Lz4,
            2 => Encoding::Zstd,
            3 => Encoding::Zero,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compression {
    pub algorithm: Algorithm,
    /// zstd: 1..=22 (19+ is the high-compression range). Ignored otherwise.
    pub level: i32,
    /// Skip compression for chunks that look random.
    pub skip_random: bool,
}

impl Compression {
    pub const RECOMMENDED: Compression = Compression { algorithm: Algorithm::Zstd, level: 3, skip_random: true };

    pub fn check(&self) -> Result<(), String> {
        if self.algorithm == Algorithm::Zstd && !(1..=22).contains(&self.level) {
            return Err("The Zstandard level must be between 1 and 22.".into());
        }
        Ok(())
    }
}

/// Bits of entropy per byte of a sample, from its byte histogram.
pub fn entropy(sample: &[u8]) -> f64 {
    if sample.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for b in sample {
        counts[*b as usize] += 1;
    }
    let n = sample.len() as f64;
    counts.iter().filter(|c| **c > 0).map(|c| {
        let p = f64::from(*c) / n;
        -p * p.log2()
    }).sum()
}

/// Samples taken from a chunk to judge it: four spread-out pieces of 4 KiB.
fn looks_random(data: &[u8]) -> bool {
    if data.len() < 64 * 1024 {
        return false;
    }
    let piece = 4096;
    let step = (data.len() - piece) / 3;
    (0..4).all(|i| entropy(&data[i * step..i * step + piece]) > 7.95)
}

/// Encodes one chunk. Returns the encoding used and the stored bytes.
pub fn encode(data: &[u8], c: &Compression) -> (Encoding, Vec<u8>) {
    if data.iter().all(|b| *b == 0) {
        return (Encoding::Zero, Vec::new());
    }
    if c.algorithm == Algorithm::None || (c.skip_random && looks_random(data)) {
        return (Encoding::Raw, data.to_vec());
    }
    let packed = match c.algorithm {
        Algorithm::Lz4 => (Encoding::Lz4, lz4_flex::block::compress(data)),
        Algorithm::Zstd => match zstd::bulk::compress(data, c.level) {
            Ok(v) => (Encoding::Zstd, v),
            Err(_) => return (Encoding::Raw, data.to_vec()),
        },
        Algorithm::None => unreachable!(),
    };
    if packed.1.len() < data.len() { packed } else { (Encoding::Raw, data.to_vec()) }
}

/// Decodes one chunk into exactly `length` bytes. Refuses anything that does not come
/// out at exactly that length, so a crafted chunk cannot make it allocate more.
pub fn decode(encoding: Encoding, stored: &[u8], length: usize) -> Result<Vec<u8>, String> {
    let out = match encoding {
        Encoding::Zero => vec![0u8; length],
        Encoding::Raw => stored.to_vec(),
        Encoding::Lz4 => lz4_flex::block::decompress(stored, length).map_err(|e| format!("LZ4: {e}"))?,
        Encoding::Zstd => zstd::bulk::decompress(stored, length).map_err(|e| format!("Zstandard: {e}"))?,
    };
    if out.len() != length {
        return Err(format!("A chunk decoded to {} bytes instead of {length}.", out.len()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(n: usize) -> Vec<u8> {
        (0..n).map(|i| b"the quick brown fox jumps over the lazy dog "[i % 44]).collect()
    }

    #[test]
    fn round_trips_and_adapts() {
        let data = text(1 << 20);
        for alg in [Algorithm::Lz4, Algorithm::Zstd, Algorithm::None] {
            let c = Compression { algorithm: alg, level: 3, skip_random: true };
            let (e, s) = encode(&data, &c);
            assert_eq!(decode(e, &s, data.len()).unwrap(), data);
            if alg != Algorithm::None {
                assert!(s.len() < data.len() / 10);
            }
        }
        let (e, s) = encode(&vec![0u8; 4096], &Compression::RECOMMENDED);
        assert_eq!((e, s.len()), (Encoding::Zero, 0));
        // Random data is stored raw, whether skipped by the sampler or not.
        let random: Vec<u8> = (0..1 << 20).map(|i: u32| blake3::hash(&i.to_le_bytes()).as_bytes()[0]).collect();
        assert_eq!(encode(&random, &Compression::RECOMMENDED).0, Encoding::Raw);
        assert_eq!(encode(&random, &Compression { skip_random: false, ..Compression::RECOMMENDED }).0, Encoding::Raw);
    }

    #[test]
    fn decode_refuses_wrong_lengths() {
        let data = text(10000);
        let (e, s) = encode(&data, &Compression::RECOMMENDED);
        assert!(decode(e, &s, 9999).is_err());
        assert!(decode(e, &s[..s.len() / 2], 10000).is_err());
        assert!(decode(Encoding::Raw, &[1, 2, 3], 4).is_err());
    }
}
