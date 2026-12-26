//! Lowercase hexadecimal encoding shared by ids, fingerprints and digests.
use sha2::{Digest, Sha256};
use std::fmt::Write;

/// Encodes bytes as lowercase hexadecimal, two digits per byte.
pub fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(output, "{byte:02x}").expect("writing into a String cannot fail");
    }
    output
}

/// Returns the lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(bytes))
}

/// Format a Memory ID for references in exports and Hook quotes.
pub(crate) fn memory_ref_str(id: &str) -> String {
    format!("m_{}", id.replace('-', ""))
}
