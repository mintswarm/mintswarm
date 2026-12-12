//! The GitHub webhook signature check: the HMAC-SHA256 of a delivery's body under the webhook
//! secret, compared in constant time with its `X-Hub-Signature-256` header.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::secret::SecretBytes;

/// The webhook secret. Its `Debug` output is redacted, and it has no `Display`.
#[derive(Clone)]
pub struct WebhookSecret(SecretBytes);

impl WebhookSecret {
    /// Wraps `bytes`, without one trailing `\n` or `\r\n`. `None` when nothing is left.
    pub fn new(mut bytes: Vec<u8>) -> Option<Self> {
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len() - 2);
        } else if bytes.ends_with(b"\n") {
            bytes.truncate(bytes.len() - 1);
        }
        if bytes.is_empty() {
            None
        } else {
            Some(Self(SecretBytes::new(bytes)))
        }
    }
}

impl fmt::Debug for WebhookSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WebhookSecret").field(&self.0).finish()
    }
}

/// The outcome of a signature check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The signature matches the body.
    Valid,
    /// There is no signature header.
    Missing,
    /// The header is malformed, or its signature does not match.
    Bad,
}

impl Verdict {
    /// The name a rejection is logged under, `None` for [`Verdict::Valid`].
    pub fn rejection(self) -> Option<&'static str> {
        match self {
            Self::Valid => None,
            Self::Missing => Some("missing_signature"),
            Self::Bad => Some("bad_signature"),
        }
    }
}

/// Parses `sha256=<64 hex digits>`, in either case, into the 32 signature bytes.
pub fn parse_signature(header: &[u8]) -> Option<[u8; 32]> {
    let hex = header.strip_prefix(b"sha256=")?;
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(hex.as_chunks::<2>().0) {
        *byte = (hex_digit(pair[0])? << 4) | hex_digit(pair[1])?;
    }
    Some(out)
}

fn hex_digit(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// Checks `header`, the `X-Hub-Signature-256` value if there is one, against the HMAC-SHA256
/// of `body` under `secret`. The comparison is `Mac::verify_slice`, which runs in constant time.
pub fn verify(secret: &WebhookSecret, body: &[u8], header: Option<&[u8]>) -> Verdict {
    let Some(header) = header else {
        return Verdict::Missing;
    };
    let Some(signature) = parse_signature(header) else {
        return Verdict::Bad;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.0.expose()) else {
        // HMAC takes keys of any length, so this does not happen; refuse rather than accept.
        return Verdict::Bad;
    };
    mac.update(body);
    match mac.verify_slice(&signature) {
        Ok(()) => Verdict::Valid,
        Err(_) => Verdict::Bad,
    }
}

#[cfg(test)]
mod tests {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    use super::{Verdict, WebhookSecret, parse_signature, verify};

    const SECRET: &[u8] = b"It's a Secret to Everybody";
    const BODY: &[u8] = b"Hello, World!";

    fn header(secret: &[u8], body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("any key length");
        mac.update(body);
        let bytes = mac.finalize().into_bytes();
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("sha256={hex}")
    }

    fn secret() -> WebhookSecret {
        WebhookSecret::new(SECRET.to_vec()).expect("not empty")
    }

    #[test]
    fn a_matching_signature_is_valid() {
        let signature = header(SECRET, BODY);
        assert_eq!(
            verify(&secret(), BODY, Some(signature.as_bytes())),
            Verdict::Valid
        );
    }

    #[test]
    fn github_s_documented_example_is_valid() {
        // GitHub's "Validating webhook deliveries" example: this secret and payload.
        let expected = b"sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert_eq!(verify(&secret(), BODY, Some(expected)), Verdict::Valid);
    }

    #[test]
    fn upper_case_hex_is_valid() {
        let signature = header(SECRET, BODY);
        let upper = format!(
            "sha256={}",
            signature["sha256=".len()..].to_ascii_uppercase()
        );
        assert_eq!(
            verify(&secret(), BODY, Some(upper.as_bytes())),
            Verdict::Valid
        );
    }

    #[test]
    fn a_missing_header_is_missing() {
        assert_eq!(verify(&secret(), BODY, None), Verdict::Missing);
    }

    #[test]
    fn a_malformed_header_is_bad() {
        let signature = header(SECRET, BODY);
        let hex = &signature["sha256=".len()..];
        for malformed in [
            String::new(),
            hex.to_owned(),
            format!("sha1={hex}"),
            format!("sha256={}", &hex[..62]),
            format!("sha256={hex}00"),
            format!("sha256={}zz", &hex[..62]),
        ] {
            assert_eq!(parse_signature(malformed.as_bytes()), None, "{malformed}");
            assert_eq!(
                verify(&secret(), BODY, Some(malformed.as_bytes())),
                Verdict::Bad,
                "{malformed}"
            );
        }
    }

    #[test]
    fn a_mismatched_signature_is_bad() {
        let other_secret = header(b"another secret", BODY);
        let other_body = header(SECRET, b"another body");
        for signature in [other_secret, other_body] {
            assert_eq!(
                verify(&secret(), BODY, Some(signature.as_bytes())),
                Verdict::Bad
            );
        }
    }

    #[test]
    fn rejections_have_their_names() {
        assert_eq!(Verdict::Valid.rejection(), None);
        assert_eq!(Verdict::Missing.rejection(), Some("missing_signature"));
        assert_eq!(Verdict::Bad.rejection(), Some("bad_signature"));
    }

    #[test]
    fn one_trailing_newline_is_dropped() {
        let signature = header(SECRET, BODY);
        for raw in [
            [SECRET, b"\n"].concat(),
            [SECRET, b"\r\n"].concat(),
            SECRET.to_vec(),
        ] {
            let secret = WebhookSecret::new(raw).expect("not empty");
            assert_eq!(
                verify(&secret, BODY, Some(signature.as_bytes())),
                Verdict::Valid
            );
        }
        let kept = WebhookSecret::new([SECRET, b"\n\n"].concat()).expect("not empty");
        assert_eq!(
            verify(&kept, BODY, Some(signature.as_bytes())),
            Verdict::Bad
        );
    }

    #[test]
    fn an_empty_secret_is_refused() {
        for raw in [&b""[..], b"\n", b"\r\n"] {
            assert!(WebhookSecret::new(raw.to_vec()).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn debug_hides_the_secret() {
        let text = format!("{:?}", secret());
        assert!(text.starts_with("WebhookSecret("), "{text}");
        assert!(text.contains("redacted"), "{text}");
        assert!(!text.contains("Everybody"), "{text}");
    }
}
