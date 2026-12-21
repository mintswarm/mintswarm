#![cfg(test)]
//! The fake runner against the fake plane and against a scripted stub plane:
//! stop and resume with the state kept or discarded, the negotiated
//! features, explicit and automatic claims, assignments and their refusals,
//! simulated steps and how they end, push credentials, the receive checks on
//! what it receives, directives during a paused upload, and the in-stream
//! token refresh.
//!
//! Every plane runs on a frozen clock, and time moves only through
//! `driver::advance_time`, or `FakeRunner::advance` for the runner's clock
//! alone; every wait is bounded by `WAIT_TIMEOUT`. What must not happen is
//! checked after a heartbeat's round trip, which shows that the plane has
//! handled everything the runner sent before.

use std::net::Ipv4Addr;
use std::time::{Duration, SystemTime};

use mintswarm_proto::check::{Receive as _, ReceiveError, Rule};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::driver::{WAIT_TIMEOUT, advance_time};
use mintswarm_proto::fakes::plane::{
    AttemptState, DEFAULT_CLAIM_WAIT_SECONDS, FakePlane, NEED_BLOBS, RunningFakePlane, SeededLease,
    StoredEvent,
};
use mintswarm_proto::fakes::runner::{
    AttemptStatus, FakeRunner, LogEntry, PROTOCOL_MINOR, RunnerError, RunnerKey, ScenarioClock,
    StopMode, UploadPause,
};
use mintswarm_proto::fakes::scenarios::WorkStep;
use mintswarm_proto::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use mintswarm_proto::runner::v1::{
    ArtefactKind, Assignment, AttemptOutcome, AttemptOutcomeKind, AttemptStartFailedReason,
    AuthenticateRequest, AuthenticateResponse, ClaimRefusalReason, ClaimRefused, ClaimResult,
    CommitParameters, ConnectRequest, ConnectResponse, CredentialRequest, CredentialTarget,
    Directive, GateCommand, GateResult, GatesParameters, GetBlobRequest, GetBlobResponse,
    HeartbeatAck, HelloAccepted, HelloAck, Lease, MemoryStoreLocation, PlaneAttemptState,
    ProjectRepository, PushBinding, PushParameters, PutBlobRequest, PutBlobResponse,
    RegisterRequest, RegisterResponse, SessionLimits, SessionTimings, StageJob, StatBlobsRequest,
    StatBlobsResponse, StepJob, StepKind, assignment, claim_result, connect_request,
    connect_response, credential_request, credential_response, credential_target, directive,
    hello_ack, progress, runner_event, step_job,
};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tonic::codegen::tokio_stream::StreamExt as _;
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status, Streaming};

const TOKEN: &str = "registration-token";

fn repository() -> ProjectRepository {
    ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@example.com:acme/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }
}

/// A started frozen-clock fake plane and a registered runner on it.
async fn fixture() -> (RunningFakePlane, FakeRunner, String) {
    let plane = FakePlane::new("acme", [repository()])
        .frozen_clock()
        .registration_token(TOKEN, SystemTime::now() + Duration::from_secs(86_400))
        .start()
        .await
        .unwrap();
    let runner = runner(plane.url(), plane.now());
    let runner_id = runner.register().await.unwrap();
    (plane, runner, runner_id)
}

fn runner(url: &str, start: SystemTime) -> FakeRunner {
    FakeRunner::new(
        url,
        TOKEN,
        RunnerKey::RFC8032_TEST_1,
        PROTOCOL_MINOR,
        ScenarioClock::new(start),
    )
    .unwrap()
}

/// Polls `probe` until it holds, for at most `WAIT_TIMEOUT`.
async fn eventually(what: &str, mut probe: impl FnMut() -> bool) {
    let wait = async {
        while !probe() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    tokio::time::timeout(WAIT_TIMEOUT, wait)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn acked(runner: &FakeRunner, seq: u64) {
    let mut watch = runner.acked_watch();
    tokio::time::timeout(WAIT_TIMEOUT, watch.wait_for(|acked| *acked >= seq))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(runner.acked_seq(), seq);
}

/// The first `seq` of the first batch sent after the latest connect.
fn first_replayed(runner: &FakeRunner) -> Option<u64> {
    runner.with_log(|log| {
        let start = log
            .iter()
            .rposition(|entry| matches!(entry, LogEntry::ConnectOpened(_)))?;
        log[start..].iter().find_map(|entry| match entry {
            LogEntry::Sent(_, body) => match body.as_ref() {
                connect_request::Body::Events(batch) => batch.events.first().map(|e| e.seq),
                _ => None,
            },
            _ => None,
        })
    })
}

fn seed(plane: &RunningFakePlane, runner: &FakeRunner, runner_id: &str, attempt_id: &str) {
    plane.seed_lease(SeededLease {
        runner_id: runner_id.to_owned(),
        job_id: "job-1".to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_epoch: 1,
        state: PlaneAttemptState::Assigned,
        expires_at: None,
        outbox_epoch: Some(runner.outbox_epoch()),
    });
    runner.hold_attempt("job-1", attempt_id, 1);
}

#[tokio::test]
async fn resuming_with_the_state_kept_replays_from_the_ack() {
    let (plane, runner, runner_id) = fixture().await;
    runner.connect().await.unwrap();
    runner.emit_warnings(3);
    acked(&runner, 3).await;
    plane.withhold_acks(&runner_id);
    runner.emit_warnings(2);
    eventually("five stored events", || plane.events(&runner_id).len() == 5).await;
    let epoch = runner.outbox_epoch();

    runner.stop(StopMode::KeepState);
    assert!(matches!(runner.connect().await, Err(RunnerError::Stopped)));
    runner.resume();
    let accepted = runner.connect().await.unwrap();

    assert_eq!(accepted.acked_seq, 3);
    assert_eq!(runner.outbox_epoch(), epoch);
    eventually("the replay", || first_replayed(&runner).is_some()).await;
    assert_eq!(first_replayed(&runner), Some(4));
    acked(&runner, 5).await;
    let seqs: Vec<u64> = plane
        .events(&runner_id)
        .iter()
        .map(|stored| stored.seq)
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    assert_eq!(plane.counters().duplicates, 2);
}

#[tokio::test]
async fn resuming_with_the_state_discarded_starts_a_new_epoch() {
    let (plane, runner, runner_id) = fixture().await;
    runner.connect().await.unwrap();
    seed(&plane, &runner, &runner_id, "attempt-1");
    acked(&runner, 1).await;
    let epoch = runner.outbox_epoch();
    let expiry = runner.access_token_expiry();
    let authenticated = |runner: &FakeRunner| {
        runner.with_log(|log| {
            log.iter()
                .filter(|entry| matches!(entry, LogEntry::Authenticated(_)))
                .count()
        })
    };
    let before = authenticated(&runner);

    runner.stop(StopMode::DiscardState);
    runner.resume();
    let accepted = runner.connect().await.unwrap();

    assert_ne!(runner.outbox_epoch(), epoch);
    assert_eq!(runner.last_seq(), 0);
    assert_eq!(accepted.acked_seq, 0);
    assert!(runner.attempt("attempt-1").is_none());
    assert_eq!(
        plane.attempt("attempt-1").unwrap().state,
        AttemptState::Lost
    );
    assert_eq!(runner.runner_id().as_deref(), Some(runner_id.as_str()));
    assert_eq!(runner.access_token_expiry(), expiry);
    assert_eq!(authenticated(&runner), before);
    assert_eq!(runner.emit_warnings(1), 1);
    acked(&runner, 1).await;
}

#[tokio::test]
async fn hello_negotiates_need_blobs() {
    let (_plane, runner, _) = fixture().await;

    let accepted = runner.connect().await.unwrap();

    assert!(
        accepted
            .features
            .iter()
            .any(|feature| feature == NEED_BLOBS)
    );
}

#[tokio::test]
async fn a_claim_is_answered_no_work_once_the_claim_wait_passes() {
    let (plane, runner, _) = fixture().await;
    runner.connect().await.unwrap();

    let request_id = runner.claim().unwrap();
    advance_time(
        &runner,
        &plane,
        Duration::from_secs(DEFAULT_CLAIM_WAIT_SECONDS.into()),
    )
    .await
    .unwrap();
    let result = runner.claim_result(&request_id).await.unwrap();

    assert!(matches!(
        result.result,
        Some(claim_result::Result::NoWork(_))
    ));
}

#[tokio::test]
async fn a_cancel_is_receipted_while_an_upload_is_paused() {
    let (plane, runner, runner_id) = fixture().await;
    runner.connect().await.unwrap();
    seed(&plane, &runner, &runner_id, "attempt-1");
    let pause = UploadPause::new();
    let uploader = runner.clone();
    let held = pause.clone();
    let mut upload = tokio::spawn(async move {
        uploader
            .upload_blob("attempt-1", vec![7; 2 * 1024 * 1024 + 1], Some(held))
            .await
    });
    let ended = tokio::time::timeout(WAIT_TIMEOUT, async {
        tokio::select! {
            biased;
            () = pause.paused() => None,
            result = &mut upload => Some(result),
        }
    })
    .await
    .unwrap();
    assert!(
        ended.is_none(),
        "the upload ended before its pause: {ended:?}"
    );

    let directive_id = plane.issue_directive(
        &runner_id,
        directive::Kind::Cancel(directive::Cancel {
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 1,
        }),
    );
    eventually("the receipt", || {
        plane.pending_directives(&runner_id).is_empty()
    })
    .await;

    let paused_at_arrival = runner.with_log(|log| {
        log.iter().find_map(|entry| match entry {
            LogEntry::DirectiveSeen(moment) if moment.directive_id == directive_id => {
                Some(moment.uploads_paused)
            }
            _ => None,
        })
    });
    assert_eq!(paused_at_arrival, Some(1));
    assert!(plane.events(&runner_id).iter().any(|stored| matches!(
        &stored.event.body,
        Some(runner_event::Body::Receipt(receipt)) if receipt.directive_id == directive_id
    )));
    pause.release();
    let sha256 = tokio::time::timeout(WAIT_TIMEOUT, upload)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(runner.with_log(|log| {
        log.iter()
            .any(|entry| matches!(entry, LogEntry::BlobUploaded(sha) if *sha == sha256))
    }));
}

#[tokio::test]
async fn the_token_is_refreshed_in_stream_past_the_twenty_minute_mark() {
    let (plane, runner, _) = fixture().await;
    let accepted = runner.connect().await.unwrap();
    let expiry = runner.access_token_expiry().unwrap();

    advance_time(&runner, &plane, Duration::from_secs(39 * 60))
        .await
        .unwrap();
    assert_eq!(runner.access_token_expiry(), Some(expiry));
    advance_time(&runner, &plane, Duration::from_secs(2 * 60))
        .await
        .unwrap();

    assert!(runner.access_token_expiry().unwrap() > expiry);
    assert_eq!(runner.clock().now(), plane.now());
    assert!(runner.with_log(|log| log.iter().any(|entry| matches!(
        entry,
        LogEntry::Received(_, body)
            if matches!(body.as_ref(), connect_response::Body::Reauthenticated(_))
    ))));
    assert_eq!(runner.session_id(), Some(accepted.session_id));
    runner.heartbeat().await.unwrap();
}

/// A connected runner with `workers` workers and automatic claiming on.
async fn claiming(workers: u32) -> (RunningFakePlane, FakeRunner, String) {
    let (plane, runner, runner_id) = fixture().await;
    runner.set_workers(workers);
    runner.set_auto_claim(true);
    runner.connect().await.unwrap();
    (plane, runner, runner_id)
}

fn commit_job() -> StepJob {
    StepJob {
        step: StepKind::Commit.into(),
        parameters: Some(step_job::Parameters::Commit(CommitParameters {
            message: "feat(core): commit the change".to_owned(),
        })),
        ..StepJob::default()
    }
}

fn gates_job() -> StepJob {
    StepJob {
        step: StepKind::Gates.into(),
        parameters: Some(step_job::Parameters::Gates(GatesParameters {
            gates: vec![GateCommand {
                name: "rust-test".to_owned(),
                command: "cargo nextest run".to_owned(),
                timeout_seconds: None,
            }],
        })),
        ..StepJob::default()
    }
}

/// A push of branch `job` to commit `cd…`, expected at `ef…` on the remote.
fn push_job() -> StepJob {
    StepJob {
        step: StepKind::Push.into(),
        head: Some("cd".repeat(20)),
        parameters: Some(step_job::Parameters::Push(PushParameters {
            remote: repository().remote,
            branch: "job".to_owned(),
            work_branch: "main".to_owned(),
            expected_remote_head: Some("ef".repeat(20)),
        })),
        ..StepJob::default()
    }
}

/// The attempt's events the plane stored, fenced ones included, in order.
fn attempt_events(plane: &RunningFakePlane, runner_id: &str, attempt_id: &str) -> Vec<StoredEvent> {
    let mut events = plane.events(runner_id);
    events.retain(|stored| stored.event.attempt_id == attempt_id);
    events
}

fn is_started(stored: &StoredEvent) -> bool {
    matches!(stored.event.body, Some(runner_event::Body::Started(_)))
}

/// Waits until the plane has stored the attempt's `attempt_started`.
async fn started(plane: &RunningFakePlane, runner_id: &str, attempt_id: &str) {
    eventually("the attempt's start", || {
        attempt_events(plane, runner_id, attempt_id)
            .iter()
            .any(is_started)
    })
    .await;
}

/// The reason of a stored `attempt_start_failed`.
fn start_failure(stored: &StoredEvent) -> Option<AttemptStartFailedReason> {
    match &stored.event.body {
        Some(runner_event::Body::StartFailed(failed)) => Some(failed.reason()),
        _ => None,
    }
}

/// How many claims the runner sent.
fn claims_sent(runner: &FakeRunner) -> usize {
    runner.with_log(|log| {
        log.iter()
            .filter(|entry| {
                matches!(entry, LogEntry::Sent(_, body)
                    if matches!(body.as_ref(), connect_request::Body::Claim(_)))
            })
            .count()
    })
}

/// How many times the runner received an assignment of the attempt.
fn deliveries(runner: &FakeRunner, attempt_id: &str) -> usize {
    let names = |assignment: &&Assignment| match &assignment.work {
        Some(assignment::Work::Stage(stage)) => stage.attempt_id == attempt_id,
        Some(assignment::Work::Step(step)) => step.attempt_id == attempt_id,
        None => false,
    };
    runner.with_log(|log| {
        log.iter()
            .map(|entry| match entry {
                LogEntry::Received(_, body) => match body.as_ref() {
                    connect_response::Body::ClaimResult(result) => {
                        result.assignments.iter().filter(names).count()
                    }
                    _ => 0,
                },
                _ => 0,
            })
            .sum()
    })
}

/// Issues a `Cancel` of the attempt at lease epoch `lease_epoch`.
fn cancel(plane: &RunningFakePlane, runner_id: &str, attempt_id: &str, lease_epoch: u64) {
    plane.issue_directive(
        runner_id,
        directive::Kind::Cancel(directive::Cancel {
            attempt_id: attempt_id.to_owned(),
            lease_epoch,
        }),
    );
}

#[tokio::test]
async fn automatic_claims_start_a_stage_job_and_a_step_job() {
    let (plane, runner, runner_id) = claiming(2).await;

    plane.assign(&runner_id, "job-1", "attempt-1", 1);
    plane.assign_work(&runner_id, "job-2", "attempt-2", 2, commit_job());

    for (attempt_id, epoch) in [("attempt-1", 1), ("attempt-2", 2)] {
        started(&plane, &runner_id, attempt_id).await;
        let events = attempt_events(&plane, &runner_id, attempt_id);
        assert!(is_started(&events[0]), "{events:?}");
        assert_eq!(events[0].event.lease_epoch, epoch);
        assert!(!events[0].fenced);
    }
    let hello = plane.last_hello(&runner_id).unwrap();
    assert_eq!(hello.workers_total, 2);
    assert_eq!(
        hello.step_kinds,
        [StepKind::Commit, StepKind::Gates, StepKind::Push].map(i32::from)
    );
    assert!(!runner.attempt("attempt-1").unwrap().step_job);
    assert!(runner.attempt("attempt-2").unwrap().step_job);
}

#[tokio::test]
async fn a_repeated_attempt_is_ignored_and_a_second_attempt_is_refused_as_duplicate() {
    let (plane, runner, runner_id) = claiming(2).await;
    plane.assign(&runner_id, "job-1", "attempt-1", 1);
    started(&plane, &runner_id, "attempt-1").await;

    plane.assign(&runner_id, "job-1", "attempt-1", 1);
    plane.assign(&runner_id, "job-1", "attempt-2", 1);
    eventually("the refusal", || {
        !attempt_events(&plane, &runner_id, "attempt-2").is_empty()
    })
    .await;
    runner.heartbeat().await.unwrap();

    assert_eq!(deliveries(&runner, "attempt-1"), 2);
    let first = attempt_events(&plane, &runner_id, "attempt-1");
    assert!(matches!(first.as_slice(), [only] if is_started(only)));
    let second = attempt_events(&plane, &runner_id, "attempt-2");
    assert_eq!(
        second.iter().map(start_failure).collect::<Vec<_>>(),
        [Some(AttemptStartFailedReason::Duplicate)]
    );
    assert_eq!(second[0].event.lease_epoch, 1);
    let (_, heartbeat) = plane.last_heartbeat(&runner_id).unwrap();
    assert_eq!((heartbeat.workers_free, heartbeat.workers_total), (1, 2));
}

#[tokio::test]
async fn an_undeclared_step_kind_is_refused_as_unsupported() {
    let (plane, runner, runner_id) = fixture().await;
    runner.set_step_kinds([StepKind::Commit]);
    runner.set_auto_claim(true);
    runner.connect().await.unwrap();
    plane.ignore_step_kinds(&runner_id, true);

    plane.assign_work(&runner_id, "job-1", "attempt-1", 1, gates_job());
    eventually("the refusal", || {
        !attempt_events(&plane, &runner_id, "attempt-1").is_empty()
    })
    .await;
    runner.heartbeat().await.unwrap();

    let refusals = || {
        attempt_events(&plane, &runner_id, "attempt-1")
            .iter()
            .map(start_failure)
            .collect::<Vec<_>>()
    };
    let unsupported = AttemptStartFailedReason::Unsupported;
    assert_eq!(refusals(), [Some(unsupported)]);
    let attempt = runner.attempt("attempt-1").unwrap();
    assert_eq!(attempt.status, AttemptStatus::Refused(unsupported));
    assert_eq!(attempt.step, None);

    // The plane still holds the lease, so a new stream brings the attempt again.
    runner.drop_stream();
    runner.connect().await.unwrap();
    eventually("the redelivery", || deliveries(&runner, "attempt-1") == 2).await;
    runner.heartbeat().await.unwrap();
    assert_eq!(refusals(), [Some(unsupported)]);
}

#[tokio::test]
async fn a_stage_job_stays_silent_after_it_starts() {
    let (plane, runner, runner_id) = claiming(1).await;
    plane.assign(&runner_id, "job-1", "attempt-1", 1);
    started(&plane, &runner_id, "attempt-1").await;
    let heartbeats = runner.heartbeats_sent();

    advance_time(&runner, &plane, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        runner.heartbeats_sent(),
        heartbeats + 2,
        "the timers did not run"
    );
    runner.heartbeat().await.unwrap();

    let events = plane.events(&runner_id);
    assert!(
        matches!(events.as_slice(), [only] if is_started(only)),
        "{events:?}"
    );
}

#[tokio::test]
async fn automatic_claims_follow_no_work_and_free_workers() {
    let (plane, runner, runner_id) = claiming(1).await;
    assert_eq!(claims_sent(&runner), 1);
    advance_time(
        &runner,
        &plane,
        Duration::from_secs(DEFAULT_CLAIM_WAIT_SECONDS.into()),
    )
    .await
    .unwrap();
    eventually("a claim after no_work", || claims_sent(&runner) == 2).await;

    plane.assign(&runner_id, "job-1", "attempt-1", 1);
    started(&plane, &runner_id, "attempt-1").await;
    runner.heartbeat().await.unwrap();
    assert_eq!(claims_sent(&runner), 2, "no worker is free");
    cancel(&plane, &runner_id, "attempt-1", 1);
    eventually("a claim once the worker is free", || {
        claims_sent(&runner) == 3
    })
    .await;

    // The job's first attempt has ended, so its second is no duplicate.
    plane.assign(&runner_id, "job-1", "attempt-2", 1);
    started(&plane, &runner_id, "attempt-2").await;
    runner.heartbeat().await.unwrap();
    assert_eq!(claims_sent(&runner), 3, "no worker is free");
    runner.set_workers(2);
    assert_eq!(claims_sent(&runner), 4);
    cancel(&plane, &runner_id, "attempt-2", 1);
    eventually("the second attempt's end", || {
        runner.attempt("attempt-2").unwrap().status
            == AttemptStatus::Aborted(AttemptOutcomeKind::Cancelled)
    })
    .await;
    runner.heartbeat().await.unwrap();
    assert_eq!(claims_sent(&runner), 4, "a claim is already open");
}

/// The stored attempt outcome, when the event is one.
fn outcome(stored: &StoredEvent) -> Option<&AttemptOutcome> {
    match &stored.event.body {
        Some(runner_event::Body::Outcome(outcome)) => Some(outcome),
        _ => None,
    }
}

/// Waits for the attempt's outcome, its last event, and returns it.
async fn ended(plane: &RunningFakePlane, runner_id: &str, attempt_id: &str) -> StoredEvent {
    let last = || {
        attempt_events(plane, runner_id, attempt_id)
            .pop()
            .filter(|stored| outcome(stored).is_some())
    };
    eventually("the attempt's outcome", || last().is_some()).await;
    last().unwrap()
}

/// The stored progress, when the event is any.
fn gate(stored: &StoredEvent) -> Option<&progress::Event> {
    match &stored.event.body {
        Some(runner_event::Body::Progress(progress)) => progress.event.as_ref(),
        _ => None,
    }
}

/// Passes `commit` through the receive checks' commit-id rule, as the commit
/// of a push binding.
fn commit_rule(commit: &str) -> Result<(), ReceiveError> {
    let push = PushBinding {
        branch: "job".to_owned(),
        commit: commit.to_owned(),
        expected_remote_head: None,
        changes_bundle_sha256: "ab".repeat(32),
    };
    let request = CredentialRequest {
        request_id: "request-1".to_owned(),
        target: Some(CredentialTarget {
            place: Some(credential_target::Place::RepoKey("app".to_owned())),
        }),
        fence: None,
        binding: Some(credential_request::Binding::Push(push)),
    };
    ConnectRequest {
        body: Some(connect_request::Body::CredentialRequest(request)),
    }
    .receive()
    .map(drop)
}

#[tokio::test]
async fn a_cancel_during_a_commit_ends_cancelled_with_the_head_it_reached() {
    let (plane, runner, runner_id) = claiming(1).await;
    plane.assign_work(&runner_id, "job-1", "attempt-1", 1, commit_job());
    eventually("the commit to run", || {
        runner
            .attempt("attempt-1")
            .is_some_and(|attempt| attempt.step == Some(WorkStep::Commit))
    })
    .await;
    let head = runner.attempt("attempt-1").unwrap().head.unwrap();

    cancel(&plane, &runner_id, "attempt-1", 1);
    let stored = ended(&plane, &runner_id, "attempt-1").await;

    let cancelled = outcome(&stored).unwrap();
    assert_eq!(cancelled.kind(), AttemptOutcomeKind::Cancelled);
    assert_eq!(cancelled.head.as_ref(), Some(&head));
    assert!(!stored.fenced);
    commit_rule(&head).unwrap();
    assert_eq!(
        commit_rule(&head[1..]).unwrap_err().rule,
        Rule::MalformedCommit
    );
    assert_eq!(runner.attempt("attempt-1").unwrap().step, None);
}

#[tokio::test]
async fn a_lease_revoked_during_gates_ends_the_attempt_lost() {
    let (plane, runner, runner_id) = claiming(1).await;
    plane.assign_work(&runner_id, "job-1", "attempt-1", 3, gates_job());
    eventually("the gates to start", || {
        attempt_events(&plane, &runner_id, "attempt-1").len() == 2
    })
    .await;

    assert!(plane.revoke_lease("attempt-1"));
    runner.heartbeat().await.unwrap();
    ended(&plane, &runner_id, "attempt-1").await;

    let events = attempt_events(&plane, &runner_id, "attempt-1");
    let [start, gates, lost] = events.as_slice() else {
        panic!("not a start, a gate start and an outcome: {events:?}");
    };
    assert!(is_started(start));
    assert!(matches!(gate(gates), Some(progress::Event::GateStarted(_))));
    assert_eq!(outcome(lost).unwrap().kind(), AttemptOutcomeKind::Lost);
    assert!(events.iter().all(|stored| stored.event.lease_epoch == 3));
    // The plane no longer holds the lease when the outcome arrives.
    assert_eq!((gates.fenced, lost.fenced), (false, true));
}

#[tokio::test]
async fn a_released_step_ends_its_step_job_and_leaves_a_stage_job_running() {
    let (plane, runner, runner_id) = claiming(3).await;
    plane.assign_work(&runner_id, "job-1", "commit", 1, commit_job());
    plane.assign_work(&runner_id, "job-2", "gates", 1, gates_job());
    plane.assign(&runner_id, "job-3", "stage", 1);
    for attempt_id in ["commit", "gates", "stage"] {
        started(&plane, &runner_id, attempt_id).await;
    }
    let passed = |stored: &StoredEvent| {
        matches!(gate(stored), Some(progress::Event::GateFinished(finished))
            if finished.result() == GateResult::Passed)
    };

    let head = runner.attempt("commit").unwrap().head;
    assert!(head.is_some());
    for (attempt_id, head) in [("commit", head), ("gates", None)] {
        runner.release_step(attempt_id).unwrap();
        let stored = ended(&plane, &runner_id, attempt_id).await;
        let outcome = outcome(&stored).unwrap();
        assert_eq!(outcome.kind(), AttemptOutcomeKind::Succeeded);
        assert_eq!(outcome.head, head);
        assert_eq!(
            runner.attempt(attempt_id).unwrap().status,
            AttemptStatus::Succeeded
        );
        assert!(matches!(
            runner.release_step(attempt_id),
            Err(RunnerError::UnknownAttempt(_))
        ));
    }
    let gates = attempt_events(&plane, &runner_id, "gates");
    assert!(passed(&gates[gates.len() - 2]), "{gates:?}");

    let mut heads = Vec::new();
    for step in [WorkStep::Commit, WorkStep::Commit, WorkStep::Gates] {
        runner.start_step("stage", step).unwrap();
        assert!(matches!(
            runner.start_step("stage", step),
            Err(RunnerError::WrongStep(_))
        ));
        runner.release_step("stage").unwrap();
        assert!(matches!(
            runner.release_step("stage"),
            Err(RunnerError::WrongStep(_))
        ));
        heads.push(runner.attempt("stage").unwrap().head.unwrap());
    }
    assert_ne!(heads[0], heads[1], "each commit reaches a new head");
    assert_eq!(heads[1], heads[2], "gates commit nothing");
    runner.heartbeat().await.unwrap();
    assert_eq!(
        runner.attempt("stage").unwrap().status,
        AttemptStatus::Running
    );
    let stage = attempt_events(&plane, &runner_id, "stage");
    assert_eq!(stage.len(), 3, "a start and the gates' progress: {stage:?}");
    assert!(passed(&stage[2]));

    runner.start_step("stage", WorkStep::Push).unwrap();
    granted(&plane, &runner, "stage").await;
    runner.release_step("stage").unwrap();
    assert_eq!(runner.push_credential_expiry("stage"), None);
    runner.advance(Duration::from_secs(120)).await.unwrap();
    runner.heartbeat().await.unwrap();
    assert_eq!(
        runner.attempt("stage").unwrap().status,
        AttemptStatus::Running
    );
    assert_eq!(
        push_requests(&plane).len(),
        1,
        "a released push asks no more"
    );
}

/// The push credential requests the plane received, in order.
fn push_requests(plane: &RunningFakePlane) -> Vec<CredentialRequest> {
    let mut requests: Vec<CredentialRequest> = plane
        .credential_requests()
        .into_iter()
        .map(|entry| entry.request)
        .collect();
    requests
        .retain(|request| matches!(request.binding, Some(credential_request::Binding::Push(_))));
    requests
}

/// Grants the attempt a push credential for 360 s and waits until the
/// runner, which holds none, has it.
async fn granted(plane: &RunningFakePlane, runner: &FakeRunner, attempt_id: &str) {
    let lifetime = Duration::from_secs(360);
    assert_eq!(runner.push_credential_expiry(attempt_id), None);
    plane.grant_push_credential(attempt_id, lifetime);
    eventually("the push credential", || {
        runner.push_credential_expiry(attempt_id) == Some(plane.now() + lifetime)
    })
    .await;
}

/// A runner whose only attempt, `attempt-1` at lease epoch 4, pushes with a
/// credential for 360 s.
async fn pushing() -> (RunningFakePlane, FakeRunner, String) {
    let (plane, runner, runner_id) = claiming(1).await;
    plane.assign_work(&runner_id, "job-1", "attempt-1", 4, push_job());
    started(&plane, &runner_id, "attempt-1").await;
    granted(&plane, &runner, "attempt-1").await;
    (plane, runner, runner_id)
}

#[tokio::test]
async fn a_push_credential_is_renewed_below_five_minutes() {
    let (plane, runner, _) = pushing().await;
    let first = push_requests(&plane);
    let fence = first[0].fence.as_ref().unwrap();
    assert_eq!(
        (&*fence.job_id, &*fence.attempt_id, fence.lease_epoch),
        ("job-1", "attempt-1", 4)
    );

    // Only the runner's clock moves, so the plane's lease does not run out.
    for (seconds, requests, left) in [(60, 1, 300), (60, 2, 240), (10, 2, 230)] {
        runner.advance(Duration::from_secs(seconds)).await.unwrap();
        runner.heartbeat().await.unwrap();
        assert_eq!(push_requests(&plane).len(), requests, "{left} s are left");
    }
    let requests = push_requests(&plane);
    assert_ne!(requests[0].request_id, requests[1].request_id);
    for request in &requests {
        let Some(credential_request::Binding::Push(push)) = &request.binding else {
            panic!("not a push: {request:?}");
        };
        assert_eq!(push.branch, "job");
        assert_eq!(push.commit, "cd".repeat(20));
        assert_eq!(push.expected_remote_head, Some("ef".repeat(20)));
    }

    // The renewal still unanswered is the one more request after a rejection.
    runner.reject_push("attempt-1").unwrap();
    runner.heartbeat().await.unwrap();
    assert_eq!(push_requests(&plane).len(), 2);
}

#[tokio::test]
async fn a_second_push_rejection_fails_the_attempt() {
    let (plane, runner, runner_id) = pushing().await;

    runner.reject_push("attempt-1").unwrap();
    runner.heartbeat().await.unwrap();
    assert_eq!(push_requests(&plane).len(), 2);
    assert!(matches!(
        runner.reject_push("attempt-1"),
        Err(RunnerError::WrongStep(_))
    ));
    assert_eq!(
        runner.attempt("attempt-1").unwrap().status,
        AttemptStatus::Running
    );

    granted(&plane, &runner, "attempt-1").await;
    runner.reject_push("attempt-1").unwrap();
    let stored = ended(&plane, &runner_id, "attempt-1").await;
    let failed = outcome(&stored).unwrap();
    assert_eq!(failed.kind(), AttemptOutcomeKind::Failed);
    assert_eq!(failed.head, push_job().head);
    runner.heartbeat().await.unwrap();
    assert_eq!(push_requests(&plane).len(), 2);
}

#[tokio::test]
async fn a_denied_push_asks_again_at_the_next_advance() {
    let (plane, runner, runner_id) = claiming(1).await;
    plane.assign_work(&runner_id, "job-1", "attempt-1", 1, push_job());
    eventually("the push request", || push_requests(&plane).len() == 1).await;

    // Revoking the lease denies the held request.
    assert!(plane.revoke_lease("attempt-1"));
    let denied = |entry: &LogEntry| match entry {
        LogEntry::Received(_, body) => match body.as_ref() {
            connect_response::Body::CredentialResponse(response) => matches!(
                response.result,
                Some(credential_response::Result::Denied(_))
            ),
            _ => false,
        },
        _ => false,
    };
    eventually("the denial", || {
        runner.with_log(|log| log.iter().any(denied))
    })
    .await;
    runner.advance(Duration::from_secs(1)).await.unwrap();

    eventually("the second request", || push_requests(&plane).len() == 2).await;
}

#[tokio::test]
async fn a_reconnect_claims_again_and_asks_again_for_a_push() {
    let (plane, runner, runner_id) = claiming(2).await;
    plane.assign_work(&runner_id, "job-1", "attempt-1", 1, push_job());
    eventually("the push request", || push_requests(&plane).len() == 1).await;
    runner.heartbeat().await.unwrap();
    assert_eq!(claims_sent(&runner), 2);

    runner.drop_stream();
    runner.connect().await.unwrap();
    runner.heartbeat().await.unwrap();

    assert_eq!(claims_sent(&runner), 3);
    let requests = push_requests(&plane);
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].request_id, requests[1].request_id);
    granted(&plane, &runner, "attempt-1").await;
    plane.assign(&runner_id, "job-2", "attempt-2", 1);
    started(&plane, &runner_id, "attempt-2").await;
}

/// A plane that answers from a script: `Register` with `register`, and on
/// `Connect` the `Hello` with `hello_ack` followed by `after_hello`, and
/// each `Heartbeat` with a `HeartbeatAck`.
#[derive(Clone)]
struct Stub {
    register: RegisterResponse,
    hello_ack: ConnectResponse,
    after_hello: Vec<ConnectResponse>,
}

fn accepted_ack() -> ConnectResponse {
    ConnectResponse {
        body: Some(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(HelloAccepted {
                session_id: "stub-session".to_owned(),
                limits: Some(SessionLimits::default()),
                timings: Some(SessionTimings {
                    heartbeat_seconds: 10,
                    lease_seconds: 60,
                    metrics_seconds: 30,
                }),
                repositories: vec![repository()],
                memory_store: Some(memory_store()),
                ..HelloAccepted::default()
            })),
        })),
    }
}

fn registered() -> RegisterResponse {
    RegisterResponse {
        runner_id: "stub-runner".to_owned(),
        project: "acme".to_owned(),
        audience: "stub".to_owned(),
        repositories: vec![repository()],
        memory_store: Some(memory_store()),
        ..RegisterResponse::default()
    }
}

fn memory_store() -> MemoryStoreLocation {
    MemoryStoreLocation {
        remote: "https://example.com/memory.git".to_owned(),
        branch: "memory".to_owned(),
    }
}

#[tonic::async_trait]
impl RunnerService for Stub {
    async fn register(
        &self,
        _: Request<RegisterRequest>,
    ) -> Result<Response<RegisterResponse>, Status> {
        Ok(Response::new(self.register.clone()))
    }

    async fn authenticate(
        &self,
        _: Request<AuthenticateRequest>,
    ) -> Result<Response<AuthenticateResponse>, Status> {
        Ok(Response::new(AuthenticateResponse {
            access_token: Some(Secret {
                value: "stub-token".to_owned(),
            }),
            expires_at: Some((SystemTime::now() + Duration::from_secs(3600)).into()),
        }))
    }

    type ConnectStream = UnboundedReceiverStream<Result<ConnectResponse, Status>>;

    async fn connect(
        &self,
        request: Request<Streaming<ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        let mut inbound = request.into_inner();
        let (out, responses) = mpsc::unbounded_channel();
        let script = self.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = inbound.next().await {
                match message.body {
                    Some(connect_request::Body::Hello(_)) => {
                        let _ = out.send(Ok(script.hello_ack.clone()));
                        for response in &script.after_hello {
                            let _ = out.send(Ok(response.clone()));
                        }
                    }
                    Some(connect_request::Body::Heartbeat(_)) => {
                        let _ = out.send(Ok(ConnectResponse {
                            body: Some(connect_response::Body::HeartbeatAck(HeartbeatAck {
                                plane_time: Some(SystemTime::now().into()),
                                ..HeartbeatAck::default()
                            })),
                        }));
                    }
                    _ => {}
                }
            }
        });
        Ok(Response::new(UnboundedReceiverStream::new(responses)))
    }

    async fn stat_blobs(
        &self,
        _: Request<StatBlobsRequest>,
    ) -> Result<Response<StatBlobsResponse>, Status> {
        Err(Status::unimplemented("stub"))
    }

    async fn put_blob(
        &self,
        _: Request<Streaming<PutBlobRequest>>,
    ) -> Result<Response<PutBlobResponse>, Status> {
        Err(Status::unimplemented("stub"))
    }

    type GetBlobStream = UnboundedReceiverStream<Result<GetBlobResponse, Status>>;

    async fn get_blob(
        &self,
        _: Request<GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        Err(Status::unimplemented("stub"))
    }
}

/// Serves `stub` on loopback and returns a runner pointed at it.
async fn stub_runner(stub: Stub) -> FakeRunner {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        Server::builder()
            .add_service(RunnerServiceServer::new(stub))
            .serve_with_incoming(TcpIncoming::from(listener)),
    );
    runner(&url, SystemTime::now())
}

#[tokio::test]
async fn a_refused_register_response_surfaces_as_a_receive_error() {
    let mut register = registered();
    register.repositories.clear();
    let runner = stub_runner(Stub {
        register,
        hello_ack: accepted_ack(),
        after_hello: Vec::new(),
    })
    .await;

    let error = runner.register().await.unwrap_err();

    assert!(
        matches!(&error, RunnerError::Receive(refused) if refused.rule == Rule::Missing),
        "{error:?}"
    );
    assert_eq!(runner.runner_id(), None);
}

#[tokio::test]
async fn a_refused_connect_response_closes_the_stream() {
    let refused = ConnectResponse {
        body: Some(connect_response::Body::Directive(Directive {
            directive_id: String::new(),
            kind: None,
        })),
    };
    let runner = stub_runner(Stub {
        register: registered(),
        hello_ack: accepted_ack(),
        after_hello: vec![refused],
    })
    .await;
    runner.register().await.unwrap();

    runner.connect().await.unwrap();

    eventually("the stream to close", || !runner.is_connected()).await;
    assert!(runner.with_log(|log| log.iter().any(|entry| matches!(
        entry,
        LogEntry::Refused(_, error) if error.rule == Rule::EmptyId
    ))));
    assert!(matches!(
        runner.heartbeat().await,
        Err(RunnerError::NotConnected)
    ));
}

#[tokio::test]
async fn a_body_less_envelope_is_counted_and_the_stream_stays_open() {
    let runner = stub_runner(Stub {
        register: registered(),
        hello_ack: accepted_ack(),
        after_hello: vec![ConnectResponse { body: None }],
    })
    .await;
    runner.register().await.unwrap();

    runner.connect().await.unwrap();

    eventually("the envelope to be ignored", || runner.ignored() == 1).await;
    runner.heartbeat().await.unwrap();
    assert!(runner.is_connected());
}

/// An assignment of a `StageJob` that passes its receive check unless
/// `lease_epoch` is 0.
fn stage_assignment(job_id: &str, attempt_id: &str, lease_epoch: u64) -> Assignment {
    Assignment {
        work: Some(assignment::Work::Stage(StageJob {
            job_id: job_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            issue: 1,
            stage: "implement".to_owned(),
            harness: "claude".to_owned(),
            model: "fake-model".to_owned(),
            base: "ab".repeat(20),
            instructions: "ab".repeat(20),
            artefact: ArtefactKind::Plan.into(),
            round: 1,
            policy_sha256: "ab".repeat(32),
            ..StageJob::default()
        })),
        lease: Some(Lease {
            epoch: lease_epoch,
            expires_at: Some((SystemTime::now() + Duration::from_secs(60)).into()),
        }),
        attempt_number: 1,
        ..Assignment::default()
    }
}

#[tokio::test]
async fn a_claim_result_with_a_malformed_assignment_starts_nothing() {
    let answer = |request_id: &str, assignments| ConnectResponse {
        body: Some(connect_response::Body::ClaimResult(ClaimResult {
            request_id: request_id.to_owned(),
            assignments,
            result: None,
        })),
    };
    let runner = stub_runner(Stub {
        register: registered(),
        hello_ack: accepted_ack(),
        after_hello: vec![
            answer("claim-1", vec![stage_assignment("job-1", "control", 1)]),
            answer(
                "claim-2",
                vec![
                    stage_assignment("job-2", "beside", 1),
                    stage_assignment("job-3", "malformed", 0),
                ],
            ),
        ],
    })
    .await;
    runner.register().await.unwrap();

    runner.connect().await.unwrap();

    eventually("the stream to close", || !runner.is_connected()).await;
    assert!(runner.with_log(|log| log.iter().any(|entry| matches!(
        entry,
        LogEntry::Refused(_, error) if error.rule == Rule::Zero
    ))));
    assert_eq!(
        runner.attempt("control").unwrap().status,
        AttemptStatus::Running
    );
    assert_eq!(runner.attempt("beside"), None);
    assert_eq!(runner.attempt("malformed"), None);
    assert_eq!(runner.last_seq(), 1, "only the control attempt started");
}

#[tokio::test]
async fn a_refused_automatic_claim_is_made_again_only_on_the_next_stream() {
    // The stub refuses `claim-1` on each stream, whatever was claimed there.
    let refused = ConnectResponse {
        body: Some(connect_response::Body::ClaimResult(ClaimResult {
            request_id: "claim-1".to_owned(),
            assignments: Vec::new(),
            result: Some(claim_result::Result::Refused(ClaimRefused {
                reason: ClaimRefusalReason::Observer.into(),
            })),
        })),
    };
    let runner = stub_runner(Stub {
        register: registered(),
        hello_ack: accepted_ack(),
        after_hello: vec![refused],
    })
    .await;
    runner.register().await.unwrap();
    runner.set_auto_claim(true);

    // The refusal precedes the heartbeat's ack on the stream.
    for claims in [1, 2] {
        runner.connect().await.unwrap();
        runner.heartbeat().await.unwrap();
        assert_eq!(claims_sent(&runner), claims);
    }
}
