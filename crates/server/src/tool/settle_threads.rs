//! `mintswarm-server tool settle-threads PR --repo OWNER/NAME --issue N [--address-artefact N]...
//! [--review-artefact N]...`: resolves the settled review threads of pull request PR before its
//! approval is asked, as the keeper, with tokens minted in process, and says which others are
//! open.
//!
//! The rule and the replies are the landing's ([`mintswarm_core::keeper::threads`]): a thread of
//! the bee whose finding an address round answered `fixed`, or that a later review round without
//! findings accepted, gets a reply naming that round and is resolved. The address and review
//! rounds are the artefacts of issue N given by number. The threads are then read again.
//!
//! Before any request it checks the arguments, the keeper's App config (`MSW_KEEPER_CONFIG`) and
//! that a bee config loads, as `tool land` does, and it asks for the same tokens as the same step
//! of `tool land`. It reads no setup file and no project config.
//!
//! It prints one `resolved: THREAD (FINDING)` line per thread it resolved on stdout, and on
//! stderr one line per artefact it skipped, then one `open: THREAD (FINDING, by AUTHOR)` line per
//! thread still open.
//!
//! Exit 0 when no thread is open. Exit 3 when another thread is open, the settled ones resolved
//! all the same. Exit 1 for a failure reaching GitHub or answered by it, or a failed write to
//! stdout. Exit 2 for a bad argument, and for a keeper or bee config refused before any request.
//! A failure is one stderr line, and no token is ever printed.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_core::keeper::land::{KeeperTrackerError, keeper_tracker};
use mintswarm_core::keeper::threads::{Answered, Resolution, resolve_answered};
use mintswarm_core::mint::MintSource;
use mintswarm_core::tracker::github::GitHubTrackerError;
use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::review_threads::finding_of;
use mintswarm_domain::tracker::{ReviewThread, Reviews};
use mintswarm_github::{KeyStoreEnv, KeyStoreError};

use crate::land::token_before_request;
use crate::token::{error_line, split_repo};

/// The exit code of a bad argument or a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure reaching GitHub or answered by it.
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
            Self::Tracker(_) | Self::Write => FAILED,
            _ => REFUSED,
        }
    }
}

/// What a run did.
struct Done {
    resolved: Vec<Answered>,
    /// One line per artefact that could not be used.
    skipped: Vec<String>,
    /// The threads still open.
    open: Vec<ReviewThread>,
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
    let done = match act(request, source, lookup, key_env).await {
        Ok(done) => done,
        Err(error) => return fail(stderr, &error),
    };
    // Nothing more can be done when stderr fails; the exit code still says it.
    for line in &done.skipped {
        let _ = writeln!(stderr, "mintswarm-server {NAME}: {line}");
    }
    for thread in &done.open {
        let finding = thread.first_body.as_deref().and_then(finding_of);
        let _ = writeln!(
            stderr,
            "mintswarm-server {NAME}: open: {} ({}, by {})",
            thread.id,
            finding.as_deref().unwrap_or("no finding"),
            thread
                .first_author
                .as_ref()
                .map_or("unknown", |author| author.0.as_str())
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
    match stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.flush())
    {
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

async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<Done, CommandError> {
    let (owner, name) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    if request.pr == 0 {
        return Err(CommandError::Pr);
    }
    if request.issue == 0 {
        return Err(CommandError::Issue);
    }
    let keeper = keeper_tracker(owner, name, source, lookup, key_env)?;
    let pr = PrNumber(request.pr);
    let pull = keeper.tracker.read_pull(pr.clone()).await?;
    let resolution = Resolution {
        repo: &request.repo,
        issue: IssueNumber(request.issue),
        pr: pr.clone(),
        sha: &pull.head,
        bee: &keeper.bee,
        address: &request.address,
        review: &request.review,
        dry_run: false,
    };
    let mut skipped = Vec::new();
    let resolved = resolve_answered(&keeper.tracker, &resolution, &mut skipped).await?;
    let mut open = keeper.tracker.read_review_threads(pr).await?;
    // A thread this run resolved counts as resolved, also when the read does not show it yet.
    open.retain(|thread| {
        !thread.resolved && !resolved.iter().any(|answer| answer.thread == thread.id)
    });
    Ok(Done {
        resolved,
        skipped,
        open,
    })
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
