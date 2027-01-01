//! A branch's or a release tag's ref read, an orphan branch and an annotated release tag made
//! through GitHub's git data API, as an App installation or a person, with a token the caller
//! passes in.
//!
//! [`GitDataWrites::read_branch`] reads `git/ref/heads/{branch}`, where a 404 is an absent branch,
//! not an error. [`GitDataWrites::create_orphan_branch`] makes a commit with no parents on the
//! [`EMPTY_TREE`], then the branch's ref pointing at it. Repeating the commit's POST only leaves
//! an unreferenced commit, so it is sent as an idempotent POST; repeating the ref's POST after it
//! landed would be refused, so it is sent as [`Retrying::create`](crate::retry) with a probe that
//! reads the ref back. Every write takes a grant of the [`ContentLimiter`] first.
//!
//! [`GitDataWrites::read_tag`] reads `git/ref/tags/{tag}` the same way, peeling an annotated tag
//! once to its commit, and [`GitDataWrites::create_annotated_tag`] makes the tag object, then the
//! tag's ref pointing at it, with the same idempotent POST and probed create.

use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::release::{ReleaseTag, TaggedCommit};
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
    /// The commit is not a full commit id, refused before any request.
    #[error("not a full commit id")]
    InvalidCommit,
    /// Reading the ref failed.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// GitHub refused or failed a write, by the classes of the crate's pull request writes.
    #[error(transparent)]
    Write(#[from] PullWriteError),
}

/// Reads branch and release tag refs of one repository, and creates orphan branches and
/// annotated release tags on it.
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
        match ref_object(&body, COMMIT) {
            Some(sha) => Ok(Some(RevId(sha.to_owned()))),
            None => Err(unexpected(&format!("GET {path}")).into()),
        }
    }

    /// What the release tag `tag` names, or `None` when GitHub answers 404 for its ref.
    ///
    /// A ref to a commit is a lightweight tag, with no tag object. A ref to a tag object is
    /// peeled once through `GET git/tags/{sha}`, whose `object` must be a commit. Any other shape,
    /// of the ref or of the tag object, is [`ReadError::Unexpected`]; any other failure its
    /// [`ReadError`]. As for [`read_branch`](Self::read_branch), `None` means an absent tag only
    /// once the caller knows the token reaches the repository.
    pub async fn read_tag(
        &self,
        token: &Token,
        tag: &ReleaseTag,
    ) -> Result<Option<TaggedCommit>, GitDataError> {
        let path = self.tag_ref_path(tag);
        let body = match self.reads.get(token, &path).await {
            Ok(body) => body,
            Err(ReadError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if let Some(commit) = ref_object(&body, COMMIT) {
            return Ok(Some(TaggedCommit {
                commit: RevId(commit.to_owned()),
                tag_object: None,
            }));
        }
        let Some(object) = ref_object(&body, TAG) else {
            return Err(unexpected(&format!("GET {path}")).into());
        };
        let object_path = format!("{}/git/tags/{object}", self.reads.repo_path());
        let annotated = self.reads.get(token, &object_path).await?;
        match ref_object(&annotated, COMMIT) {
            Some(commit) => Ok(Some(TaggedCommit {
                commit: RevId(commit.to_owned()),
                tag_object: Some(RevId(object.to_owned())),
            })),
            None => Err(unexpected(&format!("GET {object_path}")).into()),
        }
    }

    /// Creates the annotated release tag `tag` on `commit`: the tag object, with `message` and no
    /// `tagger`, so GitHub records the token's App or person, then the ref `refs/tags/{tag}`
    /// pointing at it. Returns the tag object.
    ///
    /// A `commit` that is not a full commit id is [`GitDataError::InvalidCommit`] before any
    /// request. Repeating the tag object's POST leaves only an unreferenced object, so it is sent
    /// as an idempotent POST. A ref create whose attempt may have landed is answered by reading
    /// the ref back: the new tag object there means it landed, and an absent ref or another
    /// object means it did not, so the resend's refusal of a tag that already exists comes back
    /// as [`PullWriteError::Unprocessable`].
    pub async fn create_annotated_tag(
        &self,
        token: &Token,
        tag: &ReleaseTag,
        commit: &RevId,
        message: &str,
    ) -> Result<RevId, GitDataError> {
        if !is_commit_id(&commit.0) {
            return Err(GitDataError::InvalidCommit);
        }
        let ref_path = self.tag_ref_path(tag);
        let tags_path = format!("{}/git/tags", self.reads.repo_path());
        let object = serde_json::json!({
            "tag": tag.name(),
            "message": message,
            "object": commit.0,
            "type": COMMIT,
        });
        self.grant().await;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: a repeat makes at most another tag object that nothing references.
        let sent = self
            .reads
            .rest
            .post_idempotent_gated(&tags_path, token, &object, gate)
            .await;
        let reply = self.success(sent)?;
        let sha = reply_sha(&reply)?;
        let new_ref = serde_json::json!({
            "ref": format!("refs/tags/{}", tag.name()),
            "sha": sha.0,
        });
        self.create_ref(token, &ref_path, TAG, &new_ref, &sha)
            .await?;
        Ok(sha)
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
        let new_ref = serde_json::json!({
            "ref": format!("refs/heads/{}", branch.0),
            "sha": sha.0,
        });
        self.create_ref(token, &ref_path, COMMIT, &new_ref, &sha)
            .await?;
        Ok(sha)
    }

    /// Sends `new_ref` to `POST git/refs` as [`Retrying::create`](crate::retry), with a probe
    /// that reads the ref back at `ref_path`, where the ref must point at the `kind` object
    /// `sha`.
    async fn create_ref(
        &self,
        token: &Token,
        ref_path: &str,
        kind: &'static str,
        new_ref: &Value,
        sha: &RevId,
    ) -> Result<(), GitDataError> {
        let refs_path = format!("{}/git/refs", self.reads.repo_path());
        self.grant().await;
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, ref_path, kind, sha)));
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self
            .reads
            .rest
            .create(&refs_path, token, new_ref, probe, gate)
            .await;
        self.success(created)?;
        Ok(())
    }

    /// Whether an earlier attempt to create the ref at `ref_path` landed: the ref pointing at
    /// the `kind` object `sha`. An absent ref, another object or an object of another type is
    /// [`Landing::NotLanded`], and any failed read or other shape [`Landing::Unknown`].
    async fn probe(&self, token: &Token, ref_path: &str, kind: &str, sha: &RevId) -> Landing {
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
        match ref_target(&body) {
            Some((found_kind, found)) if found_kind == kind && found == sha.0 => {
                Landing::Landed(Reply {
                    status: StatusCode::CREATED,
                    ..reply
                })
            }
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

    /// The path of the release tag `tag`'s ref.
    fn tag_ref_path(&self, tag: &ReleaseTag) -> String {
        format!(
            "{}/git/ref/tags/{}",
            self.reads.repo_path(),
            encode_segments(tag.name())
        )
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

/// The object type of a commit.
const COMMIT: &str = "commit";
/// The object type of an annotated tag.
const TAG: &str = "tag";

/// The type and full id of the object a ref's or a tag object's `object` names.
fn ref_target(body: &Value) -> Option<(&str, &str)> {
    let object = body.get("object")?;
    let kind = object.get("type").and_then(Value::as_str)?;
    let sha = object
        .get("sha")
        .and_then(Value::as_str)
        .filter(|sha| is_commit_id(sha))?;
    Some((kind, sha))
}

/// The full id of the object `body`'s `object` names, when it is of type `kind`.
fn ref_object<'a>(body: &'a Value, kind: &str) -> Option<&'a str> {
    ref_target(body)
        .filter(|(found, _)| *found == kind)
        .map(|(_, sha)| sha)
}

/// The `sha` of the commit or tag object a create's reply describes.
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
