//! The usage poll against stand-in CLIs: shell scripts that are alone on a `PATH` of their own,
//! with a temporary `HOME`, so that no test reaches a real CLI or login.
//!
//! The reports of a signed-in account are the maintainer's recordings in
//! `tests/harness/usage/fixtures/`, made by the example `record_usage`. The reports and login
//! texts written here are for the cases a recording cannot show, in the recordings' shape.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mintswarm_proto::check::Receive;
use mintswarm_proto::runner::v1 as wire;
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(240);

/// The deadlines, in seconds, to try against a hanging stand-in, until the machine is fast enough
/// to have it ready first.
const DEADLINES: [u64; 4] = [2, 8, 32, 128];

const SIGNED_IN: &str =
    r#"{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": "x"}"#;

/// A directory of stand-ins, which is the whole `PATH`, and a home.
struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> World {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("bin")).unwrap();
        std::fs::create_dir(tmp.path().join("home")).unwrap();
        World { tmp }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.tmp.path().join("bin").join(name)
    }

    /// Puts `text` in the file `name` at once, as a running stand-in may be reading it.
    fn put(&self, name: &str, text: &str) {
        let new = self.file(&format!("{name}.new"));
        std::fs::write(&new, text).unwrap();
        std::fs::rename(new, self.file(name)).unwrap();
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap_or_default()
    }

    /// Writes the stand-in `name`, a shell script with `$dir` the directory it lies in.
    fn script(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let file = self.file(name);
        let text = format!("#!/bin/sh\nPATH=/usr/bin:/bin\ndir=${{0%/*}}\n{body}\n");
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The stand-in `claude`, which logs its arguments, answers `auth` with the file
    /// `claude.status` and everything else with `claude.report`.
    fn claude(&self, status: &str, report: &str) {
        self.put("claude.status", status);
        self.put("claude.report", report);
        self.script(
            "claude",
            r#"
            { for argument; do printf '[%s]' "$argument"; done; echo; } >> "$dir/claude.calls"
            case $1 in
                auth) cat "$dir/claude.status" ;;
                *) if [ -e "$dir/hang" ]; then : > "$dir/hanging"; exec sleep 300; fi
                   cat "$dir/claude.report" ;;
            esac"#,
        );
    }

    /// The stand-in `codex`, which answers `login status` on its standard error with the file
    /// `codex.status`, and as an app server takes the poll's three messages only, answering the
    /// last one with `codex.report`. Any other message is written to `unexpected`.
    fn codex(&self, status: &str, report: &str) {
        self.put("codex.status", status);
        self.put("codex.report", report);
        let version = env!("CARGO_PKG_VERSION");
        self.script(
            "codex",
            &format!(
                r#"
                {{ for argument; do printf '[%s]' "$argument"; done; echo; }} >> "$dir/codex.calls"
                if [ "$*" = "login status" ]; then cat "$dir/codex.status" >&2; exit 0; fi
                expect() {{
                    read -r line || exit 8
                    [ "$line" = "$1" ] || {{ echo "$line" >> "$dir/unexpected"; exit 9; }}
                }}
                expect '{{"id":0,"method":"initialize","params":{{"clientInfo":{{"name":"mintswarm-runner","version":"{version}"}}}}}}'
                echo '{{"method":"some/notification","params":{{}}}}'
                echo '{{"id":0,"result":{{"userAgent":"x"}}}}'
                expect '{{"method":"initialized"}}'
                expect '{{"id":1,"method":"account/rateLimits/read"}}'
                cat "$dir/codex.report"
                while read -r line; do echo "$line" >> "$dir/unexpected"; done"#
            ),
        );
    }

    fn setup(&self) -> Setup {
        let mut setup = Setup::new(BTreeMap::new());
        setup.set("PATH", self.tmp.path().join("bin"));
        setup.set("HOME", self.tmp.path().join("home"));
        setup
    }

    /// Waits until the stand-in has made the file `name`.
    async fn wait_for(&self, name: &str) {
        eventually(name, || self.file(name).exists()).await;
    }

    /// The pid a stand-in wrote to the file `name`.
    fn pid(&self, name: &str) -> Pid {
        let pid = self.text(name).trim().parse().expect("a pid");
        Pid::from_raw(pid).expect("a pid above 0")
    }

    /// Waits until the process whose pid is in `name` is gone.
    async fn wait_gone(&self, name: &str) {
        let pid = self.pid(name);
        eventually(name, || test_kill_process(pid).is_err()).await;
    }
}

impl Setup {
    fn set(&mut self, name: &str, value: impl Into<OsString>) {
        self.environment.insert(name.into(), value.into());
    }
}

async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let end = Instant::now() + BOUND;
    while !holds() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A log the test reads back.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// The supervised run.

#[tokio::test]
async fn a_run_gets_the_listed_variables_only_each_when_it_is_set() {
    let world = World::new();
    std::os::unix::fs::symlink("/usr/bin/env", world.file("env")).unwrap();
    let mut setup = world.setup();
    let listed = [
        "USER",
        "LOGNAME",
        "LANG",
        "TERM",
        "TMPDIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
    ];
    for name in listed {
        setup.set(name, format!("the-{name}"));
    }
    for name in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "MINTSWARM_CONFIG",
        "HTTPS_PROXY",
        "SHELL",
    ] {
        setup.set(name, "secret");
    }
    let names = |run: &Run| {
        let text = String::from_utf8(run.raw.stdout.clone()).unwrap();
        let mut names: Vec<String> = text
            .lines()
            .map(|line| line.split_once('=').expect("a variable").0.to_owned())
            .collect();
        names.sort_unstable();
        names
    };
    let all = run("env", &[], &setup).await;
    assert_eq!(all.exit, Exit::Status(Some(0)));
    let mut expected = [&["HOME", "PATH"][..], &listed].concat();
    expected.sort_unstable();
    assert_eq!(names(&all), expected);
    assert_eq!(
        names(&run("env", &[], &world.setup()).await),
        ["HOME", "PATH"]
    );
}

#[tokio::test]
async fn a_run_is_in_the_root_directory_with_no_input_and_gives_its_status() {
    let world = World::new();
    world.script(
        "where",
        "pwd -P; cat; echo \"$#:$1\"; echo lost >&2; exit 3",
    );
    let run = run("where", &["a b"], &world.setup()).await;
    assert_eq!(run.exit, Exit::Status(Some(3)));
    assert_eq!(String::from_utf8(run.raw.stdout).unwrap(), "/\n1:a b\n");
    assert!(run.raw.stderr.is_empty());
}

#[tokio::test]
async fn a_program_is_missing_unless_an_absolute_path_entry_has_its_executable() {
    let world = World::new();
    std::fs::write(world.file("plain"), "#!/bin/sh\n").unwrap();
    std::fs::create_dir(world.file("directory")).unwrap();
    for program in ["absent", "plain", "directory"] {
        let run = run(program, &[], &world.setup()).await;
        assert_eq!(run.exit, Exit::Missing, "{program}");
    }
    // The crate's own directory is the test's working directory.
    for path in ["", ".", "tests"] {
        let mut setup = world.setup();
        setup.set("PATH", path);
        assert_eq!(run("src", &[], &setup).await.exit, Exit::Missing, "{path}");
    }
    let mut unset = world.setup();
    unset.environment.remove(&OsString::from("PATH"));
    assert_eq!(run("sh", &[], &unset).await.exit, Exit::Missing);
}

/// A stand-in that begins a write, and on SIGTERM finishes it and exits.
const GENTLE: &str = r#"
    printf begun > "$dir/saved"
    trap 'printf " and finished" >> "$dir/saved"; exit 0' TERM
    : > "$dir/ready"
"#;

/// A stand-in that ignores SIGTERM, as does its child, which holds the output open.
const STUBBORN: &str = r#"
    trap '' TERM
    sleep 300 &
    echo $! > "$dir/child"
    echo $$ > "$dir/leader"
    : > "$dir/ready"
"#;

const WAIT: &str = "while :; do sleep 0.1; done";
const FLOOD: &str = "head -c 5000000 /dev/zero; while :; do sleep 0.1; done";

/// The early ends: what ends the run, what the stand-in does once it is ready, and the exit.
const ENDS: [(&str, &str, Exit); 3] = [
    ("the stop signal", WAIT, Exit::Stopped),
    ("the deadline", WAIT, Exit::TimedOut),
    ("the cap", FLOOD, Exit::TooMuchOutput),
];

/// Runs a stand-in that gets ready by `ready` and then does `body` until it is ended by `exit`,
/// and gives its world.
async fn run_to_early_end(what: &str, ready: &str, body: &str, exit: Exit) -> World {
    for seconds in DEADLINES {
        let world = World::new();
        world.script("stand-in", &format!("{ready}{body}"));
        let (stop, stopped) = watch::channel(false);
        let setup = Setup {
            deadline: match exit {
                Exit::TimedOut => Duration::from_secs(seconds),
                _ => BOUND,
            },
            stop: Some(stopped),
            ..world.setup()
        };
        let stopping = async {
            if exit == Exit::Stopped {
                world.wait_for("ready").await;
                stop.send_replace(true);
            }
        };
        let (run, ()) = tokio::join!(run("stand-in", &[], &setup), stopping);
        assert_eq!(run.exit, exit, "{what}");
        assert!(run.raw.stdout.len() <= 4 * 1024 * 1024, "{what}");
        if world.file("ready").exists() {
            return world;
        }
    }
    panic!("{what}: the stand-in was never ready");
}

#[tokio::test]
async fn every_early_end_lets_a_write_finish() {
    for (what, body, exit) in ENDS {
        let world = run_to_early_end(what, GENTLE, body, exit).await;
        assert_eq!(world.text("saved"), "begun and finished", "{what}");
    }
}

#[tokio::test]
async fn every_early_end_kills_what_ignores_it() {
    for (what, body, exit) in ENDS {
        let world = run_to_early_end(what, STUBBORN, body, exit).await;
        world.wait_gone("leader").await;
        world.wait_gone("child").await;
    }
}

#[tokio::test]
async fn nothing_starts_once_the_stop_signal_is_set() {
    let world = World::new();
    world.script("marker", ": > \"$dir/ready\"");
    world.claude(SIGNED_IN, "");
    world.codex("Logged in using ChatGPT", "");
    let (sender, receiver) = watch::channel(true);
    let setup = Setup {
        stop: Some(receiver),
        ..world.setup()
    };
    let stopped = Exit::Stopped;
    assert_eq!(run("marker", &[], &setup).await.exit, stopped);
    for &harness in Harness::ALL {
        let class = login(harness, &setup).await.class;
        assert_eq!(class, LoginClass::Ended(stopped));
        let outcome = report(harness, &setup).await.outcome;
        assert_eq!(outcome, Outcome::Ended(stopped));
    }
    // A daemon that is gone has closed the channel.
    sender.send_replace(false);
    drop(sender);
    assert_eq!(run("marker", &[], &setup).await.exit, stopped);
    for file in ["ready", "claude.calls", "codex.calls"] {
        assert!(!world.file(file).exists(), "{file}");
    }
}

#[tokio::test]
async fn a_left_over_child_neither_delays_the_output_nor_outlives_the_run() {
    let world = World::new();
    world.script(
        "leaves",
        "echo report\nsleep 300 &\necho $! > \"$dir/child\"\nexit 0",
    );
    let setup = Setup {
        deadline: BOUND,
        ..world.setup()
    };
    let started = Instant::now();
    let run = run("leaves", &[], &setup).await;
    assert!(started.elapsed() < BOUND / 2, "{:?}", started.elapsed());
    assert_eq!(run.exit, Exit::Status(Some(0)));
    assert_eq!(run.raw.stdout, b"report\n");
    world.wait_gone("child").await;
}

/// The daemon gone without a shutdown: the dropped run kills the whole group at once.
#[tokio::test]
async fn a_dropped_run_kills_its_group() {
    let world = World::new();
    world.script("stubborn", &format!("{STUBBORN}{WAIT}"));
    let setup = world.setup();
    tokio::select! {
        run = run("stubborn", &[], &setup) => panic!("{run:?}"),
        () = world.wait_for("ready") => {}
    }
    world.wait_gone("leader").await;
    world.wait_gone("child").await;
}

#[test]
fn the_debug_text_of_a_run_holds_no_output() {
    let run = Run {
        exit: Exit::Status(Some(0)),
        raw: Raw {
            stdout: b"someone@example.com".to_vec(),
            stderr: b"more".to_vec(),
        },
    };
    let text = format!("{run:?}");
    assert!(text.contains("19 and 4 bytes"), "{text}");
    assert!(
        !text.contains("someone") && !text.contains("more"),
        "{text}"
    );
}

// The reports.

/// The recorded `/usage` stream and app server answers.
const CLAUDE_RECORDING: &str =
    include_str!("../../../../tests/harness/usage/fixtures/claude.jsonl");
const CODEX_RECORDING: &str = include_str!("../../../../tests/harness/usage/fixtures/codex.jsonl");

/// A `/usage` stream with `rows`, its report beside the message as in the recording.
fn usage(rows: &Value) -> String {
    let lines = [
        json!({"type": "system", "subtype": "init", "mcp_servers": [], "model": "opus"}),
        json!({"type": "assistant", "message": {
            "model": "<synthetic>", "content": [], "usage": {"output_tokens": 0},
        }, "usage_report": {
            "output_tokens": 7,
            "rate_limits": {"limits": rows, "extra_usage": {"used_credits": 3}},
        }}),
        json!({"type": "result", "subtype": "success", "usage": {"output_tokens": 0}}),
    ];
    let mut text = "a line that is no JSON\n".to_owned();
    for line in lines {
        text.push_str(&format!("{line}\n"));
    }
    text
}

/// The app server's answer with `limits`.
fn answer(limits: &Value) -> String {
    format!("{}\n", json!({"id": 1, "result": {"rateLimits": limits}}))
}

/// What the parser makes of the Claude Code output `text` of a run that ended well.
fn claude_outcome(text: &str) -> Outcome {
    claude_run(text, Exit::Status(Some(0)))
}

fn claude_run(text: &str, exit: Exit) -> Outcome {
    claude::outcome(&Run {
        exit,
        raw: Raw {
            stdout: text.as_bytes().to_vec(),
            stderr: Vec::new(),
        },
    })
}

/// What the parser makes of the app server's `limits`.
fn codex_outcome(limits: &Value) -> Outcome {
    let mut talk = codex::Conversation::default();
    assert!(matches!(
        talk.hear(br#"{"id":0,"result":{}}"#),
        codex::Step::Say(_)
    ));
    assert!(matches!(
        talk.hear(answer(limits).as_bytes()),
        codex::Step::Done
    ));
    talk.outcome(Exit::Status(None))
}

/// The names and percentages of a read report, and how many rows were not readable.
fn read(outcome: &Outcome) -> (Vec<(&str, f64)>, usize) {
    let Outcome::Read { limits, unreadable } = outcome else {
        panic!("not read: {outcome:?}");
    };
    let limits = limits
        .iter()
        .map(|limit| (limit.name.as_str(), limit.used_percent))
        .collect();
    (limits, *unreadable)
}

fn scoped(scope: &str, name: &str, percent: f64) -> Value {
    json!({"kind": "weekly_scoped", "percent": percent, "scope": {scope: {"display_name": name}}})
}

/// The names, percentages and reset times of a read report.
fn recorded(outcome: &Outcome) -> Vec<(&str, f64, bool)> {
    let Outcome::Read { limits, unreadable } = outcome else {
        panic!("not read: {outcome:?}");
    };
    assert_eq!(*unreadable, 0);
    assert!(limits.iter().all(|limit| limit.observed_at.is_some()));
    limits
        .iter()
        .map(|limit| {
            let is_timed = limit.resets_at.is_some();
            (limit.name.as_str(), limit.used_percent, is_timed)
        })
        .collect()
}

#[test]
fn the_recorded_reports_are_read() {
    let claude = claude_outcome(CLAUDE_RECORDING);
    // The recorder masked the model's name.
    let scoped = ("seven_day_name_30_", 0.0, true);
    assert_eq!(recorded(&claude), [("seven_day", 15.0, true), scoped]);

    let mut talk = codex::Conversation::default();
    let mut lines = CODEX_RECORDING.lines();
    let first = lines.next().unwrap_or_default().as_bytes();
    assert!(matches!(talk.hear(first), codex::Step::Say(_)));
    let second = lines.next().unwrap_or_default().as_bytes();
    assert!(matches!(talk.hear(second), codex::Step::Done));
    let codex = talk.outcome(Exit::Status(Some(0)));
    let windows = [("five_hour", 0.0, true), ("seven_day", 12.0, true)];
    assert_eq!(recorded(&codex), windows);
}

#[test]
fn claude_rows_take_the_names_of_the_stream() {
    let outcome = claude_outcome(&usage(&json!([
        {"kind": "session", "percent": 12.5, "resets_at": "2030-01-02T03:04:05.5+02:00"},
        {"kind": "weekly_all", "percent": 0, "resets_at": null},
        scoped("model", "Opus 4.5", 101.0),
        scoped("surface", "Some (new) Surface", 3.0),
        {"kind": "weekly_scoped", "percent": 4, "scope": {
            "model": {"display_name": " - "}, "surface": {"display_name": "Elsewhere"},
        }},
        {"kind": "Spend-Limit", "percent": 5, "resets_at": "soon"},
        {"kind": "session", "percent": 99},
        {"kind": "a kind whose name goes on far beyond forty characters", "percent": 6},
    ])));
    assert_eq!(
        read(&outcome),
        (
            vec![
                ("five_hour", 12.5),
                ("seven_day", 0.0),
                ("seven_day_opus_4_5", 101.0),
                ("seven_day_some_new_surface", 3.0),
                ("seven_day_elsewhere", 4.0),
                ("spend_limit", 5.0),
                ("a_kind_whose_name_goes_on_far_beyond_for", 6.0),
            ],
            0
        )
    );
    let Outcome::Read { limits, .. } = outcome else {
        unreachable!();
    };
    assert_eq!(
        limits[0].resets_at,
        Some("2030-01-02T01:04:05.5Z".parse().unwrap())
    );
    assert_eq!(limits[1].resets_at, None, "no reset time");
    assert_eq!(limits[5].resets_at, None, "an unreadable reset time");
    assert!(limits.iter().all(|limit| limit.observed_at.is_some()));
}

#[test]
fn codex_windows_are_named_after_their_length() {
    let window =
        |used: Value, minutes: Value| json!({"usedPercent": used, "windowDurationMins": minutes});
    for (limits, expected) in [
        (
            json!({
                "primary": window(json!(1), json!(300)),
                "secondary": window(json!(0), json!(10080)),
            }),
            vec![("five_hour", 1.0), ("seven_day", 0.0)],
        ),
        (
            json!({"primary": window(json!(2.5), json!(60)), "secondary": null}),
            vec![("60_minutes", 2.5)],
        ),
        (
            json!({
                "primary": window(json!(3), json!(null)),
                "secondary": window(json!(4), json!(0)),
            }),
            vec![("primary", 3.0), ("secondary", 4.0)],
        ),
        (json!({"primary": null, "secondary": null}), vec![]),
    ] {
        assert_eq!(read(&codex_outcome(&limits)), (expected, 0), "{limits}");
    }
    let timed = codex_outcome(&json!({
        "primary": {"usedPercent": 1, "windowDurationMins": 300, "resetsAt": 1_893_553_445},
        "secondary": {"usedPercent": 1, "windowDurationMins": 10080, "resetsAt": 1e300},
    }));
    let Outcome::Read { limits, .. } = timed else {
        panic!("{timed:?}");
    };
    assert_eq!(
        limits[0].resets_at,
        Some("2030-01-02T03:04:05Z".parse().unwrap())
    );
    assert_eq!(limits[1].resets_at, None, "an unreadable reset time");
}

/// No figure is made up: a row without a percentage, or with one that is none, is left out.
#[test]
fn a_row_without_a_readable_percentage_is_left_out_and_counted() {
    let rows = json!([
        {"kind": "session"},
        {"kind": "a", "percent": "12"},
        {"kind": "b", "percent": -1},
        {"kind": "c", "percent": null},
        {"kind": "weekly_all", "percent": 0},
        7,
    ]);
    assert_eq!(
        read(&claude_outcome(&usage(&rows))),
        (vec![("seven_day", 0.0)], 5)
    );
    assert_eq!(
        read(&codex_outcome(
            &json!({"primary": {"windowDurationMins": 300}, "secondary": {"usedPercent": 0}})
        )),
        (vec![("secondary", 0.0)], 1)
    );
    assert_eq!(
        codex_outcome(&json!({"primary": {"usedPercent": "1"}, "secondary": null})),
        Outcome::Unreadable(1)
    );
}

#[test]
fn at_most_sixteen_limits_are_kept() {
    let rows: Vec<Value> = (0..20)
        .map(|n| json!({"kind": format!("k{n}"), "percent": n}))
        .collect();
    let outcome = claude_outcome(&usage(&json!(rows)));
    let (limits, unreadable) = read(&outcome);
    assert_eq!(
        (limits.len(), limits[15], unreadable),
        (16, ("k15", 15.0), 0)
    );
}

/// Every kind of unusable name is left out, so the heartbeat that carries the rest passes the
/// plane's receive check.
#[test]
fn a_row_without_a_usable_name_never_reaches_the_heartbeat() {
    let outcome = claude_outcome(&usage(&json!([
        {"percent": 1},
        {"kind": 7, "percent": 1},
        {"kind": "", "percent": 1},
        {"kind": " -/- ", "percent": 1},
        {"kind": "\u{0436}", "percent": 1},
        {"kind": "weekly_scoped", "percent": 1},
        {"kind": "weekly_scoped", "percent": 1, "scope": {"model": {"display_name": null}}},
        scoped("model", "", 1.0),
        scoped("surface", "\u{4f5c}", 1.0),
        {"kind": "session", "percent": 1},
    ])));
    assert_eq!(read(&outcome), (vec![("five_hour", 1.0)], 9));
    let Outcome::Read { limits, .. } = outcome else {
        unreachable!();
    };
    let heartbeat = wire::Heartbeat {
        state: wire::RunnerState::Online.into(),
        load: Some(wire::LoadSummary::default()),
        capabilities_digest: "0".repeat(64),
        budget: limits,
        ..wire::Heartbeat::default()
    };
    wire::ConnectRequest {
        body: Some(wire::connect_request::Body::Heartbeat(heartbeat)),
    }
    .receive()
    .expect("the heartbeat passes the receive check");
}

#[test]
fn an_answer_without_a_report_is_told_from_an_empty_one() {
    assert_eq!(
        read(&claude_outcome(&usage(&json!([])))),
        (vec![], 0),
        "no limit at all"
    );
    for text in [
        "",
        "{}\n",
        "{\"usage_report\": null}\n",
        "{\"usage_report\": {\"rate_limits\": null}}\n",
        "{\"usage_report\": {\"rate_limits\": {\"limits\": {}}}}\n",
    ] {
        assert_eq!(claude_outcome(text), Outcome::NoReport, "{text}");
    }
    for limits in [json!(null), json!({}), json!({"tertiary": {}})] {
        assert_eq!(codex_outcome(&limits), Outcome::NoReport, "{limits}");
    }
    for exit in [
        Exit::Status(Some(1)),
        Exit::Status(None),
        Exit::TimedOut,
        Exit::TooMuchOutput,
        Exit::Missing,
    ] {
        let rows = json!([{"kind": "session", "percent": 1}]);
        assert_eq!(claude_run(&usage(&rows), exit), Outcome::Ended(exit));
    }
}

#[test]
fn the_guard_sees_a_model_turn_however_the_run_ended() {
    let rows = json!([{"kind": "session", "percent": 1}]);
    for line in [
        json!({"type": "assistant", "message": {"model": "claude-opus-4-5"}}),
        json!({"type": "result", "usage": {"output_tokens": 3}}),
        json!({"type": "result", "modelUsage": {"m": {"outputTokens": 3}}}),
    ] {
        for exit in [Exit::Status(Some(0)), Exit::Status(Some(1)), Exit::TimedOut] {
            let text = format!("{}{line}\n", usage(&rows));
            assert_eq!(claude_run(&text, exit), Outcome::ModelTurn, "{line}");
        }
    }
}

// The logins and the poll.

#[tokio::test]
async fn the_claude_login_is_judged_by_its_three_fields() {
    let world = World::new();
    for (status, expected) in [
        (SIGNED_IN, LoginClass::Subscription),
        (r#"{"loggedIn": false}"#, LoginClass::LoggedOut),
        (
            r#"{"loggedIn": true, "authMethod": "api_key", "apiProvider": "firstParty"}"#,
            LoginClass::Other,
        ),
        (
            r#"{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "bedrock"}"#,
            LoginClass::Other,
        ),
        (
            r#"{"loggedIn": true, "authMethod": "claude.ai"}"#,
            LoginClass::Unknown,
        ),
        (
            r#"{"loggedIn": true, "apiProvider": "firstParty"}"#,
            LoginClass::Unknown,
        ),
        (r#"{"authMethod": "claude.ai"}"#, LoginClass::Unknown),
        ("Signed in", LoginClass::Unknown),
    ] {
        world.claude(status, "");
        let login = login(Harness::Claude, &world.setup()).await;
        assert_eq!(login.class, expected, "{status}");
    }
    assert!(
        world
            .text("claude.calls")
            .lines()
            .all(|call| call == "[auth][status][--json]")
    );
    // Claude Code exits with 1 when it is logged out, and any other failure tells no login.
    world.script("claude", "echo '{\"loggedIn\": false}'; exit 1");
    let logged_out = login(Harness::Claude, &world.setup()).await;
    assert_eq!(logged_out.class, LoginClass::LoggedOut);
    world.script("claude", "echo 'unknown command'; exit 2");
    let failed = login(Harness::Claude, &world.setup()).await;
    let status = Exit::Status(Some(2));
    assert_eq!(failed.class, LoginClass::Ended(status));
    assert_eq!(failed.status.expect("the run").exit, status);
}

#[tokio::test]
async fn the_codex_login_is_read_from_both_streams() {
    let world = World::new();
    for (text, exit, expected) in [
        ("Logged in using ChatGPT", 0, Some(LoginClass::Subscription)),
        (
            "Logged in using an API key - sk-x",
            0,
            Some(LoginClass::Other),
        ),
        ("Not logged in", 1, Some(LoginClass::LoggedOut)),
        ("Signed in with ChatGPT", 0, Some(LoginClass::Unknown)),
        ("Logged in using a device", 0, Some(LoginClass::Unknown)),
        ("Logged in using ChatGPT", 1, None),
        ("unknown command", 2, None),
    ] {
        for stream in ["1", "2"] {
            world.script(
                "codex",
                &format!("echo 'a notice' >&{stream}; echo '{text}' >&{stream}; exit {exit}"),
            );
            let expected = expected.unwrap_or(LoginClass::Ended(Exit::Status(Some(exit))));
            let login = login(Harness::Codex, &world.setup()).await;
            assert_eq!(login.class, expected, "{text}");
        }
    }
}

const ROWS: &str = "claude usage: 1 limits read, 0 rows not readable";

/// One row of Claude Code's report.
fn one_row(percent: f64) -> String {
    usage(&json!([{"kind": "session", "percent": percent}]))
}

/// A poll asks with exactly the listed arguments and messages.
#[tokio::test]
async fn a_signed_in_harness_is_asked_for_its_limits() {
    let world = World::new();
    world.claude(SIGNED_IN, &one_row(41.0));
    world.codex(
        "Logged in using ChatGPT",
        &answer(&json!({"primary": {"usedPercent": 42, "windowDurationMins": 300}})),
    );
    let mut setup = world.setup();
    setup.set("OPENAI_API_KEY", "for another tool");
    setup.set("ANTHROPIC_API_KEY", "");
    for (harness, percent) in [(Harness::Claude, 41.0), (Harness::Codex, 42.0)] {
        let Polled::Asked(outcome) = poll(harness, &setup).await else {
            panic!("{harness:?} was not asked");
        };
        assert_eq!(read(&outcome), (vec![("five_hour", percent)], 0));
    }
    assert_eq!(
        world.text("claude.calls"),
        "[auth][status][--json]\n\
         [-p][/usage][--safe-mode][--setting-sources][project,local][--strict-mcp-config]\
         [--mcp-config][{\"mcpServers\":{}}][--no-session-persistence]\
         [--output-format][stream-json][--verbose]\n"
    );
    assert_eq!(world.text("codex.calls"), "[login][status]\n[app-server]\n");
    assert_eq!(world.text("unexpected"), "", "messages besides the three");
}

#[tokio::test]
async fn a_key_a_token_or_an_endpoint_in_the_environment_is_not_polled() {
    let world = World::new();
    world.claude(SIGNED_IN, &one_row(1.0));
    world.codex("Logged in using ChatGPT", "");
    for (harness, names) in [
        (
            Harness::Claude,
            &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX",
                "CLAUDE_CODE_USE_FOUNDRY",
            ][..],
        ),
        (Harness::Codex, &["CODEX_API_KEY", "OPENAI_BASE_URL"]),
    ] {
        for &name in names {
            let mut setup = world.setup();
            setup.set(name, "the-value");
            let polled = poll(harness, &setup).await;
            assert_eq!(polled, Polled::NotAsked(LoginClass::Variable(name)));
            let line = polled.to_string();
            assert!(line.contains(name) && !line.contains("the-value"), "{line}");
        }
    }
    for calls in ["claude.calls", "codex.calls"] {
        assert!(!world.file(calls).exists(), "{calls}");
    }
}

#[tokio::test]
async fn a_login_that_is_no_subscription_is_not_asked_for_a_report() {
    let world = World::new();
    for (status, class) in [
        (r#"{"loggedIn": false}"#, LoginClass::LoggedOut),
        (
            r#"{"loggedIn": true, "authMethod": "api_key", "apiProvider": "firstParty"}"#,
            LoginClass::Other,
        ),
        (r#"{"loggedIn": true}"#, LoginClass::Unknown),
    ] {
        world.claude(status, &one_row(1.0));
        let polled = poll(Harness::Claude, &world.setup()).await;
        assert_eq!(polled, Polled::NotAsked(class), "{status}");
    }
    assert!(!world.text("claude.calls").contains("/usage"));
    for (status, class) in [
        ("Not logged in", LoginClass::LoggedOut),
        ("Logged in using an API key", LoginClass::Other),
        ("Welcome", LoginClass::Unknown),
    ] {
        world.codex(status, "");
        let polled = poll(Harness::Codex, &world.setup()).await;
        assert_eq!(polled, Polled::NotAsked(class), "{status}");
    }
    assert!(!world.text("codex.calls").contains("app-server"));
}

#[tokio::test]
async fn an_app_server_that_gives_no_limits_is_a_failure() {
    let world = World::new();
    let setup = world.setup();
    for (text, expected) in [
        (
            r#"{"id": 1, "error": {"code": 1, "message": "no"}}"#,
            Outcome::Refused,
        ),
        (r#"{"id": 1, "result": {}}"#, Outcome::NoReport),
    ] {
        world.codex("", &format!("{text}\n"));
        let outcome = report(Harness::Codex, &setup).await.outcome;
        assert_eq!(outcome, expected, "{text}");
    }
    // One that refuses the first message is asked nothing, and one that exits has not answered.
    world.script(
        "codex",
        r#"read -r line; echo '{"id": 0, "error": {}}'
        while read -r line; do echo "$line" >> "$dir/unexpected"; done; exit 0"#,
    );
    let refused = report(Harness::Codex, &setup).await.outcome;
    assert_eq!(refused, Outcome::NotOpened);
    let line = Polled::Asked(refused).to_string();
    assert_eq!(line, "the app server refused the opening message");
    assert_eq!(world.text("unexpected"), "");
    world.script("codex", "read -r line; exit 4");
    let exited = report(Harness::Codex, &setup).await.outcome;
    assert_eq!(exited, Outcome::Ended(Exit::Status(Some(4))));
}

/// The answer of an app server that exits right after it is still read.
#[tokio::test]
async fn an_answer_is_read_although_the_app_server_exits_with_it() {
    let world = World::new();
    world.script(
        "codex",
        r#"read -r line; echo '{"id": 0, "result": {}}'; read -r line; read -r line
        echo '{"id": 1, "result": {"rateLimits": {"primary": {"usedPercent": 5}}}}'; exit 0"#,
    );
    let outcome = report(Harness::Codex, &world.setup()).await.outcome;
    assert_eq!(read(&outcome), (vec![("primary", 5.0)], 0));
}

#[test]
fn each_outcome_keeps_replaces_or_clears_the_figures() {
    let limit = Limit {
        name: "five_hour".to_owned(),
        ..Limit::default()
    };
    let asked = Polled::Asked;
    let login = Polled::NotAsked;
    for (polled, figures) in [
        (
            asked(Outcome::Read {
                limits: vec![limit.clone()],
                unreadable: 2,
            }),
            Some(vec![limit]),
        ),
        (
            asked(Outcome::Read {
                limits: vec![],
                unreadable: 0,
            }),
            Some(vec![]),
        ),
        (asked(Outcome::Unreadable(3)), None),
        (asked(Outcome::NoReport), None),
        (asked(Outcome::Refused), None),
        (asked(Outcome::NotOpened), None),
        (asked(Outcome::Ended(Exit::Missing)), None),
        (asked(Outcome::Ended(Exit::Failed)), None),
        (asked(Outcome::Ended(Exit::Status(Some(1)))), None),
        (asked(Outcome::Ended(Exit::TimedOut)), None),
        (asked(Outcome::Ended(Exit::TooMuchOutput)), None),
        (login(LoginClass::Unknown), None),
        (login(LoginClass::Ended(Exit::Missing)), None),
        (login(LoginClass::Ended(Exit::Status(Some(1)))), None),
        (login(LoginClass::Ended(Exit::TimedOut)), None),
        (login(LoginClass::LoggedOut), Some(vec![])),
        (login(LoginClass::Other), Some(vec![])),
        (login(LoginClass::Variable("CODEX_API_KEY")), Some(vec![])),
        (asked(Outcome::ModelTurn), Some(vec![])),
    ] {
        assert_eq!(polled.figures(), figures, "{polled}");
    }
    let missing = login(LoginClass::Ended(Exit::Missing)).to_string();
    assert!(missing.contains("not on this runner's PATH"), "{missing}");
}

/// A running poll task.
struct Polling {
    stop: watch::Sender<bool>,
    latest: watch::Receiver<Vec<Limit>>,
    log: Log,
    task: JoinHandle<()>,
}

impl Polling {
    /// Polls Claude Code in `world`, again a moment after each poll.
    fn start(world: &World, deadline: Duration) -> Polling {
        let (stop, stopped) = watch::channel(false);
        let (latest, watched) = watch::channel(Vec::new());
        let log = Log::default();
        let setup = Setup {
            deadline,
            stop: Some(stopped),
            ..world.setup()
        };
        let pause = Duration::from_millis(50);
        Polling {
            stop,
            latest: watched,
            log: log.clone(),
            task: tokio::spawn(keep_polling(Harness::Claude, pause, setup, latest, log)),
        }
    }

    async fn wait_logged(&self, line: &str) {
        eventually(line, || self.log.text().contains(line)).await;
    }

    async fn ended(self) {
        tokio::time::timeout(BOUND, self.task)
            .await
            .expect("the task ends")
            .unwrap();
    }
}

#[tokio::test]
async fn a_failed_poll_keeps_the_last_figures_and_each_change_is_logged_once() {
    let world = World::new();
    world.claude(SIGNED_IN, &one_row(41.0));
    let polling = Polling::start(&world, BOUND);
    polling.wait_logged(ROWS).await;

    world.put("claude.report", &usage(&json!([{"kind": "session"}])));
    polling
        .wait_logged("none of the report's 1 rows is readable")
        .await;
    let first = polling.latest.borrow().clone();
    assert_eq!(first[0].used_percent, 41.0);
    let observed = first[0].observed_at.expect("a time");

    world.put("claude.status", "someone@example.com");
    polling.wait_logged("was not understood").await;
    std::fs::remove_file(world.file("claude")).unwrap();
    polling.wait_logged("not on this runner's PATH").await;
    assert_eq!(*polling.latest.borrow(), first, "with their own time");

    world.claude(SIGNED_IN, &one_row(43.0));
    eventually("the new figure", || {
        polling.latest.borrow()[0].used_percent == 43.0
    })
    .await;
    let renewed = polling.latest.borrow()[0].observed_at.expect("a time");
    let time = |at| SystemTime::try_from(at).unwrap();
    assert!(time(renewed) > time(observed));

    world.put("claude.status", r#"{"loggedIn": false}"#);
    eventually("no figures", || polling.latest.borrow().is_empty()).await;
    polling.wait_logged("logged out").await;
    polling.stop.send_replace(true);
    let log = polling.log.clone();
    polling.ended().await;
    let log = log.text();
    assert_eq!(log.matches(ROWS).count(), 2, "{log}");
    assert_eq!(log.lines().count(), 6, "{log}");
    assert!(!log.contains("someone"), "{log}");
}

#[tokio::test]
async fn a_timeout_is_logged_and_the_next_poll_is_tried() {
    let world = World::new();
    world.claude(SIGNED_IN, &one_row(41.0));
    world.put("hang", "");
    let polling = Polling::start(&world, Duration::from_secs(DEADLINES[1]));
    polling
        .wait_logged("claude usage: the poll timed out")
        .await;
    std::fs::remove_file(world.file("hang")).unwrap();
    polling.wait_logged(ROWS).await;
}

#[tokio::test]
async fn a_poll_that_is_stopped_changes_no_figures_and_is_not_logged() {
    let world = World::new();
    world.claude(SIGNED_IN, &one_row(41.0));
    let polling = Polling::start(&world, BOUND);
    polling.wait_logged(ROWS).await;
    world.put("hang", "");
    world.wait_for("hanging").await;
    polling.stop.send_replace(true);
    let (latest, log) = (polling.latest.clone(), polling.log.clone());
    polling.ended().await;
    assert_eq!(latest.borrow()[0].used_percent, 41.0);
    assert_eq!(log.text().lines().count(), 1, "{}", log.text());
}

#[tokio::test]
async fn a_model_turn_ends_the_polling() {
    let world = World::new();
    world.claude(SIGNED_IN, &one_row(41.0));
    let polling = Polling::start(&world, BOUND);
    polling.wait_logged(ROWS).await;
    let turn = json!({"type": "assistant", "message": {"model": "claude-opus-4-5"}});
    world.put("claude.report", &format!("{turn}\n"));
    let (latest, log) = (polling.latest.clone(), polling.log.clone());
    // Nobody sets the stop signal: the task ends by itself.
    polling.ended().await;
    assert!(latest.borrow().is_empty());
    assert!(log.text().contains("made a model turn"), "{}", log.text());
}

/// A shutdown waits for the CLI it asks to end, and leaves none behind.
#[tokio::test]
async fn a_shutdown_ends_every_poll_within_the_grace() {
    let world = World::new();
    let stubborn = format!("[ \"$1\" = auth ] && exec cat \"$dir/status\"\n{STUBBORN}{WAIT}");
    world.put("status", SIGNED_IN);
    world.script("claude", &stubborn);
    let (mut polls, limits) = Polls::spawn(
        Harness::ALL,
        BOUND,
        world.setup().environment,
        Log::default(),
    );
    assert_eq!(limits.len(), 2);
    world.wait_for("ready").await;
    polls.shutdown(BOUND).await;
    world.wait_gone("leader").await;
    world.wait_gone("child").await;
}
