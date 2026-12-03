//! The home table, design #892 §5.1–§5.3: the one document, and so the one location, where each
//! configuration key may be set.
//!
//! A project keeps two kinds of content, each at a location of its own ([`LocationKind`]):
//! factory definitions shape the code the factory produces, and factory settings control how the
//! factory behaves. Each kind is split into documents ([`DocumentKind`]) at project, repository
//! or tracker scope ([`Scope`]), and [`HOMES`] gives each key path its document. A key found in
//! any other document is refused with an error naming its home ([`check_homes`]), and today's
//! single `config.yaml` is split into the documents through the same table ([`split`]).
//!
//! A row's pattern is a key path whose segments are keys, `<name>` for any component name or
//! `<stage>` for any [`Stage::name`](crate::Stage::name). A key at a row's path is a home leaf:
//! everything below it belongs to that document, and the document's own checks look inside.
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
    /// One tracker: one document per tracker.
    Tracker,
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
    /// `trackers/<tracker-key>.yaml`: one tracker's factory settings.
    Tracker,
}

impl DocumentKind {
    /// Every document kind, in the order the loader reads them.
    pub const ALL: [DocumentKind; 4] = [
        DocumentKind::Definitions,
        DocumentKind::Repository,
        DocumentKind::Settings,
        DocumentKind::Tracker,
    ];

    /// The kind of location the document is kept at.
    pub fn location_kind(self) -> LocationKind {
        match self {
            DocumentKind::Definitions | DocumentKind::Repository => LocationKind::Definitions,
            DocumentKind::Settings | DocumentKind::Tracker => LocationKind::Settings,
        }
    }

    /// What the document is about.
    pub fn scope(self) -> Scope {
        match self {
            DocumentKind::Definitions | DocumentKind::Settings => Scope::Project,
            DocumentKind::Repository => Scope::Repository,
            DocumentKind::Tracker => Scope::Tracker,
        }
    }

    /// The document's name under its location's path, with `<repo-key>` or `<tracker-key>` for
    /// the key of a repository or a tracker.
    pub fn template(self) -> &'static str {
        match self {
            DocumentKind::Definitions => "definitions.yaml",
            DocumentKind::Repository => "repositories/<repo-key>.yaml",
            DocumentKind::Settings => "settings.yaml",
            DocumentKind::Tracker => "trackers/<tracker-key>.yaml",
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

use DocumentKind::{Definitions as D, Repository as R, Settings as S, Tracker as T};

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
    row("tracker.kind", T),
    row("tracker.kinds", T),
    row("tracker.components", T),
    row("tracker.state", T),
    row("tracker.plan_verdict", T),
    row("tracker.decomp_verdict", T),
    row("tracker.short_title", T),
    row("tracker.fields", T),
];

/// What [`home_of`] finds for a key path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    /// The path is a home leaf of this document.
    Home(DocumentKind),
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

/// The home of the key path `path`, given as its keys.
pub fn home_of(path: &[&str]) -> Lookup {
    let mut prefix = false;
    for home in HOMES {
        let pattern: Vec<&str> = home.pattern.split('.').collect();
        if pattern.len() < path.len() {
            continue;
        }
        if pattern
            .iter()
            .zip(path)
            .all(|(pattern, key)| segment_matches(pattern, key))
        {
            if pattern.len() == path.len() {
                return Lookup::Home(home.document);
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
    /// A key homed in another document.
    Misplaced {
        /// The document the key was found in.
        found: DocumentKind,
        /// The key path.
        key: String,
        /// The document the key is homed in.
        home: DocumentKind,
    },
    /// A key with no home, or a fixed-name level that is not a mapping.
    Schema(Error),
}

impl fmt::Display for HomeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HomeError::Misplaced { found, key, home } => write!(
                f,
                "{found}: {key} is a {noun}: its home is {home} at {location}",
                noun = home.location_kind().noun(),
                location = home.location_kind().location(),
            ),
            HomeError::Schema(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for HomeError {}

/// Whether `value` is null or an empty mapping, a block that holds no key.
fn is_empty_block(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// The position of a key in the walk over a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// A home leaf of this document.
    Home(DocumentKind),
    /// A fixed-name level: `pipeline`, `pipeline.<stage>`, `tracker` or `metrics`.
    Fixed,
    /// `components`.
    Components,
    /// A `components.<name>` declaration.
    Declaration,
    /// No home is at or below the key.
    Unknown,
}

/// The level of the key path `keys`.
fn level(keys: &[&str]) -> Level {
    match keys {
        ["components"] => return Level::Components,
        ["components", _] => return Level::Declaration,
        _ => {}
    }
    match home_of(keys) {
        Lookup::Home(document) => Level::Home(document),
        Lookup::Prefix => Level::Fixed,
        Lookup::None => Level::Unknown,
    }
}

/// What the walk does at each key it reaches.
trait Visitor {
    /// A home leaf of `document` at `keys`, holding `value`.
    fn home(
        &mut self,
        keys: &[&str],
        document: DocumentKind,
        value: &Value,
    ) -> Result<(), HomeError>;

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

/// Walks `map` at `keys`, a mapping level, calling `visitor` at each key.
fn walk(
    map: &Map<String, Value>,
    keys: &[&str],
    visitor: &mut dyn Visitor,
) -> Result<(), HomeError> {
    for (key, value) in map {
        let mut child = keys.to_vec();
        child.push(key.as_str());
        match level(&child) {
            Level::Home(document) => visitor.home(&child, document, value)?,
            Level::Unknown => {
                return Err(HomeError::Schema(Error::schema(
                    &path_of(&child),
                    "unknown key",
                )));
            }
            Level::Fixed => match value {
                Value::Object(inner) => walk(inner, &child, visitor)?,
                Value::Null => {}
                other => {
                    return Err(HomeError::Schema(Error::schema(
                        &path_of(&child),
                        format!("must be a mapping, not {}", kind(other)),
                    )));
                }
            },
            Level::Components => match value {
                Value::Object(inner) => {
                    visitor.components_mapping();
                    walk(inner, &child, visitor)?;
                }
                other => visitor.components(other)?,
            },
            Level::Declaration => {
                let descend = visitor.declaration(key, value)?;
                if let (true, Value::Object(inner)) = (descend, value)
                    && !inner.is_empty()
                {
                    walk(inner, &child, visitor)?;
                }
            }
        }
    }
    Ok(())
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

/// The home check of one document: refuses the first key homed in another document as
/// [`HomeError::Misplaced`], and the first key with no home as `unknown key` at its path.
pub fn check_homes(value: &Value, document: DocumentKind) -> Result<(), HomeError> {
    struct Check(DocumentKind);
    impl Check {
        fn misplaced(&self, keys: &[&str], home: DocumentKind) -> HomeError {
            HomeError::Misplaced {
                found: self.0,
                key: keys.join("."),
                home,
            }
        }
    }
    impl Visitor for Check {
        fn home(&mut self, keys: &[&str], home: DocumentKind, _: &Value) -> Result<(), HomeError> {
            if home == self.0 {
                Ok(())
            } else {
                Err(self.misplaced(keys, home))
            }
        }

        fn components(&mut self, _: &Value) -> Result<(), HomeError> {
            if self.0 == DocumentKind::Repository {
                Ok(())
            } else {
                Err(self.misplaced(&["components"], DocumentKind::Repository))
            }
        }

        fn declaration(&mut self, name: &str, value: &Value) -> Result<bool, HomeError> {
            if self.0 == DocumentKind::Repository {
                return Ok(true);
            }
            match value {
                Value::Object(map) if !map.is_empty() => Ok(true),
                _ => Err(self.misplaced(&["components", name], DocumentKind::Repository)),
            }
        }
    }
    walk(root_mapping(value)?, &[], &mut Check(document))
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
    /// The tracker file.
    pub tracker: Value,
}

impl SplitDocuments {
    /// The document of kind `kind`.
    pub fn document(&self, kind: DocumentKind) -> &Value {
        match kind {
            DocumentKind::Definitions => &self.definitions,
            DocumentKind::Repository => &self.repository,
            DocumentKind::Settings => &self.settings,
            DocumentKind::Tracker => &self.tracker,
        }
    }
}

/// Splits today's single config into its documents through the home table: each home leaf, and
/// each `components.<name>` declaration (empty or null included), goes to its document at the
/// same path, and `components` itself to the repository file. Null and empty blocks at the
/// fixed-name levels give nothing to any document, and a key with no home is refused as
/// [`check_homes`] refuses it.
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
            insert_at(self.of(document), keys, value.clone());
            Ok(())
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
    walk(root_mapping(value)?, &[], &mut split)?;
    let [definitions, repository, settings, tracker] = split.documents.map(Value::Object);
    Ok(SplitDocuments {
        definitions,
        repository,
        settings,
        tracker,
    })
}

/// The home-leaf paths a document holds, `.`-joined, counting an empty, null or non-mapping
/// `components.<name>` as the path `components.<name>`. Keys with no home are not listed.
pub fn leaf_paths(value: &Value) -> BTreeSet<String> {
    struct Leaves(BTreeSet<String>);
    impl Visitor for Leaves {
        fn home(&mut self, keys: &[&str], _: DocumentKind, _: &Value) -> Result<(), HomeError> {
            self.0.insert(keys.join("."));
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
    if let Value::Object(root) = value {
        // An unknown key ends the walk early; the paths found before it are kept.
        let _ = walk(root, &[], &mut leaves);
    }
    leaves.0
}

#[cfg(test)]
mod tests {
    use super::{Lookup, home_of};
    use crate::Stage;
    use crate::schema::{COMPONENT_KEYS, SHARED_KEYS, TOP_KEYS, TRACKER_KEYS, block_keys};

    fn placed(path: &[&str]) -> bool {
        matches!(home_of(path), Lookup::Home(_) | Lookup::Prefix)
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
