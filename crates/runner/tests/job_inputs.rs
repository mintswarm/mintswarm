//! `mintswarm-runner tool job-inputs`, called in-process on temporary upstream worktrees and a
//! new job's worktree, and through the built binary for its exit code. The new job's worktree
//! holds `inputs/parent/`, `inputs/rounds/` and `inputs/artefacts/parent/` beforehand, so every
//! test can see that the tool leaves them alone. Failures are checked by exit class and the tool's
//! own wording only.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_rules::binding::digest;
use mintswarm_runner::tool::job_inputs;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

const ARTEFACTS: &str = ".mintswarm/job/inputs/artefacts";

const PLAN: &str =
    "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n---\n# Plan: x\n";
const HANDOFF: &str = "---\nstatus: complete\nartefact: handoff\nquestions: []\nreason: \"\"\nverification: []\n---\n\
     # Handoff: x\n";

/// What a run gave.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// Runs the tool in-process in `cwd` on `records`.
fn call(cwd: &Path, records: &[&Path]) -> Ran {
    let operands: Vec<OsString> = records.iter().map(|r| r.as_os_str().to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let outcome = job_inputs::run(&operands, cwd, &mut out, &mut err);
    Ran {
        code: mintswarm_rules::exit::code(&outcome),
        stdout: String::from_utf8(out).expect("stdout is UTF-8"),
        stderr: String::from_utf8(err).expect("stderr is UTF-8"),
    }
}

/// Every file under `dir`, by its path relative to `dir`, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).expect("the directory is readable") {
            let path = entry.expect("an entry is readable").path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let bytes = fs::read(&path).expect("the file is readable");
                found.insert(
                    path.strip_prefix(root).expect("under root").to_owned(),
                    bytes,
                );
            }
        }
    }
    let mut found = BTreeMap::new();
    if dir.exists() {
        walk(dir, dir, &mut found);
    }
    found
}

/// A record as a saver writes it, listing `outputs`, each `(kind, path, sha256)`.
fn record_text(artefact: &str, outputs: &[(&str, &str, String)]) -> String {
    let outputs: Vec<serde_json::Value> = outputs
        .iter()
        .map(|(kind, path, sha256)| serde_json::json!({"kind": kind, "path": path, "sha256": sha256}))
        .collect();
    let record = serde_json::json!({
        "status": "complete",
        "artefact": artefact,
        "round": 1,
        "outputs": outputs,
        "questions": [],
        "reason": "",
        "commit": null,
        "pr_title": null,
    });
    format!("{}\n", serde_json::to_string_pretty(&record).expect("JSON"))
}

/// An upstream worktree under `root/name` holding `outputs/<file>` with `text`, and its record
/// `outputs/<record>`, whose path is absolute or, with `relative`, as ship records it. Gives the
/// record's path.
fn upstream(
    root: &Path,
    name: &str,
    kind: &str,
    file: &str,
    record: &str,
    text: &str,
    relative: bool,
) -> PathBuf {
    let worktree = root.join(name);
    let outputs = worktree.join(".mintswarm/job/outputs");
    fs::create_dir_all(&outputs).expect("an outputs directory");
    let document = outputs.join(file);
    fs::write(&document, text).expect("the document is written");
    let recorded = if relative {
        format!(".mintswarm/job/outputs/{file}")
    } else {
        document.to_string_lossy().into_owned()
    };
    let path = outputs.join(record);
    let text = record_text(kind, &[(kind, &recorded, digest(text.as_bytes()))]);
    fs::write(&path, text).expect("the record is written");
    path
}

/// A new job's worktree under `root/new`, with parent artefacts and per-round inputs in place.
fn new_job(root: &Path) -> PathBuf {
    let worktree = root.join("new");
    let inputs = worktree.join(".mintswarm/job/inputs");
    for (path, text) in [
        ("parent/design.md", "# Parent design\n"),
        ("rounds/review-1/review.md", "# Review round 1\n"),
        (
            "artefacts/parent/decomposition.md",
            "# Parent decomposition\n",
        ),
        ("issue.md", "# Issue\n"),
    ] {
        let path = inputs.join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        fs::write(path, text).expect("an input is written");
    }
    worktree
}

/// Two upstream jobs and a new one: the plan's record holds an absolute path, as `save-output.sh`
/// writes it, and the handoff's a relative one, as ship writes it.
fn two_upstream_jobs() -> (TempDir, PathBuf, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let plan = upstream(
        dir.path(),
        "plan-job",
        "plan",
        "plan.md",
        "plan.result.json",
        PLAN,
        false,
    );
    let handoff = upstream(
        dir.path(),
        "ship-job",
        "handoff",
        "handoff.md",
        "handoff.result.json",
        HANDOFF,
        true,
    );
    let job = new_job(dir.path());
    (dir, job, plan, handoff)
}

#[test]
fn lays_out_documents_from_two_upstream_jobs() {
    let (_dir, job, plan, handoff) = two_upstream_jobs();
    let ran = call(&job, &[&plan, &handoff]);
    assert_eq!((ran.code, ran.stderr.as_str()), (0, ""), "{ran:?}");
    assert_eq!(
        ran.stdout,
        format!(
            "laid out {ARTEFACTS}/plan.md and plan.result.json\n\
             laid out {ARTEFACTS}/handoff.md and handoff.result.json\n"
        )
    );
    let artefacts = job.join(ARTEFACTS);
    assert_eq!(
        fs::read(artefacts.join("plan.md")).expect("plan"),
        PLAN.as_bytes()
    );
    assert_eq!(
        fs::read(artefacts.join("handoff.md")).expect("handoff"),
        HANDOFF.as_bytes()
    );
    assert_eq!(
        fs::read(artefacts.join("plan.result.json")).expect("plan record"),
        fs::read(&plan).expect("the upstream plan record")
    );
    assert_eq!(
        fs::read(artefacts.join("handoff.result.json")).expect("handoff record"),
        fs::read(&handoff).expect("the upstream handoff record")
    );
}

#[test]
fn a_relative_record_operand_is_taken_against_the_working_directory() {
    let (dir, job, plan, _) = two_upstream_jobs();
    let relative = Path::new("..").join(plan.strip_prefix(dir.path()).expect("under the root"));
    let ran = call(&job, &[&relative]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        fs::read(job.join(ARTEFACTS).join("plan.md")).expect("plan"),
        PLAN.as_bytes()
    );
}

#[test]
fn the_record_is_named_after_its_document() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let review = upstream(
        dir.path(),
        "review-job",
        "review",
        "review.md",
        "decomposition-review-1.result.json",
        "---\nstatus: complete\n---\n# Review\n",
        false,
    );
    let job = new_job(dir.path());
    let ran = call(&job, &[&review]);
    assert_eq!(ran.code, 0, "{ran:?}");
    let artefacts = job.join(ARTEFACTS);
    assert!(artefacts.join("review.result.json").is_file());
    assert!(
        !artefacts
            .join("decomposition-review-1.result.json")
            .exists()
    );
}

#[test]
fn a_sha256_mismatch_lays_out_nothing() {
    let (_dir, job, plan, handoff) = two_upstream_jobs();
    let document = handoff.with_file_name("handoff.md");
    fs::write(&document, "# Handoff: changed\n").expect("the document changes");
    let before = snapshot(&job);
    let ran = call(&job, &[&plan, &handoff]);
    assert_eq!(ran.code, 1, "{ran:?}");
    assert_eq!(ran.stdout, "");
    assert!(
        ran.stderr.contains("does not match the sha256"),
        "{}",
        ran.stderr
    );
    assert_eq!(snapshot(&job), before);
}

#[test]
fn the_binary_exits_non_zero_on_a_mismatch() {
    let (_dir, job, plan, _) = two_upstream_jobs();
    fs::write(plan.with_file_name("plan.md"), "# Plan: changed\n").expect("the document changes");
    let before = snapshot(&job);
    let output = Command::new(BIN)
        .args(["tool", "job-inputs", "--worktree", "."])
        .arg(&plan)
        .current_dir(&job)
        .output()
        .expect("the binary runs");
    assert_ne!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(snapshot(&job), before);
}

#[test]
fn writes_nothing_under_parent_or_rounds() {
    let (_dir, job, plan, handoff) = two_upstream_jobs();
    let inputs = job.join(".mintswarm/job/inputs");
    let watched = ["parent", "rounds", "artefacts/parent"];
    let before: Vec<_> = watched.iter().map(|d| snapshot(&inputs.join(d))).collect();
    let ran = call(&job, &[&plan, &handoff]);
    assert_eq!(ran.code, 0, "{ran:?}");
    let after: Vec<_> = watched.iter().map(|d| snapshot(&inputs.join(d))).collect();
    assert_eq!(after, before);
    assert!(before.iter().all(|files| !files.is_empty()));
}

#[test]
fn a_name_clash_refuses_the_run() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let first = upstream(
        dir.path(),
        "one",
        "plan",
        "plan.md",
        "plan.result.json",
        PLAN,
        false,
    );
    let second = upstream(
        dir.path(),
        "two",
        "plan",
        "plan.md",
        "plan.result.json",
        "---\nstatus: complete\n---\n# Plan: other\n",
        false,
    );
    let job = new_job(dir.path());
    let before = snapshot(&job);
    let ran = call(&job, &[&first, &second]);
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(
        ran.stderr.contains("two records name plan.md"),
        "{}",
        ran.stderr
    );
    assert_eq!(snapshot(&job), before);
}

#[test]
fn a_record_without_exactly_one_output_is_refused() {
    let (dir, job, plan, _) = two_upstream_jobs();
    let document = plan.with_file_name("plan.md");
    let path = document.to_string_lossy().into_owned();
    let sha256 = digest(PLAN.as_bytes());
    for (name, outputs) in [
        ("none.result.json", vec![]),
        (
            "two.result.json",
            vec![
                ("plan", path.as_str(), sha256.clone()),
                ("plan", path.as_str(), sha256.clone()),
            ],
        ),
    ] {
        let record = dir.path().join(name);
        fs::write(&record, record_text("plan", &outputs)).expect("the record is written");
        let before = snapshot(&job);
        let ran = call(&job, &[&plan, &record]);
        assert_eq!(ran.code, 1, "{name}: {ran:?}");
        assert!(ran.stderr.contains("outputs, not one"), "{}", ran.stderr);
        assert_eq!(snapshot(&job), before, "{name}");
    }
}

#[test]
fn reserved_names_are_refused() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let job = new_job(dir.path());
    for name in ["parent", "rounds"] {
        let record = upstream(
            dir.path(),
            &format!("{name}-job"),
            "plan",
            name,
            "record.result.json",
            PLAN,
            false,
        );
        let before = snapshot(&job);
        let ran = call(&job, &[&record]);
        assert_eq!(ran.code, 1, "{name}: {ran:?}");
        assert!(ran.stderr.contains("is a reserved name"), "{}", ran.stderr);
        assert_eq!(snapshot(&job), before, "{name}");
    }
}

#[test]
fn a_relative_path_without_an_upstream_root_is_refused() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let job = new_job(dir.path());
    let record = dir.path().join("loose/handoff.result.json");
    fs::create_dir_all(record.parent().expect("a parent")).expect("a directory");
    let text = record_text(
        "handoff",
        &[(
            "handoff",
            ".mintswarm/job/outputs/handoff.md",
            digest(HANDOFF.as_bytes()),
        )],
    );
    fs::write(&record, text).expect("the record is written");
    let before = snapshot(&job);
    let ran = call(&job, &[&record]);
    assert_eq!(ran.code, 1, "{ran:?}");
    assert_eq!(snapshot(&job), before);
}

#[test]
fn a_refresh_replaces_only_the_files_it_writes() {
    let (_dir, job, plan, handoff) = two_upstream_jobs();
    assert_eq!(call(&job, &[&plan, &handoff]).code, 0);
    let artefacts = job.join(ARTEFACTS);
    fs::write(artefacts.join("notes.md"), "# Notes\n").expect("another input");
    let revised = "---\nstatus: complete\nartefact: plan\n---\n# Plan: revised\n";
    fs::write(plan.with_file_name("plan.md"), revised).expect("the plan is saved again");
    let text = record_text(
        "plan",
        &[(
            "plan",
            plan.with_file_name("plan.md").to_str().expect("UTF-8"),
            digest(revised.as_bytes()),
        )],
    );
    fs::write(&plan, &text).expect("its record is saved again");
    let ran = call(&job, &[&plan]);
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        fs::read(artefacts.join("plan.md")).expect("plan"),
        revised.as_bytes()
    );
    assert_eq!(
        fs::read_to_string(artefacts.join("plan.result.json")).expect("record"),
        text
    );
    assert_eq!(
        fs::read(artefacts.join("handoff.md")).expect("handoff"),
        HANDOFF.as_bytes()
    );
    assert!(artefacts.join("notes.md").is_file());
    assert!(artefacts.join("parent/decomposition.md").is_file());
}

#[test]
fn a_cwd_without_a_job_directory_writes_nothing() {
    let (dir, _job, plan, _) = two_upstream_jobs();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("a directory");
    let ran = call(&elsewhere, &[&plan]);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(
        ran.stderr.contains("holds no .mintswarm/job"),
        "{}",
        ran.stderr
    );
    assert!(snapshot(&elsewhere).is_empty());
    assert!(!elsewhere.join(".mintswarm").exists());
}

#[test]
fn unreadable_inputs_exit_2_and_write_nothing() {
    let (dir, job, plan, _) = two_upstream_jobs();
    let missing = dir.path().join("missing.result.json");
    let garbled = dir.path().join("garbled.result.json");
    fs::write(&garbled, "{\"status\": 1}\n").expect("a garbled record");
    for record in [&missing, &garbled] {
        let before = snapshot(&job);
        let ran = call(&job, &[&plan, record]);
        assert_eq!(ran.code, 2, "{ran:?}");
        assert_eq!(snapshot(&job), before);
    }
}

#[test]
fn usage_errors_exit_2() {
    let (_dir, job, plan, _) = two_upstream_jobs();
    let usage = format!("{}\n", job_inputs::USAGE);
    for operands in [
        vec![],
        vec![Path::new("--help")],
        vec![plan.as_path(), Path::new("--x")],
    ] {
        let ran = call(&job, &operands);
        assert_eq!(
            (ran.code, ran.stdout.as_str(), ran.stderr.as_str()),
            (2, "", usage.as_str()),
            "{operands:?}"
        );
    }
    let output = Command::new(BIN)
        .args(["tool", "job-inputs", "--worktree", "."])
        .current_dir(&job)
        .output()
        .expect("the binary runs");
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&output.stderr), usage);
}

#[test]
fn a_failed_rename_on_a_refresh_keeps_the_earlier_copies() {
    let (_dir, job, plan, handoff) = two_upstream_jobs();
    assert_eq!(call(&job, &[&plan, &handoff]).code, 0);
    let artefacts = job.join(ARTEFACTS);
    // the handoff record's target becomes a non-empty directory, so its rename fails after the
    // plan, its record and the handoff have been renamed into place
    let blocked = artefacts.join("handoff.result.json");
    fs::remove_file(&blocked).expect("the earlier record is removed");
    fs::create_dir(&blocked).expect("a directory where the record goes");
    fs::write(blocked.join("keep"), "").expect("a file that keeps the directory non-empty");
    let revised = "---\nstatus: complete\nartefact: plan\n---\n# Plan: revised\n";
    let document = plan.with_file_name("plan.md");
    fs::write(&document, revised).expect("the plan is saved again");
    let text = record_text(
        "plan",
        &[(
            "plan",
            document.to_str().expect("UTF-8"),
            digest(revised.as_bytes()),
        )],
    );
    fs::write(&plan, text).expect("its record is saved again");
    let before = snapshot(&job);
    let ran = call(&job, &[&plan, &handoff]);
    assert_eq!(ran.code, 2, "{ran:?}");
    assert_eq!(snapshot(&job), before);
    assert_eq!(
        fs::read(artefacts.join("plan.md")).expect("the earlier plan"),
        PLAN.as_bytes()
    );
}
