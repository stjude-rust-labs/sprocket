//! Hashing utilities for RO-Crates.

use std::path::Path;

use base16ct::HexDisplay;
use digest_io::IoWrapper;
use sha2::Digest;
use sha2::Sha256;

/// Computes the SHA-256 of a file as a lowercase hex string.
pub(super) fn sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = IoWrapper(Sha256::new());
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", HexDisplay(&hasher.0.finalize())))
}
