//! `mintswarm-server tool land`: land one pull request as the keeper, at the head the maintainer
//! approved, or a glossary PR on the source it cites, through the keeper's land operation
//! ([`mintswarm_core::keeper::land`]), with tokens minted in process for each call.
//!
//! With `--judged N` it runs the keeper's judged approval
//! ([`mintswarm_core::keeper::judged`]) instead: it checks the landing decision record, artefact
//! `N` of `--issue`, and the pull request against the judged landing policy, and only when every
//! check holds resolves the answered threads, posts the keeper's approving review and the
//! approval steer, and lands through the same land operation. A steer given after the plan's
//! approval stops it unless the record lists it as it stands with a followed verdict, right up to
//! the merge. The approving review is the one
//! call that mints a token with the reviews permission set, `pull_requests` write and `metadata`
//! read, and only after every check passed on a run that is not a dry run.
//!
//! Before anything is minted it checks the arguments, reads the work branch and required CI
//! checks of `--repo` from the project setup file `--setup`, checks the keeper's App config
//! (`MSW_KEEPER_CONFIG`, refused as the other keeper subcommands refuse it) and that a bee
//! config loads, and loads
//! `.mintswarm/config.yaml` at `--base` in the git repository of the working directory, once:
//! the keeper's slug must be among its `tracker.actions.merge.apps`, and with `--judged` it gives
//! the policy: `approval.landing` in `judged` mode with its threshold, the waived hard
//! triggers and protected paths of `pipeline.landing`, and the folders of
//! `pipeline.experimental_folders`, a change wholly inside which takes the experimental
//! exemption. No config in the worktree or at the head is read. On both paths the land operation's check guard skips the
//! suites of the merge row's Apps and their runs outside the row's `required_checks`.
//!
//! On success it prints, after a judged approval, the lines `approved:` (the review's URL),
//! `approved_at:`, `approved_by:` and `steer:` (the steer's URL), whether or not the merge then
//! went through; for a merge, `merged #PR at SHA` and the lines `merge_commit_sha:`,
//! `merged_by:`, `merged_at:` and `closes:` (`#ISSUE` when a body line, trimmed, is exactly
//! `Closes #ISSUE`, else `none`), then one `head_branch:` line saying what became of the head
//! branch: `deleted`, `kept at SHA` when it is still there after the bounded wait, or
//! `unknown (REASON)` when it could not be read, the reads made with the keeper's read-only
//! repository token, with `contents` and `metadata` read (the merge still stands and exits 0);
//! for a dry run that passed, one line
//! saying nothing was merged.
//! Each thread it resolves, or a dry run would, is one `resolved:` or `would resolve:` line.
//! Each refusal is one `refused:` line on stderr, followed by one saying the PR was not merged.
//! When a rate limit holds back setting `mintswarm/landing` back after a merge that did not happen,
//! one `waiting` line on stderr names the seconds before each wait starts.
//!
//! Exit 0 when merged, or when a dry run passed. Exit 1 when a guard refused, the merge call was
//! refused (the kill switch), or reaching GitHub failed or GitHub refused. Exit 2 for a bad
//! argument, an unusable setup file, a refused keeper or bee config, a `--base` naming no
//! revision or no usable config, a keeper slug not in merge.apps, with `--judged` a config that
//! gives no judged landing policy, outside `--glossary` a `--repo` that the setup names as a
//! source tracker's repository (no issue, steer or landing decision record is read from a source
//! tracker), and any other refusal before GitHub is reached. With `--glossary` on such a
//! `--repo`, a `Source:` that cites an issue's comment, or whose comment as read is not on the
//! pull request it cites, is refused by the land operation's guard, exit 1 with nothing merged,
//! since the source is read from the PR's body; a `Source:` on a pull request's comment that is
//! there lands as before. The record options give `--glossary` such a `--repo`'s handle when the
//! project's record also names it as a code repository, and refuse it otherwise. No token is ever
//! printed.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use mintswarm_config::{Action, RepoConfig, load_project_setup, load_repo_config};
use mintswarm_core::keeper::judged::{
    self, Approval, Policy, PolicyError, Request as JudgedRequest,
};
use mintswarm_core::keeper::land::{
    self, HeadBranch, KeeperTrackerError, LandError, Mode, Outcome, Request as LandRequest,
    TrackerToken, closes,
};
use mintswarm_core::keeper::landing_success::{OnWait, RestoreWait};
use mintswarm_core::keeper::threads::Answered;
use mintswarm_core::mint::MintSource;
use mintswarm_core::tracker::github::GitHubTrackerError;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, TokenError};
use tokio::sync::mpsc;

use crate::records::{HandleError, RecordArgs, RecordError};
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
    /// The landing decision record, an artefact of the issue by number, under which the keeper
    /// approves and lands the pull request in the maintainer's place; requires `issue`.
    pub judged: Option<u64>,
    /// Whether to check everything and write nothing.
    pub dry_run: bool,
    /// The wait between reads of a pull request whose mergeability is not known, in seconds.
    pub retry_delay: f64,
    /// The git repository `--base` is read in.
    pub work_dir: PathBuf,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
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
    #[error("--judged N needs --issue and no --glossary, N a positive number")]
    Judged,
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
    #[error(
        "the project setup {} names {repo} as the source tracker `{tracker}`: tool land reads no \
         issue, steer or landing decision record from a source tracker",
        path.display()
    )]
    SourceTracker {
        path: PathBuf,
        repo: String,
        tracker: String,
    },
    #[error(transparent)]
    Records(#[from] RecordError),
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
    #[error(".mintswarm/config.yaml at '{base}' gives no judged landing policy")]
    Policy {
        base: String,
        #[source]
        source: PolicyError,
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
            Self::Keeper(KeeperTrackerError::Sources(_)) => FAILED,
            _ => REFUSED,
        }
    }
}

/// Whether a mint failed before any request reached GitHub, as the keeper subcommands class it.
pub(crate) fn token_before_request(error: &TokenError) -> bool {
    matches!(
        error,
        TokenError::NoPermissions
            | TokenError::InvalidName { .. }
            | TokenError::OutsideLimit { .. }
            | TokenError::SourceRead { .. }
            | TokenError::ReadOnly { .. }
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
    // The operation's waits are written while they last, not once it has ended.
    let (waits, mut waiting) = mpsc::unbounded_channel();
    let on_wait = |wait: &RestoreWait| {
        let _ = waits.send(wait.clone());
    };
    let done = {
        let act = act(request, source, lookup, key_env, OnWait(&on_wait));
        tokio::pin!(act);
        loop {
            tokio::select! {
                biased;
                Some(wait) = waiting.recv() => wait_line(stderr, &wait),
                done = &mut act => break done,
            }
        }
    };
    let done = match done {
        Ok(done) => done,
        Err(error) => return fail(stderr, &error),
    };
    let Done {
        outcome,
        resolved,
        skipped,
        approval,
        closes: closes_issue,
    } = &done;
    // Nothing more can be done when stderr fails; the exit code still says it.
    for line in skipped {
        let _ = writeln!(stderr, "mintswarm-server {NAME}: {line}");
    }
    let mut out = String::new();
    let verb = if request.dry_run {
        "would resolve"
    } else {
        "resolved"
    };
    for answer in resolved {
        out.push_str(&format!(
            "{verb}: {} ({})\n",
            answer.thread,
            answer.finding.as_deref().unwrap_or("no finding")
        ));
    }
    if let Some(Approval { review, steer }) = approval {
        out.push_str(&format!("approved: {}\n", review.url));
        out.push_str(&format!(
            "approved_at: {}\n",
            review.submitted_at.as_deref().unwrap_or("none")
        ));
        out.push_str(&format!("approved_by: {}\n", review.author.0));
        out.push_str(&format!("steer: {}\n", steer.url));
    }
    let code = match outcome {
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
        Outcome::Merged(landed) => {
            let merged = &landed.pull;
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
            out.push_str(&match &landed.head_branch {
                HeadBranch::Deleted => "head_branch: deleted\n".to_owned(),
                HeadBranch::Kept(sha) => format!("head_branch: kept at {}\n", sha.0),
                HeadBranch::Unknown(error) => format!("head_branch: unknown ({error})\n"),
            });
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

/// One line saying that the operation waits before it sets `mintswarm/landing` back.
fn wait_line(stderr: &mut impl Write, wait: &RestoreWait) {
    let _ = writeln!(
        stderr,
        "mintswarm-server {NAME}: waiting {} s for GitHub's rate limit before setting \
         mintswarm/landing back on #{} at {}; stopping now leaves the check at success",
        wait.secs(),
        wait.pr.0,
        wait.head.0
    );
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

/// What a run did, from the land operation's report or the judged approval's.
struct Done {
    outcome: Outcome,
    resolved: Vec<Answered>,
    skipped: Vec<String>,
    /// The keeper's review and steer, once a judged approval posted them.
    approval: Option<Approval>,
    /// The issue a merge may close (`None` in glossary mode).
    closes: Option<u64>,
}

/// What the run did.
async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    on_wait: OnWait<'_>,
) -> Result<Done, CommandError> {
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
    let judged = match (request.judged, issue) {
        (None, _) => None,
        (Some(number), Some(issue)) if number > 0 => Some((issue, number)),
        (Some(_), _) => return Err(CommandError::Judged),
    };
    if !request.retry_delay.is_finite() || request.retry_delay < 0.0 {
        return Err(CommandError::Delay);
    }
    let (setup, on_source) = repository_setup(request)?;
    let required_ci = setup.required_ci();
    let work_branch = setup.work_branch;
    // A glossary landing may be on a source tracker's repository that is also a code
    // repository; every other landing keeps the records' source refusal.
    let keeper = if request.glossary {
        request
            .records
            .glossary_tracker(owner, name, source, lookup, key_env)
            .await
    } else {
        request
            .records
            .keeper_tracker(owner, name, source, lookup, key_env)
            .await
    }
    .map_err(HandleError::into_command::<CommandError>)?;
    let config = base_config(request)?;
    let merge_row = config.actions().get(Action::Merge);
    if !merge_row.apps.contains(&keeper.slug) {
        return Err(CommandError::NotMergeApp {
            slug: keeper.slug,
            apps: merge_row.apps.clone(),
            base: request.base.clone(),
        });
    }
    let policy = match judged {
        Some(_) => Some(
            Policy::from_config(&config).map_err(|source| CommandError::Policy {
                base: request.base.clone(),
                source,
            })?,
        ),
        None => None,
    };
    let sha = RevId(request.sha.clone());
    if let (Some((issue, record)), Some(policy)) = (judged, &policy) {
        let judged_request = JudgedRequest {
            repo: &request.repo,
            base: &work_branch,
            required_ci: &required_ci,
            pr: PrNumber(request.pr),
            sha: &sha,
            issue: IssueNumber(issue),
            address: &request.address,
            review: &request.review,
            record,
            policy,
            keeper: &keeper.keeper,
            bee: &keeper.bee,
            merge: merge_row,
            dry_run: request.dry_run,
            retry_delay: Duration::from_secs_f64(request.retry_delay),
            on_wait,
        };
        let report = judged::approve_judged(
            &keeper.tracker,
            &TrackerToken(&keeper.tracker),
            &judged_request,
        )
        .await?;
        return Ok(Done {
            outcome: report.outcome,
            resolved: report.resolved,
            skipped: report.skipped,
            approval: report.approval,
            closes: Some(issue),
        });
    }
    let mode = match issue {
        Some(issue) => Mode::Issue {
            issue: IssueNumber(issue),
            address: &request.address,
            review: &request.review,
        },
        None => Mode::Glossary {
            issue_sources: !on_source,
        },
    };
    let land_request = LandRequest {
        repo: &request.repo,
        base: &work_branch,
        required_ci: &required_ci,
        pr: PrNumber(request.pr),
        sha: &sha,
        mode,
        keeper: &keeper.keeper,
        bee: &keeper.bee,
        merge: merge_row,
        dry_run: request.dry_run,
        retry_delay: Duration::from_secs_f64(request.retry_delay),
        on_wait,
    };
    let report = land::land(
        &keeper.tracker,
        &TrackerToken(&keeper.tracker),
        &land_request,
    )
    .await?;
    Ok(Done {
        outcome: report.outcome,
        resolved: report.resolved,
        skipped: report.skipped,
        approval: None,
        closes: issue,
    })
}

/// The setup of `--repo` in the setup file, with its work branch and required CI checks, the
/// repository compared ignoring ASCII case, and whether `--repo` is the locator of one of the
/// record's GitHub source trackers, compared ignoring ASCII case. Outside `--glossary` such a
/// `--repo` is refused: a source tracker's issues, steers and landing decision records are
/// never read. With `--glossary` the land operation then takes no source on an issue.
fn repository_setup(request: &Request) -> Result<(ProjectSetup, bool), CommandError> {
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
    let source = record.trackers().iter().find(|tracker| {
        tracker.role == TrackerRole::Source
            && tracker.kind == Host::Github
            && tracker.locator.eq_ignore_ascii_case(&request.repo)
    });
    if let Some(source) = source
        && !request.glossary
    {
        return Err(CommandError::SourceTracker {
            path: path.clone(),
            repo: request.repo.clone(),
            tracker: source.tracker_key.to_string(),
        });
    }
    record
        .repositories()
        .iter()
        .find(|repository| repository.repository.eq_ignore_ascii_case(&request.repo))
        .map(|repository| (repository.setup.clone(), source.is_some()))
        .ok_or_else(|| CommandError::NoRepository {
            path: path.clone(),
            repo: request.repo.clone(),
        })
}

/// `.mintswarm/config.yaml` at `--base`, read with `git show` in the working directory and
/// loaded.
fn base_config(request: &Request) -> Result<RepoConfig, CommandError> {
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
    load_repo_config(&text).map_err(|source| CommandError::Config {
        base: request.base.clone(),
        source,
    })
}
