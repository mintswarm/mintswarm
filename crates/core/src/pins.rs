//! Pins (design #892 §5.4): the commits every job of a work item reads at, taken by its entry
//! job `pin` before `prepare` runs, and the documents and files read at them.
//!
//! - **Pinning.** [`pin_item`] runs outside any lock. It takes the head of every code
//!   repository's work branch as that repository's base, then each location's commit: the base
//!   of its repository when the location is in tree, and the head of its ref otherwise. It
//!   reads the definitions and settings at both commits through
//!   [`load_project_config`], stage files included, over a [`PinHost`]. It then lists the
//!   definitions location at its commit, reads its pipeline documents ([`document_set`]) and
//!   compiles them against the pinned settings and the ceiling at the definitions commit
//!   ([`LoadContextFromConfig::from_config`]), so a `$setting` reference resolves at the settings
//!   commit and an agent that declares a capability beyond that ceiling fails the pin, and puts the program's canonical
//!   bytes into a [`BlobStore`] under their sha256, which [`ItemPins::program`] records; with no
//!   pipeline document there is no program. Of the location's other files it reads only those
//!   the program's manifest references, kind schemas included, so an unreferenced file is never
//!   read. Then it builds the permission policy from the stage files and the ceiling at the
//!   definitions commit and the grants at the settings commit, and stores its canonical bytes as a
//!   blob too, under the sha256 [`ItemPins::policy`] records. Every file the pin reads has a row
//!   and a blob, but for the grants, which are pinned only inside the policy: each document and
//!   file gives a [`ConfigRow`], the pipeline documents and the referenced files included, and
//!   every distinct blob goes into the store. An optional file absent at its commit gives a row
//!   with no sha256.
//! - **Storing.** [`PgPins::insert_with`] writes the pins, the bases and the rows in one locked
//!   transaction of the job queue, only when the work item has no pins yet, so the first writer
//!   wins and config pushed later changes nothing, and appends the `grant_dropped` events of the
//!   grants the policy leaves out in the same transaction. [`PgPins::repin`] replaces all of them
//!   together, the one way pins move. Both stamp `pinned_at` with the plane's clock.
//!   [`PgPins::clear`] removes all of them, so that the next `pin` job takes them afresh; a
//!   caller that clears adds that job in the same transaction. Every statement is in
//!   `pins/sql.rs`. `PgPins::get_in` reads them in a caller's locked transaction.
//! - **The definitions digest.** [`definitions_digest`] is the sha256 a pipeline run pins as the
//!   content of its definitions, computed from the rows alone, without commits, so equal content
//!   gives an equal digest and the stored rows give the digest of the rows written.
//!   [`rows_cover_program`] tells whether the rows hold every pipeline document and every file
//!   the program references, which pins taken before those files had rows do not.
//! - **Failures.** A [`PinError`] is classed with labels of our own ([`PinError::class`]). A
//!   rate limit, a transport error and a failing blob store are transient; every other error is
//!   permanent. Three permanent causes are refused ([`PinError::is_refused`]): pipeline
//!   definitions that do not compile, a pipeline document that is not YAML (both
//!   `pipeline_invalid`) and a definitions set with imports (`pipeline_imports`). The `pin`
//!   handler refuses its job on them, so it is never retried and stays, blocking `prepare`,
//!   until a person cancels or deletes it, with no automatic re-pin; it retries every other
//!   cause later, a policy that does not build (`policy_invalid`), a stage file that does not parse
//!   (`stage_invalid`) and what is no plain file among their sources (`not_plain_file`) included,
//!   so the item stays `queued`.
//!
//! [`github::GitHubPinHost`] is the GitHub host; `crate::testing::host` has a fake one.

pub mod github;
mod sql;
#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use deadpool_postgres::PoolError;
use mintswarm_config::{
    GrantsError, LoadContextFromConfig, LocationKind, LocationReader, Pins, ProjectConfig,
    ProjectConfigError, load_project_config, parse_yaml, project_policy, read_grants,
    refused_stage_files,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::{IssueNumber, ProjectId, RepoKey, RevId, WorkItemId};
use mintswarm_domain::permissions::{BuildError, CeilingFile, Effect, Policy, PolicyBuild};
use mintswarm_domain::pipeline::load::{
    CompiledProgram, DocumentSet, FileOrigin, LoadContext, LoadError, LoadInput, compile,
    document_set,
};
use mintswarm_domain::project::{AppRole, CodeRepository, Location, ProjectRecord};
use mintswarm_domain::vcs::{BranchName, Entry, Listing, RepoPath};
use tokio_postgres::Row;
use tokio_postgres::types::ToSql;

use crate::blob::{BlobStore, PutError};
use crate::job_log::{JobEvents, PgJobLog, PgJobLogError};
use crate::queue::{
    LimitedClient, LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure, Unanswered, tx_error,
};

/// A hosted repository: its host and its locator there, such as `owner/name`. It names no
/// installation: the host's token client resolves it from the repository.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostedRepo {
    /// The host.
    pub host: Host,
    /// The locator on the host, such as `owner/name`.
    pub repository: String,
}

impl HostedRepo {
    /// The repository of `location`.
    pub fn of_location(location: &Location) -> Self {
        Self {
            host: location.host,
            repository: location.repository.clone(),
        }
    }

    /// The code repository `repository`.
    pub fn of_repository(repository: &CodeRepository) -> Self {
        Self {
            host: repository.host,
            repository: repository.repository.clone(),
        }
    }
}

/// Reads of hosted repositories without a clone, any repository a project names.
pub trait PinHost: Send + Sync {
    /// The commit at the head of `branch` of `repo`.
    fn branch_head(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
    ) -> impl Future<Output = Result<RevId, RepoReadError>> + Send;

    /// The bytes of the file at `path` in commit `rev` of `repo`; `None` when there is none.
    fn read_file(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send;

    /// What is at `dir` in commit `rev` of `repo`, and every file and other entry below it, as
    /// [`Listing`] describes it, with paths from the repository's root; the whole commit for an
    /// empty `dir`. Symbolic links and submodules are listed with their kinds. A repository or a
    /// commit the host does not serve is an error, never an empty listing.
    fn list_files(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        dir: &str,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send;
}

/// A [`LocationReader`] over a [`PinHost`] that keeps the bytes of each read, by sha256, and what
/// it read as absent, for this reader only. A listing goes through [`PinHost::list_files`] and keeps nothing.
#[derive(Debug)]
pub struct HostedLocations<'a, H> {
    host: &'a H,
    read: Mutex<BTreeMap<String, Vec<u8>>>,
    /// The repository, the commit and the path of each read that found no file.
    absent: Mutex<Vec<(HostedRepo, RevId, RepoPath)>>,
}

impl<'a, H: PinHost> HostedLocations<'a, H> {
    /// A reader over `host` that has read nothing yet.
    pub fn new(host: &'a H) -> Self {
        Self {
            host,
            read: Mutex::new(BTreeMap::new()),
            absent: Mutex::new(Vec::new()),
        }
    }

    /// The first path that `listed`, a listing of `location` at `commit`, shows as a regular file
    /// and a read gave as absent. Such a file is not absent: the host contradicts itself.
    fn listed_but_absent(
        &self,
        location: &Location,
        commit: &RevId,
        listed: &Listing,
    ) -> Option<RepoPath> {
        let repo = HostedRepo::of_location(location);
        let absent = self.absent.lock().unwrap_or_else(PoisonError::into_inner);
        absent
            .iter()
            .filter(|(of, at, _)| *of == repo && at == commit)
            .map(|(_, _, path)| path)
            .find(|path| listed.has_plain_file(path) == Ok(true))
            .cloned()
    }

    /// The bytes read, by their sha256.
    pub fn into_read(self) -> BTreeMap<String, Vec<u8>> {
        self.read
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl<H: PinHost> LocationReader for HostedLocations<'_, H> {
    fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let repo = HostedRepo::of_location(location);
        async move {
            let bytes = self.host.read_file(&repo, commit, path).await?;
            match &bytes {
                Some(bytes) => {
                    self.read
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(sha256_hex(bytes), bytes.clone());
                }
                None => {
                    let read = (repo, commit.clone(), path.clone());
                    self.absent
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(read);
                }
            }
            Ok(bytes)
        }
    }

    async fn list(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Listing, RepoReadError> {
        let path = std::str::from_utf8(&path.0).map_err(|_| RepoReadError::InvalidPath)?;
        let repo = HostedRepo::of_location(location);
        self.host.list_files(&repo, commit, path).await
    }
}

/// One document or file read at a pinned commit: a row of `job_config`. Every file the pin reads
/// has at least one, and its bytes are a blob under the row's sha256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigRow {
    /// The kind of location it was read from.
    pub location: LocationKind,
    /// The document's name under its location, such as `settings.yaml`, `pipelines/agents/plan.md` or
    /// `pipelines/p.yaml`.
    pub document: String,
    /// The path read, from the repository's root: the document's own, or `config.yaml`'s when
    /// it was split from it.
    pub path: RepoPath,
    /// The commit read.
    pub commit: RevId,
    /// The sha256 of the bytes read, as lower-case hex; `None` for an optional file absent at
    /// the commit.
    pub sha256: Option<String>,
}

/// A work item's pins: the base of each code repository, the definitions and settings commits,
/// the documents and files read at them, ordered by location and then document name, and the
/// sha256s of the compiled program and of the permission policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemPins {
    /// The base commit of each code repository, by its key.
    pub bases: BTreeMap<RepoKey, RevId>,
    /// The definitions and settings commits.
    pub pins: Pins,
    /// The documents and files read, the pipeline documents and the files the program references
    /// included.
    pub rows: Vec<ConfigRow>,
    /// The sha256 of the compiled program's canonical bytes, which the blob store holds under
    /// it; `None` when the definitions hold no pipeline document.
    pub program: Option<String>,
    /// The sha256 of the permission policy's canonical bytes, which the blob store holds under it.
    /// Every pin builds one, so `None`, on pins stored before there was a policy, means that there
    /// is none, never that it is open.
    pub policy: Option<String>,
}

/// A grant that tolerated errors alone keep out of the pinned policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedGrant {
    /// The grant's path under the settings location, such as
    /// `permissions/plan/shell/<name>.yaml`.
    pub path: String,
    /// The agent its path names; `None` for a file directly in the permission tree.
    pub agent: Option<String>,
    /// Its effect; `None` when the file does not say.
    pub effect: Option<Effect>,
    /// Everything wrong with it.
    pub errors: Vec<BuildError>,
}

/// What [`pin_item`] gives: the pins to store, and what their policy leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    /// The pins.
    pub pins: ItemPins,
    /// The grants the policy does not hold, by path.
    pub dropped: Vec<DroppedGrant>,
}

/// Why pinning failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinError {
    /// A branch head could not be read: a code repository's work branch, or the ref of a
    /// location out of tree.
    Head {
        /// The location whose ref was read, `None` for a code repository's work branch.
        location: Option<LocationKind>,
        /// The repository read.
        repository: String,
        /// The branch read.
        branch: BranchName,
        /// Why it failed.
        error: RepoReadError,
    },
    /// The definitions or settings could not be read or are refused.
    Config(ProjectConfigError),
    /// A blob read could not be stored.
    Blob {
        /// Its sha256.
        sha256: String,
        /// True when the store refused it, false when the store failed.
        refused: bool,
        /// What went wrong.
        detail: String,
    },
    /// The work item's project is not one the plane serves.
    UnknownProject,
    /// The definitions location could not be listed, or a pipeline document of it read.
    Definitions {
        /// The path listed or read, from the repository's root.
        path: String,
        /// Why it failed.
        error: RepoReadError,
    },
    /// A pipeline document is not UTF-8 or not YAML.
    PipelineYaml {
        /// The document, relative to the definitions location.
        document: String,
        /// What is wrong, our own words or the parser's.
        detail: String,
    },
    /// The pipeline definitions do not compile: every error of the phase that stopped.
    Pipeline(Vec<LoadError>),
    /// Pipeline documents hold imports, which the pin does not fetch yet.
    Imports {
        /// The documents with a non-empty `imports` sequence, relative to the definitions
        /// location.
        documents: Vec<String>,
    },
    /// A file the program references has the name of a definitions document read from another
    /// file, one split from `config.yaml`, so it cannot have a row of its own.
    DocumentNameTaken {
        /// The name, relative to the definitions location.
        document: String,
        /// The referenced file's path, from the repository's root.
        path: String,
    },
    /// What is no regular file is in a stage file's place, or on the way to one, or what is
    /// neither a regular file nor a directory is in the permission tree, at it, or on the way to
    /// it. Skipping it could lose a limit.
    NotPlainFile {
        /// The kind of the location it is in: the definitions for a stage file, the settings for
        /// the permission tree.
        location: LocationKind,
        /// What is there, one or more, with paths from the repository's root.
        entries: Vec<Entry>,
    },
    /// The permission tree could not be listed, or a grant of it read.
    Grants {
        /// The path listed or read, from the repository's root.
        path: String,
        /// Why it failed.
        error: RepoReadError,
    },
    /// A stage file does not parse, so the capabilities of its agent are unknown.
    StageFile {
        /// The file, from the repository's root.
        path: String,
        /// What is wrong.
        detail: String,
    },
    /// The sources of the permission policy have errors that are not tolerated
    /// ([`BuildError::is_tolerated`]): all of those.
    Policy(Vec<BuildError>),
}

/// A read error's class.
pub(crate) fn read_class(error: &RepoReadError) -> &'static str {
    match error {
        RepoReadError::RateLimited { .. } => "read_rate_limited",
        RepoReadError::Inaccessible => "read_inaccessible",
        RepoReadError::InvalidBranch => "read_invalid_branch",
        RepoReadError::InvalidPath => "read_invalid_path",
        RepoReadError::InvalidRev => "read_invalid_rev",
        RepoReadError::TooLarge => "read_too_large",
        RepoReadError::NotText => "read_not_text",
        RepoReadError::Unexpected => "read_unexpected",
        RepoReadError::Transport(_) => "read_transport",
        RepoReadError::OutOfRepository => "read_out_of_repository",
    }
}

impl PinError {
    /// The read error behind it, when it is one.
    fn read_error(&self) -> Option<&RepoReadError> {
        match self {
            Self::Head { error, .. }
            | Self::Config(ProjectConfigError::Read { error, .. })
            | Self::Definitions { error, .. }
            | Self::Grants { error, .. } => Some(error),
            _ => None,
        }
    }

    /// The error's class, a label of our own: `read_<class>` for a failed read, such as
    /// `read_rate_limited`, `missing_document`, `invalid_config`, `blob_refused`, `blob_store`,
    /// `unknown_project`, `pipeline_invalid`, `pipeline_imports`, `document_name_taken`,
    /// `not_plain_file`, `stage_invalid` or `policy_invalid`.
    pub fn class(&self) -> &'static str {
        if let Some(error) = self.read_error() {
            return read_class(error);
        }
        match self {
            Self::Config(
                ProjectConfigError::Missing { .. } | ProjectConfigError::MissingMapping { .. },
            ) => "missing_document",
            Self::Config(_) => "invalid_config",
            Self::Blob { refused: true, .. } => "blob_refused",
            Self::Blob { refused: false, .. } => "blob_store",
            Self::UnknownProject => "unknown_project",
            Self::Pipeline(_) | Self::PipelineYaml { .. } => "pipeline_invalid",
            Self::Imports { .. } => "pipeline_imports",
            Self::DocumentNameTaken { .. } => "document_name_taken",
            Self::NotPlainFile { .. } => "not_plain_file",
            Self::StageFile { .. } => "stage_invalid",
            Self::Policy(_) => "policy_invalid",
            Self::Head { .. } | Self::Definitions { .. } | Self::Grants { .. } => "read_unexpected",
        }
    }

    /// Whether a retry may cure it: a rate limit, a transport error or a failing blob store.
    /// Every other error is permanent.
    pub fn is_transient(&self) -> bool {
        match self.read_error() {
            Some(RepoReadError::RateLimited { .. } | RepoReadError::Transport(_)) => true,
            Some(_) => false,
            None => matches!(self, Self::Blob { refused: false, .. }),
        }
    }

    /// Whether the pin job is refused rather than retried: pipeline definitions that do not
    /// compile or do not parse, and definitions with imports. A fix to the definitions does not
    /// re-pin the item; the refused job stays until a person cancels or deletes it.
    pub fn is_refused(&self) -> bool {
        matches!(
            self,
            Self::Pipeline(_) | Self::PipelineYaml { .. } | Self::Imports { .. }
        )
    }

    /// The wait the host asked for, for a rate limit that named one.
    pub fn retry_after(&self) -> Option<Duration> {
        self.read_error().and_then(RepoReadError::retry_after)
    }

    /// The kind of location the failure concerns, when it concerns one.
    pub fn location(&self) -> Option<LocationKind> {
        match self {
            Self::Head { location, .. } => *location,
            Self::Config(
                ProjectConfigError::Read { kind, .. }
                | ProjectConfigError::Missing { kind, .. }
                | ProjectConfigError::NotPlainFile { kind, .. },
            ) => Some(*kind),
            Self::Config(ProjectConfigError::MissingMapping { .. }) => Some(LocationKind::Settings),
            Self::Definitions { .. }
            | Self::PipelineYaml { .. }
            | Self::Pipeline(_)
            | Self::Imports { .. }
            | Self::StageFile { .. }
            | Self::DocumentNameTaken { .. } => Some(LocationKind::Definitions),
            Self::NotPlainFile { location, .. } => Some(*location),
            Self::Grants { .. } => Some(LocationKind::Settings),
            _ => None,
        }
    }

    /// The document the failure concerns, when it concerns one.
    pub fn document(&self) -> Option<&str> {
        match self {
            Self::Config(
                ProjectConfigError::Read { document, .. }
                | ProjectConfigError::Missing { document, .. }
                | ProjectConfigError::NotPlainFile { document, .. }
                | ProjectConfigError::Document { document, .. }
                | ProjectConfigError::Misplaced { document, .. }
                | ProjectConfigError::InRecord { document, .. }
                | ProjectConfigError::UnknownComponent { document, .. },
            )
            | Self::PipelineYaml { document, .. }
            | Self::DocumentNameTaken { document, .. } => Some(document),
            _ => None,
        }
    }

    /// The path the failure concerns, when it concerns one.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Config(
                ProjectConfigError::Read { path, .. }
                | ProjectConfigError::Missing { path, .. }
                | ProjectConfigError::NotPlainFile { path, .. }
                | ProjectConfigError::MissingMapping { path, .. },
            )
            | Self::Definitions { path, .. }
            | Self::Grants { path, .. }
            | Self::StageFile { path, .. }
            | Self::DocumentNameTaken { path, .. } => Some(path),
            _ => None,
        }
    }
}

impl fmt::Display for PinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Head {
                repository,
                branch,
                error,
                ..
            } => write!(
                f,
                "reading the head of {} in {repository} failed: {error}",
                branch.0
            ),
            Self::Config(error) => write!(f, "{error}"),
            Self::Blob {
                sha256,
                refused: true,
                detail,
            } => write!(f, "the blob {sha256} was refused: {detail}"),
            Self::Blob {
                sha256,
                refused: false,
                detail,
            } => write!(f, "storing the blob {sha256} failed: {detail}"),
            Self::UnknownProject => f.write_str("the work item's project is not served here"),
            Self::Definitions { path, error } => write!(f, "reading {path} failed: {error}"),
            Self::PipelineYaml { document, detail } => {
                write!(f, "the pipeline document {document} is not YAML: {detail}")
            }
            Self::Pipeline(errors) => {
                write!(
                    f,
                    "the pipeline definitions do not compile, with {} error(s)",
                    errors.len()
                )?;
                for error in errors {
                    write!(f, "; {error}")?;
                }
                Ok(())
            }
            Self::Imports { documents } => write!(
                f,
                "the pipeline documents {} hold imports, which are not fetched",
                documents.join(", ")
            ),
            Self::DocumentNameTaken { document, path } => write!(
                f,
                "{path} cannot be pinned: the definitions already have a document named \
                 {document}, read from another file"
            ),
            Self::NotPlainFile { location, entries } => {
                write!(f, "the {location} hold what is not a plain file")?;
                for entry in entries {
                    write!(f, "; {entry}")?;
                }
                Ok(())
            }
            Self::Grants { path, error } => write!(f, "reading {path} failed: {error}"),
            Self::StageFile { path, detail } => {
                write!(f, "the stage file {path} does not parse: {detail}")
            }
            Self::Policy(errors) => {
                let count = errors.len();
                write!(
                    f,
                    "the permission policy does not build, with {count} error(s)"
                )?;
                for error in errors {
                    write!(f, "; {error}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PinError {}

/// The commit of `location`, of kind `kind`: the base of its repository when it is in tree,
/// and the head of its ref otherwise.
async fn location_commit<H: PinHost>(
    host: &H,
    record: &ProjectRecord,
    bases: &BTreeMap<RepoKey, RevId>,
    kind: LocationKind,
    location: &Location,
) -> Result<RevId, PinError> {
    if record.in_tree(location) {
        let locator = location.repository.to_ascii_lowercase();
        let base = record
            .repositories()
            .iter()
            .find(|repository| {
                repository.host == location.host
                    && repository.repository.to_ascii_lowercase() == locator
                    && repository.setup.work_branch == location.git_ref
            })
            .and_then(|repository| bases.get(&repository.repo_key));
        if let Some(base) = base {
            return Ok(base.clone());
        }
    }
    host.branch_head(&HostedRepo::of_location(location), &location.git_ref)
        .await
        .map_err(|error| PinError::Head {
            location: Some(kind),
            repository: location.repository.clone(),
            branch: location.git_ref.clone(),
            error,
        })
}

/// One row per document of `config`, per optional document (`trust.yaml` and each repository
/// settings document at the settings location, and `ceiling.yaml` at the definitions location)
/// and per single or stage file, present or absent, in no set order. An absent one has no sha256,
/// at its location's pin. The files the compile reads are not among them; [`add_file_rows`] adds
/// theirs.
fn config_rows(config: &ProjectConfig, pins: &Pins) -> Vec<ConfigRow> {
    let mut sources = vec![config.definitions().source()];
    sources.extend(config.repositories().iter().map(|(_, doc)| doc.source()));
    sources.push(config.settings().source());
    sources.extend(config.mappings().iter().map(|(_, doc)| doc.source()));
    let ceiling = config.ceiling_document();
    let trust = config.trust_document();
    let mut optional = vec![
        (
            LocationKind::Definitions,
            &ceiling.name,
            &ceiling.path,
            ceiling.document.as_ref().map(|doc| doc.source()),
        ),
        (
            LocationKind::Settings,
            &trust.name,
            &trust.path,
            trust.document.as_ref().map(|doc| doc.source()),
        ),
    ];
    optional.extend(
        config
            .repository_settings_documents()
            .iter()
            .map(|(_, settings)| {
                (
                    LocationKind::Settings,
                    &settings.name,
                    &settings.path,
                    settings.document.as_ref().map(|doc| doc.source()),
                )
            }),
    );
    let mut absent = Vec::new();
    for (kind, name, path, source) in optional {
        match source {
            Some(source) => sources.push(source),
            None => absent.push(ConfigRow {
                location: kind,
                document: name.clone(),
                path: path.clone(),
                commit: match kind {
                    LocationKind::Definitions => pins.definitions.clone(),
                    LocationKind::Settings => pins.settings.clone(),
                },
                sha256: None,
            }),
        }
    }
    let mut rows: Vec<ConfigRow> = sources
        .into_iter()
        .map(|source| ConfigRow {
            location: source.kind,
            document: source.name.clone(),
            path: source.path.clone(),
            commit: source.commit.clone(),
            sha256: Some(source.sha256.clone()),
        })
        .collect();
    rows.extend(absent);
    rows.extend(config.files().iter().map(|file| match &file.entry {
        Some(entry) => ConfigRow {
            location: entry.source.kind,
            document: entry.source.name.clone(),
            path: entry.source.path.clone(),
            commit: entry.source.commit.clone(),
            sha256: Some(entry.source.sha256.clone()),
        },
        None => ConfigRow {
            location: LocationKind::Definitions,
            document: file.name.to_owned(),
            path: file.path.clone(),
            commit: pins.definitions.clone(),
            sha256: None,
        },
    }));
    rows
}

/// Adds to `rows`, the rows of [`config_rows`], one for each of `files`, read under the
/// definitions location `location`, by name. A file whose path a definitions row has already
/// gets no other, and one whose name a definitions row has under another path fails with
/// [`PinError::DocumentNameTaken`]. Settings rows are not compared: one can share a file's path
/// at another commit.
fn add_file_rows(
    rows: &mut Vec<ConfigRow>,
    files: &BTreeMap<String, Vec<u8>>,
    location: &Location,
    pins: &Pins,
) -> Result<(), PinError> {
    for (file, bytes) in files {
        let path = under(location, file);
        let repo_path = RepoPath(path.as_bytes().to_vec());
        let mut definitions = rows
            .iter()
            .filter(|row| row.location == LocationKind::Definitions);
        if definitions.clone().any(|row| row.path == repo_path) {
            continue;
        }
        if definitions.any(|row| row.document == *file) {
            return Err(PinError::DocumentNameTaken {
                document: file.clone(),
                path,
            });
        }
        rows.push(ConfigRow {
            location: LocationKind::Definitions,
            document: file.clone(),
            path: repo_path,
            commit: pins.definitions.clone(),
            sha256: Some(sha256_hex(bytes)),
        });
    }
    Ok(())
}

/// `name` under the directory of `location`, from the repository's root.
fn under(location: &Location, name: &str) -> String {
    if location.path.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{name}", location.path)
    }
}

/// The name under the directory of `location` of `path`, a path from the repository's root; `None`
/// for a path outside the directory, or one that is not UTF-8.
fn name_under<'a>(location: &Location, path: &'a RepoPath) -> Option<&'a str> {
    let text = std::str::from_utf8(&path.0).ok()?;
    if location.path.is_empty() {
        return Some(text);
    }
    text.strip_prefix(location.path.as_str())?.strip_prefix('/')
}

/// What the definitions location holds at `pins.definitions`.
async fn list_definitions<H: PinHost>(
    host: &H,
    location: &Location,
    pins: &Pins,
) -> Result<Listing, PinError> {
    let repo = HostedRepo::of_location(location);
    host.list_files(&repo, &pins.definitions, &location.path)
        .await
        .map_err(|error| PinError::Definitions {
            path: location.path.clone(),
            error,
        })
}

/// Whether the pipeline document `value` holds a non-empty `imports` sequence. Any other
/// `imports` value is left to the loader, which reports its form.
fn has_imports(value: &serde_json::Value) -> bool {
    value
        .get("imports")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|imports| !imports.is_empty())
}

/// The local `frontmatter.schema` references of the custom kinds of `documents`, which phase 2
/// compiles from their bytes, so they are read before the first compile.
fn schema_files(documents: &[(String, serde_json::Value)]) -> BTreeSet<String> {
    documents
        .iter()
        .filter_map(|(_, value)| value.get("artefacts")?.as_object())
        .flat_map(|kinds| kinds.values())
        .filter_map(|kind| kind.get("frontmatter")?.get("schema")?.as_str())
        .filter(|reference| !reference.starts_with('@'))
        .map(str::to_owned)
        .collect()
}

/// The sha256 every listed file has in the first compile, before any file it references is
/// read. The loader reads a listing's sha256 only for a referenced file, the manifest's.
const UNREAD: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// What [`compile_definitions`] gives.
struct CompiledDefinitions {
    /// The compiled program.
    program: CompiledProgram,
    /// The bytes of every file read for it, by name under the definitions location: the
    /// pipeline documents, the kind schemas and the files the manifest references.
    files: BTreeMap<String, Vec<u8>>,
}

/// The compiled program of the definitions of `record` at `pins.definitions`, against the
/// pinned settings and the ceiling at the definitions commit, both of `config`, with the bytes of every file read for it, or `None` when the
/// location holds no pipeline document. From `listed`, the listing of the location, it reads and
/// parses the document set ([`document_set`]) through `host`, and refuses a set with imports before
/// compiling. It compiles twice, with no packs: first against the listing with [`UNREAD`] for
/// every file it has not read, then, after reading the files the first program's manifest
/// serves from the project, against the listing with their sha256s. The kind schemas
/// ([`schema_files`]) are read before the first compile, since the loader compiles them from
/// their bytes. So the pin reads only the pipeline documents and the files the program
/// references, and the input holds the bytes of every file it read. The same bytes are
/// returned, so that the pin gives every one of those files a row and a blob.
async fn compile_definitions<H: PinHost>(
    host: &H,
    record: &ProjectRecord,
    pins: &Pins,
    config: &ProjectConfig,
    listed: &Listing,
) -> Result<Option<CompiledDefinitions>, PinError> {
    let location = record.definitions();
    let repo = HostedRepo::of_location(location);
    let mut listing = BTreeMap::new();
    for path in &listed.files {
        let name = name_under(location, path).ok_or_else(|| PinError::Definitions {
            path: String::from_utf8_lossy(&path.0).into_owned(),
            error: RepoReadError::InvalidPath,
        })?;
        listing.insert(name.to_owned(), UNREAD.to_owned());
    }
    let paths = document_set(&listing);
    if paths.is_empty() {
        return Ok(None);
    }
    let mut documents = Vec::with_capacity(paths.len());
    let mut contents: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for document in paths {
        let bytes = read_listed(host, &repo, pins, location, &document).await?;
        listing.insert(document.clone(), sha256_hex(&bytes));
        contents.insert(document.clone(), bytes.clone());
        let Ok(text) = String::from_utf8(bytes) else {
            return Err(PinError::PipelineYaml {
                document,
                detail: "its bytes are not UTF-8".to_owned(),
            });
        };
        let value = parse_yaml(&text).map_err(|error| PinError::PipelineYaml {
            document: document.clone(),
            detail: error.to_string(),
        })?;
        documents.push((document, value));
    }
    let imports: Vec<String> = documents
        .iter()
        .filter(|(_, value)| has_imports(value))
        .map(|(document, _)| document.clone())
        .collect();
    if !imports.is_empty() {
        return Err(PinError::Imports { documents: imports });
    }
    for file in schema_files(&documents) {
        if listing.get(&file).is_some_and(|sha256| sha256 == UNREAD) {
            let bytes = read_listed(host, &repo, pins, location, &file).await?;
            listing.insert(file.clone(), sha256_hex(&bytes));
            contents.insert(file, bytes);
        }
    }
    let context = LoadContext::from_config(config);
    let compile_with = |listing: &BTreeMap<String, String>,
                        contents: &BTreeMap<String, Vec<u8>>| {
        let input = LoadInput {
            project: DocumentSet {
                documents: documents.clone(),
                listing: listing.clone(),
                contents: contents.clone(),
            },
            packs: Vec::new(),
        };
        compile(input, &context).map_err(PinError::Pipeline)
    };
    let first = compile_with(&listing, &contents)?;
    let referenced: BTreeSet<String> = first
        .manifest
        .values()
        .filter(|file| {
            file.origin == FileOrigin::Project
                && listing
                    .get(&file.path)
                    .is_some_and(|sha256| sha256 == UNREAD)
        })
        .map(|file| file.path.clone())
        .collect();
    if referenced.is_empty() {
        return Ok(Some(CompiledDefinitions {
            program: first,
            files: contents,
        }));
    }
    for file in referenced {
        let bytes = read_listed(host, &repo, pins, location, &file).await?;
        listing.insert(file.clone(), sha256_hex(&bytes));
        contents.insert(file, bytes);
    }
    let program = compile_with(&listing, &contents)?;
    Ok(Some(CompiledDefinitions {
        program,
        files: contents,
    }))
}

/// The bytes of `file`, listed under `location` at `pins.definitions`; a listed file absent
/// when read is an unexpected read error.
async fn read_listed<H: PinHost>(
    host: &H,
    repo: &HostedRepo,
    pins: &Pins,
    location: &Location,
    file: &str,
) -> Result<Vec<u8>, PinError> {
    let path = under(location, file);
    let read = host
        .read_file(repo, &pins.definitions, &RepoPath(path.as_bytes().to_vec()))
        .await
        .map_err(|error| PinError::Definitions {
            path: path.clone(),
            error,
        })?;
    read.ok_or(PinError::Definitions {
        path,
        error: RepoReadError::Unexpected,
    })
}

/// The permission policy of `record`, with the grants it leaves out: from the stage files and the
/// ceiling of `config`, both at the definitions commit, and the grants at `pins.settings`, read
/// through `reads`. The ceiling's denies cite its row: the path and the sha256 it was read with.
async fn pinned_policy<R: LocationReader>(
    reads: &R,
    record: &ProjectRecord,
    pins: &Pins,
    config: &ProjectConfig,
) -> Result<(Policy, Vec<DroppedGrant>), PinError> {
    let grants = read_grants(reads, record.settings(), &pins.settings)
        .await
        .map_err(|error| match error {
            GrantsError::Read { path, error } => PinError::Grants { path, error },
            GrantsError::Refused(entries) => PinError::NotPlainFile {
                location: LocationKind::Settings,
                entries,
            },
        })?;
    let ceiling = config.ceiling_document().document.as_ref();
    let ceiling = ceiling.map(|document| CeilingFile {
        path: lossy(&document.source().path),
        blob: document.source().sha256.clone(),
        ceiling: document.typed().clone(),
    });
    let stage_file = |name: &str| {
        let file = config.file(name)?;
        let entry = file.entry.as_ref()?;
        Some((lossy(&file.path), entry.bytes.as_slice()))
    };
    let PolicyBuild {
        policy,
        errors,
        dropped,
    } = project_policy(stage_file, ceiling.as_ref(), &grants).map_err(|error| {
        PinError::StageFile {
            path: error.path,
            detail: error.error.to_string(),
        }
    })?;
    let (mut tolerated, fatal): (Vec<_>, Vec<_>) =
        errors.into_iter().partition(BuildError::is_tolerated);
    if !fatal.is_empty() {
        return Err(PinError::Policy(fatal));
    }
    let dropped = dropped
        .into_iter()
        .map(|path| {
            let errors: Vec<_> = tolerated
                .extract_if(.., |error| error.file == path)
                .collect();
            let first = errors.first();
            DroppedGrant {
                agent: first.and_then(|error| error.agent.clone()),
                effect: first.and_then(|error| error.effect),
                path,
                errors,
            }
        })
        .collect();
    Ok((policy, dropped))
}

/// `path` as text, with what is not UTF-8 replaced.
fn lossy(path: &RepoPath) -> String {
    String::from_utf8_lossy(&path.0).into_owned()
}

/// Puts `bytes` into `blobs` under `sha256`.
async fn put_blob<B: BlobStore>(blobs: &B, sha256: &str, bytes: &[u8]) -> Result<(), PinError> {
    blobs.put(sha256, bytes).await.map_err(|error| match error {
        PutError::Refused(refusal) => PinError::Blob {
            sha256: sha256.to_owned(),
            refused: true,
            detail: refusal.to_string(),
        },
        PutError::Store(error) => PinError::Blob {
            sha256: sha256.to_owned(),
            refused: false,
            detail: error.to_string(),
        },
    })
}

/// Pins the work item of project `record` through `host`, outside any lock, and puts every blob
/// it read into `blobs`. In order:
///
/// 1. the head of every code repository's work branch, its base;
/// 2. each location's commit: its repository's base when it is in tree
///    ([`ProjectRecord::in_tree`]), and the head of its ref otherwise;
/// 3. [`load_project_config`] at both commits, with the plane's App slug-to-role pairs `apps`:
///    the pin records the documents as read, the actions a `config.yaml` split names by slug
///    mapped to App roles through `apps`, and a slug no pair maps fails the pin;
/// 4. the listing of the definitions location, with nothing but a regular file, or nothing at all,
///    in each stage file's place ([`refused_stage_files`]); a file it shows that step 3 read as
///    absent is an unexpected read error, so that neither an agent nor a document is lost;
/// 5. the compiled program of the pipeline documents at the definitions commit, against the
///    pinned settings and the ceiling at the definitions commit, both read in step 3, or none when
///    there are none, with the bytes of every pipeline document and referenced file read for it; a
///    set that does not parse or compile, or that holds imports, fails here with nothing stored;
/// 6. the permission policy ([`project_policy`]), from the stage files and the ceiling of step 3
///    and the grants at the settings commit ([`read_grants`]); an error that is not tolerated fails
///    here with nothing stored, and a grant that tolerated ones drop is among
///    [`Pinned::dropped`];
/// 7. one row per document, per optional document, `ceiling.yaml` included, and per single or
///    stage file, with no sha256 for an absent one, and one per file of step 5 whose path has no
///    definitions row yet; a file whose name another definitions document has fails here with
///    nothing stored
///    ([`PinError::DocumentNameTaken`]). A grant gets no row and no blob: the policy is its one
///    pinned form;
/// 8. a [`BlobStore::put`] for every distinct sha256 of the rows, so for every file read but the
///    grants, and one for the canonical bytes of the program and of the policy, each under its
///    sha256.
pub async fn pin_item<H: PinHost, B: BlobStore>(
    host: &H,
    record: &ProjectRecord,
    apps: &[(String, AppRole)],
    blobs: &B,
) -> Result<Pinned, PinError> {
    let mut bases = BTreeMap::new();
    for repository in record.repositories() {
        let branch = &repository.setup.work_branch;
        let head = host
            .branch_head(&HostedRepo::of_repository(repository), branch)
            .await
            .map_err(|error| PinError::Head {
                location: None,
                repository: repository.repository.clone(),
                branch: branch.clone(),
                error,
            })?;
        bases.insert(repository.repo_key.clone(), head);
    }
    let pins = Pins {
        definitions: location_commit(
            host,
            record,
            &bases,
            LocationKind::Definitions,
            record.definitions(),
        )
        .await?,
        settings: location_commit(
            host,
            record,
            &bases,
            LocationKind::Settings,
            record.settings(),
        )
        .await?,
    };
    let reads = HostedLocations::new(host);
    let config = load_project_config(&reads, record, &pins, Some(apps))
        .await
        .map_err(PinError::Config)?;
    let listed = list_definitions(host, record.definitions(), &pins).await?;
    let entries = refused_stage_files(&listed, &record.definitions().path);
    if !entries.is_empty() {
        return Err(PinError::NotPlainFile {
            location: LocationKind::Definitions,
            entries,
        });
    }
    let absent = reads.listed_but_absent(record.definitions(), &pins.definitions, &listed);
    if let Some(path) = absent {
        return Err(PinError::Definitions {
            path: lossy(&path),
            error: RepoReadError::Unexpected,
        });
    }
    let compiled = compile_definitions(host, record, &pins, &config, &listed).await?;
    let (policy, dropped) = pinned_policy(&reads, record, &pins, &config).await?;
    let mut rows = config_rows(&config, &pins);
    let mut read = reads.into_read();
    let program = match compiled {
        Some(CompiledDefinitions { program, files }) => {
            add_file_rows(&mut rows, &files, record.definitions(), &pins)?;
            read.extend(files.into_values().map(|bytes| (sha256_hex(&bytes), bytes)));
            Some(program)
        }
        None => None,
    };
    rows.sort_by(|a, b| (a.location, &a.document).cmp(&(b.location, &b.document)));
    let mut stored = BTreeSet::new();
    for sha256 in rows.iter().filter_map(|row| row.sha256.as_deref()) {
        if !stored.insert(sha256) {
            continue;
        }
        let Some(bytes) = read.get(sha256) else {
            return Err(PinError::Blob {
                sha256: sha256.to_owned(),
                refused: true,
                detail: "no bytes were read for it".to_owned(),
            });
        };
        put_blob(blobs, sha256, bytes).await?;
    }
    let program = match program {
        Some(program) => {
            let sha256 = program.sha256();
            put_blob(blobs, &sha256, &program.canonical_bytes()).await?;
            Some(sha256)
        }
        None => None,
    };
    let policy_sha256 = policy.sha256();
    put_blob(blobs, &policy_sha256, &policy.canonical_bytes()).await?;
    Ok(Pinned {
        pins: ItemPins {
            bases,
            pins,
            rows,
            program,
            policy: Some(policy_sha256),
        },
        dropped,
    })
}

/// Why a [`PgPins`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgPinsError {
    /// No connection could be taken from the pool.
    #[error("no connection to the pins' database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the pins' database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The job queue's lock wait ran out; the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer a read or the locked transaction in time, and the connection
    /// is closed; a commit with no answer may have happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The locked transaction could not begin.
    #[error("the job queue failed")]
    Queue(#[source] PgJobQueueError),
    /// The events of a pin could not be appended to the job log.
    #[error("the pin's events cannot be appended to the job log")]
    JobLog(#[source] PgJobLogError),
    /// A value does not fit its column, or a stored one is not of its type.
    #[error("a pin value is out of range: {0}")]
    OutOfRange(String),
}

impl From<TxError> for PgPinsError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
            TxError::Unanswered(error) => Self::Unanswered(error),
            error @ TxError::LogId(_) => Self::OutOfRange(error.to_string()),
        }
    }
}

impl TxFailure for PgPinsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error)
            | Self::Lock(error)
            | Self::JobLog(PgJobLogError::Query(error)) => error.code().is_some(),
            Self::Pool(_)
            | Self::Queue(_)
            | Self::Unanswered(_)
            | Self::JobLog(PgJobLogError::Unanswered(_)) => false,
            Self::OutOfRange(_) | Self::JobLog(_) => true,
        }
    }
}

/// The stored name of a location kind.
fn location_name(kind: LocationKind) -> &'static str {
    match kind {
        LocationKind::Definitions => "definitions",
        LocationKind::Settings => "settings",
    }
}

/// The location kind of a stored name.
fn location_kind(name: &str) -> Result<LocationKind, PgPinsError> {
    match name {
        "definitions" => Ok(LocationKind::Definitions),
        "settings" => Ok(LocationKind::Settings),
        other => Err(PgPinsError::OutOfRange(format!("location {other:?}"))),
    }
}

/// The work item's stored id.
fn item_key(item: &WorkItemId) -> Result<i64, PgPinsError> {
    item.0
        .parse()
        .map_err(|_| PgPinsError::OutOfRange(format!("work item {:?}", item.0)))
}

/// Column `index` of `row`.
fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
) -> Result<T, PgPinsError> {
    row.try_get(index).map_err(PgPinsError::Postgres)
}

/// The bases and rows of `pins` as the columns the inserts bind.
struct Columns {
    repo_keys: Vec<String>,
    base_commits: Vec<String>,
    locations: Vec<String>,
    documents: Vec<String>,
    paths: Vec<String>,
    commits: Vec<String>,
    sha256s: Vec<Option<String>>,
}

impl Columns {
    fn of(pins: &ItemPins) -> Result<Self, PgPinsError> {
        let mut columns = Self {
            repo_keys: Vec::new(),
            base_commits: Vec::new(),
            locations: Vec::new(),
            documents: Vec::new(),
            paths: Vec::new(),
            commits: Vec::new(),
            sha256s: Vec::new(),
        };
        for (key, base) in &pins.bases {
            columns.repo_keys.push(key.as_str().to_owned());
            columns.base_commits.push(base.0.clone());
        }
        for row in &pins.rows {
            columns
                .locations
                .push(location_name(row.location).to_owned());
            columns.documents.push(row.document.clone());
            columns.paths.push(
                String::from_utf8(row.path.0.clone())
                    .map_err(|_| PgPinsError::OutOfRange(format!("path of {}", row.document)))?,
            );
            columns.commits.push(row.commit.0.clone());
            columns.sha256s.push(row.sha256.clone());
        }
        Ok(columns)
    }

    /// Stores the bases and rows of work item `key` in `tx`.
    async fn insert(&self, tx: &LockedTx, key: i64) -> Result<(), PgPinsError> {
        tx.execute(
            sql::INSERT_BASES,
            &[&key, &self.repo_keys, &self.base_commits],
        )
        .await?;
        let params: [&(dyn ToSql + Sync); 6] = [
            &key,
            &self.locations,
            &self.documents,
            &self.paths,
            &self.commits,
            &self.sha256s,
        ];
        tx.execute(sql::INSERT_ROWS, &params).await?;
        Ok(())
    }
}

/// The pins in Postgres, written under the job queue's lock. Every statement is in
/// `pins/sql.rs`.
#[derive(Clone, Debug)]
pub struct PgPins {
    queue: PgJobQueue,
}

impl PgPins {
    /// The pins in the database of `queue`, written in its locked transactions.
    pub fn new(queue: PgJobQueue) -> Self {
        Self { queue }
    }

    /// The project and tracker number of work item `item`, or `None` when it is gone.
    pub async fn project_of(
        &self,
        item: &WorkItemId,
    ) -> Result<Option<(ProjectId, IssueNumber)>, PgPinsError> {
        let key = item_key(item)?;
        let object = self.queue.pool().get().await.map_err(PgPinsError::Pool)?;
        let client = LimitedClient::new(object, self.queue.bounds().statement_limit());
        let statement = client
            .prepare_cached(sql::ITEM_PROJECT)
            .await
            .map_err(tx_error)?;
        let Some(row) = client
            .query_opt(&statement, &[&key])
            .await
            .map_err(tx_error)?
        else {
            return Ok(None);
        };
        let issue: i64 = get(&row, 1)?;
        let issue =
            u64::try_from(issue).map_err(|_| PgPinsError::OutOfRange(format!("issue {issue}")))?;
        Ok(Some((ProjectId(get(&row, 0)?), IssueNumber(issue))))
    }

    /// Writes `pins` for work item `item` as [`PgPins::insert_with`] does, with no events.
    pub async fn insert(&self, item: &WorkItemId, pins: &ItemPins) -> Result<bool, PgPinsError> {
        self.insert_with(item, pins, None).await
    }

    /// Writes `pins` for work item `item` in one locked transaction, only when the item exists
    /// and has no pins yet, and appends `events` to the job log only when it wrote them. Returns
    /// whether it wrote.
    ///
    /// The order is: the job queue's lock, the pins' row, the bases' rows, the `job_config` rows,
    /// then [`PgJobLog::append_plane_in`], whose lock of the log's head is the transaction's last,
    /// then the commit. So pins and events are stored together or not at all, and a second writer
    /// appends nothing.
    pub async fn insert_with(
        &self,
        item: &WorkItemId,
        pins: &ItemPins,
        events: Option<&JobEvents>,
    ) -> Result<bool, PgPinsError> {
        let key = item_key(item)?;
        let columns = Columns::of(pins)?;
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(PgPinsError::Queue)?;
        let result = async {
            let written = tx
                .query_opt(
                    sql::INSERT_PINS,
                    &[
                        &key,
                        &pins.pins.definitions.0,
                        &pins.pins.settings.0,
                        &pins.program,
                        &pins.policy,
                    ],
                )
                .await?;
            if written.is_none() {
                return Ok(false);
            }
            columns.insert(&tx, key).await?;
            if let Some(events) = events {
                PgJobLog::append_plane_in(tx.client(), events)
                    .await
                    .map_err(|error| match error {
                        PgJobLogError::Unanswered(error) => PgPinsError::Unanswered(error),
                        error => PgPinsError::JobLog(error),
                    })?;
            }
            Ok(true)
        }
        .await;
        tx.finish(result).await
    }

    /// Replaces every pin, base and row of work item `item` with `pins` in one locked
    /// transaction, when the item exists. Returns whether it wrote.
    pub async fn repin(&self, item: &WorkItemId, pins: &ItemPins) -> Result<bool, PgPinsError> {
        let key = item_key(item)?;
        let columns = Columns::of(pins)?;
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(PgPinsError::Queue)?;
        let result = async {
            let written = tx
                .query_opt(
                    sql::UPSERT_PINS,
                    &[
                        &key,
                        &pins.pins.definitions.0,
                        &pins.pins.settings.0,
                        &pins.program,
                        &pins.policy,
                    ],
                )
                .await?;
            if written.is_none() {
                return Ok(false);
            }
            tx.execute(sql::DELETE_BASES, &[&key]).await?;
            tx.execute(sql::DELETE_ROWS, &[&key]).await?;
            columns.insert(&tx, key).await?;
            Ok(true)
        }
        .await;
        tx.finish(result).await
    }

    /// Removes every pin, base and row of work item `item` in one locked transaction, so that
    /// the next `pin` job pins it again. Returns whether it had pins.
    pub async fn clear(&self, item: &WorkItemId) -> Result<bool, PgPinsError> {
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(PgPinsError::Queue)?;
        let result = Self::clear_in(&tx, item).await;
        tx.finish(result).await
    }

    /// [`PgPins::clear`] in the caller's `tx`, where the caller adds the next `pin` job too.
    pub(crate) async fn clear_in(tx: &LockedTx, item: &WorkItemId) -> Result<bool, PgPinsError> {
        let key = item_key(item)?;
        Ok(tx.query_opt(sql::CLEAR_PINS, &[&key]).await?.is_some())
    }

    /// The pinned bases of work item `item` by repository key, read in the caller's `tx`; empty
    /// when it has none.
    pub(crate) async fn bases_in(
        tx: &LockedTx,
        item: &WorkItemId,
    ) -> Result<BTreeMap<RepoKey, RevId>, PgPinsError> {
        let key = item_key(item)?;
        let mut bases = BTreeMap::new();
        for row in tx.query(sql::BASES, &[&key]).await? {
            let repo_key: String = get(&row, 0)?;
            let repo_key = RepoKey::new(repo_key)
                .map_err(|error| PgPinsError::OutOfRange(format!("repo key {:?}", error.key)))?;
            bases.insert(repo_key, RevId(get(&row, 1)?));
        }
        Ok(bases)
    }

    /// The pins of work item `item`, read in one [`Snapshot`](crate::queue::Snapshot) of the
    /// queue without the lock, or `None` when it has none. A read with no answer within the
    /// statement limit is [`PgPinsError::Unanswered`], and its connection is closed.
    pub async fn get(&self, item: &WorkItemId) -> Result<Option<ItemPins>, PgPinsError> {
        let key = item_key(item)?;
        let snapshot = self.queue.begin_snapshot().await?;
        let result = Self::read(snapshot.client(), key).await;
        snapshot.end(result).await
    }

    /// The pins of work item `item`, read in the caller's locked `tx` with the statements of
    /// [`PgPins::get`], or `None` when it has none: the engine writer's read at entry.
    pub(crate) async fn get_in(
        tx: &LockedTx,
        item: &WorkItemId,
    ) -> Result<Option<ItemPins>, PgPinsError> {
        let key = item_key(item)?;
        let Some(row) = tx.query_opt(sql::PINS, &[&key]).await? else {
            return Ok(None);
        };
        let bases = tx.query(sql::BASES, &[&key]).await?;
        let rows = tx.query(sql::ROWS, &[&key]).await?;
        decode(&row, &bases, &rows).map(Some)
    }

    /// The statements of [`PgPins::get`] on `client`, a snapshot's.
    async fn read(client: &LimitedClient, key: i64) -> Result<Option<ItemPins>, PgPinsError> {
        let query = async |text: &str| {
            let statement = client.prepare_cached(text).await.map_err(tx_error)?;
            client.query(&statement, &[&key]).await.map_err(tx_error)
        };
        let statement = client.prepare_cached(sql::PINS).await.map_err(tx_error)?;
        let Some(row) = client
            .query_opt(&statement, &[&key])
            .await
            .map_err(tx_error)?
        else {
            return Ok(None);
        };
        let bases = query(sql::BASES).await?;
        let rows = query(sql::ROWS).await?;
        decode(&row, &bases, &rows).map(Some)
    }
}

/// The pins of a work item from the rows of [`sql::PINS`], [`sql::BASES`] and [`sql::ROWS`].
fn decode(pins: &Row, bases: &[Row], rows: &[Row]) -> Result<ItemPins, PgPinsError> {
    let commits = Pins {
        definitions: RevId(get(pins, 0)?),
        settings: RevId(get(pins, 1)?),
    };
    let program: Option<String> = get(pins, 2)?;
    let policy: Option<String> = get(pins, 3)?;
    let mut by_key = BTreeMap::new();
    for row in bases {
        let repo_key: String = get(row, 0)?;
        let repo_key = RepoKey::new(repo_key)
            .map_err(|error| PgPinsError::OutOfRange(format!("repo key {:?}", error.key)))?;
        by_key.insert(repo_key, RevId(get(row, 1)?));
    }
    let mut read = Vec::with_capacity(rows.len());
    for row in rows {
        read.push(ConfigRow {
            location: location_kind(get(row, 0)?)?,
            document: get(row, 1)?,
            path: RepoPath(get::<String>(row, 2)?.into_bytes()),
            commit: RevId(get(row, 3)?),
            sha256: get(row, 4)?,
        });
    }
    Ok(ItemPins {
        bases: by_key,
        pins: commits,
        rows: read,
        program,
        policy,
    })
}

/// The first line of the input [`definitions_digest`] hashes, which names its encoding.
const DIGEST_VERSION: &[u8] = b"mintswarm definitions digest v1\n";

/// Whether `row` is one the definitions digest covers: every row of the definitions location,
/// present or absent, and the settings rows the program is compiled against, `settings.yaml`
/// and each repository settings document (`repository-settings/*.yaml`), which
/// [`LoadContextFromConfig::from_config`] reads. `trust.yaml` and the mappings are not.
fn in_digest(row: &ConfigRow) -> bool {
    match row.location {
        LocationKind::Definitions => true,
        LocationKind::Settings => {
            row.document == "settings.yaml"
                || (row.document.starts_with("repository-settings/")
                    && row.document.ends_with(".yaml"))
        }
    }
}

/// The definitions digest of a work item's pin rows `rows`: the lower-case hex sha256 that a
/// pipeline run pins as the content of its definitions (`pipeline_runs.definitions_digest`).
///
/// It covers every row of the definitions location, present or absent, and the settings rows the
/// program is compiled against, `settings.yaml` and each `repository-settings/*.yaml`, sorted
/// bytewise by stored location name and then by document, whatever the order of `rows`. The input
/// it hashes is the line `mintswarm definitions digest v1`, then for each row the location name
/// and the document, each as a big-endian `u32` length and its UTF-8 bytes, and then `0x00` for an
/// absent row or `0x01` followed by the 64 hex characters of its sha256. Commits and paths are
/// left out, so the same content at another commit gives the same digest, and the rows read back
/// from the store give the digest of the rows written.
pub fn definitions_digest(rows: &[ConfigRow]) -> String {
    let mut covered: Vec<(&str, &str, Option<&str>)> = rows
        .iter()
        .filter(|row| in_digest(row))
        .map(|row| {
            (
                location_name(row.location),
                row.document.as_str(),
                row.sha256.as_deref(),
            )
        })
        .collect();
    covered.sort_by(|a, b| (a.0.as_bytes(), a.1.as_bytes()).cmp(&(b.0.as_bytes(), b.1.as_bytes())));
    let mut input = DIGEST_VERSION.to_vec();
    for (location, document, sha256) in covered {
        for part in [location, document] {
            let length = u32::try_from(part.len()).unwrap_or(u32::MAX);
            input.extend_from_slice(&length.to_be_bytes());
            input.extend_from_slice(part.as_bytes());
        }
        match sha256 {
            None => input.push(0x00),
            Some(sha256) => {
                input.push(0x01);
                input.extend_from_slice(sha256.as_bytes());
            }
        }
    }
    sha256_hex(&input)
}

/// Whether the pin rows `rows` cover the compiled `program` the pins record, so that a
/// definitions digest over them misses none of its files.
///
/// Of the definitions rows with a sha256, the pipeline documents are those [`document_set`]
/// selects. With no program the rows cover it when they hold no pipeline document. With a
/// program they cover it when they hold one, and every file the program's manifest serves from
/// the project has a present definitions row whose document is its path and whose sha256 is its
/// own. Files served from a pack are not compared. Pins taken before every pipeline document had
/// a row hold a program but none of them, so they do not cover it.
pub fn rows_cover_program(rows: &[ConfigRow], program: Option<&CompiledProgram>) -> bool {
    let present: BTreeMap<String, String> = rows
        .iter()
        .filter(|row| row.location == LocationKind::Definitions)
        .filter_map(|row| Some((row.document.clone(), row.sha256.clone()?)))
        .collect();
    let documents = document_set(&present);
    let Some(program) = program else {
        return documents.is_empty();
    };
    !documents.is_empty()
        && program
            .manifest
            .values()
            .filter(|file| file.origin == FileOrigin::Project)
            .all(|file| present.get(&file.path) == Some(&file.sha256))
}
