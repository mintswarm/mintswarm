//! `mintswarm-server tool land`: land one pull request as the keeper, at the head the maintainer
//! approved, or a glossary PR on the source it cites, through the keeper's land operation
//! ([`mintswarm_core::keeper::land`]), with tokens minted in process for each call.
//!
//! Before anything is minted it checks the arguments, reads the work branch of `--repo` from the
//! project setup file `--setup`, checks the keeper's App config (`MSW_KEEPER_CONFIG`, refused as
//! the other keeper subcommands refuse it) and that a bee config loads, and reads the
//! `tracker.actions.merge` row from `.mintswarm/config.yaml` at `--base` in the git repository
//! of the working directory: the keeper's slug must be among its `apps`. The land operation's
//! check guard skips the suites of those Apps and their runs outside the row's
//! `required_checks`.
//!
//! On success it prints, for a merge, `merged #PR at SHA` and the lines `merge_commit_sha:`,
//! `merged_by:`, `merged_at:` and `closes:` (`#ISSUE` when a body line, trimmed, is exactly
//! `Closes #ISSUE`, else `none`); for a dry run that passed, one line saying nothing was merged.
//! Each thread it resolves, or a dry run would, is one `resolved:` or `would resolve:` line.
//! Each refusal is one `refused:` line on stderr, followed by one saying the PR was not merged.
//!
//! Exit 0 when merged, or when a dry run passed. Exit 1 when a guard refused, the merge call was
//! refused (the kill switch), or reaching GitHub failed or GitHub refused. Exit 2 for a bad
//! argument, an unusable setup file, a refused keeper or bee config, a `--base` naming no
//! revision or no usable config, a keeper slug not in merge.apps, and any other refusal before
//! GitHub is reached. No token is ever printed.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use mintswarm_config::{Action, ActionTrust, load_project_setup, load_repo_config};
use mintswarm_core::keeper::land::{
    self, KeeperTrackerError, LandError, Mode, Outcome, Report, Request as LandRequest,
    TrackerToken, closes, keeper_tracker,
};
use mintswarm_core::mint::MintSource;
use mintswarm_core::tracker::github::GitHubTrackerError;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, TokenError};

use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached, or of an unusable input.
pub const REFUSED: u8 = 2;
/// The exit code of a landing refused by a guard or by GitHub, or of a failure reaching GitHub.
pub const FAILED: u8 = 1;

/// The command's name in its stderr lines.
const NAME: &str = "tool land";

/// What `tool land` is asked to do, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The pull request.
    pub pr: u64,
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The project setup file the work branch is read from.
    pub setup: PathBuf,
    /// The revision whose `.mintswarm/config.yaml` gives the merge row, its `apps` and
    /// `required_checks`, such as `origin/master`.
    pub base: String,
    /// The head the maintainer approved, 40 lowercase hex characters.
    pub sha: String,
    /// The issue the pull request is for; required outside `glossary`.
    pub issue: Option<u64>,
    /// The issue's address artefacts, by number.
    pub address: Vec<u64>,
    /// The issue's review artefacts, by number.
    pub review: Vec<u64>,
    /// Whether the pull request is a glossary PR.
    pub glossary: bool,
    /// Whether to check everything and write nothing.
    pub dry_run: bool,
    /// The wait between reads of a pull request whose mergeability is not known, in seconds.
    pub retry_delay: f64,
    /// The git repository `--base` is read in.
    pub work_dir: PathBuf,
}

/// Why `tool land` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("--sha must be 40 lowercase hex characters")]
    Sha,
    #[error("PR must be a positive number")]
    Pr,
    #[error("--base must name a revision")]
    Base,
    #[error("--issue N is required outside --glossary, a positive number")]
    Issue,
    #[error("--retry-delay must be a number of seconds, not negative")]
    Delay,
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
        source: mintswarm_domain::project::ProjectRecordError,
    },
    #[error("the project setup {} names no repository {repo}", path.display())]
    NoRepository { path: PathBuf, repo: String },
    #[error(transparent)]
    Keeper(#[from] KeeperTrackerError),
    #[error("cannot read .mintswarm/config.yaml at '{base}' in {}", dir.display())]
    ConfigAt { base: String, dir: PathBuf },
    #[error(".mintswarm/config.yaml at '{base}'")]
    Config {
        base: String,
        #[source]
        source: mintswarm_config::Error,
    },
    #[error(
        "the keeper App '{slug}' is not in tracker.actions.merge.apps {apps:?} at '{base}': the \
         land operation acts only as the keeper"
    )]
    NotMergeApp {
        slug: String,
        apps: Vec<String>,
        base: String,
    },
    #[error(transparent)]
    Land(#[from] LandError<GitHubTrackerError>),
    #[error("the lines could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Land(LandError::Tracker(GitHubTrackerError::Token(error)))
                if token_before_request(error) =>
            {
                REFUSED
            }
            Self::Land(_) | Self::Write => FAILED,
            _ => REFUSED,
        }
    }
}

/// Whether a mint failed before any request reached GitHub, as the keeper subcommands class it.
fn token_before_request(error: &TokenError) -> bool {
    matches!(
        error,
        TokenError::NoPermissions
            | TokenError::InvalidName { .. }
            | TokenError::Config(_)
            | TokenError::KeyStore(_)
            | TokenError::Jwt(_)
            | TokenError::Client
    )
}

/// Runs `request` on GitHub at `source` as the keeper, with `lookup` reading the environment and
/// `key_env` the key store's environment, writing the lines the module doc names to `stdout`
/// and `stderr`, and gives the exit code it names.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let (report, closes_issue) = match act(request, source, lookup, key_env).await {
        Ok(done) => done,
        Err(error) => return fail(stderr, &error),
    };
    // Nothing more can be done when stderr fails; the exit code still says it.
    for line in &report.skipped {
        let _ = writeln!(stderr, "mintswarm-server {NAME}: {line}");
    }
    let mut out = String::new();
    let verb = if request.dry_run {
        "would resolve"
    } else {
        "resolved"
    };
    for answer in &report.resolved {
        out.push_str(&format!(
            "{verb}: {} ({})\n",
            answer.thread,
            answer.finding.as_deref().unwrap_or("no finding")
        ));
    }
    let code = match &report.outcome {
        Outcome::Refused(refusals) => {
            for refusal in refusals {
                let _ = writeln!(
                    stderr,
                    "mintswarm-server {NAME}: refused: {}",
                    refusal.detail
                );
            }
            let _ = writeln!(
                stderr,
                "mintswarm-server {NAME}: #{} was not merged",
                request.pr
            );
            FAILED
        }
        Outcome::Passed => {
            out.push_str(&format!(
                "#{} at {} passes every check; nothing merged (--dry-run)\n",
                request.pr, request.sha
            ));
            0
        }
        Outcome::Merged(merged) => {
            let none = || "none".to_owned();
            out.push_str(&format!("merged #{} at {}\n", request.pr, request.sha));
            out.push_str(&format!(
                "merge_commit_sha: {}\n",
                merged
                    .merge_commit
                    .as_ref()
                    .map_or_else(none, |sha| sha.0.clone())
            ));
            out.push_str(&format!(
                "merged_by: {}\n",
                merged
                    .merged_by
                    .as_ref()
                    .map_or_else(none, |by| by.0.clone())
            ));
            out.push_str(&format!(
                "merged_at: {}\n",
                merged.merged_at.clone().unwrap_or_else(none)
            ));
            let closed = closes_issue
                .filter(|issue| closes(&merged.body, &IssueNumber(*issue)))
                .map_or_else(none, |issue| format!("#{issue}"));
            out.push_str(&format!("closes: {closed}\n"));
            0
        }
    };
    match stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => code,
        Err(_) => fail(stderr, &CommandError::Write),
    }
}

fn fail(stderr: &mut impl Write, error: &CommandError) -> u8 {
    // Nothing more can be done when stderr fails too; the exit code still says it.
    let _ = writeln!(stderr, "{}", error_line(NAME, error));
    error.exit_code()
}

/// Whether `sha` is 40 lowercase hex characters.
fn is_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The report, and the issue a merge may close (`None` in glossary mode).
async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<(Report, Option<u64>), CommandError> {
    let (owner, name) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    if request.pr == 0 {
        return Err(CommandError::Pr);
    }
    if !is_sha(&request.sha) {
        return Err(CommandError::Sha);
    }
    if request.base.is_empty() || request.base.starts_with('-') {
        return Err(CommandError::Base);
    }
    let issue = match (request.glossary, request.issue) {
        (true, _) => None,
        (false, Some(issue)) if issue > 0 => Some(issue),
        (false, _) => return Err(CommandError::Issue),
    };
    if !request.retry_delay.is_finite() || request.retry_delay < 0.0 {
        return Err(CommandError::Delay);
    }
    let work_branch = work_branch(request)?;
    let keeper = keeper_tracker(owner, name, source, lookup, key_env)?;
    let merge_row = merge_row(request)?;
    if !merge_row.apps.contains(&keeper.slug) {
        return Err(CommandError::NotMergeApp {
            slug: keeper.slug,
            apps: merge_row.apps,
            base: request.base.clone(),
        });
    }
    let sha = RevId(request.sha.clone());
    let mode = match issue {
        Some(issue) => Mode::Issue {
            issue: IssueNumber(issue),
            address: &request.address,
            review: &request.review,
        },
        None => Mode::Glossary,
    };
    let land_request = LandRequest {
        repo: &request.repo,
        base: &work_branch,
        pr: PrNumber(request.pr),
        sha: &sha,
        mode,
        keeper: &keeper.keeper,
        bee: &keeper.bee,
        merge: &merge_row,
        dry_run: request.dry_run,
        retry_delay: Duration::from_secs_f64(request.retry_delay),
    };
    let report = land::land(
        &keeper.tracker,
        &TrackerToken(&keeper.tracker),
        &land_request,
    )
    .await?;
    Ok((report, issue))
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

/// The `tracker.actions.merge` row of `.mintswarm/config.yaml` at `--base`, read with `git show`
/// in the working directory.
fn merge_row(request: &Request) -> Result<ActionTrust, CommandError> {
    let unreadable = || CommandError::ConfigAt {
        base: request.base.clone(),
        dir: request.work_dir.clone(),
    };
    let shown = Command::new("git")
        .arg("-C")
        .arg(&request.work_dir)
        .arg("show")
        .arg(format!("{}:.mintswarm/config.yaml", request.base))
        .output()
        .map_err(|_| unreadable())?;
    if !shown.status.success() {
        return Err(unreadable());
    }
    let text = String::from_utf8(shown.stdout).map_err(|_| unreadable())?;
    let config = load_repo_config(&text).map_err(|source| CommandError::Config {
        base: request.base.clone(),
        source,
    })?;
    Ok(config.actions().get(Action::Merge).clone())
}
