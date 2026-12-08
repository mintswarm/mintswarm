//! A branch's ref read, and an orphan branch made through GitHub's git data API, as an App
//! installation or a person, with a token the caller passes in.
//!
//! [`GitDataWrites::read_branch`] reads `git/ref/heads/{branch}`, where a 404 is an absent branch,
//! not an error. [`GitDataWrites::create_orphan_branch`] makes a commit with no parents on the
//! [`EMPTY_TREE`], then the branch's ref pointing at it. Repeating the commit's POST only leaves
//! an unreferenced commit, so it is sent as an idempotent POST; repeating the ref's POST after it
//! landed would be refused, so it is sent as [`Retrying::create`](crate::retry) with a probe that
//! reads the ref back. Every write takes a grant of the [`ContentLimiter`] first.

use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};
use mintswarm_domain::vcs::BranchName;

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::reads::{GitHubReads, ReadError, unexpected};
use crate::repo::{encode_segments, is_commit_id};
use crate::rest::{ClientError, Reply};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// Git's empty tree, the tree an orphan branch's first commit holds.
///
/// GitHub's "Create a commit" page asks for the SHA of a tree object and writes a root commit
/// when `parents` is empty; its "Create a tree" page marks the tree list as required and does
/// not say whether an empty list is accepted. Neither page names this id. The commit names it
/// directly, with no tree call, since git resolves the empty tree in every repository without
/// storing it, and the commit page needs only a tree's SHA. The landing run of the memory store
/// setup confirms this choice against GitHub. GitHub has no SHA-256 repositories, so the SHA-1
/// id is the only one needed.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Why a git data call failed. No variant carries a token or a body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GitDataError {
    /// The branch name is not one git accepts, refused before any request.
    #[error("not a valid branch name")]
    InvalidBranch,
    /// Reading the ref failed.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// GitHub refused or failed a write, by the classes of the crate's pull request writes.
    #[error(transparent)]
    Write(#[from] PullWriteError),
}

/// Reads branch refs of one repository and creates orphan branches on it.
#[derive(Debug)]
pub struct GitDataWrites {
    reads: GitHubReads,
    limiter: Arc<ContentLimiter>,
}

impl GitDataWrites {
    /// Calls on `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)), its writes budgeted by `limiter`. It retries with the
    /// default [`RetryPolicy`] and pauses every later call after a rate limit that names a wait.
    pub fn new(
        api_base: &str,
        owner: &str,
        repo: &str,
        limiter: Arc<ContentLimiter>,
    ) -> Result<Self, ClientError> {
        Ok(Self {
            reads: GitHubReads::plain(api_base, owner, repo)?,
            limiter,
        })
    }

    /// The calls retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self
    }

    /// The permissions an installation token for these calls asks for: writing contents, and
    /// reading the repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::write(["contents"]).and(Permissions::read(["metadata"]))
    }

    /// The commit `branch` points at, or `None` when GitHub answers 404.
    ///
    /// GitHub also answers 404 for a repository the token cannot see, so `None` means an absent
    /// branch only once the caller knows the token reaches the repository. A name git refuses is
    /// [`GitDataError::InvalidBranch`] before any request; a ref that does not point at a commit,
    /// or a reply of another shape, [`ReadError::Unexpected`]; and any other failure, a 409 for an
    /// empty repository included, its [`ReadError`].
    pub async fn read_branch(
        &self,
        token: &Token,
        branch: &BranchName,
    ) -> Result<Option<RevId>, GitDataError> {
        let path = self.ref_path(branch)?;
        let body = match self.reads.get(token, &path).await {
            Ok(body) => body,
            Err(ReadError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match ref_commit(&body) {
            Some(sha) => Ok(Some(RevId(sha.to_owned()))),
            None => Err(unexpected(&format!("GET {path}")).into()),
        }
    }

    /// Creates `branch` as an orphan branch: a commit with `message`, no parents and the
    /// [`EMPTY_TREE`], then the ref `refs/heads/{branch}` pointing at it. Returns the commit.
    ///
    /// A name git refuses is [`GitDataError::InvalidBranch`] before any request. A ref create
    /// whose attempt may have landed is answered by reading the ref back: the new commit there
    /// means it landed, and an absent ref or another commit means it did not, so the resend's
    /// refusal of a branch that already exists comes back as [`PullWriteError::Unprocessable`].
    pub async fn create_orphan_branch(
        &self,
        token: &Token,
        branch: &BranchName,
        message: &str,
    ) -> Result<RevId, GitDataError> {
        let ref_path = self.ref_path(branch)?;
        let commits_path = format!("{}/git/commits", self.reads.repo_path());
        let commit = serde_json::json!({
            "message": message,
            "tree": EMPTY_TREE,
            "parents": [],
        });
        self.grant().await;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: a repeat makes at most another commit that nothing references.
        let sent = self
            .reads
            .rest
            .post_idempotent_gated(&commits_path, token, &commit, gate)
            .await;
        let reply = self.success(sent)?;
        let sha = reply_sha(&reply)?;
        let refs_path = format!("{}/git/refs", self.reads.repo_path());
        let new_ref = serde_json::json!({
            "ref": format!("refs/heads/{}", branch.0),
            "sha": sha.0,
        });
        self.grant().await;
        let probe: Probe<'_> = Box::new({
            let (ref_path, sha) = (&ref_path, &sha);
            move || Box::pin(self.probe(token, ref_path, sha))
        });
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self
            .reads
            .rest
            .create(&refs_path, token, &new_ref, probe, gate)
            .await;
        self.success(created)?;
        Ok(sha)
    }

    /// Whether an earlier attempt to create the ref at `ref_path` landed: the ref pointing at
    /// `sha`. An absent ref or another commit is [`Landing::NotLanded`], and any failed read
    /// [`Landing::Unknown`].
    async fn probe(&self, token: &Token, ref_path: &str, sha: &RevId) -> Landing {
        let Ok(reply) = self.reads.rest.get(ref_path, token, None).await else {
            return Landing::Unknown;
        };
        if reply.status == StatusCode::NOT_FOUND {
            return Landing::NotLanded;
        }
        if !reply.status.is_success() {
            return Landing::Unknown;
        }
        let Ok(body) = serde_json::from_slice::<Value>(&reply.body) else {
            return Landing::Unknown;
        };
        match ref_commit(&body) {
            Some(found) if found == sha.0 => Landing::Landed(Reply {
                status: StatusCode::CREATED,
                ..reply
            }),
            Some(_) => Landing::NotLanded,
            None => Landing::Unknown,
        }
    }

    /// The path of `branch`'s ref, each of its `/`-separated parts encoded; a name git refuses
    /// is [`GitDataError::InvalidBranch`].
    fn ref_path(&self, branch: &BranchName) -> Result<String, GitDataError> {
        if !BranchName::is_valid(&branch.0) {
            return Err(GitDataError::InvalidBranch);
        }
        Ok(format!(
            "{}/git/ref/heads/{}",
            self.reads.repo_path(),
            encode_segments(&branch.0)
        ))
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }

    fn success(&self, sent: Result<Reply, Exhausted>) -> Result<Reply, GitDataError> {
        Ok(pull_write_success(&self.limiter, sent)?)
    }
}

/// The commit a ref's `object` names, when it is a commit with a full id.
fn ref_commit(body: &Value) -> Option<&str> {
    let object = body.get("object")?;
    if object.get("type").and_then(Value::as_str) != Some("commit") {
        return None;
    }
    object
        .get("sha")
        .and_then(Value::as_str)
        .filter(|sha| is_commit_id(sha))
}

/// The `sha` of the commit a create's reply describes.
fn reply_sha(reply: &Reply) -> Result<RevId, GitDataError> {
    serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|commit| {
            commit
                .get("sha")
                .and_then(Value::as_str)
                .filter(|sha| is_commit_id(sha))
                .map(|sha| RevId(sha.to_owned()))
        })
        .ok_or_else(|| {
            PullWriteError::Unexpected {
                endpoint: reply.endpoint.clone(),
            }
            .into()
        })
}
