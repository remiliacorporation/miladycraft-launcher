use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HashAlgorithm {
    Sha1,
    Sha256,
    Sha512,
}

impl HashAlgorithm {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sha1" | "sha-1" => Ok(Self::Sha1),
            "sha256" | "sha-256" => Ok(Self::Sha256),
            "sha512" | "sha-512" => Ok(Self::Sha512),
            other => bail!("unsupported hash algorithm '{other}'"),
        }
    }

    pub const fn expected_hex_len(self) -> usize {
        match self {
            Self::Sha1 => 40,
            Self::Sha256 => 64,
            Self::Sha512 => 128,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HashSpec {
    pub algorithm: HashAlgorithm,
    pub value: String,
}

impl HashSpec {
    pub fn new(algorithm: HashAlgorithm, value: impl Into<String>) -> Result<Self> {
        let value = value.into().trim().to_ascii_lowercase();
        if value.len() != algorithm.expected_hex_len()
            || !value.bytes().all(|b| b.is_ascii_hexdigit())
        {
            bail!(
                "invalid {} digest length or characters: '{value}'",
                algorithm.as_str()
            );
        }
        Ok(Self { algorithm, value })
    }

    pub fn sha256(value: impl Into<String>) -> Result<Self> {
        Self::new(HashAlgorithm::Sha256, value)
    }

    pub fn sha1(value: impl Into<String>) -> Result<Self> {
        Self::new(HashAlgorithm::Sha1, value)
    }
}

pub fn sha1_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha1::digest(bytes))
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn sha512_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha512::digest(bytes))
}

pub fn hash_bytes(algorithm: HashAlgorithm, bytes: &[u8]) -> String {
    match algorithm {
        HashAlgorithm::Sha1 => sha1_bytes(bytes),
        HashAlgorithm::Sha256 => sha256_bytes(bytes),
        HashAlgorithm::Sha512 => sha512_bytes(bytes),
    }
}

pub fn hash_file(algorithm: HashAlgorithm, path: &Path) -> Result<String> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut buf = vec![0_u8; 64 * 1024];
    match algorithm {
        HashAlgorithm::Sha1 => {
            let mut hasher = Sha1::new();
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(hex::encode(hasher.finalize()))
        }
        HashAlgorithm::Sha256 => {
            let mut hasher = Sha256::new();
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(hex::encode(hasher.finalize()))
        }
        HashAlgorithm::Sha512 => {
            let mut hasher = Sha512::new();
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(hex::encode(hasher.finalize()))
        }
    }
}

pub fn verify_bytes(spec: &HashSpec, bytes: &[u8]) -> bool {
    hash_bytes(spec.algorithm, bytes).eq_ignore_ascii_case(&spec.value)
}
