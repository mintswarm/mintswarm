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
//! refused without it. Paths are relative to the job's worktree. The closing line is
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
//! 5. `handoff`: copies a `--handoff` file whose first bytes are `---` and LF to
//!    `.mintswarm/job/outputs/handoff.md` once it reads as a handoff with its `verification`, or
//!    captures the reply of a transcript at round N, checks it as `save-output` does and as a
//!    handoff with its `verification`, and only then writes it there with its result record; a
//!    document that does not read as a handoff stops the run with nothing written there.
//! 6. `base-config`: writes the project config's source document at `origin/<work branch>` to
//!    `.mintswarm/job/inputs/base-config.yaml`, and the config's `pipeline.gates.run` to
//!    `.mintswarm/job/inputs/gates.json`.
//! 7. `gates`: with `--local-gates`, `report-gates --clean`, `run-gates`, the verdict, which stops
//!    the run on failure, and `report-gates --config` with the base config; without it, nothing:
//!    the gates are left to CI.
//! 8. `keep-gates`: with `--local-gates`, writes `.mintswarm/job/outputs/gates.md` from the CTRF
//!    report and keeps the round under `--rounds` as the next `gates-K` at HEAD, unless the newest
//!    kept round is at HEAD already; without it, nothing.
//! 9. `push`: `tool push` of the branch.
//! 10. `pr`: opens the draft PR with the body and the closing line, or finds the branch's open
//!     one, and records `pr_opened` for the issue with the config at `origin/<work branch>`, as
//!     `tool pr open` does.
//! 11. `handoff-artefact`: publishes the handoff as the issue's `handoff` artefact through
//!     `tool artefact`'s verifying publisher, from its result record when the handoff step saved
//!     one and with its kind given otherwise, under its rendered name, and prints its binding
//!     line as the step's summary.
//! 12. `review-inputs`: moves `.mintswarm/job/inputs/artefacts` to `.mintswarm/job/held/`, then
//!     writes `.mintswarm/job/inputs/diff.patch` from `msw-vcs diff --job`.
//! 13. `pipeline-state`: rewrites the first `**Status:** …;` of the issue's pipeline state
//!     artefact, [`artefact::PIPELINE_STATE`], to `Reviewing, round 1 (PR #N);` and appends one
//!     history row dated today (UTC), unless the artefact already has it.
//! 14. `state`: `tool field state set "in review"`, with the config at `origin/<work branch>`.
//!
//! Dependency inputs are no step: the session produces them after ship, which neither produces
//! nor reads them.
//!
//! **Exits.** 0 when every step completed. 1 only for a failing gates verdict, which stops the
//! run before the push. 2 for any other failure, the composed tools' refusals included, with
//! `ship: stopped at step <name> (exit N)` on stderr after the failing tool's or ship's own line.
//!
//! **Resume.** The record is `.mintswarm/job/steps/ship.json`
//! ([`step_record`](super::step_record)): a rerun with HEAD unchanged resumes at the failed step,
//! so a fresh token after an authentication failure picks up there. When something is staged,
//! ship removes the record before the first step, so a rerun after a fix (above all after a
//! failing verdict) starts from `worktree` and commits it. Every step reads its inputs again from
//! the repository, the job files and GitHub, and is safe to repeat.
//!
//! **Criterion 9.** The tool's own logic runs no script under `.mintswarm/dogfood/`. The
//! configured commands it runs through the composed tools, the `pipeline.gates.format` commands
//! of `tool commit`, the gate commands of `run-gates` and the converters of `report-gates`, are
//! configuration, not its own logic. The module starts no process of its own: git runs through
//! [`GitStore`](crate::exec::git::GitStore) and the composed tools.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::vcs::{BranchName, RefOrId, Remote, Vcs};
use mintswarm_rules::exit::Outcome;

use super::artefact;
use super::composite::Settings;
use super::composite::{
    self, Common, Composite, FlagSpec, StepResult, StepWork, Stop, exists, failed, git, positive,
};
use super::pr;
use super::run_gates::Env;
use super::step_record::StepKey;
use super::tracker::{TOKEN_VAR, reads, split_repo};
use crate::exec::gate_slots::SLOT_ROOT;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool ship --worktree DIR --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --body-file PATH --handoff PATH [--round N] [--refs] [--local-gates --rounds DIR] [--workflows-write]";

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

/// The review inputs moved aside before review.
const ARTEFACTS: &str = ".mintswarm/job/inputs/artefacts";
/// Where they are moved to.
const HELD_ARTEFACTS: &str = ".mintswarm/job/held/artefacts";
/// The saved handoff.
const HANDOFF: &str = ".mintswarm/job/outputs/handoff.md";

/// The pipeline state's artefact name, the one name not rendered from a kind.
const STATE_ARTEFACT: &str = artefact::PIPELINE_STATE;
/// The Status line's opening.
const STATUS: &str = "**Status:** ";

/// Runs `tool ship` with the arguments after it and its `--worktree`, in the job's worktree
/// `worktree`, reading the environment through `env` and sending to the API at `api_base`: gate
/// slots under [`SLOT_ROOT`] as the work directory `work_dir`'s `runner.yaml` sets them, the build
/// swept with cargo-sweep, converter output on stderr, GitHub as the remote and the system clock.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    work_dir: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let converter_output = || Stdio::from(std::io::stderr());
    let settings = Settings {
        api_base,
        work_dir,
        slot_root: Path::new(SLOT_ROOT),
        cargo_sweep: Some(OsStr::new("cargo")),
        converter_output: &converter_output,
        remote_url: None,
        clock: &SystemTime::now,
    };
    run_with(argv, worktree, env, &settings, stdout, stderr)
}

/// [`run`] with `settings`.
pub(crate) fn run_with(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    settings: &Settings<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let prepared = parse(argv, worktree).and_then(|args| prepare(args, worktree, env));
    let (args, top, body) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return composite::refuse("ship", message, stderr),
    };
    let Args {
        common,
        handoff,
        round,
        refs,
        ..
    } = args;
    let core = match Composite::new("ship", common, top, env, settings, stdout, stderr) {
        Ok(core) => core,
        Err(message) => return composite::refuse("ship", message, stderr),
    };
    let mut ship = Ship {
        core,
        body,
        handoff,
        round,
        refs,
    };
    composite::drive(
        &mut ship,
        |ship| &mut ship.core,
        StepKey::Ship,
        steps().into(),
    )
}

/// The steps, in order, with the record's names.
fn steps<'a>() -> [(&'static str, StepWork<Ship<'a>>); 14] {
    [
        ("worktree", |ship| composite::worktree(&mut ship.core)),
        ("commit", Ship::commit),
        ("fetch", Ship::fetch),
        ("vcs-json", |ship| composite::vcs_json(&mut ship.core)),
        ("handoff", Ship::handoff),
        ("base-config", |ship| composite::base_config(&mut ship.core)),
        ("gates", |ship| composite::gates(&mut ship.core)),
        ("keep-gates", |ship| composite::keep_gates(&mut ship.core)),
        ("push", |ship| composite::push(&mut ship.core, None)),
        ("pr", Ship::pr),
        ("handoff-artefact", |ship| {
            composite::publish(&mut ship.core, ArtefactKind::Handoff, HANDOFF)
        }),
        ("review-inputs", Ship::review_inputs),
        ("pipeline-state", Ship::pipeline_state),
        ("state", |ship| composite::state(&mut ship.core)),
    ]
}

/// The checked command line.
struct Args {
    common: Common,
    body_file: PathBuf,
    handoff: PathBuf,
    round: u32,
    refs: bool,
}

/// The closing line: `Closes #N`, or `Refs #N` with `refs`.
fn closing(issue: u64, refs: bool) -> String {
    let word = if refs { "Refs" } else { "Closes" };
    format!("{word} #{issue}")
}

/// The command line `argv`, its paths resolved against `cwd`.
fn parse(argv: &[OsString], cwd: &Path) -> Result<Args, String> {
    let spec = FlagSpec {
        valued: &VALUED,
        switches: &SWITCHES,
        required: &REQUIRED,
        usage: USAGE,
    };
    let flags = composite::parse_flags(argv, &spec, &mut |_| Ok(false))?;
    let common = composite::common(&flags, cwd, USAGE)?;
    let round = match flags.get("--round") {
        None => 1,
        Some(text) => u32::try_from(positive(text, "--round")?)
            .map_err(|_| format!("--round must be at most {}", u32::MAX))?,
    };
    Ok(Args {
        common,
        body_file: cwd.join(flags.value("--body-file")),
        handoff: cwd.join(flags.value("--handoff")),
        round,
        refs: flags.has("--refs"),
    })
}

/// The checks before any step, and the record drop: the arguments, the checkout's top and the
/// body.
fn prepare(args: Args, cwd: &Path, env: Env<'_>) -> Result<(Args, PathBuf, String), String> {
    composite::check_token(env)?;
    let checkout = composite::job_checkout(cwd, &args.common.branch)?;
    let shown = args.body_file.display();
    let bytes =
        fs::read(&args.body_file).map_err(|error| format!("cannot read {shown}: {error}"))?;
    let body = String::from_utf8(bytes).map_err(|_| format!("{shown} is not UTF-8"))?;
    if let Some(line) = body.lines().find(|line| closing_line(line)) {
        return Err(format!(
            "{shown} names its closing issue ({line:?}): ship adds the one closing line"
        ));
    }
    composite::drop_record_if_staged(&checkout, StepKey::Ship)?;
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

/// Ship's context: the shared one, and what only ship's steps read.
struct Ship<'a> {
    core: Composite<'a>,
    body: String,
    handoff: PathBuf,
    round: u32,
    refs: bool,
}

impl Ship<'_> {
    /// The closing line.
    fn closing(&self) -> String {
        closing(self.core.common.issue, self.refs)
    }

    /// The PR body: the body, a blank line and the closing line.
    fn pr_body(&self) -> String {
        format!("{}\n\n{}\n", self.body.trim_end(), self.closing())
    }

    /// The branch's open PR, opened when there is none: its number.
    fn open_pr(&self) -> Result<u64, Stop> {
        let core = &self.core;
        let token = core.token()?;
        core.runtime
            .block_on(pr::open(
                &core.common.repo,
                &BranchName(core.common.branch.clone()),
                &BranchName(core.common.work.clone()),
                &core.common.title,
                &self.pr_body(),
                &[],
                token,
                core.settings.api_base,
                true,
            ))
            .map_err(|error| Stop::Failed(format!("pr: {error}")))
    }

    /// Step 2: commits the staged work as the bot.
    fn commit(&mut self) -> StepResult {
        let (title, body, closing) = (
            self.core.common.title.clone(),
            self.body.trim_end().to_owned(),
            self.closing(),
        );
        composite::commit(&mut self.core, &[&title, &body, &closing])
    }

    /// Step 3: fetches the work branch and sets `origin/<work branch>` to it; never rebases.
    fn fetch(&mut self) -> StepResult {
        let core = &mut self.core;
        let mut checkout = core.checkout()?;
        if core.settings.remote_url.is_some() {
            checkout.store.allow_file_remote();
        }
        let url = core.settings.remote_url.map_or_else(
            || format!("https://github.com/{}.git", core.common.repo),
            str::to_owned,
        );
        let token = (core.env)(TOKEN_VAR)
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
        let work = &core.common.work;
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

    /// Step 5: saves the handoff document.
    fn handoff(&mut self) -> StepResult {
        let source = self.handoff.clone();
        composite::save_document(
            &mut self.core,
            &source,
            HANDOFF,
            ArtefactKind::Handoff,
            self.round,
        )
    }

    /// Step 10: opens the draft PR, or finds the branch's open one, and records it.
    fn pr(&mut self) -> StepResult {
        let number = self.open_pr()?;
        let core = &self.core;
        let checkout = core.checkout()?;
        let base = core.work_head(&checkout)?;
        let recorded = pr::recorded_with(
            &core.top,
            &base.0,
            &core.common.repo,
            core.common.issue,
            number,
            core.env,
            core.settings.api_base,
            &core.runtime,
        );
        recorded
            .map_err(|error| Stop::Failed(format!("pr: {}", pr::not_recorded(number, &error))))?;
        Ok(format!("PR #{number}"))
    }

    /// Step 12: moves the review inputs aside and writes the job's patch.
    fn review_inputs(&mut self) -> StepResult {
        let core = &mut self.core;
        let source = core.path(ARTEFACTS);
        let target = core.path(HELD_ARTEFACTS);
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
        composite::diff_patch(core)?;
        Ok(format!(
            "review inputs {moved}; wrote {}",
            composite::DIFF_PATCH
        ))
    }

    /// Step 13: updates the pipeline state artefact.
    fn pipeline_state(&mut self) -> StepResult {
        let number = self.open_pr()?;
        let core = &self.core;
        let (owner, name) = split_repo(&core.common.repo).map_err(Stop::Failed)?;
        let issue = core.common.issue;
        let token = core.token()?;
        let reads = reads(core.settings.api_base, owner, name).map_err(Stop::Failed)?;
        let text = core.runtime.block_on(async {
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
        let secs = (core.settings.clock)()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let date = format_utc_seconds(secs);
        let gates = if core.common.rounds.is_some() {
            "local gates passed"
        } else {
            "gates left to CI"
        };
        let updated = pipeline_state(&text, number, date.get(..10).unwrap_or(&date), gates)
            .map_or_else(
                || failed(format!("{STATE_ARTEFACT:?} has no {STATUS}…; line")),
                Ok,
            )?;
        let token = core.token()?;
        core.runtime
            .block_on(artefact::publish_state(
                &core.common.repo,
                IssueNumber(issue),
                &updated,
                token,
                core.settings.api_base,
            ))
            .map_err(|error| Stop::Failed(format!("artefact: {error}")))?;
        Ok(format!("Reviewing, round 1 (PR #{number})"))
    }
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
pub(crate) mod tests;
