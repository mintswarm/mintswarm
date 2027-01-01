//! The keeper's release tag: it creates the annotated release tag `vX.Y.Z[-pre]` on a commit of
//! the work branch, once the session has recorded the maintainer's request as a keeper steer.
//!
//! [`tag_release`] reads and checks, in this order, and writes nothing until every check holds:
//!
//! 1. The record, the comment [`Request::record_id`] of the repository: it must be at
//!    [`Request::record_url`], by the keeper, and carry the steer marker on a line of its own, as
//!    the keeper's issue close checks it.
//! 2. The issue the result note goes on, which must exist.
//! 3. The tag, which must not exist yet, lightweight or annotated.
//! 4. The commit: the work branch's head must be the commit or descend from it.
//! 5. The root `Cargo.toml` at the commit, whose `[workspace.package] version` must be the
//!    version the tag names.
//!
//! It then creates the annotated tag, with the tag's name as its message, and posts the result,
//! a keeper note keyed by [`KEY`] that cites the record, the tag object and the commit. Pushing
//! the tag's ref starts the release workflow, so a tag that exists is always refused, even on the
//! asked commit: a rerun after the tag landed is refused as [`Refusal::TagExists`].

use std::future::Future;

use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::release::{ReleaseTag, TaggedCommit, workspace_version};
use mintswarm_domain::tracker::{Comment, CommentReads, Login};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::NOTE_MARKER;

use super::close_issue::{self, CloseError, RecordRef, check_record};

/// The key line of the result note, its second line after [`NOTE_MARKER`].
pub const KEY: &str = "<!-- mintswarm: release tagged -->";

/// The root manifest whose workspace version a release tag must name.
const MANIFEST: &str = "Cargo.toml";

/// How the work branch's head stands to a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ancestry {
    /// The head is the commit, or descends from it.
    Descends,
    /// The host knows the commit, and the head does not descend from it, including a commit that
    /// shares no history with the head.
    DoesNotDescend,
    /// The host does not show the commit.
    UnknownCommit,
}

/// What [`tag_release`] reads and writes, on one repository, as the keeper.
pub trait ReleaseTagHost: CommentReads {
    /// Whether `issue` exists.
    fn has_issue(
        &self,
        issue: &IssueNumber,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// The commit `branch` points at.
    fn branch_head(
        &self,
        branch: &BranchName,
    ) -> impl Future<Output = Result<RevId, Self::Error>> + Send;

    /// How `head` stands to `commit`.
    fn ancestry(
        &self,
        commit: &RevId,
        head: &RevId,
    ) -> impl Future<Output = Result<Ancestry, Self::Error>> + Send;

    /// The text of the file at `path` in `rev`; `None` when the commit has no such file.
    fn read_text_at(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<String>, Self::Error>> + Send;

    /// What the tag `tag` names; `None` when there is no such tag.
    fn read_tag(
        &self,
        tag: &ReleaseTag,
    ) -> impl Future<Output = Result<Option<TaggedCommit>, Self::Error>> + Send;

    /// Creates the annotated tag `tag` on `commit` with `message`, and gives its tag object.
    fn create_tag(
        &self,
        tag: &ReleaseTag,
        commit: &RevId,
        message: &str,
    ) -> impl Future<Output = Result<RevId, Self::Error>> + Send;

    /// Posts the keyed note `body` on `issue` as the keeper.
    fn post_note(
        &self,
        issue: &IssueNumber,
        body: &str,
    ) -> impl Future<Output = Result<Comment, Self::Error>> + Send;
}

/// What [`tag_release`] is asked to do.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The tag to create.
    pub tag: &'a ReleaseTag,
    /// The commit to tag, a full commit id.
    pub commit: &'a RevId,
    /// The issue the result note goes on.
    pub issue: &'a IssueNumber,
    /// The repository, as `OWNER/NAME`.
    pub repository: &'a str,
    /// The record's URL, as the session gave it.
    pub record_url: &'a str,
    /// The record's comment id, as [`record_comment`](close_issue::record_comment) reads it
    /// from the URL.
    pub record_id: u64,
    /// The work branch the commit must be on.
    pub work_branch: &'a BranchName,
    /// The keeper's bot login, the record's author.
    pub keeper: &'a Login,
}

/// What [`tag_release`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The annotated tag object.
    pub tag_object: RevId,
    /// The result note.
    pub comment: Comment,
}

/// Why [`tag_release`] refused, having written nothing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The record is not a keeper steer at its URL.
    #[error(transparent)]
    Record(close_issue::Refusal),
    /// The issue the note goes on does not exist.
    #[error("there is no issue #{issue} to record the tag on")]
    NoIssue {
        /// The issue.
        issue: u64,
    },
    /// The tag exists already.
    #[error("the tag {tag} already exists, on {commit}")]
    TagExists {
        /// The tag.
        tag: String,
        /// The commit it marks.
        commit: String,
    },
    /// The host does not show the commit.
    #[error("GitHub does not show the commit {commit}")]
    UnknownCommit {
        /// The commit.
        commit: String,
    },
    /// The work branch's head does not descend from the commit.
    #[error("{commit} is not a commit of the work branch {work_branch}")]
    NotOnWorkBranch {
        /// The commit.
        commit: String,
        /// The work branch.
        work_branch: String,
    },
    /// The commit has no root `Cargo.toml`.
    #[error("{commit} has no Cargo.toml")]
    NoManifest {
        /// The commit.
        commit: String,
    },
    /// The root `Cargo.toml` gives no workspace version.
    #[error("Cargo.toml at {commit} has no [workspace.package] version string")]
    NoWorkspaceVersion {
        /// The commit.
        commit: String,
    },
    /// The workspace version is not the tag's.
    #[error("the tag {tag} does not name the workspace version {version} of {commit}")]
    VersionMismatch {
        /// The tag.
        tag: String,
        /// The workspace version at the commit.
        version: String,
        /// The commit.
        commit: String,
    },
}

/// Why [`tag_release`] did not finish.
#[derive(Debug, thiserror::Error)]
pub enum TagError<E: std::error::Error + 'static> {
    /// A check refused; nothing was written.
    #[error("refused: {0}")]
    Refused(Refusal),
    /// A read or the tag's creation failed.
    #[error(transparent)]
    Host(E),
    /// The tag was created, but its note could not be posted. A run again is refused as an
    /// existing tag, so the tag object is carried for the caller to record.
    #[error("the tag object {} was created, but its note could not be posted", tag_object.0)]
    NoteFailed {
        /// The created tag object.
        tag_object: RevId,
        /// Why the note failed.
        #[source]
        source: E,
    },
}

/// Creates `request.tag` on `host` as the module doc says.
///
/// # Errors
///
/// [`TagError::Refused`] when a check refuses, with nothing written; [`TagError::Host`] when a
/// read or the tag's creation fails; and [`TagError::NoteFailed`] when the tag was created and
/// its note was not posted.
pub async fn tag_release<H: ReleaseTagHost>(
    host: &H,
    request: &Request<'_>,
) -> Result<Outcome, TagError<H::Error>> {
    let refuse = |refusal| Err(TagError::Refused(refusal));
    let record = RecordRef {
        repository: request.repository,
        record_url: request.record_url,
        record_id: request.record_id,
        keeper: request.keeper,
    };
    check_record(host, &record)
        .await
        .map_err(|error| match error {
            CloseError::Refused(refusal) => TagError::Refused(Refusal::Record(refusal)),
            CloseError::Tracker(error) => TagError::Host(error),
        })?;
    if !host
        .has_issue(request.issue)
        .await
        .map_err(TagError::Host)?
    {
        return refuse(Refusal::NoIssue {
            issue: request.issue.0,
        });
    }
    let commit = &request.commit.0;
    if let Some(tagged) = host.read_tag(request.tag).await.map_err(TagError::Host)? {
        return refuse(Refusal::TagExists {
            tag: request.tag.name().to_owned(),
            commit: tagged.commit.0,
        });
    }
    let head = host
        .branch_head(request.work_branch)
        .await
        .map_err(TagError::Host)?;
    match host
        .ancestry(request.commit, &head)
        .await
        .map_err(TagError::Host)?
    {
        Ancestry::Descends => {}
        Ancestry::DoesNotDescend => {
            return refuse(Refusal::NotOnWorkBranch {
                commit: commit.clone(),
                work_branch: request.work_branch.0.clone(),
            });
        }
        Ancestry::UnknownCommit => {
            return refuse(Refusal::UnknownCommit {
                commit: commit.clone(),
            });
        }
    }
    let manifest = RepoPath(MANIFEST.as_bytes().to_vec());
    let Some(text) = host
        .read_text_at(request.commit, &manifest)
        .await
        .map_err(TagError::Host)?
    else {
        return refuse(Refusal::NoManifest {
            commit: commit.clone(),
        });
    };
    let Ok(version) = workspace_version(&text) else {
        return refuse(Refusal::NoWorkspaceVersion {
            commit: commit.clone(),
        });
    };
    if version != request.tag.version() {
        return refuse(Refusal::VersionMismatch {
            tag: request.tag.name().to_owned(),
            version,
            commit: commit.clone(),
        });
    }
    let tag_object = host
        .create_tag(request.tag, request.commit, request.tag.name())
        .await
        .map_err(TagError::Host)?;
    let body = format!(
        "{NOTE_MARKER}\n{KEY}\n\nTagged {} on {commit} of {}, as the annotated tag object {}.\n\n\
         The request: {}\n",
        request.tag, request.work_branch.0, tag_object.0, request.record_url
    );
    match host.post_note(request.issue, &body).await {
        Ok(comment) => Ok(Outcome {
            tag_object,
            comment,
        }),
        Err(source) => Err(TagError::NoteFailed { tag_object, source }),
    }
}
