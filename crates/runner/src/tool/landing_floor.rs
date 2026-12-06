//! `mintswarm-runner tool landing-floor`, the Rust port of `.mintswarm/dogfood/landing/floor.py`.
//!
//! It deletes a stale `.mintswarm/job/outputs/landing-floor.json` first, checks its arguments
//! with [`super::plan_args`], reads the base and the head from one [`FreshStore`] of the working
//! directory's repository, takes the config's source path from the project config at the base
//! ([`config_source`]), builds the bundle with [`landing_floor_bundle`], applies
//! [`mintswarm_rules::landing_floor::floor`], writes `landing-floor.json` atomically, and prints
//! one line per rule, an `evidence: ` line for each line-limit overrun and then `floor: hit` or
//! `floor: clean`. Each config warning, one for each mode set to `dangerously-auto`, goes to
//! stderr as a `warning: ` line, as `floor.py` prints it. The arguments, files, stdout and exit
//! codes follow `floor.py`; an unusable run's stderr is one `landing-floor: ` line in Rust's
//! wording, and it runs no process but git.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::records::Verdict as RuleVerdict;
use mintswarm_rules::exit::{Outcome, Unusable};
use mintswarm_rules::landing_floor;
use mintswarm_rules::py::repr_str;
use mintswarm_rules::readiness::printable;

use super::plan_args::{self, Spec};
use super::plan_floor::{config_source, git_probe, remove_stale};
use super::save_output::write_both;
use crate::exec::git::{FreshStore, LandingInputs, landing_floor_bundle};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool landing-floor --worktree DIR --plan PATH --components NAMES \
                         --base REF --head REF --facts PATH";

/// The verdict, relative to the job's worktree.
pub const VERDICT: &str = ".mintswarm/job/outputs/landing-floor.json";

/// The arguments, all five required, as `floor.py` requires them.
const SPEC: Spec = Spec {
    required: &["--plan", "--components", "--base", "--head", "--facts"],
    optional: &[],
    usage: USAGE,
    issue: false,
};

/// Runs the tool on `argv`, the arguments after `tool landing-floor` exactly as given, in the
/// job's worktree `worktree`, writing what it reports to `stdout` and `stderr`. Failures to write
/// either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match floor(argv, worktree) {
        Ok((lines, warnings, outcome)) => {
            for warning in warnings {
                let _ = writeln!(stderr, "warning: {warning}");
            }
            let _ = stdout.write_all(lines.as_bytes());
            outcome
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "landing-floor: {unusable}");
            Err(unusable)
        }
    }
}

/// The name of a rule's result or of the verdict.
fn name(verdict: RuleVerdict) -> &'static str {
    match verdict {
        RuleVerdict::Hit => "hit",
        RuleVerdict::Clean => "clean",
    }
}

/// The floor's stdout, the config's warnings and the outcome, or why there is no verdict.
fn floor(argv: &[OsString], cwd: &Path) -> Result<(String, Vec<String>, Outcome), Unusable> {
    if !remove_stale(cwd, VERDICT) {
        return Err(Unusable::new(format!(
            "cannot delete the stale verdict {VERDICT}"
        )));
    }
    let args = plan_args::parse(argv, &SPEC)?;
    let head = args.required("--head");
    if head.starts_with('-') {
        return Err(Unusable::new(format!(
            "--head must not start with '-': {}",
            repr_str(head)
        )));
    }
    let components = args.components();
    let fresh =
        FreshStore::from_checkout_with_head(cwd, args.required("--base"), head, &git_probe())
            .map_err(|error| error.unusable())?;
    let Some(head) = fresh.head().cloned() else {
        return Err(Unusable::new("the fresh object store holds no head"));
    };
    let inputs = LandingInputs {
        plan: args.required("--plan"),
        facts: args.required("--facts"),
        components: &components,
    };
    let config = config_source(cwd, &fresh)?;
    let bundle = landing_floor_bundle(
        fresh.store(),
        &config,
        fresh.base().clone(),
        head,
        cwd,
        &inputs,
    )
    .map_err(|error| error.unusable())?;
    drop(fresh);
    let floor = landing_floor::floor(&bundle)?;
    write_both(&[(cwd.join(VERDICT), &floor.text())])
        .map_err(|_| Unusable::new(format!("cannot write the verdict {VERDICT}")))?;

    let record = floor.record();
    let mut lines = String::new();
    for rule in &record.rules {
        lines.push_str(&format!("{:<7} {}", name(rule.result), rule.rule));
        if let Some(first) = rule.reasons.first() {
            lines.push_str(&format!(": {}", printable(first)));
        }
        lines.push('\n');
    }
    for reason in &record.evidence {
        lines.push_str(&format!("evidence: {}\n", printable(reason)));
    }
    lines.push_str(&format!("floor: {}\n", name(record.verdict)));
    Ok((lines, floor.warnings().to_vec(), floor.outcome()))
}
