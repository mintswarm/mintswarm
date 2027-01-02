//! The memory store end to end, from an empty database and an empty remote: the real plane, the
//! runner daemon the session MCP starts, `tool job-agent` and the job MCP, against the fake GitHub
//! on an empty bare repository, every one a child process.
//!
//! The test makes everything it runs against in one short base directory in the system temp
//! directory, outside any git work tree: the temporary `HOME` `h/` with the bee, keeper and
//! envoy configs and the bee's key in a `file` key store, for every child but `serve`; `serve`'s
//! own empty `HOME` `s/`, with no configs and no key store, so that it mints only from the
//! SecretStore entries `apps` names; the checkout root `r/` the session MCP and `tool job-agent`
//! work in; and the fake's directory `f/`. Postgres comes from the pg harness: the test migrates
//! the database and loads both Apps' keys as SecretStore entries before `serve` starts. Every child runs in its own process group with a cleared environment, so no
//! `~/.config/mintswarm` and no GitHub host is ever reached; a watchdog child ends those groups,
//! and the recorded daemon's own group, and removes the base even when the test is killed.
//!
//! The run: `serve` with the development runner, `runner_start` and `project_facts` through the
//! session MCP, a bind that fails because the store branch is missing, `project setup memories`,
//! one memory seeded on the store branch, the bind, a later memory on the branch, `save_memory`
//! and `recall` at the pin through the job MCP, `--remove`, and a second session MCP, which finds
//! the first one's daemon running and stops it.
//!
//! It needs the runner built and the bundled `build/mcp/{session-mcp,job-mcp}/index.mjs`, which
//! the `rust-test-memory-e2e` gate builds first, and `node`, `git` and `openssl` on `PATH`.
//! Compiled only with the `memory-e2e` feature, which that gate turns on.
#![cfg(feature = "memory-e2e")]

mod support;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use mintswarm_core::testing::pg;
use mintswarm_github::test_fixtures::fake_github::{FakeApp, FakeGitHub, FakeInstallation};
use serde_json::{Value, json};
use support::{
    BEE_APP_ID, BEE_CLIENT, BEE_SLUG, ENVOY_APP_ID, ENVOY_CLIENT, ENVOY_SLUG, Home, KEEPER_APP_ID,
    KEEPER_CLIENT, KEEPER_SLUG, public_key,
};
use tokio_postgres::Config;
use tokio_postgres::config::Host;

/// The fake's repository, which holds the code and the memory store.
const REPO: &str = "acme/widgets";
/// The memory store branch.
const STORE: &str = "mintswarm-memories";
/// The start of every memory change branch.
const CHANGE_PREFIX: &str = "mintswarm-memory-change/";
/// The bee's installation on the fake's repository.
const BEE_INSTALLATION: u64 = 4242;
/// The stage the test binds, from its own stage file.
const STAGE: &str = "remember";
/// The job bound and removed.
const JOB: &str = "e2e";
/// The longest Unix socket path the runner binds: `MAX_SOCKET_PATH` in the runner.
const MAX_SOCKET_PATH: usize = 103;
/// The longest any single wait takes, a process start, a call or a run.
const BOUND: Duration = Duration::from_secs(90);
/// How long a child gets to exit on its own once its stdin is closed.
const STDIN_GRACE: Duration = Duration::from_secs(5);
/// How long a child gets after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(5);
/// The query every memory of the test matches.
const QUERY: &str = "widgets";

/// The project setup file in the checkout root, naming the fake's repository and the store.
const SETUP: &str = "\
project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// The one stage of the checkout root, with no fragments.
const STAGE_FILE: &str = "\
---
name: remember
description: The memory store end-to-end test's stage.
capabilities: [read]
tier: light
---

# Remember

Save what you learn and recall what was learnt.
";

/// The watchdog's script: `$1` is the base directory. It waits for end of file on its stdin, which
/// comes when the test process ends, normally or killed, then ends every process group listed in
/// `$1/groups`, with SIGTERM and then SIGKILL, and removes the base. The session MCP's daemon leads
/// a group of its own that is not listed: its pid is read from the session MCP's record, which
/// `runner_stop` removes.
const WATCHDOG: &str = r#"
cat >/dev/null
groups="$1/groups"
if [ -f "$groups" ]; then
    while IFS= read -r g; do
        case $g in ''|*[!0-9]*) continue ;; esac
        kill -TERM "-$g" 2>/dev/null
    done < "$groups"
    record="$1/r/build/session-mcp/runner.json"
    if [ -f "$record" ]; then
        daemon=$(sed -n 's/.*"pid":\([0-9][0-9]*\).*/\1/p' "$record")
        if [ -n "$daemon" ]; then
            kill -TERM "-$daemon" 2>/dev/null
            printf '%s\n' "$daemon" >> "$groups"
        fi
    fi
    sleep 2
    while IFS= read -r g; do
        case $g in ''|*[!0-9]*) continue ;; esac
        kill -KILL "-$g" 2>/dev/null
    done < "$groups"
fi
rm -rf "$1"
"#;

/// The shell the watchdog and the group signals run in, by absolute path.
const SHELL: &str = "/bin/sh";

/// The watchdog child: dropping it closes its stdin, which starts the clean-up.
struct Watchdog {
    _stdin: ChildStdin,
    // Never waited for: it must outlive the test process.
    _child: Child,
}

impl Watchdog {
    fn spawn(base: &Path) -> Self {
        let mut child = Command::new(SHELL)
            .args(["-c", WATCHDOG, "msw-memory-e2e-watchdog"])
            .arg(base)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("the watchdog starts");
        Self {
            _stdin: child.stdin.take().expect("the watchdog's stdin is piped"),
            _child: child,
        }
    }
}

/// Sends `signal` to the process group `group`.
fn signal_group(signal: &str, group: u32) {
    let _ = Command::new(SHELL)
        .args([
            "-c",
            "kill -\"$1\" \"-$2\" 2>/dev/null",
            "msw-memory-e2e-kill",
        ])
        .arg(signal)
        .arg(group.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Whether the process `pid` exists.
fn exists(pid: u64) -> bool {
    Command::new(SHELL)
        .args(["-c", "kill -0 \"$1\" 2>/dev/null", "msw-memory-e2e-exists"])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The pid the session MCP's record at `path` names.
fn recorded_pid(path: &Path) -> u64 {
    let text = std::fs::read_to_string(path).expect("the daemon's record exists");
    let record: Value = serde_json::from_str(&text).expect("the record is JSON");
    record["pid"].as_u64().expect("the record names a pid")
}

/// Waits at most `within` for `child` to exit.
fn wait_within(child: &mut Child, within: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The lines a child writes to one stream, collected by a thread and sent on as they come.
struct Lines {
    all: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Lines {
    /// Collects `stream`'s lines, sending each to `sink` too when one is given.
    fn collect(
        stream: impl Read + Send + 'static,
        sink: Option<std::sync::mpsc::Sender<String>>,
    ) -> Self {
        let all = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&all);
        let thread = std::thread::spawn(move || {
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                kept.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(line.clone());
                if let Some(sink) = &sink {
                    let _ = sink.send(line);
                }
            }
        });
        Self {
            all,
            thread: Some(thread),
        }
    }

    fn text(&self) -> String {
        self.all
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .join("\n")
    }

    /// Waits at most [`BOUND`] for a line holding `marker`, and returns it.
    fn wait_for(&self, marker: &str, what: &str) -> String {
        let deadline = Instant::now() + BOUND;
        loop {
            if let Some(line) = self
                .all
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|line| line.contains(marker))
            {
                return line.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{what}: no line with {marker:?} within {BOUND:?}:\n{}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A child in its own process group, listed for the watchdog. Dropping it waits `grace` for the
/// child to exit, then ends its group with SIGTERM and SIGKILL.
struct Proc {
    name: &'static str,
    child: Child,
    grace: Duration,
    stderr: Lines,
}

impl Proc {
    /// Spawns `command` in a process group of its own, with stdout piped when `stdout` is set and
    /// discarded otherwise, and lists the group in `<base>/groups`.
    fn spawn(
        name: &'static str,
        command: &mut Command,
        base: &Path,
        grace: Duration,
    ) -> (Self, Option<std::process::ChildStdout>) {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap_or_else(|error| panic!("{name} starts: {error}"));
        let mut groups = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(base.join("groups"))
            .expect("the watchdog's group list opens");
        writeln!(groups, "{}", child.id()).expect("the group is listed");
        let stderr = Lines::collect(child.stderr.take().expect("stderr is piped"), None);
        let stdout = child.stdout.take();
        (
            Self {
                name,
                child,
                grace,
                stderr,
            },
            stdout,
        )
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let group = self.child.id();
        if wait_within(&mut self.child, self.grace).is_none() {
            signal_group("TERM", group);
            if wait_within(&mut self.child, TERM_GRACE).is_none() {
                signal_group("KILL", group);
                let _ = self.child.wait();
            }
        }
        // Whatever the child left in its group goes too.
        signal_group("KILL", group);
        if let Some(thread) = self.stderr.thread.take() {
            let _ = thread.join();
        }
        if std::thread::panicking() {
            eprintln!("--- {} stderr ---\n{}", self.name, self.stderr.text());
        }
    }
}

/// An MCP server child spoken to in newline-delimited JSON-RPC over its stdio. Its stdin is
/// closed before the child is ended, so it stops on its own first.
struct Mcp {
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
    proc: Proc,
}

impl Mcp {
    /// Starts `command` and runs the `initialize` exchange.
    fn start(name: &'static str, command: &mut Command, base: &Path) -> Self {
        let (mut proc, stdout) = Proc::spawn(name, command, base, STDIN_GRACE);
        let (sink, lines) = channel();
        let stdout = Lines::collect(stdout.expect("stdout is piped"), Some(sink));
        // The stdout thread ends with the child; it is never joined.
        drop(stdout);
        let stdin = proc.child.stdin.take();
        let mut mcp = Self {
            stdin,
            lines,
            next_id: 1,
            proc,
        };
        mcp.request(
            "initialize",
            &json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "memory-e2e", "version": "0" },
            }),
        );
        mcp.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        mcp
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").expect("the request is written");
        stdin.flush().expect("the request is flushed");
    }

    /// Sends a request and waits at most [`BOUND`] for its response's `result`.
    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + BOUND;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("{}: no answer to {method} within {BOUND:?}", self.proc.name)
                }
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "{}: stdout closed before the answer to {method}:\n{}",
                    self.proc.name,
                    self.proc.stderr.text()
                ),
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(error) = message.get("error") {
                panic!("{}: {method} failed: {error}", self.proc.name);
            }
            return message.get("result").cloned().unwrap_or(Value::Null);
        }
    }

    /// Calls the tool `name`; its text and whether it is an error.
    fn call(&mut self, name: &str, arguments: &Value) -> (String, bool) {
        let result = self.request(
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        );
        let text = result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        (text, result["isError"].as_bool().unwrap_or(false))
    }
}

/// What a bounded run gave.
struct Ran {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `command` to its end in a process group of its own, within [`BOUND`].
fn run(what: &'static str, command: &mut Command, base: &Path) -> Ran {
    let (mut proc, stdout) = Proc::spawn(what, command, base, Duration::ZERO);
    drop(proc.child.stdin.take());
    let stdout = Lines::collect(stdout.expect("stdout is piped"), None);
    let status = wait_within(&mut proc.child, BOUND).unwrap_or_else(|| {
        panic!(
            "{what} did not end within {BOUND:?}:\n{}",
            proc.stderr.text()
        )
    });
    let mut stdout = stdout;
    if let Some(thread) = stdout.thread.take() {
        let _ = thread.join();
    }
    if let Some(thread) = proc.stderr.thread.take() {
        let _ = thread.join();
    }
    Ran {
        status: status.code(),
        stdout: stdout.text(),
        stderr: proc.stderr.text(),
    }
}

/// The child environment: only `PATH`, the temporary `HOME`, the three role configs and `extra`.
fn environment(command: &mut Command, home: &Home, extra: &[(&str, &str)]) {
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .env("HOME", home.path())
        .env("MSW_APP_CONFIG", home.config("bee-app.json"))
        .env("MSW_KEEPER_CONFIG", home.config("keeper-app.json"))
        .env("MSW_ENVOY_CONFIG", home.config("envoy-app.json"));
    for (name, value) in extra {
        command.env(name, value);
    }
}

/// `serve`'s environment: only `PATH`, its own empty `HOME` `home`, the bee's and the keeper's
/// role config variables naming files that do not exist there, and `extra`. It can read no App
/// key but the SecretStore's.
fn serve_environment_of<'c>(
    command: &'c mut Command,
    home: &Path,
    extra: &[(&str, &str)],
) -> &'c mut Command {
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .env("HOME", home)
        .env("MSW_APP_CONFIG", home.join("absent-bee-app.json"))
        .env("MSW_KEEPER_CONFIG", home.join("absent-keeper-app.json"));
    for (name, value) in extra {
        command.env(name, value);
    }
    command
}

/// The SecretStore's key `serve` is given: the base64 of 32 bytes.
const SECRET_STORE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// Migrates `db` and writes the bee's and the keeper's private keys as the SecretStore entries
/// `apps` names, under [`SECRET_STORE_KEY`], as `mintswarm-server secret set` does.
async fn load_app_keys(db: &pg::TestDatabase) {
    use mintswarm_config::{KeySource, Secret, SecretStoreSettings};
    use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore};
    use mintswarm_domain::auth::SecretRef;

    mintswarm_core::plane::migrate(
        db.config(),
        &mintswarm_core::testing::merge_reads::unscripted_floors(),
    )
    .await
    .expect("the test database is migrated");
    let settings = SecretStoreSettings {
        key: KeySource::Given(Secret::new(SECRET_STORE_KEY)),
    };
    let store = PgSecretStore::open(
        &settings,
        &mintswarm_github::Tools::default(),
        Err(mintswarm_github::KeyStoreError::NoHome),
    )
    .await
    .expect("a given key opens the store");
    let pool = mintswarm_core::plane::open_pool(db.config()).expect("a pool");
    for name in [support::BEE_ENTRY, support::KEEPER_ENTRY] {
        let tx = PgTx::begin(&pool).await.expect("a transaction begins");
        store
            .write(&tx, &SecretRef(name.to_owned()), support::private_key())
            .await
            .expect("the entry is written");
        tx.commit().await.expect("the write commits");
    }
}

/// The repository root, which holds the built runner's directory and the bundles.
// gate-inputs: none
fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

/// A bundle the gate builds, `build/mcp/<package>/index.mjs`, which must exist.
fn bundle(package: &str) -> PathBuf {
    let path = workspace()
        .join("build")
        .join("mcp")
        .join(package)
        .join("index.mjs");
    assert!(
        path.is_file(),
        "{} is missing: the rust-test-memory-e2e gate builds it first",
        path.display()
    );
    path
}

/// The runner binary, built beside this test's executable: two directories up, as cargo lays
/// out `deps/`.
fn runner_binary() -> PathBuf {
    let exe = std::env::current_exe().expect("the test's executable is known");
    let dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the test runs from the target's deps directory");
    let runner = dir.join("mintswarm-runner");
    assert!(
        runner.is_file(),
        "{} is missing: the rust-test-memory-e2e gate builds it first",
        runner.display()
    );
    runner
}

/// Every entry under `dir`, recursively, with its modification time, or `None` when `dir` is
/// absent.
fn snapshot(dir: &Path) -> Option<BTreeMap<PathBuf, SystemTime>> {
    fn walk(dir: &Path, root: &Path, into: &mut BTreeMap<PathBuf, SystemTime>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            into.insert(
                relative,
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            );
            if metadata.is_dir() {
                walk(&path, root, into);
            }
        }
    }
    if !dir.exists() {
        return None;
    }
    let mut entries = BTreeMap::new();
    if let Ok(metadata) = std::fs::symlink_metadata(dir) {
        entries.insert(
            PathBuf::new(),
            metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        );
    }
    walk(dir, dir, &mut entries);
    Some(entries)
}

/// A loopback port nothing listens on.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener.local_addr().expect("bound").port()
}

/// `config` as a key-value connection string, every value quoted.
fn connection_string(config: &Config) -> String {
    let quote = |value: &str| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"));
    let mut parts = Vec::new();
    for host in config.get_hosts() {
        let host = match host {
            Host::Tcp(name) => name.clone(),
            Host::Unix(path) => path.display().to_string(),
        };
        parts.push(format!("host={}", quote(&host)));
    }
    for port in config.get_ports() {
        parts.push(format!("port={port}"));
    }
    if let Some(user) = config.get_user() {
        parts.push(format!("user={}", quote(user)));
    }
    if let Some(password) = config.get_password() {
        let password = std::str::from_utf8(password).expect("a UTF-8 password");
        parts.push(format!("password={}", quote(password)));
    }
    if let Some(dbname) = config.get_dbname() {
        parts.push(format!("dbname={}", quote(dbname)));
    }
    parts.join(" ")
}

fn permissions(grants: &[(&str, &str)]) -> BTreeMap<String, String> {
    grants
        .iter()
        .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
        .collect()
}

/// `git` with no inherited configuration, on `git_dir` when one is given, in `dir`.
fn git(dir: &Path, git_dir: Option<&Path>, home: &Path) -> Command {
    let mut command = Command::new("git");
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .current_dir(dir)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "memory-e2e")
        .env("GIT_AUTHOR_EMAIL", "memory-e2e@example.test")
        .env("GIT_COMMITTER_NAME", "memory-e2e")
        .env("GIT_COMMITTER_EMAIL", "memory-e2e@example.test")
        .stdin(Stdio::piped());
    if let Some(git_dir) = git_dir {
        command.env("GIT_DIR", git_dir);
    }
    command
}

/// Runs `command` with `input` on stdin; its trimmed stdout, which must come with exit 0.
fn git_out(mut command: Command, args: &[&str], input: &[u8]) -> String {
    let mut child = command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git starts");
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(input)
        .expect("git's input is written");
    let output = child.wait_with_output().expect("git ends");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A project-scope memory file titled `title`, in the runner's format, and its path.
fn memory_file(title: &str, body: &str) -> (String, String) {
    let slug: String = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("-");
    let text = format!(
        "---\ntitle: \"{title}\"\napplies_when: \"a {QUERY} change is made\"\nscope: \"project\"\n\
         provenance: \"session\"\ncreated: \"2026-12-01T10:00:00Z\"\n---\n{body}\n"
    );
    (format!("memories/project/{slug}.md"), text)
}

/// Commits the memory titled `title` onto the store branch in the fake's bare repository, on
/// `parent`, as a keeper merge would; returns the new commit.
fn commit_memory(fake: &FakeGitHub, base: &Path, parent: &str, title: &str, body: &str) -> String {
    let git_dir = fake.git_dir();
    let index = base.join("f").join("memory-index");
    let command = || {
        let mut command = git(base, Some(&git_dir), &base.join("f"));
        command.env("GIT_INDEX_FILE", &index);
        command
    };
    let (path, text) = memory_file(title, body);
    git_out(command(), &["read-tree", parent], b"");
    let blob = git_out(
        command(),
        &["hash-object", "-w", "--stdin"],
        text.as_bytes(),
    );
    git_out(
        command(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{path}"),
        ],
        b"",
    );
    let tree = git_out(command(), &["write-tree"], b"");
    let commit = git_out(
        command(),
        &["commit-tree", &tree, "-p", parent],
        format!("Merge {title}\n").as_bytes(),
    );
    git_out(
        command(),
        &[
            "update-ref",
            &format!("refs/heads/{STORE}"),
            &commit,
            parent,
        ],
        b"",
    );
    let _ = std::fs::remove_file(&index);
    commit
}

/// The `command` and `args` of the rendered agent's one `mcpServers` entry.
fn mcp_server(agent: &str) -> (String, Vec<String>) {
    let field = |key: &str| {
        agent
            .lines()
            .find_map(|line| line.trim_start().strip_prefix(key))
            .unwrap_or_else(|| panic!("the agent has no {key:?} line:\n{agent}"))
            .to_owned()
    };
    let command: String =
        serde_json::from_str(&field("command: ")).expect("the command is one quoted string");
    let args: Vec<String> =
        serde_json::from_str(&field("args: ")).expect("the args are a list of quoted strings");
    (command, args)
}

#[test]
fn the_memory_store_works_end_to_end_from_nothing() {
    let real_runner_dir = workspace().join("build").join("runner");
    let before = snapshot(&real_runner_dir);
    let runner = runner_binary();
    let session_bundle = bundle("session-mcp");
    let job_bundle = bundle("job-mcp");

    // The base: short, in the system temp directory, outside any git work tree.
    let base = tempfile::Builder::new()
        .prefix("msw-")
        .tempdir()
        .expect("a base directory")
        .keep()
        .canonicalize()
        .expect("the base is canonical");
    let _watchdog = Watchdog::spawn(&base);
    let root = base.join("r");
    let socket = root.join("build/runner/run/tools.sock");
    let length = socket.as_os_str().len();
    assert!(
        length <= MAX_SOCKET_PATH,
        "the job tools socket {} is {length} bytes, over the limit of {MAX_SOCKET_PATH}: set a \
         shorter TMPDIR",
        socket.display()
    );
    let inside = git(&base, None, &base)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stderr(Stdio::null())
        .output()
        .expect("git runs");
    assert!(
        !String::from_utf8_lossy(&inside.stdout).contains("true"),
        "the base {} lies inside a git work tree",
        base.display()
    );

    // The world: the homes, the fake and a migrated database holding the Apps' keys.
    let home = Home::new_in(&base);
    home.put_keeper();
    home.put_envoy();
    let fake_dir = base.join("f");
    std::fs::create_dir(&fake_dir).expect("the fake's directory is made");
    let bee = FakeApp {
        app_id: BEE_APP_ID,
        client_id: BEE_CLIENT.to_owned(),
        slug: BEE_SLUG.to_owned(),
        public_key_pem: Some(public_key().to_vec()),
        installation: Some(FakeInstallation {
            id: BEE_INSTALLATION,
            permissions: permissions(&[
                ("contents", "write"),
                ("pull_requests", "write"),
                ("metadata", "read"),
            ]),
        }),
    };
    let fake = FakeGitHub::builder(&fake_dir, REPO)
        .app(bee)
        .app(FakeApp {
            app_id: KEEPER_APP_ID,
            client_id: KEEPER_CLIENT.to_owned(),
            slug: KEEPER_SLUG.to_owned(),
            public_key_pem: Some(public_key().to_vec()),
            installation: None,
        })
        .app(FakeApp {
            app_id: ENVOY_APP_ID,
            client_id: ENVOY_CLIENT.to_owned(),
            slug: ENVOY_SLUG.to_owned(),
            public_key_pem: None,
            installation: Some(FakeInstallation {
                id: 77,
                permissions: permissions(&[("administration", "write"), ("metadata", "read")]),
            }),
        })
        .start()
        .expect("the fake GitHub starts");
    assert_eq!(fake.branch(STORE), None, "the remote starts empty");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let db = runtime.block_on(pg::database()).expect("a test database");
    runtime.block_on(load_app_keys(&db));
    let serve_home = base.join("s");
    std::fs::create_dir(&serve_home).expect("serve's home is made");

    // The checkout root.
    std::fs::create_dir(&root).expect("the root is made");
    git_out(git(&root, None, home.path()), &["init", "--quiet"], b"");
    let setup = root
        .join(".mintswarm")
        .join("dogfood")
        .join("project-setup.yaml");
    std::fs::create_dir_all(setup.parent().expect("a parent")).expect("dogfood/ is made");
    std::fs::write(&setup, SETUP).expect("the setup file is written");
    let stages = root.join(".mintswarm").join("pipelines").join("agents");
    std::fs::create_dir_all(&stages).expect("pipelines/agents/ is made");
    std::fs::write(stages.join(format!("{STAGE}.md")), STAGE_FILE).expect("the stage is written");
    // The session MCP starts the runner at this fixed path under its root
    // (mcp/packages/session-mcp/src/main.ts); built from parts, so no literal names it.
    let link = root
        .join("build")
        .join("target")
        .join("debug")
        .join("mintswarm-runner");
    std::fs::create_dir_all(link.parent().expect("a parent")).expect("the link's directory");
    std::os::unix::fs::symlink(&runner, &link).expect("the runner is linked");
    let job_copy = root
        .join("build")
        .join("mcp")
        .join("job-mcp")
        .join("index.mjs");
    std::fs::create_dir_all(job_copy.parent().expect("a parent")).expect("job-mcp/ is made");
    std::fs::copy(&job_bundle, &job_copy).expect("the job MCP bundle is copied");
    let runner_dir = root.join("build").join("runner");
    std::fs::create_dir_all(&runner_dir).expect("build/runner/ is made");
    let joined = run(
        "join",
        environment_of(
            Command::new(&runner)
                .arg("--work-dir")
                .arg(&runner_dir)
                .arg("join"),
            &home,
            &[],
        ),
        &base,
    );
    assert_eq!(joined.status, Some(0), "join: {}", joined.stderr);

    // The plane.
    let settings = base.join("mintswarm.yaml");
    let text = format!(
        "listen: 127.0.0.1:0
database:
  url: \"{url}\"
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
github_status:
  endpoint: http://127.0.0.1:{closed}/components.json
github:
  api: {api}
  web: {web}
  git: {git}
{apps}development_runner:
  listen: 127.0.0.1:0
  project_id: widgets
projects:
  - project_id: widgets
    installations:
      - installation_id: {BEE_INSTALLATION}
        account: acme
        role: bee
    repositories:
      - repo_key: acme--widgets
        repo: {REPO}
        work_branch: main
    trackers:
      - tracker_key: acme--widgets
        repo: {REPO}
        mapping: default
    locations:
      definitions:
        repo: {REPO}
        ref: main
        path: .mintswarm
      settings:
        repo: {REPO}
        ref: mintswarm-settings
        path: ''
    memories:
      repo: {REPO}
      branch: {STORE}
      installation_id: {BEE_INSTALLATION}
    decision_tracker: acme--widgets
",
        url = connection_string(db.config()).replace('"', "\\\""),
        closed = closed_port(),
        api = fake.api_base(),
        web = fake.web_base(),
        git = fake.git_host(),
        apps = support::apps_yaml(true),
    );
    std::fs::write(&settings, text).expect("the settings are written");
    let server = env!("CARGO_BIN_EXE_mintswarm-server");
    let (serve, _) = Proc::spawn(
        "serve",
        serve_environment_of(
            Command::new(server)
                .current_dir(&base)
                .args(["serve", "--api-listen", "127.0.0.1:0", "--config"])
                .arg(&settings),
            &serve_home,
            &[
                ("MSW_WEBHOOK_SECRET", "it's a secret to everybody"),
                // The SecretStore's key: the base64 of 32 bytes.
                ("MINTSWARM_SECRET_STORE_KEY", SECRET_STORE_KEY),
            ],
        ),
        &base,
        Duration::ZERO,
    );
    let line = serve
        .stderr
        .wait_for("serving the development RunnerService on http://", "serve");
    let plane = line
        .split("serving the development RunnerService on ")
        .nth(1)
        .expect("the line names the address")
        .trim()
        .to_owned();

    // The runner config. No harness is enabled, so the daemon runs no real CLI.
    std::fs::write(
        runner_dir.join("runner.yaml"),
        format!(
            "plane_address: \"{plane}\"
harnesses: {{}}
github:
  api: \"{api}\"
  git: \"{git}\"
  ca_file: \"{ca}\"
github_retry:
  attempts: 2
  base_delay: 1
  max_delay: 1
  total: 10
",
            api = fake.api_base(),
            git = fake.git_host(),
            ca = fake.root().display(),
        ),
    )
    .expect("runner.yaml is written");

    // The session MCP, which starts the daemon.
    let mut session = Mcp::start(
        "session MCP",
        environment_of(
            Command::new("node").arg(&session_bundle).current_dir(&root),
            &home,
            &[],
        ),
        &base,
    );
    let (started, failed) = session.call("runner_start", &json!({}));
    assert!(!failed, "runner_start: {started}");
    let deadline = Instant::now() + BOUND;
    loop {
        let (facts, failed) = session.call("project_facts", &json!({}));
        let found = !failed
            && serde_json::from_str::<Value>(&facts).is_ok_and(|facts| {
                facts["repositories"]
                    .as_array()
                    .is_some_and(|repositories| {
                        repositories.iter().any(|repository| {
                            repository["owner_name"] == REPO && repository["work_branch"] == "main"
                        })
                    })
            });
        if found {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "project_facts never named {REPO} on main within {BOUND:?}: {facts}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }

    let job_agent = |args: &[&str]| {
        let mut command = Command::new(&runner);
        command
            .arg("--work-dir")
            .arg(&runner_dir)
            .args(["tool", "job-agent", "--worktree"])
            .arg(&root)
            .args(args)
            .current_dir(&root);
        environment(&mut command, &home, &[]);
        run("tool job-agent", &mut command, &base)
    };

    // No setup: the bind fails and names the missing store branch.
    let nosetup = job_agent(&["--job", "nosetup", "--stage", STAGE]);
    assert_eq!(nosetup.status, Some(2), "{}", nosetup.stderr);
    assert!(
        nosetup.stderr.contains(STORE),
        "the failure names {STORE}: {}",
        nosetup.stderr
    );

    // Setup.
    let api = fake.api_base();
    let web = fake.web_base();
    let set_up = run(
        "project setup memories",
        environment_of(
            Command::new(server)
                .current_dir(&base)
                .args(["project", "setup", "memories", "--setup"])
                .arg(&setup)
                .args(["--github-api", &api, "--github-web", &web]),
            &home,
            &[],
        ),
        &base,
    );
    assert_eq!(
        set_up.status,
        Some(0),
        "{}\n{}",
        set_up.stdout,
        set_up.stderr
    );
    let empty = fake.branch(STORE).expect("setup made the store branch");

    // One memory on the store branch, as a merged change would leave it.
    let seeded = commit_memory(
        &fake,
        &base,
        &empty,
        "Widgets release checklist",
        "Check the widgets changelog before a release.",
    );

    // The bind pins the job to the seeded head.
    let bound = job_agent(&["--job", JOB, "--stage", STAGE]);
    assert_eq!(bound.status, Some(0), "{}", bound.stderr);
    assert_eq!(
        bound.stdout.lines().next(),
        Some(format!("pin {seeded}").as_str()),
        "{}",
        bound.stdout
    );
    let record = runner_dir
        .join("run")
        .join("jobs")
        .join(format!("{JOB}.json"));
    assert!(
        record.is_file(),
        "the job's binding {} exists",
        record.display()
    );
    let agent_path = root
        .join(".claude")
        .join("agents")
        .join(format!("msw-job-{JOB}--{STAGE}.md"));
    let agent = std::fs::read_to_string(&agent_path).expect("the agent is rendered");

    // The head moves past the pin.
    commit_memory(
        &fake,
        &base,
        &seeded,
        "Widgets later note",
        "A widgets note merged after the job was bound.",
    );

    // The job MCP, as the agent runs it.
    let (program, args) = mcp_server(&agent);
    let mut job = Mcp::start(
        "job MCP",
        environment_of(
            Command::new(&program).args(&args).current_dir(&root),
            &home,
            &[],
        ),
        &base,
    );
    let (saved, failed) = job.call(
        "save_memory",
        &json!({
            "title": "Widgets build note",
            "applies_when": "a widgets build runs",
            "body": "Build the widgets with the release profile.",
            "scope": { "kind": "project" },
        }),
    );
    assert!(!failed, "save_memory: {saved}");
    let (recalled, failed) = job.call("recall", &json!({ "query": QUERY }));
    assert!(!failed, "recall: {recalled}");
    let matches: Value = serde_json::from_str(&recalled).expect("recall answers JSON");
    let titles: Vec<&str> = matches
        .as_array()
        .expect("recall answers a list")
        .iter()
        .filter_map(|found| found["title"].as_str())
        .collect();
    assert_eq!(titles, ["Widgets release checklist"], "{recalled}");

    // Exactly one pull request on the store, from a change branch the fake's git accepted.
    let pulls = fake.pulls();
    assert_eq!(pulls.len(), 1, "{pulls:?}");
    assert_eq!(pulls[0].base, STORE);
    assert!(pulls[0].head.starts_with(CHANGE_PREFIX), "{:?}", pulls[0]);
    assert!(
        fake.branch(&pulls[0].head).is_some(),
        "the change branch {} was pushed",
        pulls[0].head
    );
    assert!(fake.minted() >= 1, "the fake minted the push's token");

    // Remove.
    let removed = job_agent(&["--job", JOB, "--remove"]);
    assert_eq!(removed.status, Some(0), "{}", removed.stderr);
    assert!(!agent_path.exists(), "the rendered agent is gone");
    assert!(!record.exists(), "the job's binding is gone");

    // The daemon outlives the session MCP that started it, and the next one stops it.
    let daemon_record = root.join("build").join("session-mcp").join("runner.json");
    let daemon = recorded_pid(&daemon_record);
    drop(job);
    drop(session);
    let mut session = Mcp::start(
        "second session MCP",
        environment_of(
            Command::new("node").arg(&session_bundle).current_dir(&root),
            &home,
            &[],
        ),
        &base,
    );
    let (status, failed) = session.call("runner_status", &json!({}));
    assert!(!failed, "runner_status: {status}");
    assert_eq!(recorded_pid(&daemon_record), daemon, "the same daemon runs");
    assert!(exists(daemon), "the daemon survived the first session MCP");
    let (stopped, failed) = session.call("runner_stop", &json!({}));
    assert!(!failed, "runner_stop: {stopped}");
    assert!(!exists(daemon), "the daemon has gone");
    // So the watchdog finds no record, and signals no process for it.
    assert!(!daemon_record.exists(), "the stop removed the record");
    drop(session);
    drop(serve);
    drop(fake);
    assert_eq!(
        snapshot(&real_runner_dir),
        before,
        "the checkout's build/runner/ is untouched"
    );
}

/// `command` with the child environment of [`environment`].
fn environment_of<'c>(
    command: &'c mut Command,
    home: &Home,
    extra: &[(&str, &str)],
) -> &'c mut Command {
    environment(command, home, extra);
    command
}
