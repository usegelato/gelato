//! Streaming hashes for download verification.

use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use crate::manifest::{Hash, HashAlgorithm};

pub enum Hasher {
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    #[must_use]
    pub fn new(algorithm: HashAlgorithm) -> Self {
        match algorithm {
            HashAlgorithm::Md5 => Self::Md5(Md5::new()),
            HashAlgorithm::Sha1 => Self::Sha1(Sha1::new()),
            HashAlgorithm::Sha256 => Self::Sha256(Sha256::new()),
            HashAlgorithm::Sha512 => Self::Sha512(Sha512::new()),
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Md5(h) => h.update(data),
            Self::Sha1(h) => h.update(data),
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
        }
    }

    #[must_use]
    pub fn finish(self) -> String {
        let bytes = match self {
            Self::Md5(h) => h.finalize().to_vec(),
            Self::Sha1(h) => h.finalize().to_vec(),
            Self::Sha256(h) => h.finalize().to_vec(),
            Self::Sha512(h) => h.finalize().to_vec(),
        };
        hex(&bytes)
    }
}

/// Lowercase hex, as Scoop writes hashes.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

/// A download whose digest isn't the expected one.
#[derive(Debug, Clone)]
pub struct Mismatch {
    what: String,
    expected: String,
    actual: String,
}

impl std::fmt::Display for Mismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "hash check failed for {}\n  expected: {}\n  actual:   {}",
            self.what, self.expected, self.actual
        )
    }
}

impl std::error::Error for Mismatch {}

/// Checks a computed digest against the expected one; a difference is a [`Mismatch`].
pub fn verify(expected: &Hash, actual: &str, what: &str) -> Result<()> {
    if expected.hex == actual {
        return Ok(());
    }
    Err(Mismatch {
        what: what.to_owned(),
        expected: expected.hex.clone(),
        actual: actual.to_owned(),
    }
    .into())
}

pub fn file_digest(path: &Path, algorithm: HashAlgorithm) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("can't open {}", path.display()))?;
    let mut hasher = Hasher::new(algorithm);
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finish());
        }
        hasher.update(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        let digest = |algorithm| {
            let mut h = Hasher::new(algorithm);
            h.update(b"abc");
            h.finish()
        };
        assert_eq!(
            digest(HashAlgorithm::Md5),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            digest(HashAlgorithm::Sha1),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            digest(HashAlgorithm::Sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
