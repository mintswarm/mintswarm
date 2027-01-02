//! The daemon's session as the runner's link, against a seeded `FakePlane` in development mode:
//! `hello` from the runner store's outbox position, a second `hello` replacing the stream without
//! a supersede, the supervisor adopting a caller's stream and reopening after a failed or dropped
//! one, every `Hello` field reaching the plane, claims, directives handed over once, and the push
//! guard on a paused tokio clock.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test; the backoff is milliseconds.

#![cfg(test)]

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_proto::fakes::plane::{DEV_RUNNER_ID, FakePlane, RunningFakePlane, SeededLease};
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::{
    self as wire, MemoryStoreLocation, PlaneAttemptState, ProjectRepository, credential_target,
    directive,
};
use mintswarm_runner::daemon::session::link::Phase;
use mintswarm_runner::daemon::session::{
    Backoff, CredentialError, LinkError, Session, SessionConfig, SessionState,
};
use mintswarm_runner::exec::store::{OutboxMode, Store, SystemClock};
use mintswarm_runner::probe;
use tempfile::TempDir;

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(20);

/// The seeded lease's job, attempt and epoch.
const JOB: &str = "job-1";
const ATTEMPT: &str = "attempt-1";
const EPOCH: u64 = 1;

/// An hour: the call timeout, keep-alive and plane heartbeat of the paused-clock tests, so that
/// no timer of theirs fires while the clock is advanced.
const HOUR: Duration = Duration::from_secs(3600);

fn repositories() -> Vec<ProjectRepository> {
    vec![ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }]
}

/// Every plane in these tests: a project, one repository, a memory store, development mode.
fn seeded() -> FakePlane {
    FakePlane::new("acme", repositories())
        .memory_store(MemoryStoreLocation {
            remote: "git@github.com:o/memory.git".to_owned(),
            branch: "memory".to_owned(),
        })
        .development()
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

/// A runner store in a fresh directory under `tmp`.
fn store(tmp: &Path) -> Arc<Mutex<Store>> {
    let store = Store::open(&tmp.join("runner"), SystemClock, OutboxMode::Suppressed).unwrap();
    Arc::new(Mutex::new(store))
}

/// A config for `plane` with a backoff of milliseconds.
fn config(plane: &RunningFakePlane) -> SessionConfig {
    let mut config = SessionConfig::new(plane.url());
    config.backoff = Backoff::new(Duration::from_millis(10), Duration::from_millis(50));
    config
}

/// Starts a session with `config` and waits until it connects.
async fn connected(config: SessionConfig) -> (Session, Log) {
    let log = Log::default();
    let session = Session::spawn(config, log.clone());
    tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session connects within the bound")
        .expect("the session connects");
    (session, log)
}

/// Waits, at most [`BOUND`], until the session has served more than `count` streams and is
/// connected.
async fn wait_for_connections(session: &Session, count: u64) {
    let mut status = session.watch();
    tokio::time::timeout(
        BOUND,
        status.wait_for(|status| {
            status.connections > count && status.state == SessionState::Connected
        }),
    )
    .await
    .expect("the session connects again within the bound")
    .unwrap();
}

/// A `Hello` a caller sends: the build's version, in `mode`; the link sets its outbox position.
fn caller_hello(mode: wire::RunnerMode) -> wire::Hello {
    wire::Hello {
        runner_version: env!("CARGO_PKG_VERSION").to_owned(),
        mode: mode.into(),
        workers_total: 1,
        ..wire::Hello::default()
    }
}

/// A heartbeat that passes its receive check.
fn heartbeat() -> wire::Heartbeat {
    wire::Heartbeat {
        state: wire::RunnerState::Online.into(),
        workers_free: 1,
        workers_total: 1,
        load: Some(wire::LoadSummary::default()),
        capabilities_digest: probe::digest(&[]),
        ..wire::Heartbeat::default()
    }
}

/// Sends a caller heartbeat and waits, at most [`BOUND`], until its `HeartbeatAck` arrives.
async fn acknowledged_heartbeat(session: &Session) {
    let link = session.link();
    let before = link.last_heartbeat_ack();
    link.heartbeat(heartbeat()).await.unwrap();
    tokio::time::timeout(BOUND, async {
        while link.last_heartbeat_ack() == before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the heartbeat is acknowledged within the bound");
}

#[tokio::test]
async fn hello_carries_the_store_position_and_a_second_hello_replaces_the_stream() {
    let plane = seeded().start().await.unwrap();
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    {
        let mut store = store.lock().unwrap();
        for _ in 0..3 {
            store
                .append_link_event(&wire::RunnerEvent::default())
                .unwrap();
        }
        store.ack_link_events(1).unwrap();
    }
    let position = store.lock().unwrap().link_position().unwrap();
    assert_eq!((position.first_unacked_seq, position.last_seq), (2, 3));
    let mut config = config(&plane);
    config.store = Some(Arc::clone(&store));
    let (session, log) = connected(config).await;

    let hello = plane.last_hello(DEV_RUNNER_ID).unwrap();
    assert_eq!(hello.outbox_epoch, position.outbox_epoch);
    assert_eq!(hello.first_unacked_seq, 2);
    assert_eq!(hello.last_seq, 3);
    let first = session.facts().unwrap().session_id.unwrap();

    let accepted = tokio::time::timeout(
        BOUND,
        session
            .link()
            .hello(caller_hello(wire::RunnerMode::Observer)),
    )
    .await
    .expect("the second hello is answered within the bound")
    .unwrap();
    assert_ne!(accepted.session_id, first);
    let hello = plane.last_hello(DEV_RUNNER_ID).unwrap();
    assert_eq!(
        (
            hello.outbox_epoch.as_str(),
            hello.first_unacked_seq,
            hello.last_seq
        ),
        (position.outbox_epoch.as_str(), 2, 3)
    );

    let text = log.text();
    let first_connected = text.find("connected to").unwrap();
    let closed = text.find("the stream closed").expect(&text);
    let second_connected = text.rfind("connected to").unwrap();
    assert!(
        first_connected < closed && closed < second_connected,
        "{text}"
    );
    assert!(!text.contains("GO_AWAY_REASON_SUPERSEDED"), "{text}");
}

#[tokio::test]
async fn a_callers_hello_is_not_replaced_by_the_supervisor() {
    let plane = seeded().start().await.unwrap();
    let (session, _log) = connected(config(&plane)).await;
    let before = session.connections();

    tokio::time::timeout(
        BOUND,
        session.link().hello(caller_hello(wire::RunnerMode::Worker)),
    )
    .await
    .expect("the hello is answered within the bound")
    .unwrap();
    wait_for_connections(&session, before).await;
    let adopted = session.connections();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(session.connections(), adopted);
    assert_eq!(session.state(), SessionState::Connected);
    let hello = plane.last_hello(DEV_RUNNER_ID).unwrap();
    assert_eq!(hello.mode, wire::RunnerMode::Worker as i32);
}

#[tokio::test]
async fn a_failed_caller_hello_is_followed_by_the_supervisors_own() {
    let plane = seeded().start().await.unwrap();
    let (session, _log) = connected(config(&plane)).await;
    let before = session.connections();

    let mut hello = caller_hello(wire::RunnerMode::Worker);
    hello.repositories = vec![wire::HelloRepository {
        repo_key: "other".to_owned(),
        remote: "git@github.com:o/other.git".to_owned(),
        ..wire::HelloRepository::default()
    }];
    let answer = tokio::time::timeout(BOUND, session.link().hello(hello))
        .await
        .expect("the hello is answered within the bound");
    assert!(
        matches!(
            &answer,
            Err(LinkError::Rejected(rejected))
                if rejected.status == wire::HelloRejectionStatus::RepositoryMismatch as i32
        ),
        "{answer:?}"
    );

    wait_for_connections(&session, before).await;
    let hello = plane.last_hello(DEV_RUNNER_ID).unwrap();
    assert_eq!(hello.mode, wire::RunnerMode::Observer as i32);
    assert!(hello.repositories.is_empty(), "{hello:?}");
}

#[tokio::test]
async fn a_dropped_hello_still_resolves_its_generation() {
    let plane = seeded().start().await.unwrap();
    let (session, _log) = connected(config(&plane)).await;
    let link = session.link();
    let mut generations = link.generation();
    let before = generations.borrow().number;
    let connections = session.connections();

    // The open starts when `hello` is called, so dropping its future unpolled still opens.
    drop(link.hello(caller_hello(wire::RunnerMode::Worker)));

    let resolved = tokio::time::timeout(
        BOUND,
        generations.wait_for(|generation| {
            generation.number > before && generation.phase != Phase::Opening
        }),
    )
    .await
    .expect("the generation resolves within the bound")
    .unwrap()
    .clone();
    assert!(resolved.number > before);
    wait_for_connections(&session, connections).await;
    assert!(link.generation().borrow().number >= resolved.number);
}

#[tokio::test]
async fn hello_passes_every_h6_field() {
    let plane = seeded().start().await.unwrap();
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    let mut config = config(&plane);
    config.store = Some(Arc::clone(&store));
    let (session, _log) = connected(config).await;

    let hello = wire::Hello {
        protocol_minor: 1,
        features: vec!["need_blobs".to_owned()],
        step_kinds: vec![wire::StepKind::Prepare.into(), wire::StepKind::Push.into()],
        held_attempts: vec![wire::HeldAttempt {
            attempt_id: ATTEMPT.to_owned(),
            lease_epoch: EPOCH,
            phase: "running".to_owned(),
        }],
        workers_total: 2,
        ..caller_hello(wire::RunnerMode::Worker)
    };
    tokio::time::timeout(BOUND, session.link().hello(hello.clone()))
        .await
        .expect("the hello is answered within the bound")
        .unwrap();

    let position = store.lock().unwrap().link_position().unwrap();
    let expected = wire::Hello {
        outbox_epoch: position.outbox_epoch,
        first_unacked_seq: position.first_unacked_seq,
        last_seq: position.last_seq,
        ..hello
    };
    assert_eq!(plane.last_hello(DEV_RUNNER_ID).unwrap(), expected);
}

#[tokio::test]
async fn a_worker_claims_at_most_its_slots() {
    let plane = seeded().start().await.unwrap();
    let mut config = config(&plane);
    config.mode = wire::RunnerMode::Worker;
    let (session, _log) = connected(config).await;
    let link = session.link();
    for n in 1..=3 {
        plane.assign(
            DEV_RUNNER_ID,
            &format!("job-{n}"),
            &format!("attempt-{n}"),
            1,
        );
    }

    let claimed = tokio::time::timeout(BOUND, link.claim(2))
        .await
        .expect("the claim is answered within the bound")
        .unwrap();
    assert_eq!(claimed.len(), 2, "{claimed:?}");
    let last = tokio::time::timeout(BOUND, link.claim(2))
        .await
        .expect("the claim is answered within the bound")
        .unwrap();
    assert_eq!(last.len(), 1, "{last:?}");

    // with nothing queued, the plane answers no_work once the claim's wait has passed
    let waiting = link.claim(1);
    acknowledged_heartbeat(&session).await;
    plane.advance(Duration::from_secs(31)).await;
    let none = tokio::time::timeout(BOUND, waiting)
        .await
        .expect("no_work comes within the bound")
        .unwrap();
    assert!(none.is_empty(), "{none:?}");
}

#[tokio::test]
async fn an_observers_claim_is_refused_with_no_assignments() {
    let plane = seeded().start().await.unwrap();
    let (session, _log) = connected(config(&plane)).await;
    plane.assign(DEV_RUNNER_ID, JOB, ATTEMPT, EPOCH);

    let claimed = tokio::time::timeout(BOUND, session.link().claim(1))
        .await
        .expect("the claim is answered within the bound")
        .unwrap();
    assert!(claimed.is_empty(), "{claimed:?}");
}

#[tokio::test]
async fn a_directive_fires_the_notify_and_is_returned_once() {
    let plane = seeded().start().await.unwrap();
    let (session, _log) = connected(config(&plane)).await;
    let link = session.link();

    let id = plane.issue_directive(
        DEV_RUNNER_ID,
        directive::Kind::Cancel(directive::Cancel {
            attempt_id: ATTEMPT.to_owned(),
            lease_epoch: EPOCH,
        }),
    );
    tokio::time::timeout(BOUND, link.directive_notify().notified())
        .await
        .expect("the directive fires the notify within the bound");
    let directives = link.heartbeat(heartbeat()).await.unwrap();
    let ids: Vec<_> = directives.iter().map(|d| d.directive_id.as_str()).collect();
    assert_eq!(ids, [id.as_str()]);
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), []);

    // the plane lists it again until its receipt arrives, and it is not handed over again
    let accepted =
        tokio::time::timeout(BOUND, link.hello(caller_hello(wire::RunnerMode::Observer)))
            .await
            .expect("the hello is answered within the bound")
            .unwrap();
    assert!(accepted.pending_directives.is_empty());
    assert_eq!(plane.pending_directives(DEV_RUNNER_ID).len(), 1);
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), []);
}

/// A push on the memory store, fenced by the seeded lease when `fenced`.
fn push(fenced: bool) -> wire::CredentialRequest {
    wire::CredentialRequest {
        request_id: String::new(),
        target: Some(wire::CredentialTarget {
            place: Some(credential_target::Place::MemoryStore(
                wire::MemoryStoreTarget {},
            )),
        }),
        fence: fenced.then(|| wire::CredentialFence {
            job_id: JOB.to_owned(),
            attempt_id: ATTEMPT.to_owned(),
            lease_epoch: EPOCH,
        }),
        binding: Some(Binding::Push(wire::PushBinding {
            branch: "mintswarm-memory/1".to_owned(),
            commit: "a".repeat(40),
            expected_remote_head: Some("b".repeat(40)),
            changes_bundle_sha256: "3".repeat(64),
            memory_change: None,
        })),
    }
}

/// A connected session whose plane heartbeat, call timeout and keep-alive are an hour long, with
/// the default push guard, and the seeded lease with its push grant armed; its last heartbeat is
/// acknowledged.
async fn guarded() -> (RunningFakePlane, Session) {
    let plane = seeded().heartbeat_seconds(3600).start().await.unwrap();
    let mut config = config(&plane);
    config.call_timeout = HOUR;
    config.keep_alive_interval = HOUR;
    config.keep_alive_timeout = HOUR;
    let (session, _log) = connected(config).await;
    plane.seed_lease(SeededLease {
        runner_id: DEV_RUNNER_ID.to_owned(),
        job_id: JOB.to_owned(),
        attempt_id: ATTEMPT.to_owned(),
        lease_epoch: EPOCH,
        state: PlaneAttemptState::Started,
        expires_at: None,
        outbox_epoch: None,
    });
    plane.grant_push_credential(ATTEMPT, Duration::from_secs(600));
    acknowledged_heartbeat(&session).await;
    (plane, session)
}

/// Moves the paused tokio clock forward by `by` and lets it run again; nothing waits on I/O
/// while it is paused.
async fn advance(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

#[tokio::test]
async fn a_fenced_push_after_40_s_without_an_ack_fails_locally() {
    let (plane, session) = guarded().await;

    advance(Duration::from_secs(39)).await;
    let granted = tokio::time::timeout(BOUND, session.credential(&push(true)))
        .await
        .expect("the push is answered within the bound")
        .unwrap();
    assert_eq!(granted.permissions, ["contents: write"]);
    let sent = plane.credential_requests().len();
    assert_eq!(sent, 1);

    advance(Duration::from_secs(2)).await;
    let refused = tokio::time::timeout(BOUND, session.credential(&push(true)))
        .await
        .expect("the push is refused at once");
    assert!(
        matches!(refused, Err(CredentialError::LeaseUnconfirmed)),
        "{refused:?}"
    );
    assert_eq!(plane.credential_requests().len(), sent);
}

#[tokio::test]
async fn an_unfenced_push_is_never_guarded() {
    let (plane, session) = guarded().await;

    advance(Duration::from_secs(41)).await;
    let granted = tokio::time::timeout(BOUND, session.credential(&push(false)))
        .await
        .expect("the push is answered within the bound")
        .unwrap();
    assert_eq!(granted.permissions, ["contents: write"]);
    let requests = plane.credential_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].request.fence.is_none());
    assert!(requests[0].answer.is_some());
}
