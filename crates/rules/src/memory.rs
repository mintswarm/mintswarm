//! A memory's layout, the one definition that the runner's recall reads and its save path writes,
//! over the types of `mintswarm_domain::memory`: the path a memory of each [`Scope`] has in the
//! memory store ([`path_for`]), the scope a path names ([`scope_of_path`]), and the file's reader
//! ([`parse`]) and writer ([`write()`]). The memory output check, which runs before a memory is
//! written and before a memory change merges, is [`check`].
//!
//! A memory file is a front matter between two `---` lines, then the body verbatim:
//!
//! ```text
//! ---
//! title: "Run the runner's tests with nextest"
//! applies_when: "a stage runs the runner's tests"
//! scope:
//!   component: "runner"
//! paths:
//!   - "crates/runner/tests/memory.rs"
//! evidence: "cargo test runs every test in one process"
//! provenance:
//!   job: "j-1"
//!   step: "implement"
//!   pin: "0123abc"
//! created: "2026-12-07T10:00:00Z"
//! ---
//! The body.
//! ```
//!
//! A person's memory holds `provenance:` with `  person: "<github login>"` instead.
//!
//! `paths` is left out when it is empty, and `applies_when` and `evidence` when they are absent.
//! Every scalar is written as a double-quoted string, so the output is fixed and reads back the
//! same. The reader is strict: an unknown key or a value of the wrong type does not parse, and a
//! parse error names the key, never its value.

pub mod check;

use std::fmt;

use mintswarm_config::parse_yaml;
use mintswarm_domain::ids::RepoKey;
use mintswarm_domain::memory::{Created, Memory, Provenance, Scope};
use serde_json::{Map, Value};

/// The name of the memory store's directory that holds every memory, as a literal both
/// constants below are built from.
macro_rules! memories_dir {
    () => {
        "memories"
    };
}

/// The directory of the memory store that holds every memory.
const MEMORIES_DIR: &str = memories_dir!();

/// The prefix of the path of every memory in the memory store: [`MEMORIES_DIR`] and a `/`.
pub const MEMORIES_ROOT: &str = concat!(memories_dir!(), "/");

/// The line that opens and closes a memory's front matter.
const FENCE: &str = "---";

/// The most bytes [`slug_from_title`] keeps.
const SLUG_MAX: usize = 60;

/// The slug [`slug_from_title`] gives a title with no ASCII letter or digit.
const SLUG_FALLBACK: &str = "memory";

/// Why a memory file does not parse. It names a key, never the value found there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryParseError {
    /// The file does not open with a `---` line.
    NoOpening,
    /// The front matter has no closing `---` line.
    NoClosing,
    /// The front matter is not YAML.
    Yaml(String),
    /// The front matter is not a mapping.
    NotMapping,
    /// The front matter holds a key a memory does not have.
    UnknownKey(String),
    /// A required key is absent.
    Missing(&'static str),
    /// A key's value has the wrong shape.
    Invalid {
        /// The key.
        key: &'static str,
        /// What the value should be.
        expected: &'static str,
    },
}

impl fmt::Display for MemoryParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemoryParseError::NoOpening => {
                f.write_str("the memory does not open with a `---` line")
            }
            MemoryParseError::NoClosing => {
                f.write_str("the memory's front matter has no closing `---` line")
            }
            MemoryParseError::Yaml(error) => {
                write!(f, "the memory's front matter is not valid YAML: {error}")
            }
            MemoryParseError::NotMapping => {
                f.write_str("the memory's front matter is not a mapping")
            }
            MemoryParseError::UnknownKey(key) => {
                write!(f, "the memory's front matter has an unknown key `{key}`")
            }
            MemoryParseError::Missing(key) => write!(f, "the memory's front matter has no `{key}`"),
            MemoryParseError::Invalid { key, expected } => {
                write!(f, "the memory's `{key}` is not {expected}")
            }
        }
    }
}

impl std::error::Error for MemoryParseError {}

/// The directory of the memory store that holds the memories of `scope`, with a trailing `/`:
/// `memories/project/`, `memories/stage/<step>/` or `memories/component/<name>/`.
pub fn scope_dir(scope: &Scope) -> String {
    match scope {
        Scope::Project => format!("{MEMORIES_DIR}/project/"),
        Scope::Stage(step) => format!("{MEMORIES_DIR}/stage/{step}/"),
        Scope::Component(name) => format!("{MEMORIES_DIR}/component/{name}/"),
    }
}

/// The path in the memory store of the memory of `scope` named `slug`: [`scope_dir`] then
/// `<slug>.md`.
pub fn path_for(scope: &Scope, slug: &str) -> String {
    format!("{}{slug}.md", scope_dir(scope))
}

/// Whether `path` is [`path_for`] of `scope` for some slug that is one path component under the
/// [`RepoKey`] rules: not empty, not starting with `.`, and with no `/` or NUL.
pub fn scope_path_matches(scope: &Scope, path: &str) -> bool {
    path.strip_prefix(scope_dir(scope).as_str())
        .and_then(|rest| rest.strip_suffix(".md"))
        .is_some_and(|slug| RepoKey::new(slug).is_ok())
}

/// The scope whose directory holds `path`, when `path` is `memories/project/<slug>.md`,
/// `memories/stage/<name>/<slug>.md` or `memories/component/<name>/<slug>.md`: the name is any
/// non-empty segment without `/`, and the slug any text, so that the memory output check decides
/// their shape. Any other path is `None`.
pub fn scope_of_path(path: &str) -> Option<Scope> {
    let rest = path.strip_prefix(MEMORIES_ROOT)?;
    if rest
        .strip_prefix("project/")
        .is_some_and(|file| !file.contains('/'))
    {
        return Some(Scope::Project);
    }
    let (kind, rest) = rest.split_once('/')?;
    let (name, file) = rest.split_once('/')?;
    if name.is_empty() || file.contains('/') {
        return None;
    }
    match kind {
        "stage" => Some(Scope::Stage(name.to_owned())),
        "component" => Some(Scope::Component(name.to_owned())),
        _ => None,
    }
}

/// A slug for a memory titled `title`: its ASCII letters, lower-cased, and digits, with every run
/// of other characters turned into one `-`, no `-` at either end, and at most 60 bytes. A title
/// with no ASCII letter or digit gives `memory`.
pub fn slug_from_title(title: &str) -> String {
    let mut slug = String::new();
    let mut gap = false;
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            slug.push(c.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    slug.truncate(SLUG_MAX);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        SLUG_FALLBACK.to_owned()
    } else {
        slug.to_owned()
    }
}

/// The memory file `text` holds.
///
/// It opens with a `---` line, then the front matter up to the next line that is exactly `---`,
/// then the body verbatim. The front matter holds `title`, `scope`, `provenance` and `created`,
/// and may hold `applies_when`, `paths` and `evidence`; every scalar is a string.
pub fn parse(text: &str) -> Result<Memory, MemoryParseError> {
    let rest = text
        .strip_prefix(FENCE)
        .and_then(|rest| rest.strip_prefix('\n'))
        .ok_or(MemoryParseError::NoOpening)?;
    let (front, body) = split_front(rest).ok_or(MemoryParseError::NoClosing)?;
    let value = parse_yaml(front).map_err(|error| MemoryParseError::Yaml(error.to_string()))?;
    let Value::Object(mut map) = value else {
        return Err(MemoryParseError::NotMapping);
    };
    if let Some(key) = map.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(MemoryParseError::UnknownKey(key.clone()));
    }
    let title = required_string(&mut map, "title")?;
    let applies_when = optional_string(&mut map, "applies_when")?;
    let scope = read_scope(
        map.remove("scope")
            .ok_or(MemoryParseError::Missing("scope"))?,
    )?;
    let paths = match map.remove("paths") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                Value::String(path) => Ok(path),
                _ => Err(invalid("paths", "a list of strings")),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(invalid("paths", "a list of strings")),
    };
    let evidence = optional_string(&mut map, "evidence")?;
    let provenance = read_provenance(
        map.remove("provenance")
            .ok_or(MemoryParseError::Missing("provenance"))?,
    )?;
    let created = Created::parse(&required_string(&mut map, "created")?).ok_or_else(|| {
        invalid(
            "created",
            "an RFC 3339 UTC time such as 2026-12-07T10:00:00Z",
        )
    })?;
    Ok(Memory {
        title,
        applies_when,
        scope,
        paths,
        evidence,
        provenance,
        created,
        body: body.to_owned(),
    })
}

/// The file of `memory`, which [`parse`] reads back to the same memory.
pub fn write(memory: &Memory) -> String {
    let mut out = format!("{FENCE}\n");
    push_scalar(&mut out, "title", &memory.title);
    if let Some(applies_when) = &memory.applies_when {
        push_scalar(&mut out, "applies_when", applies_when);
    }
    match &memory.scope {
        Scope::Project => push_scalar(&mut out, "scope", "project"),
        Scope::Stage(step) => push_map(&mut out, "scope", &[("stage", step)]),
        Scope::Component(name) => push_map(&mut out, "scope", &[("component", name)]),
    }
    if !memory.paths.is_empty() {
        out.push_str("paths:\n");
        for path in &memory.paths {
            out.push_str("  - ");
            out.push_str(&quote(path));
            out.push('\n');
        }
    }
    if let Some(evidence) = &memory.evidence {
        push_scalar(&mut out, "evidence", evidence);
    }
    match &memory.provenance {
        Provenance::Session => push_scalar(&mut out, "provenance", "session"),
        Provenance::Job { job, step, pin } => push_map(
            &mut out,
            "provenance",
            &[("job", job), ("step", step), ("pin", pin)],
        ),
        Provenance::Person { login } => push_map(&mut out, "provenance", &[("person", login)]),
    }
    push_scalar(&mut out, "created", &memory.created.to_string());
    out.push_str(FENCE);
    out.push('\n');
    out.push_str(&memory.body);
    out
}

/// The keys a memory's front matter may hold.
const KEYS: &[&str] = &[
    "title",
    "applies_when",
    "scope",
    "paths",
    "evidence",
    "provenance",
    "created",
];

/// The front matter and the body of `rest`, the file after its opening line: the front matter
/// ends before the first line that is exactly `---`, and the body starts after that line.
fn split_front(rest: &str) -> Option<(&str, &str)> {
    let mut start = 0;
    while start <= rest.len() {
        let end = rest[start..].find('\n').map_or(rest.len(), |at| start + at);
        if &rest[start..end] == FENCE {
            let body = rest.get(end + 1..).unwrap_or("");
            return Some((&rest[..start], body));
        }
        start = end + 1;
    }
    None
}

fn invalid(key: &'static str, expected: &'static str) -> MemoryParseError {
    MemoryParseError::Invalid { key, expected }
}

fn required_string(
    map: &mut Map<String, Value>,
    key: &'static str,
) -> Result<String, MemoryParseError> {
    optional_string(map, key)?.ok_or(MemoryParseError::Missing(key))
}

fn optional_string(
    map: &mut Map<String, Value>,
    key: &'static str,
) -> Result<Option<String>, MemoryParseError> {
    match map.remove(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(invalid(key, "a string")),
    }
}

/// The scope `value` holds: `"project"`, or a map of one `stage` or `component` string.
fn read_scope(value: Value) -> Result<Scope, MemoryParseError> {
    const EXPECTED: &str = "\"project\" or a map of one `stage` or `component` string";
    match value {
        Value::String(text) if text == "project" => Ok(Scope::Project),
        Value::Object(map) if map.len() == 1 => match map.into_iter().next() {
            Some((key, Value::String(name))) if key == "stage" => Ok(Scope::Stage(name)),
            Some((key, Value::String(name))) if key == "component" => Ok(Scope::Component(name)),
            _ => Err(invalid("scope", EXPECTED)),
        },
        _ => Err(invalid("scope", EXPECTED)),
    }
}

/// The provenance `value` holds: `"session"`, a map of exactly the strings `job`, `step` and
/// `pin`, or a map of exactly one string `person`.
fn read_provenance(value: Value) -> Result<Provenance, MemoryParseError> {
    const EXPECTED: &str = "\"session\", a map of the strings `job`, `step` and `pin`, or a map of one `person` string";
    match value {
        Value::String(text) if text == "session" => Ok(Provenance::Session),
        Value::Object(mut map) if map.len() == 1 => match map.remove("person") {
            Some(Value::String(login)) => Ok(Provenance::Person { login }),
            _ => Err(invalid("provenance", EXPECTED)),
        },
        Value::Object(mut map) if map.len() == 3 => {
            let mut take = |key: &str| match map.remove(key) {
                Some(Value::String(text)) => Ok(text),
                _ => Err(invalid("provenance", EXPECTED)),
            };
            Ok(Provenance::Job {
                job: take("job")?,
                step: take("step")?,
                pin: take("pin")?,
            })
        }
        _ => Err(invalid("provenance", EXPECTED)),
    }
}

/// Appends the line `key: "<value>"`.
fn push_scalar(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str(": ");
    out.push_str(&quote(value));
    out.push('\n');
}

/// Appends `key:` and an indented line `<name>: "<value>"` for each entry.
fn push_map(out: &mut String, key: &str, entries: &[(&str, &String)]) {
    out.push_str(key);
    out.push_str(":\n");
    for (name, value) in entries {
        out.push_str("  ");
        push_scalar(out, name, value);
    }
}

/// `text` as a YAML double-quoted scalar on one line. `"` and `\` are escaped, as are line
/// breaks, tabs and every character YAML does not allow unescaped or might read as a line break
/// (controls, DEL, C1 controls, U+2028, U+2029, the byte order mark and U+FFFE and U+FFFF).
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}
