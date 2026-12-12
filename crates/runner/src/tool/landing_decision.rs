//! `mintswarm-runner tool landing-decision`, the Rust port of
//! `.mintswarm/dogfood/landing/decision.py` and its judgement layer, `landing/judgement.py`.
//!
//! It deletes a stale `.mintswarm/job/outputs/landing.json` first, checks its arguments with
//! [`super::plan_args`], reads the base and the head from one [`FreshStore`] of the working
//! directory's repository, takes the config's source path from the project config at the base
//! ([`config_source`]), binds the config at the base, both commits and their merge base with
//! [`landing_decision_binding`], and reads the plan, the facts ([`read_facts`]), the landing
//! floor's verdict `.mintswarm/job/outputs/landing-floor.json` and the landing document. It
//! applies [`mintswarm_rules::landing_decision::decide`], writes `landing.json` atomically,
//! prints `decision.py`'s one `landing decision: ` line to stderr and the PR comment to stdout.
//!
//! `--landing` is required under the base config's landing mode `shadow` and `judged`;
//! `--landing` and `--landing-model` are refused under `dangerously-auto`, which runs no landing
//! stage; under `human` every run is refused. The mode and the threshold are the base config's,
//! never the worktree's. A missing or mismatched verdict, facts file or landing document is not
//! unusable input: it makes that layer unusable, and unrelated histories give a floor layer that
//! cannot match. The arguments, files, stdout, the stderr of a decision and the exit codes follow
//! `decision.py`: 0 when `effective` is `auto`, 1 when it is `human`. An unusable run exits 2,
//! leaves no record and its stderr is one `landing-decision: ` line in Rust's wording; it runs no
//! process but git.
//!
//! Intended differences from `decision.py`, besides those of [`super::plan_args`]: a `--pr` past
//! `u64::MAX`, which matches `[1-9][0-9]*` and which Python's `int()` takes, is refused, exit 2
//! with `--pr must be a positive decimal integer: <value>`; and an unreadable plan is refused
//! before an invalid config is, where `decision.py` names the config first. Both orders exit 2.

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::Path;

use mintswarm_domain::records::{LayerStatus, Mode, Verdict as RuleVerdict};
use mintswarm_rules::exit::{Outcome, Unusable};
use mintswarm_rules::io_phrase;
use mintswarm_rules::landing_decision::{
    self, Input, Inputs, LANDING_REFUSED, LandingDocument, verdict,
};
use mintswarm_rules::py::repr_str;

use super::plan_args::{self, Spec};
use super::plan_decision::{as_input, band_name, decision_name, read_input};
use super::plan_floor::{config_source, git_probe, remove_stale};
use super::save_output::write_both;
use crate::exec::git::{BundleError, FreshStore, landing_decision_binding, read_facts};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool landing-decision --worktree DIR --pr N --components NAMES \
                         --plan PATH --base REF --head REF --facts PATH [--landing PATH \
                         [--landing-model MODEL]]";

/// The record, relative to the job's worktree.
pub const RECORD: &str = ".mintswarm/job/outputs/landing.json";

/// The arguments, `decision.py`'s `ARGS` and `OPTIONAL`.
const SPEC: Spec = Spec {
    required: &[
        "--pr",
        "--components",
        "--plan",
        "--base",
        "--head",
        "--facts",
    ],
    optional: &["--landing", "--landing-model"],
    usage: USAGE,
    issue: false,
};

/// Runs the tool on `argv`, the arguments after `tool landing-decision` exactly as given, in the
/// job's worktree `worktree`, writing what it reports to `stdout` and `stderr`. Failures to write
/// either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match decision(argv, worktree) {
        Ok((line, comment, outcome)) => {
            let _ = writeln!(stderr, "{line}");
            let _ = stdout.write_all(comment.as_bytes());
            let _ = stdout.flush();
            outcome
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "landing-decision: {unusable}");
            Err(unusable)
        }
    }
}

/// What a decision reports: the `landing decision:` line, the comment and the outcome.
type Report = (String, String, Outcome);

/// The report, or why there is no record.
fn decision(argv: &[OsString], cwd: &Path) -> Result<Report, Unusable> {
    if !remove_stale(cwd, RECORD) {
        return Err(Unusable::new(format!(
            "cannot delete the stale record {RECORD}"
        )));
    }
    let args = plan_args::parse(argv, &SPEC)?;
    let pr = pr_number(args.required("--pr"))?;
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
    let config = config_source(cwd, &fresh)?;
    let binding = landing_decision_binding(fresh.store(), &config, fresh.base().clone(), head)
        .map_err(|error| error.unusable())?;
    drop(fresh);

    let plan_path = args.required("--plan");
    let plan = std::fs::read(cwd.join(plan_path)).map_err(|error| {
        Unusable::new(format!(
            "cannot read the plan {plan_path}: {}",
            io_phrase::read_phrase(error.kind())
        ))
    })?;
    let facts_path = args.required("--facts");
    let facts = facts_input(read_facts(cwd, facts_path));
    let floor_verdict = read_input(&cwd.join(verdict::VERDICT));
    let landing_path = args.get("--landing");
    let landing = landing_path.map(|path| read_input(&cwd.join(path)));
    let model = args.get("--landing-model");

    let decided = landing_decision::decide(&Inputs {
        config: &binding.config,
        components: &components,
        plan_path,
        plan: &plan,
        base: &binding.base,
        head: &binding.head,
        merge_base: binding.merge_base.as_ref(),
        pr,
        facts_path,
        facts: match &facts {
            Ok(bytes) => Input::Bytes(bytes),
            Err(input) => *input,
        },
        verdict: as_input(&floor_verdict),
        landing: landing_path
            .zip(landing.as_ref())
            .map(|(path, read)| LandingDocument {
                path,
                input: as_input(read),
                model,
            }),
    })?;
    let record = decided.record();
    // decide sees no document for a lone --landing-model, so it is refused here, before the write
    if record.mode == Mode::DangerouslyAuto && model.is_some() {
        return Err(Unusable::new(LANDING_REFUSED));
    }
    write_both(&[(cwd.join(RECORD), decided.text())])
        .map_err(|_| Unusable::new(format!("cannot write the record {RECORD}")))?;

    let floor = &record.layers.floor;
    let floor_result = match (floor.status, floor.verdict) {
        (LayerStatus::Usable, Some(RuleVerdict::Clean)) => "clean",
        (LayerStatus::Usable, Some(RuleVerdict::Hit)) => "hit",
        _ => "unusable",
    };
    let judgement = &record.layers.judgement;
    let judged_as = match (judgement.status, judgement.band, judgement.confidence) {
        (LayerStatus::NotRun, _, _) => "not run".to_owned(),
        (LayerStatus::Usable, Some(band), Some(confidence)) => {
            format!("{} {confidence}", band_name(band))
        }
        _ => "unusable".to_owned(),
    };
    let line = format!(
        "landing decision: {} (mode {}, floor {floor_result}, judgement {judged_as}, would_be {})",
        decision_name(record.effective),
        record.mode.name(),
        decision_name(record.would_be),
    );
    Ok((line, decided.comment().to_owned(), decided.outcome()))
}

/// The PR's number `text` gives: a positive decimal integer, as `decision.py`'s `[1-9][0-9]*`,
/// that fits a `u64`.
fn pr_number(text: &str) -> Result<u64, Unusable> {
    let digits = text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    text.parse::<u64>().ok().filter(|_| digits).ok_or_else(|| {
        Unusable::new(format!(
            "--pr must be a positive decimal integer: {}",
            repr_str(text)
        ))
    })
}

/// The facts' bytes, or the input the decision reads in their place: missing when the file does
/// not exist, unreadable on any other refusal, a symbolic link or a file that is not regular
/// included. Both make the facts unusable, as `decision.py`'s `read_facts` has them.
fn facts_input(
    read: Result<mintswarm_rules::plan_floor::Item, BundleError>,
) -> Result<Vec<u8>, Input<'static>> {
    match read {
        Ok(item) => Ok(item.bytes),
        Err(BundleError::Document {
            source: Some(error),
            ..
        }) if error.kind() == ErrorKind::NotFound => Err(Input::Missing),
        Err(_) => Err(Input::Unreadable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pr_number_is_a_positive_decimal_integer() {
        assert_eq!(pr_number("7").ok(), Some(7));
        for text in [
            "0",
            "07",
            "-1",
            "+1",
            "",
            "1.0",
            "99999999999999999999",
            "٣",
        ] {
            assert!(pr_number(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_stale_record_is_removed_before_the_arguments_are_read() {
        let cwd = tempfile::tempdir().expect("a working directory");
        let record = cwd.path().join(RECORD);
        std::fs::create_dir_all(record.parent().expect("a parent")).expect("the outputs");
        std::fs::write(&record, "{}\n").expect("a stale record");
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let outcome = run(
            &[OsString::from("--bogus")],
            cwd.path(),
            &mut stdout,
            &mut stderr,
        );
        assert!(outcome.is_err());
        assert!(!record.exists());
        assert!(stdout.is_empty());
        let err = String::from_utf8(stderr).expect("UTF-8");
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.starts_with("landing-decision: "), "{err}");
    }
}
