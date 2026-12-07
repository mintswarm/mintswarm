#![cfg(test)]
//! The fake runner against the fake plane and against a scripted stub plane:
//! stop and resume with the state kept or discarded, the negotiated
//! features, claims, the receive checks on what it receives, directives
//! during a paused upload, and the in-stream token refresh.
//!
//! Every plane runs on a frozen clock, and time moves only through
//! `driver::advance_time`; every wait is bounded by `WAIT_TIMEOUT`.

use std::net::Ipv4Addr;
use std::time::{Duration, SystemTime};

use mintswarm_proto::check::Rule;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::driver::{WAIT_TIMEOUT, advance_time};
use mintswarm_proto::fakes::plane::{
    AttemptState, DEFAULT_CLAIM_WAIT_SECONDS, FakePlane, NEED_BLOBS, RunningFakePlane, SeededLease,
};
use mintswarm_proto::fakes::runner::{
    FakeRunner, LogEntry, PROTOCOL_MINOR, RunnerError, RunnerKey, ScenarioClock, StopMode,
    UploadPause,
};
use mintswarm_proto::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use mintswarm_proto::runner::v1::{
    AuthenticateRequest, AuthenticateResponse, ConnectRequest, ConnectResponse, Directive,
    GetBlobRequest, GetBlobResponse, HeartbeatAck, HelloAccepted, HelloAck, MemoryStoreLocation,
    PlaneAttemptState, ProjectRepository, PutBlobRequest, PutBlobResponse, RegisterRequest,
    RegisterResponse, SessionLimits, SessionTimings, StatBlobsRequest, StatBlobsResponse,
    claim_result, connect_request, connect_response, directive, hello_ack, runner_event,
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
    assert!(runner.with_log(|log| log.iter().any(|entry| matches!(
        entry,
        LogEntry::Received(_, body)
            if matches!(body.as_ref(), connect_response::Body::Reauthenticated(_))
    ))));
    assert_eq!(runner.session_id(), Some(accepted.session_id));
    runner.heartbeat().await.unwrap();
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
