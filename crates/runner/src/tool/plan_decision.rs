//! `mintswarm-runner tool plan-decision`, the Rust port of
//! `.mintswarm/dogfood/plan-approval/decision.py`.
//!
//! It deletes a stale `.mintswarm/job/outputs/decision.json` first, checks its arguments with
//! [`super::plan_args`], builds the floor's bundle from a [`FreshStore`] as
//! [`super::plan_floor`] does, reads the floor verdict and the assessment, applies
//! [`mintswarm_rules::plan_decision::decide`], writes `decision.json` atomically, prints the
//! `decision:` line to stderr, after a `warning: ` line for each mode the config
//! sets to `dangerously-auto`, and the comment, when there is one, to stdout. The five assessment
//! arguments are given together or not at all: required under `shadow` and `judged`, refused
//! under `dangerously-auto`, which runs no assessment. `--assessment-artefact` is the assessment
//! artefact's number on the issue, a positive decimal integer, and `--repo` the repository the
//! issue is in, `owner/name`; the comments' link to the assessment is rendered from the two and
//! the issue, and the record keeps the number. The glossary files
//! the auto-approval comment lists the plan's changes against are read from the same store at
//! the base ([`glossary_files`]); a store that cannot read them leaves the comment saying so.
//! The arguments, files, stdout and exit codes follow `decision.py`; an unusable run's stderr is
//! one `plan-decision: ` line in Rust's wording, and it runs no `yq` and no Python.
//!
//! Intended differences from `decision.py`, besides those of [`super::plan_args`]: an `--issue`
//! or an `--assessment-artefact` past `u64::MAX`, which matches `[1-9][0-9]*` and which Python's
//! `int()` takes, is refused, exit 2 with `<name> must be a positive decimal integer: <value>`.

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::Path;

use mintswarm_domain::records::{Band, Decision, LayerStatus, Verdict as RuleVerdict};
use mintswarm_rules::exit::{Outcome, Unusable};
use mintswarm_rules::plan_decision::{self, Assessment, Input, Inputs};

use super::plan_args::{self, Spec};
use super::plan_floor::{self, config_source, git_probe, remove_stale};
use super::save_output::write_both;
use crate::exec::git::{Documents, FreshStore, glossary_files, plan_floor_bundle};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool plan-decision --worktree DIR --issue N --components NAMES \
                         --plan PATH --issue-document PATH --analysis PATH [--assessment PATH \
                         --assessment-artefact N --repo OWNER/NAME --harness NAME --model NAME] \
                         --base REF [--screen PATH]";

/// The record, relative to the job's worktree.
pub const RECORD: &str = ".mintswarm/job/outputs/decision.json";

/// The arguments, `decision.py`'s `REQUIRED` and `OPTIONAL`.
const SPEC: Spec = Spec {
    required: &[
        "--issue",
        "--components",
        "--plan",
        "--issue-document",
        "--analysis",
        "--base",
    ],
    optional: &[
        "--assessment",
        "--assessment-artefact",
        "--repo",
        "--harness",
        "--model",
        "--screen",
    ],
    usage: USAGE,
    issue: true,
};

/// The assessment arguments, given together or not at all, in the order a missing one is named.
const ASSESSMENT: [&str; 5] = [
    "--assessment",
    "--assessment-artefact",
    "--repo",
    "--harness",
    "--model",
];

/// Runs the tool on `argv`, the arguments after `tool plan-decision` exactly as given, in the
/// job's worktree `worktree`, writing what it reports to `stdout` and `stderr`. Failures to write
/// either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match decision(argv, worktree) {
        Ok((warnings, line, comment, outcome)) => {
            for warning in warnings {
                let _ = writeln!(stderr, "warning: {warning}");
            }
            let _ = writeln!(stderr, "{line}");
            if let Some(comment) = comment {
                let _ = stdout.write_all(comment.as_bytes());
                let _ = stdout.flush();
            }
            outcome
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "plan-decision: {unusable}");
            Err(unusable)
        }
    }
}

/// What a decision reports: the config's warnings, the `decision:` line, the comment and the
/// outcome.
type Report = (Vec<String>, String, Option<String>, Outcome);

/// The report, or why there is no record.
fn decision(argv: &[OsString], cwd: &Path) -> Result<Report, Unusable> {
    if !remove_stale(cwd, RECORD) {
        return Err(Unusable::new(format!(
            "cannot delete the stale record {RECORD}"
        )));
    }
    let args = plan_args::parse(argv, &SPEC)?;
    let issue_text = args.required("--issue");
    let issue: u64 = issue_text.parse().map_err(|_| {
        Unusable::new(format!(
            "--issue must be a positive decimal integer: {}",
            mintswarm_rules::py::repr_str(issue_text)
        ))
    })?;
    let given = ASSESSMENT.iter().any(|name| args.get(name).is_some());
    let missing: Vec<&str> = ASSESSMENT
        .into_iter()
        .filter(|name| given && args.get(name).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(Unusable::new(format!(
            "missing {}; {USAGE}",
            missing.join(", ")
        )));
    }
    let artefact = args
        .get("--assessment-artefact")
        .map(artefact_number)
        .transpose()?;
    if let Some(repo) = args.get("--repo")
        && !is_repo(repo)
    {
        return Err(Unusable::new(format!(
            "--repo must be OWNER/NAME: {}",
            mintswarm_rules::py::repr_str(repo)
        )));
    }
    let components = args.components();
    let documents = Documents {
        plan: args.required("--plan").to_owned(),
        issue_document: Some(args.required("--issue-document").to_owned()),
        analysis: Some(args.required("--analysis").to_owned()),
        screen: args.get("--screen").map(str::to_owned),
    };
    let fresh = FreshStore::from_checkout(cwd, args.required("--base"), &git_probe())
        .map_err(|error| error.unusable())?;
    let config = config_source(cwd, &fresh)?;
    let bundle = plan_floor_bundle(
        fresh.store(),
        &config,
        fresh.base().clone(),
        &components,
        cwd,
        &documents,
    )
    .map_err(|error| error.unusable())?;
    let glossary = glossary_files(fresh.store(), &bundle.base.commit).ok();
    drop(fresh);

    let verdict = read_input(&cwd.join(plan_floor::VERDICT));
    let assessment_path = args.get("--assessment");
    let assessment = assessment_path.map(|path| read_input(&cwd.join(path)));
    let decided = plan_decision::decide(&Inputs {
        bundle: &bundle,
        issue,
        verdict: as_input(&verdict),
        assessment: assessment_path.zip(assessment.as_ref()).zip(artefact).map(
            |((path, read), artefact)| Assessment {
                path,
                input: as_input(read),
                artefact,
                repo: args.required("--repo"),
                harness: args.required("--harness"),
                model: args.required("--model"),
            },
        ),
        glossary: glossary.as_deref(),
    })?;
    write_both(&[(cwd.join(RECORD), decided.text())])
        .map_err(|_| Unusable::new(format!("cannot write the record {RECORD}")))?;

    let record = decided.record();
    let floor = match (record.layers.floor.status, record.layers.floor.verdict) {
        (LayerStatus::Usable, Some(RuleVerdict::Hit)) => "hit",
        (LayerStatus::Usable, Some(RuleVerdict::Clean)) => "clean",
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
        "decision: {} (mode {}, floor {floor}, judgement {judged_as}, judged {})",
        decision_name(record.decision),
        record.mode.name(),
        decision_name(record.judged_decision),
    );
    Ok((
        decided.warnings().to_vec(),
        line,
        decided.comment().map(str::to_owned),
        decided.outcome(),
    ))
}

/// The assessment artefact's number `text` gives: a positive decimal integer, as `decision.py`'s
/// `[1-9][0-9]*`, that fits a `u64`.
fn artefact_number(text: &str) -> Result<u64, Unusable> {
    let digits = text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    text.parse::<u64>().ok().filter(|_| digits).ok_or_else(|| {
        Unusable::new(format!(
            "--assessment-artefact must be a positive decimal integer: {}",
            mintswarm_rules::py::repr_str(text)
        ))
    })
}

/// Whether `text` is a repository `owner/name`, as `decision.py`'s `REPO` reads it: two
/// non-empty segments of ASCII letters, digits, `-`, `_` and `.`.
fn is_repo(text: &str) -> bool {
    let segment = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    text.split_once('/')
        .is_some_and(|(owner, name)| segment(owner) && segment(name))
}

/// A file the decision reads, as `decision.py` reads it: missing when it does not exist,
/// unreadable on any other error, a directory included. [`super::landing_decision`] reads its
/// verdict and landing document with it too.
pub(super) enum Read {
    Missing,
    Unreadable,
    Bytes(Vec<u8>),
}

pub(super) fn read_input(path: &Path) -> Read {
    match std::fs::read(path) {
        Ok(bytes) => Read::Bytes(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => Read::Missing,
        Err(_) => Read::Unreadable,
    }
}

pub(super) fn as_input(read: &Read) -> Input<'_> {
    match read {
        Read::Missing => Input::Missing,
        Read::Unreadable => Input::Unreadable,
        Read::Bytes(bytes) => Input::Bytes(bytes),
    }
}

/// A decision's name in the records.
pub(super) fn decision_name(decision: Decision) -> &'static str {
    match decision {
        Decision::Auto => "auto",
        Decision::Human => "human",
    }
}

/// A band's name in the records.
pub(super) fn band_name(band: Band) -> &'static str {
    match band {
        Band::Safe => "safe",
        Band::LikelySafe => "likely-safe",
        Band::NeedsReview => "needs-review",
        Band::Uncertain => "uncertain",
        Band::Blocked => "blocked",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issue_past_u64_is_refused() {
        let cwd = tempfile::tempdir().expect("a working directory");
        let issue = "99999999999999999999";
        let argv: Vec<OsString> = [
            "--issue",
            issue,
            "--components",
            "runner",
            "--plan",
            "plan.md",
            "--issue-document",
            "issue.md",
            "--analysis",
            "analysis.md",
            "--assessment",
            "assessment.md",
            "--assessment-artefact",
            "3",
            "--repo",
            "octo/widgets",
            "--base",
            "HEAD",
            "--harness",
            "claude",
            "--model",
            "sonnet",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let outcome = run(&argv, cwd.path(), &mut stdout, &mut stderr);
        let unusable = outcome.expect_err("the issue is refused");
        assert_eq!(
            unusable.message(),
            format!("--issue must be a positive decimal integer: '{issue}'")
        );
        assert_eq!(
            String::from_utf8(stderr).expect("UTF-8"),
            format!("plan-decision: --issue must be a positive decimal integer: '{issue}'\n")
        );
        assert!(stdout.is_empty());
    }

    #[test]
    fn an_artefact_number_is_a_positive_decimal_integer() {
        assert_eq!(artefact_number("7").ok(), Some(7));
        for text in [
            "0",
            "07",
            "-1",
            "+1",
            "",
            "1.0",
            "99999999999999999999",
            "https://github.com/o/r/issues/7/artifacts/3",
        ] {
            let error = artefact_number(text).expect_err(text);
            assert!(
                error
                    .message()
                    .starts_with("--assessment-artefact must be a positive decimal integer: "),
                "{text}"
            );
        }
    }

    #[test]
    fn a_repository_is_owner_and_name() {
        for text in ["o/r", "Octo-1/wid_gets.rs"] {
            assert!(is_repo(text), "{text}");
        }
        for text in [
            "",
            "o",
            "o/",
            "/r",
            "o/r/x",
            "o r/x",
            "https://github.com/o/r",
        ] {
            assert!(!is_repo(text), "{text}");
        }
    }
}
