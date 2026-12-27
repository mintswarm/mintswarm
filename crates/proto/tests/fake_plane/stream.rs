//! The fake plane's `Connect` stream: the first-message rule, supersession,
//! cumulative acknowledgement, deduplication, gaps, fences, held blobs,
//! claims, heartbeats, directives, outbox epochs, the receive checks, token
//! expiry and the fault hooks. The `assignment` submodule holds the
//! assignment, dispatch and credential tests.
//!
//! Every read is guarded by a 10 s timeout, which only stops a hung test.
//! Every timed test runs on a frozen plane clock and calls `sync()` before
//! each `advance`, so a deadline falls due only where the test moves time.

use std::time::{Duration, SystemTime};

use mintswarm_proto::check::Receive;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::plane::{AttemptState, FakePlane, Restart, SeededLease};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{
    ArtefactPut, AttemptOutcome, AttemptOutcomeKind, Claim, ClaimRefusalReason, ConnectRequest,
    Directive, DirectiveDisposition, DirectiveReceipt, EventBatch, GoAwayReason, Heartbeat,
    HeartbeatAck, HeldAttempt, Hello, HelloAccepted, HelloRejectionStatus, HelloRepository,
    LoadSummary, PlaneAttemptState, Progress, Reauthenticate, RecordPut, RegisterRequest,
    RunnerEvent, RunnerMode, RunnerState, StatBlobsRequest, Warning, claim_result, connect_request,
    connect_response, directive, hello_ack, lease_state, progress, runner_event,
};
use tokio::sync::mpsc::{self, UnboundedSender};
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::{Code, Status, Streaming};

use super::{
    Client, PUBLIC_KEY, RunningFakePlane, TOKEN, authenticate, bearer, claims, definitions, hex,
    memory_store, plane, put, register, register_request, repository, settings, sha256_hex, sign,
};

use connect_response::Body as Down;

// A non-root module's path attribute resolves next to its file.
#[path = "assignment.rs"]
mod assignment;

/// The longest a test waits for one message before it fails as hung.
const HANG_GUARD: Duration = Duration::from_secs(10);

/// A well-formed capabilities digest.
const DIGEST: &str = "1111111111111111111111111111111111111111111111111111111111111111";

/// The outbox epoch most tests use.
const EPOCH: &str = "epoch-a";

/// A started fake with one registered runner.
struct Fixture {
    running: RunningFakePlane,
    client: Client,
    runner_id: String,
    audience: String,
}

async fn fixture(plane: FakePlane) -> Fixture {
    let (running, mut client) = super::start(plane).await;
    let registered = register(&mut client).await;
    Fixture {
        running,
        client,
        runner_id: registered.runner_id,
        audience: registered.audience,
    }
}

impl Fixture {
    /// A fresh access token for the runner.
    async fn token(&mut self) -> String {
        let assertion = sign(&claims(&self.runner_id, &self.audience));
        let response = authenticate(&mut self.client, assertion).await.unwrap();
        response.access_token.unwrap().value
    }

    /// Opens a stream with a fresh token, without sending anything.
    async fn open(&mut self) -> Stream {
        let token = self.token().await;
        open(&mut self.client, &token).await
    }

    /// Opens a stream and has `hello` accepted on it.
    async fn accepted_with(&mut self, hello: Hello) -> (Stream, HelloAccepted) {
        let mut stream = self.open().await;
        let accepted = stream.accept(hello).await;
        (stream, accepted)
    }

    /// Opens a stream and has a `Hello` for [`EPOCH`] with an empty outbox
    /// accepted on it.
    async fn accepted(&mut self) -> Stream {
        self.accepted_with(hello(EPOCH, 0, 0)).await.0
    }

    /// Registers a second runner on the same plane and returns its fixture
    /// parts: its id and a stream with an accepted `Hello`.
    async fn second_runner(&mut self) -> (String, Stream) {
        let registered = register(&mut self.client).await;
        let assertion = sign(&claims(&registered.runner_id, &registered.audience));
        let token = authenticate(&mut self.client, assertion)
            .await
            .unwrap()
            .access_token
            .unwrap()
            .value;
        let mut stream = open(&mut self.client, &token).await;
        stream.accept(hello(EPOCH, 0, 0)).await;
        (registered.runner_id, stream)
    }

    fn seed(&self, attempt_id: &str, lease_epoch: u64, outbox_epoch: Option<&str>) {
        self.running.seed_lease(SeededLease {
            runner_id: self.runner_id.clone(),
            job_id: "job-1".to_owned(),
            attempt_id: attempt_id.to_owned(),
            lease_epoch,
            state: PlaneAttemptState::Started,
            expires_at: None,
            outbox_epoch: outbox_epoch.map(str::to_owned),
        });
    }
}

/// One `Connect` stream as the runner holds it.
struct Stream {
    requests: UnboundedSender<ConnectRequest>,
    responses: Streaming<mintswarm_proto::runner::v1::ConnectResponse>,
    heartbeats: u64,
}

async fn open(client: &mut Client, token: &str) -> Stream {
    let (requests, received) = mpsc::unbounded_channel();
    let responses = client
        .connect(bearer(UnboundedReceiverStream::new(received), token))
        .await
        .unwrap()
        .into_inner();
    Stream {
        requests,
        responses,
        heartbeats: 0,
    }
}

impl Stream {
    fn send(&self, body: connect_request::Body) {
        self.send_raw(ConnectRequest { body: Some(body) });
    }

    /// Sends `request`; on a stream the fake has already closed, the request
    /// is lost, as on a real connection.
    fn send_raw(&self, request: ConnectRequest) {
        let _ = self.requests.send(request);
    }

    /// The next message, receive-checked; `Ok(None)` when the stream ended
    /// with OK.
    async fn next(&mut self) -> Result<Option<Down>, Status> {
        let message = tokio::time::timeout(HANG_GUARD, self.responses.message())
            .await
            .expect("the fake answered within the hang guard")?;
        Ok(message.map(|message| message.receive().unwrap().body.unwrap()))
    }

    /// The next message, which must be there.
    async fn body(&mut self) -> Down {
        self.next().await.unwrap().unwrap()
    }

    /// Asserts that the stream ends with OK.
    async fn ends_ok(&mut self) {
        assert_eq!(self.next().await.unwrap(), None);
    }

    /// The status code the stream ends with.
    async fn ends_with(&mut self) -> Code {
        match self.next().await {
            Err(status) => status.code(),
            Ok(other) => panic!("expected the stream to end with an error, got {other:?}"),
        }
    }

    async fn hello_ack(&mut self, hello: Hello) -> hello_ack::Result {
        self.send(connect_request::Body::Hello(hello));
        match self.body().await {
            Down::HelloAck(ack) => ack.result.unwrap(),
            other => panic!("expected a HelloAck, got {other:?}"),
        }
    }

    async fn accept(&mut self, hello: Hello) -> HelloAccepted {
        match self.hello_ack(hello).await {
            hello_ack::Result::Accepted(accepted) => accepted,
            other => panic!("expected an accepted HelloAck, got {other:?}"),
        }
    }

    /// Sends a heartbeat listing `held` and returns its answer, which must be
    /// the next message.
    async fn heartbeat(&mut self, held: Vec<HeldAttempt>) -> HeartbeatAck {
        self.heartbeats += 1;
        self.send(connect_request::Body::Heartbeat(Heartbeat {
            state: RunnerState::Online.into(),
            workers_free: 1,
            workers_total: 1,
            load: Some(LoadSummary::default()),
            held,
            last_seq: self.heartbeats,
            capabilities_digest: DIGEST.to_owned(),
            ..Heartbeat::default()
        }));
        match self.body().await {
            Down::HeartbeatAck(ack) => ack,
            other => panic!("expected a HeartbeatAck, got {other:?}"),
        }
    }

    /// A heartbeat round trip: everything sent before it has been handled,
    /// and nothing was queued before its answer.
    async fn sync(&mut self) {
        self.heartbeat(Vec::new()).await;
    }

    fn events(&self, events: Vec<RunnerEvent>) {
        self.send(connect_request::Body::Events(EventBatch { events }));
    }

    async fn ack(&mut self) -> u64 {
        match self.body().await {
            Down::Ack(ack) => ack.seq,
            other => panic!("expected an Ack, got {other:?}"),
        }
    }
}

fn hello(epoch: &str, first_unacked_seq: u64, last_seq: u64) -> Hello {
    Hello {
        runner_version: "0.1.0".to_owned(),
        features: vec!["need_blobs".to_owned(), "progress_events".to_owned()],
        outbox_epoch: epoch.to_owned(),
        first_unacked_seq,
        last_seq,
        mode: RunnerMode::Worker.into(),
        ..Hello::default()
    }
}

fn now() -> Option<Timestamp> {
    Some(SystemTime::now().into())
}

/// A runner-level warning at `seq`.
fn warning(seq: u64) -> RunnerEvent {
    RunnerEvent {
        seq,
        at: now(),
        body: Some(runner_event::Body::Warning(Warning {
            message: format!("warning {seq}"),
        })),
        ..RunnerEvent::default()
    }
}

fn warnings(seqs: std::ops::RangeInclusive<u64>) -> Vec<RunnerEvent> {
    seqs.map(warning).collect()
}

/// A job event at `seq` fenced by `(attempt_id, lease_epoch)`.
fn job_event(
    seq: u64,
    attempt_id: &str,
    lease_epoch: u64,
    body: runner_event::Body,
) -> RunnerEvent {
    RunnerEvent {
        seq,
        at: now(),
        job_id: "job-1".to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_epoch,
        body: Some(body),
    }
}

fn progress(seq: u64, attempt_id: &str, lease_epoch: u64) -> RunnerEvent {
    let body = runner_event::Body::Progress(Progress {
        event: Some(progress::Event::Compaction(progress::Compaction {})),
    });
    job_event(seq, attempt_id, lease_epoch, body)
}

/// A runner-level record notice at `seq` naming the blob of `bytes`.
fn record(seq: u64, bytes: &[u8]) -> RunnerEvent {
    RunnerEvent {
        seq,
        at: now(),
        body: Some(runner_event::Body::Record(RecordPut {
            kind: "floor".to_owned(),
            version: 1,
            sha256: sha256_hex(bytes),
            size: bytes.len() as u64,
        })),
        ..RunnerEvent::default()
    }
}

fn receipt(seq: u64, directive_id: &str) -> RunnerEvent {
    RunnerEvent {
        seq,
        at: now(),
        body: Some(runner_event::Body::Receipt(DirectiveReceipt {
            directive_id: directive_id.to_owned(),
            disposition: DirectiveDisposition::AppliedInSession.into(),
            detail: String::new(),
        })),
        ..RunnerEvent::default()
    }
}

fn drain() -> directive::Kind {
    directive::Kind::Drain(directive::Drain { deadline: None })
}

fn directive_ids(directives: &[Directive]) -> Vec<&str> {
    directives
        .iter()
        .map(|directive| directive.directive_id.as_str())
        .collect()
}

fn claim(request_id: &str) -> connect_request::Body {
    connect_request::Body::Claim(Claim {
        request_id: request_id.to_owned(),
        slots: 1,
    })
}

fn go_away(body: Down) -> GoAwayReason {
    match body {
        Down::GoAway(go_away) => go_away.reason(),
        other => panic!("expected a GoAway, got {other:?}"),
    }
}

#[tokio::test]
async fn first_message_not_hello_is_failed_precondition() {
    let mut fake = fixture(plane()).await;

    let mut stream = fake.open().await;
    stream.send(claim("claim-1"));
    assert_eq!(
        stream.ends_with().await,
        Code::FailedPrecondition,
        "a claim"
    );

    let mut stream = fake.open().await;
    stream.send_raw(ConnectRequest { body: None });
    assert_eq!(
        stream.ends_with().await,
        Code::FailedPrecondition,
        "a body-less envelope"
    );

    assert_eq!(fake.running.counters().refused, 2);
}

#[tokio::test]
async fn second_hello_is_failed_precondition() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;

    stream.send(connect_request::Body::Hello(hello(EPOCH, 0, 0)));

    assert_eq!(stream.ends_with().await, Code::FailedPrecondition);
}

#[tokio::test]
async fn second_stream_supersedes_the_first() {
    let mut fake = fixture(plane()).await;
    let mut first = fake.accepted().await;
    assert_eq!(fake.running.superseded(&fake.runner_id), 0);

    let mut second = fake.accepted().await;

    assert_eq!(go_away(first.body().await), GoAwayReason::Superseded);
    first.ends_ok().await;
    second.sync().await;
    assert_eq!(fake.running.superseded(&fake.runner_id), 1);
}

#[tokio::test]
async fn superseded_stream_sending_after_supersession_ends_with_goaway() {
    let mut fake = fixture(plane()).await;
    let mut first = fake.accepted().await;
    let _second = fake.accepted().await;

    first.send(connect_request::Body::Heartbeat(Heartbeat {
        state: RunnerState::Online.into(),
        load: Some(LoadSummary::default()),
        capabilities_digest: DIGEST.to_owned(),
        ..Heartbeat::default()
    }));

    assert_eq!(go_away(first.body().await), GoAwayReason::Superseded);
    first.ends_ok().await;
}

#[tokio::test]
async fn rejected_hello_does_not_supersede() {
    let mut fake = fixture(plane()).await;
    let mut first = fake.accepted().await;
    let mut second = fake.open().await;
    let mut foreign = hello(EPOCH, 0, 0);
    foreign.repositories.push(HelloRepository {
        repo_key: "other".to_owned(),
        remote: "git@github.com:o/other.git".to_owned(),
        work_branch_head: String::new(),
    });

    let hello_ack::Result::Rejected(rejected) = second.hello_ack(foreign).await else {
        panic!("the Hello was not rejected");
    };

    assert_eq!(rejected.status(), HelloRejectionStatus::RepositoryMismatch);
    second.ends_ok().await;
    first.sync().await;
}

#[tokio::test]
async fn hello_below_the_minimum_minor_is_upgrade_required() {
    // `Register` refuses a minor below the minimum too, so the runner
    // registers at the minimum and speaks a lower minor only at `Hello`.
    let (running, mut client) = super::start(plane().min_protocol_minor(2)).await;
    let request = RegisterRequest {
        protocol_minor: 2,
        ..register_request(TOKEN, hex(PUBLIC_KEY))
    };
    let registered = client
        .register(request)
        .await
        .unwrap()
        .into_inner()
        .receive()
        .unwrap();
    let mut fake = Fixture {
        running,
        client,
        runner_id: registered.runner_id,
        audience: registered.audience,
    };
    let mut stream = fake.open().await;

    let hello_ack::Result::Rejected(rejected) = stream.hello_ack(hello(EPOCH, 0, 0)).await else {
        panic!("the Hello was not rejected");
    };

    assert_eq!(rejected.status(), HelloRejectionStatus::UpgradeRequired);
    assert_eq!(rejected.min_protocol_minor, 2);
    stream.ends_ok().await;
}

#[tokio::test]
async fn hello_accepted_carries_the_session_terms() {
    let mut fake = fixture(plane().claim_wait_seconds(7)).await;

    let (_stream, accepted) = fake.accepted_with(hello(EPOCH, 0, 0)).await;

    assert!(accepted.session_id.starts_with("session-"));
    assert_eq!(accepted.features, vec!["need_blobs", "progress_events"]);
    assert_eq!(accepted.limits.unwrap().claim_wait_seconds, 7);
    assert_eq!(accepted.timings.unwrap().lease_seconds, 60);
    assert_eq!(accepted.repositories, vec![repository()]);
    assert_eq!(accepted.acked_seq, 0);
    assert_eq!(accepted.memory_store, None);
    assert_eq!(accepted.definitions, None);
    assert_eq!(accepted.settings, None);
}

#[tokio::test]
async fn hello_accepted_carries_the_seeded_memory_store() {
    let mut fake = fixture(plane().memory_store(memory_store())).await;

    let (_stream, accepted) = fake.accepted_with(hello(EPOCH, 0, 0)).await;

    assert_eq!(accepted.memory_store, Some(memory_store()));
}

#[tokio::test]
async fn hello_accepted_carries_the_seeded_locations() {
    let mut fake = fixture(plane().definitions(definitions()).settings(settings())).await;

    let (_stream, accepted) = fake.accepted_with(hello(EPOCH, 0, 0)).await;

    assert_eq!(accepted.definitions, Some(definitions()));
    assert_eq!(accepted.settings, Some(settings()));
}

#[tokio::test]
async fn events_are_acked_cumulatively() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;

    stream.events(warnings(1..=3));
    assert_eq!(stream.ack().await, 3);
    stream.events(warnings(4..=5));
    assert_eq!(stream.ack().await, 5);

    let seqs: Vec<u64> = fake
        .running
        .events(&fake.runner_id)
        .iter()
        .map(|stored| stored.seq)
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn duplicates_are_dropped() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;
    stream.events(warnings(1..=5));
    assert_eq!(stream.ack().await, 5);

    stream.events(warnings(2..=5));

    assert_eq!(stream.ack().await, 5);
    assert_eq!(fake.running.events(&fake.runner_id).len(), 5);
    assert_eq!(fake.running.counters().duplicates, 4);

    let (mut renewed, accepted) = fake.accepted_with(hello("epoch-b", 1, 5)).await;
    assert_eq!(accepted.acked_seq, 0);
    renewed.events(warnings(1..=5));
    assert_eq!(renewed.ack().await, 5);
    let events = fake.running.events(&fake.runner_id);
    assert_eq!(events.len(), 10);
    assert!(
        events[5..]
            .iter()
            .all(|stored| stored.outbox_epoch == "epoch-b")
    );
    assert_eq!(fake.running.counters().duplicates, 4);
}

#[tokio::test]
async fn gap_gets_resend() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;
    stream.events(warnings(1..=3));
    assert_eq!(stream.ack().await, 3);

    stream.events(vec![warning(5)]);

    match stream.body().await {
        Down::Resend(resend) => assert_eq!(resend.from, 4),
        other => panic!("expected a Resend, got {other:?}"),
    }
    stream.sync().await;
    assert_eq!(fake.running.events(&fake.runner_id).len(), 3);
}

#[tokio::test]
async fn stale_fence_is_acked_and_fenced() {
    let mut fake = fixture(plane()).await;
    fake.seed("attempt-1", 2, None);
    fake.seed("attempt-2", 1, None);
    assert!(fake.running.revoke_lease("attempt-2"));
    let mut stream = fake.accepted().await;
    let outcome = runner_event::Body::Outcome(AttemptOutcome {
        kind: AttemptOutcomeKind::Succeeded.into(),
        reason: String::new(),
        head: None,
    });

    stream.events(vec![
        progress(1, "attempt-1", 1),
        progress(2, "attempt-2", 1),
        progress(3, "attempt-1", 2),
        job_event(4, "attempt-1", 2, outcome),
        progress(5, "attempt-1", 2),
        warning(6),
    ]);

    assert_eq!(stream.ack().await, 6);
    let fenced: Vec<bool> = fake
        .running
        .events(&fake.runner_id)
        .iter()
        .map(|stored| stored.fenced)
        .collect();
    assert_eq!(fenced, vec![true, true, false, false, false, false]);
    let attempt = fake.running.attempt("attempt-1").unwrap();
    assert_eq!(attempt.state, AttemptState::Finished);
    let revoked = fake.running.attempt("attempt-2").unwrap();
    assert_eq!(revoked.state, AttemptState::Revoked);
}

#[tokio::test]
async fn missing_blob_gets_need_blobs() {
    let mut fake = fixture(plane()).await;
    let token = fake.token().await;
    let mut stream = fake.accepted().await;
    let bytes = b"a record";

    stream.events(vec![record(1, bytes)]);

    match stream.body().await {
        Down::NeedBlobs(need) => {
            assert_eq!(need.seq, 1);
            assert_eq!(need.sha256, vec![sha256_hex(bytes)]);
        }
        other => panic!("expected NeedBlobs, got {other:?}"),
    }
    stream.sync().await;
    assert!(fake.running.events(&fake.runner_id).is_empty());

    put(&mut fake.client, &token, bytes).await.unwrap();

    assert_eq!(stream.ack().await, 1);
    assert_eq!(fake.running.events(&fake.runner_id).len(), 1);
}

#[tokio::test]
async fn missing_artefact_blob_discards_the_rest_of_the_batch() {
    let mut fake = fixture(plane()).await;
    let token = fake.token().await;
    let mut stream = fake.accepted().await;
    let bytes = b"an artefact";
    let artefact = RunnerEvent {
        seq: 1,
        at: now(),
        job_id: "job-1".to_owned(),
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 1,
        body: Some(runner_event::Body::Artefact(ArtefactPut {
            name: "plan".to_owned(),
            revision: 1,
            sha256: sha256_hex(bytes),
            size: bytes.len() as u64,
        })),
    };

    stream.events(vec![artefact, warning(2)]);
    assert!(matches!(stream.body().await, Down::NeedBlobs(_)));
    put(&mut fake.client, &token, bytes).await.unwrap();

    assert_eq!(stream.ack().await, 1);
    match stream.body().await {
        Down::Resend(resend) => assert_eq!(resend.from, 2),
        other => panic!("expected a Resend, got {other:?}"),
    }
}

#[tokio::test]
async fn resent_held_seq_is_reevaluated() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;
    stream.events(vec![record(1, b"never uploaded")]);
    assert!(matches!(stream.body().await, Down::NeedBlobs(_)));

    stream.events(vec![record(1, b"never uploaded")]);

    match stream.body().await {
        Down::NeedBlobs(need) => assert_eq!(need.seq, 1),
        other => panic!("expected NeedBlobs again, got {other:?}"),
    }
    stream.sync().await;
    assert_eq!(fake.running.counters().duplicates, 0);
}

#[tokio::test]
async fn blob_uploaded_between_streams_releases_the_hold() {
    let mut fake = fixture(plane()).await;
    let token = fake.token().await;
    let mut stream = fake.accepted().await;
    let bytes = b"a record uploaded later";
    stream.events(vec![record(1, bytes)]);
    assert!(matches!(stream.body().await, Down::NeedBlobs(_)));
    fake.running.drop_stream(&fake.runner_id);
    assert_eq!(stream.ends_with().await, Code::Unavailable);

    put(&mut fake.client, &token, bytes).await.unwrap();
    assert_eq!(fake.running.events(&fake.runner_id).len(), 1);

    let (mut renewed, accepted) = fake.accepted_with(hello(EPOCH, 1, 1)).await;
    assert_eq!(accepted.acked_seq, 0);
    renewed.events(vec![record(1, bytes)]);
    assert_eq!(renewed.ack().await, 1);
    assert_eq!(fake.running.events(&fake.runner_id).len(), 1);
}

#[tokio::test]
async fn hold_without_need_blobs_is_silent() {
    let mut fake = fixture(plane()).await;
    let token = fake.token().await;
    let mut plain = hello(EPOCH, 0, 0);
    plain.features.clear();
    let (mut stream, accepted) = fake.accepted_with(plain).await;
    assert!(accepted.features.is_empty());
    let bytes = b"a record without need_blobs";

    stream.events(vec![record(1, bytes)]);
    stream.sync().await;
    put(&mut fake.client, &token, bytes).await.unwrap();

    assert_eq!(stream.ack().await, 1);
}

#[tokio::test]
async fn claim_waits_then_no_work() {
    let mut fake = fixture(plane().frozen_clock()).await;
    let mut stream = fake.accepted().await;

    stream.send(claim("claim-1"));
    stream.sync().await;
    fake.running.advance(Duration::from_secs(29)).await;
    stream.sync().await;
    fake.running.advance(Duration::from_secs(1)).await;

    match stream.body().await {
        Down::ClaimResult(result) => {
            assert_eq!(result.request_id, "claim-1");
            assert!(matches!(
                result.result,
                Some(claim_result::Result::NoWork(_))
            ));
        }
        other => panic!("expected a ClaimResult, got {other:?}"),
    }
}

#[tokio::test]
async fn observer_claim_is_refused() {
    let mut fake = fixture(plane().frozen_clock()).await;
    let mut observer = hello(EPOCH, 0, 0);
    observer.mode = RunnerMode::Observer.into();
    let (mut stream, _) = fake.accepted_with(observer).await;

    stream.send(claim("claim-1"));

    match stream.body().await {
        Down::ClaimResult(result) => match result.result {
            Some(claim_result::Result::Refused(refused)) => {
                assert_eq!(refused.reason(), ClaimRefusalReason::Observer);
            }
            other => panic!("expected a refusal, got {other:?}"),
        },
        other => panic!("expected a ClaimResult, got {other:?}"),
    }
}

#[tokio::test]
async fn heartbeat_renews_current_leases_and_revokes_the_rest() {
    let mut fake = fixture(plane().frozen_clock()).await;
    fake.seed("attempt-1", 1, None);
    let mut stream = fake.accepted().await;
    let held = |attempt_id: &str, lease_epoch| HeldAttempt {
        attempt_id: attempt_id.to_owned(),
        lease_epoch,
        phase: "running".to_owned(),
    };

    let ack = stream
        .heartbeat(vec![
            held("attempt-1", 1),
            held("attempt-1", 2),
            held("attempt-9", 1),
        ])
        .await;

    let now = fake.running.now();
    assert_eq!(ack.plane_time, Some(now.into()));
    assert!(!ack.resend_capabilities);
    let renewed = Timestamp::from(now + Duration::from_secs(60));
    assert_eq!(
        ack.leases[0].state,
        Some(lease_state::State::ExpiresAt(renewed))
    );
    for lease in &ack.leases[1..] {
        assert!(matches!(lease.state, Some(lease_state::State::Revoked(_))));
    }

    fake.running.revoke_lease("attempt-1");
    let ack = stream.heartbeat(vec![held("attempt-1", 1)]).await;
    assert!(matches!(
        ack.leases[0].state,
        Some(lease_state::State::Revoked(_))
    ));
}

#[tokio::test]
async fn directive_reaches_live_stream_at_once() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;

    let id = fake.running.issue_directive(&fake.runner_id, drain());

    match stream.body().await {
        Down::Directive(directive) => assert_eq!(directive.directive_id, id),
        other => panic!("expected a Directive, got {other:?}"),
    }
}

#[tokio::test]
async fn directive_is_pending_until_receipt() {
    let mut fake = fixture(plane()).await;
    let id = fake.running.issue_directive(&fake.runner_id, drain());

    let (mut stream, accepted) = fake.accepted_with(hello(EPOCH, 0, 0)).await;
    assert_eq!(
        directive_ids(&accepted.pending_directives),
        vec![id.as_str()]
    );

    let (_other_runner, mut other) = fake.second_runner().await;
    other.events(vec![receipt(1, &id)]);
    assert_eq!(other.ack().await, 1);
    assert_eq!(
        directive_ids(&fake.running.pending_directives(&fake.runner_id)),
        vec![id.as_str()]
    );

    stream.events(vec![receipt(1, &id)]);
    assert_eq!(stream.ack().await, 1);

    let (_stream, accepted) = fake.accepted_with(hello(EPOCH, 2, 1)).await;
    assert!(accepted.pending_directives.is_empty());
}

#[tokio::test]
async fn new_outbox_epoch_marks_attempts_lost() {
    let mut fake = fixture(plane()).await;
    fake.seed("attempt-1", 1, Some("epoch-a"));

    let (_stream, accepted) = fake.accepted_with(hello("epoch-b", 0, 0)).await;

    assert!(accepted.held_attempts.is_empty());
    assert_eq!(
        fake.running.attempt("attempt-1").unwrap().state,
        AttemptState::Lost
    );

    let mut same = fixture(plane()).await;
    same.seed("attempt-1", 1, Some("epoch-a"));
    let (_stream, accepted) = same.accepted_with(hello("epoch-a", 0, 0)).await;
    assert_eq!(accepted.held_attempts.len(), 1);
    assert_eq!(
        accepted.held_attempts[0].state(),
        PlaneAttemptState::Started
    );

    let mut unrecorded = fixture(plane()).await;
    unrecorded.seed("attempt-1", 1, None);
    let (_stream, accepted) = unrecorded.accepted_with(hello("epoch-z", 0, 0)).await;
    assert_eq!(accepted.held_attempts.len(), 1);
}

#[tokio::test]
async fn failed_receive_check_is_counted_and_refused() {
    let mut fake = fixture(plane()).await;
    let partial_fence = RunnerEvent {
        job_id: "job-1".to_owned(),
        attempt_id: "attempt-1".to_owned(),
        ..warning(1)
    };
    let cases = [
        ("a claim without request_id", claim("")),
        (
            "an empty batch",
            connect_request::Body::Events(EventBatch { events: Vec::new() }),
        ),
        (
            "a heartbeat without load",
            connect_request::Body::Heartbeat(Heartbeat {
                state: RunnerState::Online.into(),
                capabilities_digest: DIGEST.to_owned(),
                ..Heartbeat::default()
            }),
        ),
        (
            "a warning with a partial fence",
            connect_request::Body::Events(EventBatch {
                events: vec![partial_fence],
            }),
        ),
    ];

    for (index, (case, body)) in cases.into_iter().enumerate() {
        let mut stream = fake.accepted().await;
        stream.send(body);
        assert_eq!(stream.ends_with().await, Code::FailedPrecondition, "{case}");
        assert_eq!(
            fake.running.counters().refused,
            index as u64 + 1,
            "{case} is counted"
        );
    }
    fake.accepted().await.sync().await;
}

#[tokio::test]
async fn no_body_is_ignored_and_counted() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;

    stream.send_raw(ConnectRequest { body: None });

    stream.sync().await;
    assert_eq!(fake.running.counters().ignored, 1);
    assert_eq!(fake.running.counters().refused, 0);
}

#[tokio::test]
async fn reauthenticate_replaces_the_token_or_closes_the_stream() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;
    let token = fake.token().await;

    stream.send(connect_request::Body::Reauthenticate(Reauthenticate {
        access_token: Some(Secret { value: token }),
    }));
    match stream.body().await {
        Down::Reauthenticated(reauthenticated) => assert!(reauthenticated.expires_at.is_some()),
        other => panic!("expected Reauthenticated, got {other:?}"),
    }

    stream.send(connect_request::Body::Reauthenticate(Reauthenticate {
        access_token: Some(Secret {
            value: "fake-access-unknown".to_owned(),
        }),
    }));
    assert_eq!(stream.ends_with().await, Code::Unauthenticated);
}

#[tokio::test]
async fn expired_token_gets_goaway() {
    let mut fake = fixture(plane().frozen_clock()).await;
    let mut stream = fake.accepted().await;

    stream.sync().await;
    fake.running.advance(Duration::from_secs(59 * 60)).await;
    stream.sync().await;
    fake.running.advance(Duration::from_secs(2 * 60)).await;

    assert_eq!(go_away(stream.body().await), GoAwayReason::TokenExpired);
    stream.ends_ok().await;
}

#[tokio::test]
async fn drop_stream_ends_with_bare_unavailable() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;

    fake.running.drop_stream(&fake.runner_id);

    assert_eq!(stream.ends_with().await, Code::Unavailable);
}

#[tokio::test]
async fn delayed_ack_is_released_by_advance() {
    let mut fake = fixture(plane().frozen_clock()).await;
    let mut stream = fake.accepted().await;
    fake.running
        .delay_acks(&fake.runner_id, Duration::from_secs(10));

    stream.events(vec![warning(1)]);
    stream.sync().await;
    fake.running.advance(Duration::from_secs(10)).await;

    assert_eq!(stream.ack().await, 1);
}

#[tokio::test]
async fn withheld_acks_survive_a_reconnect() {
    let mut fake = fixture(plane()).await;
    let mut stream = fake.accepted().await;
    stream.events(warnings(1..=5));
    assert_eq!(stream.ack().await, 5);
    fake.running.withhold_acks(&fake.runner_id);
    stream.events(warnings(6..=8));
    stream.sync().await;

    let (mut renewed, accepted) = fake.accepted_with(hello(EPOCH, 6, 8)).await;
    assert_eq!(accepted.acked_seq, 5);
    renewed.events(warnings(6..=8));

    assert_eq!(renewed.ack().await, 8);
    assert_eq!(fake.running.events(&fake.runner_id).len(), 8);
    assert_eq!(fake.running.counters().duplicates, 3);
}

#[tokio::test]
async fn restart_with_state_ends_every_stream_and_extends_leases() {
    let mut fake = fixture(plane().frozen_clock()).await;
    fake.seed("attempt-1", 1, None);
    let mut accepted = fake.accepted().await;
    let mut silent = fake.open().await;

    fake.running.restart(Restart::WithState);

    for stream in [&mut accepted, &mut silent] {
        assert_eq!(go_away(stream.body().await), GoAwayReason::Shutdown);
        assert_eq!(stream.ends_with().await, Code::Unavailable);
    }
    let grace = fake.running.now() + Duration::from_secs(120);
    assert!(fake.running.attempt("attempt-1").unwrap().expires_at >= grace);
    let (_stream, renewed) = fake.accepted_with(hello(EPOCH, 0, 0)).await;
    assert_eq!(renewed.held_attempts.len(), 1);
}

/// Acks seqs 1 to 5, restarts without state, and checks that a `Hello` with
/// `first_unacked_seq` and `last_seq` makes seq 6 the next seq.
async fn restart_without_state_case(first_unacked_seq: u64, last_seq: u64) {
    let mut fake = fixture(plane()).await;
    fake.seed("attempt-1", 1, None);
    let mut stream = fake.accepted().await;
    stream.events(warnings(1..=5));
    assert_eq!(stream.ack().await, 5);

    fake.running.restart(Restart::WithoutState);
    assert_eq!(go_away(stream.body().await), GoAwayReason::Shutdown);
    assert_eq!(stream.ends_with().await, Code::Unavailable);
    assert!(fake.running.events(&fake.runner_id).is_empty());
    assert!(fake.running.attempt("attempt-1").is_none());

    let (mut renewed, accepted) = fake
        .accepted_with(hello(EPOCH, first_unacked_seq, last_seq))
        .await;
    assert_eq!(accepted.acked_seq, 5);
    renewed.events(vec![warning(6)]);
    assert_eq!(renewed.ack().await, 6);
    renewed.sync().await;
    assert_eq!(fake.running.events(&fake.runner_id).len(), 1);
}

#[tokio::test]
async fn restart_without_state_seeds_from_first_unacked_seq() {
    restart_without_state_case(6, 5).await;
}

#[tokio::test]
async fn restart_without_state_seeds_from_last_seq() {
    restart_without_state_case(0, 5).await;
}

#[tokio::test]
async fn lose_uncommitted_blobs_keeps_the_named_ones() {
    let mut fake = fixture(plane()).await;
    let token = fake.token().await;
    let mut stream = fake.accepted().await;
    let committed = b"a committed record";
    let loose = b"an uncommitted blob";
    put(&mut fake.client, &token, committed).await.unwrap();
    put(&mut fake.client, &token, loose).await.unwrap();
    stream.events(vec![record(1, committed)]);
    assert_eq!(stream.ack().await, 1);

    assert_eq!(fake.running.lose_uncommitted_blobs(), 1);

    let request = StatBlobsRequest {
        sha256: vec![sha256_hex(committed), sha256_hex(loose)],
    };
    let missing = fake
        .client
        .stat_blobs(bearer(request, &token))
        .await
        .unwrap()
        .into_inner()
        .missing;
    assert_eq!(missing, vec![sha256_hex(loose)]);
}
