//! Token scrubbing: finds GitHub tokens, AWS access key ids and PEM private keys in text, and
//! replaces each with `[redacted]`.

use std::ops::Range;

use crate::names::named_enum;

/// What replaces each scrubbed span.
pub const REDACTED: &str = "[redacted]";

/// The prefixes of GitHub tokens followed by letters and digits.
const GITHUB_PREFIXES: &[&str] = &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"];

/// The prefix of a fine-grained GitHub token, followed by letters, digits and `_`.
const GITHUB_PAT_PREFIX: &str = "github_pat_";

/// The fewest characters after a GitHub token's prefix that make it a token.
const GITHUB_TOKEN_MIN: usize = 20;

/// The prefixes of AWS access key ids.
const AWS_PREFIXES: &[&str] = &["AKIA", "ASIA"];

/// The characters after an AWS access key id's prefix.
const AWS_KEY_REST: usize = 16;

/// What opens a PEM block.
const PEM_BEGIN: &str = "-----BEGIN ";

/// What closes a PEM block.
const PEM_END: &str = "-----END ";

/// The dashes after a PEM label.
const PEM_DASHES: &str = "-----";

named_enum! {
    /// The kind of a secret a span holds.
    pub enum TokenKind {
        /// A GitHub token.
        GithubToken => "github-token",
        /// An AWS access key id.
        AwsKeyId => "aws-key-id",
        /// A PEM private key.
        PrivateKey => "private-key",
    }
}

/// A secret found in a text: its byte range and its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenSpan {
    /// The byte range, on character boundaries.
    pub range: Range<usize>,
    /// The kind of secret.
    pub kind: TokenKind,
}

/// A text with its secrets replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scrubbed {
    /// The text, each merged span replaced with [`REDACTED`].
    pub text: String,
    /// The spans found in the original text, unmerged, in order of start.
    pub spans: Vec<TokenSpan>,
}

/// Every secret span of `text`, unmerged, in order of start, and by kind for equal starts.
///
/// - A GitHub token runs from its prefix, at a word start, to the end of the whole run of ASCII
///   letters and digits after it, or of letters, digits and `_` after `github_pat_`, when the
///   run holds at least 20 characters.
/// - An AWS access key id is its prefix, at a word start, and exactly 16 upper-case letters or
///   digits, not followed by an ASCII letter or digit.
/// - A private key runs from its `-----BEGIN … PRIVATE KEY-----` line to the end of the closing
///   dashes of the matching `-----END … PRIVATE KEY-----` line, or to the end of the text.
pub fn token_spans(text: &str) -> Vec<TokenSpan> {
    let mut spans = github_tokens(text);
    spans.extend(aws_key_ids(text));
    spans.extend(private_keys(text));
    spans.sort_by_key(|span| (span.range.start, span.kind));
    spans
}

/// `text` with every secret span replaced with [`REDACTED`], overlapping spans merged.
pub fn scrub_tokens(text: &str) -> Scrubbed {
    let spans = token_spans(text);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in &spans {
        match merged.last_mut() {
            Some(last) if span.range.start < last.end => {
                last.end = last.end.max(span.range.end);
            }
            _ => merged.push(span.range.clone()),
        }
    }
    let mut scrubbed = String::with_capacity(text.len());
    let mut at = 0;
    for range in merged {
        scrubbed.push_str(&text[at..range.start]);
        scrubbed.push_str(REDACTED);
        at = range.end;
    }
    scrubbed.push_str(&text[at..]);
    Scrubbed {
        text: scrubbed,
        spans,
    }
}

/// Whether `at` starts a word in `bytes`: it is the start, or the byte before is not an ASCII
/// letter, digit or `_`.
fn word_start(bytes: &[u8], at: usize) -> bool {
    at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_')
}

/// The length of the run of bytes from `at` that `keep` holds for.
fn run_len(bytes: &[u8], at: usize, keep: impl Fn(u8) -> bool) -> usize {
    bytes[at..].iter().take_while(|&&byte| keep(byte)).count()
}

fn github_tokens(text: &str) -> Vec<TokenSpan> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let run = if !word_start(bytes, at) {
            None
        } else if GITHUB_PREFIXES
            .iter()
            .any(|prefix| rest.starts_with(prefix.as_bytes()))
        {
            let start = at + 4;
            Some((
                start,
                run_len(bytes, start, |byte| byte.is_ascii_alphanumeric()),
            ))
        } else if rest.starts_with(GITHUB_PAT_PREFIX.as_bytes()) {
            let start = at + GITHUB_PAT_PREFIX.len();
            let len = run_len(bytes, start, |byte| {
                byte.is_ascii_alphanumeric() || byte == b'_'
            });
            Some((start, len))
        } else {
            None
        };
        match run {
            Some((start, len)) if len >= GITHUB_TOKEN_MIN => {
                spans.push(TokenSpan {
                    range: at..start + len,
                    kind: TokenKind::GithubToken,
                });
                at = start + len;
            }
            _ => at += 1,
        }
    }
    spans
}

fn aws_key_ids(text: &str) -> Vec<TokenSpan> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    for at in 0..bytes.len() {
        let prefixed = AWS_PREFIXES
            .iter()
            .any(|prefix| bytes[at..].starts_with(prefix.as_bytes()));
        if !(prefixed && word_start(bytes, at)) {
            continue;
        }
        let start = at + 4;
        let len = run_len(bytes, start, |byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit()
        });
        let ends = bytes
            .get(start + len)
            .is_none_or(|byte| !byte.is_ascii_alphanumeric());
        if len == AWS_KEY_REST && ends {
            spans.push(TokenSpan {
                range: at..start + len,
                kind: TokenKind::AwsKeyId,
            });
        }
    }
    spans
}

/// The label of a PEM line whose label starts at `at`, when it ends in `PRIVATE KEY` and the
/// dashes follow: the label and the end of the dashes.
fn private_key_label(text: &str, at: usize) -> Option<(&str, usize)> {
    let rest = &text[at..];
    let label_len = run_len(rest.as_bytes(), 0, |byte| {
        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b' '
    });
    let label = &rest[..label_len];
    let closed = label.ends_with("PRIVATE KEY") && rest[label_len..].starts_with(PEM_DASHES);
    closed.then_some((label, at + label_len + PEM_DASHES.len()))
}

fn private_keys(text: &str) -> Vec<TokenSpan> {
    let mut spans = Vec::new();
    let mut from = 0;
    while let Some(found) = text[from..].find(PEM_BEGIN) {
        let start = from + found;
        let Some((label, after_begin)) = private_key_label(text, start + PEM_BEGIN.len()) else {
            from = start + PEM_BEGIN.len();
            continue;
        };
        let closing = format!("{PEM_END}{label}{PEM_DASHES}");
        let end = text[after_begin..]
            .find(&closing)
            .map_or(text.len(), |offset| after_begin + offset + closing.len());
        spans.push(TokenSpan {
            range: start..end,
            kind: TokenKind::PrivateKey,
        });
        from = end;
    }
    spans
}
