//! `mintswarm-runner tool ship`: a job's first push, the composite that commits the staged work as
//! the bot, prepares the review inputs, pushes the job branch, opens its draft PR and moves the
//! issue to `in review`, over the single-step tools, under the `ship` step record.
//!
//! ```text
//! ship --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE
//!      --body-file PATH --handoff PATH [--round N] [--refs] [--local-gates --rounds DIR]
//!      [--workflows-write]
//! ```
//!
//! Each flag is given at most once. `--round` (a positive integer, 1 when absent) is the round
//! `save-output` reads a transcript at. `--rounds DIR` is required with `--local-gates` and
//! refused without it. Paths are relative to the working directory. The closing line is
//! `Closes #N`, or `Refs #N` with `--refs`; ship writes it after the body in the commit message
//! and the PR body, so a body file holding a line matching `(?i)^(closes|fixes|resolves) #[0-9]+`
//! is refused.
//!
//! **Before any step**, each of these exits 2 with one `ship: ` line on stderr: a usage error,
//! an `MSW_TOKEN` that holds no installation (`ghs_`) token, a HEAD that is not the symbolic ref
//! `refs/heads/<branch>`, and a body file that is not UTF-8 or holds a closing line. The one
//! token serves every network step: `contents`, `pull_requests` and `issues` write, plus
//! `workflows` with `--workflows-write`. The tool never mints one.
//!
//! **The steps**, in order, as the step record names them; each one completed prints
//! `step <name>: <summary>` on stdout:
//! 1. `worktree`: refuses, naming up to ten paths, an unstaged change, an unmerged path, and an
//!    untracked file outside `.mintswarm/job/` with no `__pycache__` component, from
//!    `git status --porcelain=v1 -z --untracked-files=all`. Global git config is not read, so a
//!    path a global `core.excludesFile` hides is untracked here: only `.gitignore` files and
//!    `info/exclude` hide a path.
//! 2. `commit`: when something is staged, `tool commit` with the title, the body and the closing
//!    line, which formats the staged files with the configured `pipeline.gates.format` commands
//!    and commits them as the bot; nothing staged is nothing to do.
//! 3. `fetch`: fetches the work branch from GitHub with the token and sets
//!    `refs/remotes/origin/<work branch>` to it. Ship never rebases: a real conflict with the work
//!    branch goes to a separate rebase round.
//! 4. `vcs-json`: writes `.mintswarm/job/inputs/vcs.json` with the one merge base of HEAD and
//!    `origin/<work branch>`.
//! 5. `handoff`: copies a `--handoff` file whose first byte is `#` to
//!    `.mintswarm/job/outputs/handoff.md`, or saves it there with `save-output --round N`.
//! 6. `base-config`: writes `.mintswarm/config.yaml` at `origin/<work branch>` to
//!    `.mintswarm/job/inputs/base-config.yaml`, checked with [`load_repo_config`], and its
//!    `pipeline.gates.run` to `.mintswarm/job/inputs/gates.json`.
//! 7. `gates`: with `--local-gates`, `report-gates --clean`, `run-gates`, the verdict, which stops
//!    the run on failure, and `report-gates --config` with the base config; without it, nothing:
//!    the gates are left to CI.
//! 8. `keep-gates`: with `--local-gates`, writes `.mintswarm/job/outputs/gates.md` from the CTRF
//!    report and keeps the round under `--rounds` as the next `gates-K` at HEAD, unless the newest
//!    kept round is at HEAD already; without it, nothing.
//! 9. `push`: `tool push` of the branch.
//! 10. `pr`: opens the draft PR with the body and the closing line, or finds the branch's open
//!     one.
//! 11. `handoff-artefact`: publishes the handoff as the issue's `Handoff` artefact.
//! 12. `review-inputs`: moves `.mintswarm/job/inputs/artefacts` to `.mintswarm/job/held/`, then
//!     writes `.mintswarm/job/inputs/diff.patch` from `msw-vcs diff --job`.
//! 13. `pipeline-state`: rewrites the first `**Status:** …;` of the issue's `Pipeline state`
//!     artefact to `Reviewing, round 1 (PR #N);` and appends one history row dated today (UTC),
//!     unless the artefact already has it.
//! 14. `state`: `tool field state set "in review"`, with the config at `origin/<work branch>`.
//!
//! Dependency inputs are no step: the session produces them after ship, which neither produces
//! nor reads them.
//!
//! **Exits.** 0 when every step completed. 1 only for a failing gates verdict, which stops the
//! run before the push. 2 for any other failure, the composed tools' refusals included, with
//! `ship: stopped at step <name> (exit N)` on stderr after the failing tool's or ship's own line.
//!
//! **Resume.** The record is `.mintswarm/job/steps/ship.json` ([`step_record`]): a rerun with HEAD
//! unchanged resumes at the failed step, so a fresh token after an authentication failure picks up
//! there. When something is staged, ship removes the record before the first step, so a rerun
//! after a fix (above all after a failing verdict) starts from `worktree` and commits it. Every
//! step reads its inputs again from the repository, the job files and GitHub, and is safe to
//! repeat.
//!
//! **Criterion 9.** The tool's own logic runs no script under `.mintswarm/dogfood/`. The
//! configured commands it runs through the composed tools, the `pipeline.gates.format` commands
//! of `tool commit`, the gate commands of `run-gates` and the converters of `report-gates`, are
//! configuration, not its own logic. The module starts no process of its own: git runs through
//! [`GitStore`] and the composed tools.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_config::load_repo_config;
use mintswarm_domain::ctrf::{REPORT_PATH, Report, Status};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::plane::Credential;
use mintswarm_domain::records::RoundKind;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::vcs::{BranchName, RefOrId, Remote, RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::Value;
use tokio::runtime::Runtime;

use super::artefact;
use super::atomic_write;
use super::commit;
use super::field;
use super::keep_round::{self, Refusal};
use super::msw_vcs::{self, VCS_JSON};
use super::pr;
use super::push::{self, BRANCH_PREFIX};
use super::report_gates::{self, ConverterOutput};
use super::run_gates::{self, Env};
use super::save_output;
use super::step_record::{self, STEPS_DIR, Step, StepKey};
use super::tracker::{self, read_token, reads, split_repo};
use crate::exec::gate_slots::SLOT_ROOT;
use crate::exec::git::{Checkout, GitError, GitStore};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool ship --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --body-file PATH --handoff PATH [--round N] [--refs] [--local-gates --rounds DIR] [--workflows-write]";

/// The flags that take a value.
const VALUED: [&str; 9] = [
    "--repo",
    "--issue",
    "--branch",
    "--work-branch",
    "--title",
    "--body-file",
    "--handoff",
    "--round",
    "--rounds",
];

/// The flags that take none.
const SWITCHES: [&str; 3] = ["--refs", "--local-gates", "--workflows-write"];

/// The flags a run needs.
const REQUIRED: [&str; 7] = [
    "--repo",
    "--issue",
    "--branch",
    "--work-branch",
    "--title",
    "--body-file",
    "--handoff",
];

/// The variable the token is read from.
const TOKEN_VAR: &str = "MSW_TOKEN";

/// The repository config, as the work branch holds it.
const CONFIG: &str = ".mintswarm/config.yaml";
/// The job's directory, relative to the checkout's top.
const JOB_DIR: &str = ".mintswarm/job/";
/// The issue document.
const ISSUE_DOC: &str = ".mintswarm/job/inputs/issue.md";
/// The base config the gates and their reports read.
const BASE_CONFIG: &str = ".mintswarm/job/inputs/base-config.yaml";
/// The gates input.
const GATES_JSON: &str = ".mintswarm/job/inputs/gates.json";
/// The review inputs moved aside before review.
const ARTEFACTS: &str = ".mintswarm/job/inputs/artefacts";
/// Where they are moved to.
const HELD_ARTEFACTS: &str = ".mintswarm/job/held/artefacts";
/// The job's patch for review.
const DIFF_PATCH: &str = ".mintswarm/job/inputs/diff.patch";
/// The saved handoff.
const HANDOFF: &str = ".mintswarm/job/outputs/handoff.md";
/// The gates summary the kept round carries.
const GATES_MD: &str = ".mintswarm/job/outputs/gates.md";

/// The artefact names ship writes.
const HANDOFF_ARTEFACT: &str = "Handoff";
const STATE_ARTEFACT: &str = "Pipeline state";
/// The Status line's opening.
const STATUS: &str = "**Status:** ";
/// The state value a completed run sets.
const IN_REVIEW: &str = "in review";

/// At most this many paths are named per refusal.
const SHOWN: usize = 10;
/// A gate's message in `gates.md` is cut to this many characters.
const MESSAGE_CHARS: usize = 2000;

/// What ship needs besides its command line, which the binary and the tests set differently.
pub(crate) struct Settings<'a> {
    /// The API the GitHub steps send to.
    pub api_base: &'a str,
    /// Where the gate slots live.
    pub slot_root: &'a Path,
    /// Whether `run-gates` prunes the build.
    pub prune: bool,
    /// Where a configured report converter's output goes.
    pub converter_output: ConverterOutput<'a>,
    /// The remote fetched from and pushed to in place of GitHub: the tests' `file://` remote.
    pub remote_url: Option<&'a str>,
    /// The clock the history row's date and the kept round read.
    pub clock: &'a dyn Fn() -> SystemTime,
}

/// Runs `tool ship` with the arguments after it, in the working directory `cwd`, reading the
/// environment through `env` and sending to the API at `api_base`: gate slots under
/// [`SLOT_ROOT`], the build pruned, converter output on stderr, GitHub as the remote and the
/// system clock.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let converter_output = || Stdio::from(std::io::stderr());
    let settings = Settings {
        api_base,
        slot_root: Path::new(SLOT_ROOT),
        prune: true,
        converter_output: &converter_output,
        remote_url: None,
        clock: &SystemTime::now,
    };
    run_with(argv, cwd, env, &settings, stdout, stderr)
}

/// [`run`] with `settings`.
pub(crate) fn run_with(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    settings: &Settings<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let prepared = parse(argv, cwd).and_then(|args| prepare(args, cwd, env));
    let (args, top, body) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "ship: {unusable}");
            return Err(unusable);
        }
    };
    let runtime = match tracker::runtime() {
        Ok(runtime) => runtime,
        Err(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "ship: {unusable}");
            return Err(unusable);
        }
    };
    let mut ship = Ship {
        args,
        top,
        body,
        env,
        settings,
        runtime,
        out: stdout,
        err: stderr,
    };
    let mut steps: Vec<Step<'_, Ship<'_>>> = steps()
        .into_iter()
        .map(|(name, work)| Step::new(name, move |ship: &mut Ship<'_>| ship.finish(name, work)))
        .collect();
    // The driver writes only when it stops, right before it returns, so its lines are held and
    // written after it, in the order they were made.
    let mut driver = Vec::new();
    let top = ship.top.clone();
    let outcome =
        step_record::run_in_checkout(&top, StepKey::Ship, &mut steps, &mut ship, &mut driver);
    let _ = ship.err.write_all(&driver);
    let _ = ship.out.flush();
    outcome
}

/// A step's work: a summary for its `step` line, or why it stopped.
type StepResult = Result<String, Stop>;

/// Why a step stopped.
enum Stop {
    /// The gates verdict failed: exit 1.
    Verdict,
    /// Ship's own failure, printed on a `ship: ` line: exit 2.
    Failed(String),
    /// A composed tool's failure, which the tool printed: exit 2.
    Tool(String),
}

/// A ship failure from `message`.
fn failed<T>(message: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Failed(message.into()))
}

/// A git adapter error as a ship failure.
fn git(error: GitError) -> Stop {
    Stop::Failed(error.to_string())
}

/// One step's work on the context.
type StepWork<'a> = fn(&mut Ship<'a>) -> StepResult;

/// The steps, in order, with the record's names.
fn steps<'a>() -> [(&'static str, StepWork<'a>); 14] {
    [
        ("worktree", Ship::worktree),
        ("commit", Ship::commit),
        ("fetch", Ship::fetch),
        ("vcs-json", Ship::vcs_json),
        ("handoff", Ship::handoff),
        ("base-config", Ship::base_config),
        ("gates", Ship::gates),
        ("keep-gates", Ship::keep_gates),
        ("push", Ship::push),
        ("pr", Ship::pr),
        ("handoff-artefact", Ship::handoff_artefact),
        ("review-inputs", Ship::review_inputs),
        ("pipeline-state", Ship::pipeline_state),
        ("state", Ship::state),
    ]
}

/// The checked command line.
struct Args {
    repo: String,
    issue: u64,
    branch: String,
    work: String,
    title: String,
    body_file: PathBuf,
    handoff: PathBuf,
    round: u32,
    refs: bool,
    rounds: Option<PathBuf>,
    workflows_write: bool,
}

impl Args {
    /// The closing line: `Closes #N`, or `Refs #N` with `--refs`.
    fn closing(&self) -> String {
        let word = if self.refs { "Refs" } else { "Closes" };
        format!("{word} #{}", self.issue)
    }
}

/// The command line `argv`, its paths resolved against `cwd`.
fn parse(argv: &[OsString], cwd: &Path) -> Result<Args, String> {
    let mut values: BTreeMap<&str, String> = BTreeMap::new();
    let mut switches: BTreeSet<&str> = BTreeSet::new();
    let mut rest = argv.iter();
    while let Some(arg) = rest.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| format!("arguments must be UTF-8; {USAGE}"))?;
        if let Some(switch) = SWITCHES.iter().find(|switch| **switch == arg) {
            if !switches.insert(switch) {
                return Err(format!("{arg} given twice; {USAGE}"));
            }
            continue;
        }
        let flag = VALUED
            .iter()
            .find(|flag| **flag == arg)
            .ok_or_else(|| format!("unknown argument {arg:?}; {USAGE}"))?;
        let value = rest
            .next()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("{arg} needs a value; {USAGE}"))?;
        if values.insert(flag, value.to_owned()).is_some() {
            return Err(format!("{arg} given twice; {USAGE}"));
        }
    }
    let missing: Vec<&str> = REQUIRED
        .iter()
        .copied()
        .filter(|flag| !values.contains_key(flag))
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing {}; {USAGE}", missing.join(", ")));
    }
    let value = |flag: &str| values.get(flag).cloned().unwrap_or_default();
    let repo = value("--repo");
    split_repo(&repo)?;
    let issue = positive(&value("--issue"), "--issue")?;
    let branch = value("--branch");
    if !branch.starts_with(BRANCH_PREFIX) || !BranchName::is_valid(&branch) {
        return Err(format!(
            "--branch must be a valid {BRANCH_PREFIX}* branch: {branch:?}"
        ));
    }
    let work = value("--work-branch");
    if !BranchName::is_valid(&work) || work == branch {
        return Err(format!(
            "--work-branch must be a valid branch other than --branch: {work:?}"
        ));
    }
    let round = match values.get("--round") {
        None => 1,
        Some(text) => u32::try_from(positive(text, "--round")?)
            .map_err(|_| format!("--round must be at most {}", u32::MAX))?,
    };
    let local_gates = switches.contains("--local-gates");
    let rounds = values.get("--rounds").map(|dir| cwd.join(dir));
    if local_gates != rounds.is_some() {
        return Err(format!(
            "--rounds goes with --local-gates, and only with it; {USAGE}"
        ));
    }
    Ok(Args {
        repo,
        issue,
        branch,
        work,
        title: value("--title"),
        body_file: cwd.join(value("--body-file")),
        handoff: cwd.join(value("--handoff")),
        round,
        refs: switches.contains("--refs"),
        rounds,
        workflows_write: switches.contains("--workflows-write"),
    })
}

/// `text` as a positive decimal integer, for `flag`.
fn positive(text: &str, flag: &str) -> Result<u64, String> {
    let refused = || format!("{flag} must be a positive decimal integer: {text:?}");
    if !text.starts_with(|c: char| matches!(c, '1'..='9'))
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(refused());
    }
    text.parse().map_err(|_| refused())
}

/// The checks before any step, and the record drop: the arguments, the checkout's top and the
/// body.
fn prepare(args: Args, cwd: &Path, env: Env<'_>) -> Result<(Args, PathBuf, String), String> {
    env(TOKEN_VAR)
        .and_then(|token| token.into_string().ok())
        .filter(|token| token.starts_with("ghs_"))
        .ok_or_else(|| {
            format!(
                "{TOKEN_VAR} holds no installation token: mint one with contents, pull_requests \
                 and issues write first"
            )
        })?;
    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err("not in a repository".to_owned()),
        Err(error) => return Err(error.to_string()),
    };
    let symbolic = checkout
        .worktree_output(["symbolic-ref", "-q", "HEAD"], None, b"")
        .map_err(|error| error.to_string())?;
    let expected = format!("refs/heads/{}", args.branch);
    if !symbolic.status.success() || symbolic.stdout.trim_ascii_end() != expected.as_bytes() {
        return Err(format!("HEAD is not {expected}: check out the job branch"));
    }
    let shown = args.body_file.display();
    let bytes =
        fs::read(&args.body_file).map_err(|error| format!("cannot read {shown}: {error}"))?;
    let body = String::from_utf8(bytes).map_err(|_| format!("{shown} is not UTF-8"))?;
    if let Some(line) = body.lines().find(|line| closing_line(line)) {
        return Err(format!(
            "{shown} names its closing issue ({line:?}): ship adds the one closing line"
        ));
    }
    if staged(&checkout)? {
        let record = StepKey::Ship.record_path(&checkout.top.join(STEPS_DIR));
        match fs::remove_file(&record) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot remove {}: {error}", record.display())),
        }
    }
    Ok((args, checkout.top, body))
}

/// Whether `line` matches `(?i)^(closes|fixes|resolves) #[0-9]+`.
fn closing_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    ["closes #", "fixes #", "resolves #"].iter().any(|word| {
        lower
            .strip_prefix(word)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// Whether the index differs from HEAD.
fn staged(checkout: &Checkout) -> Result<bool, String> {
    let output = checkout
        .worktree_output(["diff", "--cached", "--quiet"], None, b"")
        .map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(format!(
            "git diff --cached failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// A tool's exit code as a step result: 0 completes it, anything else stops the run with exit 2.
fn tool_code(name: &str, code: i32) -> Result<(), Stop> {
    if code == 0 {
        Ok(())
    } else {
        Err(Stop::Tool(format!("{name} exited {code}")))
    }
}

/// A composed tool's outcome as a step result: [`Verdict::Hit`] stops the run with exit 2 too.
fn tool_outcome(name: &str, outcome: Outcome) -> Result<(), Stop> {
    match outcome {
        Ok(Verdict::Clean) => Ok(()),
        Ok(Verdict::Hit) => Err(Stop::Tool(format!("{name} refused"))),
        Err(unusable) => Err(Stop::Tool(format!("{name}: {unusable}"))),
    }
}

/// `paths` named, at most [`SHOWN`] of them.
fn listing(paths: &[String]) -> String {
    let mut shown: Vec<&str> = paths.iter().take(SHOWN).map(String::as_str).collect();
    let more = paths.len().saturating_sub(SHOWN);
    let more_text = format!("and {more} more");
    if more > 0 {
        shown.push(&more_text);
    }
    shown.join(", ")
}

/// The context the steps share.
struct Ship<'a> {
    args: Args,
    top: PathBuf,
    body: String,
    env: Env<'a>,
    settings: &'a Settings<'a>,
    runtime: Runtime,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

impl Ship<'_> {
    /// Runs `work` as the step `name`, printing its `step` line or its failure.
    fn finish(&mut self, name: &str, work: fn(&mut Self) -> StepResult) -> Outcome {
        match work(self) {
            Ok(summary) => {
                let _ = writeln!(self.out, "step {name}: {summary}");
                let _ = self.out.flush();
                Ok(Verdict::Clean)
            }
            Err(Stop::Verdict) => Ok(Verdict::Hit),
            Err(Stop::Failed(message)) => {
                let unusable = Unusable::new(message);
                let _ = writeln!(self.err, "ship: {unusable}");
                Err(unusable)
            }
            Err(Stop::Tool(message)) => Err(Unusable::new(message)),
        }
    }

    /// `relative` under the checkout's top.
    fn path(&self, relative: &str) -> PathBuf {
        self.top.join(relative)
    }

    /// The checkout, opened afresh.
    fn checkout(&self) -> Result<Checkout, Stop> {
        GitStore::open_checkout(&self.top).map_err(git)
    }

    /// The commit `refs/remotes/origin/<work branch>` names.
    fn work_head(&self, checkout: &Checkout) -> Result<RevId, Stop> {
        let work = &self.args.work;
        checkout
            .store
            .branch_commit(&format!("refs/remotes/origin/{work}"))
            .map_err(git)?
            .map_or_else(
                || {
                    failed(format!(
                        "no refs/remotes/origin/{work}: the fetch step sets it"
                    ))
                },
                Ok,
            )
    }

    /// The commit HEAD names.
    fn head(checkout: &Checkout) -> Result<RevId, Stop> {
        checkout
            .head
            .clone()
            .map_or_else(|| failed("HEAD names no commit"), Ok)
    }

    /// Writes `bytes` to `relative` under the top through [`atomic_write`], creating its parent.
    fn write(&self, relative: &str, bytes: &[u8]) -> Result<(), Stop> {
        let path = self.path(relative);
        let written = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| atomic_write::write(&path, bytes));
        written.map_err(|error| Stop::Failed(format!("cannot write {relative}: {error}")))
    }

    /// The token, as the GitHub clients take it.
    fn token(&self) -> Result<mintswarm_github::Token, Stop> {
        read_token(self.env).map_err(Stop::Failed)
    }

    /// The PR body: the body, a blank line and the closing line.
    fn pr_body(&self) -> String {
        format!("{}\n\n{}\n", self.body.trim_end(), self.args.closing())
    }

    /// The branch's open PR, opened when there is none: its number.
    fn open_pr(&self) -> Result<u64, Stop> {
        let token = self.token()?;
        self.runtime
            .block_on(pr::open(
                &self.args.repo,
                &BranchName(self.args.branch.clone()),
                &BranchName(self.args.work.clone()),
                &self.args.title,
                &self.pr_body(),
                &[],
                token,
                self.settings.api_base,
            ))
            .map_err(|error| Stop::Failed(format!("pr: {error}")))
    }

    /// Step 1: refuses unstaged changes, unmerged paths and untracked files outside the job.
    fn worktree(&mut self) -> StepResult {
        let checkout = self.checkout()?;
        let output = checkout
            .worktree_output(
                ["status", "--porcelain=v1", "-z", "--untracked-files=all"],
                None,
                b"",
            )
            .map_err(git)?;
        if !output.status.success() {
            return failed(format!(
                "git status failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let status = read_status(&output.stdout);
        let named = |paths: &[Vec<u8>]| -> Vec<String> {
            paths
                .iter()
                .map(|path| String::from_utf8_lossy(path).into_owned())
                .collect()
        };
        if !status.unmerged.is_empty() {
            return failed(format!(
                "resolve these unmerged paths first: {}",
                listing(&named(&status.unmerged))
            ));
        }
        if !status.unstaged.is_empty() {
            return failed(format!(
                "these paths have unstaged changes; stage them or put them back: {}",
                listing(&named(&status.unstaged))
            ));
        }
        if !status.untracked.is_empty() {
            return failed(format!(
                "these untracked files are outside {JOB_DIR}: stage, ignore or remove them: {}",
                listing(&named(&status.untracked))
            ));
        }
        Ok(format!("{} staged", status.staged))
    }

    /// Step 2: commits the staged work as the bot.
    fn commit(&mut self) -> StepResult {
        let checkout = self.checkout()?;
        if !staged(&checkout).map_err(Stop::Failed)? {
            return Ok("nothing staged".to_owned());
        }
        let argv: Vec<OsString> = [
            "-m",
            &self.args.title,
            "-m",
            self.body.trim_end(),
            "-m",
            &self.args.closing(),
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let code = commit::run(&argv, &self.top, self.env, &mut self.err);
        tool_code("commit", code)?;
        let head = Self::head(&self.checkout()?)?;
        Ok(format!("committed {}", head.0))
    }

    /// Step 3: fetches the work branch and sets `origin/<work branch>` to it; never rebases.
    fn fetch(&mut self) -> StepResult {
        let mut checkout = self.checkout()?;
        if self.settings.remote_url.is_some() {
            checkout.store.allow_file_remote();
        }
        let url = self.settings.remote_url.map_or_else(
            || format!("https://github.com/{}.git", self.args.repo),
            str::to_owned,
        );
        let token = (self.env)(TOKEN_VAR)
            .and_then(|token| token.into_string().ok())
            .unwrap_or_default();
        let cred = Credential {
            token,
            expires_at: String::new(),
            permissions: Vec::new(),
        };
        let remote = Remote {
            name: "github".to_owned(),
            url,
        };
        let work = &self.args.work;
        let report = checkout
            .store
            .fetch(
                &remote,
                &[RefOrId::Ref(format!("refs/heads/{work}"))],
                Some(&cred),
            )
            .map_err(git)?;
        let Some(fetched) = report.refs.first() else {
            return failed(format!("the fetch of {work} brought no commit"));
        };
        let id = fetched.id.0.clone();
        let tracking = format!("refs/remotes/origin/{work}");
        let output = checkout
            .worktree_output(["update-ref", tracking.as_str(), id.as_str()], None, b"")
            .map_err(git)?;
        if !output.status.success() {
            return failed(format!(
                "cannot set {tracking}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(format!("origin/{work} at {id}"))
    }

    /// Step 4: writes `vcs.json` with the one merge base of HEAD and `origin/<work branch>`.
    fn vcs_json(&mut self) -> StepResult {
        let checkout = self.checkout()?;
        let head = Self::head(&checkout)?;
        let work = self.work_head(&checkout)?;
        let bases = checkout.store.merge_bases(&head, &work).map_err(git)?;
        let [base] = bases.as_slice() else {
            return failed(format!(
                "HEAD and origin/{} have {} merge bases, not one",
                self.args.work,
                bases.len()
            ));
        };
        let text = format!("{{\"base\": \"{}\"}}\n", base.0);
        self.write(VCS_JSON, text.as_bytes())?;
        Ok(format!("base {}", base.0))
    }

    /// Step 5: saves the handoff document.
    fn handoff(&mut self) -> StepResult {
        let source = &self.args.handoff;
        let shown = source.display().to_string();
        let bytes = fs::read(source)
            .map_err(|error| Stop::Failed(format!("cannot read {shown}: {error}")))?;
        if bytes.first() == Some(&b'#') {
            self.write(HANDOFF, &bytes)?;
            return Ok(format!("copied {shown}"));
        }
        let destination = self.path(HANDOFF);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                Stop::Failed(format!("cannot create {}: {error}", parent.display()))
            })?;
        }
        let operands: Vec<OsString> = vec![
            "--round".into(),
            self.args.round.to_string().into(),
            source.into(),
            destination.into(),
        ];
        let outcome = save_output::run(&operands, &mut self.out, &mut self.err);
        tool_outcome("save-output", outcome)?;
        Ok(format!("saved from {shown}"))
    }

    /// Step 6: writes the work branch's config and its gates.
    fn base_config(&mut self) -> StepResult {
        let checkout = self.checkout()?;
        let work = self.work_head(&checkout)?;
        let bytes = checkout
            .store
            .read_blob(&work, &RepoPath(CONFIG.as_bytes().to_vec()))
            .map_err(git)?
            .map_or_else(
                || failed(format!("no {CONFIG} at origin/{}", self.args.work)),
                Ok,
            )?;
        let text = String::from_utf8(bytes)
            .map_err(|_| Stop::Failed(format!("{CONFIG} at the work branch is not UTF-8")))?;
        let config = load_repo_config(&text)
            .map_err(|error| Stop::Failed(format!("{CONFIG} at the work branch: {error}")))?;
        self.write(BASE_CONFIG, text.as_bytes())?;
        let gates = config
            .value()
            .pointer("/pipeline/gates/run")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let count = gates.as_array().map_or(0, Vec::len);
        let mut json = serde_json::to_string_pretty(&serde_json::json!({ "gates": gates }))
            .map_err(|error| Stop::Failed(format!("cannot write {GATES_JSON}: {error}")))?;
        json.push('\n');
        self.write(GATES_JSON, json.as_bytes())?;
        Ok(format!("{count} gates from origin/{}", self.args.work))
    }

    /// Step 7: the local gates round and its verdict, with `--local-gates` only.
    fn gates(&mut self) -> StepResult {
        if self.args.rounds.is_none() {
            return Ok("left to CI".to_owned());
        }
        let converter = self.settings.converter_output;
        let clean = report_gates::run(
            &["--clean".into()],
            &self.top,
            converter,
            &mut self.out,
            &mut self.err,
        );
        tool_code("report-gates --clean", clean)?;
        let slots = self.settings.slot_root;
        let prune = self.settings.prune;
        let ran = run_gates::run(
            &[],
            &self.top,
            self.env,
            slots,
            prune,
            &mut self.out,
            &mut self.err,
        );
        if ran == 2 {
            return Err(Stop::Tool("run-gates exited 2".to_owned()));
        }
        let verdict = run_gates::run(
            &["--verdict".into()],
            &self.top,
            self.env,
            slots,
            prune,
            &mut self.out,
            &mut self.err,
        );
        match verdict {
            0 => {}
            1 => return Err(Stop::Verdict),
            code => return Err(Stop::Tool(format!("run-gates --verdict exited {code}"))),
        }
        let config: OsString = self.path(BASE_CONFIG).into();
        let reported = report_gates::run(
            &["--config".into(), config],
            &self.top,
            converter,
            &mut self.out,
            &mut self.err,
        );
        tool_code("report-gates", reported)?;
        Ok("passed".to_owned())
    }

    /// Step 8: writes `gates.md` and keeps the gates round, with `--local-gates` only.
    fn keep_gates(&mut self) -> StepResult {
        let Some(rounds) = self.args.rounds.clone() else {
            return Ok("left to CI".to_owned());
        };
        let checkout = self.checkout()?;
        let head = Self::head(&checkout)?;
        let summary = self.gates_summary(&checkout)?;
        self.write(GATES_MD, summary.as_bytes())?;
        let kept = kept_rounds(&rounds)?;
        if let Some(newest) = kept.last()
            && round_head(&rounds.join(format!("gates-{newest}"))).as_deref() == Some(&head.0)
        {
            return Ok(format!("gates-{newest} already kept at {}", head.0));
        }
        let request = keep_round::Request {
            kind: RoundKind::Gates,
            round: u32::try_from(kept.last().map_or(1, |newest| newest + 1)).unwrap_or(u32::MAX),
            head: head.0.clone(),
            rounds: rounds.clone(),
            no_address: false,
        };
        match keep_round::keep_round(&request, &self.top, (self.settings.clock)()) {
            Ok(kept) => {
                for warning in &kept.warnings {
                    let _ = writeln!(self.err, "keep-round: {warning}");
                }
                Ok(format!("kept {} at {}", kept.path.display(), head.0))
            }
            Err(Refusal::AlreadyKept(path)) if round_head(&path).as_deref() == Some(&head.0) => {
                Ok(format!("{} already kept at {}", path.display(), head.0))
            }
            Err(Refusal::AlreadyKept(path)) => failed(format!(
                "{} is already kept at another commit",
                path.display()
            )),
            Err(Refusal::Unusable(unusable)) => failed(format!("keep-round: {unusable}")),
        }
    }

    /// The text of `gates.md`, from the CTRF report.
    fn gates_summary(&self, checkout: &Checkout) -> Result<String, Stop> {
        let bytes = fs::read(self.path(REPORT_PATH))
            .map_err(|error| Stop::Failed(format!("cannot read {REPORT_PATH}: {error}")))?;
        let report: Report = serde_json::from_slice(&bytes)
            .map_err(|_| Stop::Failed(format!("{REPORT_PATH} is not a CTRF report")))?;
        let title = fs::read_to_string(self.path(ISSUE_DOC))
            .ok()
            .and_then(|text| text.lines().next().map(str::to_owned))
            .map(|line| line.strip_prefix("# ").unwrap_or(&line).to_owned())
            .filter(|line| !line.trim().is_empty())
            .unwrap_or_else(|| self.args.title.clone());
        let summary = &report.results.summary;
        let mut text = format!(
            "# Gates: {title}\n\n{} of {} gates passed\n",
            summary.passed, summary.tests
        );
        for test in &report.results.tests {
            if test.status == Status::Passed {
                continue;
            }
            let status = serde_json::to_value(test.status)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            text.push_str(&format!("\n## {}: {status}\n", test.name));
            if let Some(message) = &test.message {
                let cut: String = message.chars().take(MESSAGE_CHARS).collect();
                text.push_str(&format!("\n{cut}\n"));
            }
        }
        let modified = checkout
            .worktree_output(["status", "--porcelain", "--untracked-files=no"], None, b"")
            .map_err(git)?;
        if modified.status.success() && !modified.stdout.trim_ascii().is_empty() {
            text.push_str("\n## Modified tracked files\n\n");
            for line in String::from_utf8_lossy(&modified.stdout).lines() {
                text.push_str(&format!("- `{line}`\n"));
            }
        }
        Ok(text)
    }

    /// Step 9: pushes the branch.
    fn push(&mut self) -> StepResult {
        let mut args = vec![
            self.args.branch.clone(),
            "--repo".to_owned(),
            self.args.repo.clone(),
            "--work-branch".to_owned(),
            self.args.work.clone(),
        ];
        if self.args.workflows_write {
            args.push("--workflows-write".to_owned());
        }
        let argv: Vec<OsString> = args.into_iter().map(OsString::from).collect();
        let outcome = push::run_with(
            &argv,
            &self.top,
            self.env,
            self.settings.remote_url,
            &mut self.out,
            &mut self.err,
        );
        tool_outcome("push", outcome)?;
        Ok(format!("pushed {}", self.args.branch))
    }

    /// Step 10: opens the draft PR, or finds the branch's open one.
    fn pr(&mut self) -> StepResult {
        let number = self.open_pr()?;
        Ok(format!("PR #{number}"))
    }

    /// Step 11: publishes the handoff as the `Handoff` artefact.
    fn handoff_artefact(&mut self) -> StepResult {
        let body = fs::read_to_string(self.path(HANDOFF))
            .map_err(|error| Stop::Failed(format!("cannot read {HANDOFF}: {error}")))?;
        let token = self.token()?;
        let url = self
            .runtime
            .block_on(artefact::publish(
                &self.args.repo,
                IssueNumber(self.args.issue),
                HANDOFF_ARTEFACT,
                &body,
                token,
                self.settings.api_base,
            ))
            .map_err(|error| Stop::Failed(format!("artefact: {error}")))?;
        Ok(url)
    }

    /// Step 12: moves the review inputs aside and writes the job's patch.
    fn review_inputs(&mut self) -> StepResult {
        let source = self.path(ARTEFACTS);
        let target = self.path(HELD_ARTEFACTS);
        let moved = match (exists(&source), exists(&target)) {
            (true, false) => {
                let renamed = target
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| fs::rename(&source, &target));
                renamed.map_err(|error| {
                    Stop::Failed(format!(
                        "cannot move {ARTEFACTS} to {HELD_ARTEFACTS}: {error}"
                    ))
                })?;
                "moved"
            }
            (false, true) => "already moved",
            (false, false) => "nothing to move",
            (true, true) => {
                return failed(format!(
                    "both {ARTEFACTS} and {HELD_ARTEFACTS} exist: remove the one that is stale"
                ));
            }
        };
        let (mut patch, mut errors) = (Vec::new(), Vec::new());
        let code = msw_vcs::run(
            &["diff".into(), "--job".into()],
            &self.top,
            &mut patch,
            &mut errors,
        );
        let _ = self.err.write_all(&errors);
        if code != 0 {
            return Err(Stop::Tool(format!("msw-vcs diff --job exited {code}")));
        }
        self.write(DIFF_PATCH, &patch)?;
        Ok(format!("review inputs {moved}; wrote {DIFF_PATCH}"))
    }

    /// Step 13: updates the `Pipeline state` artefact.
    fn pipeline_state(&mut self) -> StepResult {
        let number = self.open_pr()?;
        let (owner, name) = split_repo(&self.args.repo).map_err(Stop::Failed)?;
        let issue = self.args.issue;
        let token = self.token()?;
        let reads = reads(self.settings.api_base, owner, name).map_err(Stop::Failed)?;
        let text = self.runtime.block_on(async {
            let listed = reads
                .list_artifacts(&token, IssueNumber(issue))
                .await
                .map_err(|error| format!("cannot list the artefacts: {error}"))?;
            let mut named = listed
                .iter()
                .filter(|summary| summary.name == STATE_ARTEFACT);
            let found = match (named.next(), named.next()) {
                (Some(found), None) => found,
                (None, _) => {
                    return Err(format!(
                        "issue {} has no {STATE_ARTEFACT:?} artefact",
                        issue
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "issue {issue} has more than one {STATE_ARTEFACT:?} artefact"
                    ));
                }
            };
            reads
                .read_artifact(&token, IssueNumber(issue), found.number)
                .await
                .map(|artefact| artefact.body)
                .map_err(|error| format!("cannot read {STATE_ARTEFACT:?}: {error}"))
        });
        let text = text.map_err(Stop::Failed)?;
        let secs = (self.settings.clock)()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let date = format_utc_seconds(secs);
        let gates = if self.args.rounds.is_some() {
            "local gates passed"
        } else {
            "gates left to CI"
        };
        let updated = pipeline_state(&text, number, date.get(..10).unwrap_or(&date), gates)
            .map_or_else(
                || failed(format!("{STATE_ARTEFACT:?} has no {STATUS}…; line")),
                Ok,
            )?;
        let token = self.token()?;
        self.runtime
            .block_on(artefact::publish(
                &self.args.repo,
                IssueNumber(issue),
                STATE_ARTEFACT,
                &updated,
                token,
                self.settings.api_base,
            ))
            .map_err(|error| Stop::Failed(format!("artefact: {error}")))?;
        Ok(format!("Reviewing, round 1 (PR #{number})"))
    }

    /// Step 14: sets the issue's state to `in review`.
    fn state(&mut self) -> StepResult {
        let checkout = self.checkout()?;
        let base = self.work_head(&checkout)?;
        let argv: Vec<OsString> = [
            "state",
            "set",
            IN_REVIEW,
            "--issue",
            &self.args.issue.to_string(),
            "--base",
            &base.0,
            "--repo",
            &self.args.repo,
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let outcome = self.runtime.block_on(field::set(
            &argv,
            &self.top,
            self.env,
            self.settings.api_base,
            &mut self.out,
            &mut self.err,
        ));
        tool_outcome("field", outcome)?;
        Ok(IN_REVIEW.to_owned())
    }
}

/// Whether anything, a dangling symbolic link included, is at `path`.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The numbers of the `gates-N` rounds kept under `rounds`, in ascending order; none when the
/// directory is not there.
fn kept_rounds(rounds: &Path) -> Result<Vec<u64>, Stop> {
    let entries = match fs::read_dir(rounds) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return failed(format!("cannot read {}: {error}", rounds.display()));
        }
    };
    let mut numbers: Vec<u64> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let digits = name.as_bytes().strip_prefix(b"gates-")?;
            let digits = std::str::from_utf8(digits).ok()?;
            positive(digits, "").ok()
        })
        .collect();
    numbers.sort_unstable();
    Ok(numbers)
}

/// The commit the kept round at `dir` names in its `round.json`, if it can be read.
fn round_head(dir: &Path) -> Option<String> {
    let bytes = fs::read(dir.join("round.json")).ok()?;
    let record: Value = serde_json::from_slice(&bytes).ok()?;
    record.get("head")?.as_str().map(str::to_owned)
}

/// The worktree's state, from `git status --porcelain=v1 -z`.
#[derive(Debug, Default, PartialEq, Eq)]
struct WorktreeStatus {
    /// How many tracked entries are staged.
    staged: usize,
    /// Tracked paths with unstaged changes.
    unstaged: Vec<Vec<u8>>,
    /// Unmerged paths.
    unmerged: Vec<Vec<u8>>,
    /// Untracked paths outside the job directory with no `__pycache__` component.
    untracked: Vec<Vec<u8>>,
}

/// The unmerged status pairs.
const UNMERGED: [&[u8]; 7] = [b"DD", b"AU", b"UD", b"UA", b"DU", b"AA", b"UU"];

/// Reads `git status --porcelain=v1 -z` output: each record is `XY PATH`, and a rename or copy
/// record is followed by its original path, which is read and dropped with it.
fn read_status(output: &[u8]) -> WorktreeStatus {
    let mut status = WorktreeStatus::default();
    let mut records = output.split(|byte| *byte == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        if record.len() < 4 {
            continue;
        }
        let (xy, path) = (&record[..2], record[3..].to_vec());
        if matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C') {
            records.next();
        }
        match xy {
            b"??" => {
                if !allowed_untracked(&path) {
                    status.untracked.push(path);
                }
            }
            b"!!" => {}
            _ if UNMERGED.contains(&xy) => status.unmerged.push(path),
            _ => {
                if xy[0] != b' ' {
                    status.staged += 1;
                }
                if xy[1] != b' ' {
                    status.unstaged.push(path);
                }
            }
        }
    }
    status
}

/// Whether an untracked `path` is allowed: under the job directory, or with a `__pycache__`
/// component.
fn allowed_untracked(path: &[u8]) -> bool {
    path.starts_with(JOB_DIR.as_bytes())
        || path
            .split(|byte| *byte == b'/')
            .any(|part| part == b"__pycache__")
}

/// `text`, the Pipeline state, with its first Status line saying `Reviewing, round 1 (PR #pr);`
/// and one history row for the first push, unless a line already records it; `None` when it has
/// no `**Status:** …;` line.
fn pipeline_state(text: &str, pr: u64, date: &str, gates: &str) -> Option<String> {
    let start = text.find(STATUS)?;
    let line_end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    let semicolon = start + text[start..line_end].find(';')?;
    let mut updated = format!(
        "{}{STATUS}Reviewing, round 1 (PR #{pr});{}",
        &text[..start],
        &text[semicolon + 1..]
    );
    let marker = format!("draft PR #{pr}; review round 1 dispatched");
    if !updated.contains(&marker) {
        updated = format!(
            "{}\n| {date} | Implemented; committed by the runner; {gates}; pushed; {marker} |\n",
            updated.trim_end_matches('\n')
        );
    }
    Some(updated)
}

#[cfg(test)]
mod tests;
