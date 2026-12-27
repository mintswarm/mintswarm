//! The project record, design #892 §4: what a project is made of. A project has an identity and
//! an owner, code repositories keyed by [`RepoKey`], trackers keyed by [`TrackerKey`], the
//! hosting App installations they use, a factory definitions location, a factory settings
//! location, a memory store, a decision tracker, its mode and its weight.
//!
//! A [`ProjectDraft`] is built only by [`ProjectDraft::new`], which checks every invariant of the
//! record but one: that the project names a settings location, which a project's setup file may
//! omit until setup proposes one (§4). A [`ProjectRecord`] is a draft with a settings location,
//! built only by [`ProjectRecord::new`] or [`ProjectDraft::into_record`], so every record held is
//! valid. Whether a location is in tree (§4.5) is derived by [`ProjectRecord::in_tree`] and never
//! stored. Installation ids are optional throughout, so a record that names none, such as the
//! dogfood stand-in (§5.7), is a valid record; that every repository is covered by an
//! installation is checked at the plane, not here.
//!
//! Beside the uniqueness checks, a source tracker names the tracking tracker it sends its work
//! to as its target, a tracking tracker names none, and two installations on one host and
//! account never hold the same [`AppRole`]. An installation's role is optional until it is made
//! required.

use std::collections::HashSet;
use std::fmt;

use crate::hosting::Host;
use crate::ids::{GitHubUserId, InstallationId, MappingName, ProjectId, RepoKey, TrackerKey};
use crate::names::named_enum;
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
    /// The part a hosting App plays for a project, by which settings name it (design #900 §5.3):
    /// the project record resolves a role to the App installed for it, so settings never name a
    /// deployment's App slug.
    pub enum AppRole {
        /// The App the factory's stage work is done as.
        Bee => "bee",
        /// The App that approves and merges.
        Keeper => "keeper",
        /// The App people sign in to the plane with.
        SignIn => "sign-in",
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
    /// The repository's setup, with its work branch and required CI checks.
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
    /// The name of the tracker mapping the tracker uses.
    pub mapping: MappingName,
    /// The tracking tracker a source tracker sends its work to; `None` on a tracking tracker.
    pub target: Option<TrackerKey>,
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
    /// The part the App plays for the project, when one is named; an installation without a
    /// role resolves no App role.
    pub role: Option<AppRole>,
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

/// The parts a [`ProjectDraft`] or a [`ProjectRecord`] is built from, unchecked.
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
    /// Where the factory settings are kept, when the project names it; a record needs one.
    pub settings: Option<Location>,
    /// Where the memories are kept.
    pub memories: MemoryStore,
    /// The tracker every Decision issue is filed on, one of `trackers` with the tracking role.
    pub decision_tracker: TrackerKey,
}

/// A project's parts, checked against every invariant of a [`ProjectRecord`] but the required
/// settings location. The fields are private, so every draft held is valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectDraft {
    id: ProjectId,
    name: String,
    owner: Option<Owner>,
    mode: ProjectMode,
    weight: i32,
    repositories: Vec<CodeRepository>,
    trackers: Vec<Tracker>,
    installations: Vec<Installation>,
    definitions: Location,
    settings: Option<Location>,
    memories: MemoryStore,
    decision_tracker: TrackerKey,
}

/// A project (§4): a [`ProjectDraft`] with its settings location. The fields are private, so
/// every record held is valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRecord {
    draft: ProjectDraft,
    settings: Location,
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
    /// A source tracker names no target.
    SourceWithoutTarget(TrackerKey),
    /// A tracking tracker names a target.
    TargetOnTracking {
        /// The tracking tracker.
        tracker: TrackerKey,
        /// The target it names.
        target: TrackerKey,
    },
    /// A source tracker's target is not one of the record's trackers.
    UnknownTarget {
        /// The source tracker.
        tracker: TrackerKey,
        /// The target it names.
        target: TrackerKey,
    },
    /// A source tracker's target is a source tracker.
    TargetIsSource {
        /// The source tracker.
        tracker: TrackerKey,
        /// The target it names.
        target: TrackerKey,
    },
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
    /// Two installations on this host and account, compared in ASCII lower case, hold this App
    /// role.
    DuplicateRoleInstallation {
        /// The host.
        host: Host,
        /// The account, as the second installation gives it.
        account: Login,
        /// The role.
        role: AppRole,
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
    /// The project names no settings location, which a record needs.
    SettingsLocationMissing,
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
            Self::SourceWithoutTarget(key) => write!(
                f,
                "the source tracker {key:?} names no target tracker",
                key = key.as_str()
            ),
            Self::TargetOnTracking { tracker, target } => write!(
                f,
                "the tracking tracker {tracker:?} names the target {target:?}, which only a source \
                 tracker names",
                tracker = tracker.as_str(),
                target = target.as_str()
            ),
            Self::UnknownTarget { tracker, target } => write!(
                f,
                "the target {target:?} of the source tracker {tracker:?} is not a tracker of the \
                 project",
                tracker = tracker.as_str(),
                target = target.as_str()
            ),
            Self::TargetIsSource { tracker, target } => write!(
                f,
                "the target {target:?} of the source tracker {tracker:?} is a source tracker",
                tracker = tracker.as_str(),
                target = target.as_str()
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
            Self::DuplicateRoleInstallation {
                host,
                account,
                role,
            } => write!(
                f,
                "two {host} installations on the account {account:?} hold the App role {role}",
                host = host.name(),
                account = account.0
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
            Self::SettingsLocationMissing => {
                f.write_str("the project names no settings location (`locations.settings`)")
            }
        }
    }
}

impl std::error::Error for ProjectRecordError {}

impl Location {
    /// Whether `path` names a directory of a repository: empty for its root, or `/`-separated
    /// segments none of which is empty, `.` or `..`.
    pub fn is_valid_path(path: &str) -> bool {
        path.is_empty()
            || path
                .split('/')
                .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
    }
}

/// A locator folded for comparison: hosts compare `owner/name` without regard to ASCII case.
fn folded(locator: &str) -> String {
    locator.to_ascii_lowercase()
}

impl ProjectDraft {
    /// The draft `parts` make, once every invariant of a record but the settings location holds.
    /// It is refused when two repositories share a repo key, two trackers share a tracker key,
    /// two repositories share a host and locator, two trackers share a kind and locator, there is
    /// no tracker, no tracker has the tracking role, the decision tracker is not a tracker or is a
    /// source tracker, a source tracker names no target, a tracking tracker names one, a target is
    /// not a tracker or is a source tracker, an installation id is named that is not among the
    /// installations for its host, two installations share a host and id, two installations on one
    /// host and account (compared in ASCII lower case) hold the same App role, the weight is not
    /// positive, a location's ref or the memory branch is not a valid branch name, or a location's
    /// path is not a relative path. These are checked in that order, the targets tracker by
    /// tracker, and the first that fails is the error. The settings location takes part in the
    /// installation, ref and path checks when the parts name one.
    ///
    /// A location's repository is not checked against the code repositories or the trackers: it
    /// may be any repository. Installations without a role are never compared by role.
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
        for tracker in &parts.trackers {
            check_target(tracker, &parts.trackers)?;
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
            .chain([(parts.definitions.host, &parts.definitions.installation_id)])
            .chain(
                parts
                    .settings
                    .iter()
                    .map(|settings| (settings.host, &settings.installation_id)),
            )
            .chain([(parts.memories.host, &parts.memories.installation_id)]);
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
        let mut roles = HashSet::new();
        for installation in &parts.installations {
            if let Some(role) = installation.role
                && !roles.insert((installation.host, folded(&installation.account.0), role))
            {
                return Err(ProjectRecordError::DuplicateRoleInstallation {
                    host: installation.host,
                    account: installation.account.clone(),
                    role,
                });
            }
        }
        if parts.weight <= 0 {
            return Err(ProjectRecordError::NonPositiveWeight(parts.weight));
        }
        let locations = || std::iter::once(&parts.definitions).chain(parts.settings.iter());
        for location in locations() {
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
        for location in locations() {
            if !Location::is_valid_path(&location.path) {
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

    /// The record this draft makes, once it names a settings location; refused with
    /// [`ProjectRecordError::SettingsLocationMissing`] when it names none.
    pub fn into_record(mut self) -> Result<ProjectRecord, ProjectRecordError> {
        let settings = self
            .settings
            .take()
            .ok_or(ProjectRecordError::SettingsLocationMissing)?;
        Ok(ProjectRecord {
            draft: self,
            settings,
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

    /// Where the factory settings are kept, when the project names it.
    pub fn settings(&self) -> Option<&Location> {
        self.settings.as_ref()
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

    /// The code repository `location` is in, whatever its ref: the one with its host and its
    /// locator compared in ASCII lower case, or `None` when it is in none of them.
    pub fn code_repository_of(&self, location: &Location) -> Option<&CodeRepository> {
        let locator = folded(&location.repository);
        self.repositories.iter().find(|repository| {
            repository.host == location.host && folded(&repository.repository) == locator
        })
    }

    /// Whether `location` is in tree (§4.5): its repository is one of the project's code
    /// repositories, by host and locator compared in ASCII lower case, and its ref is that
    /// repository's work branch.
    pub fn in_tree(&self, location: &Location) -> bool {
        self.code_repository_of(location)
            .is_some_and(|repository| repository.setup.work_branch == location.git_ref)
    }
}

/// Whether `tracker`'s target suits its role among `trackers`: a source tracker names a target
/// that is a tracking tracker of the project, and a tracking tracker names none.
fn check_target(tracker: &Tracker, trackers: &[Tracker]) -> Result<(), ProjectRecordError> {
    let key = || tracker.tracker_key.clone();
    match (tracker.role, &tracker.target) {
        (TrackerRole::Source, None) => Err(ProjectRecordError::SourceWithoutTarget(key())),
        (TrackerRole::Tracking, Some(target)) => Err(ProjectRecordError::TargetOnTracking {
            tracker: key(),
            target: target.clone(),
        }),
        (TrackerRole::Tracking, None) => Ok(()),
        (TrackerRole::Source, Some(target)) => {
            match trackers
                .iter()
                .find(|candidate| &candidate.tracker_key == target)
            {
                None => Err(ProjectRecordError::UnknownTarget {
                    tracker: key(),
                    target: target.clone(),
                }),
                Some(candidate) if candidate.role == TrackerRole::Source => {
                    Err(ProjectRecordError::TargetIsSource {
                        tracker: key(),
                        target: target.clone(),
                    })
                }
                Some(_) => Ok(()),
            }
        }
    }
}

impl ProjectRecord {
    /// The record `parts` make: the draft [`ProjectDraft::new`] checks, then
    /// [`ProjectDraft::into_record`], so every invariant the draft checks is checked in its order,
    /// and a record without a settings location is refused last with
    /// [`ProjectRecordError::SettingsLocationMissing`].
    pub fn new(parts: ProjectParts) -> Result<Self, ProjectRecordError> {
        ProjectDraft::new(parts)?.into_record()
    }

    /// The project's id.
    pub fn id(&self) -> &ProjectId {
        self.draft.id()
    }

    /// The project's display name.
    pub fn name(&self) -> &str {
        self.draft.name()
    }

    /// The principal that answers for the project, when one is named.
    pub fn owner(&self) -> Option<&Owner> {
        self.draft.owner()
    }

    /// How far the factory runs the project.
    pub fn mode(&self) -> ProjectMode {
        self.draft.mode()
    }

    /// The project's share of the work, positive.
    pub fn weight(&self) -> i32 {
        self.draft.weight()
    }

    /// The project's code repositories, in the order given.
    pub fn repositories(&self) -> &[CodeRepository] {
        self.draft.repositories()
    }

    /// The project's trackers, in the order given; at least one has the tracking role.
    pub fn trackers(&self) -> &[Tracker] {
        self.draft.trackers()
    }

    /// The installations the repositories, trackers and locations name.
    pub fn installations(&self) -> &[Installation] {
        self.draft.installations()
    }

    /// Where the factory definitions are kept.
    pub fn definitions(&self) -> &Location {
        self.draft.definitions()
    }

    /// Where the factory settings are kept.
    pub fn settings(&self) -> &Location {
        &self.settings
    }

    /// Where the memories are kept.
    pub fn memories(&self) -> &MemoryStore {
        self.draft.memories()
    }

    /// The tracker every Decision issue is filed on; always one of [`trackers`](Self::trackers),
    /// with the tracking role.
    pub fn decision_tracker(&self) -> &TrackerKey {
        self.draft.decision_tracker()
    }

    /// The work branch of the repository keyed `repo_key`, or `None` when the project has no
    /// such repository.
    pub fn work_branch(&self, repo_key: &RepoKey) -> Option<&BranchName> {
        self.draft.work_branch(repo_key)
    }

    /// The code repository `location` is in, whatever its ref: the one with its host and its
    /// locator compared in ASCII lower case, or `None` when it is in none of them.
    pub fn code_repository_of(&self, location: &Location) -> Option<&CodeRepository> {
        self.draft.code_repository_of(location)
    }

    /// Whether `location` is in tree (§4.5): its repository is one of the project's code
    /// repositories, by host and locator compared in ASCII lower case, and its ref is that
    /// repository's work branch.
    pub fn in_tree(&self, location: &Location) -> bool {
        self.draft.in_tree(location)
    }
}
