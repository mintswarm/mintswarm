//! `mintswarm-runner tool decomposition-floor`, the Rust port of
//! `.mintswarm/dogfood/decomposition-approval/floor.py`.
//!
//! It deletes a stale `.mintswarm/job/outputs/floor.json` first, checks its arguments with
//! [`super::plan_args`], reads the base from a [`FreshStore`] of the job's worktree's
//! repository, takes the config's source path from the project config at the base
//! ([`config_source`]), builds the bundle with [`decomposition_floor_bundle`], applies
//! [`mintswarm_rules::decomposition_floor::floor`], writes `floor.json` atomically, and prints one
//! line per rule and then `floor: hit` or `floor: clean`. The arguments, files, stdout and exit
//! codes follow `floor.py`; an unusable run's stderr is one `decomposition-floor: ` line in Rust's
//! wording, and it runs no `yq` and no Python.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_rules::decomposition_floor;
use mintswarm_rules::exit::{Outcome, Unusable};

use super::plan_args::{self, Spec};
use super::plan_floor::{config_source, git_probe, remove_stale};
use super::save_output::write_both;
use crate::exec::git::{FreshStore, decomposition_floor_bundle};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool decomposition-floor --worktree DIR --decomposition PATH \
                         --issue-document PATH --base REF";

/// The verdict, relative to the job's worktree.
pub const VERDICT: &str = ".mintswarm/job/outputs/floor.json";

/// The arguments, `floor.py`'s `ARGS`, all required.
const SPEC: Spec = Spec {
    required: &["--decomposition", "--issue-document", "--base"],
    optional: &[],
    usage: USAGE,
    issue: false,
};

/// Runs the tool on `argv`, the arguments after `tool decomposition-floor` exactly as given, in
/// the job's worktree `worktree`, writing what it reports to `stdout` and `stderr`. Failures to
/// write either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match floor(argv, worktree) {
        Ok((lines, outcome)) => {
            let _ = stdout.write_all(lines.as_bytes());
            outcome
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "decomposition-floor: {unusable}");
            Err(unusable)
        }
    }
}

/// The floor's stdout and the outcome, or why there is no verdict.
fn floor(argv: &[OsString], cwd: &Path) -> Result<(String, Outcome), Unusable> {
    if !remove_stale(cwd, VERDICT) {
        return Err(Unusable::new(format!(
            "cannot delete the stale verdict {VERDICT}"
        )));
    }
    let args = plan_args::parse(argv, &SPEC)?;
    let fresh = FreshStore::from_checkout(cwd, args.required("--base"), &git_probe())
        .map_err(|error| error.unusable())?;
    let config = config_source(cwd, &fresh)?;
    let bundle = decomposition_floor_bundle(
        fresh.store(),
        &config,
        fresh.base().clone(),
        cwd,
        args.required("--decomposition"),
        args.required("--issue-document"),
    )
    .map_err(|error| error.unusable())?;
    drop(fresh);
    let floor = decomposition_floor::floor(&bundle)?;
    write_both(&[(cwd.join(VERDICT), &floor.text())])
        .map_err(|_| Unusable::new(format!("cannot write the verdict {VERDICT}")))?;
    Ok((floor.lines(), floor.outcome()))
}
