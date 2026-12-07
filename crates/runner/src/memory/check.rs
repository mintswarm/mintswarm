//! The memory output check: the runner's check of a memory before it is written to the memory
//! store. It passes the memory or refuses it with one [`Reason`], `format`, `scope` or `secret`,
//! and the id of the rule that failed, never the text that matched.
//!
//! The rules are one table, checked in order; the first that breaks gives the refusal.
//! The scope rules check only the shape of a stage step or component name and of the path, never
//! whether the step or component exists. The secret rules scan the title, `applies_when`, the
//! body, each `paths` entry, `evidence`, and the scope's step or component name.

use std::fmt;

use mintswarm_domain::ids::RepoKey;

use super::{Memory, Scope, scope_path_matches};

/// Why a memory is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// A required field is empty, absent or not on one line.
    Format,
    /// The scope's name or the memory's path does not have the layout's shape.
    Scope,
    /// The memory holds something that looks like a secret or a local path.
    Secret,
}

impl Reason {
    /// The reason as text: `format`, `scope` or `secret`.
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Format => "format",
            Reason::Scope => "scope",
            Reason::Secret => "secret",
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A refused memory: the reason and the id of the rule that failed. It holds no text of the
/// memory, so it can never quote what matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Refusal {
    /// Why the memory is refused.
    pub reason: Reason,
    /// The id of the rule that failed, such as `title-empty`.
    pub rule: &'static str,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.reason, self.rule)
    }
}

impl std::error::Error for Refusal {}

/// One row of the rule table.
struct Rule {
    /// The rule's id, which a refusal carries.
    id: &'static str,
    /// The reason a refusal by the rule gives.
    reason: Reason,
    /// Whether the memory at the path breaks the rule.
    breaks: fn(&Memory, &str) -> bool,
}

/// The rules, in the order they are checked.
const RULES: &[Rule] = &[
    Rule {
        id: "title-empty",
        reason: Reason::Format,
        breaks: |memory, _| memory.title.trim().is_empty(),
    },
    Rule {
        id: "body-empty",
        reason: Reason::Format,
        breaks: |memory, _| memory.body.trim().is_empty(),
    },
    Rule {
        id: "applies-when-missing",
        reason: Reason::Format,
        breaks: |memory, _| {
            memory
                .applies_when
                .as_deref()
                .is_none_or(|text| text.trim().is_empty())
        },
    },
    Rule {
        id: "applies-when-multiline",
        reason: Reason::Format,
        breaks: |memory, _| {
            memory
                .applies_when
                .as_deref()
                .is_some_and(|text| text.contains(['\n', '\r']))
        },
    },
    Rule {
        id: "scope-name",
        reason: Reason::Scope,
        breaks: |memory, _| {
            scope_name(&memory.scope).is_some_and(|name| RepoKey::new(name).is_err())
        },
    },
    Rule {
        id: "scope-path",
        reason: Reason::Scope,
        breaks: |memory, path| !scope_path_matches(&memory.scope, path),
    },
    Rule {
        id: "github-token",
        reason: Reason::Secret,
        breaks: |memory, _| scanned_texts(memory).any(has_github_token),
    },
    Rule {
        id: "private-key",
        reason: Reason::Secret,
        breaks: |memory, _| scanned_texts(memory).any(has_private_key),
    },
    Rule {
        id: "aws-key-id",
        reason: Reason::Secret,
        breaks: |memory, _| scanned_texts(memory).any(has_aws_key_id),
    },
    Rule {
        id: "absolute-path",
        reason: Reason::Secret,
        breaks: |memory, _| {
            memory.paths.iter().any(|path| is_absolute_entry(path))
                || scanned_texts(memory).any(has_absolute_path)
        },
    },
];

/// Passes `memory`, to be written at `path` in the memory store, or refuses it by the first rule
/// of the rule table it breaks.
pub fn check(memory: &Memory, path: &str) -> Result<(), Refusal> {
    match RULES.iter().find(|rule| (rule.breaks)(memory, path)) {
        None => Ok(()),
        Some(rule) => Err(Refusal {
            reason: rule.reason,
            rule: rule.id,
        }),
    }
}

/// The id and reason of each rule, in the order they are checked.
pub fn rules() -> impl Iterator<Item = (&'static str, Reason)> {
    RULES.iter().map(|rule| (rule.id, rule.reason))
}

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

/// The one absolute path the absolute-path rule lets through, as a whole path only: it names no
/// file and leaks no local layout.
const NULL_DEVICE: &str = "/dev/null";

/// The name of a stage or component scope.
fn scope_name(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::Project => None,
        Scope::Stage(name) | Scope::Component(name) => Some(name),
    }
}

/// The texts the secret rules scan: the title, `applies_when`, the body, each `paths` entry,
/// `evidence` and the scope's name.
fn scanned_texts(memory: &Memory) -> impl Iterator<Item = &str> {
    [memory.title.as_str(), memory.body.as_str()]
        .into_iter()
        .chain(memory.applies_when.as_deref())
        .chain(memory.paths.iter().map(String::as_str))
        .chain(memory.evidence.as_deref())
        .chain(scope_name(&memory.scope))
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

/// Whether `text` holds a GitHub token: a prefix of [`GITHUB_PREFIXES`] at a word start followed
/// by at least 20 ASCII letters and digits, or [`GITHUB_PAT_PREFIX`] at a word start followed by
/// at least 20 ASCII letters, digits and `_`.
fn has_github_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|at| {
        if !word_start(bytes, at) {
            return false;
        }
        let rest = &bytes[at..];
        if GITHUB_PREFIXES
            .iter()
            .any(|prefix| rest.starts_with(prefix.as_bytes()))
        {
            run_len(bytes, at + 4, |byte| byte.is_ascii_alphanumeric()) >= GITHUB_TOKEN_MIN
        } else if rest.starts_with(GITHUB_PAT_PREFIX.as_bytes()) {
            run_len(bytes, at + GITHUB_PAT_PREFIX.len(), |byte| {
                byte.is_ascii_alphanumeric() || byte == b'_'
            }) >= GITHUB_TOKEN_MIN
        } else {
            false
        }
    })
}

/// Whether `text` holds the opening line of a PEM private key: `-----BEGIN `, a label of
/// upper-case letters, digits and spaces ending in `PRIVATE KEY`, then `-----`.
fn has_private_key(text: &str) -> bool {
    const BEGIN: &str = "-----BEGIN ";
    const DASHES: &str = "-----";
    text.match_indices(BEGIN).any(|(at, _)| {
        let rest = &text[at + BEGIN.len()..];
        let label_len = run_len(rest.as_bytes(), 0, |byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b' '
        });
        rest[..label_len].ends_with("PRIVATE KEY") && rest[label_len..].starts_with(DASHES)
    })
}

/// Whether `text` holds an AWS access key id: a prefix of [`AWS_PREFIXES`] at a word start, then
/// exactly 16 upper-case letters or digits, not followed by an ASCII letter or digit.
fn has_aws_key_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|at| {
        word_start(bytes, at)
            && AWS_PREFIXES
                .iter()
                .any(|prefix| bytes[at..].starts_with(prefix.as_bytes()))
            && {
                let start = at + 4;
                let len = run_len(bytes, start, |byte| {
                    byte.is_ascii_uppercase() || byte.is_ascii_digit()
                });
                len == AWS_KEY_REST
                    && bytes
                        .get(start + len)
                        .is_none_or(|byte| !byte.is_ascii_alphanumeric())
            }
    })
}

/// Whether a `paths` entry is absolute: it starts with `/`, `\`, `~` or a drive letter, and is
/// not [`NULL_DEVICE`].
fn is_absolute_entry(path: &str) -> bool {
    path != NULL_DEVICE && (path.starts_with(['/', '\\', '~']) || is_drive_path(path.as_bytes()))
}

/// Whether `bytes` starts with a drive letter path: an ASCII letter, `:`, then `\` or `/`.
fn is_drive_path(bytes: &[u8]) -> bool {
    matches!(bytes, [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic())
}

/// Whether `text` holds an absolute path in free text, starting where [`path_may_start`]
/// holds: `~/` or a run of `/`, each followed by a name, a UNC path, a drive letter path, or a
/// `file:` URL whatever its host. Any other `//` right after `:` opens a URL's host and is not a
/// path, and neither is the `/` of a closing tag such as `</details>`. Only [`NULL_DEVICE`], as
/// a whole path, is exempt: a memory may end up on a public branch.
fn has_absolute_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|at| {
        // Every path shape starts with an ASCII byte, which is always a character boundary.
        if !bytes[at].is_ascii() || !path_may_start(text, at) {
            return false;
        }
        let rest = &bytes[at..];
        match rest {
            [b'~', b'/', next, ..] => is_name_byte(*next),
            [b'/', b'/', next, ..] if at > 0 && bytes[at - 1] == b':' && *next != b'/' => {
                is_file_scheme(text, at - 1)
            }
            [b'/', ..] if at > 0 && bytes[at - 1] == b'<' && is_closing_tag(&rest[1..]) => false,
            [b'/', ..] => {
                let root = run_len(rest, 0, |byte| byte == b'/');
                rest.get(root).is_some_and(|&next| is_name_byte(next)) && !is_null_device(rest)
            }
            [b'\\', b'\\', ..] => is_unc_path(rest),
            _ => is_drive_path(rest),
        }
    })
}

/// Whether a path may start at `at`, a character boundary of `text`: at the start, or after a
/// character that cannot be part of a name or a relative path. Part of one are an alphanumeric
/// character (`char::is_alphanumeric`, so `é` but not `“`, `—` or a non-breaking space), `_`,
/// `.`, `-`, `/`, and a run of `*` that follows `/`, as in a glob. So `and/or`, `2026/12/07`,
/// `./x`, `crates/**/tests` and `café/menu` hold no absolute path, while `HOME:/Users`,
/// `2>/home`, `“/Users`, `*/Users` and `**/tests` do.
fn path_may_start(text: &str, at: usize) -> bool {
    let before = &text[..at];
    let Some(last) = before.chars().next_back() else {
        return true;
    };
    if last == '*' {
        let stars = before.trim_end_matches('*');
        return !stars.ends_with('/');
    }
    !(last.is_alphanumeric() || matches!(last, '_' | '.' | '-' | '/'))
}

/// Whether the `:` at `colon` in `text` ends the scheme `file`, in any case, which itself starts
/// where a path may start.
fn is_file_scheme(text: &str, colon: usize) -> bool {
    const FILE: &[u8] = b"file";
    let bytes = text.as_bytes();
    colon >= FILE.len()
        && bytes[colon - FILE.len()..colon].eq_ignore_ascii_case(FILE)
        && path_may_start(text, colon - FILE.len())
}

/// Whether `after_slash`, the bytes after the `/` of a `</`, goes on with a tag name of ASCII
/// letters, digits, `-`, `.` and `:` that starts with a letter, then `>`.
fn is_closing_tag(after_slash: &[u8]) -> bool {
    let name = run_len(after_slash, 0, |byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':')
    });
    after_slash.first().is_some_and(u8::is_ascii_alphabetic) && after_slash.get(name) == Some(&b'>')
}

/// Whether `rest` starts with a UNC path: two `\`, a name, one or more `\`, then a name, as in
/// `\\server\share`. An escape written in code, such as `\\d+` or `\\n`, is not one.
fn is_unc_path(rest: &[u8]) -> bool {
    let Some(after_root) = rest.strip_prefix(b"\\\\") else {
        return false;
    };
    let server = run_len(after_root, 0, is_name_byte);
    let gap = run_len(after_root, server, |byte| byte == b'\\');
    server > 0
        && gap > 0
        && after_root
            .get(server + gap)
            .is_some_and(|&byte| is_name_byte(byte))
}

/// Whether `byte` can be part of a file name: an ASCII letter, digit, `_`, `-`, `.`, or a byte of
/// a non-ASCII character.
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') || !byte.is_ascii()
}

/// Whether `rest`, which starts with `/`, starts with [`NULL_DEVICE`] as a whole path: followed
/// by the end of the text or a byte that cannot continue a file name. A `/`, a name byte, or a
/// `.` followed by a name byte continues it, so `/dev/null/x` and `/dev/nullx` are other paths,
/// while `/dev/null.` and `/dev/null;` end a sentence.
fn is_null_device(rest: &[u8]) -> bool {
    rest.strip_prefix(NULL_DEVICE.as_bytes())
        .is_some_and(|after| match after {
            [] => true,
            [b'/', ..] => false,
            [b'.', next, ..] => !is_name_byte(*next),
            [b'.'] => true,
            [next, ..] => !is_name_byte(*next),
        })
}
