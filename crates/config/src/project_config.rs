//! The project config loader, design #892 §5.1–§5.3: [`load_project_config`] reads a project's
//! documents from its definitions and settings locations at their pinned commits, through one
//! [`LocationReader`], and checks them together.
//!
//! The documents are `definitions.yaml`, one `repositories/<repo-key>.yaml` per code repository
//! and `settings.yaml`, `trackers/<tracker-key>.yaml` per tracker, all required, and the single
//! files `stages.md`, `tenets.yaml` and `glossary.yaml` at the definitions location, each
//! optional. Every key is checked against its home ([`HOMES`](crate::HOMES)), component names
//! must be unique across the repository files, and each repository's documents then go through
//! the repository config's checks together, as one disjoint union, never an overlay.
//!
//! Until mintswarm's own files move, a location whose project document is absent may hold today's
//! `config.yaml` instead. That kind's documents are then split from it through the home table
//! ([`split`]), which a project with one repository and one tracker only may do.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{RepoKey, RevId, TrackerKey};
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::role::roles;
use mintswarm_domain::vcs::RepoPath;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::documents::{
    DefinitionsDocument, RepositoryDocument, SettingsDocument, TrackerDocument,
};
use crate::homes::{
    CONFIG_FILE, DocumentKind, HomeError, LocationKind, Lookup, SINGLE_FILES, check_homes,
    has_home_under, home_of, normalise, split,
};
use crate::schema::{check_tracker, mapping};
use crate::{Error, Path, RepoConfig, parse_yaml};

/// Reads a file at a commit of a location, without a clone.
pub trait LocationReader: Send + Sync {
    /// The bytes of the file at `path`, a path from the repository's root, in commit `commit` of
    /// `location`'s repository; `None` when there is no file there.
    fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send;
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

/// One of the single files: present with its entry, or absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleFile {
    /// The file's name under the definitions location, such as `stages.md`.
    pub name: &'static str,
    /// The file, or `None` when the location has none at the pinned commit.
    pub entry: Option<FileEntry>,
}

/// A project's config, read and checked by [`load_project_config`].
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectConfig {
    definitions: Document<DefinitionsDocument>,
    repositories: Vec<(RepoKey, Document<RepositoryDocument>)>,
    settings: Document<SettingsDocument>,
    trackers: Vec<(TrackerKey, Document<TrackerDocument>)>,
    files: Vec<SingleFile>,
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

    /// `settings.yaml`.
    pub fn settings(&self) -> &Document<SettingsDocument> {
        &self.settings
    }

    /// The tracker files, one per tracker, in the record's order.
    pub fn trackers(&self) -> &[(TrackerKey, Document<TrackerDocument>)] {
        &self.trackers
    }

    /// The single files, each present or absent.
    pub fn files(&self) -> &[SingleFile] {
        &self.files
    }

    /// The single file named `name`, such as `stages.md`.
    pub fn file(&self, name: &str) -> Option<&SingleFile> {
        self.files.iter().find(|file| file.name == name)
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
    /// A document fails its checks.
    Document {
        /// The document.
        document: String,
        /// What is wrong, with its key path.
        error: Error,
    },
    /// A document holds a key homed in another document.
    Misplaced {
        /// The document the key was found in.
        document: String,
        /// That document's kind.
        found: DocumentKind,
        /// The key path.
        key: String,
        /// The document the key is homed in.
        home: DocumentKind,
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
            Self::Document { document, error } => write!(f, "{document}: {error}"),
            Self::Misplaced {
                document,
                key,
                home,
                ..
            } => write!(
                f,
                "{document}: {key} is a {noun}: its home is {home} at {location}",
                noun = home.location_kind().noun(),
                location = home.location_kind().location(),
            ),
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

/// The name of the tracker file of `key`.
fn tracker_name(key: &TrackerKey) -> String {
    format!("trackers/{key}.yaml")
}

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
    let document_error = |error| ProjectConfigError::Document {
        document: name.to_owned(),
        error,
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|_| document_error(Error::yaml(&Path::root(), "is not UTF-8 text")))?;
    match parse_yaml(text).map_err(document_error)? {
        Value::Null => Ok(Value::Object(Map::new())),
        value => Ok(value),
    }
}

/// The documents of one location kind: the project document and one per repository or tracker.
struct KindDocuments {
    project: Raw,
    scoped: Vec<Raw>,
}

/// Reads the documents of one location kind, from their own files or, when the project document
/// is absent and `config.yaml` is present, split from `config.yaml`.
async fn read_kind<R: LocationReader>(
    at: &At<'_, R>,
    project: &ProjectRecord,
) -> Result<KindDocuments, ProjectConfigError> {
    let (project_kind, scoped_kind, scoped_names): (DocumentKind, DocumentKind, Vec<String>) =
        match at.kind {
            LocationKind::Definitions => (
                DocumentKind::Definitions,
                DocumentKind::Repository,
                project
                    .repositories()
                    .iter()
                    .map(|repository| repository_name(&repository.repo_key))
                    .collect(),
            ),
            LocationKind::Settings => (
                DocumentKind::Settings,
                DocumentKind::Tracker,
                project
                    .trackers()
                    .iter()
                    .map(|tracker| tracker_name(&tracker.tracker_key))
                    .collect(),
            ),
        };
    let project_name = project_kind.template();
    let (project_path, project_bytes) = at.read(project_name).await?;
    if let Some(bytes) = project_bytes {
        let project_doc = Raw {
            value: parse_document(project_name, &bytes)?,
            source: at.source(project_name, &project_path, &bytes),
        };
        let mut scoped = Vec::with_capacity(scoped_names.len());
        for name in &scoped_names {
            scoped.push(at.required(name).await?);
        }
        return Ok(KindDocuments {
            project: project_doc,
            scoped,
        });
    }
    let (config_path, config_bytes) = at.read(CONFIG_FILE).await?;
    let Some(bytes) = config_bytes else {
        return Err(ProjectConfigError::Missing {
            document: project_name.to_owned(),
            kind: at.kind,
            path: project_path,
        });
    };
    if project.repositories().len() != 1 || project.trackers().len() != 1 {
        return Err(ProjectConfigError::TransitionalShape {
            kind: at.kind,
            repositories: project.repositories().len(),
            trackers: project.trackers().len(),
        });
    }
    let documents = split(&parse_document(CONFIG_FILE, &bytes)?).map_err(|error| match error {
        HomeError::Schema(error) => ProjectConfigError::Document {
            document: CONFIG_FILE.to_owned(),
            error,
        },
        HomeError::Misplaced { key, home, found } => ProjectConfigError::Misplaced {
            document: CONFIG_FILE.to_owned(),
            found,
            key,
            home,
        },
    })?;
    let derived = |kind: DocumentKind, name: &str| Raw {
        source: at.source(name, &config_path, &bytes),
        value: documents.document(kind).clone(),
    };
    Ok(KindDocuments {
        project: derived(project_kind, project_name),
        scoped: scoped_names
            .iter()
            .map(|name| derived(scoped_kind, name))
            .collect(),
    })
}

/// The home check of `raw`, a document of kind `kind`.
fn check_document(raw: &Raw, kind: DocumentKind) -> Result<(), ProjectConfigError> {
    check_homes(&raw.value, kind).map_err(|error| match error {
        HomeError::Misplaced { found, key, home } => ProjectConfigError::Misplaced {
            document: raw.source.name.clone(),
            found,
            key,
            home,
        },
        HomeError::Schema(error) => ProjectConfigError::Document {
            document: raw.source.name.clone(),
            error,
        },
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

/// Reads and checks a project's config: its documents at `pins` of its definitions and settings
/// locations, through `reads`.
///
/// In order, it:
///
/// 1. reads `definitions.yaml`, every repository file, `settings.yaml` and every tracker file,
///    each required, at its kind's pin under its location's path, and the single files, each
///    optional; a kind whose project document is absent but whose location holds `config.yaml`
///    is split from it instead, every derived document recording `config.yaml`'s path and
///    sha256, which only a project with one repository and one tracker may do;
/// 2. parses each as YAML, a null document reading as an empty mapping;
/// 3. refuses any key homed in another document, naming its home, and any key with no home;
/// 4. refuses a component name two repository files declare, and a component setting in
///    `settings.yaml` for a name no repository file declares;
/// 5. refuses a component declaration that is not a mapping;
/// 6. checks each repository's documents together as the repository config is checked:
///    `definitions.yaml`, its repository file and `settings.yaml`, with every repository's
///    components, as one disjoint union, each error naming the document its key is homed in;
/// 7. checks each tracker file's `tracker`;
/// 8. parses each document into its typed form.
pub async fn load_project_config<R: LocationReader>(
    reads: &R,
    project: &ProjectRecord,
    pins: &Pins,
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
    let definition_docs = read_kind(&definitions_at, project).await?;
    let setting_docs = read_kind(&settings_at, project).await?;
    let mut files = Vec::with_capacity(SINGLE_FILES.len());
    for name in SINGLE_FILES {
        let (path, bytes) = definitions_at.read(name).await?;
        files.push(SingleFile {
            name,
            entry: bytes.map(|bytes| FileEntry {
                source: definitions_at.source(name, &path, &bytes),
                bytes,
            }),
        });
    }

    let definitions = definition_docs.project;
    let repositories = definition_docs.scoped;
    let settings = setting_docs.project;
    let trackers = setting_docs.scoped;
    check_document(&definitions, DocumentKind::Definitions)?;
    for repository in &repositories {
        check_document(repository, DocumentKind::Repository)?;
    }
    check_document(&settings, DocumentKind::Settings)?;
    for tracker in &trackers {
        check_document(tracker, DocumentKind::Tracker)?;
    }

    // Component names, unique across the repository files.
    let mut declared: BTreeMap<String, &str> = BTreeMap::new();
    let mut all_components = Map::new();
    for repository in &repositories {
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
    let settings_components = components(&settings.value).cloned().unwrap_or_default();
    if let Some(name) = settings_components
        .keys()
        .find(|name| !declared.contains_key(*name))
    {
        return Err(ProjectConfigError::UnknownComponent {
            document: settings.source.name.clone(),
            name: name.clone(),
        });
    }

    // A declaration that is not a mapping is refused before any union.
    for repository in &repositories {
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
                &settings.source.name,
            )?;
        }
    }
    for repository in &repositories {
        let mut union = Map::new();
        for raw in [&definitions, repository, &settings] {
            let Value::Object(mut map) = normalise(&raw.value) else {
                continue;
            };
            map.remove("components");
            merge(&mut union, map, &Path::root(), &raw.source.name)?;
        }
        if repository.value.get("components").is_some() {
            union.insert(
                "components".to_owned(),
                Value::Object(union_components.clone()),
            );
        }
        if let Err(error) = RepoConfig::from_value_with_roles(Value::Object(union), roles()) {
            let keys = error_keys(error.path());
            let document = match attribute(error.path()) {
                DocumentKind::Definitions => definitions.source.name.clone(),
                DocumentKind::Repository => match keys.as_slice() {
                    ["components", name, ..] => declared
                        .get(*name)
                        .map_or_else(|| repository.source.name.clone(), |name| (*name).to_owned()),
                    _ => repository.source.name.clone(),
                },
                DocumentKind::Settings | DocumentKind::Tracker => settings.source.name.clone(),
            };
            return Err(ProjectConfigError::Document { document, error });
        }
    }

    for tracker in &trackers {
        if let Some(value) = normalise(&tracker.value).get("tracker") {
            check_tracker(value, &Path::root().key("tracker"), roles()).map_err(|error| {
                ProjectConfigError::Document {
                    document: tracker.source.name.clone(),
                    error,
                }
            })?;
        }
    }

    let repository_keys = project
        .repositories()
        .iter()
        .map(|repository| repository.repo_key.clone());
    let tracker_keys = project
        .trackers()
        .iter()
        .map(|tracker| tracker.tracker_key.clone());
    Ok(ProjectConfig {
        definitions: finish(definitions)?,
        repositories: repository_keys
            .zip(repositories)
            .map(|(key, raw)| Ok((key, finish(raw)?)))
            .collect::<Result<_, ProjectConfigError>>()?,
        settings: finish(settings)?,
        trackers: tracker_keys
            .zip(trackers)
            .map(|(key, raw)| Ok((key, finish(raw)?)))
            .collect::<Result<_, ProjectConfigError>>()?,
        files,
    })
}
