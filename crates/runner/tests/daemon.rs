//! The runner daemon against a seeded `FakePlane` in development mode: the handshake and the
//! facts it keeps, the binary's `run`, reconnecting after the plane restarts on the same address,
//! credential answers matched by `request_id`, and no credential token in the log, in a returned
//! value's or error's `Debug`, or in any file under the runner directory. A credential answer
//! that fails its receive check fails its request as malformed, and while no stream is open, as
//! against a plane that accepts connections but never answers, a credential request fails at
//! once and a hung call is retried after its timeout.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test; the backoff is tens of
//! milliseconds.

#![cfg(test)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mintswarm_domain::ids::{AttemptId, JobId, LeaseEpoch, RevId};
use mintswarm_domain::plane::{
    CredentialBinding, CredentialFence, CredentialRequest, CredentialTarget, Fence,
};
use mintswarm_proto::fakes::plane::{
    CredentialFault, DEV_RUNNER_ID, FakePlane, RunningFakePlane, SeededLease,
};
use mintswarm_proto::runner::v1::{MemoryStoreLocation, PlaneAttemptState, ProjectRepository};
use mintswarm_runner::daemon::session::{
    Backoff, CredentialError, Session, SessionConfig, SessionState, Status,
};
use mintswarm_runner::daemon::{self, Daemon};
use mintswarm_runner::runner_dir::{self, claim};
use tempfile::TempDir;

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

/// A joined runner directory whose `runner.yaml` names the plane at `url`.
fn runner_dir(url: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    claim(&dir).unwrap();
    std::fs::write(
        dir.join(runner_dir::RUNNER_YAML),
        format!("plane_address: '{url}'\n"),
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

/// Starts the daemon in `dir` with the fast backoff, logging to a fresh [`Log`].
fn start(dir: &Path) -> (Daemon, Log) {
    let log = Log::default();
    let daemon = daemon::start_with(dir, fast(), log.clone()).unwrap();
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
    let plane = seeded().start().await.unwrap();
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
    assert!(calls.authenticate >= 1, "{calls:?}");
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

/// A child process that is killed and reaped when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    let _running = Running(child);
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
    assert!(calls.authenticate >= 1, "{calls:?}");
}

#[tokio::test]
async fn the_daemon_reconnects_after_the_plane_restarts_on_the_same_address() {
    let (plane, _tmp, _dir, daemon, _log) = connected().await;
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
    assert!(calls.authenticate >= 1, "{calls:?}");
    let facts = session.facts().unwrap();
    assert_eq!(facts.repositories, repositories());
    assert_eq!(facts.memory_store, Some(memory_store()));
}

fn fence() -> CredentialFence {
    CredentialFence {
        job: JobId(JOB.to_owned()),
        fence: Fence {
            attempt: AttemptId(ATTEMPT.to_owned()),
            lease_epoch: LeaseEpoch(EPOCH),
        },
    }
}

fn push() -> CredentialRequest {
    CredentialRequest {
        target: CredentialTarget::MemoryStore,
        fence: Some(fence()),
        binding: CredentialBinding::Push {
            branch: "mintswarm-memory/1".to_owned(),
            commit: RevId("a".repeat(40)),
            expected_remote_head: Some(RevId("b".repeat(40))),
            changes_bundle_sha256: "3".repeat(64),
        },
    }
}

fn fetch() -> CredentialRequest {
    CredentialRequest {
        target: CredentialTarget::MemoryStore,
        fence: None,
        binding: CredentialBinding::Fetch,
    }
}

fn open_pull_request() -> CredentialRequest {
    CredentialRequest {
        target: CredentialTarget::MemoryStore,
        fence: None,
        binding: CredentialBinding::OpenPullRequest {
            head_branch: "mintswarm-memory/1".to_owned(),
            base_branch: "memory".to_owned(),
            head_commit: RevId("a".repeat(40)),
        },
    }
}

/// A push fenced by a lease the plane does not hold, which it denies.
fn stale_push() -> CredentialRequest {
    let mut request = push();
    if let Some(fence) = &mut request.fence {
        fence.fence.lease_epoch = LeaseEpoch(EPOCH + 1);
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
        let bytes = std::fs::read(&file).unwrap();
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
