//! `mintswarm-runner tool cla check`: the CLA status [`mintswarm_rules::cla::check`] gives a
//! pull request, from saved data alone.
//!
//! It reads three saved files: the PR snapshot (`--pr`, a
//! [`PrSnapshot`](mintswarm_domain::cla::PrSnapshot)), the recorded signatures (`--signatures`, a
//! [`ClaSignaturesData`]) and the commits seen before (`--commits`, a [`ClaCommitsSeen`]), each
//! resolved against the worktree. It reads `contributions.cla` from the project config at the base
//! commit, never from the worktree, through the project setup helpers with the setup file at that
//! commit, as [`super::pr_labels`] does. A commit not seen before is first seen now, by the system
//! clock in UTC.
//!
//! On success it prints the rule's [`ClaCheckOutput`](mintswarm_domain::cla::ClaCheckOutput) as
//! JSON on stdout and exits 0; any unusable input, a config with no `contributions.cla` among
//! them, is one `cla: ` line on stderr, exit 2 and nothing on stdout. It makes no GitHub call and
//! reads no token.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::cla::{ClaCommitsSeen, PrSnapshot};
use mintswarm_domain::data_kinds::ClaSignaturesData;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde::de::DeserializeOwned;

use super::changed::{failure, setup_error};
use super::msw_vcs::checked_base;
use super::plan_args::{self, Spec};
use super::project_setup::{ConfigAt, checkout_view, config_at};
use crate::exec::git::{GitError, GitStore};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool cla --worktree DIR check --base COMMIT --pr PATH \
                         --signatures PATH --commits PATH";

/// The arguments of `check`.
const SPEC: Spec = Spec {
    required: &["--base", "--pr", "--signatures", "--commits"],
    optional: &[],
    usage: USAGE,
    issue: false,
};

/// Runs the tool on `argv`, the arguments after `tool cla --worktree DIR` exactly as given, in
/// the job's worktree `worktree`, writing the check's output to `stdout` or the one error line to
/// `stderr`. Failures to write either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match decide(argv, worktree) {
        Ok(text) => {
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "cla: {unusable}");
            Err(unusable)
        }
    }
}

/// The check's JSON and a newline, or why there is none.
fn decide(argv: &[OsString], worktree: &Path) -> Result<String, Unusable> {
    let rest = match argv.split_first() {
        Some((verb, rest)) if verb == "check" => rest,
        _ => return Err(Unusable::new(USAGE)),
    };
    let args = plan_args::parse(rest, &SPEC)?;
    let snapshot: PrSnapshot = read(worktree, args.required("--pr"), "--pr")?;
    let signatures: ClaSignaturesData =
        read(worktree, args.required("--signatures"), "--signatures")?;
    let seen: ClaCommitsSeen = read(worktree, args.required("--commits"), "--commits")?;

    let checkout = match GitStore::open_checkout(worktree) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err(Unusable::new("not in a repository")),
        Err(error) => return Err(failure(&error)),
    };
    let store = &checkout.store;
    let base = checked_base(store, args.required("--base"))
        .map_err(|setup| setup_error(&setup, "--base"))?;

    let output = match config_at(store, &base).map_err(Unusable::new)? {
        ConfigAt::Loaded { config, repository } => {
            let cla = checkout_view(&config, &repository)
                .map_err(Unusable::new)?
                .config()
                .cla()
                .ok_or_else(|| Unusable::new("no contributions.cla at the base"))?;
            mintswarm_rules::cla::check(
                &snapshot,
                cla,
                &signatures.signatures,
                &seen.commits,
                &now_utc(),
            )
        }
        ConfigAt::Unloaded { path, bytes, error } => {
            return Err(Unusable::new(match bytes {
                None => format!("no {path} at the base"),
                Some(_) => format!("{path} at the base: {error}"),
            }));
        }
    };

    let mut text = serde_json::to_string(&output)
        .map_err(|_| Unusable::new("cannot serialise the check's output"))?;
    text.push('\n');
    Ok(text)
}

/// The file at `path`, resolved against `worktree` and given as `flag`, read as `T`.
fn read<T: DeserializeOwned>(worktree: &Path, path: &str, flag: &str) -> Result<T, Unusable> {
    let bytes = std::fs::read(worktree.join(path))
        .map_err(|_| Unusable::new(format!("cannot read {flag} {path}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| Unusable::new(format!("{flag} {path} does not read: {error}")))
}

/// Now, as `YYYY-MM-DDTHH:MM:SSZ`.
fn now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    format_utc_seconds(secs)
}
