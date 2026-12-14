//! `mintswarm-runner tool address`: one address round of a job whose branch is already pushed, the
//! composite that commits the round's staged work as the bot, prepares the next review's inputs,
//! pushes the job branch, resolves the review threads of the findings it fixed, publishes the
//! address document and moves the issue back to `in review`, over the single-step tools, under
//! the `address-N` step record.
//!
//! ```text
//! address N --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH
//!         --title TITLE --address PATH [--local-gates --rounds DIR] [--force-with-lease=SHA]
//!         [--workflows-write]
//! ```
//!
//! N, the round, is a positive integer. Each flag is given at most once. `--rounds DIR` is
//! required with `--local-gates` and refused without it. `--force-with-lease` takes its commit
//! only in the `=` form, which is not empty. Paths are relative to the job's worktree. The
//! commit message is the title, a blank line and `Refs #<issue>`.
//!
//! **Before any step**, each of these exits 2 with one `address: ` line on stderr: a usage error,
//! an `MSW_TOKEN` that holds no installation (`ghs_`) token, and a HEAD that is not the symbolic
//! ref `refs/heads/<branch>`. The one token serves every network step: `contents`,
//! `pull_requests` and `issues` write, plus `workflows` with `--workflows-write`. The tool never
//! mints one.
//!
//! **The steps**, in order, as the step record names them; each one completed prints
//! `step <name>: <summary>` on stdout:
//! 1. `worktree`: the same refusal as ship's: an unstaged change, an unmerged path, or an
//!    untracked file outside `.mintswarm/job/` with no `__pycache__` component, naming up to ten
//!    paths.
//! 2. `commit`: when something is staged, `tool commit` with the title and `Refs #<issue>`, which
//!    formats the staged files with the configured `pipeline.gates.format` commands and commits
//!    them as the bot; nothing staged is nothing to do.
//! 3. `address`: copies an `--address` file whose first bytes are `---` and LF to
//!    `.mintswarm/job/outputs/address.md` once it reads as an address document with its
//!    `responses`, or captures the reply of a transcript at round N, checks it as `save-output`
//!    does and as an address document with its `responses`, and only then writes it there with its
//!    result record; a document that does not read as an address document stops the run with
//!    nothing written there, and so does one that answers a finding `fixed` under a title,
//!    `# Address round T:`, whose round T is not N or that names no round.
//! 4. `base-config`: writes the project config's source document at `origin/<work branch>` to
//!    `.mintswarm/job/inputs/base-config.yaml`, and the config's `pipeline.gates.run` to
//!    `.mintswarm/job/inputs/gates.json`.
//! 5. `gates`: with `--local-gates`, `report-gates --clean`, `run-gates`, the verdict, which stops
//!    the run on failure, and `report-gates --config` with the base config; without it, nothing:
//!    the gates are left to CI.
//! 6. `keep-gates`: with `--local-gates`, writes `.mintswarm/job/outputs/gates.md` and keeps the
//!    round under `--rounds` as the next `gates-K` at HEAD, unless the newest kept round is at
//!    HEAD already; without it, nothing.
//! 7. `vcs-json`: writes `.mintswarm/job/inputs/vcs.json` with the one merge base of HEAD and
//!    `origin/<work branch>`.
//! 8. `push`: `tool push` of the branch, with `--force-with-lease=SHA` when it is given and no
//!    force otherwise.
//! 9. `threads`: when the saved document answers a finding `fixed`, reads the bee's login from
//!    its App config (`MSW_APP_CONFIG`, else `$HOME/.config/mintswarm/bee-app.json`), finds the
//!    open pull request from the branch, reads its review threads, and replies
//!    `Fixed in SHA (address round N).` to each open bee thread of round N whose finding is
//!    answered `fixed`, then resolves it; SHA is the response's `commit` when it gives one, else
//!    HEAD. The rule is [`mintswarm_domain::review_threads`], the keeper's. Threads of findings
//!    disputed or left stay open with no reply. With nothing fixed, or no open pull request, it
//!    sends nothing more. A rerun never replies twice: a thread already resolved is skipped, and
//!    one with the reply posted but still open is only resolved.
//! 10. `address-artefact`: publishes the address document as the issue's `address` artefact
//!     through `tool artefact`'s verifying publisher, from its result record when the address step
//!     saved one and with its kind given otherwise, under its rendered name with the round counted
//!     per issue and kind, and prints its binding line as the step's summary.
//! 11. `review-inputs`: writes `.mintswarm/job/inputs/diff.patch` from `msw-vcs diff --job` and
//!     copies the address document to `.mintswarm/job/inputs/address.md`.
//! 12. `state`: `tool field state set "in review"`, with the config at `origin/<work branch>`.
//!
//! Address never fetches: steps 4 and 7 read the local `origin/<work branch>`, which the caller
//! fetches first. It never rebases either: a rebase is a separate round, after which the caller
//! gives `--force-with-lease=<sha the branch has on GitHub>`. That force is a recorded departure
//! from #152 §8 for the dogfood tools only, from the #839 Q&A record "force-pushes on job
//! branches" (<https://github.com/mintswarm/mintswarm/issues/839#issuecomment-7288237262>).
//!
//! Dependency inputs are no step: the session produces them after address, which neither
//! produces nor reads them.
//!
//! **Exits.** 0 when every step completed. 1 only for a failing gates verdict, which stops the
//! run before the push. 2 for any other failure, the composed tools' refusals included, with
//! `address-N: stopped at step <name> (exit N)` on stderr after the failing tool's or address's
//! own line.
//!
//! **Resume.** The record is `.mintswarm/job/steps/address-N.json`
//! ([`step_record`](super::step_record)), its own for each round and apart from ship's: a rerun
//! of round N with HEAD unchanged and nothing staged resumes at the failed step. When something
//! is staged, address removes `address-N.json` before the first step, so a rerun after a fix
//! (above all after a failing verdict) starts from `worktree` and commits it. A completed round
//! leaves no record. Every step reads its inputs again from the repository, the job files and
//! GitHub, and is safe to repeat.
//!
//! **Criterion 9.** The tool's own logic runs no script under `.mintswarm/dogfood/`. A round
//! starts only these processes: `git`, through [`GitStore`](crate::exec::git::GitStore),
//! `tool commit`, run-gates' status read and gate selection's clean check; `bash -c` for the
//! configured gate commands, which run-gates starts; `sh -c` for the configured
//! `pipeline.gates.format` commands, which `tool commit` starts; and the configured report
//! converters, which report-gates starts. Everything else, `msw-vcs diff --job`, `save-output`,
//! `keep-round`, report-gates' own work, `tool push`, `tool field`, the artefact publish, the
//! threads step's pull request lookup, thread read and replies, and every other GitHub request,
//! runs in the process. The module starts no process of its own.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::SystemTime;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::frontmatter::KindFrontmatter;
use mintswarm_domain::review::Response;
use mintswarm_domain::review_threads::{finding_of, fixed_threads, titled_round};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{AppConfig, Clock, ContentLimiter, PullWrites};
use mintswarm_rules::exit::Outcome;
use mintswarm_rules::frontmatter;

use super::composite::{self, Composite, FlagSpec, Settings, StepResult, StepWork, Stop, positive};
use super::run_gates::Env;
use super::step_record::StepKey;
use super::tracker::{self, app_login, split_repo};
use crate::exec::gate_slots::SLOT_ROOT;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool address --worktree DIR N --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --address PATH [--local-gates --rounds DIR] [--force-with-lease=SHA] [--workflows-write]";

/// The flags that take a value.
const VALUED: [&str; 7] = [
    "--repo",
    "--issue",
    "--branch",
    "--work-branch",
    "--title",
    "--address",
    "--rounds",
];

/// The flags that take none.
const SWITCHES: [&str; 2] = ["--local-gates", "--workflows-write"];

/// The flags a run needs.
const REQUIRED: [&str; 6] = [
    "--repo",
    "--issue",
    "--branch",
    "--work-branch",
    "--title",
    "--address",
];

/// The lease flag, as `tool push` takes it.
const LEASE: &str = "--force-with-lease";

/// The saved address document.
const ADDRESS: &str = ".mintswarm/job/outputs/address.md";
/// Its copy among the next review's inputs.
const INPUT_ADDRESS: &str = ".mintswarm/job/inputs/address.md";
/// The start of an address document's title, before its round.
const TITLE_PREFIX: &str = "# Address round ";

/// Runs `tool address` with the arguments after it and its `--worktree`, in the job's worktree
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
    let (args, top) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return composite::refuse("address", message, stderr),
    };
    let Args {
        round,
        common,
        document,
        lease,
    } = args;
    let core = match Composite::new("address", common, top, env, settings, stdout, stderr) {
        Ok(core) => core,
        Err(message) => return composite::refuse("address", message, stderr),
    };
    let mut address = Address {
        core,
        round,
        document,
        lease,
    };
    composite::drive(
        &mut address,
        |address| &mut address.core,
        StepKey::Address(round),
        steps().into(),
    )
}

/// The steps, in order, with the record's names.
fn steps<'a>() -> [(&'static str, StepWork<Address<'a>>); 12] {
    [
        ("worktree", |address| composite::worktree(&mut address.core)),
        ("commit", Address::commit),
        ("address", Address::save),
        ("base-config", |address| {
            composite::base_config(&mut address.core)
        }),
        ("gates", |address| composite::gates(&mut address.core)),
        ("keep-gates", |address| {
            composite::keep_gates(&mut address.core)
        }),
        ("vcs-json", |address| composite::vcs_json(&mut address.core)),
        ("push", |address| {
            composite::push(&mut address.core, address.lease.as_deref())
        }),
        ("threads", Address::resolve_threads),
        ("address-artefact", Address::publish),
        ("review-inputs", Address::review_inputs),
        ("state", |address| composite::state(&mut address.core)),
    ]
}

/// The checked command line.
struct Args {
    round: NonZeroU32,
    common: composite::Common,
    document: PathBuf,
    lease: Option<String>,
}

/// The command line `argv`, its paths resolved against `cwd`.
fn parse(argv: &[OsString], cwd: &Path) -> Result<Args, String> {
    let spec = FlagSpec {
        valued: &VALUED,
        switches: &SWITCHES,
        required: &REQUIRED,
        usage: USAGE,
    };
    let (mut round, mut lease) = (None, None);
    let flags = composite::parse_flags(argv, &spec, &mut |arg| {
        if arg == LEASE {
            return Err(format!("{LEASE} takes its commit as {LEASE}=SHA; {USAGE}"));
        }
        if let Some(sha) = arg
            .strip_prefix(LEASE)
            .and_then(|rest| rest.strip_prefix('='))
        {
            if sha.is_empty() {
                return Err(format!("{LEASE}= needs a commit; {USAGE}"));
            }
            if lease.replace(sha.to_owned()).is_some() {
                return Err(format!("{LEASE} given twice; {USAGE}"));
            }
            return Ok(true);
        }
        if !arg.starts_with('-') && round.is_none() {
            round = Some(arg.to_owned());
            return Ok(true);
        }
        Ok(false)
    })?;
    let round = round.ok_or_else(|| format!("missing the round N; {USAGE}"))?;
    let round = u32::try_from(positive(&round, "N")?)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| format!("N must be at most {}", u32::MAX))?;
    let common = composite::common(&flags, cwd, USAGE)?;
    Ok(Args {
        round,
        common,
        document: cwd.join(flags.value("--address")),
        lease,
    })
}

/// The checks before any step, and the record drop: the arguments and the checkout's top.
fn prepare(args: Args, cwd: &Path, env: Env<'_>) -> Result<(Args, PathBuf), String> {
    composite::check_token(env)?;
    let checkout = composite::job_checkout(cwd, &args.common.branch)?;
    composite::drop_record_if_staged(&checkout, StepKey::Address(args.round))?;
    Ok((args, checkout.top))
}

/// Address's context: the shared one, and what only address's steps read.
struct Address<'a> {
    core: Composite<'a>,
    round: NonZeroU32,
    document: PathBuf,
    lease: Option<String>,
}

impl Address<'_> {
    /// Step 2: commits the staged work as the bot, with the title and the Refs line.
    fn commit(&mut self) -> StepResult {
        let title = self.core.common.title.clone();
        let refs = format!("Refs #{}", self.core.common.issue);
        composite::commit(&mut self.core, &[&title, &refs])
    }

    /// Step 3: saves the address document, once its title names round N when it answers a
    /// finding `fixed`.
    fn save(&mut self) -> StepResult {
        let source = self.document.clone();
        let round = u64::from(self.round.get());
        let check = move |text: &str| title_check(text, round);
        composite::save_checked(
            &mut self.core,
            &source,
            ADDRESS,
            ArtefactKind::Address,
            self.round.get(),
            Some(&check),
        )
    }

    /// Step 9: replies to and resolves the open bee threads of the round whose findings the
    /// saved document answers `fixed`.
    fn resolve_threads(&mut self) -> StepResult {
        let text = fs::read_to_string(self.core.path(ADDRESS))
            .map_err(|error| Stop::Failed(format!("cannot read {ADDRESS}: {error}")))?;
        let (fixed, body) = fixed_answers(&text).map_err(Stop::Failed)?;
        if fixed.is_empty() {
            return Ok("no finding answered fixed".to_owned());
        }
        let round = titled_round(&body, TITLE_PREFIX)
            .ok_or_else(|| Stop::Failed(format!("{ADDRESS}: its title names no round")))?;
        let bee = app_login(
            self.core.env,
            "bee",
            "MSW_APP_CONFIG",
            AppConfig::default_path,
        )
        .map_err(Stop::Failed)?;
        let head = Composite::head(&self.core.checkout()?)?;
        let token = self.core.token()?;
        let api_base = self.core.settings.api_base;
        let (owner, name) = split_repo(&self.core.common.repo).map_err(Stop::Failed)?;
        let reads = tracker::reads(api_base, owner, name).map_err(Stop::Failed)?;
        let limiter = Arc::new(ContentLimiter::new(Clock::system()));
        let writes = PullWrites::new(api_base, owner, name, limiter)
            .map_err(|e| Stop::Failed(e.to_string()))?;
        let branch = BranchName(self.core.common.branch.clone());
        let resolved = self.core.runtime.block_on(async {
            let pulls = reads
                .list_open_pulls_from(&token, &branch)
                .await
                .map_err(|error| format!("the open pull requests from {}: {error}", branch.0))?;
            let Some(pull) = pulls.first() else {
                return Ok(None);
            };
            let threads = reads
                .read_review_threads(&token, pull.number.clone())
                .await
                .map_err(|error| format!("the review threads of #{}: {error}", pull.number.0))?;
            let keys: BTreeSet<String> = fixed.keys().cloned().collect();
            let mut resolved = Vec::new();
            for thread in fixed_threads(&threads, round, &keys, &Login(bee)) {
                let finding = thread
                    .first_body
                    .as_deref()
                    .and_then(finding_of)
                    .unwrap_or_default();
                let sha = fixed
                    .get(&finding)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| head.0.clone());
                let reply = format!("Fixed in {sha} (address round {round}).");
                writes
                    .reply_and_resolve(&token, &thread.id, &reply)
                    .await
                    .map_err(|error| format!("resolving the thread of {finding}: {error}"))?;
                resolved.push(finding);
            }
            Ok::<_, String>(Some(resolved))
        });
        Ok(match resolved.map_err(Stop::Failed)? {
            None => format!("no open pull request from {}; no thread resolved", branch.0),
            Some(resolved) if resolved.is_empty() => format!("resolved no thread of round {round}"),
            Some(resolved) => format!(
                "resolved {} thread(s) of round {round}: {}",
                resolved.len(),
                resolved.join(", ")
            ),
        })
    }

    /// Step 10: publishes the address document as the issue's `address` artefact.
    fn publish(&mut self) -> StepResult {
        composite::publish(&mut self.core, ArtefactKind::Address, ADDRESS)
    }

    /// Step 11: writes the job's patch and copies the address document to the inputs.
    fn review_inputs(&mut self) -> StepResult {
        composite::diff_patch(&mut self.core)?;
        let bytes = fs::read(self.core.path(ADDRESS))
            .map_err(|error| Stop::Failed(format!("cannot read {ADDRESS}: {error}")))?;
        self.core.write(INPUT_ADDRESS, &bytes)?;
        Ok(format!(
            "wrote {}; copied {ADDRESS} to {INPUT_ADDRESS}",
            composite::DIFF_PATCH
        ))
    }
}

/// The findings `text`, an address document, answers `fixed`, each with its `commit` when it
/// gives one, and the text after its frontmatter.
fn fixed_answers(text: &str) -> Result<(BTreeMap<String, Option<String>>, String), String> {
    let document = frontmatter::read(text).map_err(|error| format!("{ADDRESS}: {error}"))?;
    let KindFrontmatter::Address(address) = &document.frontmatter else {
        return Err(format!("{ADDRESS} is not an address document"));
    };
    let fixed = address
        .data
        .responses
        .iter()
        .flatten()
        .filter(|answer| answer.response == Response::Fixed)
        .map(|answer| (answer.finding.clone(), answer.commit.clone()))
        .collect();
    Ok((fixed, document.body))
}

/// Step 3's check: a document `text` that answers a finding `fixed` must be titled
/// `# Address round N:` with N `round`.
fn title_check(text: &str, round: u64) -> Result<(), String> {
    let (fixed, body) = fixed_answers(text)?;
    if fixed.is_empty() {
        return Ok(());
    }
    match titled_round(&body, TITLE_PREFIX) {
        Some(titled) if titled == round => Ok(()),
        Some(titled) => Err(format!(
            "the address document's title names round {titled}; this is round {round}"
        )),
        None => Err(format!(
            "the address document's title names no round; this is round {round}"
        )),
    }
}

#[cfg(test)]
mod tests;
