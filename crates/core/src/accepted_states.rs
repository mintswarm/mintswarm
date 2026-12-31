//! Accepted ownership states (design #634 §10.1 and §14): the accepted commit of a project's
//! default branch and of its settings location, the recompute that moves them forward under the
//! ownership policy, and the config owners at them.
//!
//! - **Rows.** `accepted_states` holds one row per project and branch, through
//!   [`auth_store::accepted`](crate::auth_store::accepted). A project without a default row is
//!   never recomputed into one: only onboarding or accept owners records its first state. A
//!   settings location on the default branch, in the project's default repository and on its
//!   default branch's name, has no row of its own, and the default row serves it.
//! - **Source.** [`StoredAcceptedStates`] is the plane's
//!   [`AcceptedStateSource`]: the default row's commit, and the settings row's, or the default
//!   row's for a settings location on the default branch.
//! - **Recompute.** [`recompute`] reads both rows, computes their next state with [`compute`]
//!   over the [`OwnershipReads`] of the project's repositories, and writes what changed in one
//!   transaction under the project's advisory lock, after re-reading the rows: if another
//!   instance changed them since, it computes again, at most [`RECOMPUTE_ATTEMPTS`] times. The
//!   policy is `installation.ownership`'s when it is set, and otherwise the one a row recorded.
//!   Under `github` a branch's head is accepted. Under `reviewed` the first-parent commits since
//!   the accepted commit are folded one at a time with the ownership rule's `advance`, with the
//!   config owners under the state before each commit, read again only after a counted
//!   CODEOWNERS change; a stored commit the head no longer descends from is a rewrite, kept with
//!   drift naming the head, and a row with drift does not move.
//! - **Settings base.** A separate settings branch with no row yet gets one once the default row
//!   exists, copying its origin. Under `reviewed` its first walk starts at its base: the fork
//!   point with the default branch's accepted commit in the same repository, or for a branch
//!   with no shared history, an orphan or a location in another repository, its root commit
//!   when that root holds the empty tree; every commit after the base needs an owner's sign-off.
//!   A separate settings location's commit is judged, in its first walk and after, by the
//!   owners that its CODEOWNERS rule for the `installation.yaml` path names under the state
//!   before it, read again after each counted CODEOWNERS change, and, while that rule names no
//!   owner with write access, by the default branch's config owners at its accepted commit.
//!   A first commit that does not count gives no row, and a branch with no commit after its base
//!   is accepted at the base. A missing branch has no row.
//! - **Unavailable.** Any ownership read that fails, a default branch without a head, a refused
//!   compare of a known commit, and more than [`MAX_RANGE_COMMITS`] commits to walk make the
//!   recompute change no row and report [`Unavailable`].
//! - **Triggers.** [`pushes`] wakes a project's [`accepted_loop`] on a push to its default branch
//!   or its settings ref, and the loop recomputes once at its start and on each wake.
//! - **Config owners.** [`config_owners`] lists the individual logins with write access that the
//!   CODEOWNERS rule names, at the accepted state, for `.mintswarm/config.yaml` on the default
//!   branch and for the `installation.yaml` path at the settings location.
//! - **Branch rules.** [`branch_rules`] reads whether a branch requires Code Owners review and
//!   dismisses stale approvals from its ruleset rules through [`BranchRulesReads`], or takes the
//!   rules the operator stated where they cannot be read, as `setup ownership` shows them.
//! - **Pending change.** [`pending_diff`] renders what lies past a branch's accepted commit at
//!   its head as a unified line diff of the files at
//!   [`CODEOWNERS_PATHS`](mintswarm_domain::hosting::CODEOWNERS_PATHS) on the default branch, and
//!   of those and the files under the settings location's path on a separate settings branch,
//!   read at both commits through [`FileReads`]. It reads at most [`MAX_DIFF_FILES`] paths and
//!   stops once the text passes 64 KiB, naming every path left unread, and a listing too large to
//!   read, so one call's reads stay bounded.

mod keeper;
mod pending;
mod pushes;
mod recompute;
mod rules;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use deadpool_postgres::Pool;
use mintswarm_config::installation_path;
use mintswarm_domain::auth::{AcceptedBranch, AcceptedState, MergedChange};
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CommitRange, RangeCommit};

pub use keeper::KeeperOwnershipReads;
pub use pending::{MAX_DIFF_FILES, MAX_DIFF_LINES, line_diff, pending_diff};
pub use pushes::{AcceptedMarks, AcceptedReport, accepted_loop, pushes};
pub use recompute::{
    MAX_RANGE_COMMITS, RECOMPUTE_ATTEMPTS, RecomputeError, Recomputed, Rows, compute, recompute,
};
pub use rules::{
    BranchRules, BranchRulesReads, PlacementRules, RuleFacts, branch_rules, fold_rules,
};

use crate::auth_store::accepted;
use crate::availability::ownership::{AcceptedStateSource, CONFIG_PATH, Read, named_owners};
use crate::ext::PgTx;

/// An ownership read that failed: the read's name and its error, in the plane's own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unavailable {
    /// The read, such as `branch_head` or `merged_change`.
    pub read: &'static str,
    /// Why it failed.
    pub error: String,
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the {} read is unavailable: {}", self.read, self.error)
    }
}

impl std::error::Error for Unavailable {}

/// A boxed future of an ownership read.
pub type OwnershipRead<'a, T> = Pin<Box<dyn Future<Output = Result<T, Unavailable>> + Send + 'a>>;

/// What the recompute needs of one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitFacts {
    /// Its first parent; `None` for a root commit.
    pub first_parent: Option<RevId>,
    /// Whether its tree is the empty tree.
    pub empty_tree: bool,
    /// Whether it adds, changes or removes a CODEOWNERS file.
    pub codeowners_change: bool,
}

/// The ownership reads of one repository, each failing as [`Unavailable`].
pub trait OwnershipReads: Send + Sync {
    /// The repository's default branch's name.
    fn default_name(&self) -> OwnershipRead<'_, BranchName>;

    /// The head of `branch`, or `None` when the branch is missing.
    fn branch_head<'a>(&'a self, branch: &'a BranchName) -> OwnershipRead<'a, Option<RevId>>;

    /// What the recompute needs of `commit`.
    fn commit<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, CommitFacts>;

    /// How `head` stands to `base`: its status, total and merge base, or `None` when the host
    /// does not know `base` or the two have no common ancestor.
    fn compare<'a>(
        &'a self,
        base: &'a RevId,
        head: &'a RevId,
    ) -> OwnershipRead<'a, Option<CommitRange>>;

    /// The commits `head` holds that `base` does not, each with its parents.
    fn range_commits<'a>(
        &'a self,
        base: &'a RevId,
        head: &'a RevId,
    ) -> OwnershipRead<'a, Vec<RangeCommit>>;

    /// The merged pull request whose merge commit `commit` is, with its reviews at the merge.
    fn merged_change<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, Option<MergedChange>>;

    /// The CODEOWNERS file in force at `commit`.
    fn codeowners_at<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, Option<CodeOwnersFile>>;

    /// `login`'s role on the repository.
    fn role<'a>(&'a self, login: &'a Login) -> OwnershipRead<'a, RepoRole>;
}

/// A file's content at a commit, as the pending change shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileText {
    /// The file's UTF-8 text.
    Text(String),
    /// The file is there but is not UTF-8 text.
    NotText,
    /// The file is there but too large for the host to return inline.
    TooLarge,
}

/// The regular files under a directory at a commit, as the pending change reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileList {
    /// Their paths from the repository's root, sorted.
    Files(Vec<String>),
    /// The directory holds too many files, or too deep a tree, to list.
    TooLarge,
}

/// The file reads of one repository that the pending change needs, each failing as
/// [`Unavailable`].
pub trait FileReads: Send + Sync {
    /// The content of the file at `path` in `commit`, or `None` when there is no file.
    fn text_at<'a>(
        &'a self,
        commit: &'a RevId,
        path: &'a str,
    ) -> OwnershipRead<'a, Option<FileText>>;

    /// The paths of the regular files below `dir` in `commit`, from the repository's root,
    /// sorted: the whole commit for an empty `dir`, and nothing when `dir` is not there.
    fn files_under<'a>(&'a self, commit: &'a RevId, dir: &'a str) -> OwnershipRead<'a, FileList>;
}

/// The file reads of a placement's two repositories; the same reads when the settings location
/// is in the default repository.
#[derive(Clone)]
pub struct PlacementFiles {
    /// The default repository's.
    pub default: Arc<dyn FileReads>,
    /// The settings location's repository's.
    pub settings: Arc<dyn FileReads>,
}

impl fmt::Debug for PlacementFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacementFiles").finish_non_exhaustive()
    }
}

/// Where a project's accepted states are kept: its default repository, the first code
/// repository, whose default branch the default row follows, and its settings location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub project: ProjectId,
    /// The default repository, `owner/name`.
    pub repository: String,
    pub settings: Location,
}

impl Placement {
    /// The placement of `project`: its first code repository and its settings location; `None`
    /// when it has no code repository.
    pub fn of(project: &ProjectRecord) -> Option<Self> {
        let repository = project.repositories().first()?.repository.clone();
        Some(Self {
            project: project.id().clone(),
            repository,
            settings: project.settings().clone(),
        })
    }

    /// Whether the settings location is in the default repository, ignoring ASCII case.
    pub fn settings_in_default_repository(&self) -> bool {
        self.settings
            .repository
            .eq_ignore_ascii_case(&self.repository)
    }

    /// Whether the settings location is on the default branch, whose name is `default_name`:
    /// in the default repository and on that branch.
    pub fn settings_on_default_branch(&self, default_name: &BranchName) -> bool {
        self.settings_in_default_repository() && self.settings.git_ref == *default_name
    }

    /// The path whose CODEOWNERS rule names the settings location's config owners.
    pub fn settings_path(&self) -> String {
        installation_path(&self.settings)
    }

    /// Whether a push of `branch` to `repository` may move an accepted state: a push to the
    /// default repository's default branch, named `default_name`, or to any branch of it while
    /// the name is not known, and a push to the settings location's ref.
    pub fn wakes(&self, repository: &str, branch: &str, default_name: Option<&BranchName>) -> bool {
        let default = repository.eq_ignore_ascii_case(&self.repository)
            && default_name.is_none_or(|name| name.0 == branch);
        let settings = repository.eq_ignore_ascii_case(&self.settings.repository)
            && self.settings.git_ref.0 == branch;
        default || settings
    }
}

/// The ownership reads of a placement's two repositories; the same reads when the settings
/// location is in the default repository.
#[derive(Clone)]
pub struct PlacementReads {
    /// The default repository's.
    pub default: Arc<dyn OwnershipReads>,
    /// The settings location's repository's.
    pub settings: Arc<dyn OwnershipReads>,
}

impl fmt::Debug for PlacementReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacementReads").finish_non_exhaustive()
    }
}

/// Each project's default branch's name, as the last recompute read it: a handle on one table
/// that the recompute fills and the push hook reads.
#[derive(Clone, Debug, Default)]
pub struct DefaultNames {
    names: Arc<RwLock<HashMap<ProjectId, BranchName>>>,
}

impl DefaultNames {
    /// The name of `project`'s default branch, when one was read.
    pub fn get(&self, project: &ProjectId) -> Option<BranchName> {
        self.names
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project)
            .cloned()
    }

    /// Keeps `name` as `project`'s default branch's name.
    pub fn set(&self, project: &ProjectId, name: BranchName) {
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.names
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), name);
    }
}

/// The store-backed [`AcceptedStateSource`]: the rows of `accepted_states` on a pool, with each
/// project's placement, the default branch names the recompute keeps, and the reads that give a
/// name when none is kept yet.
#[derive(Clone)]
pub struct StoredAcceptedStates {
    pool: Pool,
    placements: Arc<BTreeMap<ProjectId, Placement>>,
    names: DefaultNames,
    reads: BTreeMap<ProjectId, PlacementReads>,
}

impl fmt::Debug for StoredAcceptedStates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredAcceptedStates")
            .field("projects", &self.placements.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl StoredAcceptedStates {
    /// The source over `pool`, with `placements`, `names` and each project's `reads`, which may
    /// be missing.
    pub fn new(
        pool: Pool,
        placements: Arc<BTreeMap<ProjectId, Placement>>,
        names: DefaultNames,
        reads: BTreeMap<ProjectId, PlacementReads>,
    ) -> Self {
        Self {
            pool,
            placements,
            names,
            reads,
        }
    }

    /// The accepted state of `project`'s `branch`, read in a transaction of its own.
    async fn row(
        &self,
        project: &ProjectId,
        branch: AcceptedBranch,
    ) -> Result<Option<AcceptedState>, String> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
        let found = accepted::find(&tx, project, branch)
            .await
            .map_err(|error| error.to_string())?;
        tx.commit().await.map_err(|error| error.to_string())?;
        Ok(found)
    }

    /// The branch whose row serves `project`'s settings location: the default row's when the
    /// location is on the default branch. The default branch's name is the kept one, or else
    /// read; without either, the settings row's.
    async fn settings_branch(&self, project: &ProjectId) -> Result<AcceptedBranch, String> {
        let Some(placement) = self.placements.get(project) else {
            return Ok(AcceptedBranch::Settings);
        };
        if !placement.settings_in_default_repository() {
            return Ok(AcceptedBranch::Settings);
        }
        let name = match (self.names.get(project), self.reads.get(project)) {
            (Some(name), _) => Some(name),
            (None, Some(reads)) => {
                let name = reads
                    .default
                    .default_name()
                    .await
                    .map_err(|error| error.to_string())?;
                self.names.set(project, name.clone());
                Some(name)
            }
            (None, None) => None,
        };
        Ok(match name {
            Some(name) if placement.settings_on_default_branch(&name) => AcceptedBranch::Default,
            _ => AcceptedBranch::Settings,
        })
    }
}

impl AcceptedStateSource for StoredAcceptedStates {
    fn default_branch<'a>(&'a self, project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        Box::pin(async move {
            let row = self.row(project, AcceptedBranch::Default).await?;
            Ok(row.map(|state| state.commit))
        })
    }

    fn settings_location<'a>(&'a self, project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        Box::pin(async move {
            let branch = self.settings_branch(project).await?;
            let row = self.row(project, branch).await?;
            Ok(row.map(|state| state.commit))
        })
    }
}

/// The config owners of `placement`'s `branch` at the accepted commit `source` gives: the
/// individual logins with write access, read through `reads`, that the CODEOWNERS rule names for
/// `.mintswarm/config.yaml` on the default branch, or for the `installation.yaml` path at the
/// settings location. Empty, with nothing read, when the branch has no accepted state. `reads`
/// are the ownership reads of the branch's repository.
///
/// # Errors
///
/// [`Unavailable`] when the source or a read fails.
pub async fn config_owners(
    source: &dyn AcceptedStateSource,
    reads: &dyn OwnershipReads,
    placement: &Placement,
    branch: AcceptedBranch,
) -> Result<Vec<Login>, Unavailable> {
    let project = &placement.project;
    let commit = match branch {
        AcceptedBranch::Default => source.default_branch(project).await,
        AcceptedBranch::Settings => source.settings_location(project).await,
    }
    .map_err(|error| Unavailable {
        read: "accepted_state",
        error,
    })?;
    let Some(commit) = commit else {
        return Ok(Vec::new());
    };
    let path = match branch {
        AcceptedBranch::Default => CONFIG_PATH.to_owned(),
        AcceptedBranch::Settings => placement.settings_path(),
    };
    owners_at(reads, &commit, &path).await
}

/// The individual logins with write access, read through `reads`, that the CODEOWNERS file at
/// `commit` names for `path`, each once, ignoring ASCII case, in the rule's order.
///
/// # Errors
///
/// [`Unavailable`] when a read fails.
pub async fn owners_at(
    reads: &dyn OwnershipReads,
    commit: &RevId,
    path: &str,
) -> Result<Vec<Login>, Unavailable> {
    let Some(file) = reads.codeowners_at(commit).await? else {
        return Ok(Vec::new());
    };
    let mut owners: Vec<Login> = Vec::new();
    for login in named_owners(&file.text, path) {
        if owners
            .iter()
            .any(|owner| owner.0.eq_ignore_ascii_case(&login.0))
        {
            continue;
        }
        if reads.role(&login).await?.can_write() {
            owners.push(login);
        }
    }
    Ok(owners)
}
