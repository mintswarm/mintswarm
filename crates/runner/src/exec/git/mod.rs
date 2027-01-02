//! The git VCS adapter, design §8: the trusted bare store, the neutral git environment, fetch,
//! push and the checkout reads behind `tool push`'s refusals, the read operations and commit
//! records, read-only snapshots, the plan floor's, the decomposition floor's and the landing
//! floor's input bundles and the landing decision's binding, the floors' fresh object store, the
//! approved shape's range-diff comparison, the runner's stores under `repos/` of the code and
//! location repositories an answer names, the location reader the project config loader reads
//! locations through, and the work roots under `worktrees/<work>/` with their writable trees,
//! one for each repository the item's kind and components reach, cloned from snapshots and moved
//! in place, on the git command-line tool.
//!
//! Every git command runs through [`GitStore`]'s command builder, which applies the neutral
//! environment; nothing else in this module starts git.

mod bundle;
mod commit_files;
mod commits;
mod diff;
mod env;
mod fetch;
mod fresh_store;
mod location;
mod push;
mod read;
mod repo_stores;
mod retry;
mod shape;
mod snapshot;
mod store;
#[cfg(test)]
pub(crate) mod tests;
mod work_root;

use std::path::{Path, PathBuf};

use mintswarm_config::RunnerConfig;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::vcs::{
    BranchName, ChangeSet, CommitInfo, DiffOpts, FetchReport, Identity, MergeOutcome, PushOutcome,
    RebaseOutcome, RefOrId, Remote, RemoteHead, RepoPath, RevRange, Token, TreeEntry, TreeMode,
    Vcs, Workspace,
};
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};

pub use bundle::{
    BundleError, Documents, LandingBinding, LandingInputs, decomposition_floor_bundle,
    glossary_files, landing_decision_binding, landing_floor_bundle, plan_floor_bundle, read_facts,
};
pub use commit_files::FileChange;
pub use diff::{DIFF_OPTIONS, HUNK_OPTIONS, PATCH_OPTIONS, PINNED_OPTIONS};
pub(crate) use env::remove_dropped_env;
pub use fresh_store::{FreshStore, FreshStoreError, STORE_PREFIX};
pub use location::GitLocationReader;
pub use push::{BranchPush, CommitIdentities};
pub use repo_stores::{
    CodeStore, HeldCodeStore, RepoStoreError, RepoStores, derived_key, held_code_stores, role_name,
};
pub(crate) use retry::redact;
pub use retry::{FetchFailure, UnrecognisedFailure};
pub use snapshot::{Pinned, Snapshots, read_blobs, snapshots_path, write_location_tree};
pub use store::{Checkout, GIT_REQUIREMENT, job_head_ref, store_path};
pub use work_root::{
    CloneMode, CloneReport, DefinitionsSource, ItemReposError, ItemRootError, RepoSource, WorkName,
    WorkNameError, WorkRoot, item_repos, move_tree,
};

/// What went wrong in the git adapter.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// The `tool.git` probe result does not meet the store's requirement.
    #[error("git {found} does not meet the requirement `{requirement}`")]
    Version {
        /// The requirement, [`GIT_REQUIREMENT`].
        requirement: String,
        /// What the probe result gave.
        found: String,
    },
    /// The store's directory does not have mode 0700.
    #[error("the store {path} has mode {mode:o}, not 700")]
    Mode {
        /// The store's directory.
        path: PathBuf,
        /// The mode it has.
        mode: u32,
    },
    /// The store is not a bare repository.
    #[error("the store {0} is not a bare repository")]
    NotBare(PathBuf),
    /// The store is a shallow repository.
    #[error("the store {0} is shallow")]
    Shallow(PathBuf),
    /// The store is a partial clone, so a missing object could be fetched lazily.
    #[error("the store {path} is a partial clone: `{key}` is set")]
    Partial {
        /// The store's directory.
        path: PathBuf,
        /// The config key that makes it one.
        key: String,
    },
    /// The store borrows objects from another repository.
    #[error("the store {0} has a non-empty objects/info/alternates")]
    Alternates(PathBuf),
    /// The store has attributes of its own, which no option makes git ignore.
    #[error("the store {0} has a non-empty info/attributes")]
    Attributes(PathBuf),
    /// A directory that is not in a working tree of a repository.
    #[error("{0} is not in a repository")]
    NotInRepository(PathBuf),
    /// Revision syntax other than a full id, or `ID..ID` where a range is read.
    #[error("`{0}` is not a full id")]
    RevisionSyntax(String),
    /// A full id that names no commit in the store.
    #[error("{0} is not a commit in the store")]
    NotFound(String),
    /// A remote URL the adapter does not fetch from.
    #[error("the remote URL is refused: {0}")]
    Url(String),
    /// A fetched ref or id that does not end at a commit, such as a tree, a blob or a tag of one.
    #[error("`{0}` is not a commit")]
    NotCommit(String),
    /// A ref name the adapter refuses: one it does not fetch, as a ref or remote name, or one it
    /// does not build, such as a job ref with a component git does not accept.
    #[error("the ref name `{0}` is refused")]
    RefName(String),
    /// A git command failed. The text is ours alone; what git wrote is kept in `stderr` for
    /// logs and diagnostics, never in the text.
    #[error("git {command} failed ({status})")]
    Git {
        /// The git subcommand.
        command: String,
        /// Its exit status, in our words: `exit code N` or `no exit code`.
        status: String,
        /// The start of what it wrote to standard error.
        stderr: String,
    },
    /// `git fetch` kept failing in a way that may pass, until its attempts or the retry
    /// policy's total ran out. The text is ours alone; what git last wrote is kept in `stderr`.
    #[error("git fetch gave up after {attempts} attempts, the last ending in {last}")]
    FetchExhausted {
        /// How many attempts were made, the first included.
        attempts: u32,
        /// How the last attempt failed.
        last: FetchFailure,
        /// The last attempt's exit status, in our words: `exit code N` or `no exit code`.
        status: String,
        /// The start of what the last attempt wrote to standard error.
        stderr: String,
        /// The redacted record of the last failure when it was not recognised, for the caller
        /// to record in the runner's store; `None` for a network failure.
        unrecognised: Option<Box<UnrecognisedFailure>>,
    },
    /// A git command's output was not what the adapter expects.
    #[error("git {command} gave unexpected output: {detail}")]
    Parse {
        /// The git subcommand.
        command: String,
        /// What was unexpected.
        detail: String,
    },
    /// A file or process operation failed. The text is `context` alone; the underlying error is
    /// only the `source()`.
    #[error("{context}")]
    Io {
        /// What the adapter was doing.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A tree path a snapshot or a move refuses: an empty, `.` or `..` component, a `.git`
    /// component in any case, or an entry under a symlink or a file.
    #[error("the tree path `{0}` is refused")]
    UnsafePath(String),
    /// A path a move touches whose content, mode or type on disk differs from the old commit's,
    /// or an added path whose existing entry the move would not clear.
    #[error("the tree path `{0}` has local changes")]
    LocalChange(String),
    /// A move asked of a read-only tree.
    #[error("the tree {0} is read-only")]
    ReadOnlyTree(PathBuf),
    /// A destination that already exists.
    #[error("{0} already exists")]
    Exists(PathBuf),
    /// A location path under which a commit's tree holds nothing, or that names a file.
    #[error("the location `{path}` holds no file at {commit}")]
    EmptyLocation {
        /// The location's path in the tree.
        path: String,
        /// The full id of the commit.
        commit: String,
    },
    /// An operation this adapter does not implement yet.
    #[error("{0} is not supported by the git adapter yet")]
    Unsupported(&'static str),
}

impl GitError {
    /// Whether this is a failed `git fetch` whose standard error says the remote has no such
    /// ref, read line by line under `LC_ALL=C` as the fetch's retry reads its markers.
    pub fn is_missing_remote_ref(&self) -> bool {
        matches!(
            self,
            GitError::Git { command, stderr, .. }
                if command == "fetch"
                    && retry::matches_any(stderr, &[retry::MISSING_REMOTE_REF])
        )
    }
}

/// The git host a store's fetches and pushes reach, and the root trusted for it: the runner
/// config's `github.git` and `github.ca_file`. The default is `github.com` with git's default
/// CA bundle.
///
/// The credential helper answers only for `host`, and `ca_file`, when set, replaces git's
/// default CA bundle for URLs on `host` only, through an `http.https://<host>/.sslCAInfo`
/// option on each command line; it is never written to any repository's config.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitHostSettings {
    /// The git host, in canonical form.
    pub host: GitHost,
    /// The trusted root for `host`, absolute when built by [`GitHostSettings::from_config`].
    pub ca_file: Option<PathBuf>,
}

impl GitHostSettings {
    /// The settings `config` gives, with a relative `ca_file` resolved against `runner_dir`.
    pub fn from_config(config: &RunnerConfig, runner_dir: &Path) -> Self {
        Self {
            host: config.git_host().clone(),
            ca_file: config.ca_file().map(|file| runner_dir.join(file)),
        }
    }
}

/// The trusted bare store of one repository.
#[derive(Debug)]
pub struct GitStore {
    /// The store's directory, absolute.
    path: PathBuf,
    /// The git program.
    program: PathBuf,
    /// The empty tree's id, for `GIT_ATTR_SOURCE`; `None` until the store is opened.
    attr_source: Option<String>,
    /// The length of a full id in the store's object format.
    id_len: usize,
    /// Warnings found when the store was opened.
    warnings: Vec<String>,
    /// Whether `file://` remotes are allowed; only tests set it.
    allow_file: bool,
    /// The repository's own attributes file, checked at `diff`; set only by
    /// [`GitStore::open_checkout`], since `open` refuses a store that has one.
    attributes: Option<PathBuf>,
    /// How `fetch` retries a transient failure.
    retry: RetryPolicy,
    /// The git host fetches and pushes reach, and its trusted root.
    host: GitHostSettings,
}

/// A `tool.git` probe result of `unknown`, with no source and no observation time: what a store is
/// opened with by a tool that runs without the daemon's probe, such as `tool plan-floor`, and by
/// the daemon when its start-up probe found no `tool.git` result.
pub(crate) fn unknown_git_probe() -> ProbeResult {
    ProbeResult {
        id: "tool.git".to_owned(),
        source: String::new(),
        observed_at: None,
        result: Some(probe_result::Result::Unknown(probe_result::Unknown {})),
    }
}

impl GitStore {
    /// The store's directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The warnings found when the store was opened, such as an unknown git version.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

impl Vcs for GitStore {
    type Error = GitError;

    fn fetch(
        &self,
        from: &Remote,
        wants: &[RefOrId],
        cred: Option<Token<'_>>,
    ) -> Result<FetchReport, GitError> {
        fetch::fetch(self, from, wants, cred)
    }

    fn resolve(&self, rev: &str) -> Result<RevId, GitError> {
        read::resolve(self, rev)
    }

    fn read_blob(&self, rev: &RevId, path: &RepoPath) -> Result<Option<Vec<u8>>, GitError> {
        read::read_blob(self, rev, path)
    }

    fn list_tree(&self, rev: &RevId) -> Result<Vec<TreeEntry>, GitError> {
        read::list_tree(self, rev)
    }

    fn log(&self, revs: &RevRange, paths: &[RepoPath]) -> Result<Vec<CommitInfo>, GitError> {
        read::log(self, revs, paths)
    }

    fn read_commit(&self, rev: &RevId) -> Result<CommitInfo, GitError> {
        read::read_commit(self, rev)
    }

    fn merge_bases(&self, a: &RevId, b: &RevId) -> Result<Vec<RevId>, GitError> {
        read::merge_bases(self, a, b)
    }

    fn is_ancestor(&self, a: &RevId, b: &RevId) -> Result<bool, GitError> {
        read::is_ancestor(self, a, b)
    }

    fn diff(
        &self,
        base: &RevId,
        head: &RevId,
        opts: DiffOpts,
        paths: &[RepoPath],
    ) -> Result<ChangeSet, GitError> {
        if let Some(attributes) = &self.attributes
            && store::non_empty(attributes)?
        {
            return Err(GitError::Attributes(self.path.clone()));
        }
        diff::diff(self, base, head, &opts, paths)
    }

    fn materialise(&self, rev: &RevId, dest: &Path, mode: TreeMode) -> Result<Workspace, GitError> {
        snapshot::materialise(self, rev, dest, mode)
    }

    fn changes(&self, _ws: &Workspace) -> Result<ChangeSet, GitError> {
        Err(GitError::Unsupported("changes"))
    }

    fn commit(
        &self,
        _ws: &Workspace,
        _paths: &[RepoPath],
        _msg: &str,
        _who: &Identity,
    ) -> Result<RevId, GitError> {
        Err(GitError::Unsupported("commit"))
    }

    fn merge_into(&self, _ws: &Workspace, _theirs: &RevId) -> Result<MergeOutcome, GitError> {
        Err(GitError::Unsupported("merge_into"))
    }

    fn rebase_onto(&self, _ws: &Workspace, _onto: &RevId) -> Result<RebaseOutcome, GitError> {
        Err(GitError::Unsupported("rebase_onto"))
    }

    fn push(
        &self,
        branch: &BranchName,
        rev: &RevId,
        expect: RemoteHead,
        to: &Remote,
        cred: Token<'_>,
    ) -> Result<PushOutcome, GitError> {
        push::push(self, branch, rev, expect, to, cred)
    }
}
