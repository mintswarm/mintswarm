//! A branch's history as the accepted-state recompute walks it, through the commits, branches and
//! compare endpoints: a branch head that tells a missing branch apart
//! ([`GitHubRepoReads::find_branch_head`]), one commit's parents, tree and changed paths
//! ([`GitHubRepoReads::commit_change`]), whether a commit changes the CODEOWNERS file
//! ([`GitHubRepoReads::codeowners_changed`]), and a comparison of two commits in two parts: its
//! first page, with the status, the total and the merge base ([`GitHubRepoReads::compare_range`]),
//! and the commits it lists ([`GitHubRepoReads::range_commits`]).
//!
//! What these reads expect of GitHub is its documented behaviour, not a recording: the tests'
//! fixtures `commit.json`, `commit-merge.json`, `commit-root.json`, `compare.json` and
//! `compare-diverged.json` are hand-built in the shape GitHub's REST reference documents. A
//! commit's files are paged as the reference says, up to 3000; a comparison answers 404 for a
//! commit it does not know, or for two commits with no common ancestor, and pages its commits by
//! `per_page` and `page`. No document backs a 422 from compare; if one comes,
//! [`GitHubRepoReads::has_commit`] tells an unknown base from a refusal.

use mintswarm_domain::auth::touches_codeowners;
use mintswarm_domain::hosting::{CODEOWNERS_PATHS, RepoReadError};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{BranchName, RepoPath};
use serde_json::Value;

use super::{GitHubRepoReads, head_sha, is_commit_id, read_error};
use crate::pulls::{CompareStatus, compare_status};
use crate::reads::{PER_PAGE, ReadError};

/// The most files GitHub lists for one commit; a listing that reaches it may be cut short.
const MAX_COMMIT_FILES: usize = 3000;

/// One commit as the commits endpoint gives it: its parents in order, its tree, and the paths it
/// changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitChange {
    pub commit: RevId,
    /// Its parents, the first parent first; none for a root commit.
    pub parents: Vec<RevId>,
    /// Its tree's id.
    pub tree: RevId,
    /// Each changed file's path, and a renamed file's previous path beside it.
    pub paths: Vec<String>,
    /// Whether `paths` is every path the commit changes: false when the listing reached GitHub's
    /// 3000 files, or went on after the last page read.
    pub complete: bool,
}

/// How a comparison's head stands to its base, from the first page of `compare/{base}...{head}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRange {
    pub status: CompareStatus,
    /// The commits the head holds that the base does not, from `total_commits`.
    pub total_commits: u64,
    /// The two commits' merge base, from `merge_base_commit`.
    pub merge_base: RevId,
}

/// One commit a comparison lists, with its parents in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeCommit {
    pub commit: RevId,
    /// Its parents, the first parent first.
    pub parents: Vec<RevId>,
}

impl GitHubRepoReads<'_> {
    /// The head of `branch`, or `None` when GitHub answers 404 for it. Pin the repository first
    /// with a read through the same token, such as its default branch's name, so that a 404 means
    /// a missing branch and not a repository the token cannot see. An invalid name is
    /// [`RepoReadError::InvalidBranch`] before a request, and any other failure is classed as a
    /// file read's: a 401 or a 403 is [`RepoReadError::Inaccessible`].
    pub async fn find_branch_head(
        &self,
        branch: &BranchName,
    ) -> Result<Option<RevId>, RepoReadError> {
        let path = self.branch_path(branch)?;
        match self.reads.get(self.token, &path).await {
            Ok(body) => head_sha(&body).map(Some),
            Err(ReadError::NotFound { .. }) => Ok(None),
            Err(error) => Err(read_error(error)),
        }
    }

    /// Commit `commit`'s parents, tree and changed paths, from `GET commits/{sha}`, its files
    /// paged [`PER_PAGE`] a page. A listing of 3000 files or more, or one that goes on after the
    /// last page read, is not [`complete`](CommitChange::complete). `commit` must be a full
    /// commit id, or the read fails with [`RepoReadError::InvalidRev`] before a request; a 404
    /// is [`RepoReadError::Inaccessible`], and an answer of another shape
    /// [`RepoReadError::Unexpected`].
    pub async fn commit_change(&self, commit: &RevId) -> Result<CommitChange, RepoReadError> {
        if !is_commit_id(&commit.0) {
            return Err(RepoReadError::InvalidRev);
        }
        let path = format!("{}/commits/{}", self.reads.repo_path(), commit.0);
        let (body, files, complete) = match self
            .reads
            .get_paged_first(self.token, &path, Some("files"))
            .await
        {
            Ok(paged) => {
                let complete = paged.items.len() < MAX_COMMIT_FILES;
                (paged.first, paged.items, complete)
            }
            Err(ReadError::TooManyPages { .. }) => {
                let first = format!("{path}?per_page={PER_PAGE}");
                let body = self
                    .reads
                    .get(self.token, &first)
                    .await
                    .map_err(read_error)?;
                (body, Vec::new(), false)
            }
            Err(ReadError::NotFound { .. }) => return Err(RepoReadError::Inaccessible),
            Err(error) => return Err(read_error(error)),
        };
        if commit_id_at(&body, "sha")? != *commit {
            return Err(RepoReadError::Unexpected);
        }
        let tree = body
            .get("commit")
            .ok_or(RepoReadError::Unexpected)
            .and_then(|inner| inner.get("tree").ok_or(RepoReadError::Unexpected))
            .and_then(|tree| commit_id_at(tree, "sha"))?;
        let mut paths = Vec::new();
        for file in &files {
            paths.push(text_at(file, "filename")?);
            if let Some(previous) = file.get("previous_filename").and_then(Value::as_str) {
                paths.push(previous.to_owned());
            }
        }
        Ok(CommitChange {
            commit: commit.clone(),
            parents: parents_at(&body)?,
            tree,
            paths,
            complete,
        })
    }

    /// Whether `change` adds, changes or removes a file at any of [`CODEOWNERS_PATHS`]. A commit
    /// with one parent or none changes it when its listed paths hold one of them, or when its
    /// listing is not complete. A merge commit changes it when the text at any of those paths at
    /// the commit differs from the text at its first parent, read with
    /// [`read_text`](Self::read_text), whatever GitHub lists for merges.
    pub async fn codeowners_changed(&self, change: &CommitChange) -> Result<bool, RepoReadError> {
        let [first, _, ..] = change.parents.as_slice() else {
            return Ok(
                !change.complete || touches_codeowners(change.paths.iter().map(String::as_str))
            );
        };
        for candidate in CODEOWNERS_PATHS {
            let path = RepoPath(candidate.as_bytes().to_vec());
            if self.read_text(&change.commit, &path).await? != self.read_text(first, &path).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How `head` stands to `base`, from the first page of `GET compare/{base}...{head}` with
    /// `per_page=1`: its status, its total and its merge base. `None` when GitHub answers 404,
    /// for a commit it does not know or two commits with no common ancestor, and when it answers
    /// 422 for a `base` that [`has_commit`](Self::has_commit) does not find. A 422 for a `base`
    /// that it finds is [`RepoReadError::Unexpected`], and a failure of that check is passed on
    /// as it is. A status GitHub does not document, or a missing or invalid field, is
    /// [`RepoReadError::Unexpected`]; any other failure is classed as a file read's, so a 403 is
    /// [`RepoReadError::Inaccessible`]. Both commits must be full commit ids, or the read fails
    /// with [`RepoReadError::InvalidRev`] before a request.
    pub async fn compare_range(
        &self,
        base: &RevId,
        head: &RevId,
    ) -> Result<Option<CommitRange>, RepoReadError> {
        let path = format!("{}?per_page=1", self.compare_path(base, head)?);
        let body = match self.reads.get(self.token, &path).await {
            Ok(body) => body,
            Err(ReadError::NotFound { .. }) => return Ok(None),
            Err(ReadError::Status { status: 422, .. }) => {
                return if self.has_commit(base).await? {
                    Err(RepoReadError::Unexpected)
                } else {
                    Ok(None)
                };
            }
            Err(error) => return Err(read_error(error)),
        };
        let status = body
            .get("status")
            .and_then(Value::as_str)
            .and_then(compare_status)
            .ok_or(RepoReadError::Unexpected)?;
        let total_commits = body
            .get("total_commits")
            .and_then(Value::as_u64)
            .ok_or(RepoReadError::Unexpected)?;
        let merge_base = body
            .get("merge_base_commit")
            .ok_or(RepoReadError::Unexpected)
            .and_then(|merge_base| commit_id_at(merge_base, "sha"))?;
        Ok(Some(CommitRange {
            status,
            total_commits,
            merge_base,
        }))
    }

    /// Every commit `compare/{base}...{head}` lists, the commits `head` holds that `base` does
    /// not, each with its parents, in GitHub's order, oldest first, paged [`PER_PAGE`] a page.
    ///
    /// Read it only after [`compare_range`](Self::compare_range) answered for the same pair with
    /// a [`total_commits`](CommitRange::total_commits) of at most 250, so it takes at most three
    /// pages. A listed count other than the first page's `total_commits` is
    /// [`RepoReadError::Unexpected`], and so is a 404 or a 422, since the comparison has already
    /// answered for the pair; any other failure is classed as a file read's. Both commits must be
    /// full commit ids, or the read fails with [`RepoReadError::InvalidRev`] before a request.
    pub async fn range_commits(
        &self,
        base: &RevId,
        head: &RevId,
    ) -> Result<Vec<RangeCommit>, RepoReadError> {
        let path = self.compare_path(base, head)?;
        let paged = match self
            .reads
            .get_paged_first(self.token, &path, Some("commits"))
            .await
        {
            Ok(paged) => paged,
            Err(ReadError::NotFound { .. } | ReadError::Status { status: 422, .. }) => {
                return Err(RepoReadError::Unexpected);
            }
            Err(error) => return Err(read_error(error)),
        };
        let total = paged
            .first
            .get("total_commits")
            .and_then(Value::as_u64)
            .ok_or(RepoReadError::Unexpected)?;
        if u64::try_from(paged.items.len()).ok() != Some(total) {
            return Err(RepoReadError::Unexpected);
        }
        paged
            .items
            .iter()
            .map(|listed| {
                Ok(RangeCommit {
                    commit: commit_id_at(listed, "sha")?,
                    parents: parents_at(listed)?,
                })
            })
            .collect()
    }

    /// The path of `compare/{base}...{head}`, or [`RepoReadError::InvalidRev`] when either is
    /// not a full commit id.
    fn compare_path(&self, base: &RevId, head: &RevId) -> Result<String, RepoReadError> {
        if !is_commit_id(&base.0) || !is_commit_id(&head.0) {
            return Err(RepoReadError::InvalidRev);
        }
        Ok(format!(
            "{}/compare/{}...{}",
            self.reads.repo_path(),
            base.0,
            head.0
        ))
    }
}

/// The full commit id at `key` of `body`.
fn commit_id_at(body: &Value, key: &str) -> Result<RevId, RepoReadError> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|sha| is_commit_id(sha))
        .map(|sha| RevId(sha.to_owned()))
        .ok_or(RepoReadError::Unexpected)
}

/// The string at `key` of `body`.
fn text_at(body: &Value, key: &str) -> Result<String, RepoReadError> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(RepoReadError::Unexpected)
}

/// The commit ids of `body`'s `parents`, in order.
fn parents_at(body: &Value) -> Result<Vec<RevId>, RepoReadError> {
    body.get("parents")
        .and_then(Value::as_array)
        .ok_or(RepoReadError::Unexpected)?
        .iter()
        .map(|parent| commit_id_at(parent, "sha"))
        .collect()
}
