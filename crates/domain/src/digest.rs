//! SHA-256 digests in the lowercase hex form records, bindings and checks compare.

use sha2::{Digest as _, Sha256};

use crate::facts::ids::hex;

/// The SHA-256 of `bytes` in lowercase hex, as Python's `hashlib.sha256(bytes).hexdigest()`
/// gives.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_the_abc_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
