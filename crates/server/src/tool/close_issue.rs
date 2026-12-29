//! `mintswarm-server tool close-issue N --repo OWNER/NAME --setup FILE --record-url URL
//! (--delivered-by PR | --superseded-by M)`: the keeper's issue close
//! ([`mintswarm_core::keeper::close_issue`]) for issue N, as the keeper, with tokens minted in
//! process.
//!
//! The record URL must be `https://github.com/OWNER/NAME/issues/M#issuecomment-ID` or
//! `…/pull/M#issuecomment-ID` in `--repo`. Before any request it checks the arguments, reads the
//! work branch of `--repo` from the project setup file, as `tool land` does, and checks the
//! keeper's App config (`MSW_KEEPER_CONFIG`); no bee config is read. Then the close checks the
//! issue, the record (a keeper steer at that URL) and the pull request (merged into the work
//! branch) or the replacing issue, and only then posts the keyed closing note and closes the
//! issue: as completed for `--delivered-by`, as not planned for `--superseded-by`.
//!
//! It prints `closed: #N as completed` or `closed: #N as not_planned`, then `comment: URL`, the
//! closing note's URL; for an issue already closed, one `already closed: #N (REASON)` line, with
//! the issue's state reason or `none`, and nothing written.
//!
//! Exit 0 when closed or already closed. Exit 1 for a refusal, one
//! `mintswarm-server tool close-issue: refused: ` line, and for a failure reaching GitHub or
//! answered by it. Exit 2 for a bad argument, an unusable setup file, a repository the setup does
//! not name, and a keeper config refused before any request. Every failure is one stderr line,
//! and no token is ever printed.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use mintswarm_config::load_project_setup;
use mintswarm_core::keeper::close_issue::{
    CloseError, Closing, Outcome, Request as CloseRequest, close_issue, record_comment,
};
use mintswarm_core::keeper::land::KeeperTrackerError;
use mintswarm_core::mint::MintSource;
use mintswarm_core::tracker::github::GitHubTrackerError;
use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::project::ProjectRecordError;
use mintswarm_domain::tracker::CloseReason;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{KeyStoreEnv, KeyStoreError};

use crate::land::token_before_request;
use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a bad argument, an unusable setup or a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a refused close, or of a failure reaching GitHub or answered by it.
pub const FAILED: u8 = 1;

/// The command's name in its stderr lines.
const NAME: &str = "tool close-issue";

/// What `tool close-issue` is asked to do, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The issue to close.
    pub issue: u64,
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The project setup file the work branch is read from.
    pub setup: PathBuf,
    /// The URL of the keeper's Q&A record that decided the close.
    pub record_url: String,
    /// The merged pull request that delivered the issue.
    pub delivered_by: Option<u64>,
    /// The issue that replaced it.
    pub superseded_by: Option<u64>,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `tool close-issue` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("N must be a positive number")]
    Issue,
    #[error("exactly one of --delivered-by PR and --superseded-by N is needed, a positive number")]
    Closing,
    #[error(
        "--record-url must be https://github.com/{repo}/issues/M#issuecomment-ID or \
         https://github.com/{repo}/pull/M#issuecomment-ID, not '{url}'"
    )]
    RecordUrl { repo: String, url: String },
    #[error("cannot read the project setup {}", path.display())]
    ReadSetup {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the project setup {}", path.display())]
    LoadSetup {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    #[error("the project setup {}", path.display())]
    Record {
        path: PathBuf,
        #[source]
        source: ProjectRecordError,
    },
    #[error("the project setup {} names no repository {repo}", path.display())]
    NoRepository { path: PathBuf, repo: String },
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperTrackerError),
    #[error(transparent)]
    Close(#[from] CloseError<GitHubTrackerError>),
    #[error("the lines could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Close(CloseError::Tracker(GitHubTrackerError::Token(error)))
                if token_before_request(error) =>
            {
                REFUSED
            }
            Self::Close(_) | Self::Write => FAILED,
            Self::Keeper(KeeperTrackerError::Sources(_)) => FAILED,
            _ => REFUSED,
        }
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
    let lines = match outcome {
        Outcome::Closed { reason, comment } => format!(
            "closed: #{} as {}\ncomment: {}\n",
            request.issue,
            reason_name(reason),
            comment.url
        ),
        Outcome::AlreadyClosed { state_reason } => format!(
            "already closed: #{} ({})\n",
            request.issue,
            state_reason.as_deref().unwrap_or("none")
        ),
    };
    match stdout
        .write_all(lines.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => 0,
        Err(_) => fail(stderr, &CommandError::Write),
    }
}

/// The reason's name as GitHub's `state_reason` gives it.
fn reason_name(reason: CloseReason) -> &'static str {
    match reason {
        CloseReason::Completed => "completed",
        CloseReason::NotPlanned => "not_planned",
        CloseReason::Duplicate => "duplicate",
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
    if request.issue == 0 {
        return Err(CommandError::Issue);
    }
    let closing = match (request.delivered_by, request.superseded_by) {
        (Some(pr), None) if pr > 0 => Closing::Delivered { pr: PrNumber(pr) },
        (None, Some(by)) if by > 0 => Closing::Superseded {
            by: IssueNumber(by),
        },
        _ => return Err(CommandError::Closing),
    };
    let (_, record_id) = record_comment(&request.record_url, &request.repo).ok_or_else(|| {
        CommandError::RecordUrl {
            repo: request.repo.clone(),
            url: request.record_url.clone(),
        }
    })?;
    let work_branch = work_branch(request)?;
    let keeper = request
        .records
        .keeper_issue_tracker(owner, name, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let close = CloseRequest {
        issue: &IssueNumber(request.issue),
        repository: &request.repo,
        record_url: &request.record_url,
        record_id,
        closing: &closing,
        work_branch: &work_branch,
        keeper: &keeper.keeper,
    };
    Ok(close_issue(&keeper.tracker, &close).await?)
}

/// The work branch of `--repo` in the setup file, the repository compared ignoring ASCII case.
fn work_branch(request: &Request) -> Result<BranchName, CommandError> {
    let path = &request.setup;
    let text = std::fs::read_to_string(path).map_err(|source| CommandError::ReadSetup {
        path: path.clone(),
        source,
    })?;
    let record = load_project_setup(&text)
        .map_err(|source| CommandError::LoadSetup {
            path: path.clone(),
            source,
        })?
        .into_record()
        .map_err(|source| CommandError::Record {
            path: path.clone(),
            source,
        })?;
    record
        .repositories()
        .iter()
        .find(|repository| repository.repository.eq_ignore_ascii_case(&request.repo))
        .map(|repository| repository.setup.work_branch.clone())
        .ok_or_else(|| CommandError::NoRepository {
            path: path.clone(),
            repo: request.repo.clone(),
        })
}

#[cfg(test)]
mod tests {
    use mintswarm_core::keeper::close_issue::{CloseError, Refusal};
    use mintswarm_core::tracker::github::GitHubTrackerError;

    use super::{CommandError, FAILED, REFUSED};

    #[test]
    fn every_class_has_its_exit_code() {
        let cases = [
            (CommandError::Repo("x".to_owned()), REFUSED),
            (CommandError::Issue, REFUSED),
            (CommandError::Closing, REFUSED),
            (
                CommandError::Close(CloseError::Refused(Refusal::NotMerged { pr: 1 })),
                FAILED,
            ),
            (
                CommandError::Close(CloseError::Tracker(GitHubTrackerError::Unsupported {
                    operation: "x",
                })),
                FAILED,
            ),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
