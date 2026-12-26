//! `mintswarm-runner tool save-output` run as the built binary, each case in a temporary
//! directory of its own, against the exit code, stdout, stderr and directory contents written in
//! the test: a frontmatter reply is saved with its record, a transcript names the message it saved
//! from, a rejected reply prints the fault and the broken rule and leaves no file, and a usage
//! error, a missing or bad `--round`, an unreadable input or an unwritable output is refused with
//! exit 2 and leaves the directory as it was.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use mintswarm_rules::binding::digest;
use mintswarm_rules::output::{CONTENT_RULE, STAGES, capture};

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The names in `dir`, sorted.
fn names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .expect("the directory is readable")
        .map(|entry| {
            entry
                .expect("an entry is readable")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// Runs `mintswarm-runner tool save-output` with `operands` in `dir`.
fn save_output<S: AsRef<OsStr>>(dir: &Path, operands: &[S]) -> Output {
    Command::new(BIN)
        .arg("tool")
        .arg("save-output")
        .args(operands)
        .current_dir(dir)
        .output()
        .expect("mintswarm-runner runs")
}

/// The document of [`REPLY`], as saved.
const DOCUMENT: &str = "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n\
                        findings: []\n---\n\
                        # Review\n\nAll good.\n";

/// A reply that `--text` saves.
const REPLY: &str = "````markdown\n---\nstatus: complete\nartefact: review\nquestions: []\n\
                     reason: \"\"\nfindings: []\n---\n# Review\n\nAll good.\n````\n";

/// What a run gave: its exit code, stdout, stderr and the paths left in its directory.
#[derive(Debug, PartialEq)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    left: Vec<String>,
}

impl Ran {
    fn of(run: &Output, dir: &Path) -> Self {
        Self {
            code: run.status.code(),
            stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
            left: contents(dir),
        }
    }
}

/// Every path under `dir`, relative to it, sorted.
fn contents(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("the directory is readable") {
            let path = entry.expect("an entry is readable").path();
            let relative = path.strip_prefix(root).expect("a path under the root");
            found.push(relative.to_string_lossy().into_owned());
            if path.is_dir() && !path.is_symlink() {
                walk(root, &path, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

/// Runs the binary with `operands` in a temporary directory built by `setup`, and returns its exit
/// code, stdout, stderr and directory contents; `None` when `setup` reports that the case does not
/// bind here.
fn run_in(setup: impl Fn(&Path) -> bool, operands: &[&str]) -> Option<Ran> {
    let dir = tempfile::tempdir().expect("a temporary directory");
    if !setup(dir.path()) {
        eprintln!("skipped {operands:?}: the set-up is accessible here");
        return None;
    }
    let run = save_output(dir.path(), operands);
    Some(Ran::of(&run, dir.path()))
}

/// Asserts that `ran` refused the run with exit 2, nothing on stdout, exactly `line` on stderr
/// and the set-up left as `left`.
fn assert_refused(ran: Option<Ran>, line: &str, left: &[&str]) {
    let Some(ran) = ran else { return };
    let left: Vec<String> = left.iter().map(|path| (*path).to_string()).collect();
    assert_eq!(
        ran,
        Ran {
            code: Some(2),
            stdout: String::new(),
            stderr: format!("{line}\n"),
            left,
        }
    );
}

/// A set-up with the reply as `input`.
fn reply(dir: &Path) -> bool {
    fs::write(dir.join("input"), REPLY).expect("the input is written");
    true
}

#[test]
fn the_reply_used_by_the_cli_tests_is_saved() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    fs::write(dir.path().join("input"), REPLY).expect("the input is written");
    let run = save_output(
        dir.path(),
        &["--text", "--round", "1", "input", "out/review.md"],
    );
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("saved {} characters to out/review.md\n", DOCUMENT.len())
    );
    assert_eq!(
        names(&dir.path().join("out")),
        set(&["review.md", "review.result.json"])
    );
    let saved = fs::read(dir.path().join("out/review.md")).expect("the document");
    assert_eq!(saved, DOCUMENT.as_bytes());
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(dir.path().join("out/review.result.json")).expect("the record"),
    )
    .expect("the record is JSON");
    assert_eq!(
        record,
        serde_json::json!({
            "status": "complete",
            "artefact": "review",
            "round": 1,
            "outputs": [{"kind": "review", "path": "out/review.md", "sha256": digest(&saved)}],
            "questions": [],
            "reason": "",
            "commit": null,
            "pr_title": null,
        })
    );
}

#[test]
fn a_reply_with_an_msw_result_fence_leaves_no_file_behind() {
    let text = format!("{REPLY}\n```yaml\nmsw-result:\n  status: complete\n```\n");
    let rejected = |dir: &Path| {
        fs::write(dir.join("input"), &text).expect("the input is written");
        true
    };
    let ran = run_in(
        rejected,
        &["--text", "--round", "1", "input", "out/review.md"],
    )
    .expect("no skip");
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert!(ran.stderr.contains("\nbreaks rule 6 of "), "{ran:?}");
    assert_eq!(ran.left, ["input"]);
}

#[test]
fn a_rejected_reply_prints_the_fault_and_the_broken_rule() {
    let text = "No document here.\n";
    let rejected = |dir: &Path| {
        fs::write(dir.join("input"), text).expect("the input is written");
        true
    };
    let ran = run_in(
        rejected,
        &["--text", "--round", "1", "input", "out/review.md"],
    )
    .expect("no skip");
    let Err(fault) = capture(text, 1, "out/review.md") else {
        panic!("the text has no document block");
    };
    assert_eq!(
        ran,
        Ran {
            code: Some(1),
            stdout: String::new(),
            stderr: format!(
                "save-output: {}\nbreaks {} of {STAGES}: {}\n",
                fault.fault, fault.rule, fault.quote
            ),
            left: vec!["input".to_string()],
        }
    );
}

/// A reply holding one question of `kind` and shape `one` with the single option `a`, at
/// `status`.
fn single_option_reply(status: &str, kind: &str) -> String {
    format!(
        "````markdown\n---\nstatus: {status}\nartefact: review\nquestions:\n  - id: q1\n    \
         kind: {kind}\n    question: Which reader?\n    why: It decides the layout.\n    \
         shape: one\n    options:\n      - {{id: a, label: Domain, consequence: one place, \
         recommended: 80, selected: true}}\n    recommendation: {{reason: Only one.}}\nreason: \"\"\nfindings: []\n---\n\
         # Review\n\nAll good.\n````\n"
    )
}

#[test]
fn a_single_option_assumption_is_saved() {
    let text = single_option_reply("complete", "assumption");
    let dir = tempfile::tempdir().expect("a temporary directory");
    fs::write(dir.path().join("input"), &text).expect("the input is written");
    let run = save_output(
        dir.path(),
        &["--text", "--round", "1", "input", "out/review.md"],
    );
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(dir.path().join("out/review.result.json")).expect("the record"),
    )
    .expect("the record is JSON");
    let options = record["questions"][0]["options"]
        .as_array()
        .expect("the question has options");
    assert_eq!(options.len(), 1, "{record}");
    assert_eq!(options[0]["id"], "a", "{record}");
}

#[test]
fn a_real_choice_with_one_option_is_refused_naming_its_rule() {
    for kind in ["must_decide", "recommended"] {
        let text = single_option_reply("needs_input", kind);
        let rejected = |dir: &Path| {
            fs::write(dir.join("input"), &text).expect("the input is written");
            true
        };
        let ran = run_in(
            rejected,
            &["--text", "--round", "1", "input", "out/review.md"],
        )
        .expect("no skip");
        assert_eq!(
            ran,
            Ran {
                code: Some(1),
                stdout: String::new(),
                stderr: format!(
                    "save-output: the frontmatter has 1 violation:\n\
                     - q1: must_decide and recommended questions of shape one or several need at \
                     least two options; ask an open question when they cannot be named\n\
                     breaks Questions of {STAGES}: {CONTENT_RULE}\n"
                ),
                left: vec!["input".to_string()],
            },
            "{kind}"
        );
    }
}

#[test]
fn a_transcript_names_the_message_it_saved() {
    let line = format!(
        "{{\"type\": \"assistant\", \"message\": {{\"id\": \"msg_1\", \"role\": \"assistant\", \
         \"content\": [{{\"type\": \"text\", \"text\": {}}}]}}}}\n",
        serde_json::to_string(REPLY).expect("a string serialises")
    );
    let transcript = |dir: &Path| {
        fs::write(dir.join("input"), &line).expect("the input is written");
        true
    };
    let ran = run_in(transcript, &["--round", "1", "input", "out/review.md"]).expect("no skip");
    assert_eq!(
        ran,
        Ran {
            code: Some(0),
            stdout: format!(
                "document from assistant message 1 of 1 (msg_1)\n\
                 saved {} characters to out/review.md\n",
                DOCUMENT.len()
            ),
            stderr: String::new(),
            left: ["input", "out", "out/review.md", "out/review.result.json"]
                .map(str::to_string)
                .to_vec(),
        }
    );
}

#[test]
fn an_output_with_a_trailing_slash_is_saved_to_the_named_file() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    fs::write(dir.path().join("input"), REPLY).expect("the input is written");
    let run = save_output(
        dir.path(),
        &["--text", "--round", "1", "input", "out/review.md/"],
    );
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert!(
        String::from_utf8_lossy(&run.stdout).ends_with(&format!(
            "saved {} characters to out/review.md/\n",
            DOCUMENT.len()
        )),
        "{run:?}"
    );
    assert_eq!(names(dir.path()), set(&["input", "out"]));
    assert_eq!(
        names(&dir.path().join("out")),
        set(&["review.md", "review.result.json"])
    );
}

#[test]
fn usage_errors_leave_the_directory_empty() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let usage = "usage: mintswarm-runner tool save-output [--text] --round N INPUT OUTPUT.md\n";
    let rejected: &[&[&str]] = &[
        &[],
        &["--round", "1", "input"],
        &["--round", "1", "input", "out.md", "more"],
        &["--round", "1", "--", "input", "out.md"],
        &["--text", "--round", "1", "--", "out.md"],
        &["--round", "1", "input", "--text", "out.md"],
        &["--round", "1", "--help", "out.md"],
        &["input", "out.md"],
    ];
    for operands in rejected {
        let run = save_output(dir.path(), operands);
        assert_eq!(run.status.code(), Some(2), "{operands:?}");
        assert!(run.stdout.is_empty(), "{operands:?}");
        assert_eq!(String::from_utf8_lossy(&run.stderr), usage, "{operands:?}");
    }
    assert_eq!(names(dir.path()), set(&[]));
}

/// The operands of every missing or bad `--round`, each refused with the usage line.
const BAD_ROUNDS: &[&[&str]] = &[
    &["input", "out/review.md"],
    &["--text", "input", "out/review.md"],
    &["--text", "--round", "0", "input", "out/review.md"],
    &["--text", "--round", "01", "input", "out/review.md"],
    &["--text", "--round", "+1", "input", "out/review.md"],
    &["--text", "--round", "-1", "input", "out/review.md"],
    &["--text", "--round", "x", "input", "out/review.md"],
    &["--text", "--round", "", "input", "out/review.md"],
    &["--text", "--round", "1.0", "input", "out/review.md"],
    &["--text", "--round", "\u{0661}", "input", "out/review.md"],
    &["--text", "--round", "4294967296", "input", "out/review.md"],
    &[
        "--text",
        "--round",
        "99999999999999999999",
        "input",
        "out/review.md",
    ],
    &["--round", "1", "--text", "input", "out/review.md"],
    &["--text", "input", "out/review.md", "--round", "1"],
    &[
        "--text",
        "--round",
        "1",
        "--round",
        "1",
        "input",
        "out/review.md",
    ],
    &["--text", "--round=1", "input", "out/review.md"],
    &["--text", "--round", "input", "out/review.md"],
];

#[test]
fn a_missing_or_bad_round_is_refused() {
    let usage = "usage: mintswarm-runner tool save-output [--text] --round N INPUT OUTPUT.md";
    for operands in BAD_ROUNDS {
        assert_refused(run_in(reply, operands), usage, &["input"]);
    }
    // round 2 is saved
    let ran =
        run_in(reply, &["--text", "--round", "2", "input", "out/review.md"]).expect("no skip");
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

#[test]
fn an_unreadable_input_writes_nothing() {
    let latin1 = |dir: &Path| {
        fs::write(dir.join("latin1"), b"# R\xe9sum\xe9\n").expect("the input is written");
        true
    };
    let cases: &[(&[&str], &str)] = &[
        (
            &["--text", "--round", "1", "latin1", "out/review.md"],
            "latin1: not UTF-8 text",
        ),
        (
            &["--round", "1", "latin1", "out/review.md"],
            "latin1: not UTF-8 text",
        ),
        (
            &["--text", "--round", "1", "missing", "out/review.md"],
            "missing: no such file",
        ),
        (
            &["--text", "--round", "1", "missing", "/"],
            "missing: no such file",
        ),
        (
            &["--round", "1", "missing", "out/review.md"],
            "missing: no such file",
        ),
    ];
    for (operands, why) in cases {
        let line = format!("save-output: cannot read {why}");
        assert_refused(run_in(latin1, operands), &line, &["latin1"]);
    }
}

#[test]
fn an_input_that_is_no_file_writes_nothing() {
    let directory = |dir: &Path| {
        fs::create_dir(dir.join("input")).expect("a directory");
        true
    };
    assert_refused(
        run_in(
            directory,
            &["--text", "--round", "1", "input", "out/review.md"],
        ),
        "save-output: cannot read input: read failed",
        &["input"],
    );
    assert_refused(
        run_in(
            reply,
            &["--text", "--round", "1", "input/reply", "out/review.md"],
        ),
        "save-output: cannot read input/reply: read failed",
        &["input"],
    );
}

#[test]
fn a_parent_that_is_a_file_leaves_nothing_behind() {
    let blocker = |dir: &Path| {
        reply(dir);
        fs::write(dir.join("blocker"), "").expect("a regular file");
        true
    };
    for output in ["blocker/review.md", "blocker/sub/review.md"] {
        assert_refused(
            run_in(blocker, &["--text", "--round", "1", "input", output]),
            &format!("save-output: cannot write {output}: a parent is not a directory"),
            &["blocker", "input"],
        );
    }
}

#[test]
fn a_record_blocked_by_a_directory_leaves_no_output_and_no_temporary() {
    let blocked = |dir: &Path| {
        reply(dir);
        let record = dir.join("out/review.result.json");
        fs::create_dir_all(&record).expect("a directory where the record goes");
        fs::write(record.join("keep"), "").expect("a file that keeps it non-empty");
        true
    };
    assert_refused(
        run_in(
            blocked,
            &["--text", "--round", "1", "input", "out/review.md"],
        ),
        "save-output: cannot write out/review.md: a directory is in the way",
        &[
            "input",
            "out",
            "out/review.result.json",
            "out/review.result.json/keep",
        ],
    );
}

#[test]
fn an_output_that_names_no_file_is_refused_after_the_reply_check() {
    for output in ["/", ".", ".."] {
        assert_refused(
            run_in(reply, &["--text", "--round", "1", "input", output]),
            &format!("save-output: cannot write {output}: it names no file"),
            &["input"],
        );
    }
    // a rejected reply is reported first, whatever OUTPUT is
    let rejected = |dir: &Path| {
        fs::write(dir.join("input"), "No document here.\n").expect("the input is written");
        true
    };
    let ran = run_in(rejected, &["--text", "--round", "1", "input", "/"]).expect("no skip");
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert!(
        ran.stderr.starts_with("save-output: no document block"),
        "{ran:?}"
    );
}

#[test]
fn permission_denied_is_refused_with_its_phrase() {
    // the accessible case always runs, so the test never only skips
    let readable = |dir: &Path| {
        reply(dir);
        fs::create_dir(dir.join("out")).expect("a directory");
        true
    };
    let ran = run_in(
        readable,
        &["--text", "--round", "1", "input", "out/review.md"],
    )
    .expect("no skip");
    assert_eq!(ran.code, Some(0), "{ran:?}");

    let unreadable = |dir: &Path| {
        reply(dir);
        let input = dir.join("input");
        fs::set_permissions(&input, fs::Permissions::from_mode(0o000)).expect("mode 000");
        fs::File::open(&input).is_err()
    };
    assert_refused(
        run_in(
            unreadable,
            &["--text", "--round", "1", "input", "out/review.md"],
        ),
        "save-output: cannot read input: permission denied",
        &["input"],
    );

    let read_only = |dir: &Path| {
        reply(dir);
        let out = dir.join("out");
        fs::create_dir(&out).expect("a directory");
        fs::set_permissions(&out, fs::Permissions::from_mode(0o555)).expect("mode 555");
        let probe = out.join("probe");
        let writable = fs::write(&probe, "").is_ok();
        let _ = fs::remove_file(&probe);
        !writable
    };
    assert_refused(
        run_in(
            read_only,
            &["--text", "--round", "1", "input", "out/review.md"],
        ),
        "save-output: cannot write out/review.md: permission denied",
        &["input", "out"],
    );
}
