//! sha256 bindings: a file named by its path and held to the digest of its bytes.

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::records::Bound;

/// The sha256 of `bytes` in lowercase hex, as Python's `hashlib.sha256(bytes).hexdigest()` gives.
pub fn digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// The binding of the file at `path` to the digest of its `bytes`.
pub fn bind(path: impl Into<String>, bytes: &[u8]) -> Bound {
    Bound {
        path: path.into(),
        sha256: digest(bytes),
    }
}

/// Whether `bytes` still have the digest `bound` holds.
pub fn verify(bound: &Bound, bytes: &[u8]) -> bool {
    bound.sha256 == digest(bytes)
}
