//! The home table, design #892 §5.1–§5.3: the one document, and so the one location, where each
//! configuration key may be set.
//!
//! A project keeps two kinds of content, each at a location of its own ([`LocationKind`]):
//! factory definitions shape the code the factory produces, and factory settings control how the
//! factory behaves. Each kind is split into documents ([`DocumentKind`]) at project, repository
//! or mapping scope ([`Scope`]), and [`HOMES`] gives each key path its document. A key found in
//! any other document is refused with an error naming its home ([`check_homes`]), and today's
//! single `config.yaml` is split into the documents through the same table ([`split`]). The keys
//! of [`RECORD_HOMES`] are homed in the project record, outside every document, and are refused
//! in each.
//!
//! A row's pattern is a key path whose segments are keys, `<name>` for any component name or
//! `<stage>` for any [`Stage::name`](crate::Stage::name). A key at a row's path is a home leaf:
//! everything below it belongs to that document, and the document's own checks look inside.
//! Paths are `config.yaml` paths: a document holds its keys under its [`DocumentKind::prefix`]
//! left out, so the `tracker.kinds` row is `kinds` at the root of a tracker mapping. In a
//! document without a prefix, a key with no home of its own that has one under `tracker` is a
//! mapping section or a `tracker` key set at the wrong level, and the home check names its home.
//! The keys above the home leaves are of two sorts:
//!
//! - the fixed-name levels `pipeline`, `pipeline.<stage>`, `tracker` and `metrics`, which hold
//!   keys of several documents; a null or empty block there holds no key and passes anywhere;
//! - `components` and each `components.<name>` entry, which are declarations homed in the
//!   repository file. In a repository file an entry is kept as written, empty, null or not a
//!   mapping, for the loader to judge; elsewhere an empty `components` passes, and an empty,
//!   null or non-mapping entry is a key misplaced from the repository file.

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Map, Value};

use crate::schema::kind;
use crate::{Error, Path, Stage};

/// The kind of content a location holds (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LocationKind {
    /// Factory definitions: the content that shapes the code the factory produces.
    Definitions,
    /// Factory settings: the content that controls how the factory behaves.
    Settings,
}

impl LocationKind {
    /// What one key of this kind is, such as "factory definition".
    pub fn noun(self) -> &'static str {
        match self {
            LocationKind::Definitions => "factory definition",
            LocationKind::Settings => "factory setting",
        }
    }

    /// The location, such as "the definitions location".
    pub fn location(self) -> &'static str {
        match self {
            LocationKind::Definitions => "the definitions location",
            LocationKind::Settings => "the settings location",
        }
    }
}

impl fmt::Display for LocationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.location())
    }
}

/// What a document is about (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// The project as a whole: one document of its kind.
    Project,
    /// One code repository: one document per repository.
    Repository,
    /// One tracker mapping: one document per mapping name, shared by the trackers that name it.
    Mapping,
}

/// One of the YAML documents keys are homed in (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DocumentKind {
    /// `definitions.yaml`: the project's factory definitions.
    Definitions,
    /// `repositories/<repo-key>.yaml`: one code repository's factory definitions.
    Repository,
    /// `settings.yaml`: the project's factory settings.
    Settings,
    /// `mappings/<mapping-name>.yaml`: one tracker mapping, a factory setting.
    Mapping,
}

impl DocumentKind {
    /// Every document kind, in the order the loader reads them.
    pub const ALL: [DocumentKind; 4] = [
        DocumentKind::Definitions,
        DocumentKind::Repository,
        DocumentKind::Settings,
        DocumentKind::Mapping,
    ];

    /// The kind of location the document is kept at.
    pub fn location_kind(self) -> LocationKind {
        match self {
            DocumentKind::Definitions | DocumentKind::Repository => LocationKind::Definitions,
            DocumentKind::Settings | DocumentKind::Mapping => LocationKind::Settings,
        }
    }

    /// What the document is about.
    pub fn scope(self) -> Scope {
        match self {
            DocumentKind::Definitions | DocumentKind::Settings => Scope::Project,
            DocumentKind::Repository => Scope::Repository,
            DocumentKind::Mapping => Scope::Mapping,
        }
    }

    /// The document's name under its location's path, with `<repo-key>` for the key of a
    /// repository or `<mapping-name>` for the name of a tracker mapping.
    pub fn template(self) -> &'static str {
        match self {
            DocumentKind::Definitions => "definitions.yaml",
            DocumentKind::Repository => "repositories/<repo-key>.yaml",
            DocumentKind::Settings => "settings.yaml",
            DocumentKind::Mapping => "mappings/<mapping-name>.yaml",
        }
    }

    /// The keys a document's home paths start with, which the document leaves out: `tracker`
    /// for a tracker mapping, whose sections sit at its root, and none for the other documents.
    pub fn prefix(self) -> &'static [&'static str] {
        match self {
            DocumentKind::Mapping => &["tracker"],
            DocumentKind::Definitions | DocumentKind::Repository | DocumentKind::Settings => &[],
        }
    }
}

impl fmt::Display for DocumentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.template())
    }
}

/// The stage definitions, a single file at the definitions location.
pub const STAGES_FILE: &str = "stages.md";
/// The local tenets, a single file at the definitions location.
pub const TENETS_FILE: &str = "tenets.yaml";
/// The glossary, a single file at the definitions location.
pub const GLOSSARY_FILE: &str = "glossary.yaml";
/// The single files the loader reads, each optional.
pub const SINGLE_FILES: [&str; 3] = [STAGES_FILE, TENETS_FILE, GLOSSARY_FILE];
/// Today's single repository config, which a location may hold instead of its documents until
/// mintswarm's files move.
pub const CONFIG_FILE: &str = "config.yaml";

/// One row of the home table: a key path pattern and the document it is homed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Home {
    /// The key path, `.`-separated, with `<name>` for any component and `<stage>` for any stage.
    pub pattern: &'static str,
    /// The document the key is homed in.
    pub document: DocumentKind,
}

const fn row(pattern: &'static str, document: DocumentKind) -> Home {
    Home { pattern, document }
}

use DocumentKind::{Definitions as D, Mapping as M, Repository as R, Settings as S};

/// The home table: every key path the documents may hold, with its document.
pub const HOMES: &[Home] = &[
    row("tenets", D),
    row("components.<name>.description", R),
    row("components.<name>.paths", R),
    row("components.<name>.system", R),
    row("components.<name>.domain", R),
    row("shared", R),
    row("pipeline.non_production", R),
    row("pipeline.gates.tests", R),
    row("pipeline.gates.run", R),
    row("pipeline.gates.run_all", R),
    row("pipeline.gates.crate_inputs", R),
    row("pipeline.gates.toolchain", R),
    row("pipeline.gates.format", R),
    row("pipeline.agent", S),
    row("pipeline.<stage>.agent", S),
    row("pipeline.clear", S),
    row("pipeline.reviewers", S),
    row("pipeline.retries", S),
    row("pipeline.deadmission_grace_seconds", S),
    row("components.<name>.reviewers", S),
    row("pipeline.design.store", S),
    row("pipeline.plan.approval", S),
    row("pipeline.review.max_rounds", S),
    row("pipeline.review.dependencies", S),
    row("pipeline.landing.mode", S),
    row("pipeline.landing.require_human", S),
    row("pipeline.landing.footprint", S),
    row("pipeline.landing.min_confidence", S),
    row("pipeline.gates.summary", S),
    row("pipeline.gates.report", S),
    row("tracker.ingest", S),
    row("tracker.actions", S),
    row("metrics.activity", S),
    row("tracker.kinds", M),
    row("tracker.components", M),
    row("tracker.state", M),
    row("tracker.plan_verdict", M),
    row("tracker.decomp_verdict", M),
    row("tracker.short_title", M),
    row("tracker.fields", M),
];

/// The key paths homed in the project record, outside every document: refused in each.
pub const RECORD_HOMES: &[&str] = &["tracker.kind"];

/// What [`home_of`] finds for a key path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    /// The path is a home leaf of this document.
    Home(DocumentKind),
    /// The path is homed in the project record ([`RECORD_HOMES`]).
    Record,
    /// Some home lies below the path.
    Prefix,
    /// No home is at or below the path.
    None,
}

/// Whether one pattern segment matches one key.
fn segment_matches(pattern: &str, key: &str) -> bool {
    match pattern {
        "<name>" => true,
        "<stage>" => Stage::from_name(key).is_some(),
        _ => pattern == key,
    }
}

/// The home of the key path `path`, given as its keys, a `config.yaml` path.
pub fn home_of(path: &[&str]) -> Lookup {
    let mut prefix = false;
    let rows = HOMES
        .iter()
        .map(|home| (home.pattern, Lookup::Home(home.document)))
        .chain(
            RECORD_HOMES
                .iter()
                .map(|pattern| (*pattern, Lookup::Record)),
        );
    for (pattern, lookup) in rows {
        let pattern: Vec<&str> = pattern.split('.').collect();
        if pattern.len() < path.len() {
            continue;
        }
        if pattern
            .iter()
            .zip(path)
            .all(|(pattern, key)| segment_matches(pattern, key))
        {
            if pattern.len() == path.len() {
                return lookup;
            }
            prefix = true;
        }
    }
    if prefix { Lookup::Prefix } else { Lookup::None }
}

/// Whether some home of `document` lies at or below the key path `path`.
pub fn has_home_under(path: &[&str], document: DocumentKind) -> bool {
    HOMES.iter().any(|home| {
        let pattern: Vec<&str> = home.pattern.split('.').collect();
        home.document == document
            && pattern.len() >= path.len()
            && pattern
                .iter()
                .zip(path)
                .all(|(pattern, key)| segment_matches(pattern, key))
    })
}

/// Why a document fails the home check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeError {
    /// A key homed in another document, or set at the wrong level of its own.
    Misplaced {
        /// The document the key was found in.
        found: DocumentKind,
        /// The key path as written in that document.
        key: String,
        /// The document the key is homed in.
        home: DocumentKind,
        /// The key path as written in the home document.
        home_key: String,
    },
    /// A key homed in the project record ([`RECORD_HOMES`]).
    Record {
        /// The document the key was found in.
        found: DocumentKind,
        /// The key path as written in that document.
        key: String,
    },
    /// A key with no home, or a fixed-name level that is not a mapping.
    Schema(Error),
}

impl fmt::Display for HomeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HomeError::Misplaced {
                found,
                key,
                home,
                home_key,
            } => f.write_str(&misplaced_text(&found.to_string(), key, *home, home_key)),
            HomeError::Record { found, key } => f.write_str(&record_text(&found.to_string(), key)),
            HomeError::Schema(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for HomeError {}

/// The text of a key `key` found in `found` whose home is `home_key` in `home`.
pub(crate) fn misplaced_text(found: &str, key: &str, home: DocumentKind, home_key: &str) -> String {
    format!(
        "{found}: {key} is a {noun}: its home is {home} at {location}, as {home_key}",
        noun = home.location_kind().noun(),
        location = home.location_kind().location(),
    )
}

/// The text of a key `key` found in `found` whose home is the project record.
pub(crate) fn record_text(found: &str, key: &str) -> String {
    format!(
        "{found}: {key} is part of the project record: its home is the project record, not a \
         document"
    )
}

/// `path`, a `config.yaml` key path, as written in `document`: without its prefix.
fn as_written(path: &[&str], document: DocumentKind) -> String {
    let prefix = document.prefix();
    let keys = path.strip_prefix(prefix).unwrap_or(path);
    keys.join(".")
}

/// Whether `value` is null or an empty mapping, a block that holds no key.
fn is_empty_block(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// Where a key found in a document without a prefix, with no home of its own, is homed once it
/// is read under `tracker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shifted {
    /// A home leaf of this document.
    Home(DocumentKind),
    /// The project record.
    Record,
}

/// The position of a key in the walk over a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// A home leaf of this document.
    Home(DocumentKind),
    /// A key homed in the project record.
    Record,
    /// A key with no home of its own that has one under `tracker`.
    Shifted(Shifted),
    /// A fixed-name level: `pipeline`, `pipeline.<stage>`, `tracker` or `metrics`.
    Fixed,
    /// `components`.
    Components,
    /// A `components.<name>` declaration.
    Declaration,
    /// No home is at or below the key.
    Unknown,
}

/// The level of the `config.yaml` key path `keys`; `shift` looks a key with no home of its own
/// up again under `tracker`.
fn level(keys: &[&str], shift: bool) -> Level {
    match keys {
        ["components"] => return Level::Components,
        ["components", _] => return Level::Declaration,
        _ => {}
    }
    match home_of(keys) {
        Lookup::Home(document) => Level::Home(document),
        Lookup::Record => Level::Record,
        Lookup::Prefix => Level::Fixed,
        Lookup::None if shift => {
            let mut shifted = vec!["tracker"];
            shifted.extend_from_slice(keys);
            match home_of(&shifted) {
                Lookup::Home(document) => Level::Shifted(Shifted::Home(document)),
                Lookup::Record => Level::Shifted(Shifted::Record),
                Lookup::Prefix | Lookup::None => Level::Unknown,
            }
        }
        Lookup::None => Level::Unknown,
    }
}

/// What the walk does at each key it reaches. Every key path it passes is a `config.yaml`
/// path, the found document's prefix included.
trait Visitor {
    /// A home leaf of `document` at `keys`, holding `value`.
    fn home(
        &mut self,
        keys: &[&str],
        document: DocumentKind,
        value: &Value,
    ) -> Result<(), HomeError>;

    /// A key homed in the project record, at `keys`.
    fn record(&mut self, keys: &[&str]) -> Result<(), HomeError>;

    /// A key at `keys` with no home of its own whose path under `tracker` is homed at `home`.
    fn shifted(&mut self, keys: &[&str], home: Shifted) -> Result<(), HomeError>;

    /// `components` holding something other than a mapping.
    fn components(&mut self, value: &Value) -> Result<(), HomeError>;

    /// The `components` mapping, before its entries are visited.
    fn components_mapping(&mut self) {}

    /// A `components.<name>` declaration: called for every entry, and the walk descends only
    /// when it is a non-empty mapping and the visitor answers true.
    fn declaration(&mut self, name: &str, value: &Value) -> Result<bool, HomeError>;
}

/// The key path of `keys` as an error path.
fn path_of(keys: &[&str]) -> Path {
    keys.iter().fold(Path::root(), |path, key| path.key(key))
}

/// Walks `map` at `keys`, a mapping level of a document whose prefix is the first `prefix` of
/// `keys`, calling `visitor` at each key. Error paths leave the prefix out.
fn walk(
    map: &Map<String, Value>,
    keys: &[&str],
    prefix: usize,
    visitor: &mut dyn Visitor,
) -> Result<(), HomeError> {
    for (key, value) in map {
        let mut child = keys.to_vec();
        child.push(key.as_str());
        match level(&child, prefix == 0) {
            Level::Home(document) => visitor.home(&child, document, value)?,
            Level::Record => visitor.record(&child)?,
            Level::Shifted(home) => visitor.shifted(&child, home)?,
            Level::Unknown => {
                return Err(HomeError::Schema(Error::schema(
                    &path_of(&child[prefix..]),
                    "unknown key",
                )));
            }
            Level::Fixed => match value {
                Value::Object(inner) => walk(inner, &child, prefix, visitor)?,
                Value::Null => {}
                other => {
                    return Err(HomeError::Schema(Error::schema(
                        &path_of(&child[prefix..]),
                        format!("must be a mapping, not {}", kind(other)),
                    )));
                }
            },
            Level::Components => match value {
                Value::Object(inner) => {
                    visitor.components_mapping();
                    walk(inner, &child, prefix, visitor)?;
                }
                other => visitor.components(other)?,
            },
            Level::Declaration => {
                let descend = visitor.declaration(key, value)?;
                if let (true, Value::Object(inner)) = (descend, value)
                    && !inner.is_empty()
                {
                    walk(inner, &child, prefix, visitor)?;
                }
            }
        }
    }
    Ok(())
}

/// Walks the root of a document of kind `document`, under its prefix.
fn walk_document(
    value: &Value,
    document: DocumentKind,
    visitor: &mut dyn Visitor,
) -> Result<(), HomeError> {
    let prefix = document.prefix();
    walk(root_mapping(value)?, prefix, prefix.len(), visitor)
}

/// The root of a document as a mapping.
fn root_mapping(value: &Value) -> Result<&Map<String, Value>, HomeError> {
    value.as_object().ok_or_else(|| {
        HomeError::Schema(Error::schema(
            &Path::root(),
            format!("must be a mapping, not {}", kind(value)),
        ))
    })
}

/// The `unknown key` error at `keys`, a path in a document without a prefix.
fn unknown_key(keys: &[&str]) -> HomeError {
    HomeError::Schema(Error::schema(&path_of(keys), "unknown key"))
}

/// The home check of one document: refuses the first key homed in another document, or set at
/// the wrong level, as [`HomeError::Misplaced`], the first key homed in the project record as
/// [`HomeError::Record`], and the first key with no home as `unknown key` at its path. Keys are
/// named as written in the found document and in the home document.
pub fn check_homes(value: &Value, document: DocumentKind) -> Result<(), HomeError> {
    struct Check(DocumentKind);
    impl Check {
        fn misplaced(&self, keys: &[&str], home: DocumentKind, home_path: &[&str]) -> HomeError {
            HomeError::Misplaced {
                found: self.0,
                key: as_written(keys, self.0),
                home,
                home_key: as_written(home_path, home),
            }
        }
    }
    impl Visitor for Check {
        fn home(&mut self, keys: &[&str], home: DocumentKind, _: &Value) -> Result<(), HomeError> {
            if home == self.0 {
                Ok(())
            } else {
                Err(self.misplaced(keys, home, keys))
            }
        }

        fn record(&mut self, keys: &[&str]) -> Result<(), HomeError> {
            Err(HomeError::Record {
                found: self.0,
                key: as_written(keys, self.0),
            })
        }

        fn shifted(&mut self, keys: &[&str], home: Shifted) -> Result<(), HomeError> {
            match home {
                Shifted::Home(home) => {
                    let mut home_path = vec!["tracker"];
                    home_path.extend_from_slice(keys);
                    Err(self.misplaced(keys, home, &home_path))
                }
                Shifted::Record => self.record(keys),
            }
        }

        fn components(&mut self, _: &Value) -> Result<(), HomeError> {
            if self.0 == DocumentKind::Repository {
                Ok(())
            } else {
                Err(self.misplaced(&["components"], DocumentKind::Repository, &["components"]))
            }
        }

        fn declaration(&mut self, name: &str, value: &Value) -> Result<bool, HomeError> {
            if self.0 == DocumentKind::Repository {
                return Ok(true);
            }
            match value {
                Value::Object(map) if !map.is_empty() => Ok(true),
                _ => {
                    let keys = ["components", name];
                    Err(self.misplaced(&keys, DocumentKind::Repository, &keys))
                }
            }
        }
    }
    walk_document(value, document, &mut Check(document))
}

/// Inserts `value` into `target` at the key path `keys`, creating the mappings on the way.
fn insert_at(target: &mut Map<String, Value>, keys: &[&str], value: Value) {
    let Some((last, parents)) = keys.split_last() else {
        return;
    };
    let mut map = target;
    for key in parents {
        let entry = map
            .entry((*key).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let Value::Object(inner) = entry else {
            return;
        };
        map = inner;
    }
    map.insert((*last).to_owned(), value);
}

/// Drops the null or empty blocks at the fixed-name levels `pipeline`, `pipeline.<stage>`,
/// `tracker` and `metrics`, recursively, and leaves everything else, `components` and its
/// entries included, as it is.
pub fn normalise(value: &Value) -> Value {
    let Value::Object(root) = value else {
        return value.clone();
    };
    let mut out = root.clone();
    if let Some(Value::Object(pipeline)) = out.get_mut("pipeline") {
        pipeline.retain(|key, block| Stage::from_name(key).is_none() || !is_empty_block(block));
    }
    out.retain(|key, block| {
        !matches!(key.as_str(), "pipeline" | "tracker" | "metrics") || !is_empty_block(block)
    });
    Value::Object(out)
}

/// The documents [`split`] makes of one config.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitDocuments {
    /// `definitions.yaml`.
    pub definitions: Value,
    /// The repository file.
    pub repository: Value,
    /// `settings.yaml`.
    pub settings: Value,
    /// The tracker mapping, its sections at its root.
    pub mapping: Value,
}

impl SplitDocuments {
    /// The document of kind `kind`.
    pub fn document(&self, kind: DocumentKind) -> &Value {
        match kind {
            DocumentKind::Definitions => &self.definitions,
            DocumentKind::Repository => &self.repository,
            DocumentKind::Settings => &self.settings,
            DocumentKind::Mapping => &self.mapping,
        }
    }
}

/// Splits today's single config into its documents through the home table: each home leaf goes
/// to its document at its path without the document's prefix, each `components.<name>`
/// declaration (empty or null included) to the repository file, and `components` itself too.
/// Keys homed in the project record ([`RECORD_HOMES`]) go to no document, nor do null and empty
/// blocks at the fixed-name levels. A key with no home of its own is refused as `unknown key` at
/// its path, even one that has a home under `tracker`.
pub fn split(value: &Value) -> Result<SplitDocuments, HomeError> {
    #[derive(Default)]
    struct Split {
        documents: [Map<String, Value>; 4],
    }
    impl Split {
        fn of(&mut self, document: DocumentKind) -> &mut Map<String, Value> {
            let index = DocumentKind::ALL
                .iter()
                .position(|kind| *kind == document)
                .unwrap_or_default();
            &mut self.documents[index]
        }
    }
    impl Visitor for Split {
        fn home(
            &mut self,
            keys: &[&str],
            document: DocumentKind,
            value: &Value,
        ) -> Result<(), HomeError> {
            let keys = keys.strip_prefix(document.prefix()).unwrap_or(keys);
            insert_at(self.of(document), keys, value.clone());
            Ok(())
        }

        fn record(&mut self, _: &[&str]) -> Result<(), HomeError> {
            Ok(())
        }

        fn shifted(&mut self, keys: &[&str], _: Shifted) -> Result<(), HomeError> {
            Err(unknown_key(keys))
        }

        fn components(&mut self, value: &Value) -> Result<(), HomeError> {
            self.of(DocumentKind::Repository)
                .insert("components".to_owned(), value.clone());
            Ok(())
        }

        fn components_mapping(&mut self) {
            self.of(DocumentKind::Repository)
                .entry("components")
                .or_insert_with(|| Value::Object(Map::new()));
        }

        fn declaration(&mut self, name: &str, value: &Value) -> Result<bool, HomeError> {
            let declared = match value {
                Value::Object(_) => Value::Object(Map::new()),
                other => other.clone(),
            };
            insert_at(
                self.of(DocumentKind::Repository),
                &["components", name],
                declared,
            );
            Ok(true)
        }
    }
    let mut split = Split::default();
    walk(root_mapping(value)?, &[], 0, &mut split)?;
    let [definitions, repository, settings, mapping] = split.documents.map(Value::Object);
    Ok(SplitDocuments {
        definitions,
        repository,
        settings,
        mapping,
    })
}

/// The home-leaf paths a document of kind `document` holds, as `.`-joined `config.yaml` paths,
/// its prefix included, counting an empty, null or non-mapping `components.<name>` as the path
/// `components.<name>`. Keys with no home of their own, and keys homed in the project record, are
/// not listed.
pub fn leaf_paths(value: &Value, document: DocumentKind) -> BTreeSet<String> {
    struct Leaves(BTreeSet<String>);
    impl Visitor for Leaves {
        fn home(&mut self, keys: &[&str], _: DocumentKind, _: &Value) -> Result<(), HomeError> {
            self.0.insert(keys.join("."));
            Ok(())
        }

        fn record(&mut self, _: &[&str]) -> Result<(), HomeError> {
            Ok(())
        }

        fn shifted(&mut self, _: &[&str], _: Shifted) -> Result<(), HomeError> {
            Ok(())
        }

        fn components(&mut self, _: &Value) -> Result<(), HomeError> {
            Ok(())
        }

        fn declaration(&mut self, name: &str, value: &Value) -> Result<bool, HomeError> {
            if is_empty_block(value) || !value.is_object() {
                self.0.insert(format!("components.{name}"));
            }
            Ok(true)
        }
    }
    let mut leaves = Leaves(BTreeSet::new());
    if value.is_object() {
        // An unknown key ends the walk early; the paths found before it are kept.
        let _ = walk_document(value, document, &mut leaves);
    }
    leaves.0
}

#[cfg(test)]
mod tests {
    use super::{Lookup, home_of};
    use crate::Stage;
    use crate::schema::{COMPONENT_KEYS, SHARED_KEYS, TOP_KEYS, TRACKER_KEYS, block_keys};

    fn placed(path: &[&str]) -> bool {
        matches!(
            home_of(path),
            Lookup::Home(_) | Lookup::Record | Lookup::Prefix
        )
    }

    #[test]
    fn every_schema_key_has_a_home() {
        let mut paths: Vec<Vec<String>> = Vec::new();
        paths.extend(TOP_KEYS.iter().map(|key| vec![(*key).to_owned()]));
        paths.extend(
            COMPONENT_KEYS
                .iter()
                .map(|key| vec!["components".to_owned(), "api".to_owned(), (*key).to_owned()]),
        );
        paths.extend(
            TRACKER_KEYS
                .iter()
                .map(|key| vec!["tracker".to_owned(), (*key).to_owned()]),
        );
        paths.extend(
            SHARED_KEYS
                .iter()
                .map(|key| vec!["pipeline".to_owned(), (*key).to_owned()]),
        );
        for stage in Stage::ALL {
            for key in block_keys(stage) {
                paths.push(vec![
                    "pipeline".to_owned(),
                    stage.name().to_owned(),
                    (*key).to_owned(),
                ]);
            }
        }
        for path in paths {
            let keys: Vec<&str> = path.iter().map(String::as_str).collect();
            assert!(placed(&keys), "{} has no home", keys.join("."));
        }
    }

    #[test]
    fn stage_segments_match_stage_names_only() {
        assert_eq!(
            home_of(&["pipeline", "plan", "agent"]),
            Lookup::Home(super::DocumentKind::Settings)
        );
        assert_eq!(home_of(&["pipeline", "nonsense", "agent"]), Lookup::None);
        assert_eq!(home_of(&["pipeline"]), Lookup::Prefix);
    }
}
