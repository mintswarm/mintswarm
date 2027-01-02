//! The runner daemon against a seeded `FakePlane` in development mode: the handshake, its observer
//! `Hello` from the store's outbox position and the facts it keeps, the binary's `run`, reconnecting after the plane restarts on the same address,
//! credential answers matched by `request_id`, and no credential token in the log, in a returned
//! value's or error's `Debug`, or in any file under the runner directory. A credential answer
//! that fails its receive check fails its request as malformed, and while no stream is open, as
//! against a plane that accepts connections but never answers, a credential request fails at
//! once and a hung call is retried after its timeout.
//!
//! The daemon probes before it serves: a hanging machine probe is `unknown` in its `Hello` and the
//! daemon keeps heartbeating, and a session sends one `CapabilitiesUpdate` per change of its
//! capabilities, with their digest in every heartbeat.
//!
//! The job tools socket is served while the daemon runs, with mode 0600 in a 0700 `run/`; the
//! binary removes it and exits cleanly on SIGINT and SIGTERM; a stale socket does not stop the
//! next start, and a directory in its place does. `ProjectFacts` and `Status` are called over the
//! socket. Once the daemon has adopted an answer naming two code repositories and a definitions
//! location in a third repository, its store task publishes a store for each under `repos/`.
//!
//! After the plane restarts, the reconnect `Hello` lists both code stores, each with its remote
//! and work branch head, and not the location store; a `HelloAccepted` naming another work
//! branch than the `RegisterResponse` replaces it in the facts; and a reconnect `Hello` rejected
//! with `repository_mismatch` is followed by one listing no stores, which connects.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test; the backoff is tens of
//! milliseconds.

#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use mintswarm_proto::fakes::plane::{
    CredentialFault, DEV_RUNNER_ID, FakePlane, RunningFakePlane, SeededLease,
};
use mintswarm_proto::runner::local::v1::job_tools_service_client::JobToolsServiceClient;
use mintswarm_proto::runner::local::v1::{
    PlaneConnectionState, ProjectFactsRequest, ProjectRepository as LocalRepository, StatusRequest,
};
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::{
    self as wire, MemoryStoreLocation, PlaneAttemptState, ProjectRepository, credential_target,
    probe_result,
};
use mintswarm_runner::daemon::session::{
    Backoff, CredentialError, Session, SessionConfig, SessionState, Status,
};
use mintswarm_runner::daemon::{self, Daemon, DaemonError, SharedLog};
use mintswarm_runner::exec::store::{OutboxMode, Store, SystemClock};
use mintswarm_runner::probe::{self, Capabilities};
use mintswarm_runner::runner_dir::{self, claim};
use rustix::process::{Pid, Signal};
use tempfile::TempDir;
use tonic::transport::{Channel, Endpoint, Uri};

/// The binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(20);

/// The text every fake credential token starts with.
const TOKEN_TEXT: &str = "fake-credential-";

/// The seeded lease's job, attempt and epoch.
const JOB: &str = "job-1";
const ATTEMPT: &str = "attempt-1";
const EPOCH: u64 = 1;

fn repositories() -> Vec<ProjectRepository> {
    ["app", "docs"]
        .into_iter()
        .map(|key| ProjectRepository {
            repo_key: key.to_owned(),
            remote: format!("git@github.com:o/{key}.git"),
            work_branch: "main".to_owned(),
        })
        .collect()
}

fn memory_store() -> MemoryStoreLocation {
    MemoryStoreLocation {
        remote: "git@github.com:o/memory.git".to_owned(),
        branch: "memory".to_owned(),
    }
}

/// Every plane in these tests: a project, two repositories, a memory store, development mode.
fn seeded() -> FakePlane {
    FakePlane::new("acme", repositories())
        .memory_store(memory_store())
        .development()
}

/// A backoff of tens of milliseconds.
fn fast() -> Backoff {
    Backoff::new(Duration::from_millis(20), Duration::from_millis(100))
}

/// A joined runner directory whose `runner.yaml` names the plane at `url` and enables no harness,
/// so that no daemon of these tests runs a real CLI.
fn runner_dir(url: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    claim(&dir).unwrap();
    std::fs::write(
        dir.join(runner_dir::RUNNER_YAML),
        format!("plane_address: '{url}'\nharnesses: {{}}\n"),
    )
    .unwrap();
    (tmp, dir)
}

/// A log the test reads back.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// An environment whose `PATH` is `path` alone, so that the probes find no real CLI but what
/// `path` holds.
fn environment(path: &str) -> BTreeMap<OsString, OsString> {
    BTreeMap::from([(OsString::from("PATH"), OsString::from(path))])
}

/// A `PATH` that names no directory, on which every probe is `unknown` at once.
const NO_PATH: &str = "/nonexistent-mintswarm-probe-path";

/// Starts the daemon in `dir` with the fast backoff and no CLI on its `PATH`, logging to a fresh
/// [`Log`].
fn start(dir: &Path) -> (Daemon, Log) {
    start_on(dir, NO_PATH)
}

/// [`start`] with `path` as the probes' `PATH`.
fn start_on(dir: &Path, path: &str) -> (Daemon, Log) {
    let log = Log::default();
    let daemon = daemon::start_with(dir, fast(), environment(path), log.clone()).unwrap();
    (daemon, log)
}

/// Waits, at most [`BOUND`], until the daemon's status satisfies `ready`.
async fn wait_for(daemon: &Daemon, what: &str, ready: impl FnMut(&Status) -> bool) {
    let mut status = daemon.session().watch();
    tokio::time::timeout(BOUND, status.wait_for(ready))
        .await
        .unwrap_or_else(|_| panic!("the daemon did not reach {what} within the bound"))
        .unwrap();
}

/// A started seeded plane, a runner directory naming it and a connected daemon there.
async fn connected() -> (RunningFakePlane, TempDir, PathBuf, Daemon, Log) {
    connected_to(seeded().start().await.unwrap()).await
}

/// `plane`, a runner directory naming it and a connected daemon there.
async fn connected_to(
    plane: RunningFakePlane,
) -> (RunningFakePlane, TempDir, PathBuf, Daemon, Log) {
    let (tmp, dir) = runner_dir(plane.url());
    let (daemon, log) = start(&dir);
    tokio::time::timeout(BOUND, daemon.session().wait_connected())
        .await
        .expect("the daemon connects within the bound")
        .expect("the session connects");
    (plane, tmp, dir, daemon, log)
}

#[tokio::test]
async fn run_connects_and_holds_the_facts_hello_accepted_carries() {
    let (plane, _tmp, dir, daemon, log) = connected().await;

    let calls = plane.dev_calls();
    assert_eq!(calls.register, 1);
    assert_eq!(calls.authenticate, 0, "{calls:?}");
    let session = daemon.session();
    assert_eq!(session.connections(), 1);
    assert_eq!(session.state(), SessionState::Connected);
    let facts = session.facts().unwrap();
    assert!(
        facts.session_id.as_deref().is_some_and(|id| !id.is_empty()),
        "{facts:?}"
    );
    assert_eq!(facts.repositories, repositories());
    assert_eq!(facts.memory_store, Some(memory_store()));
    assert!(dir.join("run").is_dir());
    let text = log.text();
    assert!(
        text.contains(&format!("mintswarm-runner: running in {}", dir.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("connected to {}", plane.url())),
        "{text}"
    );
}

#[tokio::test]
async fn the_adopted_answer_gives_a_store_per_code_repository_and_location_repository() {
    let plane = seeded()
        .definitions(wire::ProjectLocation {
            remote: "git@github.com:o/defs.git".to_owned(),
            git_ref: "main".to_owned(),
            path: ".mintswarm".to_owned(),
        })
        .start()
        .await
        .unwrap();
    let (_plane, _tmp, dir, daemon, _log) = connected_to(plane).await;
    let mut stores = daemon.repo_stores();
    tokio::time::timeout(BOUND, stores.wait_for(Option::is_some))
        .await
        .expect("the store task publishes within the bound")
        .unwrap();
    let mut names: Vec<String> = std::fs::read_dir(dir.join("repos"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["app.git", "docs.git", "o--defs.git"]);
}

/// A child process that is killed and reaped when dropped, unless it was taken.
struct Running(Option<Child>);

impl Running {
    /// The child, which is then no longer killed on drop.
    fn take(&mut self) -> Child {
        self.0.take().expect("the child is still held")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn the_daemon_sends_an_observer_hello_from_its_store() {
    let (plane, _tmp, dir, daemon, _log) = connected().await;

    let hello = plane.last_hello(DEV_RUNNER_ID).unwrap();
    assert_eq!(hello.mode, wire::RunnerMode::Observer as i32);
    assert_eq!((hello.first_unacked_seq, hello.last_seq), (1, 0));

    // The session's tasks hold the store until they are dropped, just after the daemon.
    drop(daemon);
    let reopened = tokio::time::timeout(BOUND, async {
        loop {
            match Store::open(&dir, SystemClock, OutboxMode::Suppressed) {
                Ok(store) => break store,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .expect("the store is free within the bound");
    assert_eq!(
        hello.outbox_epoch,
        reopened.link_position().unwrap().outbox_epoch
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_binary_run_connects_to_the_plane_in_runner_yaml() {
    let plane = seeded().start().await.unwrap();
    let (_tmp, dir) = runner_dir(plane.url());
    let mut child = Command::new(BIN)
        .arg("run")
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let _running = Running(Some(child));
    let expected = format!("mintswarm-runner: connected to {}", plane.url());
    let found = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + BOUND;
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { return false };
            if line == expected {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
        }
        false
    });
    let found = tokio::time::timeout(BOUND, found)
        .await
        .expect("run connects within the bound")
        .unwrap();
    assert!(found, "run did not report its connection");
    let calls = plane.dev_calls();
    assert_eq!(calls.register, 1);
    assert_eq!(calls.authenticate, 0, "{calls:?}");
}

/// A destination that records each write by itself.
#[derive(Clone, Default)]
struct Writes(Arc<Mutex<Vec<String>>>);

impl Write for Writes {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap()
            .push(String::from_utf8(buf.to_vec()).unwrap());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_line_of_the_shared_log_is_one_write() {
    let writes = Writes::default();
    let mut log = SharedLog::new(writes.clone());
    writeln!(
        log,
        "mintswarm-runner: running in {}",
        Path::new("/runner").display()
    )
    .unwrap();
    assert_eq!(
        *writes.0.lock().unwrap(),
        ["mintswarm-runner: running in /runner\n"]
    );
}

/// The real `git` on this process's `PATH`.
fn real_git() -> PathBuf {
    let path = std::env::var_os("PATH").expect("a PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git is on the PATH")
}

#[tokio::test]
async fn the_binary_run_writes_a_warning_to_its_log_and_its_ready_line_whole() {
    let plane = seeded().start().await.unwrap();
    let (tmp, dir) = runner_dir(plane.url());
    let bin = tmp.path().join("bin");
    // A `git` that gives no version, so the probe leaves the version unknown.
    std::fs::create_dir(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(
        &git,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && exit 1\nexec '{}' \"$@\"\n",
            real_git().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(BIN)
        .arg("run")
        .current_dir(&dir)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let _running = Running(Some(child));
    let ready = format!("mintswarm-runner: running in {}", dir.display());
    let lines = tokio::task::spawn_blocking(move || {
        let mut lines = Vec::new();
        for line in BufReader::new(stderr).lines() {
            let line = line.unwrap();
            let last = line == ready;
            lines.push(line);
            if last {
                return lines;
            }
        }
        panic!("run did not write its ready line: {lines:?}");
    });
    let lines = tokio::time::timeout(BOUND, lines)
        .await
        .expect("run writes its ready line within the bound")
        .unwrap();
    let warnings: Vec<serde_json::Value> = lines
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert_eq!(warnings.len(), 1, "{lines:?}");
    assert_eq!(warnings[0]["level"], "WARN", "{lines:?}");
    assert_eq!(
        warnings[0]["target"], "mintswarm_runner::memory::store",
        "{lines:?}"
    );
    assert!(warnings[0]["at"].is_string(), "{lines:?}");
}

#[tokio::test]
async fn the_daemon_reconnects_after_the_plane_restarts_on_the_same_address() {
    // A child another test is spawning may hold a copy of the stopped plane's listening socket.
    // `start_at` binds the address all the same, if both planes are started with it.
    let first = seeded().start_at(([127, 0, 0, 1], 0).into()).await.unwrap();
    let (plane, _tmp, _dir, daemon, _log) = connected_to(first).await;
    let url = plane.url().to_owned();
    let addr = url.strip_prefix("http://").unwrap().parse().unwrap();

    plane.stop().await;
    wait_for(&daemon, "a lost connection", |status| {
        status.state != SessionState::Connected
    })
    .await;

    let restarted = seeded().start_at(addr).await.unwrap();
    assert_eq!(restarted.url(), url);
    wait_for(&daemon, "a second connection", |status| {
        status.state == SessionState::Connected && status.connections >= 2
    })
    .await;

    let session = daemon.session();
    assert_eq!(session.connections(), 2);
    let calls = restarted.dev_calls();
    assert_eq!(calls.register, 0, "Register is sent once per process");
    assert_eq!(calls.authenticate, 0, "{calls:?}");
    let facts = session.facts().unwrap();
    assert_eq!(facts.repositories, repositories());
    assert_eq!(facts.memory_store, Some(memory_store()));
}

/// The store `key` under the runner directory `dir`.
fn code_store(dir: &Path, key: &str) -> PathBuf {
    dir.join("repos").join(format!("{key}.git"))
}

/// The real git on the store at `store`, with `args`, giving its trimmed standard output.
fn store_git(store: &Path, args: &[&str]) -> String {
    let output = Command::new(real_git())
        .arg("--git-dir")
        .arg(store)
        .args(args)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Waits, at most [`BOUND`], until the daemon's store task publishes its first set.
async fn wait_for_stores(daemon: &Daemon) {
    let mut stores = daemon.repo_stores();
    tokio::time::timeout(BOUND, stores.wait_for(Option::is_some))
        .await
        .expect("the store task publishes within the bound")
        .unwrap();
}

/// Stops `plane`, waits until the daemon has lost it, starts `next` on the same address and
/// waits for the daemon's second connection.
async fn restart(plane: RunningFakePlane, daemon: &Daemon, next: FakePlane) -> RunningFakePlane {
    let url = plane.url().to_owned();
    let addr = url.strip_prefix("http://").unwrap().parse().unwrap();
    plane.stop().await;
    wait_for(daemon, "a lost connection", |status| {
        status.state != SessionState::Connected
    })
    .await;
    let restarted = next.start_at(addr).await.unwrap();
    assert_eq!(restarted.url(), url);
    wait_for(daemon, "a second connection", |status| {
        status.state == SessionState::Connected && status.connections >= 2
    })
    .await;
    restarted
}

/// A plane of [`seeded`]'s project naming only `repositories`.
fn seeded_with(repositories: Vec<ProjectRepository>) -> FakePlane {
    FakePlane::new("acme", repositories)
        .memory_store(memory_store())
        .development()
}

#[tokio::test]
async fn a_reconnect_hello_lists_both_code_stores_with_their_remote_and_head_and_not_the_location_store()
 {
    let definitions = wire::ProjectLocation {
        remote: "git@github.com:o/defs.git".to_owned(),
        git_ref: "main".to_owned(),
        path: ".mintswarm".to_owned(),
    };
    let first = seeded()
        .definitions(definitions.clone())
        .start_at(([127, 0, 0, 1], 0).into())
        .await
        .unwrap();
    let (plane, _tmp, dir, daemon, _log) = connected_to(first).await;
    wait_for_stores(&daemon).await;
    let app = code_store(&dir, "app");
    let tree = store_git(&app, &["mktree"]);
    let head = store_git(&app, &["commit-tree", &tree, "-m", "planted"]);
    store_git(&app, &["update-ref", "refs/heads/main", &head]);

    let restarted = restart(plane, &daemon, seeded().definitions(definitions)).await;
    let hello = restarted.last_hello(DEV_RUNNER_ID).unwrap();
    let listed: Vec<(&str, &str, &str)> = hello
        .repositories
        .iter()
        .map(|listed| {
            (
                listed.repo_key.as_str(),
                listed.remote.as_str(),
                listed.work_branch_head.as_str(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("app", "git@github.com:o/app.git", head.as_str()),
            ("docs", "git@github.com:o/docs.git", ""),
        ]
    );
    assert!(code_store(&dir, "o--defs").is_dir());
    assert_eq!(daemon.session().state(), SessionState::Connected);
}

#[tokio::test]
async fn hello_accepted_with_another_work_branch_replaces_the_registers_one_in_the_facts() {
    let first = seeded().start_at(([127, 0, 0, 1], 0).into()).await.unwrap();
    let (plane, _tmp, _dir, daemon, _log) = connected_to(first).await;
    assert_eq!(plane.dev_calls().register, 1);
    let named = |facts: &[ProjectRepository]| {
        facts
            .iter()
            .map(|repository| repository.work_branch.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        named(&daemon.session().facts().unwrap().repositories),
        ["main", "main"]
    );

    let trunk: Vec<ProjectRepository> = repositories()
        .into_iter()
        .map(|repository| ProjectRepository {
            work_branch: "trunk".to_owned(),
            ..repository
        })
        .collect();
    let restarted = restart(plane, &daemon, seeded_with(trunk.clone())).await;
    let facts = daemon.session().facts().unwrap();
    assert_eq!(facts.repositories, trunk);
    assert_eq!(named(&facts.repositories), ["trunk", "trunk"]);
    assert_eq!(restarted.dev_calls().register, 0);
}

#[tokio::test]
async fn a_repository_mismatch_on_reconnect_is_followed_by_a_hello_listing_none_that_connects() {
    let first = seeded().start_at(([127, 0, 0, 1], 0).into()).await.unwrap();
    let (plane, _tmp, dir, daemon, log) = connected_to(first).await;
    wait_for_stores(&daemon).await;

    let app_alone: Vec<ProjectRepository> = repositories()
        .into_iter()
        .filter(|repository| repository.repo_key == "app")
        .collect();
    let restarted = restart(plane, &daemon, seeded_with(app_alone)).await;
    assert_eq!(daemon.session().state(), SessionState::Connected);
    let hello = restarted.last_hello(DEV_RUNNER_ID).unwrap();
    assert!(hello.repositories.is_empty(), "{:?}", hello.repositories);
    assert!(
        log.text().contains("REPOSITORY_MISMATCH"),
        "the reconnect Hello listing docs was rejected: {}",
        log.text()
    );

    // The adopted answer makes the store task clear the record of the store of `docs`.
    let docs = code_store(&dir, "docs");
    tokio::time::timeout(BOUND, async {
        loop {
            let held = Command::new(real_git())
                .arg("--git-dir")
                .arg(&docs)
                .args(["config", "--local", "--get", "mintswarm.remote"])
                .output()
                .unwrap();
            if held.status.code() == Some(1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the store task clears the record within the bound");
}

fn fence() -> wire::CredentialFence {
    wire::CredentialFence {
        job_id: JOB.to_owned(),
        attempt_id: ATTEMPT.to_owned(),
        lease_epoch: EPOCH,
    }
}

/// A request on the memory store for `binding`, under `fence` when given.
fn memory_store_request(
    fence: Option<wire::CredentialFence>,
    binding: Binding,
) -> wire::CredentialRequest {
    wire::CredentialRequest {
        request_id: String::new(),
        target: Some(wire::CredentialTarget {
            place: Some(credential_target::Place::MemoryStore(
                wire::MemoryStoreTarget {},
            )),
        }),
        fence,
        binding: Some(binding),
    }
}

fn push() -> wire::CredentialRequest {
    memory_store_request(
        Some(fence()),
        Binding::Push(wire::PushBinding {
            branch: "mintswarm-memory/1".to_owned(),
            commit: "a".repeat(40),
            expected_remote_head: Some("b".repeat(40)),
            changes_bundle_sha256: "3".repeat(64),
            memory_change: None,
        }),
    )
}

fn fetch() -> wire::CredentialRequest {
    memory_store_request(None, Binding::Fetch(wire::FetchBinding {}))
}

fn open_pull_request() -> wire::CredentialRequest {
    memory_store_request(
        None,
        Binding::OpenPullRequest(wire::OpenPullRequestBinding {
            head_branch: "mintswarm-memory/1".to_owned(),
            base_branch: "memory".to_owned(),
            head_commit: "a".repeat(40),
        }),
    )
}

/// A push fenced by a lease the plane does not hold, which it denies.
fn stale_push() -> wire::CredentialRequest {
    let mut request = push();
    if let Some(fence) = &mut request.fence {
        fence.lease_epoch = EPOCH + 1;
    }
    request
}

/// The `Debug` text of every answer the correlation scenario gets.
struct Answers {
    debug: Vec<String>,
}

/// Seeds a lease for the development runner, holds a fenced push on the memory store while an
/// unfenced fetch and an open pull request are answered, then grants the push. Checks each
/// answer's permissions and returns the `Debug` of every answer, a denied stale push included.
async fn credential_scenario(plane: &RunningFakePlane, daemon: &Daemon) -> Answers {
    plane.seed_lease(SeededLease {
        runner_id: DEV_RUNNER_ID.to_owned(),
        job_id: JOB.to_owned(),
        attempt_id: ATTEMPT.to_owned(),
        lease_epoch: EPOCH,
        state: PlaneAttemptState::Started,
        expires_at: None,
        outbox_epoch: None,
    });
    let session = daemon.session();
    let held = push();
    let push = session.credential(&held);
    tokio::pin!(push);
    let (fetch, open) = tokio::time::timeout(BOUND, async {
        tokio::select! {
            biased;
            answer = &mut push => panic!("the push was answered before its grant: {answer:?}"),
            answers = async {
                tokio::join!(
                    session.credential(&fetch()),
                    session.credential(&open_pull_request()),
                )
            } => answers,
        }
    })
    .await
    .expect("the fetch and the open pull request are answered within the bound");
    let fetch = fetch.unwrap();
    let open = open.unwrap();
    assert_eq!(fetch.permissions, ["contents: read"]);
    assert_eq!(open.permissions, ["pull_requests: write"]);

    plane.grant_push_credential(ATTEMPT, Duration::from_secs(600));
    let push = tokio::time::timeout(BOUND, push)
        .await
        .expect("the push is answered once granted")
        .unwrap();
    assert_eq!(push.permissions, ["contents: write"]);

    let stale = tokio::time::timeout(BOUND, session.credential(&stale_push()))
        .await
        .expect("the stale push is answered within the bound");
    assert!(stale.is_err(), "{stale:?}");

    Answers {
        debug: vec![
            format!("{fetch:?}"),
            format!("{open:?}"),
            format!("{push:?}"),
            format!("{stale:?}"),
            format!("{:?}", stale.as_ref().unwrap_err()),
            format!("{:?}", daemon.session().facts()),
        ],
    }
}

#[tokio::test]
async fn each_credential_request_gets_the_answer_with_its_request_id() {
    let (plane, _tmp, _dir, daemon, _log) = connected().await;
    credential_scenario(&plane, &daemon).await;
}

/// Every regular file under `dir`, at any depth.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files
}

#[tokio::test]
async fn no_credential_token_reaches_the_log_a_debug_or_a_file() {
    let (plane, _tmp, dir, daemon, log) = connected().await;
    // The store task writes the stores' records; let it settle before the files are read.
    wait_for_stores(&daemon).await;
    let answers = credential_scenario(&plane, &daemon).await;

    let text = log.text();
    assert!(text.contains("credential request"), "{text}");
    assert!(!text.contains(TOKEN_TEXT), "{text}");
    for debug in &answers.debug {
        assert!(!debug.contains(TOKEN_TEXT), "{debug}");
    }
    let files = files_under(&dir);
    assert!(
        files.iter().any(|file| file.ends_with("runner.sqlite")),
        "{files:?}"
    );
    for file in files {
        // A git lock file may be gone by now.
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("{}: {error}", file.display()),
        };
        let found = bytes
            .windows(TOKEN_TEXT.len())
            .any(|window| window == TOKEN_TEXT.as_bytes());
        assert!(!found, "{}", file.display());
    }
}

#[tokio::test]
async fn a_credential_answer_failing_its_receive_check_fails_its_request_as_malformed() {
    let (plane, _tmp, _dir, daemon, log) = connected().await;
    let session = daemon.session();

    for (fault, field) in [
        (CredentialFault::EmptyToken, "token"),
        (CredentialFault::NoExpiry, "expires_at"),
    ] {
        plane.fault_credentials(Some(fault));
        let answer = tokio::time::timeout(BOUND, session.credential(&fetch()))
            .await
            .expect("the malformed answer fails the request within the bound");
        match &answer {
            Err(CredentialError::Malformed(error)) => {
                assert!(
                    error.field.contains(&format!("credential.{field}")),
                    "{fault:?}: {error:?}"
                );
            }
            other => panic!("{fault:?}: {other:?}"),
        }
        assert!(!format!("{answer:?}").contains(TOKEN_TEXT), "{answer:?}");
    }

    // the stream stays up and answers the next request
    plane.fault_credentials(None);
    let answer = tokio::time::timeout(BOUND, session.credential(&fetch()))
        .await
        .expect("the request is answered within the bound")
        .unwrap();
    assert_eq!(answer.permissions, ["contents: read"]);
    assert_eq!(session.connections(), 1);
    let text = log.text();
    assert!(text.contains("malformed"), "{text}");
    assert!(!text.contains(TOKEN_TEXT), "{text}");
}

/// A plane that accepts connections and never answers on them; returns its URL.
async fn hung_plane() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    url
}

/// A session config for `url` with the fast backoff and `call_timeout`.
fn session_config(url: String, call_timeout: Duration) -> SessionConfig {
    let mut config = SessionConfig::new(url);
    config.backoff = fast();
    config.call_timeout = call_timeout;
    config
}

#[tokio::test]
async fn a_credential_request_while_no_stream_is_open_fails_at_once() {
    let url = hung_plane().await;
    let log = Log::default();
    let session = Session::spawn(session_config(url, Duration::from_secs(3600)), log.clone());
    let deadline = Instant::now() + BOUND;
    while !log.text().contains("connecting to") {
        assert!(Instant::now() < deadline, "the session did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let answer = tokio::time::timeout(Duration::from_secs(2), session.credential(&fetch()))
        .await
        .expect("the request fails at once, not after the call timeout");
    assert!(
        matches!(answer, Err(CredentialError::Disconnected)),
        "{answer:?}"
    );
    assert_eq!(session.state(), SessionState::Connecting);
}

#[tokio::test]
async fn a_hung_call_runs_out_its_timeout_and_is_retried() {
    let url = hung_plane().await;
    let log = Log::default();
    let session = Session::spawn(session_config(url, Duration::from_millis(100)), log.clone());
    let deadline = Instant::now() + BOUND;
    while log.text().matches("Register timed out").count() < 2 {
        assert!(
            Instant::now() < deadline,
            "Register was not retried: {}",
            log.text()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(session.state(), SessionState::Connecting);
    assert_eq!(session.connections(), 0);
}

/// A job tools client connected over the Unix socket at `path`.
async fn tools_client(path: &Path) -> JobToolsServiceClient<Channel> {
    let path = path.to_owned();
    let channel = Endpoint::from_static("http://tools.sock")
        .connect_with_connector(tower::service_fn(move |_: Uri| {
            let path = path.clone();
            async move {
                tokio::net::UnixStream::connect(path)
                    .await
                    .map(TokioIo::new)
            }
        }))
        .await
        .expect("the job tools socket accepts a connection");
    JobToolsServiceClient::new(channel)
}

/// The mode bits of `path`, not following a symbolic link.
fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

/// Whether a socket is at `path`.
fn is_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
}

#[tokio::test]
async fn the_tools_socket_is_0600_in_a_0700_run_dir_while_the_daemon_runs() {
    let (_plane, _tmp, dir, daemon, _log) = connected().await;
    let socket = dir.join(runner_dir::TOOLS_SOCKET);
    assert_eq!(daemon.socket(), socket);

    assert!(is_socket(&socket));
    assert_eq!(mode_of(&socket), 0o600);
    assert_eq!(mode_of(&dir.join(runner_dir::RUN_DIR)), 0o700);
    let mut client = tools_client(&socket).await;
    let status = tokio::time::timeout(BOUND, client.status(StatusRequest {}))
        .await
        .expect("Status answers within the bound")
        .unwrap();
    assert_eq!(
        status.into_inner().runner_version,
        env!("CARGO_PKG_VERSION")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_binary_removes_the_socket_on_sigint_and_sigterm_and_exits_cleanly() {
    let plane = seeded().start().await.unwrap();
    for signal in [Signal::INT, Signal::TERM] {
        let (_tmp, dir) = runner_dir(plane.url());
        let socket = dir.join(runner_dir::TOOLS_SOCKET);
        let mut child = Command::new(BIN)
            .arg("run")
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let mut running = Running(Some(child));
        let ready = format!("mintswarm-runner: running in {}", dir.display());
        // The reader is kept until the child has exited, so its writes never fail.
        let reader = tokio::task::spawn_blocking(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return (reader, false),
                    Ok(_) if line.trim_end() == ready => return (reader, true),
                    Ok(_) => {}
                }
            }
        });
        let (reader, found) = tokio::time::timeout(BOUND, reader)
            .await
            .expect("run writes its ready line within the bound")
            .unwrap();
        assert!(found, "{signal:?}: run did not write its ready line");
        assert!(is_socket(&socket), "{signal:?}");
        assert_eq!(mode_of(&socket), 0o600, "{signal:?}");

        let mut child = running.take();
        rustix::process::kill_process(Pid::from_child(&child), signal).unwrap();
        let waited = tokio::task::spawn_blocking(move || {
            let status = child.wait();
            (child, status)
        });
        let (child, status) = tokio::time::timeout(BOUND, waited)
            .await
            .expect("run exits within the bound")
            .unwrap();
        drop(Running(Some(child)));
        drop(reader);
        let status = status.unwrap();
        assert!(status.success(), "{signal:?}: {status:?}");
        assert!(!socket.exists() && !is_socket(&socket), "{signal:?}");
    }
}

#[tokio::test]
async fn a_stale_socket_from_a_killed_daemon_does_not_stop_the_next_start() {
    let plane = seeded().start().await.unwrap();
    let (_tmp, dir) = runner_dir(plane.url());
    let run = dir.join(runner_dir::RUN_DIR);
    std::fs::DirBuilder::new().mode(0o700).create(&run).unwrap();
    let socket = dir.join(runner_dir::TOOLS_SOCKET);
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(is_socket(&socket));

    let (_daemon, _log) = start(&dir);
    assert_eq!(mode_of(&socket), 0o600);
    let mut client = tools_client(&socket).await;
    tokio::time::timeout(BOUND, client.status(StatusRequest {}))
        .await
        .expect("Status answers within the bound")
        .unwrap();
}

#[tokio::test]
async fn a_registered_directory_without_its_key_refuses_to_start() {
    let plane = seeded().start().await.unwrap();
    let (_tmp, dir) = runner_dir(plane.url());
    std::fs::write(
        dir.join(runner_dir::RUNNER_YAML),
        format!(
            "plane_address: '{}'\nharnesses: {{}}\nrunner_id: runner-1\naudience: acme\n",
            plane.url()
        ),
    )
    .unwrap();

    let log = Log::default();
    let error = daemon::start_with(&dir, fast(), environment(NO_PATH), log.clone()).unwrap_err();
    assert!(matches!(error, DaemonError::Identity(_)), "{error:?}");
    assert!(!log.text().contains("running in"), "{}", log.text());
    assert!(!dir.join(runner_dir::TOOLS_SOCKET).exists());
    assert_eq!(plane.dev_calls().register, 0);
}

#[tokio::test]
async fn a_directory_at_the_socket_path_stops_the_start_and_is_left_in_place() {
    let plane = seeded().start().await.unwrap();
    let (_tmp, dir) = runner_dir(plane.url());
    let socket = dir.join(runner_dir::TOOLS_SOCKET);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&socket)
        .unwrap();

    let log = Log::default();
    let error = daemon::start_with(&dir, fast(), environment(NO_PATH), log.clone()).unwrap_err();
    assert!(matches!(error, DaemonError::Socket(_)), "{error:?}");
    assert!(socket.is_dir());
    assert!(!log.text().contains("running in"), "{}", log.text());
}

#[tokio::test]
async fn project_facts_is_unavailable_before_hello_accepted_and_lists_the_repositories_after() {
    let url = hung_plane().await;
    let (_hung_tmp, hung_dir) = runner_dir(&url);
    let (_hung, _hung_log) = start(&hung_dir);
    let mut client = tools_client(&hung_dir.join(runner_dir::TOOLS_SOCKET)).await;
    let error = tokio::time::timeout(BOUND, client.project_facts(ProjectFactsRequest {}))
        .await
        .expect("ProjectFacts answers within the bound")
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::Unavailable);

    let (_plane, _tmp, dir, _daemon, _log) = connected().await;
    let mut client = tools_client(&dir.join(runner_dir::TOOLS_SOCKET)).await;
    let facts = tokio::time::timeout(BOUND, client.project_facts(ProjectFactsRequest {}))
        .await
        .expect("ProjectFacts answers within the bound")
        .unwrap()
        .into_inner();
    let expected: Vec<LocalRepository> = ["app", "docs"]
        .into_iter()
        .map(|key| LocalRepository {
            repo_key: key.to_owned(),
            owner_name: format!("o/{key}"),
            work_branch: "main".to_owned(),
        })
        .collect();
    assert_eq!(facts.repositories, expected);
}

#[tokio::test]
async fn status_answers_the_runner_version_and_the_plane_connection() {
    let url = hung_plane().await;
    let (_hung_tmp, hung_dir) = runner_dir(&url);
    let (_hung, _hung_log) = start(&hung_dir);
    let mut client = tools_client(&hung_dir.join(runner_dir::TOOLS_SOCKET)).await;
    let status = tokio::time::timeout(BOUND, client.status(StatusRequest {}))
        .await
        .expect("Status answers within the bound")
        .unwrap()
        .into_inner();
    assert_eq!(status.runner_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        status.plane_connection(),
        PlaneConnectionState::Disconnected
    );

    let (_plane, _tmp, dir, _daemon, _log) = connected().await;
    let mut client = tools_client(&dir.join(runner_dir::TOOLS_SOCKET)).await;
    let status = tokio::time::timeout(BOUND, client.status(StatusRequest {}))
        .await
        .expect("Status answers within the bound")
        .unwrap()
        .into_inner();
    assert_eq!(status.runner_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.plane_connection(), PlaneConnectionState::Connected);
}

#[tokio::test]
async fn a_hanging_machine_probe_leaves_the_daemon_running() {
    let plane = seeded().heartbeat_seconds(1).start().await.unwrap();
    let (_tmp, dir) = runner_dir(plane.url());
    let probes = dir.join(runner_dir::PROBES_DIR);
    std::fs::create_dir(&probes).unwrap();
    std::fs::write(
        probes.join("hang.yaml"),
        "id: hang\nkind: tool\ndetect:\n  - command: sleep 30\n    version_regex: '(\\d+)'\ntimeout: 0.5\n",
    )
    .unwrap();
    let started = Instant::now();
    let (daemon, _log) = start_on(&dir, "/bin:/usr/bin");
    assert!(started.elapsed() < BOUND, "{:?}", started.elapsed());
    tokio::time::timeout(BOUND, daemon.session().wait_connected())
        .await
        .expect("the daemon connects within the bound")
        .expect("the session connects");

    let hello = plane.last_hello(DEV_RUNNER_ID).expect("a Hello");
    let hang = hello
        .capabilities
        .iter()
        .find(|result| result.id == "tool.hang")
        .expect("tool.hang in the Hello");
    assert_eq!(hang.source, "machine");
    assert!(
        matches!(hang.result, Some(probe_result::Result::Unknown(_))),
        "{hang:?}"
    );
    assert!(
        hello
            .capabilities
            .iter()
            .any(|result| result.id == "tool.git"),
        "the built-ins report beside it"
    );
    let deadline = Instant::now() + BOUND;
    loop {
        if let Some((count, heartbeat)) = plane.last_heartbeat(DEV_RUNNER_ID)
            && count >= 2
        {
            assert_eq!(
                heartbeat.capabilities_digest,
                probe::digest(&hello.capabilities)
            );
            break;
        }
        assert!(Instant::now() < deadline, "the daemon stopped heartbeating");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Capabilities holding the one result `tool.git` of `version`.
fn git_capabilities(version: &str) -> Capabilities {
    Capabilities {
        results: vec![wire::ProbeResult {
            id: "tool.git".to_owned(),
            source: "builtin".to_owned(),
            observed_at: Some(mintswarm_proto::prost_types::Timestamp {
                seconds: 1_795_564_800,
                nanos: 0,
            }),
            result: Some(probe_result::Result::Known(probe_result::Known {
                version: Some(version.to_owned()),
                facts: BTreeMap::new(),
            })),
        }],
        harnesses: Vec::new(),
    }
}

#[tokio::test]
async fn a_changed_capability_is_sent_once_as_a_capabilities_update() {
    let plane = seeded().heartbeat_seconds(1).start().await.unwrap();
    let (publish, published) = tokio::sync::watch::channel(git_capabilities("2.47.1"));
    let mut config = session_config(plane.url().to_owned(), Duration::from_secs(5));
    config.capabilities = published;
    let session = Session::spawn(config, Log::default());
    tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session connects within the bound")
        .expect("the session connects");
    let hello = plane.last_hello(DEV_RUNNER_ID).expect("a Hello");
    assert_eq!(hello.capabilities, git_capabilities("2.47.1").results);
    assert!(plane.capabilities_updates(DEV_RUNNER_ID).is_empty());

    publish.send_replace(git_capabilities("2.48.0"));
    let deadline = Instant::now() + BOUND;
    while plane.capabilities_updates(DEV_RUNNER_ID).is_empty() {
        assert!(Instant::now() < deadline, "no CapabilitiesUpdate was sent");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let digest = probe::digest(&git_capabilities("2.48.0").results);
    let deadline = Instant::now() + BOUND;
    loop {
        if let Some((_, heartbeat)) = plane.last_heartbeat(DEV_RUNNER_ID)
            && heartbeat.capabilities_digest == digest
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no heartbeat carried the new digest"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let updates = plane.capabilities_updates(DEV_RUNNER_ID);
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].capabilities, git_capabilities("2.48.0").results);

    // A closed sender is no further change: the session goes on heartbeating.
    drop(publish);
    let count = plane
        .last_heartbeat(DEV_RUNNER_ID)
        .map_or(0, |(count, _)| count);
    let deadline = Instant::now() + BOUND;
    while plane
        .last_heartbeat(DEV_RUNNER_ID)
        .map_or(0, |(count, _)| count)
        <= count
    {
        assert!(
            Instant::now() < deadline,
            "the session stopped heartbeating"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(plane.capabilities_updates(DEV_RUNNER_ID).len(), 1);
}
