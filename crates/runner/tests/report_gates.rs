//! `mintswarm-runner tool report-gates`, called in-process in a temporary worktree with a small
//! config written there and passed as `--config`, and a converter output sink that is a file in
//! the worktree; the binary itself only for the argument errors and the run with an empty `PATH`.
//! The JUnit cases compare with the expected files kept beside each fixture report under
//! `tests/fixtures/report-gates/junit/`. Failures are checked by exit class and the tool's own
//! wording only.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mintswarm_runner::tool::{report_gates, run_gates};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

const OUTPUTS: &str = ".mintswarm/job/outputs";
const REPORT: &str = ".mintswarm/job/outputs/gates.ctrf.json";

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

/// A job worktree.
struct Job {
    dir: TempDir,
}

impl Job {
    fn new() -> Job {
        Job {
            dir: TempDir::new().expect("a worktree"),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        let path = self.path().join(rel);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        fs::write(path, bytes).expect("the file");
    }

    /// Writes `config.yaml` with `report` as `pipeline.gates.report`.
    fn config(&self, report: &str) {
        self.write("config.yaml", config(report));
    }

    /// The file the converters' output goes to.
    fn sink(&self) -> PathBuf {
        self.path().join("converter-output.txt")
    }

    /// The tool with `args`.
    fn run(&self, args: &[&str]) -> Ran {
        let argv: Vec<_> = args.iter().map(Into::into).collect();
        let sink = self.sink();
        let output = move || {
            Stdio::from(
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&sink)
                    .expect("the sink"),
            )
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = report_gates::run(&argv, self.path(), &output, &mut stdout, &mut stderr);
        Ran {
            code,
            stdout: String::from_utf8(stdout).expect("UTF-8"),
            stderr: String::from_utf8(stderr).expect("UTF-8"),
        }
    }

    /// The tool with `args` and `--config config.yaml`.
    fn convert(&self) -> Ran {
        self.run(&["--config", "config.yaml"])
    }

    /// The names under the outputs directory.
    fn outputs(&self) -> BTreeSet<String> {
        fs::read_dir(self.path().join(OUTPUTS))
            .expect("the outputs")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect()
    }

    /// Writes a passing report for one gate `a` and its gates input, the input first.
    fn passing_round(&self) {
        self.write(
            ".mintswarm/job/inputs/gates.json",
            r#"{"gates":[{"name":"a","command":"true"}]}"#,
        );
        std::thread::sleep(Duration::from_millis(20));
        self.write(REPORT, passing_report());
    }

    /// The bytes of the CTRF report and the `--verdict` exit code and stdout.
    fn verdict(&self) -> (Vec<u8>, i32, String) {
        let argv = vec!["--verdict".into()];
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run_gates::run(
            &argv,
            self.path(),
            self.path(),
            &|_| None,
            self.path(),
            None,
            &mut stdout,
            &mut stderr,
        );
        let report = fs::read(self.path().join(REPORT)).expect("the report");
        (report, code, String::from_utf8(stdout).expect("UTF-8"))
    }
}

/// A valid repository config with `report` as `pipeline.gates.report`.
fn config(report: &str) -> String {
    format!(
        "components: {{}}\n\
         pipeline:\n  \
           plan:\n    approval:\n      mode: human\n      \
             limits: {{ files: 10, lines: 500, new_files: 3 }}\n  \
           plan-review: {{ max_rounds: 3 }}\n  \
           design-review: {{ max_rounds: 3 }}\n  \
           decomposition-review: {{ max_rounds: 3 }}\n  \
           review: {{ max_rounds: 5 }}\n  \
           landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             run:\n      \
               - name: whitespace\n        command: \"true\"\n    \
             report:\n{report}"
    )
}

/// `formats` as `pipeline.gates.report`, with `converters` beneath it.
fn report_section(formats: &str, converters: &str) -> String {
    let mut text = format!("      formats: {formats}\n");
    if !converters.is_empty() {
        text.push_str("      converters:\n");
        text.push_str(converters);
    }
    text
}

/// A converter entry named `name` running `command`, a YAML flow list.
fn converter(name: &str, command: &str, extension: &str, timeout: u64) -> String {
    format!(
        "        {name}:\n          command: {command}\n          extension: {extension}\n          \
         timeout: {timeout}\n"
    )
}

/// A domain-valid report of one passing gate `a`.
fn passing_report() -> String {
    serde_json::json!({
        "reportFormat": "CTRF",
        "specVersion": "0.3.0",
        "reportId": "0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
        "timestamp": "2026-12-01T10:00:00Z",
        "generatedBy": "mintswarm-runner tool run-gates",
        "results": {
            "tool": {"name": "mintswarm-gates"},
            "summary": {
                "tests": 1, "passed": 1, "failed": 0, "skipped": 0, "pending": 0, "other": 0,
                "start": 1_796_112_000_000_u64, "stop": 1_796_112_000_010_u64, "duration": 10
            },
            "tests": [{
                "name": "a", "status": "passed", "duration": 10,
                "start": 1_796_112_000_000_u64, "stop": 1_796_112_000_010_u64,
                "extra": {"mintswarm.gate": {
                    "command": "true", "exitCode": 0, "timedOut": false,
                    "timeoutSeconds": 1800, "selected": true, "units": []
                }}
            }]
        }
    })
    .to_string()
}

/// The fixture directories, each holding a `gates.ctrf.json` and its expected `gates.junit.xml`.
fn junit_fixtures() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/report-gates/junit");
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .expect("the fixtures")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    assert!(!dirs.is_empty(), "no JUnit fixtures");
    dirs
}

/// Polls until the process whose pid is in `file` is gone, for at most 10 s.
fn gone(file: &Path) -> bool {
    let pid: i32 = fs::read_to_string(file)
        .expect("the pid file")
        .trim()
        .parse()
        .expect("a pid");
    let pid = rustix::process::Pid::from_raw(pid).expect("a positive pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if rustix::process::test_kill_process(pid).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The binary's exit code and stderr for `args` in `dir`.
fn binary(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(BIN)
        .args(["tool", "report-gates", "--worktree", "."])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the binary runs");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

// --- the command line and --check ---------------------------------------------------------------

#[test]
fn check_prints_the_formats() {
    let job = Job::new();
    job.config(&report_section("[ctrf, junit]", ""));
    let ran = job.run(&["--check", "--config", "config.yaml"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "report formats: ctrf, junit\n");
}

#[test]
fn check_refuses_a_format_without_a_converter() {
    let job = Job::new();
    job.config(&report_section("[ctrf, sarif]", ""));
    job.write(REPORT, passing_report());
    for args in [
        &["--check", "--config", "config.yaml"][..],
        &["--config", "config.yaml"],
    ] {
        let ran = job.run(args);
        assert_eq!(ran.code, 2, "{args:?}");
        assert!(ran.stderr.starts_with("report-gates: "), "{}", ran.stderr);
        assert!(ran.stdout.is_empty(), "{}", ran.stdout);
    }
    assert!(!job.sink().exists());
}

#[test]
fn a_config_that_cannot_be_read_exits_2() {
    let job = Job::new();
    let ran = job.run(&["--check", "--config", "missing.yaml"]);
    assert_eq!(ran.code, 2);
    assert!(ran.stderr.starts_with("report-gates: "), "{}", ran.stderr);
}

#[test]
fn the_binary_refuses_unknown_arguments() {
    let dir = TempDir::new().expect("a directory");
    for args in [&["--bogus"][..], &["--config"], &["--clean", "--clean"]] {
        let (code, stderr) = binary(dir.path(), args);
        assert_eq!(code, Some(2), "{args:?}");
        assert!(stderr.starts_with("report-gates: usage: "), "{stderr}");
    }
}

#[test]
fn check_with_clean_is_refused() {
    let dir = TempDir::new().expect("a directory");
    let (code, stderr) = binary(
        dir.path(),
        &["--check", "--clean", "--config", "config.yaml"],
    );
    assert_eq!(code, Some(2));
    assert!(stderr.starts_with("report-gates: usage: "), "{stderr}");
}

#[test]
fn a_plain_run_or_check_without_config_is_refused() {
    let dir = TempDir::new().expect("a directory");
    for args in [&[][..], &["--check"]] {
        let (code, stderr) = binary(dir.path(), args);
        assert_eq!(code, Some(2), "{args:?}");
        assert!(stderr.starts_with("report-gates: usage: "), "{stderr}");
    }
}

// --- the built-in junit -------------------------------------------------------------------------

#[test]
fn junit_output_matches_each_fixture() {
    for fixture in junit_fixtures() {
        let job = Job::new();
        job.config(&report_section("[ctrf, junit]", ""));
        job.write(
            REPORT,
            fs::read(fixture.join("gates.ctrf.json")).expect("the input"),
        );
        let ran = job.convert();
        assert_eq!(ran.code, 0, "{}: {}", fixture.display(), ran.stderr);
        assert_eq!(ran.stdout, "wrote .mintswarm/job/outputs/gates.junit.xml\n");
        let written = fs::read_to_string(job.path().join(OUTPUTS).join("gates.junit.xml"))
            .expect("the JUnit report");
        let expected = fs::read_to_string(fixture.join("gates.junit.xml")).expect("the expected");
        assert_eq!(written, expected, "{}", fixture.display());
    }
}

#[test]
fn the_built_in_junit_runs_with_no_path() {
    let fixture = &junit_fixtures()[0];
    let job = Job::new();
    job.config(&report_section("[ctrf, junit]", ""));
    job.write(
        REPORT,
        fs::read(fixture.join("gates.ctrf.json")).expect("the input"),
    );
    assert!(!job.path().join(".mintswarm/dogfood").exists());
    let output = Command::new(BIN)
        .args([
            "tool",
            "report-gates",
            "--worktree",
            ".",
            "--config",
            "config.yaml",
        ])
        .env("PATH", "")
        .current_dir(job.path())
        .output()
        .expect("the binary runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(job.path().join(OUTPUTS).join("gates.junit.xml")).expect("the JUnit report"),
        fs::read(fixture.join("gates.junit.xml")).expect("the expected")
    );
}

#[test]
fn junit_warns_on_a_report_it_cannot_read() {
    let job = Job::new();
    job.config(&report_section("[ctrf, junit]", ""));
    job.write(REPORT, r#"{"reportFormat":"CTRF"}"#);
    job.write(
        &format!("{OUTPUTS}/gates.junit.xml"),
        "from an earlier round",
    );
    let ran = job.convert();
    assert_eq!(ran.code, 1);
    assert!(
        ran.stderr
            .starts_with("warning: report junit: cannot read the CTRF report: "),
        "{}",
        ran.stderr
    );
    assert_eq!(
        job.outputs(),
        BTreeSet::from(["gates.ctrf.json".to_owned()])
    );
}

#[test]
fn a_missing_ctrf_report_exits_2() {
    let job = Job::new();
    job.config(&report_section("[ctrf, junit]", ""));
    let ran = job.convert();
    assert_eq!(ran.code, 2);
    assert_eq!(
        ran.stderr,
        "report-gates: no CTRF report at .mintswarm/job/outputs/gates.ctrf.json\n"
    );
}

#[test]
fn ctrf_alone_writes_nothing() {
    let job = Job::new();
    job.config(&report_section("[ctrf]", ""));
    job.write(REPORT, passing_report());
    let ran = job.convert();
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.is_empty() && ran.stderr.is_empty());
    assert_eq!(
        job.outputs(),
        BTreeSet::from(["gates.ctrf.json".to_owned()])
    );
}

// --- configured converters ----------------------------------------------------------------------

#[test]
fn a_configured_converter_runs_with_its_argv() {
    let job = Job::new();
    let record = job.path().join("argv.txt");
    let script = format!(
        "printf '%s\\n' \"$0\" \"$@\" > '{}'; if [ -w \"$2\" ]; then echo writable; else echo \
         read-only; fi >> '{}'; cp \"$2\" \"$3\"; echo said-by-the-converter",
        record.display(),
        record.display()
    );
    let command = serde_json::to_string(&["bash", "-c", &script, "conv", "word"]).expect("JSON");
    job.config(&report_section(
        "[ctrf, copy]",
        &converter("copy", &command, "json", 60),
    ));
    job.write(REPORT, passing_report());
    let ran = job.convert();
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "wrote .mintswarm/job/outputs/gates.copy.json\n");

    let recorded = fs::read_to_string(&record).expect("the recorded argv");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.len(), 5, "{recorded}");
    assert_eq!(&lines[..2], ["conv", "word"]);
    let ctrf_in = Path::new(lines[2]);
    assert!(ctrf_in.is_absolute(), "{recorded}");
    assert!(ctrf_in.ends_with("gates.ctrf.json"), "{recorded}");
    assert!(!ctrf_in.starts_with(job.path()), "{recorded}");
    assert_eq!(
        Path::new(lines[3]),
        job.path().join(OUTPUTS).join("gates.copy.json.tmp")
    );
    assert_eq!(lines[4], "read-only");
    assert_eq!(
        fs::read_to_string(job.path().join(OUTPUTS).join("gates.copy.json")).expect("the copy"),
        passing_report()
    );
    let sink = fs::read_to_string(job.sink()).expect("the converter output");
    assert!(sink.contains("said-by-the-converter"), "{sink}");
}

#[test]
fn a_timed_out_converter_has_its_group_killed() {
    let job = Job::new();
    job.passing_round();
    let before = job.verdict();
    let pid = job.path().join("bg.pid");
    let script = format!("sleep 600 & echo $! > '{}'; sleep 600", pid.display());
    let command = serde_json::to_string(&["bash", "-c", &script]).expect("JSON");
    job.config(&report_section(
        "[ctrf, slow]",
        &converter("slow", &command, "txt", 1),
    ));
    let ran = job.convert();
    assert_eq!(ran.code, 1);
    assert_eq!(ran.stderr, "warning: report slow: timed out after 1 s\n");
    assert!(gone(&pid), "the background child is killed");
    assert_eq!(
        job.outputs(),
        BTreeSet::from(["gates.ctrf.json".to_owned()])
    );
    assert_eq!(job.verdict(), before);
    assert_eq!(before.1, 0, "{}", before.2);
}

#[test]
fn a_failing_converter_warns_and_leaves_the_verdict() {
    let job = Job::new();
    job.passing_round();
    let before = job.verdict();
    job.config(&report_section(
        "[ctrf, bad, junit]",
        &converter("bad", r#"[bash, -c, "exit 3"]"#, "txt", 60),
    ));
    let ran = job.convert();
    assert_eq!(ran.code, 1);
    assert_eq!(ran.stderr, "warning: report bad: exit code 3\n");
    assert_eq!(ran.stdout, "wrote .mintswarm/job/outputs/gates.junit.xml\n");
    assert_eq!(
        job.outputs(),
        BTreeSet::from(["gates.ctrf.json".to_owned(), "gates.junit.xml".to_owned()])
    );
    assert_eq!(job.verdict(), before);
    assert_eq!(before.1, 0, "{}", before.2);
}

#[test]
fn an_empty_missing_or_symlinked_output_warns() {
    let job = Job::new();
    let converters = [
        converter("empty", r#"[bash, -c, "touch \"$2\"", conv]"#, "txt", 60),
        converter("none", "[\"true\"]", "txt", 60),
        converter(
            "link",
            r#"[bash, -c, "ln -s \"$1\" \"$2\"", conv]"#,
            "txt",
            60,
        ),
        converter("absent", "[\"./no-such-converter\"]", "txt", 60),
    ]
    .concat();
    job.config(&report_section(
        "[ctrf, empty, none, link, absent]",
        &converters,
    ));
    job.write(REPORT, passing_report());
    let ran = job.convert();
    assert_eq!(ran.code, 1);
    let warnings: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(warnings.len(), 4, "{}", ran.stderr);
    assert_eq!(warnings[0], "warning: report empty: empty output");
    assert_eq!(warnings[1], "warning: report none: no output written");
    assert_eq!(
        warnings[2],
        "warning: report link: the output is not a regular file"
    );
    assert!(
        warnings[3].starts_with("warning: report absent: could not start ./no-such-converter: "),
        "{}",
        warnings[3]
    );
    assert!(ran.stdout.is_empty(), "{}", ran.stdout);
    assert_eq!(
        job.outputs(),
        BTreeSet::from(["gates.ctrf.json".to_owned()])
    );
}

// --- --clean ------------------------------------------------------------------------------------

#[test]
fn clean_deletes_exactly_the_report_files() {
    let job = Job::new();
    let deleted = [
        "gates.ctrf.json",
        "gates.junit.xml",
        "gates.junit.xml.tmp",
        "gates.my-format.sarif",
    ];
    let kept = [
        "analysis.md",
        "gates.Upper.sarif",
        "gates.a.b.c",
        "gates.junit",
        "gates.md",
    ];
    for name in deleted.iter().chain(&kept) {
        if *name == "gates.my-format.sarif" {
            job.write(&format!("{OUTPUTS}/{name}/inside.txt"), "a directory");
        } else {
            job.write(&format!("{OUTPUTS}/{name}"), "x");
        }
    }
    let ran = job.run(&["--clean"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let expected: String = deleted
        .iter()
        .map(|name| format!("deleted {OUTPUTS}/{name}\n"))
        .collect();
    assert_eq!(ran.stdout, expected);
    assert_eq!(
        job.outputs(),
        kept.iter().map(|name| (*name).to_owned()).collect()
    );
}

#[test]
fn clean_without_an_outputs_directory_exits_0() {
    let job = Job::new();
    let ran = job.run(&["--clean"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.is_empty() && ran.stderr.is_empty());
}
