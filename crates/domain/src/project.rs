//! The project record, design #892 §4: what a project is made of. A project has an identity and
//! an owner, code repositories keyed by [`RepoKey`], trackers keyed by [`TrackerKey`], the
//! hosting App installations they use, a factory definitions location, a factory settings
//! location, a memory store, a decision tracker, its mode and its weight.
//!
//! A [`ProjectRecord`] is built only by [`ProjectRecord::new`], which checks the record's
//! invariants, so every record held is valid. Whether a location is in tree (§4.5) is derived by
//! [`ProjectRecord::in_tree`] and never stored. Installation ids are optional throughout, so a
//! record that names none, such as the dogfood stand-in (§5.7), is a valid record; that every
//! repository is covered by an installation is checked at the plane, not here.

use std::collections::HashSet;
use std::fmt;

use crate::hosting::Host;
use crate::ids::{GitHubUserId, InstallationId, ProjectId, RepoKey, TrackerKey};
use crate::job::named_enum;
use crate::setup::ProjectSetup;
use crate::tracker::Login;
use crate::vcs::BranchName;

named_enum! {
    /// The kind of principal that owns a project (§4.1).
    pub enum OwnerKind {
        /// A person, as the plane's sign-in knows them.
        Person => "person",
        /// An organisation, as the plane's sign-in knows it.
        Organisation => "organisation",
    }
}

named_enum! {
    /// How far the factory runs a project (§4.6, §11).
    pub enum ProjectMode {
        /// The factory watches the project and acts on nothing.
        Observed => "observed",
        /// The factory runs the project's work.
        Owned => "owned",
        /// The factory has handed the project back.
        Released => "released",
    }
}

named_enum! {
    /// What the factory does with a tracker (§4.3).
    pub enum TrackerRole {
        /// The factory tracks the project's work on it: it reads it and writes to it.
        Tracking => "tracking",
        /// The factory reads work from it and never writes to it.
        Source => "source",
    }
}

named_enum! {
    /// Where a memory store keeps its memories (§4.5).
    pub enum MemoryBackend {
        /// A branch of a hosted git repository, such as `mintswarm-memories`.
        GithubBranch => "github-branch",
    }
}

/// The principal that answers for a project (§4.1): a person or an organisation, by its GitHub
/// numeric id. It is not a hosting account of any repository or tracker, and it grants nothing
/// by itself until the Control API exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    /// A person or an organisation.
    pub kind: OwnerKind,
    /// Its GitHub numeric id.
    pub id: GitHubUserId,
}

/// One code repository of a project (§4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeRepository {
    /// The repository's key, unique in the project.
    pub repo_key: RepoKey,
    /// The hosting integration.
    pub host: Host,
    /// The repository's locator on the host, such as `owner/name`.
    pub repository: String,
    /// The installation the plane mints tokens from for this repository, when one is named.
    pub installation_id: Option<InstallationId>,
    /// The repository's setup, with its work branch.
    pub setup: ProjectSetup,
}

/// One tracker of a project (§4.3): where the project's issues live, independent of its code
/// repositories. On GitHub it is one repository's issues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracker {
    /// The tracker's key, unique in the project.
    pub tracker_key: TrackerKey,
    /// The tracker's kind, such as `github`.
    pub kind: Host,
    /// The tracker's locator, such as `owner/name` on GitHub.
    pub locator: String,
    /// The account that holds the tracker's field ids, when one is named.
    pub field_account: Option<Login>,
    /// The installation the plane mints tokens from for this tracker, when one is named.
    pub installation_id: Option<InstallationId>,
    /// Whether the factory tracks work on the tracker or only reads it.
    pub role: TrackerRole,
    /// The name of the mapping the tracker uses, opaque here.
    pub mapping: String,
}

/// A hosting App installation the project's repositories, trackers or locations use (§4.4). It
/// holds no key material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    /// The host the App is installed on.
    pub host: Host,
    /// The installation's id on that host.
    pub id: InstallationId,
    /// The account the App is installed on.
    pub account: Login,
}

/// Where a project keeps one kind of its content (§4.5): a repository, a ref and a path. The
/// repository need not be a code repository or a tracker of the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    /// The host of the repository.
    pub host: Host,
    /// The repository's locator on the host, such as `owner/name`.
    pub repository: String,
    /// The branch the content is read from and changed through.
    pub git_ref: BranchName,
    /// The directory of the content in the repository: empty for its root, otherwise a relative
    /// `/`-separated path such as `.mintswarm`.
    pub path: String,
    /// The installation the plane mints tokens from for this repository, when one is named.
    pub installation_id: Option<InstallationId>,
}

/// Where a project keeps its memories (§4.5): a backend, a repository and a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryStore {
    /// The backend, `github-branch` first.
    pub backend: MemoryBackend,
    /// The host of the repository.
    pub host: Host,
    /// The repository's locator on the host, such as `owner/name`.
    pub repository: String,
    /// The branch the memories are kept on, such as `mintswarm-memories`.
    pub branch: BranchName,
    /// The installation the plane mints tokens from for this repository, when one is named.
    pub installation_id: Option<InstallationId>,
}

/// The parts a [`ProjectRecord`] is built from, unchecked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectParts {
    /// The project's id, unique in the plane.
    pub id: ProjectId,
    /// The project's display name.
    pub name: String,
    /// The principal that answers for the project, when one is named.
    pub owner: Option<Owner>,
    /// How far the factory runs the project.
    pub mode: ProjectMode,
    /// The project's share of the work, positive.
    pub weight: i32,
    /// The project's code repositories.
    pub repositories: Vec<CodeRepository>,
    /// The project's trackers, at least one.
    pub trackers: Vec<Tracker>,
    /// The installations the repositories, trackers and locations name.
    pub installations: Vec<Installation>,
    /// Where the factory definitions are kept.
    pub definitions: Location,
    /// Where the factory settings are kept.
    pub settings: Location,
    /// Where the memories are kept.
    pub memories: MemoryStore,
    /// The tracker every Decision issue is filed on, one of `trackers` with the tracking role.
    pub decision_tracker: TrackerKey,
}

/// A project (§4): its parts, checked. The fields are private, so every record held is valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRecord {
    id: ProjectId,
    name: String,
    owner: Option<Owner>,
    mode: ProjectMode,
    weight: i32,
    repositories: Vec<CodeRepository>,
    trackers: Vec<Tracker>,
    installations: Vec<Installation>,
    definitions: Location,
    settings: Location,
    memories: MemoryStore,
    decision_tracker: TrackerKey,
}

/// Why a project record is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectRecordError {
    /// Two repositories share this repo key.
    DuplicateRepoKey(RepoKey),
    /// Two trackers share this tracker key.
    DuplicateTrackerKey(TrackerKey),
    /// Two repositories share this host and locator, compared in ASCII lower case.
    DuplicateRepository {
        /// The host.
        host: Host,
        /// The locator, as the second repository gives it.
        repository: String,
    },
    /// Two trackers share this kind and locator, compared in ASCII lower case.
    DuplicateTracker {
        /// The kind.
        kind: Host,
        /// The locator, as the second tracker gives it.
        locator: String,
    },
    /// The record has no tracker.
    NoTracker,
    /// The record has trackers, but none with the tracking role.
    NoTrackingTracker,
    /// The decision tracker is not one of the record's trackers.
    UnknownDecisionTracker(TrackerKey),
    /// The decision tracker is a source tracker, which is never written.
    SourceDecisionTracker(TrackerKey),
    /// An installation id is named that is not among the record's installations for its host.
    UnknownInstallation {
        /// The host.
        host: Host,
        /// The installation id.
        id: InstallationId,
    },
    /// Two installations share this host and id.
    DuplicateInstallation {
        /// The host.
        host: Host,
        /// The installation id.
        id: InstallationId,
    },
    /// The weight is not positive.
    NonPositiveWeight(i32),
    /// A location's ref is not a valid branch name.
    InvalidLocationRef(String),
    /// The memory store's branch is not a valid branch name.
    InvalidMemoryBranch(String),
    /// A location's path is neither empty nor a relative `/`-separated path with no empty, `.`
    /// or `..` segment.
    InvalidLocationPath(String),
}

impl fmt::Display for ProjectRecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateRepoKey(key) => {
                write!(
                    f,
                    "two repositories share the repo key {key:?}",
                    key = key.as_str()
                )
            }
            Self::DuplicateTrackerKey(key) => {
                write!(
                    f,
                    "two trackers share the tracker key {key:?}",
                    key = key.as_str()
                )
            }
            Self::DuplicateRepository { host, repository } => write!(
                f,
                "two repositories share the {host} repository {repository:?}",
                host = host.name()
            ),
            Self::DuplicateTracker { kind, locator } => write!(
                f,
                "two trackers share the {kind} locator {locator:?}",
                kind = kind.name()
            ),
            Self::NoTracker => f.write_str("the project has no tracker"),
            Self::NoTrackingTracker => {
                f.write_str("the project has no tracker with the tracking role")
            }
            Self::UnknownDecisionTracker(key) => write!(
                f,
                "the decision tracker {key:?} is not a tracker of the project",
                key = key.as_str()
            ),
            Self::SourceDecisionTracker(key) => write!(
                f,
                "the decision tracker {key:?} is a source tracker",
                key = key.as_str()
            ),
            Self::UnknownInstallation { host, id } => write!(
                f,
                "the {host} installation {id} is not among the project's installations",
                host = host.name(),
                id = id.0
            ),
            Self::DuplicateInstallation { host, id } => write!(
                f,
                "the {host} installation {id} is listed twice",
                host = host.name(),
                id = id.0
            ),
            Self::NonPositiveWeight(weight) => {
                write!(f, "the weight {weight} is not positive")
            }
            Self::InvalidLocationRef(name) => {
                write!(f, "the location ref {name:?} is not a valid branch name")
            }
            Self::InvalidMemoryBranch(name) => {
                write!(f, "the memory branch {name:?} is not a valid branch name")
            }
            Self::InvalidLocationPath(path) => {
                write!(f, "the location path {path:?} is not a relative path")
            }
        }
    }
}

impl std::error::Error for ProjectRecordError {}

/// Whether `path` names a directory of a repository: empty for its root, or `/`-separated
/// segments none of which is empty, `.` or `..`.
fn is_location_path(path: &str) -> bool {
    path.is_empty()
        || path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// A locator folded for comparison: hosts compare `owner/name` without regard to ASCII case.
fn folded(locator: &str) -> String {
    locator.to_ascii_lowercase()
}

impl ProjectRecord {
    /// The record `parts` make, once every invariant holds. It is refused when two repositories
    /// share a repo key, two trackers share a tracker key, two repositories share a host and
    /// locator, two trackers share a kind and locator, there is no tracker, no tracker has the
    /// tracking role, the decision tracker is not a tracker or is a source tracker, an installation
    /// id is named that is not among the installations for its host, two installations share a host
    /// and id, the weight is not positive, a location's ref or the memory branch is not a valid
    /// branch name, or a location's path is not a relative path. These are checked in that order,
    /// and the first that fails is the error.
    ///
    /// A location's repository is not checked against the code repositories or the trackers: it
    /// may be any repository.
    pub fn new(parts: ProjectParts) -> Result<Self, ProjectRecordError> {
        let mut repo_keys = HashSet::new();
        for repository in &parts.repositories {
            if !repo_keys.insert(&repository.repo_key) {
                return Err(ProjectRecordError::DuplicateRepoKey(
                    repository.repo_key.clone(),
                ));
            }
        }
        let mut tracker_keys = HashSet::new();
        for tracker in &parts.trackers {
            if !tracker_keys.insert(&tracker.tracker_key) {
                return Err(ProjectRecordError::DuplicateTrackerKey(
                    tracker.tracker_key.clone(),
                ));
            }
        }
        let mut repository_locators = HashSet::new();
        for repository in &parts.repositories {
            if !repository_locators.insert((repository.host, folded(&repository.repository))) {
                return Err(ProjectRecordError::DuplicateRepository {
                    host: repository.host,
                    repository: repository.repository.clone(),
                });
            }
        }
        let mut tracker_locators = HashSet::new();
        for tracker in &parts.trackers {
            if !tracker_locators.insert((tracker.kind, folded(&tracker.locator))) {
                return Err(ProjectRecordError::DuplicateTracker {
                    kind: tracker.kind,
                    locator: tracker.locator.clone(),
                });
            }
        }
        if parts.trackers.is_empty() {
            return Err(ProjectRecordError::NoTracker);
        }
        if parts
            .trackers
            .iter()
            .all(|tracker| tracker.role != TrackerRole::Tracking)
        {
            return Err(ProjectRecordError::NoTrackingTracker);
        }
        match parts
            .trackers
            .iter()
            .find(|tracker| tracker.tracker_key == parts.decision_tracker)
        {
            None => {
                return Err(ProjectRecordError::UnknownDecisionTracker(
                    parts.decision_tracker,
                ));
            }
            Some(tracker) if tracker.role == TrackerRole::Source => {
                return Err(ProjectRecordError::SourceDecisionTracker(
                    parts.decision_tracker,
                ));
            }
            Some(_) => {}
        }
        let known: HashSet<(Host, &InstallationId)> = parts
            .installations
            .iter()
            .map(|installation| (installation.host, &installation.id))
            .collect();
        let named = parts
            .repositories
            .iter()
            .map(|repository| (repository.host, &repository.installation_id))
            .chain(
                parts
                    .trackers
                    .iter()
                    .map(|tracker| (tracker.kind, &tracker.installation_id)),
            )
            .chain([
                (parts.definitions.host, &parts.definitions.installation_id),
                (parts.settings.host, &parts.settings.installation_id),
                (parts.memories.host, &parts.memories.installation_id),
            ]);
        for (host, id) in named {
            if let Some(id) = id
                && !known.contains(&(host, id))
            {
                return Err(ProjectRecordError::UnknownInstallation {
                    host,
                    id: id.clone(),
                });
            }
        }
        let mut installations = HashSet::new();
        for installation in &parts.installations {
            if !installations.insert((installation.host, &installation.id)) {
                return Err(ProjectRecordError::DuplicateInstallation {
                    host: installation.host,
                    id: installation.id.clone(),
                });
            }
        }
        if parts.weight <= 0 {
            return Err(ProjectRecordError::NonPositiveWeight(parts.weight));
        }
        for location in [&parts.definitions, &parts.settings] {
            if !BranchName::is_valid(&location.git_ref.0) {
                return Err(ProjectRecordError::InvalidLocationRef(
                    location.git_ref.0.clone(),
                ));
            }
        }
        if !BranchName::is_valid(&parts.memories.branch.0) {
            return Err(ProjectRecordError::InvalidMemoryBranch(
                parts.memories.branch.0.clone(),
            ));
        }
        for location in [&parts.definitions, &parts.settings] {
            if !is_location_path(&location.path) {
                return Err(ProjectRecordError::InvalidLocationPath(
                    location.path.clone(),
                ));
            }
        }
        Ok(Self {
            id: parts.id,
            name: parts.name,
            owner: parts.owner,
            mode: parts.mode,
            weight: parts.weight,
            repositories: parts.repositories,
            trackers: parts.trackers,
            installations: parts.installations,
            definitions: parts.definitions,
            settings: parts.settings,
            memories: parts.memories,
            decision_tracker: parts.decision_tracker,
        })
    }

    /// The project's id.
    pub fn id(&self) -> &ProjectId {
        &self.id
    }

    /// The project's display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The principal that answers for the project, when one is named.
    pub fn owner(&self) -> Option<&Owner> {
        self.owner.as_ref()
    }

    /// How far the factory runs the project.
    pub fn mode(&self) -> ProjectMode {
        self.mode
    }

    /// The project's share of the work, positive.
    pub fn weight(&self) -> i32 {
        self.weight
    }

    /// The project's code repositories, in the order given.
    pub fn repositories(&self) -> &[CodeRepository] {
        &self.repositories
    }

    /// The project's trackers, in the order given; at least one has the tracking role.
    pub fn trackers(&self) -> &[Tracker] {
        &self.trackers
    }

    /// The installations the repositories, trackers and locations name.
    pub fn installations(&self) -> &[Installation] {
        &self.installations
    }

    /// Where the factory definitions are kept.
    pub fn definitions(&self) -> &Location {
        &self.definitions
    }

    /// Where the factory settings are kept.
    pub fn settings(&self) -> &Location {
        &self.settings
    }

    /// Where the memories are kept.
    pub fn memories(&self) -> &MemoryStore {
        &self.memories
    }

    /// The tracker every Decision issue is filed on; always one of [`trackers`](Self::trackers),
    /// with the tracking role.
    pub fn decision_tracker(&self) -> &TrackerKey {
        &self.decision_tracker
    }

    /// The work branch of the repository keyed `repo_key`, or `None` when the project has no
    /// such repository.
    pub fn work_branch(&self, repo_key: &RepoKey) -> Option<&BranchName> {
        self.repositories
            .iter()
            .find(|repository| &repository.repo_key == repo_key)
            .map(|repository| &repository.setup.work_branch)
    }

    /// Whether `location` is in tree (§4.5): its repository is one of the project's code
    /// repositories, by host and locator compared in ASCII lower case, and its ref is that
    /// repository's work branch.
    pub fn in_tree(&self, location: &Location) -> bool {
        let locator = folded(&location.repository);
        self.repositories.iter().any(|repository| {
            repository.host == location.host
                && folded(&repository.repository) == locator
                && repository.setup.work_branch == location.git_ref
        })
    }
}
