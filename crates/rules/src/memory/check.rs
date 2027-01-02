//! The memory output check: the check of a memory before it is written to the memory store, which
//! the runner runs before the bee pushes and the plane before the keeper merges or the envoy opens
//! a memory change. It passes the memory or refuses it with one [`Reason`], `format`, `scope` or
//! `secret`, and the id of the rule that failed, never the text that matched.
//!
//! The rules are one table, checked in order; the first that breaks gives the refusal.
//! The scope rules check only the shape of a stage step or component name and of the path, never
//! whether the step or component exists. The secret rules scan the title, `applies_when`, the
//! body, each `paths` entry, `evidence`, and the scope's step or component name, never the
//! provenance. They refuse GitHub tokens, private keys, AWS key ids, absolute paths, and, by the
//! `internal-host` rule, internal host names and private or link-local addresses.
//!
//! A [`MemoryChange`] is checked by [`check_change`]: an add or an edit by [`check`] on its new
//! text, and a remove by [`check_removal`], only for its path's scope shape.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use mintswarm_domain::ids::RepoKey;
use mintswarm_domain::memory::{ChangeKind, Memory, MemoryChange, Scope};
use mintswarm_domain::scrub::{TokenKind, token_spans};

use super::{MemoryParseError, parse, scope_of_path, scope_path_matches};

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
        breaks: |memory, _| scope_name_breaks(&memory.scope),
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
    Rule {
        id: "internal-host",
        reason: Reason::Secret,
        breaks: |memory, _| scanned_texts(memory).any(has_internal_host),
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

/// Passes the removal of `path` from the memory store, or refuses it by the scope rules alone:
/// `scope-path` when `path` is in no scope's directory or is not a memory's path there, and
/// `scope-name` when the stage or component name it holds breaks the [`RepoKey`] rules.
pub fn check_removal(path: &str) -> Result<(), Refusal> {
    let refusal = |rule| Refusal {
        reason: Reason::Scope,
        rule,
    };
    let scope = scope_of_path(path).ok_or(refusal("scope-path"))?;
    if scope_name_breaks(&scope) {
        return Err(refusal("scope-name"));
    }
    if !scope_path_matches(&scope, path) {
        return Err(refusal("scope-path"));
    }
    Ok(())
}

/// Why a [`MemoryChange`] is refused: its new text does not parse, or the memory output check
/// refuses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeRefusal {
    /// The new text of an add or an edit is not a memory file.
    Unparsable(MemoryParseError),
    /// A rule of the memory output check refuses the change.
    Refused(Refusal),
}

impl fmt::Display for ChangeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChangeRefusal::Unparsable(error) => error.fmt(f),
            ChangeRefusal::Refused(refusal) => refusal.fmt(f),
        }
    }
}

impl std::error::Error for ChangeRefusal {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ChangeRefusal::Unparsable(error) => Some(error),
            ChangeRefusal::Refused(refusal) => Some(refusal),
        }
    }
}

/// Passes `change`, or refuses it. For an add or an edit, `text` is the new text, which must parse
/// and pass [`check`] at the change's path. A remove is checked by [`check_removal`] on its path
/// alone, and `text` is never read.
pub fn check_change(change: &MemoryChange, text: &str) -> Result<(), ChangeRefusal> {
    match change.kind {
        ChangeKind::Add | ChangeKind::Edit => {
            let memory = parse(text).map_err(ChangeRefusal::Unparsable)?;
            check(&memory, &change.path).map_err(ChangeRefusal::Refused)
        }
        ChangeKind::Remove => check_removal(&change.path).map_err(ChangeRefusal::Refused),
    }
}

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

/// Whether the name of a stage or component scope breaks the [`RepoKey`] rules.
fn scope_name_breaks(scope: &Scope) -> bool {
    scope_name(scope).is_some_and(|name| RepoKey::new(name).is_err())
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

/// The length of the run of bytes from `at` that `keep` holds for.
fn run_len(bytes: &[u8], at: usize, keep: impl Fn(u8) -> bool) -> usize {
    bytes[at..].iter().take_while(|&&byte| keep(byte)).count()
}

/// Whether `text` holds a span of `kind`, by the domain's token rules.
fn has_token(text: &str, kind: TokenKind) -> bool {
    token_spans(text).iter().any(|span| span.kind == kind)
}

/// Whether `text` holds a GitHub token.
fn has_github_token(text: &str) -> bool {
    has_token(text, TokenKind::GithubToken)
}

/// Whether `text` holds the opening line of a PEM private key.
fn has_private_key(text: &str) -> bool {
    has_token(text, TokenKind::PrivateKey)
}

/// Whether `text` holds an AWS access key id.
fn has_aws_key_id(text: &str) -> bool {
    has_token(text, TokenKind::AwsKeyId)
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

/// The suffixes of internal host names, in lower case, each with its leading `.`.
const INTERNAL_SUFFIXES: &[&str] = &[".internal", ".local", ".corp", ".lan", ".home.arpa"];

/// Whether `byte` can be part of a host run: an ASCII letter or digit, `.`, `-` or `_`.
fn is_host_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')
}

/// Whether `byte` can be part of an IPv6 run: an ASCII hex digit, `:` or `.`.
fn is_ipv6_byte(byte: u8) -> bool {
    byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.')
}

/// Whether `text` names an internal host or address. Every maximal run of ASCII letters, digits,
/// `.`, `-` and `_`, its trailing `.` stripped, is looked at: it is an internal host name when,
/// in lower case, it ends with one of [`INTERNAL_SUFFIXES`] after a non-empty label and does not
/// start with `.`, so `build.internal` is one and `settings.local.json` and `.env.local` are
/// not; and it is an internal address when it is a whole IPv4 address that is private or link
/// local, such as `10.1.2.3` or `169.254.0.1`. Every maximal run of hex digits, `:` and `.` that
/// follows no ASCII letter or digit is an internal address when it is a link-local unicast IPv6
/// address, such as `fe80::1`.
fn has_internal_host(text: &str) -> bool {
    let bytes = text.as_bytes();
    let runs = |keep: fn(u8) -> bool| {
        let mut at = 0;
        std::iter::from_fn(move || {
            while at < bytes.len() && !keep(bytes[at]) {
                at += 1;
            }
            if at >= bytes.len() {
                return None;
            }
            let start = at;
            at += run_len(bytes, at, keep);
            Some((start, at))
        })
    };
    let host = runs(is_host_byte).any(|(start, end)| {
        // Every byte of a run is ASCII, so the run is a character boundary at both ends.
        let run = text[start..end].trim_end_matches('.');
        is_internal_name(run) || run.parse::<Ipv4Addr>().is_ok_and(is_internal_ipv4)
    });
    host || runs(is_ipv6_byte).any(|(start, end)| {
        let after_word = start > 0 && bytes[start - 1].is_ascii_alphanumeric();
        !after_word
            && text[start..end]
                .trim_end_matches('.')
                .parse::<Ipv6Addr>()
                .is_ok_and(|address| address.is_unicast_link_local())
    })
}

/// Whether `run`, a host run with no trailing `.`, is an internal host name.
fn is_internal_name(run: &str) -> bool {
    if run.starts_with('.') {
        return false;
    }
    let lower = run.to_ascii_lowercase();
    INTERNAL_SUFFIXES.iter().any(|suffix| {
        lower
            .strip_suffix(suffix)
            .is_some_and(|label| !label.is_empty())
    })
}

/// Whether `address` is private or link local.
fn is_internal_ipv4(address: Ipv4Addr) -> bool {
    address.is_private() || address.is_link_local()
}
