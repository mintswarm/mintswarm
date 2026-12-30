//! The project config loader, design #892 §5.1–§5.3: [`load_project_config`] reads a project's
//! documents from its definitions and settings locations at their pinned commits, through one
//! [`LocationReader`], and checks them together.
//!
//! The documents are `definitions.yaml`, one `repositories/<repo-key>.yaml` per code repository and
//! `settings.yaml`, and one `mappings/<mapping-name>.yaml` per mapping name the project's trackers
//! name, all required; `trust.yaml` and one `repository-settings/<repo-key>.yaml` per code
//! repository at the settings location, each optional, an absent one trusting no one; `ceiling.yaml`
//! at the definitions location, optional too, an absent one being the open ceiling, and always read
//! from its own file, beside a transitional `config.yaml` too; and the single files `stages.md`,
//! `tenets.yaml` and `glossary.yaml`, then the stage files `pipelines/agents/<stage>.md`
//! ([`STAGE_FILES`](crate::STAGE_FILES)), at the definitions location, each optional. A mapping is
//! read once, however many trackers name it. Every key is checked against its home
//! ([`HOMES`](crate::HOMES)), component names must be unique across the repository files, and each
//! repository's documents then go through the repository config's checks together, as one disjoint
//! union, never an overlay. Intake trust is checked in `trust.yaml`, and the actions in
//! `settings.yaml` `actions` and the repository settings documents, which name App roles.
//! [`load_tracker_mapping`] reads and checks one tracker's mapping alone.
//! [`read_project_settings`] is the settings-only read: it reads and checks the settings
//! documents of one settings commit alone, reading no path outside the settings location, and
//! gives a [`ProjectSettings`]. [`read_component_names`] is the definitions-only read of the
//! component names at one definitions commit. The full load builds on the same read and check
//! stages as both. [`load_formatters`] and
//! [`document_formatters`] are the formatter-only entry points: they read and check
//! `pipeline.gates.format` of its one home document alone.
//!
//! Once every check passes, the loader keeps one [`RepoView`] per code repository: that checked
//! union, with the mapping of the repository's tracker merged under `tracker` and `tracker.kind`
//! set from the record, as one repository config, with the sources of the documents it was built
//! from. A mapping whose `state` is in the section form leaves its `state` out of the view, since
//! the repository config takes the flat form only; [`TrackerMapping`](crate::TrackerMapping)
//! reads it. Intake trust and the actions are not in the view: they are read from
//! [`ProjectConfig::intake_trust`], [`ProjectConfig::actions`] and
//! [`ProjectConfig::repository_actions`], which name App roles.
//!
//! Until mintswarm's own files move, a location whose project document is absent may hold today's
//! `config.yaml` instead. That kind's documents are then split from it through the home table
//! ([`split`]), which a project with one repository and one tracker only may do; the settings
//! split yields the mapping `default`, `trust.yaml` and, through the slug-to-role pairs the
//! caller passes, the actions. Without pairs, actions that name an App slug stay unmapped, and
//! reading them fails naming the slug. [`load_project_config`], [`load_tracker_mapping`] and
//! [`read_project_settings`] decide by one rule whether a settings commit is read so: when it
//! holds no `settings.yaml` but a `config.yaml`, whatever `mappings/` holds.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{MappingName, RepoKey, RevId, TrackerKey};
use mintswarm_domain::permissions::Ceiling;
use mintswarm_domain::project::{AppRole, CodeRepository, Location, ProjectRecord, Tracker};
use mintswarm_domain::role::roles;
use mintswarm_domain::vcs::{Entry, Listing, RepoPath};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::documents::{
    DefinitionsDocument, MappingDocument, RepositoryDocument, RepositorySettingsDocument,
    SettingsDocument, TrustDocument,
};
use crate::homes::{
    CONFIG_FILE, DocumentKind, HomeError, LocationKind, Lookup, SINGLE_FILES, STAGE_FILES,
    SplitDocuments, UnmappedApp, check_homes, has_home_under, home_of, misplaced_text, normalise,
    record_text, split, unmapped_text,
};
use crate::mapping::is_section_form;
use crate::schema::{
    check_deadmission_grace, check_format_section, check_intake_trust, check_mapping,
    check_role_actions, mapping,
};
use crate::{Error, Formatter, IntakeTrust, Path, RepoConfig, RoleActionTable, parse_yaml};

/// Reads a file, or lists what is at a path, at a commit of a location, without a clone.
pub trait LocationReader: Send + Sync {
    /// The bytes of the file at `path`, a path from the repository's root, in commit `commit` of
    /// `location`'s repository; `None` when there is no file there.
    fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send;

    /// What is at `path` in commit `commit` of `location`'s repository, and every file and other
    /// entry below it, as [`Listing`] describes it. `path` and the listed paths start at the
    /// repository's root, as [`read`](LocationReader::read) takes them, and an empty `path` is the
    /// whole commit.
    ///
    /// Nothing is left out in silence: a symbolic link, a submodule and, on disk, a nested
    /// repository, an empty directory and a special file are in the listing with their kinds. A
    /// listing that found nothing means one thing only: the reader serves this path, and nothing is
    /// there.
    ///
    /// # Errors
    ///
    /// Why the listing failed. A path, commit or location the reader does not serve is one, never
    /// an empty listing.
    fn list(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send;
}

/// The commits a load reads each location at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pins {
    /// The commit of the definitions location.
    pub definitions: RevId,
    /// The commit of the settings location.
    pub settings: RevId,
}

/// Where a document was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSource {
    /// The document's name under its location, such as `settings.yaml` or
    /// `repositories/mintswarm.yaml`.
    pub name: String,
    /// The kind of location it belongs to.
    pub kind: LocationKind,
    /// The location.
    pub location: Location,
    /// The path read: the document's own, or `config.yaml`'s when it was split from it.
    pub path: RepoPath,
    /// The commit read.
    pub commit: RevId,
    /// The sha256 of the bytes read, as lower-case hex.
    pub sha256: String,
}

/// One checked document: where it came from, its value and its typed form.
#[derive(Debug, Clone, PartialEq)]
pub struct Document<T> {
    source: DocumentSource,
    value: Value,
    typed: T,
}

impl<T> Document<T> {
    /// Where it was read from.
    pub fn source(&self) -> &DocumentSource {
        &self.source
    }

    /// Its value as parsed, a null document reading as an empty mapping.
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// Its typed form, parsed from the value without null or empty fixed-name blocks.
    pub fn typed(&self) -> &T {
        &self.typed
    }
}

/// A single file that was read: where from, and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Where it was read from.
    pub source: DocumentSource,
    /// Its bytes.
    pub bytes: Vec<u8>,
}

/// One of the single files or stage files: present with its entry, or absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleFile {
    /// The file's name under the definitions location, such as `stages.md` or
    /// `pipelines/agents/plan.md`.
    pub name: &'static str,
    /// The path read, from the repository's root, whether or not the file is present.
    pub path: RepoPath,
    /// The file, or `None` when the location has none at the pinned commit.
    pub entry: Option<FileEntry>,
}

/// One of the optional documents, `trust.yaml` or a repository settings document at the settings
/// location or `ceiling.yaml` at the definitions location: present with its document, or absent.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionalDocument<T> {
    /// The document's name under its location, such as `trust.yaml`,
    /// `repository-settings/mintswarm.yaml` or `ceiling.yaml`.
    pub name: String,
    /// The document's own path, from the repository's root, whether or not it is present; one
    /// split from `config.yaml` records that file's path in its source instead.
    pub path: RepoPath,
    /// The document, or `None` when its location's commit holds none.
    pub document: Option<Document<T>>,
}

/// One code repository's checked config, as [`ProjectConfig::view`] gives it: the definitions,
/// repository and settings union, with the mapping of the repository's tracker under `tracker`
/// and `tracker.kind` from the record.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoView {
    config: RepoConfig,
    sources: Vec<DocumentSource>,
}

impl RepoView {
    /// The repository config.
    pub fn config(&self) -> &RepoConfig {
        &self.config
    }

    /// The sources of the documents it was built from: the definitions, the repository file,
    /// the settings and the mapping, in that order.
    pub fn sources(&self) -> &[DocumentSource] {
        &self.sources
    }
}

/// The settings half of a project's config, as [`ProjectConfig`] and [`ProjectSettings`] hold
/// it: the settings documents of one settings commit, checked, with the intake trust and the
/// actions they give.
#[derive(Debug, Clone, PartialEq)]
struct SettingsHalf {
    settings: Document<SettingsDocument>,
    mappings: Vec<(MappingName, Document<MappingDocument>)>,
    tracker_mappings: Vec<(TrackerKey, MappingName)>,
    trust: OptionalDocument<TrustDocument>,
    intake_trust: IntakeTrust,
    actions: Result<RoleActionTable, ProjectConfigError>,
    repository_settings: Vec<(RepoKey, OptionalDocument<RepositorySettingsDocument>)>,
    repository_actions: Result<Vec<(RepoKey, RoleActionTable)>, ProjectConfigError>,
}

impl SettingsHalf {
    fn mapping(&self, name: &MappingName) -> Option<&Document<MappingDocument>> {
        self.mappings
            .iter()
            .find(|(mapping_name, _)| mapping_name == name)
            .map(|(_, document)| document)
    }

    fn mapping_of(&self, key: &TrackerKey) -> Option<&Document<MappingDocument>> {
        self.tracker_mappings
            .iter()
            .find(|(tracker_key, _)| tracker_key == key)
            .and_then(|(_, name)| self.mapping(name))
    }

    fn actions(&self) -> Result<&RoleActionTable, ProjectConfigError> {
        self.actions.as_ref().map_err(Clone::clone)
    }

    fn repository_actions(
        &self,
        key: &RepoKey,
    ) -> Result<Option<&RoleActionTable>, ProjectConfigError> {
        let actions = self.repository_actions.as_ref().map_err(Clone::clone)?;
        Ok(actions
            .iter()
            .find(|(repo_key, _)| repo_key == key)
            .map(|(_, table)| table))
    }

    fn repository_settings(&self, key: &RepoKey) -> Option<&Document<RepositorySettingsDocument>> {
        self.repository_settings
            .iter()
            .find(|(repo_key, _)| repo_key == key)
            .and_then(|(_, optional)| optional.document.as_ref())
    }
}

/// Generates the public accessors of the settings half on a type that holds it in its
/// `settings` field, so that [`ProjectConfig`] and [`ProjectSettings`] give the same documents
/// under the same names.
macro_rules! settings_accessors {
    () => {
        /// `settings.yaml`.
        pub fn settings(&self) -> &Document<SettingsDocument> {
            &self.settings.settings
        }

        /// The tracker mappings, one per mapping name the trackers name, in the order the
        /// record's trackers first name them.
        pub fn mappings(&self) -> &[(MappingName, Document<MappingDocument>)] {
            &self.settings.mappings
        }

        /// The tracker mapping named `name`, when a tracker names it.
        pub fn mapping(&self, name: &MappingName) -> Option<&Document<MappingDocument>> {
            self.settings.mapping(name)
        }

        /// The tracker mapping the tracker keyed `key` names.
        pub fn mapping_of(&self, key: &TrackerKey) -> Option<&Document<MappingDocument>> {
            self.settings.mapping_of(key)
        }

        /// `trust.yaml`, when the settings location holds it or it was split from `config.yaml`.
        pub fn trust(&self) -> Option<&Document<TrustDocument>> {
            self.settings.trust.document.as_ref()
        }

        /// `trust.yaml` with its name and path, present or absent.
        pub fn trust_document(&self) -> &OptionalDocument<TrustDocument> {
            &self.settings.trust
        }

        /// The intake trust of `trust.yaml`, trusting nothing when the document or its `ingest`
        /// is absent.
        pub fn intake_trust(&self) -> &IntakeTrust {
            &self.settings.intake_trust
        }

        /// The project actions of `settings.yaml` `actions`, trusting no one when absent; an
        /// [`ProjectConfigError::UnmappedApp`] when they were split from `config.yaml` without a
        /// pair for an App slug they name.
        pub fn actions(&self) -> Result<&RoleActionTable, ProjectConfigError> {
            self.settings.actions()
        }

        /// The actions of the repository keyed `key`, from its repository settings document,
        /// trusting no one when the document is absent; `None` for a key the project has no
        /// repository of, and an [`ProjectConfigError::UnmappedApp`] as for `actions`.
        pub fn repository_actions(
            &self,
            key: &RepoKey,
        ) -> Result<Option<&RoleActionTable>, ProjectConfigError> {
            self.settings.repository_actions(key)
        }

        /// The repository settings document of the repository keyed `key`, when it is present.
        pub fn repository_settings(
            &self,
            key: &RepoKey,
        ) -> Option<&Document<RepositorySettingsDocument>> {
            self.settings.repository_settings(key)
        }

        /// The repository settings documents, one per code repository in the record's order,
        /// each with its name and path, present or absent.
        pub fn repository_settings_documents(
            &self,
        ) -> &[(RepoKey, OptionalDocument<RepositorySettingsDocument>)] {
            &self.settings.repository_settings
        }
    };
}

/// A project's config, read and checked by [`load_project_config`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectConfig {
    definitions: Document<DefinitionsDocument>,
    repositories: Vec<(RepoKey, Document<RepositoryDocument>)>,
    settings: SettingsHalf,
    ceiling: OptionalDocument<Ceiling>,
    files: Vec<SingleFile>,
    views: Vec<(RepoKey, RepoView)>,
}

impl ProjectConfig {
    /// `definitions.yaml`.
    pub fn definitions(&self) -> &Document<DefinitionsDocument> {
        &self.definitions
    }

    /// The repository files, one per code repository, in the record's order.
    pub fn repositories(&self) -> &[(RepoKey, Document<RepositoryDocument>)] {
        &self.repositories
    }

    /// The repository file of the repository keyed `key`.
    pub fn repository(&self, key: &RepoKey) -> Option<&Document<RepositoryDocument>> {
        self.repositories
            .iter()
            .find(|(repo_key, _)| repo_key == key)
            .map(|(_, document)| document)
    }

    settings_accessors!();

    /// The project's ceiling: the one `ceiling.yaml` holds, or the open ceiling when the file is
    /// absent.
    ///
    /// Absent means that the reader's listing found nothing at the path: the load refuses anything
    /// there that is no regular file, and a listing that fails.
    pub fn ceiling(&self) -> Ceiling {
        match &self.ceiling.document {
            Some(document) => document.typed.clone(),
            None => Ceiling::open(),
        }
    }

    /// `ceiling.yaml` with its name and path, present or absent.
    pub fn ceiling_document(&self) -> &OptionalDocument<Ceiling> {
        &self.ceiling
    }

    /// The single files, then the stage files, each present or absent.
    pub fn files(&self) -> &[SingleFile] {
        &self.files
    }

    /// The single or stage file named `name`, such as `stages.md` or `pipelines/agents/plan.md`.
    pub fn file(&self, name: &str) -> Option<&SingleFile> {
        self.files.iter().find(|file| file.name == name)
    }

    /// The view of the code repository keyed `key`, `None` when the project has no such
    /// repository.
    pub fn view(&self, key: &RepoKey) -> Option<&RepoView> {
        self.views
            .iter()
            .find(|(repo_key, _)| repo_key == key)
            .map(|(_, view)| view)
    }
}

/// A project's settings alone, read and checked by [`read_project_settings`] at one settings
/// commit: the same documents, intake trust and actions [`ProjectConfig`] gives, and the
/// de-admission grace of `settings.yaml`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectSettings {
    settings: SettingsHalf,
    deadmission_grace: Duration,
}

impl ProjectSettings {
    settings_accessors!();

    /// The de-admission grace, `pipeline.deadmission_grace_seconds` of `settings.yaml`, 600
    /// seconds when absent.
    pub fn deadmission_grace(&self) -> Duration {
        self.deadmission_grace
    }
}

/// Why a project config is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectConfigError {
    /// A read failed.
    Read {
        /// The document read.
        document: String,
        /// The kind of its location.
        kind: LocationKind,
        /// The path read.
        path: String,
        /// Why it failed.
        error: RepoReadError,
    },
    /// A required document is absent at the pinned commit.
    Missing {
        /// The document.
        document: String,
        /// The kind of its location.
        kind: LocationKind,
        /// The path read.
        path: String,
    },
    /// Something that is not a regular file is in a document's place, or on the way to it, so the
    /// document is neither present nor absent.
    NotPlainFile {
        /// The document.
        document: String,
        /// The kind of its location.
        kind: LocationKind,
        /// The document's path.
        path: String,
        /// What is there: the entry at the path, or the first one on the way that is no directory.
        entry: Entry,
    },
    /// A document fails its checks.
    Document {
        /// The document.
        document: String,
        /// What is wrong, with its key path.
        error: Error,
    },
    /// A document holds a key homed in another document, or set at the wrong level of its own.
    Misplaced {
        /// The document the key was found in.
        document: String,
        /// That document's kind.
        found: DocumentKind,
        /// The key path as written in that document.
        key: String,
        /// The document the key is homed in.
        home: DocumentKind,
        /// The key path as written in the home document.
        home_key: String,
    },
    /// A document holds a key homed in the project record.
    InRecord {
        /// The document the key was found in.
        document: String,
        /// The key path as written in that document.
        key: String,
    },
    /// A tracker names a mapping the settings location holds no document for.
    MissingMapping {
        /// The first tracker, in the record's order, that names the mapping.
        tracker: TrackerKey,
        /// The mapping's name.
        mapping: MappingName,
        /// The path read.
        path: String,
    },
    /// The project has no tracker of the key asked for.
    UnknownTracker {
        /// The key asked for.
        tracker: TrackerKey,
    },
    /// Two repository files declare the same component.
    DuplicateComponent {
        /// The component's name.
        name: String,
        /// The repository file that declares it first, in the record's order.
        first: String,
        /// The other repository file.
        second: String,
    },
    /// `settings.yaml` holds settings for a component no repository file declares.
    UnknownComponent {
        /// The document, `settings.yaml`.
        document: String,
        /// The component's name.
        name: String,
    },
    /// `tracker.actions` in `config.yaml` names an App slug no slug-to-role pair maps: the split
    /// with pairs is refused, and reading the actions of a split without pairs fails.
    UnmappedApp {
        /// The document the slug is in, `config.yaml`.
        document: String,
        /// The slug.
        slug: String,
    },
    /// A location holds only `config.yaml`, and the project has other than one repository and
    /// one tracker.
    TransitionalShape {
        /// The kind of the location.
        kind: LocationKind,
        /// The project's repositories.
        repositories: usize,
        /// The project's trackers.
        trackers: usize,
    },
}

impl fmt::Display for ProjectConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read {
                document,
                kind,
                path,
                error,
            } => write!(f, "{document}: reading {path} at {kind} failed: {error}"),
            Self::Missing {
                document,
                kind,
                path,
            } => write!(f, "{document} is missing at {kind}: there is no {path}"),
            Self::NotPlainFile {
                document,
                kind,
                path,
                entry,
            } => write!(
                f,
                "{document}: {path} at {kind} is not a plain file: {entry}"
            ),
            Self::Document { document, error } => write!(f, "{document}: {error}"),
            Self::Misplaced {
                document,
                key,
                home,
                home_key,
                ..
            } => f.write_str(&misplaced_text(document, key, *home, home_key)),
            Self::InRecord { document, key } => f.write_str(&record_text(document, key)),
            Self::MissingMapping {
                tracker,
                mapping,
                path,
            } => write!(
                f,
                "the tracker {tracker} names the mapping {mapping}, but there is no {path} at {}",
                LocationKind::Settings
            ),
            Self::UnknownTracker { tracker } => {
                write!(f, "the project has no tracker keyed {tracker}")
            }
            Self::DuplicateComponent {
                name,
                first,
                second,
            } => write!(
                f,
                "the component {name} is declared in both {first} and {second}"
            ),
            Self::UnknownComponent { document, name } => write!(
                f,
                "{document}: components.{name} is not a component any repository file declares"
            ),
            Self::UnmappedApp { document, slug } => f.write_str(&unmapped_text(document, slug)),
            Self::TransitionalShape {
                kind,
                repositories,
                trackers,
            } => write!(
                f,
                "{CONFIG_FILE} at {kind} stands in for its documents only in a project with one \
                 repository and one tracker; this project has {repositories} repositories and \
                 {trackers} trackers"
            ),
        }
    }
}

impl std::error::Error for ProjectConfigError {}

/// A document read and parsed, before its checks.
struct Raw {
    source: DocumentSource,
    value: Value,
}

/// `name` under the location's path.
fn under(location: &Location, name: &str) -> String {
    if location.path.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{name}", location.path)
    }
}

/// The name of the repository file of `key`.
fn repository_name(key: &RepoKey) -> String {
    format!("repositories/{key}.yaml")
}

/// The name of the repository settings document of `key`.
fn repository_settings_name(key: &RepoKey) -> String {
    format!("repository-settings/{key}.yaml")
}

/// The name of the mapping document of `name`.
fn mapping_name(name: &MappingName) -> String {
    format!("mappings/{name}.yaml")
}

/// The mapping name the transitional split yields its mapping under.
const DEFAULT_MAPPING: &str = "default";

/// One location of the load, at its pin.
struct At<'a, R> {
    reads: &'a R,
    kind: LocationKind,
    location: &'a Location,
    commit: &'a RevId,
}

impl<R: LocationReader> At<'_, R> {
    /// The source `name` has when read from `path` with `bytes`.
    fn source(&self, name: &str, path: &str, bytes: &[u8]) -> DocumentSource {
        DocumentSource {
            name: name.to_owned(),
            kind: self.kind,
            location: self.location.clone(),
            path: RepoPath(path.as_bytes().to_vec()),
            commit: self.commit.clone(),
            sha256: sha256_hex(bytes),
        }
    }

    /// The bytes of `name`, read under the location's path, with that path.
    async fn read(&self, name: &str) -> Result<(String, Option<Vec<u8>>), ProjectConfigError> {
        let path = under(self.location, name);
        let bytes = self
            .reads
            .read(
                self.location,
                self.commit,
                &RepoPath(path.as_bytes().to_vec()),
            )
            .await
            .map_err(|error| ProjectConfigError::Read {
                document: name.to_owned(),
                kind: self.kind,
                path: path.clone(),
                error,
            })?;
        Ok((path, bytes))
    }

    /// The optional document `name`, parsed, or `None` when absent.
    async fn optional(&self, name: &str) -> Result<Option<Raw>, ProjectConfigError> {
        let (path, bytes) = self.read(name).await?;
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        Ok(Some(Raw {
            value: parse_document(name, &bytes)?,
            source: self.source(name, &path, &bytes),
        }))
    }

    /// The required document `name`, parsed.
    async fn required(&self, name: &str) -> Result<Raw, ProjectConfigError> {
        let (path, bytes) = self.read(name).await?;
        let Some(bytes) = bytes else {
            return Err(ProjectConfigError::Missing {
                document: name.to_owned(),
                kind: self.kind,
                path,
            });
        };
        Ok(Raw {
            value: parse_document(name, &bytes)?,
            source: self.source(name, &path, &bytes),
        })
    }
}

/// The YAML text `bytes` as a value, a null document reading as an empty mapping.
fn parse_document(name: &str, bytes: &[u8]) -> Result<Value, ProjectConfigError> {
    match parse_text(name, bytes)? {
        Value::Null => Ok(Value::Object(Map::new())),
        value => Ok(value),
    }
}

/// The YAML text `bytes` as a value, a null document reading as null.
fn parse_text(name: &str, bytes: &[u8]) -> Result<Value, ProjectConfigError> {
    let document_error = |error| ProjectConfigError::Document {
        document: name.to_owned(),
        error,
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|_| document_error(Error::yaml(&Path::root(), "is not UTF-8 text")))?;
    parse_yaml(text).map_err(document_error)
}

/// A home check failure of `document`, as the loader reports it.
fn home_error(document: &str, error: HomeError) -> ProjectConfigError {
    match error {
        HomeError::Misplaced {
            found,
            key,
            home,
            home_key,
        } => ProjectConfigError::Misplaced {
            document: document.to_owned(),
            found,
            key,
            home,
            home_key,
        },
        HomeError::Record { key, .. } => ProjectConfigError::InRecord {
            document: document.to_owned(),
            key,
        },
        HomeError::Schema(error) => ProjectConfigError::Document {
            document: document.to_owned(),
            error,
        },
        HomeError::UnmappedApp { slug } => ProjectConfigError::UnmappedApp {
            document: document.to_owned(),
            slug,
        },
    }
}

/// Reading actions that a split without pairs left unmapped.
fn unmapped(app: &UnmappedApp) -> ProjectConfigError {
    ProjectConfigError::UnmappedApp {
        document: CONFIG_FILE.to_owned(),
        slug: app.slug.clone(),
    }
}

/// Whether the one repository and one tracker the transitional path needs are what `project`
/// has, refused otherwise for a location of kind `kind`.
fn transitional_shape(
    kind: LocationKind,
    project: &ProjectRecord,
) -> Result<(), ProjectConfigError> {
    if project.repositories().len() != 1 || project.trackers().len() != 1 {
        return Err(ProjectConfigError::TransitionalShape {
            kind,
            repositories: project.repositories().len(),
            trackers: project.trackers().len(),
        });
    }
    Ok(())
}

/// `config.yaml`, read at `path` with `bytes`, split into its documents.
struct Transitional {
    path: String,
    bytes: Vec<u8>,
    documents: SplitDocuments,
}

impl Transitional {
    /// `config.yaml` with `bytes` at `path`, split with the slug-to-role pairs `apps`, under the
    /// transitional rule.
    fn new(
        kind: LocationKind,
        project: &ProjectRecord,
        path: String,
        bytes: Vec<u8>,
        apps: Option<&[(String, AppRole)]>,
    ) -> Result<Self, ProjectConfigError> {
        transitional_shape(kind, project)?;
        let documents = split(&parse_document(CONFIG_FILE, &bytes)?, apps)
            .map_err(|error| home_error(CONFIG_FILE, error))?;
        Ok(Transitional {
            path,
            bytes,
            documents,
        })
    }

    /// The document of kind `kind`, named `name`, recording `config.yaml`'s path and sha256;
    /// `None` for a repository settings document whose actions are unmapped.
    fn derived_if<R: LocationReader>(
        &self,
        at: &At<'_, R>,
        kind: DocumentKind,
        name: &str,
    ) -> Option<Raw> {
        self.documents.document(kind).map(|value| Raw {
            source: at.source(name, &self.path, &self.bytes),
            value,
        })
    }

    /// The document of kind `kind`, one the split always yields, named `name`.
    fn derived<R: LocationReader>(&self, at: &At<'_, R>, kind: DocumentKind, name: &str) -> Raw {
        self.derived_if(at, kind, name).unwrap_or_else(|| Raw {
            source: at.source(name, &self.path, &self.bytes),
            value: Value::Object(Map::new()),
        })
    }
}

/// How a definitions commit is read.
enum DefinitionsShape {
    /// From its documents: `definitions.yaml`, read at `path` with `bytes`, and the repository
    /// files.
    Documents { path: String, bytes: Vec<u8> },
    /// From `config.yaml`, read at `path` with `bytes`.
    Transitional { path: String, bytes: Vec<u8> },
}

/// How the definitions commit of `at` is read, the one rule [`load_project_config`],
/// [`read_component_names`] and [`load_formatters`] follow: from its documents when it holds `definitions.yaml`; from
/// `config.yaml` when it holds that file alone; and refused with `definitions.yaml` missing when
/// it holds neither.
async fn definitions_shape<R: LocationReader>(
    at: &At<'_, R>,
) -> Result<DefinitionsShape, ProjectConfigError> {
    let name = DocumentKind::Definitions.template();
    let (path, bytes) = at.read(name).await?;
    if let Some(bytes) = bytes {
        return Ok(DefinitionsShape::Documents { path, bytes });
    }
    let (config_path, config_bytes) = at.read(CONFIG_FILE).await?;
    let Some(bytes) = config_bytes else {
        return Err(ProjectConfigError::Missing {
            document: name.to_owned(),
            kind: at.kind,
            path,
        });
    };
    Ok(DefinitionsShape::Transitional {
        path: config_path,
        bytes,
    })
}

/// Reads `definitions.yaml` and the repository files, from their own files or, when
/// `definitions.yaml` is absent and `config.yaml` is present, split from `config.yaml` without
/// slug-to-role pairs, since definitions never hold actions.
async fn read_definitions<R: LocationReader>(
    at: &At<'_, R>,
    project: &ProjectRecord,
) -> Result<(Raw, Vec<Raw>), ProjectConfigError> {
    let names: Vec<String> = project
        .repositories()
        .iter()
        .map(|repository| repository_name(&repository.repo_key))
        .collect();
    let project_name = DocumentKind::Definitions.template();
    match definitions_shape(at).await? {
        DefinitionsShape::Documents { path, bytes } => {
            let definitions = Raw {
                value: parse_document(project_name, &bytes)?,
                source: at.source(project_name, &path, &bytes),
            };
            let mut repositories = Vec::with_capacity(names.len());
            for name in &names {
                repositories.push(at.required(name).await?);
            }
            Ok((definitions, repositories))
        }
        DefinitionsShape::Transitional { path, bytes } => {
            let split = Transitional::new(at.kind, project, path, bytes, None)?;
            Ok((
                split.derived(at, DocumentKind::Definitions, project_name),
                names
                    .iter()
                    .map(|name| split.derived(at, DocumentKind::Repository, name))
                    .collect(),
            ))
        }
    }
}

/// `ceiling.yaml` of the definitions commit of `at`, parsed, or `None` when absent: read from its
/// own file whichever [`DefinitionsShape`] the commit has. A null document stays null, which the
/// home check refuses, so that a ceiling that lost its content is not read as an open one.
///
/// The path is listed before it is read, so that only a path with nothing at it is absent: a link,
/// a directory or a submodule there, or on the way to it, is refused
/// ([`ProjectConfigError::NotPlainFile`]), and a failed listing, or a listed file that is absent
/// when read, is a read error.
async fn read_ceiling<R: LocationReader>(
    at: &At<'_, R>,
) -> Result<Option<Raw>, ProjectConfigError> {
    let name = DocumentKind::Ceiling.template();
    let path = under(at.location, name);
    let read_error = |error| ProjectConfigError::Read {
        document: name.to_owned(),
        kind: at.kind,
        path: path.clone(),
        error,
    };
    let repo_path = RepoPath(path.as_bytes().to_vec());
    let listing = at.reads.list(at.location, at.commit, &repo_path).await;
    let listing = listing.map_err(read_error)?;
    let present =
        listing
            .has_plain_file(&repo_path)
            .map_err(|entry| ProjectConfigError::NotPlainFile {
                document: name.to_owned(),
                kind: at.kind,
                path: path.clone(),
                entry,
            })?;
    if !present {
        return Ok(None);
    }
    let (path, bytes) = at.read(name).await?;
    let bytes = bytes.ok_or_else(|| read_error(RepoReadError::Unexpected))?;
    Ok(Some(Raw {
        value: parse_text(name, &bytes)?,
        source: at.source(name, &path, &bytes),
    }))
}

/// How a settings commit is read.
enum SettingsShape {
    /// From its documents: `settings.yaml`, read at `path` with `bytes`, and the mapping
    /// documents.
    Documents { path: String, bytes: Vec<u8> },
    /// Split from `config.yaml`.
    Transitional(Box<Transitional>),
}

/// How the settings commit of `at` is read, the one rule [`load_project_config`],
/// [`load_tracker_mapping`] and [`read_project_settings`] follow: from its
/// documents when it holds `settings.yaml`; split from `config.yaml` when it holds that file
/// alone, whatever `mappings/` holds, under the one-repository, one-tracker rule; and refused
/// with `settings.yaml` missing when it holds neither. The split takes the slug-to-role pairs
/// `apps`.
async fn settings_shape<R: LocationReader>(
    at: &At<'_, R>,
    project: &ProjectRecord,
    apps: Option<&[(String, AppRole)]>,
) -> Result<SettingsShape, ProjectConfigError> {
    let name = DocumentKind::Settings.template();
    let (path, bytes) = at.read(name).await?;
    if let Some(bytes) = bytes {
        return Ok(SettingsShape::Documents { path, bytes });
    }
    let (config_path, config_bytes) = at.read(CONFIG_FILE).await?;
    let Some(config_bytes) = config_bytes else {
        return Err(ProjectConfigError::Missing {
            document: name.to_owned(),
            kind: at.kind,
            path,
        });
    };
    Ok(SettingsShape::Transitional(Box::new(Transitional::new(
        at.kind,
        project,
        config_path,
        config_bytes,
        apps,
    )?)))
}

impl SettingsShape {
    /// `settings.yaml`, parsed.
    fn settings<R: LocationReader>(&self, at: &At<'_, R>) -> Result<Raw, ProjectConfigError> {
        let name = DocumentKind::Settings.template();
        match self {
            SettingsShape::Documents { path, bytes } => Ok(Raw {
                value: parse_document(name, bytes)?,
                source: at.source(name, path, bytes),
            }),
            SettingsShape::Transitional(split) => {
                Ok(split.derived(at, DocumentKind::Settings, name))
            }
        }
    }

    /// `trust.yaml`, parsed, or `None` when the documents hold none.
    async fn trust<R: LocationReader>(
        &self,
        at: &At<'_, R>,
    ) -> Result<Option<Raw>, ProjectConfigError> {
        let name = DocumentKind::Trust.template();
        match self {
            SettingsShape::Documents { .. } => at.optional(name).await,
            SettingsShape::Transitional(split) => {
                Ok(Some(split.derived(at, DocumentKind::Trust, name)))
            }
        }
    }

    /// The repository settings document of `key`, parsed, or `None` when the documents hold
    /// none; the unmapped slug when it is split from `config.yaml` with its actions unmapped.
    async fn repository_settings<R: LocationReader>(
        &self,
        at: &At<'_, R>,
        key: &RepoKey,
    ) -> Result<Result<Option<Raw>, UnmappedApp>, ProjectConfigError> {
        let name = repository_settings_name(key);
        match self {
            SettingsShape::Documents { .. } => Ok(Ok(at.optional(&name).await?)),
            SettingsShape::Transitional(split) => Ok(match &split.documents.actions {
                Ok(_) => Ok(split.derived_if(at, DocumentKind::RepositorySettings, &name)),
                Err(app) => Err(app.clone()),
            }),
        }
    }

    /// The App slug that leaves the actions of a split unmapped, if one does.
    fn unmapped(&self) -> Option<&UnmappedApp> {
        match self {
            SettingsShape::Transitional(split) => split.documents.actions.as_ref().err(),
            SettingsShape::Documents { .. } => None,
        }
    }

    /// The mapping `mapping`, parsed; `tracker` is the first tracker that names it, which a
    /// missing mapping names.
    async fn mapping<R: LocationReader>(
        &self,
        at: &At<'_, R>,
        tracker: &TrackerKey,
        mapping: &MappingName,
    ) -> Result<Raw, ProjectConfigError> {
        let name = mapping_name(mapping);
        let missing = |path: String| ProjectConfigError::MissingMapping {
            tracker: tracker.clone(),
            mapping: mapping.clone(),
            path,
        };
        match self {
            SettingsShape::Documents { .. } => {
                let (path, bytes) = at.read(&name).await?;
                let Some(bytes) = bytes else {
                    return Err(missing(path));
                };
                Ok(Raw {
                    value: parse_document(&name, &bytes)?,
                    source: at.source(&name, &path, &bytes),
                })
            }
            SettingsShape::Transitional(split) if mapping.as_str() == DEFAULT_MAPPING => {
                Ok(split.derived(at, DocumentKind::Mapping, &name))
            }
            SettingsShape::Transitional(_) => Err(missing(under(at.location, &name))),
        }
    }
}

/// The home check of `raw`, a document of kind `kind`.
fn check_document(raw: &Raw, kind: DocumentKind) -> Result<(), ProjectConfigError> {
    check_homes(&raw.value, kind).map_err(|error| home_error(&raw.source.name, error))
}

/// The section checks of `raw`, a tracker mapping whose homes are checked.
fn check_mapping_sections(raw: &Raw) -> Result<(), ProjectConfigError> {
    check_mapping(&raw.value, &Path::root(), roles()).map_err(|error| {
        ProjectConfigError::Document {
            document: raw.source.name.clone(),
            error,
        }
    })
}

/// The `components` mapping of a document, if it has one.
fn components(value: &Value) -> Option<&Map<String, Value>> {
    value.get("components").and_then(Value::as_object)
}

/// Merges `from` into `into`, mappings key by key; a key both hold that is not a mapping in both
/// is refused at its path, naming `document`.
fn merge(
    into: &mut Map<String, Value>,
    from: Map<String, Value>,
    path: &Path,
    document: &str,
) -> Result<(), ProjectConfigError> {
    for (key, value) in from {
        let at = path.key(&key);
        match (into.get_mut(&key), value) {
            (None, value) => {
                into.insert(key, value);
            }
            (Some(Value::Object(existing)), Value::Object(value)) => {
                merge(existing, value, &at, document)?;
            }
            (Some(_), _) => {
                return Err(ProjectConfigError::Document {
                    document: document.to_owned(),
                    error: Error::schema(&at, "is set in more than one document"),
                });
            }
        }
    }
    Ok(())
}

/// The keys of the error path `path`, without its sequence indices.
fn error_keys(path: &str) -> Vec<&str> {
    path.split('.')
        .map(|key| key.split('[').next().unwrap_or(key))
        .filter(|key| !key.is_empty())
        .collect()
}

/// The document an error at `path` of the assembled config belongs to: the home of the path or
/// of its nearest ancestor that has one, and otherwise the repository file when a home of it lies
/// below the path, else `settings.yaml`.
fn attribute(path: &str) -> DocumentKind {
    let keys = error_keys(path);
    for len in (1..=keys.len()).rev() {
        if let Lookup::Home(document) = home_of(&keys[..len]) {
            return document;
        }
    }
    if has_home_under(&keys, DocumentKind::Repository) {
        DocumentKind::Repository
    } else {
        DocumentKind::Settings
    }
}

/// The tracker whose issues `repository` is read with: the first whose kind and locator are the
/// repository's host and locator, compared in ASCII lower case, else the decision tracker.
fn tracker_of<'a>(project: &'a ProjectRecord, repository: &CodeRepository) -> Option<&'a Tracker> {
    project
        .trackers()
        .iter()
        .find(|tracker| {
            tracker.kind == repository.host
                && tracker.locator.eq_ignore_ascii_case(&repository.repository)
        })
        .or_else(|| {
            project
                .trackers()
                .iter()
                .find(|tracker| tracker.tracker_key == *project.decision_tracker())
        })
}

/// The view of one repository: `union`, its checked union, with `mapping`, the mapping of its
/// tracker, merged under `tracker` (a section-form `state` left out) and `tracker.kind` set to
/// the tracker's kind; `sources` are the documents it was built from.
fn build_view(
    mut union: Map<String, Value>,
    tracker: &Tracker,
    mapping: &Raw,
    sources: Vec<DocumentSource>,
) -> Result<RepoView, ProjectConfigError> {
    let document_error = |error| ProjectConfigError::Document {
        document: mapping.source.name.clone(),
        error,
    };
    let mut sections = match normalise(&mapping.value) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    if sections.get("state").is_some_and(is_section_form) {
        sections.remove("state");
    }
    sections.insert(
        "kind".to_owned(),
        Value::String(tracker.kind.name().to_owned()),
    );
    let mut wrapped = Map::new();
    wrapped.insert("tracker".to_owned(), Value::Object(sections));
    merge(&mut union, wrapped, &Path::root(), &mapping.source.name)?;
    let config =
        RepoConfig::from_value_with_roles(Value::Object(union), roles()).map_err(document_error)?;
    Ok(RepoView { config, sources })
}

/// `value` parsed as `T`, an error naming `document` at its root.
fn typed<T: DeserializeOwned>(value: &Value, document: &str) -> Result<T, ProjectConfigError> {
    serde_json::from_value(value.clone()).map_err(|error| ProjectConfigError::Document {
        document: document.to_owned(),
        error: Error::schema(&Path::root(), error.to_string()),
    })
}

/// The checked document of `raw`.
fn finish<T: DeserializeOwned>(raw: Raw) -> Result<Document<T>, ProjectConfigError> {
    let typed = typed(&normalise(&raw.value), &raw.source.name)?;
    Ok(Document {
        source: raw.source,
        value: raw.value,
        typed,
    })
}

/// The home checks of `definitions.yaml` and the repository files.
fn check_definitions_homes(
    definitions: &Raw,
    repositories: &[Raw],
) -> Result<(), ProjectConfigError> {
    check_document(definitions, DocumentKind::Definitions)?;
    for repository in repositories {
        check_document(repository, DocumentKind::Repository)?;
    }
    Ok(())
}

/// Each declared component name, with the name of the repository file that declares it.
type Declared<'a> = BTreeMap<String, &'a str>;

/// The component names the repository files declare, each with the name of the file that
/// declares it, and every declaration; a name two files declare is refused.
fn declared_components(
    repositories: &[Raw],
) -> Result<(Declared<'_>, Map<String, Value>), ProjectConfigError> {
    let mut declared: Declared<'_> = BTreeMap::new();
    let mut all_components = Map::new();
    for repository in repositories {
        for (name, value) in components(&repository.value).into_iter().flatten() {
            if let Some(first) = declared.get(name) {
                return Err(ProjectConfigError::DuplicateComponent {
                    name: name.clone(),
                    first: (*first).to_owned(),
                    second: repository.source.name.clone(),
                });
            }
            declared.insert(name.clone(), &repository.source.name);
            all_components.insert(name.clone(), value.clone());
        }
    }
    Ok((declared, all_components))
}

/// Refuses a component declaration of the repository files that is not a mapping.
fn check_declarations(repositories: &[Raw]) -> Result<(), ProjectConfigError> {
    for repository in repositories {
        let Some(value) = repository.value.get("components") else {
            continue;
        };
        let at = Path::root().key("components");
        let document_error = |error| ProjectConfigError::Document {
            document: repository.source.name.clone(),
            error,
        };
        for (name, entry) in mapping(value, &at).map_err(document_error)? {
            mapping(entry, &at.key(name)).map_err(document_error)?;
        }
    }
    Ok(())
}

/// The project actions, or the slug that leaves them unmapped.
type ActionsResult = Result<RoleActionTable, ProjectConfigError>;

/// Each repository's actions, or the slug that leaves them unmapped.
type RepositoryActionsResult = Result<Vec<(RepoKey, RoleActionTable)>, ProjectConfigError>;

/// The settings documents of one settings commit, read and parsed, before their checks.
struct SettingsRaw {
    shape: SettingsShape,
    settings: Raw,
    trust: Option<Raw>,
    repository_settings: Vec<(RepoKey, Option<Raw>)>,
    repository_unmapped: Option<UnmappedApp>,
    tracker_mappings: Vec<(TrackerKey, MappingName)>,
    mappings: Vec<(MappingName, Raw)>,
}

/// Reads the settings commit of `at` by [`settings_shape`]: `settings.yaml`, `trust.yaml`, each
/// repository's settings document and each mapping the trackers name, once each, splitting
/// `config.yaml` with the slug-to-role pairs `apps` when the commit holds that file alone.
async fn read_settings<R: LocationReader>(
    at: &At<'_, R>,
    project: &ProjectRecord,
    apps: Option<&[(String, AppRole)]>,
) -> Result<SettingsRaw, ProjectConfigError> {
    let shape = settings_shape(at, project, apps).await?;
    let settings = shape.settings(at)?;
    let trust = shape.trust(at).await?;
    let mut repository_settings = Vec::with_capacity(project.repositories().len());
    let mut repository_unmapped = None;
    for repository in project.repositories() {
        let raw = match shape.repository_settings(at, &repository.repo_key).await? {
            Ok(raw) => raw,
            Err(app) => {
                repository_unmapped = Some(app);
                None
            }
        };
        repository_settings.push((repository.repo_key.clone(), raw));
    }
    let mut tracker_mappings = Vec::with_capacity(project.trackers().len());
    let mut mappings: Vec<(MappingName, Raw)> = Vec::new();
    for tracker in project.trackers() {
        tracker_mappings.push((tracker.tracker_key.clone(), tracker.mapping.clone()));
        if mappings.iter().all(|(name, _)| *name != tracker.mapping) {
            let raw = shape
                .mapping(at, &tracker.tracker_key, &tracker.mapping)
                .await?;
            mappings.push((tracker.mapping.clone(), raw));
        }
    }
    Ok(SettingsRaw {
        shape,
        settings,
        trust,
        repository_settings,
        repository_unmapped,
        tracker_mappings,
        mappings,
    })
}

impl SettingsRaw {
    /// The home checks of `settings.yaml`, the mappings, `trust.yaml` and the repository
    /// settings documents.
    fn check_homes(&self) -> Result<(), ProjectConfigError> {
        check_document(&self.settings, DocumentKind::Settings)?;
        for (_, mapping) in &self.mappings {
            check_document(mapping, DocumentKind::Mapping)?;
        }
        if let Some(trust) = &self.trust {
            check_document(trust, DocumentKind::Trust)?;
        }
        for raw in self
            .repository_settings
            .iter()
            .filter_map(|(_, raw)| raw.as_ref())
        {
            check_document(raw, DocumentKind::RepositorySettings)?;
        }
        Ok(())
    }

    /// The checked intake trust of `trust.yaml`, the project actions and each repository's
    /// actions, the actions an [`ProjectConfigError::UnmappedApp`] when a split left them
    /// unmapped.
    fn trust_and_actions(
        &self,
    ) -> Result<(IntakeTrust, ActionsResult, RepositoryActionsResult), ProjectConfigError> {
        let intake_trust = match self.trust.as_ref().and_then(|raw| raw.value.get("ingest")) {
            Some(ingest) => {
                check_intake_trust(ingest, &Path::root().key("ingest")).map_err(|error| {
                    ProjectConfigError::Document {
                        document: DocumentKind::Trust.template().to_owned(),
                        error,
                    }
                })?
            }
            None => IntakeTrust::default(),
        };
        let actions = match self.shape.unmapped() {
            Some(app) => Err(unmapped(app)),
            None => Ok(actions_of(&self.settings, DocumentKind::Settings)?),
        };
        let repository_actions = match &self.repository_unmapped {
            Some(app) => Err(unmapped(app)),
            None => {
                let mut tables = Vec::with_capacity(self.repository_settings.len());
                for (key, raw) in &self.repository_settings {
                    let table = match raw {
                        Some(raw) => actions_of(raw, DocumentKind::RepositorySettings)?,
                        None => RoleActionTable::default(),
                    };
                    tables.push((key.clone(), table));
                }
                Ok(tables)
            }
        };
        Ok((intake_trust, actions, repository_actions))
    }

    /// The section checks of each mapping.
    fn check_mapping_sections(&self) -> Result<(), ProjectConfigError> {
        for (_, mapping) in &self.mappings {
            check_mapping_sections(mapping)?;
        }
        Ok(())
    }

    /// The typed settings half, `location` being the settings location: `settings.yaml`, the
    /// mappings, `trust.yaml` and the repository settings documents, in that order, with the
    /// intake trust and the actions [`SettingsRaw::trust_and_actions`] gave.
    fn finish(
        self,
        location: &Location,
        intake_trust: IntakeTrust,
        actions: ActionsResult,
        repository_actions: RepositoryActionsResult,
    ) -> Result<SettingsHalf, ProjectConfigError> {
        let trust_name = DocumentKind::Trust.template();
        Ok(SettingsHalf {
            settings: finish(self.settings)?,
            mappings: self
                .mappings
                .into_iter()
                .map(|(name, raw)| Ok((name, finish(raw)?)))
                .collect::<Result<_, ProjectConfigError>>()?,
            tracker_mappings: self.tracker_mappings,
            trust: OptionalDocument {
                name: trust_name.to_owned(),
                path: RepoPath(under(location, trust_name).into_bytes()),
                document: self.trust.map(finish).transpose()?,
            },
            intake_trust,
            actions,
            repository_settings: self
                .repository_settings
                .into_iter()
                .map(|(key, raw)| {
                    let name = repository_settings_name(&key);
                    let path = RepoPath(under(location, &name).into_bytes());
                    let document = raw.map(finish).transpose()?;
                    Ok((
                        key,
                        OptionalDocument {
                            name,
                            path,
                            document,
                        },
                    ))
                })
                .collect::<Result<_, ProjectConfigError>>()?,
            repository_actions,
        })
    }
}

/// Reads and checks a project's config: its documents at `pins` of its definitions and settings
/// locations, through `reads`. `apps` are the slug-to-role pairs a settings split from
/// `config.yaml` maps the App slugs of `tracker.actions` through.
///
/// In order, it:
///
/// 1. reads `definitions.yaml`, every repository file, `settings.yaml` and the mapping each tracker
///    names, each required and each mapping once, in the order the record's trackers first name
///    them, `ceiling.yaml`, `trust.yaml` and each repository's
///    `repository-settings/<repo-key>.yaml`, each optional, at its kind's pin under its location's
///    path, `ceiling.yaml` always from its own file and listed first, so that it is refused when it
///    is no plain file and absent only when nothing is there, then the single files and the stage
///    files, each optional; a kind whose project document is absent but whose location holds
///    `config.yaml` is split from it instead, every derived document recording `config.yaml`'s path
///    and sha256, which only a project with one repository and one tracker may do, and the settings
///    split yields the mapping `default` only, `trust.yaml`, and the actions mapped through `apps`;
///    with `apps`, a slug with no pair is refused, and without them actions that name a slug are
///    left unmapped, so that [`ProjectConfig::actions`] and [`ProjectConfig::repository_actions`]
///    fail naming it;
/// 2. parses each as YAML, a null document reading as an empty mapping, except in `ceiling.yaml`,
///    where it is refused;
/// 3. refuses any key homed in another document, naming its home, and any key with no home;
/// 4. checks the intake trust of `trust.yaml`, and each actions block, of `settings.yaml` and
///    of each repository settings document: an action in the wrong document is refused naming
///    its home, and `apps` lists App roles, only `merge` naming one, and only `keeper`;
/// 5. refuses a component name two repository files declare, and a component setting in
///    `settings.yaml` for a name no repository file declares;
/// 6. refuses a component declaration that is not a mapping;
/// 7. checks each repository's documents together as the repository config is checked:
///    `definitions.yaml`, its repository file and `settings.yaml` without its `actions`, with
///    every repository's components, as one disjoint union, each error naming the document its
///    key is homed in;
/// 8. checks each mapping's sections, and builds each repository's [`RepoView`]: its union from
///    step 7, with the mapping of its tracker merged under `tracker` (a section-form `state` left
///    out) and `tracker.kind` set to that tracker's kind, through the repository config's checks
///    again, an error naming the mapping; the repository's tracker is the first whose kind and
///    locator are the repository's host and locator, in ASCII lower case, else the decision
///    tracker;
/// 9. parses each document into its typed form.
pub async fn load_project_config<R: LocationReader>(
    reads: &R,
    project: &ProjectRecord,
    pins: &Pins,
    apps: Option<&[(String, AppRole)]>,
) -> Result<ProjectConfig, ProjectConfigError> {
    let definitions_at = At {
        reads,
        kind: LocationKind::Definitions,
        location: project.definitions(),
        commit: &pins.definitions,
    };
    let settings_at = At {
        reads,
        kind: LocationKind::Settings,
        location: project.settings(),
        commit: &pins.settings,
    };
    let (definitions, repositories) = read_definitions(&definitions_at, project).await?;
    let ceiling = read_ceiling(&definitions_at).await?;
    let settings = read_settings(&settings_at, project, apps).await?;
    let mut files = Vec::with_capacity(SINGLE_FILES.len() + STAGE_FILES.len());
    for name in SINGLE_FILES.into_iter().chain(STAGE_FILES) {
        let (path, bytes) = definitions_at.read(name).await?;
        files.push(SingleFile {
            name,
            path: RepoPath(path.as_bytes().to_vec()),
            entry: bytes.map(|bytes| FileEntry {
                source: definitions_at.source(name, &path, &bytes),
                bytes,
            }),
        });
    }

    check_definitions_homes(&definitions, &repositories)?;
    if let Some(ceiling) = &ceiling {
        check_document(ceiling, DocumentKind::Ceiling)?;
    }
    settings.check_homes()?;
    let (intake_trust, actions, repository_actions) = settings.trust_and_actions()?;

    let (declared, all_components) = declared_components(&repositories)?;
    let settings_raw = &settings.settings;
    let settings_components = components(&settings_raw.value).cloned().unwrap_or_default();
    if let Some(name) = settings_components
        .keys()
        .find(|name| !declared.contains_key(*name))
    {
        return Err(ProjectConfigError::UnknownComponent {
            document: settings_raw.source.name.clone(),
            name: name.clone(),
        });
    }
    check_declarations(&repositories)?;

    // Each repository's documents, checked together.
    let mut union_components = all_components;
    for (name, entry) in &settings_components {
        if let (Some(Value::Object(into)), Value::Object(from)) =
            (union_components.get_mut(name), entry)
        {
            merge(
                into,
                from.clone(),
                &Path::root().key("components").key(name),
                &settings_raw.source.name,
            )?;
        }
    }
    let mut unions = Vec::with_capacity(repositories.len());
    for repository in &repositories {
        let mut union = Map::new();
        for raw in [&definitions, repository, settings_raw] {
            let Value::Object(mut map) = normalise(&raw.value) else {
                continue;
            };
            map.remove("components");
            map.remove("actions");
            merge(&mut union, map, &Path::root(), &raw.source.name)?;
        }
        if repository.value.get("components").is_some() {
            union.insert(
                "components".to_owned(),
                Value::Object(union_components.clone()),
            );
        }
        if let Err(error) = RepoConfig::from_value_with_roles(Value::Object(union.clone()), roles())
        {
            let keys = error_keys(error.path());
            let document = match attribute(error.path()) {
                DocumentKind::Definitions => definitions.source.name.clone(),
                DocumentKind::Repository => match keys.as_slice() {
                    ["components", name, ..] => declared
                        .get(*name)
                        .map_or_else(|| repository.source.name.clone(), |name| (*name).to_owned()),
                    _ => repository.source.name.clone(),
                },
                DocumentKind::Settings
                | DocumentKind::Mapping
                | DocumentKind::Trust
                | DocumentKind::RepositorySettings
                | DocumentKind::Ceiling
                | DocumentKind::Installation => settings_raw.source.name.clone(),
            };
            return Err(ProjectConfigError::Document { document, error });
        }
        unions.push(union);
    }

    settings.check_mapping_sections()?;

    // Each repository's view, built once every check has passed.
    let mut views = Vec::with_capacity(repositories.len());
    for ((code, repository), union) in project.repositories().iter().zip(&repositories).zip(unions)
    {
        let Some(tracker) = tracker_of(project, code) else {
            continue;
        };
        let Some((_, mapping)) = settings
            .mappings
            .iter()
            .find(|(name, _)| *name == tracker.mapping)
        else {
            continue;
        };
        let sources = vec![
            definitions.source.clone(),
            repository.source.clone(),
            settings_raw.source.clone(),
            mapping.source.clone(),
        ];
        views.push((
            code.repo_key.clone(),
            build_view(union, tracker, mapping, sources)?,
        ));
    }

    let ceiling_name = DocumentKind::Ceiling.template();
    let repository_keys = project
        .repositories()
        .iter()
        .map(|repository| repository.repo_key.clone());
    Ok(ProjectConfig {
        definitions: finish(definitions)?,
        repositories: repository_keys
            .zip(repositories)
            .map(|(key, raw)| Ok((key, finish(raw)?)))
            .collect::<Result<_, ProjectConfigError>>()?,
        settings: settings.finish(
            project.settings(),
            intake_trust,
            actions,
            repository_actions,
        )?,
        ceiling: OptionalDocument {
            name: ceiling_name.to_owned(),
            path: RepoPath(under(project.definitions(), ceiling_name).into_bytes()),
            document: ceiling.map(finish).transpose()?,
        },
        files,
        views,
    })
}

/// Reads and checks a project's settings alone: its settings documents at the settings commit
/// `settings`, through `reads`, reading no path outside the settings location. `apps` are the
/// slug-to-role pairs a split from `config.yaml` maps the App slugs of `tracker.actions` through,
/// as for [`load_project_config`].
///
/// The commit is read by the rule [`load_project_config`] follows: `settings.yaml`, the mapping
/// each tracker names, `trust.yaml` and each repository's `repository-settings/<repo-key>.yaml`
/// from their own files when it holds `settings.yaml`, and split from `config.yaml` when it holds
/// that file alone. The documents go through the checks of the full load that need no
/// definitions: the home checks, the intake trust, the actions and the mapping sections, through
/// the same code, so that both refuse such a fault with the same error. It then checks
/// `pipeline.deadmission_grace_seconds` of `settings.yaml`, as the repository config does, an
/// error naming `settings.yaml`. The component and union checks, which need the definitions,
/// stay in [`load_project_config`], so a commit this read accepts may still be refused there.
pub async fn read_project_settings<R: LocationReader>(
    reads: &R,
    project: &ProjectRecord,
    settings: &RevId,
    apps: Option<&[(String, AppRole)]>,
) -> Result<ProjectSettings, ProjectConfigError> {
    let at = At {
        reads,
        kind: LocationKind::Settings,
        location: project.settings(),
        commit: settings,
    };
    let raw = read_settings(&at, project, apps).await?;
    raw.check_homes()?;
    let (intake_trust, actions, repository_actions) = raw.trust_and_actions()?;
    raw.check_mapping_sections()?;
    let key = "deadmission_grace_seconds";
    let pipeline = normalise(&raw.settings.value).get("pipeline").cloned();
    let value = pipeline.as_ref().and_then(|pipeline| pipeline.get(key));
    let deadmission_grace = check_deadmission_grace(value, &Path::root().key("pipeline").key(key))
        .map_err(|error| ProjectConfigError::Document {
            document: raw.settings.source.name.clone(),
            error,
        })?;
    Ok(ProjectSettings {
        settings: raw.finish(
            project.settings(),
            intake_trust,
            actions,
            repository_actions,
        )?,
        deadmission_grace,
    })
}

/// Reads and checks a project's component names alone: those its repository files declare at
/// the definitions commit `definitions`, through `reads`, reading no path outside the
/// definitions location, in ascending order.
///
/// The commit is read by the rule [`load_project_config`] follows: `definitions.yaml` and the
/// repository files when it holds `definitions.yaml`, and split from `config.yaml` when it holds
/// that file alone. Through the same code as there, the home checks of those documents are
/// applied, a name two repository files declare is refused, and so is a declaration that is not
/// a mapping.
pub async fn read_component_names<R: LocationReader>(
    reads: &R,
    project: &ProjectRecord,
    definitions: &RevId,
) -> Result<Vec<String>, ProjectConfigError> {
    let at = At {
        reads,
        kind: LocationKind::Definitions,
        location: project.definitions(),
        commit: definitions,
    };
    let (definitions, repositories) = read_definitions(&at, project).await?;
    check_definitions_homes(&definitions, &repositories)?;
    let (declared, _) = declared_components(&repositories)?;
    check_declarations(&repositories)?;
    Ok(declared.into_keys().collect())
}

/// The actions block of `raw`, a document of kind `document` whose homes are checked, trusting
/// no one when it has none.
fn actions_of(raw: &Raw, document: DocumentKind) -> Result<RoleActionTable, ProjectConfigError> {
    match raw.value.get("actions") {
        Some(actions) => check_role_actions(actions, document)
            .map_err(|error| home_error(&raw.source.name, error)),
        None => Ok(RoleActionTable::default()),
    }
}

/// Reads and checks the mapping the tracker keyed `tracker` names, at the settings commit
/// `settings`, through `reads`: the caller resolves a `ReadPoint` to that commit.
///
/// The settings commit is read by the rule [`load_project_config`] follows, so both give one
/// mapping at one commit: from `mappings/<mapping-name>.yaml` when the commit holds
/// `settings.yaml`, and split from `config.yaml` when it holds that file alone. The mapping goes
/// through the same checks as there. An unknown tracker is refused, and so is a tracker whose
/// mapping the commit does not hold, naming both.
pub async fn load_tracker_mapping<R: LocationReader>(
    reads: &R,
    project: &ProjectRecord,
    tracker: &TrackerKey,
    settings: &RevId,
) -> Result<Document<MappingDocument>, ProjectConfigError> {
    let entry = project
        .trackers()
        .iter()
        .find(|entry| entry.tracker_key == *tracker)
        .ok_or_else(|| ProjectConfigError::UnknownTracker {
            tracker: tracker.clone(),
        })?;
    let at = At {
        reads,
        kind: LocationKind::Settings,
        location: project.settings(),
        commit: settings,
    };
    let shape = settings_shape(&at, project, None).await?;
    let raw = shape
        .mapping(&at, &entry.tracker_key, &entry.mapping)
        .await?;
    check_document(&raw, DocumentKind::Mapping)?;
    check_mapping_sections(&raw)?;
    finish(raw)
}

/// The formatters of the document `name`, whose text is `bytes`: its `pipeline.gates.format`
/// alone, checked as the full load checks each entry, except that an entry's `gate` is not
/// matched against `pipeline.gates.run`. No key outside that subtree is read or checked. The
/// text is parsed as the loader parses a document: an empty document, one with no YAML in it,
/// is refused, and only a null document (`~` or `null`) reads as an empty mapping, so as no
/// formatters.
pub fn document_formatters(name: &str, bytes: &[u8]) -> Result<Vec<Formatter>, ProjectConfigError> {
    check_format_section(&parse_document(name, bytes)?).map_err(|error| {
        ProjectConfigError::Document {
            document: name.to_owned(),
            error,
        }
    })
}

/// The formatters of the repository keyed `repo_key`, read through `reads` at `commit` of the
/// project's definitions location from the one document that homes `pipeline.gates.format`, and
/// checked by [`document_formatters`]. The document is chosen by the rule
/// [`load_project_config`] follows: `repositories/<repo-key>.yaml`, required, when the commit
/// holds `definitions.yaml`; `config.yaml` as it stands, with no split and no
/// one-repository, one-tracker check, when it holds that file alone; and `definitions.yaml`
/// missing when it holds neither. The settings location is never read.
pub async fn load_formatters<R: LocationReader>(
    reads: &R,
    project: &ProjectRecord,
    commit: &RevId,
    repo_key: &RepoKey,
) -> Result<Vec<Formatter>, ProjectConfigError> {
    let at = At {
        reads,
        kind: LocationKind::Definitions,
        location: project.definitions(),
        commit,
    };
    match definitions_shape(&at).await? {
        DefinitionsShape::Documents { .. } => {
            let name = repository_name(repo_key);
            let (path, bytes) = at.read(&name).await?;
            let Some(bytes) = bytes else {
                return Err(ProjectConfigError::Missing {
                    document: name,
                    kind: at.kind,
                    path,
                });
            };
            document_formatters(&name, &bytes)
        }
        DefinitionsShape::Transitional { bytes, .. } => document_formatters(CONFIG_FILE, &bytes),
    }
}
