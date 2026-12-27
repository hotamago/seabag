//! Checksums of files: the algorithms Seabag offers, and one pass over the data that computes several at once.

use std::io::{self, Read};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::bounded;
use serde::{Deserialize, Serialize};
use sha2::Digest;

/// Bytes per read.
const BLOCK: usize = 1 << 20;

/// Blocks that may wait in a channel before reading waits for the hashers.
const QUEUE: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Algorithm {
    Crc32,
    Md5,
    Sha1,
    Sha256,
    Sha512,
    Blake3,
}

impl Algorithm {
    pub const ALL: [Algorithm; 6] = [
        Algorithm::Crc32,
        Algorithm::Md5,
        Algorithm::Sha1,
        Algorithm::Sha256,
        Algorithm::Sha512,
        Algorithm::Blake3,
    ];

    /// `CRC-32`, `MD5`, `SHA-1`, `SHA-256`, `SHA-512`, `BLAKE3`
    pub fn name(self) -> &'static str {
        match self {
            Algorithm::Crc32 => "CRC-32",
            Algorithm::Md5 => "MD5",
            Algorithm::Sha1 => "SHA-1",
            Algorithm::Sha256 => "SHA-256",
            Algorithm::Sha512 => "SHA-512",
            Algorithm::Blake3 => "BLAKE3",
        }
    }

    /// From a user: case does not matter, `-` and `_` are ignored ("sha-256", "SHA256", "crc32").
    pub fn parse(name: &str) -> Option<Algorithm> {
        let mut normalized = String::with_capacity(name.len());
        for c in name.chars() {
            if c != '-' && c != '_' {
                normalized.extend(c.to_lowercase());
            }
        }
        Some(match normalized.as_str() {
            "crc32" => Algorithm::Crc32,
            "md5" => Algorithm::Md5,
            "sha1" => Algorithm::Sha1,
            "sha256" => Algorithm::Sha256,
            "sha512" => Algorithm::Sha512,
            "blake3" => Algorithm::Blake3,
            _ => return None,
        })
    }

    /// Algorithms whose hex digest has this many characters (8, 32, 40, 64, 128); 64 gives Sha256 and Blake3.
    pub fn by_digest_len(len: usize) -> &'static [Algorithm] {
        match len {
            8 => &[Algorithm::Crc32],
            32 => &[Algorithm::Md5],
            40 => &[Algorithm::Sha1],
            64 => &[Algorithm::Sha256, Algorithm::Blake3],
            128 => &[Algorithm::Sha512],
            _ => &[],
        }
    }
}

/// Read `reader` once and compute all `algorithms` (duplicates allowed, order kept). Digests are lower-case hex.
/// `progress` gets the number of bytes after each block; returning `false` stops with `ErrorKind::Interrupted`.
pub fn digest(
    reader: impl Read,
    algorithms: &[Algorithm],
    progress: impl FnMut(u64) -> bool,
) -> io::Result<Vec<String>> {
    match algorithms {
        // Nothing to compute, so the input is not read.
        [] => Ok(Vec::new()),
        [algorithm] => digest_one(reader, *algorithm, progress),
        _ => digest_many(reader, algorithms, progress),
    }
}

fn digest_one(
    mut reader: impl Read,
    algorithm: Algorithm,
    mut progress: impl FnMut(u64) -> bool,
) -> io::Result<Vec<String>> {
    let mut hasher = Hasher::new(algorithm);
    let mut buffer = vec![0u8; BLOCK];
    let mut total = 0u64;
    loop {
        let n = read_block(&mut reader, &mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        total += n as u64;
        if !progress(total) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
    }
    Ok(vec![hasher.finish()])
}

fn digest_many(
    mut reader: impl Read,
    algorithms: &[Algorithm],
    mut progress: impl FnMut(u64) -> bool,
) -> io::Result<Vec<String>> {
    let mut senders = Vec::with_capacity(algorithms.len());
    let mut receivers = Vec::with_capacity(algorithms.len());
    for _ in algorithms {
        let (sender, receiver) = bounded::<Arc<[u8]>>(QUEUE);
        senders.push(sender);
        receivers.push(receiver);
    }

    thread::scope(|scope| {
        let workers: Vec<_> = algorithms
            .iter()
            .zip(receivers)
            .map(|(&algorithm, receiver)| {
                scope.spawn(move || {
                    let mut hasher = Hasher::new(algorithm);
                    for block in receiver {
                        hasher.update(&block);
                    }
                    hasher.finish()
                })
            })
            .collect();

        let mut buffer = vec![0u8; BLOCK];
        let mut total = 0u64;
        loop {
            let n = read_block(&mut reader, &mut buffer)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            let block: Arc<[u8]> = Arc::from(&buffer[..n]);
            for sender in &senders {
                // A hasher thread only stops when its channel closes, so a failed send means it panicked;
                // joining below brings that panic back.
                let _ = sender.send(Arc::clone(&block));
            }
            if !progress(total) {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
        }
        drop(senders);
        Ok(workers
            .into_iter()
            .map(|worker| match worker.join() {
                Ok(digest) => digest,
                Err(payload) => std::panic::resume_unwind(payload),
            })
            .collect())
    })
}

fn read_block(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buffer) {
            Ok(n) => return Ok(n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// One hasher per algorithm, so a block can be fed to any of them without a trait object.
enum Hasher {
    Crc32(crc32fast::Hasher),
    Md5(md5::Md5),
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
    Blake3(Box<blake3::Hasher>),
}

impl Hasher {
    fn new(algorithm: Algorithm) -> Hasher {
        match algorithm {
            Algorithm::Crc32 => Hasher::Crc32(crc32fast::Hasher::new()),
            Algorithm::Md5 => Hasher::Md5(md5::Md5::new()),
            Algorithm::Sha1 => Hasher::Sha1(sha1::Sha1::new()),
            Algorithm::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            Algorithm::Sha512 => Hasher::Sha512(sha2::Sha512::new()),
            Algorithm::Blake3 => Hasher::Blake3(Box::new(blake3::Hasher::new())),
        }
    }

    fn update(&mut self, block: &[u8]) {
        match self {
            Hasher::Crc32(hasher) => hasher.update(block),
            Hasher::Md5(hasher) => hasher.update(block),
            Hasher::Sha1(hasher) => hasher.update(block),
            Hasher::Sha256(hasher) => hasher.update(block),
            Hasher::Sha512(hasher) => hasher.update(block),
            Hasher::Blake3(hasher) => {
                hasher.update(block);
            }
        }
    }

    fn finish(self) -> String {
        match self {
            Hasher::Crc32(hasher) => format!("{:08x}", hasher.finalize()),
            Hasher::Md5(hasher) => hex(&hasher.finalize()),
            Hasher::Sha1(hasher) => hex(&hasher.finalize()),
            Hasher::Sha256(hasher) => hex(&hasher.finalize()),
            Hasher::Sha512(hasher) => hex(&hasher.finalize()),
            Hasher::Blake3(hasher) => hasher.finalize().to_hex().to_string(),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: &[u8] = &[];
    const ABC: &[u8] = b"abc";

    fn digest_of(reader: impl Read, algorithms: &[Algorithm]) -> Vec<String> {
        digest(reader, algorithms, |_| true).unwrap()
    }

    fn test_data(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    #[test]
    fn names() {
        let names = ["CRC-32", "MD5", "SHA-1", "SHA-256", "SHA-512", "BLAKE3"];
        assert_eq!(Algorithm::ALL.map(Algorithm::name), names);
    }

    #[test]
    fn known_vectors() {
        let vectors = [
            (Algorithm::Crc32, "00000000", "352441c2"),
            (Algorithm::Md5, "d41d8cd98f00b204e9800998ecf8427e", "900150983cd24fb0d6963f7d28e17f72"),
            (
                Algorithm::Sha1,
                "da39a3ee5e6b4b0d3255bfef95601890afd80709",
                "a9993e364706816aba3e25717850c26c9cd0d89d",
            ),
            (
                Algorithm::Sha256,
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                Algorithm::Sha512,
                "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
            ),
            (
                Algorithm::Blake3,
                "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
                "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
            ),
        ];

        for (algorithm, empty, abc) in vectors {
            assert_eq!(digest_of(EMPTY, &[algorithm]), [empty], "{} of empty", algorithm.name());
            assert_eq!(digest_of(ABC, &[algorithm]), [abc], "{} of abc", algorithm.name());
        }

        assert_eq!(digest_of(EMPTY, &Algorithm::ALL), vectors.map(|(_, empty, _)| empty.to_string()));
        assert_eq!(digest_of(ABC, &Algorithm::ALL), vectors.map(|(_, _, abc)| abc.to_string()));
    }

    #[test]
    fn no_algorithms() {
        assert!(digest_of(ABC, &[]).is_empty());
    }

    #[test]
    fn duplicates_keep_order() {
        let digests = digest_of(ABC, &[Algorithm::Sha256, Algorithm::Md5, Algorithm::Sha256]);
        assert_eq!(digests.len(), 3);
        assert_eq!(digests[0], digests[2]);
        assert_eq!(digests[1], "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn parallel_matches_single() {
        let data = test_data(5 * BLOCK + 12_345);
        let all = digest_of(&data[..], &Algorithm::ALL);
        assert_eq!(all.len(), Algorithm::ALL.len());
        for (index, algorithm) in Algorithm::ALL.iter().enumerate() {
            assert_eq!(all[index], digest_of(&data[..], &[*algorithm])[0], "{}", algorithm.name());
        }
    }

    #[test]
    fn progress_stops() {
        let data = test_data(3 * BLOCK);

        let mut calls = 0;
        let result = digest(&data[..], &Algorithm::ALL, |_| {
            calls += 1;
            false
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(calls, 1);

        let mut calls = 0;
        let result = digest(&data[..], &[Algorithm::Sha256], |_| {
            calls += 1;
            false
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(calls, 1);
    }

    #[test]
    fn progress_counts_bytes() {
        let data = test_data(2 * BLOCK + 100);
        let mut totals = Vec::new();
        digest(&data[..], &[Algorithm::Sha256], |total| {
            totals.push(total);
            true
        })
        .unwrap();
        assert_eq!(totals, [BLOCK as u64, 2 * BLOCK as u64, (2 * BLOCK + 100) as u64]);
    }

    #[test]
    fn interrupted_reads_are_retried() {
        let mut reader = Interrupts { data: ABC.to_vec(), position: 0, interruptions: 2 };
        assert_eq!(digest_of(&mut reader, &[Algorithm::Sha256]), digest_of(ABC, &[Algorithm::Sha256]));
    }

    #[test]
    fn parse() {
        for (name, algorithm) in [
            ("crc32", Algorithm::Crc32),
            ("CRC-32", Algorithm::Crc32),
            ("crc_32", Algorithm::Crc32),
            ("md5", Algorithm::Md5),
            ("MD5", Algorithm::Md5),
            ("sha1", Algorithm::Sha1),
            ("SHA-1", Algorithm::Sha1),
            ("sha_1", Algorithm::Sha1),
            ("sha256", Algorithm::Sha256),
            ("SHA-256", Algorithm::Sha256),
            ("sha_256", Algorithm::Sha256),
            ("sha512", Algorithm::Sha512),
            ("SHA-512", Algorithm::Sha512),
            ("blake3", Algorithm::Blake3),
            ("BLAKE3", Algorithm::Blake3),
            ("blake-3", Algorithm::Blake3),
        ] {
            assert_eq!(Algorithm::parse(name), Some(algorithm), "{name}");
        }
        for name in ["", "sha", "sha-384", "crc", "md-4", "blake2", "sha256x", "sha 256"] {
            assert_eq!(Algorithm::parse(name), None, "{name}");
        }
    }

    #[test]
    fn digest_lengths() {
        assert_eq!(Algorithm::by_digest_len(8), [Algorithm::Crc32]);
        assert_eq!(Algorithm::by_digest_len(32), [Algorithm::Md5]);
        assert_eq!(Algorithm::by_digest_len(40), [Algorithm::Sha1]);
        assert_eq!(Algorithm::by_digest_len(64), [Algorithm::Sha256, Algorithm::Blake3]);
        assert_eq!(Algorithm::by_digest_len(128), [Algorithm::Sha512]);
        assert!(Algorithm::by_digest_len(0).is_empty());
        assert!(Algorithm::by_digest_len(63).is_empty());
        assert!(Algorithm::by_digest_len(65).is_empty());
        assert!(Algorithm::by_digest_len(129).is_empty());

        for algorithm in Algorithm::ALL {
            let value = digest_of(EMPTY, &[algorithm]);
            assert!(Algorithm::by_digest_len(value[0].len()).contains(&algorithm), "{}", algorithm.name());
        }
    }

    /// A reader that returns `Interrupted` a few times before it gives its data.
    struct Interrupts {
        data: Vec<u8>,
        position: usize,
        interruptions: usize,
    }

    impl Read for Interrupts {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.interruptions > 0 {
                self.interruptions -= 1;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let n = (self.data.len() - self.position).min(buffer.len());
            buffer[..n].copy_from_slice(&self.data[self.position..self.position + n]);
            self.position += n;
            Ok(n)
        }
    }
}
