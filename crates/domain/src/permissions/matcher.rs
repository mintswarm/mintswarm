//! Matchers of any capability, why one is refused, and the file names of permission rules.

use std::fmt;

use super::{Capability, PathGlob, ShellMatcher};
use crate::digest::sha256_hex;
use crate::names::named_enum;

/// The longest slug of a file name, in characters.
const SLUG_LENGTH: usize = 48;

/// How many hex digits of the digest a file name holds.
const HASH_LENGTH: usize = 12;

named_enum! {
    /// Why a matcher's text is refused.
    pub enum BadMatcher {
        /// No token, or an empty glob.
        Empty => "empty matcher",
        /// A control character. In a shell matcher, a quoted tab or newline is literal.
        ControlCharacter => "control character",
        /// Shell: an unquoted `*`, `?` or `[`; tokens are literal.
        Glob => "unquoted glob character",
        /// Shell: an unquoted operator, redirection, newline, parenthesis, brace or `!`.
        Operator => "unquoted operator",
        /// Shell: a `$` or a backtick that single quotes or a backslash do not make literal.
        Expansion => "expansion",
        /// Shell: a backslash before a newline.
        Continuation => "continuation",
        /// Shell: an unfinished quote or a lone final backslash.
        Unfinished => "unfinished quote",
        /// Path: a leading `/`.
        AbsolutePath => "absolute path",
        /// Path: an empty segment, a trailing `/` included.
        EmptySegment => "empty segment",
        /// Path: a `.` or `..` segment.
        DotSegment => "dot segment",
        /// Path: a `[` or `]`.
        Class => "character class",
        /// Path: a `{` or `}`.
        Braces => "braces",
        /// Path: a backslash.
        Backslash => "backslash",
        /// Path: `**` as a part of a segment.
        PartialDoubleStar => "`**` inside a segment",
        /// Path: an exact matcher, which only `shell` has.
        ExactPath => "exact path matcher",
    }
}

impl std::error::Error for BadMatcher {}

/// The part of a permission rule that says which uses of its capability it covers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Matcher {
    /// A matcher of `shell`.
    Shell(ShellMatcher),
    /// A matcher of `read`, `search` or `edit`.
    Path(PathGlob),
}

impl Matcher {
    /// Reads `text` in the language of `capability`.
    ///
    /// # Errors
    ///
    /// What the language refuses, and `exact` with a capability other than `shell`.
    pub fn parse(capability: Capability, text: &str, exact: bool) -> Result<Matcher, BadMatcher> {
        match capability {
            Capability::Shell => ShellMatcher::parse(text, exact).map(Matcher::Shell),
            Capability::Read | Capability::Search | Capability::Edit if exact => {
                Err(BadMatcher::ExactPath)
            }
            Capability::Read | Capability::Search | Capability::Edit => {
                PathGlob::parse(text).map(Matcher::Path)
            }
        }
    }

    /// Whether this is an exact shell matcher.
    pub fn is_exact(&self) -> bool {
        matches!(self, Matcher::Shell(matcher) if matcher.is_exact())
    }

    /// Whether every use `other` matches is matched by this matcher, for one capability. A shell
    /// and a path matcher never cover each other.
    pub fn covers(&self, other: &Matcher) -> bool {
        match (self, other) {
            (Matcher::Shell(matcher), Matcher::Shell(other)) => matcher.covers(other),
            (Matcher::Path(glob), Matcher::Path(other)) => glob.covers(other),
            _ => false,
        }
    }

    /// The name of the file that holds a rule with this matcher, `<slug>--<hash>.yaml`: the
    /// canonical form as a slug, then the first digits of its sha256, after an `=` when the
    /// matcher is exact.
    pub fn file_name(&self) -> String {
        let canonical = self.to_string();
        let slug = canonical
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|run| !run.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        // The slug is ASCII, so its bytes are its characters.
        let slug = &slug[..slug.len().min(SLUG_LENGTH)];
        let exact = if self.is_exact() { "=" } else { "" };
        let digest = sha256_hex(canonical.as_bytes());
        format!("{slug}--{exact}{}.yaml", &digest[..HASH_LENGTH])
    }
}

/// The canonical form. It does not say whether the matcher is exact.
impl fmt::Display for Matcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Matcher::Shell(matcher) => matcher.fmt(f),
            Matcher::Path(glob) => glob.fmt(f),
        }
    }
}
