//! SHA-256 digests in the lowercase hex form records, bindings and checks compare, and the
//! canonical JSON form they are taken over: every object's keys sorted, with no whitespace.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::facts::ids::hex;

/// The SHA-256 of `bytes` in lowercase hex, as Python's `hashlib.sha256(bytes).hexdigest()`
/// gives.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The canonical form of a JSON value: its JSON with every object's keys sorted, with no
/// whitespace. The bytes do not depend on how the value was parsed or built.
pub fn canonical_json(value: &Value) -> Vec<u8> {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<&String> = object.keys().collect();
                keys.sort();
                out.push('{');
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(&Value::String(key.clone()), out);
                    out.push(':');
                    if let Some(value) = object.get(key) {
                        write(value, out);
                    }
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            scalar => {
                let _ = write!(out, "{scalar}");
            }
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_sorted_keys_with_no_whitespace() {
        let value = serde_json::json!({"b": [1, {"d": null, "c": "x y"}], "a": true});
        assert_eq!(
            canonical_json(&value),
            br#"{"a":true,"b":[1,{"c":"x y","d":null}]}"#.to_vec()
        );
    }

    #[test]
    fn hashes_the_abc_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
