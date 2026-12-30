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
//! in each. A tree home ([`TREE_HOMES`]) is a directory of files at a location, a home outside
//! every document too: its key is refused in each.
//!
//! The eighth document, `installation.yaml` ([`DocumentKind::Installation`]), holds the
//! installation-wide settings, `providers` among them. It is read only at the config
//! repository's settings location, by [`read_installation`](crate::read_installation), and is not
//! a loader document: [`split`] refuses its keys in `config.yaml`, and the home check names it as
//! their home in the documents without a prefix. [`installation_path`] gives its path from the
//! repository's root, the path the settings location's config-owner test uses.
//!
//! The keys `ceiling` and `permissions` at the root of a document are refused whatever they
//! hold, a null or empty block included, with an error naming their home: the file
//! `ceiling.yaml`, which holds its keys at its own root, and the permission tree.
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
//! - the fixed-name levels `pipeline`, `pipeline.<stage>`, `tracker`, `metrics` and
//!   `contributions`, which hold keys of several documents; a null or empty block there holds no
//!   key and passes anywhere;
//! - `components` and each `components.<name>` entry, which are declarations homed in the
//!   repository file. In a repository file an entry is kept as written, empty, null or not a
//!   mapping, for the loader to judge; elsewhere an empty `components` passes, and an empty,
//!   null or non-mapping entry is a key misplaced from the repository file.

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Map, Value};

use mintswarm_domain::project::{AppRole, Location};

use crate::schema::{check_actions, kind};
use crate::{Action, Error, Path, Stage};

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
    /// `trust.yaml`: the project's intake trust, a factory setting.
    Trust,
    /// `repository-settings/<repo-key>.yaml`: one code repository's factory settings, the
    /// actions that act on it. It is apart from the repository file, which holds definitions.
    RepositorySettings,
    /// `ceiling.yaml`: the project's ceiling, the hard limit on its agents, a factory definition.
    Ceiling,
    /// `installation.yaml`: the installation-wide settings, such as further login providers, a
    /// factory setting read only at the config repository's settings location.
    Installation,
}

impl DocumentKind {
    /// Every document kind.
    pub const ALL: [DocumentKind; 8] = [
        DocumentKind::Definitions,
        DocumentKind::Repository,
        DocumentKind::Settings,
        DocumentKind::Mapping,
        DocumentKind::Trust,
        DocumentKind::RepositorySettings,
        DocumentKind::Ceiling,
        DocumentKind::Installation,
    ];

    /// The kind of location the document is kept at.
    pub fn location_kind(self) -> LocationKind {
        match self {
            DocumentKind::Definitions | DocumentKind::Repository | DocumentKind::Ceiling => {
                LocationKind::Definitions
            }
            DocumentKind::Settings
            | DocumentKind::Mapping
            | DocumentKind::Trust
            | DocumentKind::RepositorySettings
            | DocumentKind::Installation => LocationKind::Settings,
        }
    }

    /// What the document is about.
    pub fn scope(self) -> Scope {
        match self {
            DocumentKind::Definitions
            | DocumentKind::Settings
            | DocumentKind::Trust
            | DocumentKind::Ceiling
            | DocumentKind::Installation => Scope::Project,
            DocumentKind::Repository | DocumentKind::RepositorySettings => Scope::Repository,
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
            DocumentKind::Trust => "trust.yaml",
            DocumentKind::RepositorySettings => "repository-settings/<repo-key>.yaml",
            DocumentKind::Ceiling => "ceiling.yaml",
            DocumentKind::Installation => INSTALLATION_FILE,
        }
    }

    /// The keys a document's home paths start with, which the document leaves out: `tracker`
    /// for a tracker mapping, whose sections sit at its root, for `trust.yaml`, whose `ingest` is
    /// `tracker.ingest`, and for a repository settings document, whose `actions` is
    /// `tracker.actions`; `ceiling` for `ceiling.yaml`, whose `deny` is `ceiling.deny`; none for
    /// the other documents.
    pub fn prefix(self) -> &'static [&'static str] {
        match self {
            DocumentKind::Mapping | DocumentKind::Trust | DocumentKind::RepositorySettings => {
                &["tracker"]
            }
            DocumentKind::Ceiling => &["ceiling"],
            DocumentKind::Definitions
            | DocumentKind::Repository
            | DocumentKind::Settings
            | DocumentKind::Installation => &[],
        }
    }
}

impl fmt::Display for DocumentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.template())
    }
}

/// The installation document, `installation.yaml`, under the config repository's settings
/// location: the template of [`DocumentKind::Installation`].
pub const INSTALLATION_FILE: &str = "installation.yaml";

/// The path of [`INSTALLATION_FILE`] at `location`, from the repository's root: under
/// `location.path`, or the bare name when the path is empty. It is the path the settings
/// location's config-owner test uses, as `.mintswarm/config.yaml` is the default branch's.
pub fn installation_path(location: &Location) -> String {
    if location.path.is_empty() {
        INSTALLATION_FILE.to_owned()
    } else {
        format!("{}/{INSTALLATION_FILE}", location.path)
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
/// The directory of the stage files, from the definitions location, as a literal so that
/// [`STAGE_FILES`] can be built from it.
macro_rules! stage_dir {
    () => {
        "pipelines/agents/"
    };
}
/// The directory of the stage files, from the definitions location: the prefix of every entry
/// of [`STAGE_FILES`].
pub const STAGE_DIR: &str = stage_dir!();
/// The per-stage definitions, single files at the definitions location, each optional: one
/// `pipelines/agents/<stage>.md` per stage file the factory's agents run.
pub const STAGE_FILES: [&str; 14] = [
    concat!(stage_dir!(), "analyse.md"),
    concat!(stage_dir!(), "assess.md"),
    concat!(stage_dir!(), "assess-decomposition.md"),
    concat!(stage_dir!(), "decompose.md"),
    concat!(stage_dir!(), "decomposition-review.md"),
    concat!(stage_dir!(), "design.md"),
    concat!(stage_dir!(), "design-review.md"),
    concat!(stage_dir!(), "gates.md"),
    concat!(stage_dir!(), "implement.md"),
    concat!(stage_dir!(), "landing.md"),
    concat!(stage_dir!(), "merge-triage.md"),
    concat!(stage_dir!(), "plan.md"),
    concat!(stage_dir!(), "plan-review.md"),
    concat!(stage_dir!(), "review.md"),
];
/// Today's single repository config, which a location may hold instead of its documents until
/// mintswarm's files move.
pub const CONFIG_FILE: &str = "config.yaml";
/// The in-tree definitions directory, from the repository's root: where a repository that keeps
/// its factory definitions in its tree holds them on its work branch.
pub const DEFINITIONS_DIR: &str = ".mintswarm";
/// The project setup file, from the repository's root: the dogfood stand-in for the project
/// record. The session scripts read it from the checkout; the runner tools read it at the commit
/// they read the config at, or from a file they are given.
pub const SETUP_FILE: &str = ".mintswarm/dogfood/project-setup.yaml";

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

use DocumentKind::{
    Ceiling as C, Definitions as D, Installation as I, Mapping as M, Repository as R,
    RepositorySettings as RS, Settings as S, Trust as T,
};

/// The home table: every key path the documents may hold, with its document.
pub const HOMES: &[Home] = &[
    row("tenets", D),
    row("components.<name>.description", R),
    row("components.<name>.paths", R),
    row("components.<name>.system", R),
    row("components.<name>.domain", R),
    row("shared", R),
    row("pipeline.non_production", R),
    row("pipeline.experimental_folders", R),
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
    row("pipeline.affinity_grace", S),
    row("components.<name>.reviewers", S),
    row("pipeline.design.store", S),
    row("pipeline.plan.approval", S),
    row("pipeline.design-review.max_rounds", S),
    row("pipeline.decomposition-review.max_rounds", S),
    row("pipeline.plan-review.max_rounds", S),
    row("pipeline.review.max_rounds", S),
    row("pipeline.review.dependencies", S),
    row("pipeline.landing.mode", S),
    row("pipeline.landing.footprint", S),
    row("pipeline.landing.min_confidence", S),
    row("pipeline.landing.waived_hard_triggers", S),
    row("pipeline.landing.protected_paths", S),
    row("pipeline.gates.summary", S),
    row("pipeline.gates.report", S),
    row("tracker.ingest", T),
    row("actions", S),
    row("tracker.actions", RS),
    row("metrics.activity", S),
    row("contributions.cla", S),
    row("approval", S),
    row("tracker.kinds", M),
    row("tracker.components", M),
    row("tracker.state", M),
    row("tracker.plan_verdict", M),
    row("tracker.decomp_verdict", M),
    row("tracker.short_title", M),
    row("tracker.decision", M),
    row("tracker.fields", M),
    row("ceiling.version", C),
    row("ceiling.capabilities", C),
    row("ceiling.deny", C),
    row("ceiling.credentials", C),
    row("ceiling.network", C),
    row("providers", I),
];

/// One tree home: a directory of files at a location, outside every document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeHome {
    /// The key refused in every document, which is also the directory's name.
    pub key: &'static str,
    /// The kind of location the directory is at.
    pub location: LocationKind,
    /// The files' path under the location's path, with a `<…>` for each free segment.
    pub template: &'static str,
}

/// The tree homes: the permission tree, whose files are the project's permission grants.
pub const TREE_HOMES: &[TreeHome] = &[TreeHome {
    key: "permissions",
    location: LocationKind::Settings,
    template: "permissions/<agent>/<capability>/<name>.yaml",
}];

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
    /// `tracker.actions` in `config.yaml` names an App slug that the split's slug-to-role pairs
    /// do not map.
    UnmappedApp {
        /// The slug.
        slug: String,
    },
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
            HomeError::UnmappedApp { slug } => f.write_str(&unmapped_text(CONFIG_FILE, slug)),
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

/// The text of an App slug `slug` under `tracker.actions` of `document` that no slug-to-role
/// pair maps.
pub(crate) fn unmapped_text(document: &str, slug: &str) -> String {
    format!(
        "{document}: tracker.actions names the App {slug}, which no App role is paired with, so \
         its actions cannot be read"
    )
}

/// The text of a key `key` found in `found` whose home is the project record.
pub(crate) fn record_text(found: &str, key: &str) -> String {
    format!(
        "{found}: {key} is part of the project record: its home is the project record, not a \
         document"
    )
}

/// Refuses a `ceiling` key, then the key of a tree home ([`TREE_HOMES`]), at the root `root` of a
/// document, whatever it holds: null, an empty block and a block with unknown keys too. The
/// error is at the key and names its home.
pub(crate) fn refuse_homed_blocks(root: &Map<String, Value>) -> Result<(), Error> {
    let ceiling = DocumentKind::Ceiling;
    for key in ceiling.prefix() {
        if root.contains_key(*key) {
            let location = ceiling.location_kind();
            return Err(Error::schema(
                &Path::root().key(key),
                format!(
                    "a {noun} whose home is {ceiling} at {location}, at that file's root",
                    noun = location.noun(),
                ),
            ));
        }
    }
    for tree in TREE_HOMES {
        if root.contains_key(tree.key) {
            return Err(Error::schema(
                &Path::root().key(tree.key),
                format!(
                    "a {noun} whose home is the files {template} at {location}",
                    noun = tree.location.noun(),
                    template = tree.template,
                    location = tree.location,
                ),
            ));
        }
    }
    Ok(())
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
    /// A fixed-name level: `pipeline`, `pipeline.<stage>`, `tracker`, `metrics` or
    /// `contributions`.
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

/// Whether `keys` is the path of an actions block: `actions` of `settings.yaml` or
/// `tracker.actions` of a repository settings document.
fn is_actions_block(keys: &[&str]) -> bool {
    matches!(keys, ["actions"] | ["tracker", "actions"])
}

/// The first key of an actions block and its action, when the block is a mapping whose first key
/// names an action.
fn first_action(value: &Value) -> Option<(&str, Action)> {
    let (name, _) = value.as_object()?.iter().next()?;
    Some((name.as_str(), Action::from_name(name)?))
}

/// The home check of one document: refuses the first key homed in another document, or set at
/// the wrong level, as [`HomeError::Misplaced`], the first key homed in the project record as
/// [`HomeError::Record`], and the first key with no home as `unknown key` at its path. Keys are
/// named as written in the found document and in the home document.
///
/// An actions block outside its document names, when its first key is an action, that action's
/// home ([`Action::home`]) at `actions.<name>`, and otherwise the block's own home at `actions`.
///
/// A `ceiling` or `permissions` key at the document's root is refused before any other, in
/// `ceiling.yaml` too and whatever it holds, as [`HomeError::Schema`] at the key, naming its home.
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
        fn home(
            &mut self,
            keys: &[&str],
            home: DocumentKind,
            value: &Value,
        ) -> Result<(), HomeError> {
            if home == self.0 {
                return Ok(());
            }
            if is_actions_block(keys)
                && let Some((name, action)) = first_action(value)
            {
                return Err(HomeError::Misplaced {
                    found: self.0,
                    key: format!("{}.{name}", as_written(keys, self.0)),
                    home: action.home(),
                    home_key: format!("actions.{name}"),
                });
            }
            Err(self.misplaced(keys, home, keys))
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
    refuse_homed_blocks(root_mapping(value)?).map_err(HomeError::Schema)?;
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
/// `tracker`, `metrics` and `contributions`, recursively, and leaves everything else,
/// `components` and its entries included, as it is.
pub fn normalise(value: &Value) -> Value {
    let Value::Object(root) = value else {
        return value.clone();
    };
    let mut out = root.clone();
    if let Some(Value::Object(pipeline)) = out.get_mut("pipeline") {
        pipeline.retain(|key, block| Stage::from_name(key).is_none() || !is_empty_block(block));
    }
    out.retain(|key, block| {
        !matches!(
            key.as_str(),
            "pipeline" | "tracker" | "metrics" | "contributions"
        ) || !is_empty_block(block)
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
    /// `settings.yaml`, without its `actions`, which [`SplitDocuments::actions`] holds.
    pub settings: Value,
    /// The tracker mapping, its sections at its root.
    pub mapping: Value,
    /// `trust.yaml`.
    pub trust: Value,
    /// The actions of `tracker.actions`, with each App slug mapped to its role, or the first
    /// slug the split could not map.
    pub actions: Result<SplitActions, UnmappedApp>,
}

/// The actions [`split`] maps out of `tracker.actions`, divided by [`Action::home`].
#[derive(Debug, Clone, PartialEq)]
pub struct SplitActions {
    /// The `actions` block of `settings.yaml`, when `tracker.actions` is present.
    pub project: Option<Value>,
    /// The repository settings document.
    pub repository_settings: Value,
}

/// An App slug under `tracker.actions` that a split without slug-to-role pairs left unmapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmappedApp {
    /// The slug, the first in key order: by action name, then in its `apps` list.
    pub slug: String,
}

impl SplitDocuments {
    /// The document of kind `kind`: `settings.yaml` with the project actions in it when they
    /// are mapped, and the repository settings document only when they are; `None` for that
    /// document otherwise. `None` for `ceiling.yaml`: the split refuses a `ceiling` block, so no
    /// ceiling comes from one. `None` for `installation.yaml` too: it is read only at the config
    /// repository's settings location, so the split refuses its keys.
    pub fn document(&self, kind: DocumentKind) -> Option<Value> {
        match kind {
            DocumentKind::Definitions => Some(self.definitions.clone()),
            DocumentKind::Repository => Some(self.repository.clone()),
            DocumentKind::Settings => {
                let mut settings = self.settings.clone();
                if let (
                    Ok(SplitActions {
                        project: Some(actions),
                        ..
                    }),
                    Value::Object(map),
                ) = (&self.actions, &mut settings)
                {
                    map.insert("actions".to_owned(), actions.clone());
                }
                Some(settings)
            }
            DocumentKind::Mapping => Some(self.mapping.clone()),
            DocumentKind::Trust => Some(self.trust.clone()),
            DocumentKind::RepositorySettings => self
                .actions
                .as_ref()
                .ok()
                .map(|actions| actions.repository_settings.clone()),
            DocumentKind::Ceiling | DocumentKind::Installation => None,
        }
    }
}

/// Splits today's single config into its documents through the home table: each home leaf goes
/// to its document at its path without the document's prefix, each `components.<name>`
/// declaration (empty or null included) to the repository file, and `components` itself too.
/// Keys homed in the project record ([`RECORD_HOMES`]) go to no document, nor do null and empty
/// blocks at the fixed-name levels. A key with no home of its own is refused as `unknown key` at
/// its path, even one that has a home under `tracker`, and so is a root `actions`, whose home
/// is `settings.yaml`, not `config.yaml`. A key homed in `installation.yaml`, such as
/// `providers`, is refused as [`HomeError::Schema`] at the key, naming that home, so it is never
/// dropped. A root `ceiling` or `permissions` is refused before
/// anything is split, whatever it holds, as [`HomeError::Schema`] naming its home.
///
/// A present `tracker.actions` is checked as `config.yaml` checks it, with or without `pairs`,
/// a failure being [`HomeError::Schema`]. Its rows are then divided by [`Action::home`] between
/// `settings.yaml` `actions` and the repository settings document, each App slug replaced by the
/// role `pairs` gives it. With `pairs`, a slug with no pair fails the split as
/// [`HomeError::UnmappedApp`]; without them, a block that names a slug is left unmapped, as
/// [`UnmappedApp`] for its first slug, and a block that names none is mapped.
pub fn split(
    value: &Value,
    pairs: Option<&[(String, AppRole)]>,
) -> Result<SplitDocuments, HomeError> {
    #[derive(Default)]
    struct Split {
        documents: [Map<String, Value>; 8],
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
            if keys == ["actions"] {
                return Err(unknown_key(keys));
            }
            if document == DocumentKind::Installation {
                return Err(HomeError::Schema(Error::schema(
                    &path_of(keys),
                    format!(
                        "a {noun} whose home is {INSTALLATION_FILE} at the config repository's settings location",
                        noun = document.location_kind().noun(),
                    ),
                )));
            }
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
    let root = root_mapping(value)?;
    refuse_homed_blocks(root).map_err(HomeError::Schema)?;
    walk(root, &[], 0, &mut split)?;
    let [
        definitions,
        repository,
        settings,
        mapping,
        trust,
        mut repository_settings,
        _, // `ceiling.yaml`, whose keys were refused above.
        _, // `installation.yaml`, whose keys were refused in the walk.
    ] = split.documents;
    let actions = match repository_settings.remove("actions") {
        None => Ok(SplitActions {
            project: None,
            repository_settings: Value::Object(repository_settings),
        }),
        Some(block) => map_actions(&block, pairs)?,
    };
    Ok(SplitDocuments {
        definitions: Value::Object(definitions),
        repository: Value::Object(repository),
        settings: Value::Object(settings),
        mapping: Value::Object(mapping),
        trust: Value::Object(trust),
        actions,
    })
}

/// `tracker.actions` of `config.yaml`, `block`, checked as `config.yaml` checks it and divided
/// by [`Action::home`], each App slug mapped through `pairs`.
fn map_actions(
    block: &Value,
    pairs: Option<&[(String, AppRole)]>,
) -> Result<Result<SplitActions, UnmappedApp>, HomeError> {
    let path = Path::root().key("tracker").key("actions");
    check_actions(block, &path).map_err(HomeError::Schema)?;
    let rows = block.as_object().cloned().unwrap_or_default();
    let mut project = Map::new();
    let mut repository = Map::new();
    let mut unmapped = None;
    for (name, mut row) in rows {
        let Some(action) = Action::from_name(&name) else {
            continue;
        };
        if let Some(Value::Array(apps)) = row.get_mut("apps") {
            for app in apps.iter_mut() {
                let Some(slug) = app.as_str().map(str::to_owned) else {
                    continue;
                };
                let role = pairs.map(|pairs| {
                    pairs
                        .iter()
                        .find(|(paired, _)| *paired == slug)
                        .map(|(_, role)| *role)
                });
                match role {
                    Some(Some(role)) => *app = Value::String(role.as_str().to_owned()),
                    Some(None) => return Err(HomeError::UnmappedApp { slug }),
                    None => {
                        unmapped.get_or_insert(UnmappedApp { slug });
                    }
                }
            }
        }
        match action.home() {
            DocumentKind::Settings => project.insert(name, row),
            _ => repository.insert(name, row),
        };
    }
    if let Some(unmapped) = unmapped {
        return Ok(Err(unmapped));
    }
    let mut repository_settings = Map::new();
    repository_settings.insert("actions".to_owned(), Value::Object(repository));
    Ok(Ok(SplitActions {
        project: Some(Value::Object(project)),
        repository_settings: Value::Object(repository_settings),
    }))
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
