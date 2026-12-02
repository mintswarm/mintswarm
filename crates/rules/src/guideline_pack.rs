//! The guideline pack rules: every rule of `defaults/packs/README.md` that a machine can check,
//! and the README's single-pass render, the rules behind `mintswarm-runner tool guideline-pack`.
//!
//! Inputs, which the caller reads:
//!
//! - a [`Tree`], the pack root's entries by path relative to the root, each a file with its
//!   bytes, a directory, a symlink (to a directory or not) or another kind of file, as an lstat
//!   walk sees them. Every directory at the root is a pack, named by its id; other entries at the
//!   root are ignored, except a symlink to a directory, which is reported;
//! - for the version rule, the [`History`] of each pack since a merge base: unchanged, new (no
//!   `pack.yaml` at the merge base) or changed with the merge base's `pack.yaml` bytes. Without
//!   it, the version rule is not evaluated and [`Report::lines`] says so;
//! - for [`render`], the id of one pack and typed values: an integer fully matches
//!   `0|-?[1-9][0-9]*` within ±2147483647, a boolean is `true` or `false`, and a string is taken
//!   verbatim. Parameters not given take their defaults, and a derived pack is rendered alone,
//!   without its base.
//!
//! `pack.yaml` is read in-process over yaml-rust2's event stream, with a raw-text scan keyed by
//! the event marks for what the events do not show: document marker lines, `<<` keys, quoted
//! strings that leave their line and double-quoted escapes. Plain scalars are resolved by the
//! README's narrow rules: decimal integers and `true` or `false`; any other plain value is named
//! by the rule its form breaks. Positions are the reader's own, 1-based line and column.
//!
//! Rules, in README order ([`RULES`]):
//!
//! ```text
//! layout-files               pack.yaml or conventions.md missing, or an extra file or directory, a
//!                            symlink, a non-regular file or an empty directory under settings/
//! layout-settings-dir        settings/ present without settings entries, or missing with them
//! layout-unreferenced        a file under settings/ that no entry's template names
//! encoding                   a file that is not UTF-8, starts with a BOM or holds a CR byte
//! conventions-title          the first line of conventions.md does not start with `# `
//! yaml-parse                 the reader cannot read pack.yaml, its top level is not a mapping, or a
//!                            quoted string's text has no quote at its position
//! yaml-duplicate-key         a key repeated in one mapping
//! yaml-marker                a `---` or `...` line, or more than one document
//! yaml-anchor-alias          an anchor or an alias
//! yaml-merge-key             a `<<` key
//! yaml-tag                   an explicit tag
//! yaml-unquoted-string       a string value that is not quoted, a timestamp
//! yaml-block-scalar          a literal or folded block scalar
//! yaml-multiline-string      a quoted string that does not end on its line
//! yaml-escape                a double-quoted escape other than `\\` and `\"`
//! yaml-integer               an integer that is not plain decimal, or outside ±2147483647
//! yaml-boolean               a boolean written other than `true` or `false`
//! yaml-float-null            a float or a null
//! field-unknown              a key not in the README's tables
//! field-missing              a required field left out
//! field-type                 a value of the wrong type (a boolean is never an integer)
//! field-enum                 a parameter `type`, settings `kind` or `mode`, or gate `kind` outside
//!                            its values
//! id                         `id` does not fully match `[a-z][a-z0-9-]*` or differs from the
//!                            directory name
//! version-min                `version` is below 1
//! detect-empty               `detect` lists no entry
//! param-name                 a parameter name not fully matching `[a-z][a-z0-9_]*`
//! param-unique               a parameter name repeated
//! param-default              a `default` not of the parameter's type
//! param-choices              `choices` on a boolean, empty, with a value not of the type, a repeat,
//!                            or without `default`; at render, a value outside `choices`
//! param-pattern              `pattern` on a parameter that is not a string, or not a regular
//!                            expression the `regex` crate compiles
//! value-string               a string value with a character of category Cc or Cf, U+2028 or
//!                            U+2029, not fully matching `pattern`, or, for a parameter in a target,
//!                            alternative or command, not fully matching `[A-Za-z0-9._/+-]+` or
//!                            starting with `-`
//! section                    `section` missing with `fragment`, or given with `file`
//! path-placeholder-segment   a placeholder in `target` or `alternatives` that is not a whole
//!                            segment followed by `/`
//! path-target                the rendered target, with `.` segments dropped, is empty, absolute,
//!                            has an empty, `..` or `.git` segment (any case), a `\`, `*`, `?`, `[`
//!                            or `]`
//! path-alternatives          a rendered alternative breaks the same rules, glob characters apart
//! path-template              `template` breaks them, has a `.` segment, does not start with
//!                            `settings/` or names no file
//! fragment-header            a rendered fragment that does not start with a header line, a header
//!                            not named `<section>` or `<section>.<rest>`, a repeated header or a
//!                            `[[...]]` header
//! settings-unique            a rendered (target, section) pair repeated, or a `file` entry sharing
//!                            its target; for a derived pack over the base's entries and its own
//! gate-name                  a gate name not fully matching `<id>-[a-z0-9][a-z0-9-]*`
//! gate-unique                a gate name repeated
//! gate-timeout               `timeout` below 1
//! gate-command               a rendered command that shlex_split refuses or splits into no word
//! placeholder-undeclared     a placeholder naming no parameter of the pack
//! placeholder-unused         a declared parameter in no placeholder
//! placeholder-not-allowed    a placeholder in pack.yaml outside a target, an alternative or a command
//! base                       `base` names the pack itself, no pack, or a pack with a base of its own
//! version-bump               with a history: a changed pack whose version is not the merge base's
//!                            plus one, or a new pack not at 1
//! ```
//!
//! Path, fragment, uniqueness and command rules are checked rendered with defaults; [`render`]
//! checks them again, and the value rules, with the values it is given. The combined settings of
//! a derived pack are checked only when its base has no violations of its own.
//!
//! Not checked (review rules): that a string value is placed only where every allowed value is
//! safe, and that a string parameter inside a quoted settings string has a `pattern` excluding the
//! quote, `\`, `$` and the backtick; that a derived pack does not repeat its base's conventions
//! and is adopted with its base; that a base template takes in the derived file; that a
//! fragment's target is a TOML, EditorConfig or INI-style file.
//!
//! Limits: render checks the uniqueness of a derived pack's own settings only; the combined base
//! and derived list with the values chosen at adoption is the setup session's to check. A
//! parameter `pattern` is compiled by the `regex` crate, which matches in linear time and has no
//! lookaround or backreferences, so no pattern can stall the check.
//!
//! Output: [`Report::lines`] gives one line per violation, `<pack id>: <rule>: <detail>`, the
//! detail naming the file and, for pack.yaml, `line:column` where the reader gives one; without a
//! history it then gives `check: version-bump not evaluated (no --base)`, and last
//! `check: <P> packs, <V> violations`. [`render`] gives one JSON object: `pack`, `version`,
//! `values` (every parameter, in order), `conventions`, `settings` (each `template`, `target`,
//! `kind`, `mode`, `section`, null for `file`, `optional`, `alternatives` and `text`, rendered,
//! with `.` segments dropped from paths) and `gates` (each `name`, `command` and `timeout` if
//! given), written as `json.dumps(..., ensure_ascii=False, indent=2)` writes it.
//!
//! Verdicts: [`Verdict::Clean`] when every pack complies (a root with no pack directories does)
//! or the pack renders; [`Verdict::Hit`] on any violation, including a given value that breaks a
//! value, path, fragment or uniqueness rule; [`Unusable`] for a merge-base `pack.yaml` whose
//! version cannot be read, an unknown pack, an undeclared name or an ill-typed value.

mod fields;
mod layout;
mod render;
mod version;
mod yaml;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

use mintswarm_domain::records::Json;
use regex::Regex;

use crate::exit::{Unusable, Verdict};
use crate::markdown::is_py_space;

pub use render::{Rendered, render};

/// Every rule, in the README's order.
pub const RULES: [&str; 47] = [
    "layout-files",
    "layout-settings-dir",
    "layout-unreferenced",
    "encoding",
    "conventions-title",
    "yaml-parse",
    "yaml-duplicate-key",
    "yaml-marker",
    "yaml-anchor-alias",
    "yaml-merge-key",
    "yaml-tag",
    "yaml-unquoted-string",
    "yaml-block-scalar",
    "yaml-multiline-string",
    "yaml-escape",
    "yaml-integer",
    "yaml-boolean",
    "yaml-float-null",
    "field-unknown",
    "field-missing",
    "field-type",
    "field-enum",
    "id",
    "version-min",
    "detect-empty",
    "param-name",
    "param-unique",
    "param-default",
    "param-choices",
    "param-pattern",
    "value-string",
    "section",
    "path-placeholder-segment",
    "path-target",
    "path-alternatives",
    "path-template",
    "fragment-header",
    "settings-unique",
    "gate-name",
    "gate-unique",
    "gate-timeout",
    "gate-command",
    "placeholder-undeclared",
    "placeholder-unused",
    "placeholder-not-allowed",
    "base",
    "version-bump",
];

/// The line [`Report::lines`] gives when the version rule was not evaluated.
pub const NO_BASE_LINE: &str = "check: version-bump not evaluated (no --base)";

/// The largest integer a pack may write, and its negation the smallest.
pub const INT_LIMIT: i64 = 2_147_483_647;

/// What one entry of a [`Tree`] is, as `lstat` sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file, with its bytes.
    File(Vec<u8>),
    /// A directory.
    Dir,
    /// A symlink; `to_dir` when it resolves to a directory.
    Symlink {
        /// Whether the link resolves to a directory.
        to_dir: bool,
    },
    /// Any other kind of file: a FIFO, a socket or a device.
    Other,
}

/// A pack root's entries, by `/`-separated path relative to the root. A directory is an entry of
/// its own, so an empty directory is seen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tree {
    entries: BTreeMap<String, EntryKind>,
}

impl Tree {
    /// An empty tree: a root with no entries.
    pub fn new() -> Self {
        Tree::default()
    }

    /// Adds the entry at `path`, relative to the root, replacing any entry there.
    pub fn insert(&mut self, path: impl Into<String>, kind: EntryKind) {
        self.entries.insert(path.into(), kind);
    }

    /// The entry at `path`, if there is one.
    pub fn get(&self, path: &str) -> Option<&EntryKind> {
        self.entries.get(path)
    }

    /// The entries directly in the directory `dir` (`""` for the root), by name, in code-point
    /// order of their names.
    pub fn children(&self, dir: &str) -> Vec<(&str, &EntryKind)> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut out: Vec<(&str, &EntryKind)> = self
            .entries
            .range(prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&prefix))
            .filter_map(|(path, kind)| {
                let name = &path[prefix.len()..];
                (!name.is_empty() && !name.contains('/')).then_some((name, kind))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(b.0));
        out
    }

    /// Whether `id` names a pack: a directory directly in the root, not a symlink.
    pub fn is_pack(&self, id: &str) -> bool {
        !id.is_empty()
            && id != "."
            && id != ".."
            && !id.contains('/')
            && self.get(id) == Some(&EntryKind::Dir)
    }

    /// The ids of the packs, in code-point order.
    pub fn pack_ids(&self) -> Vec<String> {
        self.children("")
            .into_iter()
            .filter(|(_, kind)| **kind == EntryKind::Dir)
            .map(|(name, _)| name.to_owned())
            .collect()
    }
}

/// One rule a pack breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    /// The pack's id, or the name of a symlink in the root.
    pub pack: String,
    /// The rule, one of [`RULES`].
    pub rule: &'static str,
    /// What breaks it, naming the file and, for pack.yaml, the position.
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.pack, self.rule, self.detail)
    }
}

/// What a pack's directory went through since the merge base, for the version rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum History {
    /// Nothing in the pack's directory changed.
    Unchanged,
    /// The pack changed and has no `pack.yaml` at the merge base.
    New,
    /// The pack changed, and its `pack.yaml` at the merge base holds `pack_yaml`.
    Changed {
        /// How the merge-base file is named in a message, such as `<commit>:<path>/pack.yaml`.
        name: String,
        /// The merge-base file's bytes.
        pack_yaml: Vec<u8>,
    },
}

/// The history of each pack by id; a pack not listed is [`History::Unchanged`].
pub type Histories = BTreeMap<String, History>;

/// The outcome of [`check`] on a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The violations: the root's symlinks to directories first, then each pack's, by pack id.
    pub violations: Vec<Violation>,
    /// The number of packs checked.
    pub packs: usize,
    /// Whether the version rule was evaluated.
    pub version_evaluated: bool,
}

impl Report {
    /// The output lines: one per violation, then the `check:` summary lines.
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.violations.iter().map(ToString::to_string).collect();
        if !self.version_evaluated {
            lines.push(NO_BASE_LINE.to_owned());
        }
        lines.push(format!(
            "check: {} packs, {} violations",
            self.packs,
            self.violations.len()
        ));
        lines
    }

    /// [`Verdict::Hit`] when there is any violation, else [`Verdict::Clean`].
    pub fn verdict(&self) -> Verdict {
        if self.violations.is_empty() {
            Verdict::Clean
        } else {
            Verdict::Hit
        }
    }
}

/// Checks every pack of `tree`, and with `histories` the version rule too.
///
/// A changed pack's merge-base `pack.yaml` whose version cannot be read is [`Unusable`].
pub fn check(tree: &Tree, histories: Option<&Histories>) -> Result<Report, Unusable> {
    let mut violations = Vec::new();
    for (name, kind) in tree.children("") {
        if *kind == (EntryKind::Symlink { to_dir: true }) {
            violations.push(Violation {
                pack: name.to_owned(),
                rule: "layout-files",
                detail: format!("{name}: a symlink to a directory in the pack root"),
            });
        }
    }
    let ids = tree.pack_ids();
    for id in &ids {
        let (pack, mut found) = checked(tree, id);
        if let (Some(histories), Some(data)) = (histories, &pack.data) {
            let history = histories.get(id).unwrap_or(&History::Unchanged);
            found.extend(version::violations(data, history)?);
        }
        violations.extend(found.into_iter().map(|(rule, detail)| Violation {
            pack: id.clone(),
            rule,
            detail,
        }));
    }
    Ok(Report {
        violations,
        packs: ids.len(),
        version_evaluated: histories.is_some(),
    })
}

/// A parameter `pattern` compiled for a full match: `\A(?:<pattern>)\z`, which matches exactly
/// the values Python's `re.fullmatch` matches for the patterns both accept.
pub fn compile_pattern(pattern: &str) -> Result<Regex, regex::Error> {
    // checked alone first, so that a pattern that closes the wrapping group is refused
    regex::Regex::new(pattern)?;
    Regex::new(&format!(r"\A(?:{pattern})\z"))
}

/// A parameter entry of a `pack.yaml`, as written.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    /// The `name`, when it is a string.
    pub name: Option<String>,
    /// The `default`, when given.
    pub default: Option<Json>,
    /// The `choices`, when they are a list; empty otherwise.
    pub choices: Vec<Json>,
    /// The `pattern`, when it is a string.
    pub pattern: Option<String>,
}

/// The parameter entries of the `pack.yaml` text `text`, in order; none when the text has no
/// top-level mapping. The rules are not applied.
pub fn parameters(text: &str) -> Vec<Parameter> {
    let Some(data) = yaml::read(text, "pack.yaml").value else {
        return Vec::new();
    };
    entries(&data, "parameters")
        .into_iter()
        .map(|(_, entry)| Parameter {
            name: typed_str(entry, "name").map(str::to_owned),
            default: get(entry, "default").cloned(),
            choices: match get(entry, "choices") {
                Some(Json::Array(items)) => items.clone(),
                _ => Vec::new(),
            },
            pattern: typed_str(entry, "pattern").map(str::to_owned),
        })
        .collect()
}

/// One step of a path into pack.yaml's value: a mapping key or a list index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    Key(String),
    Index(usize),
}

/// A path into pack.yaml's value.
pub(crate) type JsonPath = Vec<Part>;

/// Extends `path` by `parts`.
pub(crate) fn join(path: &[Part], parts: &[Part]) -> JsonPath {
    path.iter().chain(parts).cloned().collect()
}

/// A key step.
pub(crate) fn key(name: &str) -> Part {
    Part::Key(name.to_owned())
}

/// The path as the details write it: `settings[0].target`, or `top level` for the empty path.
pub(crate) fn dotted(path: &[Part]) -> String {
    let mut out = String::new();
    for part in path {
        match part {
            Part::Index(index) => out.push_str(&format!("[{index}]")),
            Part::Key(name) if out.is_empty() => out.push_str(name),
            Part::Key(name) => {
                out.push('.');
                out.push_str(name);
            }
        }
    }
    if out.is_empty() {
        "top level".to_owned()
    } else {
        out
    }
}

/// The words of `text` joined by single spaces, as every detail is written.
pub(crate) fn one_line(text: &str) -> String {
    text.split(is_py_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A compiled regular expression the module's code fixes: a literal, or a literal around text
/// passed through `regex::escape`.
pub(crate) fn fixed(pattern: &str) -> Regex {
    // the patterns are literals of this module, checked by its tests, or escape their text
    Regex::new(pattern).expect("a fixed pattern compiles")
}

/// `{{ name }}`, a placeholder, with the name as group 1.
pub(crate) static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"\{\{ *([a-z][a-z0-9_]*) *\}\}"));

/// A parameter of a pack, as the checks learn it.
#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) default: Option<Json>,
    pub(crate) has_default: bool,
    pub(crate) choices: Option<Vec<Json>>,
    pub(crate) pattern: Option<(String, Regex)>,
}

/// What the checks learn about one pack directory.
#[derive(Debug)]
pub(crate) struct Pack {
    pub(crate) id: String,
    pub(crate) data: Option<Json>,
    pub(crate) positions: HashMap<JsonPath, String>,
    pub(crate) texts: BTreeMap<String, String>,
    pub(crate) settings_files: BTreeSet<String>,
    pub(crate) has_settings_dir: bool,
    pub(crate) params: Vec<Param>,
    pub(crate) declared: HashSet<String>,
    pub(crate) path_names: HashSet<String>,
    pub(crate) violations: Vec<(&'static str, String)>,
}

impl Pack {
    fn new(id: &str) -> Self {
        Pack {
            id: id.to_owned(),
            data: None,
            positions: HashMap::new(),
            texts: BTreeMap::new(),
            settings_files: BTreeSet::new(),
            has_settings_dir: false,
            params: Vec::new(),
            declared: HashSet::new(),
            path_names: HashSet::new(),
            violations: Vec::new(),
        }
    }

    /// Records a violation, its detail on one line.
    pub(crate) fn add(&mut self, rule: &'static str, detail: &str) {
        self.violations.push((rule, one_line(detail)));
    }

    /// `pack.yaml:<line>:<column>` for the value at `path`, or `pack.yaml` without a position.
    pub(crate) fn at(&self, path: &[Part]) -> String {
        match self.positions.get(path) {
            Some(position) => format!("pack.yaml:{position}"),
            None => "pack.yaml".to_owned(),
        }
    }

    /// A field detail: the position, the dotted path and the message.
    pub(crate) fn field(&self, path: &[Part], message: &str) -> String {
        format!("{}: {}: {message}", self.at(path), dotted(path))
    }

    /// The parameters' valid defaults, by name.
    pub(crate) fn defaults(&self) -> HashMap<String, Json> {
        self.params
            .iter()
            .filter(|param| param.has_default)
            .filter_map(|param| Some((param.name.clone(), param.default.clone()?)))
            .collect()
    }
}

/// Every check of one pack that needs neither its base nor rendering.
pub(crate) fn analyse(tree: &Tree, id: &str) -> Pack {
    let mut pack = Pack::new(id);
    layout::walk(tree, &mut pack);
    if let Some(text) = pack.texts.get("pack.yaml") {
        let read = yaml::read(text, "pack.yaml");
        pack.data = read.value;
        pack.positions = read.positions;
        pack.violations.extend(read.violations);
    }
    if pack.data.is_some() {
        fields::check_fields(&mut pack);
        fields::check_placeholders(&mut pack);
        fields::check_parameters(&mut pack);
        fields::check_settings(&mut pack);
        fields::check_gates(&mut pack);
    }
    pack
}

/// The pack and its violations for every rule but the version rule, each violation once.
pub(crate) fn checked(tree: &Tree, id: &str) -> (Pack, Vec<(&'static str, String)>) {
    let mut pack = analyse(tree, id);
    if pack.data.is_some() {
        let base_entries = render::check_base(tree, &mut pack);
        let (problems, _) = render::rendered_problems(&pack, &pack.defaults(), base_entries);
        pack.violations.extend(problems);
    }
    let mut unique: Vec<(&'static str, String)> = Vec::new();
    for violation in &pack.violations {
        if !unique.contains(violation) {
            unique.push(violation.clone());
        }
    }
    (pack, unique)
}

/// The value at `key` of the mapping `obj`, if `obj` is a mapping holding it.
pub(crate) fn get<'a>(obj: &'a Json, name: &str) -> Option<&'a Json> {
    match obj {
        Json::Object(entries) => entries
            .iter()
            .find(|(entry, _)| entry == name)
            .map(|(_, value)| value),
        _ => None,
    }
}

/// Whether the mapping `obj` holds `key`.
pub(crate) fn has(obj: &Json, name: &str) -> bool {
    get(obj, name).is_some()
}

/// Whether `value` is of the field kind `kind`: `string`, `integer`, `boolean`, `mapping`,
/// `list`, `entries`, `strings` or `value`.
pub(crate) fn is_kind(value: &Json, kind: &str) -> bool {
    match kind {
        "string" => matches!(value, Json::String(_)),
        "integer" => matches!(value, Json::Int(_) | Json::UInt(_)),
        "boolean" => matches!(value, Json::Bool(_)),
        "mapping" => matches!(value, Json::Object(_)),
        "list" | "entries" => matches!(value, Json::Array(_)),
        "strings" => match value {
            Json::Array(items) => items.iter().all(|item| matches!(item, Json::String(_))),
            _ => false,
        },
        _ => true,
    }
}

/// `obj[key]` when it is present and of `kind`.
pub(crate) fn typed<'a>(obj: &'a Json, name: &str, kind: &str) -> Option<&'a Json> {
    get(obj, name).filter(|value| is_kind(value, kind))
}

/// `obj[key]` when it is a string.
pub(crate) fn typed_str<'a>(obj: &'a Json, name: &str) -> Option<&'a str> {
    match get(obj, name) {
        Some(Json::String(text)) => Some(text),
        _ => None,
    }
}

/// The `(index, mapping)` entries of the list field `key`; other items are left out.
pub(crate) fn entries<'a>(data: &'a Json, name: &str) -> Vec<(usize, &'a Json)> {
    match typed(data, name, "entries") {
        Some(Json::Array(items)) => items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches!(item, Json::Object(_)))
            .collect(),
        _ => Vec::new(),
    }
}

/// A value as a placeholder renders it: `true` or `false`, an integer in decimal, a string as
/// it is.
pub(crate) fn text_of(value: &Json) -> String {
    match value {
        Json::Bool(true) => "true".to_owned(),
        Json::Bool(false) => "false".to_owned(),
        Json::String(text) => text.clone(),
        Json::Int(number) => number.to_string(),
        Json::UInt(number) => number.to_string(),
        other => crate::py::repr(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_are_direct_and_sorted_by_name() {
        let mut tree = Tree::new();
        tree.insert("a", EntryKind::Dir);
        tree.insert("a/x", EntryKind::Dir);
        tree.insert("a/x/y", EntryKind::File(Vec::new()));
        tree.insert("a.b", EntryKind::File(Vec::new()));
        tree.insert("a/x.b", EntryKind::File(Vec::new()));
        let root: Vec<&str> = tree.children("").into_iter().map(|(n, _)| n).collect();
        assert_eq!(root, ["a", "a.b"]);
        let a: Vec<&str> = tree.children("a").into_iter().map(|(n, _)| n).collect();
        assert_eq!(a, ["x", "x.b"]);
    }

    #[test]
    fn a_pattern_is_matched_in_full() {
        let pattern = compile_pattern("forbid|deny").unwrap();
        assert!(pattern.is_match("deny"));
        assert!(!pattern.is_match("forbidden"));
        assert!(!pattern.is_match("xdeny"));
        assert!(compile_pattern("a)|(b").is_err());
    }

    #[test]
    fn dotted_paths_read_as_the_details_write_them() {
        assert_eq!(dotted(&[]), "top level");
        assert_eq!(
            dotted(&[key("settings"), Part::Index(1), key("target")]),
            "settings[1].target"
        );
    }
}
