//! The idempotency key a filing writes into an issue's body (#790): a hidden marker line,
//! `<!-- mintswarm: key K -->`, as the body's last line, by which a later or retried filing finds
//! the issue among the bee's issues instead of filing it again.
//!
//! A key is 1 to [`MAX_LEN`] characters of ASCII letters, digits and `. _ / : -`, so it can never
//! end the HTML comment early. [`with_key`] appends the marker, [`key_of`] reads it back from the
//! body's last non-empty line, and [`holds_key_marker`] tells whether any line of a body is a key
//! marker, which a filing refuses before it adds its own.

use std::fmt;

/// The longest key, in characters.
pub const MAX_LEN: usize = 128;

/// What opens a key marker line.
const OPEN: &str = "<!-- mintswarm: key ";

/// What closes a key marker line.
const CLOSE: &str = " -->";

/// A checked idempotency key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IssueKey(String);

/// Why a key was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// The key is empty or longer than [`MAX_LEN`] characters.
    Length,
    /// The key holds a character other than ASCII letters, digits and `. _ / : -`.
    Character,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::Length => write!(f, "a key is 1 to {MAX_LEN} characters long"),
            KeyError::Character => {
                f.write_str("a key holds only ASCII letters, digits and . _ / : -")
            }
        }
    }
}

impl std::error::Error for KeyError {}

impl IssueKey {
    /// `text` as a key, when it is 1 to [`MAX_LEN`] characters of ASCII letters, digits and
    /// `. _ / : -`.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        if text.is_empty() || text.len() > MAX_LEN {
            return Err(KeyError::Length);
        }
        if !text.bytes().all(is_key_byte) {
            return Err(KeyError::Character);
        }
        Ok(Self(text.to_owned()))
    }

    /// The key's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IssueKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b':' | b'-')
}

/// The marker line of `key`, without a line end.
pub fn marker(key: &IssueKey) -> String {
    format!("{OPEN}{key}{CLOSE}")
}

/// `body` with `key`'s marker as its last line: a body that does not end in a line end gets one
/// first, and an empty body is the marker alone.
pub fn with_key(body: &str, key: &IssueKey) -> String {
    let mut out = String::with_capacity(body.len() + OPEN.len() + key.0.len() + CLOSE.len() + 1);
    out.push_str(body);
    if !body.is_empty() && !body.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&marker(key));
    out
}

/// The key a marker line holds, `None` when `line` (a trailing `\r` trimmed) is no key marker or
/// its key is not a valid key.
fn key_in(line: &str) -> Option<IssueKey> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let key = line.strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
    IssueKey::parse(key).ok()
}

/// The key `body` carries: its last non-empty line, a trailing `\r` trimmed, read as a key
/// marker. `None` when that line is no marker.
pub fn key_of(body: &str) -> Option<IssueKey> {
    let last = body
        .lines()
        .rev()
        .find(|line| !line.trim_end_matches('\r').is_empty())?;
    key_in(last)
}

/// Whether any line of `body` is a key marker line, whatever key it holds.
pub fn holds_key_marker(body: &str) -> bool {
    body.lines().any(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        line.trim_start().starts_with(OPEN)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> IssueKey {
        IssueKey::parse(text).unwrap()
    }

    #[test]
    fn a_key_round_trips_through_the_body() {
        let k = key("qa/1234:q2.answer_v-1");
        let body = with_key("Some text.\n\nMore.", &k);
        assert_eq!(
            body,
            "Some text.\n\nMore.\n<!-- mintswarm: key qa/1234:q2.answer_v-1 -->"
        );
        assert_eq!(key_of(&body), Some(k.clone()));
        assert_eq!(key_of(&with_key("ends\n", &k)), Some(k.clone()));
        assert_eq!(with_key("", &k), marker(&k));
        assert_eq!(key_of(&with_key("", &k)), Some(k.clone()));
        // Trailing blank lines GitHub may add are skipped.
        assert_eq!(key_of(&format!("{}\n\n", with_key("x", &k))), Some(k));
    }

    #[test]
    fn keys_hold_only_the_allowed_characters_and_length() {
        assert_eq!(IssueKey::parse(""), Err(KeyError::Length));
        assert_eq!(
            IssueKey::parse(&"a".repeat(MAX_LEN + 1)),
            Err(KeyError::Length)
        );
        assert!(IssueKey::parse(&"a".repeat(MAX_LEN)).is_ok());
        for bad in ["a>b", "a b", "a-->", "é", "a\nb", "a\"b", "a!b"] {
            assert_eq!(IssueKey::parse(bad), Err(KeyError::Character), "{bad}");
        }
        assert_eq!(key("A.z_0/9:-").as_str(), "A.z_0/9:-");
    }

    #[test]
    fn crlf_bodies_read_their_key() {
        let body = "Line one\r\nLine two\r\n<!-- mintswarm: key k-1 -->\r\n";
        assert_eq!(key_of(body), Some(key("k-1")));
        assert!(holds_key_marker(body));
    }

    #[test]
    fn a_body_without_a_marker_has_no_key() {
        assert_eq!(key_of(""), None);
        assert_eq!(key_of("plain text\n"), None);
        assert!(!holds_key_marker("plain text\n<!-- mintswarm: steer -->"));
        // A marker that is not the last line is held but carries no key.
        let body = "<!-- mintswarm: key k -->\nafter";
        assert_eq!(key_of(body), None);
        assert!(holds_key_marker(body));
        // A marker with a key that is not valid is no key, but is still a marker line.
        let body = "<!-- mintswarm: key a b -->";
        assert_eq!(key_of(body), None);
        assert!(holds_key_marker(body));
    }
}
