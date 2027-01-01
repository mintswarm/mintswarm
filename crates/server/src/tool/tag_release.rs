//! `mintswarm-server tool tag-release TAG --commit SHA --issue N --repo OWNER/NAME
//! (--config PATH | --project-setup PATH) --setup FILE --record-url URL`: the keeper's release
//! tag ([`mintswarm_core::keeper::release_tag`]), the annotated tag `vX.Y.Z[-pre]` on a commit of
//! the work branch, made as the keeper with tokens minted in process.
//!
//! Before anything is minted it checks that TAG is `v` and a SemVer version with no build
//! metadata, that `--commit` is a full commit id, that N is 1 or more, and that the record URL is
//! `https://github.com/OWNER/NAME/issues/M#issuecomment-ID` or `…/pull/M#issuecomment-ID` in
//! `--repo`. It reads the work branch of `--repo` from the project setup file, as `tool
//! close-issue` does, and builds the keeper's client once the records resolve `--repo`: the
//! keeper's App config (`MSW_KEEPER_CONFIG`) is checked first, and the bee configs are then read
//! only for the client's own logins, a missing or unloadable one skipped and refusing nothing.
//!
//! The tag then checks the record (a keeper steer at that URL), the issue N, the tag's absence,
//! that the work branch's head is the commit or descends from it, and that the root `Cargo.toml`
//! at the commit has the workspace version TAG names, and only then creates the tag object and
//! its ref and posts the keyed result note on N. Creating the ref starts the release workflow.
//!
//! It prints `tagged: TAG on SHA`, `tag: OBJECT`, the annotated tag object, and `comment: URL`,
//! the note's URL.
//!
//! Exit 0 when tagged. Exit 1 for a refusal, one `mintswarm-server tool tag-release: refused: `
//! line, for a failure reaching GitHub or answered by it, and for a note that failed after the
//! tag was made, whose line names the tag, the commit and the tag object. Exit 2 for a bad
//! argument, an unusable setup file, a repository the setup or the records do not name, and a
//! keeper config or token refused before any request. Every failure is one stderr line, and no
//! token is ever printed.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use mintswarm_core::keeper::close_issue::record_comment;
use mintswarm_core::keeper::release_tag::{Outcome, Request as TagRequest, TagError, tag_release};
use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::release::ReleaseTag;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};
use crate::tool::{WorkBranchError, work_branch};

/// The exit code of a bad argument, an unusable setup or a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a refused tag, of a failure reaching GitHub or answered by it, and of a note
/// that failed after the tag was made.
pub const FAILED: u8 = 1;

/// The command's name in its stderr lines.
const NAME: &str = "tool tag-release";

/// What `tool tag-release` is asked to do, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The tag to create, `vX.Y.Z` or `vX.Y.Z-pre`.
    pub tag: String,
    /// The commit to tag, a full commit id.
    pub commit: String,
    /// The issue the result note goes on.
    pub issue: u64,
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The project setup file the work branch is read from.
    pub setup: PathBuf,
    /// The URL of the keeper's Q&A record of the maintainer's request.
    pub record_url: String,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `tool tag-release` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("TAG must be vX.Y.Z or vX.Y.Z-PRE, a SemVer version with no build metadata, not '{0}'")]
    Tag(String),
    #[error("--commit must be a full commit id, not '{0}'")]
    Commit(String),
    #[error("--issue must be a positive number")]
    Issue,
    #[error(
        "--record-url must be https://github.com/{repo}/issues/M#issuecomment-ID or \
         https://github.com/{repo}/pull/M#issuecomment-ID, not '{url}'"
    )]
    RecordUrl { repo: String, url: String },
    #[error(transparent)]
    WorkBranch(#[from] WorkBranchError),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error(transparent)]
    Tagging(TagError<KeeperError>),
    #[error(
        "{tag} was tagged on {commit} as the annotated tag object {}, but its note could not \
         be posted; a run again is refused as an existing tag",
        tag_object.0
    )]
    NoteFailed {
        tag: String,
        commit: String,
        tag_object: RevId,
        #[source]
        source: Box<KeeperError>,
    },
    #[error("the lines could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Keeper(error) | Self::Tagging(TagError::Host(error)) => keeper_code(error),
            Self::Tagging(_) | Self::NoteFailed { .. } | Self::Write => FAILED,
            _ => REFUSED,
        }
    }
}

/// [`REFUSED`] for a keeper error before any request, [`FAILED`] otherwise.
fn keeper_code(error: &KeeperError) -> u8 {
    if error.before_request() {
        REFUSED
    } else {
        FAILED
    }
}

/// Runs `request` on GitHub at `source` as the keeper, with `lookup` reading the environment and
/// `key_env` the key store's environment, writing the lines the module doc names to `stdout`, or
/// one line to `stderr`, and gives the exit code it names.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let outcome = match act(request, source, lookup, key_env).await {
        Ok(outcome) => outcome,
        Err(error) => return fail(stderr, &error),
    };
    let lines = format!(
        "tagged: {} on {}\ntag: {}\ncomment: {}\n",
        request.tag, request.commit, outcome.tag_object.0, outcome.comment.url
    );
    match stdout
        .write_all(lines.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => 0,
        Err(_) => fail(stderr, &CommandError::Write),
    }
}

fn fail(stderr: &mut impl Write, error: &CommandError) -> u8 {
    // Nothing more can be done when stderr fails too; the exit code still says it.
    let _ = writeln!(stderr, "{}", error_line(NAME, error));
    error.exit_code()
}

async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<Outcome, CommandError> {
    let (owner, name) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    let tag =
        ReleaseTag::parse(&request.tag).ok_or_else(|| CommandError::Tag(request.tag.clone()))?;
    if !is_commit_id(&request.commit) {
        return Err(CommandError::Commit(request.commit.clone()));
    }
    if request.issue == 0 {
        return Err(CommandError::Issue);
    }
    let (_, record_id) = record_comment(&request.record_url, &request.repo).ok_or_else(|| {
        CommandError::RecordUrl {
            repo: request.repo.clone(),
            url: request.record_url.clone(),
        }
    })?;
    let work_branch = work_branch(&request.setup, &request.repo)?;
    let keeper = request
        .records
        .keeper_client(owner, name, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let commit = RevId(request.commit.clone());
    let tagging = TagRequest {
        tag: &tag,
        commit: &commit,
        issue: &IssueNumber(request.issue),
        repository: &request.repo,
        record_url: &request.record_url,
        record_id,
        work_branch: &work_branch,
        keeper: keeper.bot(),
    };
    tag_release(&keeper, &tagging)
        .await
        .map_err(|error| match error {
            TagError::NoteFailed { tag_object, source } => CommandError::NoteFailed {
                tag: request.tag.clone(),
                commit: request.commit.clone(),
                tag_object,
                source: Box::new(source),
            },
            other => CommandError::Tagging(other),
        })
}

#[cfg(test)]
mod tests {
    use mintswarm_core::keeper::release_tag::{Refusal, TagError};
    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::ids::RevId;

    use super::{CommandError, FAILED, REFUSED};

    #[test]
    fn every_class_has_its_exit_code() {
        let cases = [
            (CommandError::Repo("x".to_owned()), REFUSED),
            (CommandError::Tag("0.1.0".to_owned()), REFUSED),
            (CommandError::Commit("abc".to_owned()), REFUSED),
            (CommandError::Issue, REFUSED),
            (
                CommandError::Tagging(TagError::Refused(Refusal::NoIssue { issue: 1 })),
                FAILED,
            ),
            (
                CommandError::Tagging(TagError::Host(KeeperError::Read(RepoReadError::InvalidRev))),
                REFUSED,
            ),
            (
                CommandError::Tagging(TagError::Host(KeeperError::Read(
                    RepoReadError::Inaccessible,
                ))),
                FAILED,
            ),
            (
                CommandError::NoteFailed {
                    tag: "v0.1.0".to_owned(),
                    commit: "a".repeat(40),
                    tag_object: RevId("b".repeat(40)),
                    source: Box::new(KeeperError::Read(RepoReadError::Inaccessible)),
                },
                FAILED,
            ),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
