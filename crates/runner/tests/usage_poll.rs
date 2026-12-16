//! The daemon's usage poll end to end: `mintswarm-runner run` with stand-in CLIs reports their
//! limits in its heartbeats to a fake plane while no stage runs, goes on sending heartbeats
//! whatever a CLI does, and leaves none of a CLI's processes behind when it stops.
//!
//! The stand-ins are alone on the daemon's `PATH`, beside a `git` that hands over to the real
//! one, and `HOME` is a temporary directory, so no test reaches a real CLI or login. Their
//! reports are written by hand until the maintainer's recordings replace them.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test.

#![cfg(test)]

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime};

use mintswarm_proto::fakes::plane::{DEV_RUNNER_ID, FakePlane, RunningFakePlane};
use mintswarm_proto::runner::v1::ProjectRepository;
use mintswarm_proto::runner::v1::usage::Limit;
use mintswarm_runner::daemon::SHUTDOWN_GRACE;
use mintswarm_runner::runner_dir::{self, claim};
use rustix::process::{Pid, Signal, test_kill_process};
use tempfile::TempDir;

/// The binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(90);

/// A report with two limits, as `claude -p /usage` gives it.
const CLAUDE_REPORT: &str = concat!(
    r#"{"type":"system","subtype":"init"}"#,
    "\n",
    r#"{"type":"assistant","message":{"model":"<synthetic>","usage_report":{"rate_limits":{"limits":["#,
    r#"{"kind":"session","percent":12.5,"resets_at":"2030-01-01T00:00:00+00:00"},"#,
    r#"{"kind":"weekly_scoped","percent":0,"scope":{"model":{"display_name":"Opus"}}}]}}}}"#,
    "\n"
);

/// The app server's answers, the second with two windows.
const CODEX_ANSWERS: [&str; 2] = [
    r#"{"id":0,"result":{}}"#,
    concat!(
        r#"{"id":1,"result":{"rateLimits":{"#,
        r#""primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1893456000},"#,
        r#""secondary":{"usedPercent":7,"windowDurationMins":10080,"resetsAt":null}}}}"#
    ),
];

const CLAUDE_LIMITS: [(&str, f64); 2] = [("five_hour", 12.5), ("seven_day_opus", 0.0)];
const CODEX_LIMITS: [(&str, f64); 2] = [("five_hour", 42.0), ("seven_day", 7.0)];

/// The text a broken stand-in writes, which no log line may hold.
const SECRET: &str = "someone@example.com";

/// What a stand-in does on being asked for its report, so that it outlives SIGTERM with a child.
const STUBBORN: &str = r#"
    trap '' TERM
    sleep 300 &
    echo $! > "$dir/child"
    echo $$ > "$dir/leader"
    : > "$dir/stubborn"
    while :; do sleep 0.1; done"#;

/// A joined runner directory, the stand-ins' directory and a home.
struct World {
    tmp: TempDir,
}

impl World {
    /// A world whose `runner.yaml` names `plane` and, with `harnesses`, the enabled harnesses.
    fn new(plane: &RunningFakePlane, harnesses: &str) -> World {
        let tmp = TempDir::new().unwrap();
        let world = World { tmp };
        for name in ["bin", "home"] {
            std::fs::create_dir(world.path(name)).unwrap();
        }
        let dir = world.path("runner");
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        claim(&dir).unwrap();
        std::fs::write(
            dir.join(runner_dir::RUNNER_YAML),
            format!("plane_address: '{}'\n{harnesses}", plane.url()),
        )
        .unwrap();
        world.script("git", &format!("exec '{}' \"$@\"", real_git().display()));
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join(name)
    }

    /// Writes the stand-in `name`, a shell script with `$dir` the directory it lies in.
    fn script(&self, name: &str, body: &str) {
        let file = self.path("bin").join(name);
        let text = format!("#!/bin/sh\nPATH=/usr/bin:/bin\ndir=${{0%/*}}\n{body}\n");
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A signed-in `claude` that does `body` when asked for its report.
    fn claude(&self, body: &str) {
        std::fs::write(self.path("bin/claude.report"), CLAUDE_REPORT).unwrap();
        self.script(
            "claude",
            &format!(
                r#"if [ "$1" = auth ]; then
                    echo '{{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty"}}'
                    exit 0
                fi
                {body}"#
            ),
        );
    }

    /// A signed-in `codex` that answers for its limits, once the file `hold` is gone, and then
    /// does `body`.
    fn codex(&self, body: &str) {
        let [first, second] = CODEX_ANSWERS;
        self.script(
            "codex",
            &format!(
                r#"if [ "$1" = login ]; then echo 'Logged in using ChatGPT' >&2; exit 0; fi
                while [ -e "$dir/hold" ]; do sleep 0.1; done
                read -r line; echo '{first}'; read -r line; read -r line; echo '{second}'
                {body}"#
            ),
        );
    }

    /// Starts the daemon with the stand-ins and nothing else in its environment.
    fn start(&self) -> Runner {
        let log = self.path("log");
        let child = Command::new(BIN)
            .arg("run")
            .current_dir(self.path("runner"))
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        Runner { child, log }
    }

    async fn wait_for(&self, name: &str) {
        let file = self.path("bin").join(name);
        eventually(name, || file.exists()).await;
    }

    /// Waits until the stubborn stand-in and its child are gone.
    async fn wait_gone(&self) {
        for name in ["leader", "child"] {
            let text = std::fs::read_to_string(self.path("bin").join(name)).unwrap();
            let pid = Pid::from_raw(text.trim().parse().unwrap()).unwrap();
            eventually(name, || test_kill_process(pid).is_err()).await;
        }
    }
}

/// The `git` on the test's own `PATH`, which the daemon's start runs.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|entry| entry.join("git"))
        .find(|git| git.is_file() && git.is_absolute())
        .expect("git is on PATH")
}

/// A running daemon, killed when the test ends first.
struct Runner {
    child: Child,
    log: PathBuf,
}

impl Runner {
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }

    /// The log lines about the usage poll of `harness`.
    fn usage(&self, harness: &str) -> Vec<String> {
        let start = format!("mintswarm-runner: {harness} usage: ");
        let log = self.log();
        let lines = log.lines().filter_map(|line| line.strip_prefix(&start));
        lines.map(str::to_owned).collect()
    }

    async fn wait_logged(&self, harness: &str) {
        let what = format!("a log line about {harness}");
        eventually(&what, || !self.usage(harness).is_empty()).await;
    }

    /// Sends SIGTERM and gives the exit status and how long the daemon took.
    async fn stop(&mut self) -> (ExitStatus, Duration) {
        let pid = Pid::from_child(&self.child);
        let asked = Instant::now();
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        let mut status = None;
        eventually("the daemon's exit", || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        })
        .await;
        (status.unwrap(), asked.elapsed())
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    let end = Instant::now() + BOUND;
    while !holds() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A plane that asks for a heartbeat every second and assigns nothing.
async fn plane() -> RunningFakePlane {
    let repository = ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    };
    FakePlane::new("acme", vec![repository])
        .development()
        .heartbeat_seconds(1)
        .start()
        .await
        .unwrap()
}

/// How many heartbeats `plane` got and the limits of the last one.
fn heartbeats(plane: &RunningFakePlane) -> (u64, Vec<Limit>) {
    plane
        .last_heartbeat(DEV_RUNNER_ID)
        .map(|(count, heartbeat)| (count, heartbeat.budget))
        .unwrap_or_default()
}

/// Waits for `more` further heartbeats.
async fn wait_heartbeats(plane: &RunningFakePlane, more: u64) {
    let before = heartbeats(plane).0;
    eventually("further heartbeats", || {
        heartbeats(plane).0 >= before + more
    })
    .await;
}

#[tokio::test]
async fn a_heartbeat_carries_the_limits_of_each_signed_in_harness() {
    for (harnesses, expected) in [
        ("harnesses: {claude: }\n", CLAUDE_LIMITS.to_vec()),
        ("harnesses: {codex: {}}\n", CODEX_LIMITS.to_vec()),
        ("", [CLAUDE_LIMITS, CODEX_LIMITS].concat()),
        ("harnesses: {}\n", vec![]),
    ] {
        let plane = plane().await;
        let world = World::new(&plane, harnesses);
        world.claude("cat \"$dir/claude.report\"");
        world.codex("while read -r line; do :; done");
        let start = SystemTime::now();
        let mut runner = world.start();
        eventually(&format!("the limits with {harnesses:?}"), || {
            let (count, limits) = heartbeats(&plane);
            count > 0 && limits.len() == expected.len()
        })
        .await;
        let end = SystemTime::now();
        let limits = heartbeats(&plane).1;
        let figures: Vec<(&str, f64)> = limits
            .iter()
            .map(|limit| (limit.name.as_str(), limit.used_percent))
            .collect();
        assert_eq!(figures, expected, "{harnesses:?}");
        for limit in &limits {
            let observed = SystemTime::try_from(limit.observed_at.expect("a time")).unwrap();
            assert!((start..=end).contains(&observed), "{limit:?}");
        }
        let resets: usize = limits.iter().filter(|l| l.resets_at.is_some()).count();
        assert_eq!(resets, expected.len() / 2, "{limits:?}");
        let (status, _) = runner.stop().await;
        assert!(status.success(), "{status}: {}", runner.log());
    }
}

#[tokio::test]
async fn a_broken_cli_leaves_the_heartbeat_working_and_is_logged_once() {
    let nonsense = format!("echo '{SECRET} {{'; echo '{{\"usage_report\":7}}'");
    let failing = format!("echo '{SECRET}'; echo '{SECRET}' >&2; exit 3");
    for (what, body, line) in [
        (
            "missing",
            None,
            "the login check failed: the CLI is not on this runner's PATH",
        ),
        (
            "failing",
            Some(&failing),
            "the poll failed with exit status 3",
        ),
        ("nonsense", Some(&nonsense), "the answer holds no report"),
    ] {
        let plane = plane().await;
        let world = World::new(&plane, "harnesses: {claude: }\n");
        if let Some(body) = body {
            world.claude(body);
        }
        let mut runner = world.start();
        runner.wait_logged("claude").await;
        wait_heartbeats(&plane, 2).await;
        assert_eq!(heartbeats(&plane).1, [], "{what}");
        assert_eq!(runner.usage("claude"), [line], "{what}");
        assert!(!runner.log().contains(SECRET), "{what}: {}", runner.log());
        assert!(runner.stop().await.0.success(), "{what}");
    }
}

/// A CLI that hangs, ignores SIGTERM and has a child delays neither the heartbeats nor, past the
/// grace, the daemon's exit, and none of it is left.
#[tokio::test]
async fn a_hanging_cli_delays_no_heartbeat_and_ends_with_the_daemon() {
    let plane = plane().await;
    let world = World::new(&plane, "harnesses: {claude: }\n");
    world.claude(STUBBORN);
    let mut runner = world.start();
    world.wait_for("stubborn").await;
    wait_heartbeats(&plane, 3).await;
    assert_eq!(runner.usage("claude"), [""; 0], "the CLI still hangs");
    let (status, took) = runner.stop().await;
    assert!(status.success(), "{status}: {}", runner.log());
    // The session MCP kills a daemon that takes longer than 15 s to stop.
    assert!(took < SHUTDOWN_GRACE * 3, "{took:?}");
    world.wait_gone().await;
    assert_eq!(runner.usage("claude"), [""; 0], "a stop is not logged");
}

/// Heartbeats go on during the 4 s it takes to end an app server that has answered and then
/// ignores both its closed input and SIGTERM.
#[tokio::test]
async fn an_app_server_that_does_not_end_delays_no_heartbeat() {
    let plane = plane().await;
    let world = World::new(&plane, "harnesses: {codex: }\n");
    world.codex(STUBBORN);
    let hold = world.path("bin/hold");
    std::fs::write(&hold, "").unwrap();
    let mut runner = world.start();
    wait_heartbeats(&plane, 1).await;
    std::fs::remove_file(hold).unwrap();
    world.wait_for("stubborn").await;
    let before = heartbeats(&plane).0;
    runner.wait_logged("codex").await;
    let during = heartbeats(&plane).0 - before;
    assert!(during >= 2, "{during} heartbeats while it was ending");
    world.wait_gone().await;
    eventually("the limits", || heartbeats(&plane).1.len() == 2).await;
    assert!(runner.stop().await.0.success());
}

/// The stand-in directory holds only what the tests put there.
#[tokio::test]
async fn the_daemon_finds_no_cli_but_the_stand_ins() {
    let plane = plane().await;
    let world = World::new(&plane, "");
    let names: Vec<_> = std::fs::read_dir(world.path("bin"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["git"]);
    let mut runner = world.start();
    for harness in ["claude", "codex"] {
        runner.wait_logged(harness).await;
        let line = runner.usage(harness).concat();
        assert!(line.contains("not on this runner's PATH"), "{line}");
    }
    assert!(runner.stop().await.0.success());
}
