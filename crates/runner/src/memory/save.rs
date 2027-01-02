//! Saving a memory: one memory, written on its own branch of the memory store from the store
//! branch's current head, pushed, and proposed in one pull request into the store's branch, each
//! step with its own token from the plane.
//!
//! [`save`] runs, in order:
//!
//! 1. It builds the [`Memory`] with the provenance it is given (the job, the step and the job's
//!    pin, or `session`) and `created` at the save time in whole seconds, UTC. The file's text is
//!    [`write()`]'s, and its path is [`path_for`] of the scope with the slug
//!    `<title slug>-<12 hex>`, the first 12 hex of the text's sha256.
//! 2. It runs the output check ([`check::check`]); a refused memory is answered
//!    [`Saved::Refused`] before any credential request or git command.
//! 3. It names the store's repository from the store's remote, read on the configured git host
//!    ([`PullRequestHost`]); a store not on that host is [`SaveError::NotOnGitHost`], before any
//!    credential request.
//! 4. It fetches the store branch's head with a `fetch` credential: that head, never a job's
//!    pin, is the commit's base.
//! 5. Under the clone's save lock, in one blocking task, it commits the one file on that head as
//!    [`AUTHOR_NAME`], with the message `Add memory <path>`, and takes
//!    [`GitStore::changes_bundle_sha256`] of the commit on the branch
//!    `mintswarm-memory-change/<12 hex>`.
//! 6. It pushes the branch, with no lease and no force, with a `push` credential on
//!    `memory_store` that carries the branch, the commit, no expected remote head and the
//!    bundle's sha256.
//! 7. It opens one ready pull request from the branch into the store's branch with
//!    [`pr::open`] and an `open_pull_request` credential: the memory's title as its title, and
//!    the path, `applies_when`, the provenance and `created` in its body, with no labels. A
//!    pull request already open from the branch is found, not opened again.
//! 8. It logs the path, the file's sha256, the branch and the pull request's number, and answers
//!    [`Saved::Accepted`] with the path.
//!
//! Every failure after the push is [`SaveError::PullRequest`], which names the pushed branch
//! and says no pull request is open; it is logged with the branch. The branch stays on the
//! remote.
//!
//! Every blocking task holds a clone of the daemon's store, so a dropped save keeps the runner
//! directory's lock until its git work ends. Tokens reach git only through its environment and
//! the GitHub client only through its authorisation header: no error, log line or `Debug` output
//! here holds a credential.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_config::RunnerConfig;
use mintswarm_domain::hosting::{GitHost, Host, RemoteRepository};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::memory::{Created, Memory, Provenance, Scope};
use mintswarm_domain::vcs::{BranchName, Identity, RepoPath, Token as VcsToken};
use mintswarm_github::Token;
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::{MemoryStoreLocation, OpenPullRequestBinding, PushBinding};
use mintswarm_rules::memory::check::{self, Refusal};
use mintswarm_rules::memory::{path_for, slug_from_title, write};

use super::store::{StoreClone, StoreCloneError, memory_store_request};
use crate::corpus::stored::sha256_hex;
use crate::daemon::session::{CredentialError, Session};
use crate::exec::git::{BranchPush, FileChange, GitError, GitStore};
use crate::exec::store::Store;
use crate::tool::pr;

/// The prefix of every memory branch, before the 12 hex.
pub const BRANCH_PREFIX: &str = "mintswarm-memory-change/";

/// How many hex digits of the file's sha256 the branch and the slug carry.
pub const HASH_HEX: usize = 12;

/// The name of the author and committer of every memory commit.
pub const AUTHOR_NAME: &str = "mintswarm-runner";

/// The email of the author and committer of every memory commit.
pub const AUTHOR_EMAIL: &str = "mintswarm-runner@noreply.invalid";

/// A memory to save, as the caller gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMemory {
    /// The title.
    pub title: String,
    /// When the memory applies.
    pub applies_when: Option<String>,
    /// What the memory applies to.
    pub scope: Scope,
    /// The repository paths the memory is about.
    pub paths: Vec<String>,
    /// What the memory rests on.
    pub evidence: Option<String>,
    /// The body.
    pub body: String,
}

/// Where the memory store's pull requests are opened: the API base, and the repository, which is
/// read from the store's remote on the git host unless the tests fix it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestHost {
    api_base: String,
    git: GitHost,
    repository: Option<String>,
}

impl PullRequestHost {
    /// The API at `api_base`, for the repository the store's remote names on the git host `git`.
    pub fn new(api_base: &str, git: GitHost) -> PullRequestHost {
        PullRequestHost {
            api_base: api_base.to_owned(),
            git,
            repository: None,
        }
    }

    /// The host the runner config names: `github.api`, for the repository the store's remote
    /// names on `github.git`; GitHub's API and `github.com` by default.
    pub fn from_config(config: &RunnerConfig) -> PullRequestHost {
        PullRequestHost::new(config.github_api(), config.git_host().clone())
    }

    /// The API at `api_base`, for the repository `repository` (`owner/name`) whatever the
    /// store's remote is.
    #[cfg(test)]
    pub(crate) fn fixed(api_base: &str, repository: &str) -> PullRequestHost {
        PullRequestHost {
            api_base: api_base.to_owned(),
            git: GitHost::default(),
            repository: Some(repository.to_owned()),
        }
    }

    /// The API base pull requests are opened on.
    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// The git host remotes are read on.
    pub fn git_host(&self) -> &GitHost {
        &self.git
    }

    /// The repository, `owner/name`, the pull request is opened on for a store at `remote`;
    /// `None` when the remote is not on the git host.
    fn repository(&self, remote: &str) -> Option<String> {
        self.repository.clone().or_else(|| {
            RemoteRepository::parse(remote, &self.git)
                .filter(|parsed| parsed.host == Host::Github)
                .map(|parsed| parsed.repository)
        })
    }
}

/// What a save came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The memory is proposed in a pull request; its path in the store.
    Accepted {
        /// The memory's path.
        path: String,
    },
    /// The output check refused the memory.
    Refused(Refusal),
}

/// Why a save failed. No variant holds a credential.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// The save time has no RFC 3339 form.
    #[error("the save time is outside 1970-01-01T00:00:00Z to 9999-12-31T23:59:59Z")]
    Clock,
    /// The memory store's remote is not on the configured git host, so no pull request can be
    /// opened.
    #[error("the memory store is not on the configured git host")]
    NotOnGitHost,
    /// The memory store's location or head could not be had.
    #[error(transparent)]
    Store(#[from] StoreCloneError),
    /// The memory could not be committed or bundled.
    #[error("the memory could not be committed: {0}")]
    Commit(#[source] GitError),
    /// No push credential was given.
    #[error("no push credential for the memory store: {0}")]
    PushCredential(#[source] CredentialError),
    /// The branch could not be pushed.
    #[error("the memory's branch {branch} could not be pushed: {detail}")]
    Push {
        /// The branch.
        branch: String,
        /// What went wrong.
        detail: String,
    },
    /// The branch was pushed, but no pull request is open from it.
    #[error("the memory's branch {branch} was pushed, but no pull request is open: {detail}")]
    PullRequest {
        /// The pushed branch.
        branch: String,
        /// What went wrong.
        detail: String,
    },
    /// A blocking task of the save did not finish.
    #[error("the save's {what} task did not finish: {detail}")]
    Join {
        /// Which task.
        what: &'static str,
        /// The join error.
        detail: String,
    },
}

/// A pause in a save's commit and bundle task, before its git runs, for tests that drop a save
/// mid-task: the task sends on `started`, then waits on `release`, once.
#[cfg(test)]
pub(crate) struct SaveHook {
    /// Told when the task has started.
    pub(crate) started: std::sync::mpsc::Sender<()>,
    /// Waited on before git runs.
    pub(crate) release: std::sync::mpsc::Receiver<()>,
}

/// What the next commit and bundle task of `clone` does before its git runs.
#[cfg(test)]
fn pause(clone: &StoreClone) -> impl FnOnce() + Send + 'static {
    let hook = clone.take_save_hook();
    move || {
        if let Some(hook) = hook {
            let _ = hook.started.send(());
            let _ = hook.release.recv();
        }
    }
}

/// What the next commit and bundle task does before its git runs: nothing.
#[cfg(not(test))]
fn pause(_clone: &StoreClone) -> impl FnOnce() + Send + 'static {
    || {}
}

/// The author and committer of every memory commit.
pub fn author() -> Identity {
    Identity {
        name: AUTHOR_NAME.to_owned(),
        email: AUTHOR_EMAIL.to_owned(),
    }
}

/// The memory `new` built with `provenance` and `created`, its text and its path.
fn build(new: NewMemory, provenance: Provenance, created: Created) -> (Memory, String, String) {
    let memory = Memory {
        title: new.title,
        applies_when: new.applies_when,
        scope: new.scope,
        paths: new.paths,
        evidence: new.evidence,
        provenance,
        created,
        body: new.body,
    };
    let text = write(&memory);
    let hex = hash_hex(&text);
    let path = path_for(
        &memory.scope,
        &format!("{}-{hex}", slug_from_title(&memory.title)),
    );
    (memory, text, path)
}

/// The first [`HASH_HEX`] hex digits of the sha256 of `text`.
pub fn hash_hex(text: &str) -> String {
    let mut hex = sha256_hex(text);
    hex.truncate(HASH_HEX);
    hex
}

/// The pull request's body: the path, `applies_when`, the provenance and `created`.
fn pr_body(memory: &Memory, path: &str) -> String {
    let provenance = match &memory.provenance {
        Provenance::Session => "the session".to_owned(),
        Provenance::Job { job, step, pin } => format!("job `{job}`, step `{step}`, pin `{pin}`"),
        Provenance::Person { login } => format!("the person `{login}`"),
    };
    format!(
        "Adds the memory `{path}`.\n\n- Applies when: {}\n- Provenance: {provenance}\n- Created: {}\n",
        memory.applies_when.as_deref().unwrap_or(""),
        memory.created,
    )
}

/// Saves `new` with `provenance` at the time `now`: checks it, commits it on the store branch's
/// head, pushes its branch and opens its pull request, as the module says. `held` is the
/// daemon's store, a clone of which every blocking task holds.
///
/// # Errors
///
/// [`SaveError::Clock`] for a time with no RFC 3339 form, [`SaveError::NotOnGitHost`] for a
/// store not on the configured git host, [`SaveError::Store`] when the location or the head cannot be had,
/// [`SaveError::Commit`] when the commit or the bundle fails, [`SaveError::PushCredential`] and
/// [`SaveError::Push`] when the push cannot be made, [`SaveError::PullRequest`] for every failure
/// after it, and [`SaveError::Join`] when a blocking task before the push does not finish.
pub async fn save(
    clone: &StoreClone,
    session: &Session,
    host: &PullRequestHost,
    held: &Arc<Mutex<Store>>,
    new: NewMemory,
    provenance: Provenance,
    now: SystemTime,
) -> Result<Saved, SaveError> {
    let created = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| Created::from_unix_seconds(since.as_secs()))
        .ok_or(SaveError::Clock)?;
    let (memory, text, path) = build(new, provenance, created);
    if let Err(refusal) = check::check(&memory, &path) {
        return Ok(Saved::Refused(refusal));
    }
    let location = clone.location(session)?;
    let repository = host
        .repository(&location.remote)
        .ok_or(SaveError::NotOnGitHost)?;
    let base = clone.fetch(session).await?;
    let sha256 = sha256_hex(&text);
    let branch = BranchName(format!("{BRANCH_PREFIX}{}", hash_hex(&text)));
    let (commit, bundle_sha256) =
        commit_and_bundle(clone, held, &base, &branch, &path, text).await?;
    push(
        clone,
        session,
        held,
        &location,
        &branch,
        &commit,
        bundle_sha256,
    )
    .await?;
    let opened = open_pull_request(
        session,
        host,
        &repository,
        &location,
        &branch,
        &commit,
        &memory,
        &path,
    )
    .await;
    match opened {
        Ok(number) => {
            clone.log(format_args!(
                "saved memory {path:?} sha256 {sha256} on {} as PR #{number}",
                branch.0
            ));
            Ok(Saved::Accepted { path })
        }
        Err(detail) => {
            let error = SaveError::PullRequest {
                branch: branch.0,
                detail,
            };
            clone.log(format_args!("save of memory {path:?} failed: {error}"));
            Err(error)
        }
    }
}

/// Under the save lock, in one blocking task holding a clone of `held`: commits `text` at
/// `path` on `base`, and takes the bundle's sha256 of the commit on `branch`.
async fn commit_and_bundle(
    clone: &StoreClone,
    held: &Arc<Mutex<Store>>,
    base: &RevId,
    branch: &BranchName,
    path: &str,
    text: String,
) -> Result<(RevId, String), SaveError> {
    let guard = clone.save_lock().await;
    let pause = pause(clone);
    let git = clone.git();
    let held = Arc::clone(held);
    let base = base.clone();
    let branch = branch.clone();
    let message = format!("Add memory {path}");
    let change = FileChange {
        path: RepoPath(path.as_bytes().to_vec()),
        content: Some(text.into_bytes()),
    };
    tokio::task::spawn_blocking(move || {
        let _held = held;
        pause();
        let made = commit_bundle(&git, &base, &branch, &change, &message);
        // Released only once git has returned, whether or not the caller still waits.
        drop(guard);
        made
    })
    .await
    .map_err(|error| SaveError::Join {
        what: "commit",
        detail: error.to_string(),
    })?
    .map_err(SaveError::Commit)
}

/// The commit of `change` on `base` and the sha256 of its bundle on `branch`.
fn commit_bundle(
    git: &GitStore,
    base: &RevId,
    branch: &BranchName,
    change: &FileChange,
    message: &str,
) -> Result<(RevId, String), GitError> {
    let commit = git.commit_files(base, std::slice::from_ref(change), message, &author())?;
    let sha256 = git.changes_bundle_sha256(base, &commit, branch)?;
    Ok((commit, sha256))
}

/// Pushes `commit` to `branch` of the store at `location` with a push credential carrying
/// `bundle_sha256`, in a blocking task holding a clone of `held`.
async fn push(
    clone: &StoreClone,
    session: &Session,
    held: &Arc<Mutex<Store>>,
    location: &MemoryStoreLocation,
    branch: &BranchName,
    commit: &RevId,
    bundle_sha256: String,
) -> Result<(), SaveError> {
    let credential = session
        .credential(&memory_store_request(Binding::Push(PushBinding {
            branch: branch.0.clone(),
            commit: commit.0.clone(),
            expected_remote_head: None,
            changes_bundle_sha256: bundle_sha256,
            memory_change: None,
        })))
        .await
        .map_err(SaveError::PushCredential)?;
    let git = clone.git();
    let held = Arc::clone(held);
    let remote = StoreClone::remote(location);
    let pushed_branch = branch.clone();
    let pushed_commit = commit.clone();
    let token = credential
        .token
        .map(|secret| secret.value)
        .unwrap_or_default();
    let pushed = tokio::task::spawn_blocking(move || {
        let _held = held;
        git.push_branch(
            &pushed_branch,
            &pushed_commit,
            None,
            &remote,
            VcsToken::new(&token),
        )
    })
    .await;
    let failed = |detail: String| SaveError::Push {
        branch: branch.0.clone(),
        detail,
    };
    match pushed {
        Err(error) => Err(failed(format!("the push task did not finish: {error}"))),
        Ok(Err(error)) => Err(failed(error.to_string())),
        Ok(Ok(BranchPush::Pushed(_))) => Ok(()),
        Ok(Ok(BranchPush::Stale(_))) => {
            Err(failed("the remote branch is at another commit".to_owned()))
        }
        Ok(Ok(BranchPush::Refused(summary))) => Err(failed(summary)),
    }
}

/// Opens the pull request from `branch` at `commit` into the store's branch with an
/// `open_pull_request` credential; its number, or what went wrong.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is one input of the pull request"
)]
async fn open_pull_request(
    session: &Session,
    host: &PullRequestHost,
    repository: &str,
    location: &MemoryStoreLocation,
    branch: &BranchName,
    commit: &RevId,
    memory: &Memory,
    path: &str,
) -> Result<u64, String> {
    let credential = session
        .credential(&memory_store_request(Binding::OpenPullRequest(
            OpenPullRequestBinding {
                head_branch: branch.0.clone(),
                base_branch: location.branch.clone(),
                head_commit: commit.0.clone(),
            },
        )))
        .await
        .map_err(|error| format!("no open_pull_request credential: {error}"))?;
    let token = Token::new(
        credential
            .token
            .map(|secret| secret.value)
            .unwrap_or_default(),
        0,
    );
    pr::open(
        repository,
        branch,
        &BranchName(location.branch.clone()),
        &memory.title,
        &pr_body(memory, path),
        &[],
        token,
        &host.api_base,
        false,
    )
    .await
}
