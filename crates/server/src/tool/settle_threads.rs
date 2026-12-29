//! `mintswarm-server tool settle-threads PR --repo OWNER/NAME --issue N [--address-artefact N]...
//! [--review-artefact N]...`: resolves the settled review threads of pull request PR before its
//! approval is asked, as the keeper, with tokens minted in process, and says which others are
//! open.
//!
//! The rule and the replies are the landing's ([`mintswarm_core::keeper::threads`]): a thread of
//! the bee whose finding an address round answered `fixed`, or that a later review round without
//! findings accepted, gets a reply naming that round and is resolved. The address and review
//! rounds are the artefacts of issue N given by number. A thread anyone but our own Apps commented
//! in after its first comment is left open. The threads are then read again.
//!
//! PR must be open, with a head branch `mintswarm/N-…` in the repository: any other is refused
//! before an artefact or a thread is read.
//!
//! Before any request it checks the arguments, the keeper's App config (`MSW_KEEPER_CONFIG`) and
//! that a bee config loads, as `tool land` does, and it asks for the same tokens as the same step
//! of `tool land`. It reads no setup file and no project config.
//!
//! It prints one `resolved: THREAD (FINDING)` line per thread it resolved on stdout, and on
//! stderr one line per artefact it skipped, then one `open: THREAD (FINDING, by AUTHOR)` line per
//! thread still open, with `, held by a later comment` before the closing bracket for a thread of
//! the bee that no round settles: someone else commented in it, or it is too long to be read
//! whole. Only a person's resolution closes that one. When a thread write or the second thread read fails, the lines of the
//! threads resolved and the artefacts skipped before it are printed all the same.
//!
//! Exit 0 when no thread is open. Exit 3 when another thread is open, the settled ones resolved
//! all the same. Exit 1 for a pull request that is not open or not issue N's, one `refused: `
//! line, for a failure reaching GitHub or answered by it, or for a failed write to stdout. Exit 2 for a bad argument, and for a keeper or bee config refused before any request.
//! A failure is one stderr line, and no token is ever printed.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_core::keeper::checks::linked_issue;
use mintswarm_core::keeper::land::KeeperTrackerError;
use mintswarm_core::keeper::threads::{Answered, Resolution, resolve_answered};
use mintswarm_core::mint::MintSource;
use mintswarm_core::tracker::github::GitHubTrackerError;
use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::review_threads::{finding_of, is_bee, objected};
use mintswarm_domain::tracker::{PullDetail, ReviewThread, Reviews};
use mintswarm_github::{KeyStoreEnv, KeyStoreError};

use crate::land::token_before_request;
use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a bad argument or a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a refused pull request, or of a failure reaching GitHub or answered by it.
pub const FAILED: u8 = 1;
/// The exit code when a thread that is not settled is open.
pub const OPEN: u8 = 3;

/// The command's name in its stderr lines.
const NAME: &str = "tool settle-threads";

/// What `tool settle-threads` is asked to do, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The pull request.
    pub pr: u64,
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The issue the pull request is for.
    pub issue: u64,
    /// The issue's address artefacts, by number.
    pub address: Vec<u64>,
    /// The issue's review artefacts, by number.
    pub review: Vec<u64>,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `tool settle-threads` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("PR must be a positive number")]
    Pr,
    #[error("--issue must be a positive number")]
    Issue,
    #[error("refused: #{0} is not open")]
    NotOpen(u64),
    #[error("refused: the head branch of #{pr} is not a branch of #{issue} in {repo}")]
    ForeignIssue { pr: u64, issue: u64, repo: String },
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperTrackerError),
    #[error(transparent)]
    Tracker(#[from] GitHubTrackerError),
    #[error("the lines could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Tracker(GitHubTrackerError::Token(error)) if token_before_request(error) => {
                REFUSED
            }
            Self::NotOpen(_) | Self::ForeignIssue { .. } | Self::Tracker(_) | Self::Write => FAILED,
            Self::Keeper(KeeperTrackerError::Sources(_)) => FAILED,
            _ => REFUSED,
        }
    }
}

/// What a run did, up to its failure when it failed.
#[derive(Default)]
struct Done {
    resolved: Vec<Answered>,
    /// One line per artefact that could not be used.
    skipped: Vec<String>,
    /// The threads still open.
    open: Vec<Open>,
}

/// A thread still open.
struct Open {
    thread: ReviewThread,
    /// Whether it is a thread of the bee that a later comment keeps every round from settling.
    held: bool,
}

/// Runs `request` on GitHub at `source` as the keeper, with `lookup` reading the environment and
/// `key_env` the key store's environment, writing the lines the module doc names to `stdout` and
/// `stderr`, and gives the exit code it names.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let mut done = Done::default();
    let outcome = act(request, source, lookup, key_env, &mut done).await;
    // Nothing more can be done when stderr fails; the exit code still says it.
    for line in &done.skipped {
        let _ = writeln!(stderr, "mintswarm-server {NAME}: {line}");
    }
    for Open { thread, held } in &done.open {
        let finding = thread.first_body.as_deref().and_then(finding_of);
        let _ = writeln!(
            stderr,
            "mintswarm-server {NAME}: open: {} ({}, by {}{})",
            thread.id,
            finding.as_deref().unwrap_or("no finding"),
            thread
                .first_author
                .as_ref()
                .map_or("unknown", |author| author.0.as_str()),
            if *held {
                ", held by a later comment"
            } else {
                ""
            }
        );
    }
    let mut out = String::new();
    for answer in &done.resolved {
        out.push_str(&format!(
            "resolved: {} ({})\n",
            answer.thread,
            answer.finding.as_deref().unwrap_or("no finding")
        ));
    }
    let written = stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.flush());
    if let Err(error) = outcome {
        return fail(stderr, &error);
    }
    match written {
        Ok(()) if done.open.is_empty() => 0,
        Ok(()) => OPEN,
        Err(_) => fail(stderr, &CommandError::Write),
    }
}

fn fail(stderr: &mut impl Write, error: &CommandError) -> u8 {
    // Nothing more can be done when stderr fails too; the exit code still says it.
    let _ = writeln!(stderr, "{}", error_line(NAME, error));
    error.exit_code()
}

/// Refuses a pull request that is not open, or whose head branch is not one of `issue` in `repo`.
fn check_pull(pull: &PullDetail, repo: &str, issue: u64) -> Result<(), CommandError> {
    if pull.state != "open" {
        return Err(CommandError::NotOpen(pull.number.0));
    }
    let in_repo = pull
        .head_repo
        .as_ref()
        .is_some_and(|head| head.eq_ignore_ascii_case(repo));
    if in_repo && linked_issue(&pull.branch) == Some(IssueNumber(issue)) {
        return Ok(());
    }
    Err(CommandError::ForeignIssue {
        pr: pull.number.0,
        issue,
        repo: repo.to_owned(),
    })
}

async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    done: &mut Done,
) -> Result<(), CommandError> {
    let (owner, name) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    if request.pr == 0 {
        return Err(CommandError::Pr);
    }
    if request.issue == 0 {
        return Err(CommandError::Issue);
    }
    let keeper = request
        .records
        .keeper_tracker(owner, name, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let pr = PrNumber(request.pr);
    let pull = keeper.tracker.read_pull(pr.clone()).await?;
    check_pull(&pull, &request.repo, request.issue)?;
    let resolution = Resolution {
        repo: &request.repo,
        issue: IssueNumber(request.issue),
        pr: pr.clone(),
        sha: &pull.head,
        bee: &keeper.bee,
        keeper: &keeper.keeper,
        address: &request.address,
        review: &request.review,
        dry_run: false,
    };
    let Done {
        resolved, skipped, ..
    } = done;
    resolve_answered(&keeper.tracker, &resolution, resolved, skipped).await?;
    let mut open = keeper.tracker.read_review_threads(pr).await?;
    // A thread this run resolved counts as resolved, also when the read does not show it yet.
    open.retain(|thread| {
        !thread.resolved && !resolved.iter().any(|answer| answer.thread == thread.id)
    });
    done.open = open
        .into_iter()
        .map(|thread| Open {
            held: thread
                .first_author
                .as_ref()
                .is_some_and(|author| is_bee(author, &keeper.bee))
                && objected(&thread, &[&keeper.bee, &keeper.keeper]),
            thread,
        })
        .collect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use mintswarm_core::tracker::github::GitHubTrackerError;

    use super::{CommandError, FAILED, REFUSED};

    #[test]
    fn every_class_has_its_exit_code() {
        let cases = [
            (CommandError::Repo("x".to_owned()), REFUSED),
            (CommandError::Pr, REFUSED),
            (CommandError::Issue, REFUSED),
            (CommandError::NotOpen(1), FAILED),
            (
                CommandError::ForeignIssue {
                    pr: 1,
                    issue: 2,
                    repo: "x/y".to_owned(),
                },
                FAILED,
            ),
            (
                CommandError::Tracker(GitHubTrackerError::Unsupported { operation: "x" }),
                FAILED,
            ),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
