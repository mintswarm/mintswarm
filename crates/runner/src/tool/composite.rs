//! What the composites, [`ship`](super::ship) and [`address`](super::address), share: their
//! settings, the step context and its driver, the flag parser and the checks before any step, and
//! the steps both run, each parameterised where the two differ. Each composite keeps only its
//! command line, its step list and its own steps.
//!
//! The module starts no process of its own: git runs through [`GitStore`] and the composed tools,
//! and [`git`] only turns a [`GitError`] into a [`Stop`].

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mintswarm_config::IN_REVIEW;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ctrf::{REPORT_PATH, Report, Status};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::records::RoundKind;
use mintswarm_domain::vcs::{BranchName, RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter;
use mintswarm_rules::output::{Fault, capture_transcript, check_expected};
use serde_json::Value;
use tokio::runtime::Runtime;

use super::artefact;
use super::atomic_write;
use super::commit;
use super::field;
use super::keep_round::{self, Refusal};
use super::msw_vcs::{self, VCS_JSON};
use super::project_setup;
use super::push::{self, BRANCH_PREFIX};
use super::report_gates::{self, ConverterOutput};
use super::run_gates::{self, Env};
use super::save_output;
use super::step_record::{self, STEPS_DIR, Step, StepKey};
use super::tracker::{self, TOKEN_VAR, read_token, split_repo};
use crate::exec::git::{Checkout, GitError, GitStore};

/// The job's directory, relative to the checkout's top.
pub(crate) const JOB_DIR: &str = ".mintswarm/job/";
/// The issue document.
const ISSUE_DOC: &str = ".mintswarm/job/inputs/issue.md";
/// The base config the gates and their reports read.
pub(crate) const BASE_CONFIG: &str = ".mintswarm/job/inputs/base-config.yaml";
/// The gates input.
pub(crate) const GATES_JSON: &str = ".mintswarm/job/inputs/gates.json";
/// The job's patch for review.
pub(crate) const DIFF_PATCH: &str = ".mintswarm/job/inputs/diff.patch";
/// The gates summary the kept round carries.
const GATES_MD: &str = ".mintswarm/job/outputs/gates.md";

/// At most this many paths are named per refusal.
const SHOWN: usize = 10;
/// A gate's message in `gates.md` is cut to this many characters.
const MESSAGE_CHARS: usize = 2000;

/// What a composite needs besides its command line, which the binary and the tests set
/// differently.
pub(crate) struct Settings<'a> {
    /// The API the GitHub steps send to.
    pub api_base: &'a str,
    /// The runner's work directory, whose `runner.yaml` sets the gate slots.
    pub work_dir: &'a Path,
    /// Where the gate slots live.
    pub slot_root: &'a Path,
    /// The cargo program `run-gates` runs cargo-sweep with; `None` turns the cargo sweep off.
    pub cargo_sweep: Option<&'a OsStr>,
    /// Where a configured report converter's output goes.
    pub converter_output: ConverterOutput<'a>,
    /// The remote fetched from and pushed to in place of GitHub: the tests' `file://` remote.
    pub remote_url: Option<&'a str>,
    /// The clock the history row's date and the kept round read.
    pub clock: &'a dyn Fn() -> SystemTime,
}

/// A step's work: a summary for its `step` line, or why it stopped.
pub(crate) type StepResult = Result<String, Stop>;

/// Why a step stopped.
pub(crate) enum Stop {
    /// The gates verdict failed: exit 1.
    Verdict,
    /// The composite's own failure, printed on a line headed by its name: exit 2.
    Failed(String),
    /// A composed tool's failure, which the tool printed: exit 2.
    Tool(String),
}

/// A composite's own failure from `message`.
pub(crate) fn failed<T>(message: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Failed(message.into()))
}

/// A git adapter error as a composite's own failure.
pub(crate) fn git(error: GitError) -> Stop {
    Stop::Failed(error.to_string())
}

/// A tool's exit code as a step result: 0 completes it, anything else stops the run with exit 2.
pub(crate) fn tool_code(name: &str, code: i32) -> Result<(), Stop> {
    if code == 0 {
        Ok(())
    } else {
        Err(Stop::Tool(format!("{name} exited {code}")))
    }
}

/// A composed tool's outcome as a step result: [`Verdict::Hit`] stops the run with exit 2 too.
pub(crate) fn tool_outcome(name: &str, outcome: Outcome) -> Result<(), Stop> {
    match outcome {
        Ok(Verdict::Clean) => Ok(()),
        Ok(Verdict::Hit) => Err(Stop::Tool(format!("{name} refused"))),
        Err(unusable) => Err(Stop::Tool(format!("{name}: {unusable}"))),
    }
}

/// `paths` named, at most [`SHOWN`] of them.
pub(crate) fn listing(paths: &[String]) -> String {
    let mut shown: Vec<&str> = paths.iter().take(SHOWN).map(String::as_str).collect();
    let more = paths.len().saturating_sub(SHOWN);
    let more_text = format!("and {more} more");
    if more > 0 {
        shown.push(&more_text);
    }
    shown.join(", ")
}

/// `text` as a positive decimal integer, for `flag`.
pub(crate) fn positive(text: &str, flag: &str) -> Result<u64, String> {
    let refused = || format!("{flag} must be a positive decimal integer: {text:?}");
    if !text.starts_with(|c: char| matches!(c, '1'..='9'))
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(refused());
    }
    text.parse().map_err(|_| refused())
}

/// A composite's flags, as [`parse_flags`] read them.
pub(crate) struct Flags {
    values: BTreeMap<&'static str, String>,
    switches: BTreeSet<&'static str>,
}

impl Flags {
    /// The value of `flag`, if given.
    pub(crate) fn get(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    /// The value of a required `flag`; empty only when it is not in the required list.
    pub(crate) fn value(&self, flag: &str) -> String {
        self.get(flag).unwrap_or_default().to_owned()
    }

    /// Whether the switch `flag` was given.
    pub(crate) fn has(&self, flag: &str) -> bool {
        self.switches.contains(flag)
    }
}

/// The flags of a command line.
pub(crate) struct FlagSpec<'a> {
    /// The flags that take a value.
    pub valued: &'a [&'static str],
    /// The flags that take none.
    pub switches: &'a [&'static str],
    /// The flags a run needs.
    pub required: &'a [&'static str],
    /// The usage line, appended to every refusal.
    pub usage: &'a str,
}

/// Reads `argv` by `spec`: each flag at most once, a valued flag followed by a non-empty value,
/// and every required flag given. An argument that is no flag of `spec` goes to `other`, which
/// takes it, refuses it, or leaves it to be refused as unknown.
pub(crate) fn parse_flags(
    argv: &[OsString],
    spec: &FlagSpec<'_>,
    other: &mut dyn FnMut(&str) -> Result<bool, String>,
) -> Result<Flags, String> {
    let usage = spec.usage;
    let mut values: BTreeMap<&'static str, String> = BTreeMap::new();
    let mut switches: BTreeSet<&'static str> = BTreeSet::new();
    let mut rest = argv.iter();
    while let Some(arg) = rest.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| format!("arguments must be UTF-8; {usage}"))?;
        if let Some(switch) = spec.switches.iter().find(|switch| **switch == arg) {
            if !switches.insert(switch) {
                return Err(format!("{arg} given twice; {usage}"));
            }
            continue;
        }
        let Some(flag) = spec.valued.iter().find(|flag| **flag == arg) else {
            if other(arg)? {
                continue;
            }
            return Err(format!("unknown argument {arg:?}; {usage}"));
        };
        let value = rest
            .next()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("{arg} needs a value; {usage}"))?;
        if values.insert(flag, value.to_owned()).is_some() {
            return Err(format!("{arg} given twice; {usage}"));
        }
    }
    let missing: Vec<&str> = spec
        .required
        .iter()
        .copied()
        .filter(|flag| !values.contains_key(flag))
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing {}; {usage}", missing.join(", ")));
    }
    Ok(Flags { values, switches })
}

/// The flags both composites take, checked.
pub(crate) struct Common {
    pub repo: String,
    pub issue: u64,
    pub branch: String,
    pub work: String,
    pub title: String,
    pub rounds: Option<PathBuf>,
    pub workflows_write: bool,
}

/// The flags both composites take, from `flags`: `--repo`, `--issue`, `--branch`,
/// `--work-branch`, `--title`, `--local-gates` with `--rounds` (resolved against `cwd`), and
/// `--workflows-write`.
pub(crate) fn common(flags: &Flags, cwd: &Path, usage: &str) -> Result<Common, String> {
    let repo = flags.value("--repo");
    split_repo(&repo)?;
    let issue = positive(&flags.value("--issue"), "--issue")?;
    let branch = flags.value("--branch");
    if !branch.starts_with(BRANCH_PREFIX) || !BranchName::is_valid(&branch) {
        return Err(format!(
            "--branch must be a valid {BRANCH_PREFIX}* branch: {branch:?}"
        ));
    }
    let work = flags.value("--work-branch");
    if !BranchName::is_valid(&work) || work == branch {
        return Err(format!(
            "--work-branch must be a valid branch other than --branch: {work:?}"
        ));
    }
    let local_gates = flags.has("--local-gates");
    let rounds = flags.get("--rounds").map(|dir| cwd.join(dir));
    if local_gates != rounds.is_some() {
        return Err(format!(
            "--rounds goes with --local-gates, and only with it; {usage}"
        ));
    }
    Ok(Common {
        repo,
        issue,
        branch,
        work,
        title: flags.value("--title"),
        rounds,
        workflows_write: flags.has("--workflows-write"),
    })
}

/// Refuses an `MSW_TOKEN` that holds no installation (`ghs_`) token.
pub(crate) fn check_token(env: Env<'_>) -> Result<(), String> {
    env(TOKEN_VAR)
        .and_then(|token| token.into_string().ok())
        .filter(|token| token.starts_with("ghs_"))
        .map(|_| ())
        .ok_or_else(|| {
            format!(
                "{TOKEN_VAR} holds no installation token: mint one with contents, pull_requests \
                 and issues write first"
            )
        })
}

/// The checkout holding `cwd`, refused unless HEAD is the symbolic ref `refs/heads/<branch>`.
pub(crate) fn job_checkout(cwd: &Path, branch: &str) -> Result<Checkout, String> {
    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err("not in a repository".to_owned()),
        Err(error) => return Err(error.to_string()),
    };
    let symbolic = checkout
        .worktree_output(["symbolic-ref", "-q", "HEAD"], None, b"")
        .map_err(|error| error.to_string())?;
    let expected = format!("refs/heads/{branch}");
    if !symbolic.status.success() || symbolic.stdout.trim_ascii_end() != expected.as_bytes() {
        return Err(format!("HEAD is not {expected}: check out the job branch"));
    }
    Ok(checkout)
}

/// Removes `key`'s step record when something is staged, so the run starts from its first step.
pub(crate) fn drop_record_if_staged(checkout: &Checkout, key: StepKey) -> Result<(), String> {
    if staged(checkout)? {
        let record = key.record_path(&checkout.top.join(STEPS_DIR));
        match fs::remove_file(&record) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot remove {}: {error}", record.display())),
        }
    }
    Ok(())
}

/// Whether the index differs from HEAD.
pub(crate) fn staged(checkout: &Checkout) -> Result<bool, String> {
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

/// A usage or check failure before any step: one `<tool>: ` line on `stderr`, exit 2.
pub(crate) fn refuse(tool: &str, message: String, stderr: &mut impl Write) -> Outcome {
    let unusable = Unusable::new(message);
    let _ = writeln!(stderr, "{tool}: {unusable}");
    Err(unusable)
}

/// The context the steps share.
pub(crate) struct Composite<'a> {
    /// The composite's name, heading its own failure lines.
    pub tool: &'static str,
    pub common: Common,
    pub top: PathBuf,
    pub env: Env<'a>,
    pub settings: &'a Settings<'a>,
    pub runtime: Runtime,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

/// One step's work on a composite's context `C`.
pub(crate) type StepWork<C> = fn(&mut C) -> StepResult;

impl<'a> Composite<'a> {
    /// The context of `tool` with the checked `common` flags at `top`, or the runtime's failure.
    pub(crate) fn new(
        tool: &'static str,
        common: Common,
        top: PathBuf,
        env: Env<'a>,
        settings: &'a Settings<'a>,
        out: &'a mut dyn Write,
        err: &'a mut dyn Write,
    ) -> Result<Self, String> {
        let runtime = tracker::runtime()?;
        Ok(Composite {
            tool,
            common,
            top,
            env,
            settings,
            runtime,
            out,
            err,
        })
    }

    /// Reports a step's `result` as the step `name`: its `step` line, or its failure.
    pub(crate) fn finish(&mut self, name: &str, result: StepResult) -> Outcome {
        match result {
            Ok(summary) => {
                let _ = writeln!(self.out, "step {name}: {summary}");
                let _ = self.out.flush();
                Ok(Verdict::Clean)
            }
            Err(Stop::Verdict) => Ok(Verdict::Hit),
            Err(Stop::Failed(message)) => {
                let unusable = Unusable::new(message);
                let _ = writeln!(self.err, "{}: {unusable}", self.tool);
                Err(unusable)
            }
            Err(Stop::Tool(message)) => Err(Unusable::new(message)),
        }
    }

    /// `relative` under the checkout's top.
    pub(crate) fn path(&self, relative: &str) -> PathBuf {
        self.top.join(relative)
    }

    /// The checkout, opened afresh.
    pub(crate) fn checkout(&self) -> Result<Checkout, Stop> {
        GitStore::open_checkout(&self.top).map_err(git)
    }

    /// The commit `refs/remotes/origin/<work branch>` names.
    pub(crate) fn work_head(&self, checkout: &Checkout) -> Result<RevId, Stop> {
        let work = &self.common.work;
        checkout
            .store
            .branch_commit(&format!("refs/remotes/origin/{work}"))
            .map_err(git)?
            .map_or_else(
                || {
                    failed(format!(
                        "no refs/remotes/origin/{work}: fetch the work branch first"
                    ))
                },
                Ok,
            )
    }

    /// The commit HEAD names.
    pub(crate) fn head(checkout: &Checkout) -> Result<RevId, Stop> {
        checkout
            .head
            .clone()
            .map_or_else(|| failed("HEAD names no commit"), Ok)
    }

    /// Writes `bytes` to `relative` under the top through [`atomic_write`], creating its parent.
    pub(crate) fn write(&self, relative: &str, bytes: &[u8]) -> Result<(), Stop> {
        let path = self.path(relative);
        let written = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| atomic_write::write(&path, bytes));
        written.map_err(|error| Stop::Failed(format!("cannot write {relative}: {error}")))
    }

    /// The token, as the GitHub clients take it.
    pub(crate) fn token(&self) -> Result<mintswarm_github::Token, Stop> {
        read_token(self.env).map_err(Stop::Failed)
    }
}

/// Runs `steps` in order on `ctx` under `key`'s record, each through [`Composite::finish`] on the
/// context `core` gives, writing the driver's lines after it.
pub(crate) fn drive<'a, C>(
    ctx: &mut C,
    core: fn(&mut C) -> &mut Composite<'a>,
    key: StepKey,
    steps: Vec<(&'static str, StepWork<C>)>,
) -> Outcome {
    let mut steps: Vec<Step<'_, C>> = steps
        .into_iter()
        .map(|(name, work)| {
            Step::new(name, move |ctx: &mut C| {
                let result = work(ctx);
                core(ctx).finish(name, result)
            })
        })
        .collect();
    // The driver writes only when it stops, right before it returns, so its lines are held and
    // written after it, in the order they were made.
    let mut driver = Vec::new();
    let top = core(ctx).top.clone();
    let outcome = step_record::run_in_checkout(&top, key, &mut steps, ctx, &mut driver);
    let core = core(ctx);
    let _ = core.err.write_all(&driver);
    let _ = core.out.flush();
    outcome
}

/// The worktree step: refuses unstaged changes, unmerged paths and untracked files outside the
/// job.
pub(crate) fn worktree(core: &mut Composite<'_>) -> StepResult {
    let checkout = core.checkout()?;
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

/// The commit step: commits the staged work as the bot with the message `parts`, one paragraph
/// each, the formatters' project record read at `origin/<work branch>`; nothing staged is nothing
/// to do.
pub(crate) fn commit(core: &mut Composite<'_>, parts: &[&str]) -> StepResult {
    let checkout = core.checkout()?;
    if !staged(&checkout).map_err(Stop::Failed)? {
        return Ok("nothing staged".to_owned());
    }
    let argv: Vec<OsString> = [
        OsString::from("--work-branch"),
        OsString::from(&core.common.work),
    ]
    .into_iter()
    .chain(
        parts
            .iter()
            .flat_map(|part| [OsString::from("-m"), OsString::from(part)]),
    )
    .collect();
    let code = commit::run(&argv, &core.top, core.env, &mut core.err);
    tool_code("commit", code)?;
    let head = Composite::head(&core.checkout()?)?;
    Ok(format!("committed {}", head.0))
}

/// The vcs-json step: writes `vcs.json` with the one merge base of HEAD and
/// `origin/<work branch>`.
pub(crate) fn vcs_json(core: &mut Composite<'_>) -> StepResult {
    let checkout = core.checkout()?;
    let head = Composite::head(&checkout)?;
    let work = core.work_head(&checkout)?;
    let bases = checkout.store.merge_bases(&head, &work).map_err(git)?;
    let [base] = bases.as_slice() else {
        return failed(format!(
            "HEAD and origin/{} have {} merge bases, not one",
            core.common.work,
            bases.len()
        ));
    };
    let text = format!("{{\"base\": \"{}\"}}\n", base.0);
    core.write(VCS_JSON, text.as_bytes())?;
    Ok(format!("base {}", base.0))
}

/// Whether `bytes` are a saved stage document: they start with `---` followed by LF, a document's
/// frontmatter. A document without frontmatter cannot carry its kind's data, so it is not one.
pub(crate) fn is_saved_document(bytes: &[u8]) -> bool {
    bytes.starts_with(b"---\n")
}

/// The document step: saves `source` as the `kind` document at `destination`, relative to the
/// top, only once it reads as that kind, its required list included; on a refusal it writes
/// nothing at the destination.
///
/// A saved document ([`is_saved_document`]) is read with [`frontmatter::read`] and copied when it
/// is a `kind` document, and a result record an earlier save left beside the destination is
/// removed, so the publish step never reads a record of other bytes. Anything else is a transcript:
/// its reply is captured in process through [`capture_transcript`] with `destination` as the output
/// path, so the result record names it, checked with [`check_expected`] against `kind`, and only
/// then written with its record, all or none.
pub(crate) fn save_document(
    core: &mut Composite<'_>,
    source: &Path,
    destination: &str,
    kind: ArtefactKind,
    round: u32,
) -> StepResult {
    save_checked(core, source, destination, kind, round, None)
}

/// A composite's own check on a document's text before it is saved: why it is refused, or
/// nothing.
pub(crate) type DocumentCheck<'c> = &'c dyn Fn(&str) -> Result<(), String>;

/// [`save_document`] with `check` run on the copied text or the captured document once it reads
/// as a `kind` document, before any write or record removal; a refusal writes nothing.
pub(crate) fn save_checked(
    core: &mut Composite<'_>,
    source: &Path,
    destination: &str,
    kind: ArtefactKind,
    round: u32,
    check: Option<DocumentCheck<'_>>,
) -> StepResult {
    let check = |text: &str| {
        check
            .map_or(Ok(()), |check| check(text))
            .map_err(Stop::Failed)
    };
    let shown = source.display().to_string();
    let bytes =
        fs::read(source).map_err(|error| Stop::Failed(format!("cannot read {shown}: {error}")))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Stop::Failed(format!("cannot read {shown}: it is not UTF-8")))?;
    if is_saved_document(text.as_bytes()) {
        let document =
            frontmatter::read(&text).map_err(|error| Stop::Failed(format!("{shown}: {error}")))?;
        let found = document.frontmatter.header().artefact;
        if found != kind {
            return failed(format!(
                "{shown} is a {} document, not a {} document",
                found.as_str(),
                kind.as_str()
            ));
        }
        check(&text)?;
        core.write(destination, text.as_bytes())?;
        remove_stale_record(core, destination)?;
        return Ok(format!("copied {shown}"));
    }
    let found = capture_transcript(&text, round, destination);
    let refused = |fault: Fault| {
        let message = found
            .message
            .as_ref()
            .map(|message| format!("{}: ", message.describe()))
            .unwrap_or_default();
        Stop::Failed(format!("save-output: {message}{}", fault.explain()))
    };
    let captured = match found.result {
        Ok(captured) => captured,
        Err(fault) => return Err(refused(fault)),
    };
    check_expected(&captured.outcome, kind).map_err(refused)?;
    check(&captured.document)?;
    let path = core.path(destination);
    let Some(record) = save_output::record_path(&path) else {
        return failed(format!("cannot write {destination}: it names no file"));
    };
    save_output::write_both(&[(path, &captured.document), (record, &captured.record)])
        .map_err(|error| Stop::Failed(format!("cannot write {destination}: {error}")))?;
    Ok(format!("saved from {shown}"))
}

/// Removes the result record beside `destination`, if any: a document copied as given has no
/// record, and one left from an earlier save would name other bytes, which the publish step would
/// then refuse.
fn remove_stale_record(core: &Composite<'_>, destination: &str) -> Result<(), Stop> {
    let Some(record) = save_output::record_path(&core.path(destination)) else {
        return Ok(());
    };
    match fs::remove_file(&record) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => failed(format!("cannot remove {}: {error}", record.display())),
    }
}

/// The base-config step: copies the project config's source document at the work branch head,
/// unchanged, and writes its view's gates. The project record is read at the work branch head
/// too, from the git store, never from the checkout's work tree, so a job that changes the setup
/// file is read as the work branch sets the project up.
pub(crate) fn base_config(core: &mut Composite<'_>) -> StepResult {
    let checkout = core.checkout()?;
    let work = core.work_head(&checkout)?;
    let branch = &core.common.work;
    let at = format!("origin/{branch}");
    let record = project_setup::record_at(&checkout.store, &work, &at)
        .map_err(|error| Stop::Failed(error.at(&at)))?;
    let config = project_setup::load_blocking(&checkout.store, &record, &work)
        .map_err(|error| Stop::Failed(format!("the project config at origin/{branch}: {error}")))?;
    let repository = project_setup::checkout_repository(&record).map_err(Stop::Failed)?;
    let key = &repository.repo_key;
    let view = config.view(key).map_or_else(
        || {
            failed(format!(
                "the project config at origin/{branch} has no view of {key}"
            ))
        },
        Ok,
    )?;
    let path = project_setup::single_source(view.sources()).map_err(Stop::Failed)?;
    let bytes = checkout
        .store
        .read_blob(&work, &RepoPath(path.as_bytes().to_vec()))
        .map_err(git)?
        .map_or_else(|| failed(format!("no {path} at origin/{branch}")), Ok)?;
    core.write(BASE_CONFIG, &bytes)?;
    let gates = view
        .config()
        .value()
        .pointer("/pipeline/gates/run")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let count = gates.as_array().map_or(0, Vec::len);
    let mut json = serde_json::to_string_pretty(&serde_json::json!({ "gates": gates }))
        .map_err(|error| Stop::Failed(format!("cannot write {GATES_JSON}: {error}")))?;
    json.push('\n');
    core.write(GATES_JSON, json.as_bytes())?;
    Ok(format!("{count} gates from origin/{branch}"))
}

/// The gates step: the local gates round and its verdict, with `--local-gates` only.
pub(crate) fn gates(core: &mut Composite<'_>) -> StepResult {
    if core.common.rounds.is_none() {
        return Ok("left to CI".to_owned());
    }
    let converter = core.settings.converter_output;
    let clean = report_gates::run(
        &["--clean".into()],
        &core.top,
        converter,
        &mut core.out,
        &mut core.err,
    );
    tool_code("report-gates --clean", clean)?;
    let slots = core.settings.slot_root;
    let cargo_sweep = core.settings.cargo_sweep;
    let ran = run_gates::run(
        &[],
        &core.top,
        core.settings.work_dir,
        core.env,
        slots,
        cargo_sweep,
        &mut core.out,
        &mut core.err,
    );
    if ran == 2 {
        return Err(Stop::Tool("run-gates exited 2".to_owned()));
    }
    let verdict = run_gates::run(
        &["--verdict".into()],
        &core.top,
        core.settings.work_dir,
        core.env,
        slots,
        cargo_sweep,
        &mut core.out,
        &mut core.err,
    );
    match verdict {
        0 => {}
        1 => return Err(Stop::Verdict),
        code => return Err(Stop::Tool(format!("run-gates --verdict exited {code}"))),
    }
    let config: OsString = core.path(BASE_CONFIG).into();
    let reported = report_gates::run(
        &["--config".into(), config],
        &core.top,
        converter,
        &mut core.out,
        &mut core.err,
    );
    tool_code("report-gates", reported)?;
    Ok("passed".to_owned())
}

/// The keep-gates step: writes `gates.md` and keeps the gates round, with `--local-gates` only.
pub(crate) fn keep_gates(core: &mut Composite<'_>) -> StepResult {
    let Some(rounds) = core.common.rounds.clone() else {
        return Ok("left to CI".to_owned());
    };
    let checkout = core.checkout()?;
    let head = Composite::head(&checkout)?;
    let summary = gates_summary(core, &checkout)?;
    core.write(GATES_MD, summary.as_bytes())?;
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
        merge_triage: false,
    };
    match keep_round::keep_round(&request, &core.top, (core.settings.clock)()) {
        Ok(kept) => {
            for warning in &kept.warnings {
                let _ = writeln!(core.err, "keep-round: {warning}");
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
fn gates_summary(core: &Composite<'_>, checkout: &Checkout) -> Result<String, Stop> {
    let bytes = fs::read(core.path(REPORT_PATH))
        .map_err(|error| Stop::Failed(format!("cannot read {REPORT_PATH}: {error}")))?;
    let report: Report = serde_json::from_slice(&bytes)
        .map_err(|_| Stop::Failed(format!("{REPORT_PATH} is not a CTRF report")))?;
    let title = fs::read_to_string(core.path(ISSUE_DOC))
        .ok()
        .and_then(|text| text.lines().next().map(str::to_owned))
        .map(|line| line.strip_prefix("# ").unwrap_or(&line).to_owned())
        .filter(|line| !line.trim().is_empty())
        .unwrap_or_else(|| core.common.title.clone());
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

/// The push step: `tool push` of the branch, with `--force-with-lease=<lease>` when a lease is
/// given and no force otherwise.
pub(crate) fn push(core: &mut Composite<'_>, lease: Option<&str>) -> StepResult {
    let mut args = vec![
        core.common.branch.clone(),
        "--repo".to_owned(),
        core.common.repo.clone(),
        "--work-branch".to_owned(),
        core.common.work.clone(),
    ];
    if let Some(lease) = lease {
        args.push(format!("--force-with-lease={lease}"));
    }
    if core.common.workflows_write {
        args.push("--workflows-write".to_owned());
    }
    let argv: Vec<OsString> = args.into_iter().map(OsString::from).collect();
    let outcome = push::run_with(
        &argv,
        &core.top,
        core.settings.work_dir,
        core.env,
        core.settings.remote_url,
        &mut core.out,
        &mut core.err,
    );
    tool_outcome("push", outcome)?;
    Ok(format!("pushed {}", core.common.branch))
}

/// The publish step: publishes the saved output at `relative` through
/// [`artefact::publish_saved`], under its rendered name; its binding line.
///
/// The source is the output's result record beside it when there is one. A document the
/// document step copied as given has no record, so it is published with `kind` given and its
/// canonical form sent.
pub(crate) fn publish(core: &mut Composite<'_>, kind: ArtefactKind, relative: &str) -> StepResult {
    let path = core.path(relative);
    let record = save_output::record_path(&path)
        .ok_or_else(|| Stop::Failed(format!("cannot publish {relative}: it names no file")))?;
    let source = if exists(&record) {
        artefact::Source::Record(record)
    } else {
        artefact::Source::Kind(kind, path)
    };
    let token = core.token()?;
    let binding = core
        .runtime
        .block_on(artefact::publish_saved(
            &core.common.repo,
            IssueNumber(core.common.issue),
            &source,
            token,
            core.settings.api_base,
        ))
        .map_err(|error| Stop::Failed(format!("artefact: {error}")))?;
    Ok(binding.to_string())
}

/// Writes the job's patch for review, from `msw-vcs diff --job`.
pub(crate) fn diff_patch(core: &mut Composite<'_>) -> Result<(), Stop> {
    let (mut patch, mut errors) = (Vec::new(), Vec::new());
    let code = msw_vcs::run(
        &["diff".into(), "--job".into()],
        &core.top,
        &mut patch,
        &mut errors,
    );
    let _ = core.err.write_all(&errors);
    if code != 0 {
        return Err(Stop::Tool(format!("msw-vcs diff --job exited {code}")));
    }
    core.write(DIFF_PATCH, &patch)
}

/// The state step: sets the issue's state to `in review`, with the config at
/// `origin/<work branch>`.
pub(crate) fn state(core: &mut Composite<'_>) -> StepResult {
    let checkout = core.checkout()?;
    let base = core.work_head(&checkout)?;
    let argv: Vec<OsString> = [
        "state",
        "set",
        IN_REVIEW,
        "--issue",
        &core.common.issue.to_string(),
        "--base",
        &base.0,
        "--repo",
        &core.common.repo,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let outcome = core.runtime.block_on(field::set(
        &argv,
        &core.top,
        core.env,
        core.settings.api_base,
        &mut core.out,
        &mut core.err,
    ));
    tool_outcome("field", outcome)?;
    Ok(IN_REVIEW.to_owned())
}

/// Whether anything, a dangling symbolic link included, is at `path`.
pub(crate) fn exists(path: &Path) -> bool {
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
pub(crate) struct WorktreeStatus {
    /// How many tracked entries are staged.
    pub staged: usize,
    /// Tracked paths with unstaged changes.
    pub unstaged: Vec<Vec<u8>>,
    /// Unmerged paths.
    pub unmerged: Vec<Vec<u8>>,
    /// Untracked paths outside the job directory with no `__pycache__` component.
    pub untracked: Vec<Vec<u8>>,
}

/// The unmerged status pairs.
const UNMERGED: [&[u8]; 7] = [b"DD", b"AU", b"UD", b"UA", b"DU", b"AA", b"UU"];

/// Reads `git status --porcelain=v1 -z` output: each record is `XY PATH`, and a rename or copy
/// record is followed by its original path, which is read and dropped with it.
pub(crate) fn read_status(output: &[u8]) -> WorktreeStatus {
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
pub(crate) fn allowed_untracked(path: &[u8]) -> bool {
    path.starts_with(JOB_DIR.as_bytes())
        || path
            .split(|byte| *byte == b'/')
            .any(|part| part == b"__pycache__")
}

#[cfg(test)]
pub(crate) mod tests;
