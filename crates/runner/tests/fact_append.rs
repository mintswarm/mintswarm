//! `mintswarm-runner tool fact append`: the ids against the domain crate's id fixture, the lines
//! against the proto crate's golden journal lines, the refusals, and the binary's input, output
//! and journal directory.
//!
//! The fixtures are read through `mintswarm_domain::test_fixtures::FACT_IDS` and
//! `mintswarm_proto::test_fixtures::JOURNAL_LINES`. The refusal tests check the exit code and the
//! path before the first `: ` of the stderr line, never the wording serde wrote.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::ids::{self, ItemKey, SpanKind};
use mintswarm_domain::facts::{Fact, FactKind};
use mintswarm_domain::test_fixtures::FACT_IDS;
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_proto::test_fixtures::JOURNAL_LINES;
use mintswarm_rules::exit::{self, Outcome};
use mintswarm_runner::journal::{JOURNAL_ENV, JournalError};
use mintswarm_runner::tool::fact::{self, USAGE};
use serde_json::{Value, json};

const BINARY: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// 2026-11-26 at noon UTC.
fn noon() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(20_783 * 86_400 + 12 * 3_600)
}

const DAY_FILE: &str = "2026-11-26.jsonl";

/// The origin the golden lines were written by.
fn golden_origin() -> Origin {
    Origin {
        service_name: "mintswarm-session".into(),
        service_version: "0.1.0".into(),
        instance_id: "00000000-0000-4000-8000-000000000001".into(),
        host_name: "host.example".into(),
    }
}

fn fixture() -> Value {
    serde_json::from_str(FACT_IDS).expect("the id fixture is JSON")
}

fn fixture_facts() -> Vec<Value> {
    fixture()["facts"]
        .as_array()
        .expect("the fixture lists facts")
        .clone()
}

/// The first fixture fact of `kind`.
fn example(kind: FactKind) -> Value {
    fixture_facts()
        .into_iter()
        .map(|entry| entry["fact"].clone())
        .find(|fact| fact["kind"] == kind.tag())
        .unwrap_or_else(|| panic!("no example of {kind:?}"))
}

/// What one in-process run gave.
struct Run {
    outcome: Outcome,
    stdout: String,
    stderr: String,
}

/// Runs the tool in-process with `argv` after `tool fact`, `stdin`, the journal `dir`, `origin`
/// and the clock at [`noon`].
fn run_in(argv: &[&str], stdin: &str, dir: &Path, origin: &Origin) -> Run {
    let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let outcome = fact::run(
        &argv,
        &mut stdin.as_bytes(),
        Ok(dir.to_path_buf()),
        origin,
        noon,
        &mut stdout,
        &mut stderr,
    );
    Run {
        outcome,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
    }
}

/// Appends `fact` through `--json` into `dir`, expecting success.
fn append(fact: &Value, dir: &Path, origin: &Origin) -> String {
    let run = run_in(&["append", "--json", &fact.to_string()], "", dir, origin);
    assert_eq!(exit::code(&run.outcome), 0, "{}", run.stderr);
    assert!(run.stderr.is_empty(), "{}", run.stderr);
    run.stdout
}

/// The path a refused run names: the stderr line's text after `fact append: `, up to `: `.
fn refused_path(run: &Run) -> String {
    assert_eq!(exit::code(&run.outcome), 2);
    assert!(run.stdout.is_empty());
    let line = run
        .stderr
        .strip_suffix('\n')
        .expect("one stderr line ending in a newline");
    assert!(!line.contains('\n'), "{line}");
    let rest = line
        .strip_prefix("fact append: ")
        .expect("the tool's prefix");
    rest.split_once(": ")
        .map(|(path, _)| path.to_owned())
        .unwrap_or_else(|| rest.to_owned())
}

/// The journal lines of the day file in `dir`.
fn day_lines(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join(DAY_FILE))
        .expect("the day file reads")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The `.jsonl` files in `dir`.
fn jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect()
}

/// The `traceId` of a journal line's one record.
fn trace_id_of(line: &str) -> String {
    let tree: Value = serde_json::from_str(line).expect("a line is JSON");
    tree.pointer("/resourceSpans/0/scopeSpans/0/spans/0/traceId")
        .or_else(|| tree.pointer("/resourceLogs/0/scopeLogs/0/logRecords/0/traceId"))
        .and_then(Value::as_str)
        .expect("a record with a trace id")
        .to_owned()
}

#[test]
fn id_fixture_entries_match() {
    let fixture = fixture();
    let items = fixture["items"]
        .as_array()
        .expect("the fixture lists items");
    assert_eq!(items.len(), 3);
    for item in items {
        let key: ItemKey = item["key"]
            .as_str()
            .expect("a key")
            .parse()
            .expect("an item key");
        assert_eq!(ids::trace_id(&key).to_string(), item["trace_id"]);
        assert_eq!(ids::root_span_id(&key).to_string(), item["root_span_id"]);
        for span in item["spans"].as_array().expect("the item lists spans") {
            let kind: SpanKind = serde_json::from_value(span["kind"].clone()).expect("a span kind");
            let local: Vec<String> =
                serde_json::from_value(span["local"].clone()).expect("the local parts");
            assert_eq!(
                ids::span_id(&key, kind, &local).to_string(),
                span["span_id"]
            );
        }
    }

    let entries = fixture_facts();
    let tags: std::collections::BTreeSet<&str> = entries
        .iter()
        .map(|entry| entry["fact"]["kind"].as_str().expect("a kind tag"))
        .collect();
    let kinds: std::collections::BTreeSet<&str> =
        FactKind::ALL.iter().map(|kind| kind.tag()).collect();
    assert_eq!(tags, kinds, "the fixture has an example of every kind");
    for entry in entries {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let printed = append(&entry["fact"], dir.path(), &fact::origin());
        let expected = entry["fact_id"]
            .as_str()
            .or_else(|| entry["span_id"].as_str())
            .expect("a fact or span id");
        assert_eq!(
            printed,
            format!("{expected}\n"),
            "{}",
            entry["fact"]["kind"]
        );

        let fact: Fact = serde_json::from_value(entry["fact"].clone()).expect("a fixture fact");
        let rendered = fact.item().key().to_string();
        let item = items
            .iter()
            .find(|item| item["rendered"] == rendered.as_str())
            .expect("the fact's item is a fixture item");
        let lines = day_lines(dir.path());
        assert_eq!(lines.len(), 1);
        assert_eq!(trace_id_of(&lines[0]), item["trace_id"]);
    }
}

#[test]
fn golden_lines_byte_for_byte() {
    let golden: Vec<&str> = JOURNAL_LINES.lines().collect();
    assert_eq!(golden.len(), FactKind::ALL.len());
    for (kind, expected) in FactKind::ALL.iter().zip(golden) {
        let dir = tempfile::tempdir().expect("a temporary directory");
        append(&example(*kind), dir.path(), &golden_origin());
        let written = fs::read(dir.path().join(DAY_FILE)).expect("the day file reads");
        assert_eq!(
            String::from_utf8(written).expect("UTF-8"),
            format!("{expected}\n"),
            "{kind:?}"
        );
    }
}

#[test]
fn invalid_facts_name_the_path_and_write_nothing() {
    let log = example(FactKind::StageRunStarted);
    let with = |fact: &Value, edit: &dyn Fn(&mut Value)| {
        let mut fact = fact.clone();
        edit(&mut fact);
        fact.to_string()
    };
    let mut span = example(FactKind::StageRun);
    let good = span["links"][0].clone();
    let mut bad = good.clone();
    bad["mintswarm.link.kind"] = json!("sideways");
    span["links"] = json!([good, bad]);

    let cases: Vec<(String, &str)> = vec![
        ("{".to_owned(), "$"),
        (format!("{log} {log}"), "$"),
        ("[1, 2]".to_owned(), "$"),
        (
            with(&log, &|f| {
                f.as_object_mut().expect("an object").remove("kind");
            }),
            "kind",
        ),
        (with(&log, &|f| f["kind"] = json!("deploy")), "kind"),
        (
            with(&log, &|f| f["item"]["mintswarm.item.number"] = json!("412")),
            "item",
        ),
        (with(&log, &|f| f["time"] = json!("yesterday")), "time"),
        (
            with(&log, &|f| {
                f["attributes"]["mintswarm.stage"] = json!("deploy")
            }),
            "attributes",
        ),
        (with(&log, &|f| f["extra"] = json!(1)), "extra"),
        (
            with(&log, &|f| {
                f.as_object_mut().expect("an object").remove("item");
            }),
            "item",
        ),
        (
            with(&log, &|f| {
                f.as_object_mut().expect("an object").remove("concerns");
            }),
            "concerns",
        ),
        (
            with(&log, &|f| {
                f["concerns"] = json!({ "span": "turn", "local": ["a", "b"] });
            }),
            "concerns",
        ),
        (span.to_string(), "links[1]"),
    ];
    for (text, path) in cases {
        for through_stdin in [false, true] {
            let tmp = tempfile::tempdir().expect("a temporary directory");
            let dir = tmp.path().join("journal");
            let run = if through_stdin {
                run_in(&["append"], &text, &dir, &fact::origin())
            } else {
                run_in(&["append", "--json", &text], "", &dir, &fact::origin())
            };
            assert_eq!(refused_path(&run), path, "{text}");
            assert!(!dir.exists(), "{text}");
        }
    }
}

#[test]
fn encode_refusal_writes_nothing() {
    let mut fact = example(FactKind::PrMerged);
    fact["attributes"]["mintswarm.pr.number"] = json!(u64::MAX);
    assert!(serde_json::from_value::<Fact>(fact.clone()).is_ok());
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let dir = tmp.path().join("journal");
    let run = run_in(
        &["append", "--json", &fact.to_string()],
        "",
        &dir,
        &fact::origin(),
    );
    assert_eq!(exit::code(&run.outcome), 2);
    assert!(run.stdout.is_empty());
    assert!(run.stderr.starts_with("fact append: "), "{}", run.stderr);
    assert!(!dir.exists());
}

#[test]
fn unknown_argument_refused() {
    let fact = example(FactKind::PickedUp).to_string();
    let cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["prepend"],
        vec!["append", "--bogus"],
        vec!["append", "--json"],
        vec!["append", "--json", &fact, "extra"],
        vec!["append", &fact],
        vec!["--json", &fact],
    ];
    for argv in cases {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let dir = tmp.path().join("journal");
        let run = run_in(&argv, &fact, &dir, &fact::origin());
        assert_eq!(exit::code(&run.outcome), 2, "{argv:?}");
        assert!(run.stdout.is_empty());
        assert_eq!(run.stderr, format!("fact append: {USAGE}\n"), "{argv:?}");
        assert!(!dir.exists(), "{argv:?}");
    }
}

#[test]
fn unresolved_journal_refused() {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let outcome = fact::run(
        &[OsString::from("append")],
        &mut example(FactKind::PickedUp).to_string().as_bytes(),
        Err(JournalError::NoDirectory),
        &fact::origin(),
        noon,
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(exit::code(&outcome), 2);
    assert!(stdout.is_empty());
    assert!(stderr.starts_with(b"fact append: "));
}

/// Runs the binary's `tool fact` with `args`, `stdin`, and the journal and home directories.
fn binary(args: &[&str], stdin: &str, journal: &Path, home: &Path) -> std::process::Output {
    let mut child = Command::new(BINARY)
        .args(["tool", "fact"])
        .args(args)
        .env(JOURNAL_ENV, journal)
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    child
        .stdin
        .take()
        .expect("a stdin pipe")
        .write_all(stdin.as_bytes())
        .expect("stdin is written");
    child.wait_with_output().expect("the binary ends")
}

/// Every line of every day file in `dir`, as facts.
fn journal_facts(dir: &Path) -> Vec<Fact> {
    jsonl_files(dir)
        .into_iter()
        .flat_map(|path| {
            fs::read_to_string(path)
                .expect("a day file reads")
                .lines()
                .map(|line| otlp::decode_line(line).expect("a journal line decodes"))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn binary_reads_stdin_and_json_flag() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let journal = tmp.path().join("journal");
    let home = tmp.path().join("home");
    let through_stdin = example(FactKind::PickedUp);
    let through_flag = example(FactKind::PrMerged);
    let output = binary(&["append"], &through_stdin.to_string(), &journal, &home);
    assert!(output.status.success(), "{output:?}");
    let output = binary(
        &["append", "--json", &through_flag.to_string()],
        "",
        &journal,
        &home,
    );
    assert!(output.status.success(), "{output:?}");
    let facts = journal_facts(&journal);
    for expected in [through_stdin, through_flag] {
        let expected: Fact = serde_json::from_value(expected).expect("a fixture fact");
        assert!(facts.contains(&expected), "{expected:?}");
    }
    assert_eq!(facts.len(), 2);
}

#[test]
fn binary_prints_the_id_and_exits_zero() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let journal = tmp.path().join("journal");
    let home = tmp.path().join("home");
    let entries = fixture_facts();
    for kind in ["stage_run_started", "phase"] {
        let entry = entries
            .iter()
            .find(|entry| entry["fact"]["kind"] == kind)
            .expect("a fixture entry");
        let output = binary(&["append"], &entry["fact"].to_string(), &journal, &home);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let expected = entry["fact_id"]
            .as_str()
            .or_else(|| entry["span_id"].as_str())
            .expect("a fact or span id");
        assert_eq!(
            String::from_utf8(output.stdout).expect("UTF-8"),
            format!("{expected}\n")
        );
    }
}

#[test]
fn binary_honours_mintswarm_journal() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let journal = tmp.path().join("journal");
    let home = tmp.path().join("home");
    fs::create_dir(&home).expect("the home directory is created");
    let output = binary(
        &["append"],
        &example(FactKind::PickedUp).to_string(),
        &journal,
        &home,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(jsonl_files(&journal).len(), 1);
    assert!(!home.join("mintswarm-data").exists());

    let output = Command::new(BINARY)
        .args(["tool", "fact", "append", "--json"])
        .arg(example(FactKind::PickedUp).to_string())
        .env_remove(JOURNAL_ENV)
        .env("HOME", &home)
        .output()
        .expect("the binary runs");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(jsonl_files(&home.join("mintswarm-data/journal")).len(), 1);
}
