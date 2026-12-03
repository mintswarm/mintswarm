//! The wire receive checks: a valid instance of each received `runner/v1`
//! message is accepted unchanged, each rule gives its typed error naming the
//! message, the field and the rule, and no default instance panics.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_proto::check::{Receive, ReceiveError, Rule};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use mintswarm_proto::opentelemetry::proto::collector::trace::v1::ExportTraceServiceRequest;
use mintswarm_proto::prost_types::{Duration, Timestamp};
use mintswarm_proto::runner::v1::{
    Ack, ArtefactKind, ArtefactPut, Assignment, AttemptOutcome, AttemptOutcomeKind,
    AttemptStartFailed, AttemptStartFailedReason, AttemptStarted, AttemptSuspended,
    AuthenticateRequest, AuthenticateResponse, BlobPurpose, CancelClaim, CapabilitiesUpdate,
    Checkpoint, CheckpointFile, Claim, ClaimRefusalReason, ClaimRefused, ClaimResult,
    ConnectRequest, ConnectResponse, Directive, DirectiveDisposition, DirectiveReceipt, EventBatch,
    Facts, GateResult, GetBlobHeader, GetBlobRequest, GetBlobResponse, GoAway, GoAwayReason,
    Goodbye, GoodbyeReason, Harness, Heartbeat, HeartbeatAck, HeldAttempt, Hello, HelloAccepted,
    HelloAck, HelloRejected, HelloRejectionStatus, HelloRepository, InputFile, Lease, LeaseState,
    LoadSummary, NeedBlobs, NoWork, PlaneAttemptState, PlaneHeldAttempt, ProbeResult, Progress,
    ProjectRepository, PutBlobHeader, PutBlobRequest, PutBlobResponse, Reauthenticate,
    Reauthenticated, RecordPut, RegisterRequest, RegisterResponse, Repository, Resend, RunnerEvent,
    RunnerMode, RunnerState, SessionLimits, SessionTimings, StageJob, StageResult, StageStatus,
    StatBlobsRequest, StatBlobsResponse, StepJob, StepKind, SuspendReason, Telemetry, Usage,
    Warning, assignment, connect_request, connect_response, directive, get_blob_response,
    hello_ack, lease_state, probe_result, progress, put_blob_request, runner_event, usage,
};

const REQUEST: &str = "mintswarm.runner.v1.ConnectRequest";
const RESPONSE: &str = "mintswarm.runner.v1.ConnectResponse";

fn sha() -> String {
    "ab".repeat(32)
}

fn at() -> Option<Timestamp> {
    Some(Timestamp {
        seconds: 1_800_000_000,
        nanos: 0,
    })
}

fn secret(value: &str) -> Option<Secret> {
    Some(Secret {
        value: value.to_owned(),
    })
}

/// Asserts that `result` is refused with `message`, `field` and `rule`.
fn refused<M: std::fmt::Debug>(
    result: Result<M, ReceiveError>,
    message: &str,
    field: &str,
    rule: Rule,
) {
    let error = result.expect_err("the message is refused");
    assert_eq!(
        (error.message.as_str(), error.field.as_str(), &error.rule),
        (message, field, &rule),
        "{error}"
    );
}

/// Asserts that `message` is accepted unchanged.
fn accepted<M: Receive<Error = ReceiveError> + Clone + PartialEq + std::fmt::Debug>(message: M) {
    let received = message
        .clone()
        .receive()
        .unwrap_or_else(|error| panic!("{message:?} is accepted: {error}"));
    assert_eq!(received, message);
}

// Valid instances.

fn register_request() -> RegisterRequest {
    RegisterRequest {
        registration_token: secret("token"),
        public_key: vec![1, 2, 3],
        repositories: vec![store("app")],
        host: String::new(),
        os: String::new(),
        arch: String::new(),
        tags: Vec::new(),
        account: String::new(),
        workers_total: 2,
        runner_version: "0.1.0".to_owned(),
        protocol_minor: 0,
    }
}

fn authenticate_request() -> AuthenticateRequest {
    AuthenticateRequest {
        client_assertion_type: "urn:ietf:params:oauth:client-assertion-type:jwt-bearer".to_owned(),
        client_assertion: secret("jwt"),
    }
}

fn put_blob_header() -> PutBlobHeader {
    PutBlobHeader {
        sha256: sha(),
        size: 3,
        media_type: String::new(),
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        purpose: BlobPurpose::Outbox.into(),
    }
}

fn get_blob_request() -> GetBlobRequest {
    GetBlobRequest {
        sha256: sha(),
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        purpose: BlobPurpose::Checkpoint.into(),
    }
}

fn probe() -> ProbeResult {
    ProbeResult {
        id: "harness.claude".to_owned(),
        source: String::new(),
        observed_at: at(),
        result: Some(probe_result::Result::Known(probe_result::Known {
            version: Some("1.0".to_owned()),
            facts: BTreeMap::from([(
                "logged_in".to_owned(),
                probe_result::Fact {
                    value: Some(probe_result::fact::Value::Flag(true)),
                },
            )]),
        })),
    }
}

fn harness() -> Harness {
    Harness {
        id: "claude".to_owned(),
        version: String::new(),
        logged_in: true,
        credential_mode: String::new(),
        models: Vec::new(),
    }
}

fn held() -> HeldAttempt {
    HeldAttempt {
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        phase: String::new(),
    }
}

fn hello() -> Hello {
    Hello {
        runner_version: "0.1.0".to_owned(),
        protocol_minor: 0,
        features: Vec::new(),
        step_kinds: vec![StepKind::Prepare.into()],
        outbox_epoch: "e1".to_owned(),
        first_unacked_seq: 0,
        last_seq: 0,
        host: String::new(),
        os: String::new(),
        arch: String::new(),
        harnesses: vec![harness()],
        capabilities: vec![probe()],
        tags: Vec::new(),
        account: String::new(),
        workers_total: 1,
        repositories: vec![hello_store("app")],
        mode: RunnerMode::Worker.into(),
        held_attempts: vec![held()],
    }
}

fn register_response() -> RegisterResponse {
    RegisterResponse {
        runner_id: "r1".to_owned(),
        project: "mintswarm".to_owned(),
        default_tags: Vec::new(),
        audience: "plane".to_owned(),
        repositories: vec![project_repository("app")],
    }
}

fn store(repo_key: &str) -> Repository {
    Repository {
        repo_key: repo_key.to_owned(),
        remote: format!("git@github.com:o/{repo_key}.git"),
    }
}

fn hello_store(repo_key: &str) -> HelloRepository {
    HelloRepository {
        repo_key: repo_key.to_owned(),
        remote: format!("git@github.com:o/{repo_key}.git"),
        work_branch_head: String::new(),
    }
}

fn project_repository(repo_key: &str) -> ProjectRepository {
    ProjectRepository {
        repo_key: repo_key.to_owned(),
        remote: format!("git@github.com:o/{repo_key}.git"),
        work_branch: "develop".to_owned(),
    }
}

fn job_event(body: runner_event::Body) -> RunnerEvent {
    RunnerEvent {
        seq: 1,
        at: at(),
        job_id: "j1".to_owned(),
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        body: Some(body),
    }
}

fn runner_level(body: runner_event::Body) -> RunnerEvent {
    RunnerEvent {
        job_id: String::new(),
        attempt_id: String::new(),
        lease_epoch: 0,
        ..job_event(body)
    }
}

fn outcome(kind: i32) -> runner_event::Body {
    runner_event::Body::Outcome(AttemptOutcome {
        kind,
        reason: String::new(),
        head: None,
    })
}

fn warning() -> runner_event::Body {
    runner_event::Body::Warning(Warning {
        message: "low disk".to_owned(),
    })
}

fn stage_result() -> StageResult {
    StageResult {
        status: StageStatus::Complete.into(),
        artefact: ArtefactKind::Handoff.into(),
        outputs: Vec::new(),
        questions: Vec::new(),
        reason: String::new(),
        commit: None,
        pr_title: None,
        round: 1,
    }
}

fn events(events: Vec<RunnerEvent>) -> ConnectRequest {
    request(connect_request::Body::Events(EventBatch { events }))
}

fn request(body: connect_request::Body) -> ConnectRequest {
    ConnectRequest { body: Some(body) }
}

fn response(body: connect_response::Body) -> ConnectResponse {
    ConnectResponse { body: Some(body) }
}

fn every_event() -> Vec<RunnerEvent> {
    vec![
        job_event(runner_event::Body::Started(AttemptStarted {})),
        job_event(runner_event::Body::StartFailed(AttemptStartFailed {
            reason: AttemptStartFailedReason::Duplicate.into(),
            detail: String::new(),
        })),
        job_event(outcome(AttemptOutcomeKind::Succeeded.into())),
        job_event(runner_event::Body::Usage(Usage {
            cost: None,
            limits: Vec::new(),
            source: String::new(),
            observed_at: None,
        })),
        job_event(runner_event::Body::Progress(Progress {
            event: Some(progress::Event::GateFinished(progress::GateFinished {
                name: "rust-test".to_owned(),
                result: GateResult::Passed.into(),
            })),
        })),
        runner_level(warning()),
        job_event(warning()),
        runner_level(runner_event::Body::Record(RecordPut {
            kind: "floor".to_owned(),
            version: 1,
            sha256: sha(),
            size: 1,
        })),
        job_event(runner_event::Body::Artefact(artefact_put())),
        runner_level(runner_event::Body::Receipt(DirectiveReceipt {
            directive_id: "d1".to_owned(),
            disposition: DirectiveDisposition::AppliedInSession.into(),
            detail: String::new(),
        })),
        job_event(runner_event::Body::StageResult(stage_result())),
        job_event(runner_event::Body::Suspended(suspended())),
        job_event(runner_event::Body::Facts(Facts {
            spans: Some(ExportTraceServiceRequest::default()),
            logs: None,
        })),
    ]
}

fn checkpoint() -> Checkpoint {
    Checkpoint {
        attempt_id: "a0".to_owned(),
        wip_ref: "refs/mintswarm/wip/j1/a0".to_owned(),
        wip_commit: "cd".repeat(20),
        files: vec![CheckpointFile {
            path: "continuation.md".to_owned(),
            sha256: sha(),
            size: 1,
        }],
    }
}

/// A suspension whose checkpoint the event's attempt, `a1`, left.
fn suspended() -> AttemptSuspended {
    AttemptSuspended {
        reason: SuspendReason::Drain.into(),
        checkpoint: Some(Checkpoint {
            attempt_id: "a1".to_owned(),
            wip_ref: "refs/mintswarm/wip/j1/a1".to_owned(),
            ..checkpoint()
        }),
    }
}

fn input() -> InputFile {
    InputFile {
        path: "issue.md".to_owned(),
        sha256: sha(),
    }
}

fn lease() -> Option<Lease> {
    Some(Lease {
        epoch: 1,
        expires_at: at(),
    })
}

fn stage_job() -> StageJob {
    StageJob {
        job_id: "j1".to_owned(),
        attempt_id: "a1".to_owned(),
        issue: 804,
        components: Vec::new(),
        stage: "implement".to_owned(),
        harness: "claude".to_owned(),
        model: "opus".to_owned(),
        effort: None,
        base: "ab".repeat(20),
        instructions: "ab".repeat(20),
        artefact: ArtefactKind::Handoff.into(),
        round: 1,
        inputs: vec![input()],
    }
}

fn step_job() -> StepJob {
    StepJob {
        job_id: "j2".to_owned(),
        attempt_id: "a2".to_owned(),
        step: StepKind::Gates.into(),
        base: "ab".repeat(20),
        head: None,
        inputs: vec![input()],
    }
}

/// A stage assignment that resumes from a checkpoint.
fn stage_assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Stage(stage_job())),
        lease: lease(),
        checkpoint: Some(checkpoint()),
    }
}

/// A fresh step assignment.
fn step_assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Step(step_job())),
        lease: lease(),
        checkpoint: None,
    }
}

/// A `ClaimResult` that grants `assignments`.
fn granted(assignments: Vec<Assignment>) -> ConnectResponse {
    response(connect_response::Body::ClaimResult(ClaimResult {
        request_id: "r1".to_owned(),
        assignments,
        result: None,
    }))
}

/// The path of the first assignment of a granted `ClaimResult`.
const FIRST: &str = "body.claim_result.assignments[0]";

fn heartbeat() -> Heartbeat {
    Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 1,
        workers_total: 1,
        load: Some(LoadSummary::default()),
        throttled_until: None,
        held: vec![held()],
        last_seq: 0,
        capabilities_digest: sha(),
        suspended_kept: vec!["j0".to_owned()],
        budget: vec![usage::Limit {
            name: "five_hour".to_owned(),
            used_percent: 10.0,
            resets_at: None,
        }],
    }
}

fn artefact_put() -> ArtefactPut {
    ArtefactPut {
        name: "plan".to_owned(),
        revision: 1,
        sha256: sha(),
        size: 1,
    }
}

fn every_request() -> Vec<ConnectRequest> {
    vec![
        request(connect_request::Body::Hello(hello())),
        request(connect_request::Body::Claim(Claim {
            request_id: "r1".to_owned(),
            slots: 2,
        })),
        request(connect_request::Body::CancelClaim(CancelClaim {
            request_id: "r1".to_owned(),
        })),
        request(connect_request::Body::Heartbeat(heartbeat())),
        events(every_event()),
        request(connect_request::Body::Reauthenticate(Reauthenticate {
            access_token: secret("token"),
        })),
        request(connect_request::Body::Capabilities(CapabilitiesUpdate {
            capabilities: vec![probe()],
            harnesses: vec![harness()],
        })),
        request(connect_request::Body::Goodbye(Goodbye {
            reason: GoodbyeReason::Drained.into(),
        })),
        request(connect_request::Body::Telemetry(Telemetry {
            metrics: Some(ExportMetricsServiceRequest::default()),
        })),
    ]
}

fn cancel() -> Directive {
    Directive {
        directive_id: "d1".to_owned(),
        kind: Some(directive::Kind::Cancel(directive::Cancel {
            attempt_id: "a1".to_owned(),
            lease_epoch: 1,
        })),
    }
}

fn accepted_hello() -> HelloAccepted {
    HelloAccepted {
        session_id: "s1".to_owned(),
        protocol_minor: 0,
        features: Vec::new(),
        acked_seq: 0,
        limits: Some(SessionLimits::default()),
        timings: Some(SessionTimings::default()),
        held_attempts: vec![PlaneHeldAttempt {
            attempt_id: "a1".to_owned(),
            lease_epoch: 1,
            state: PlaneAttemptState::Started.into(),
        }],
        pending_directives: vec![cancel()],
        repositories: vec![project_repository("app")],
    }
}

fn directives() -> Vec<Directive> {
    let with = |kind| Directive {
        directive_id: "d1".to_owned(),
        kind: Some(kind),
    };
    vec![
        cancel(),
        with(directive::Kind::Interrupt(directive::Interrupt {
            attempt_id: "a1".to_owned(),
            lease_epoch: 1,
            message: None,
        })),
        with(directive::Kind::Deliver(directive::Deliver {
            attempt_id: "a1".to_owned(),
            lease_epoch: 1,
            message: "look again".to_owned(),
        })),
        with(directive::Kind::Drain(directive::Drain { deadline: at() })),
        with(directive::Kind::Upgrade(directive::UpgradeRequired {
            min_protocol_minor: 1,
            detail: String::new(),
        })),
    ]
}

fn every_response() -> Vec<ConnectResponse> {
    let mut out = vec![
        response(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(accepted_hello())),
        })),
        response(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Rejected(HelloRejected {
                status: HelloRejectionStatus::Revoked.into(),
                detail: String::new(),
                min_protocol_minor: 0,
                plane_version: String::new(),
            })),
        })),
        granted(vec![stage_assignment(), step_assignment()]),
        response(connect_response::Body::ClaimResult(ClaimResult {
            request_id: "r1".to_owned(),
            assignments: Vec::new(),
            result: Some(claim_result_refused()),
        })),
        response(connect_response::Body::ClaimResult(ClaimResult {
            request_id: "r1".to_owned(),
            assignments: Vec::new(),
            result: Some(mintswarm_proto::runner::v1::claim_result::Result::NoWork(
                NoWork {},
            )),
        })),
        response(connect_response::Body::HeartbeatAck(HeartbeatAck {
            leases: vec![LeaseState {
                attempt_id: "a1".to_owned(),
                lease_epoch: 1,
                state: Some(lease_state::State::ExpiresAt(Timestamp::default())),
            }],
            plane_time: at(),
            resend_capabilities: false,
        })),
        response(connect_response::Body::Ack(Ack { seq: 1 })),
        response(connect_response::Body::Reauthenticated(Reauthenticated {
            expires_at: at(),
        })),
        response(connect_response::Body::NeedBlobs(NeedBlobs {
            seq: 1,
            sha256: vec![sha()],
        })),
        response(connect_response::Body::Resend(Resend { from: 1 })),
        response(connect_response::Body::GoAway(GoAway {
            reason: GoAwayReason::Shutdown.into(),
            reconnect_after: Some(Duration::default()),
        })),
    ];
    out.extend(
        directives()
            .into_iter()
            .map(|d| response(connect_response::Body::Directive(d))),
    );
    out
}

fn claim_result_refused() -> mintswarm_proto::runner::v1::claim_result::Result {
    mintswarm_proto::runner::v1::claim_result::Result::Refused(ClaimRefused {
        reason: ClaimRefusalReason::Draining.into(),
    })
}

#[test]
fn a_valid_instance_of_each_type_is_accepted_unchanged() {
    accepted(register_request());
    accepted(authenticate_request());
    accepted(StatBlobsRequest {
        sha256: vec![sha()],
    });
    accepted(PutBlobRequest {
        part: Some(put_blob_request::Part::Header(put_blob_header())),
    });
    accepted(PutBlobRequest {
        part: Some(put_blob_request::Part::Chunk(Vec::new())),
    });
    accepted(get_blob_request());
    every_request().into_iter().for_each(accepted);
    accepted(register_response());
    accepted(AuthenticateResponse {
        access_token: secret("token"),
        expires_at: at(),
    });
    accepted(StatBlobsResponse {
        missing: vec![sha()],
    });
    accepted(PutBlobResponse {
        sha256: sha(),
        size: 1,
    });
    accepted(GetBlobResponse {
        part: Some(get_blob_response::Part::Header(GetBlobHeader {
            sha256: sha(),
            size: 1,
            media_type: String::new(),
        })),
    });
    every_response().into_iter().for_each(accepted);
}

#[test]
fn a_missing_required_field_is_missing() {
    let message = "mintswarm.runner.v1.RegisterRequest";
    let mut m = register_request();
    m.registration_token = None;
    refused(m.receive(), message, "registration_token", Rule::Missing);
    let mut m = register_request();
    m.registration_token = secret("");
    refused(
        m.receive(),
        message,
        "registration_token.value",
        Rule::Missing,
    );
    let mut m = register_request();
    m.repositories[0].remote = String::new();
    refused(
        m.receive(),
        message,
        "repositories[0].remote",
        Rule::Missing,
    );
    refused(
        PutBlobRequest { part: None }.receive(),
        "mintswarm.runner.v1.PutBlobRequest",
        "part",
        Rule::Missing,
    );
    refused(
        StatBlobsRequest { sha256: Vec::new() }.receive(),
        "mintswarm.runner.v1.StatBlobsRequest",
        "sha256",
        Rule::Missing,
    );
    let mut h = hello();
    h.repositories[0].remote = String::new();
    refused(
        request(connect_request::Body::Hello(h)).receive(),
        REQUEST,
        "body.hello.repositories[0].remote",
        Rule::Missing,
    );
    refused(
        request(connect_request::Body::Heartbeat(Heartbeat {
            load: None,
            ..heartbeat()
        }))
        .receive(),
        REQUEST,
        "body.heartbeat.load",
        Rule::Missing,
    );
}

#[test]
fn a_drain_without_a_deadline_is_accepted() {
    let mut d = cancel();
    d.kind = Some(directive::Kind::Drain(directive::Drain { deadline: None }));
    accepted(response(connect_response::Body::Directive(d)));
}

#[test]
fn a_probe_result_with_no_result_case_is_missing() {
    let mut h = hello();
    h.capabilities[0].result = None;
    refused(
        request(connect_request::Body::Hello(h)).receive(),
        REQUEST,
        "body.hello.capabilities[0].result",
        Rule::Missing,
    );
}

#[test]
fn a_fact_with_no_value_is_missing() {
    let mut p = probe();
    p.result = Some(probe_result::Result::Known(probe_result::Known {
        version: None,
        facts: BTreeMap::from([("models".to_owned(), probe_result::Fact { value: None })]),
    }));
    refused(
        request(connect_request::Body::Capabilities(CapabilitiesUpdate {
            capabilities: vec![p],
            harnesses: Vec::new(),
        }))
        .receive(),
        REQUEST,
        "body.capabilities.capabilities[0].result.known.facts[\"models\"].value",
        Rule::Missing,
    );
}

#[test]
fn an_envelope_with_no_body_is_no_body() {
    refused(
        ConnectRequest { body: None }.receive(),
        REQUEST,
        "body",
        Rule::NoBody,
    );
    refused(
        ConnectResponse { body: None }.receive(),
        RESPONSE,
        "body",
        Rule::NoBody,
    );
}

#[test]
fn an_unspecified_required_enum_is_unspecified() {
    let mut h = hello();
    h.mode = RunnerMode::Unspecified.into();
    refused(
        request(connect_request::Body::Hello(h)).receive(),
        REQUEST,
        "body.hello.mode",
        Rule::Unspecified,
    );
    refused(
        request(connect_request::Body::Goodbye(Goodbye { reason: 0 })).receive(),
        REQUEST,
        "body.goodbye.reason",
        Rule::Unspecified,
    );
    let mut h = hello();
    h.step_kinds = vec![StepKind::Gates.into(), StepKind::Unspecified.into()];
    refused(
        request(connect_request::Body::Hello(h)).receive(),
        REQUEST,
        "body.hello.step_kinds[1]",
        Rule::Unspecified,
    );
    refused(
        events(vec![job_event(outcome(0))]).receive(),
        REQUEST,
        "body.events.events[0].body.outcome.kind",
        Rule::Unspecified,
    );
}

#[test]
fn an_unknown_required_enum_is_an_unknown_value() {
    refused(
        response(connect_response::Body::GoAway(GoAway {
            reason: 77,
            reconnect_after: None,
        }))
        .receive(),
        RESPONSE,
        "body.go_away.reason",
        Rule::UnknownValue { raw: 77 },
    );
}

#[test]
fn an_unknown_step_kind_is_kept() {
    let mut h = hello();
    h.step_kinds = vec![StepKind::Gates.into(), 99];
    let received = request(connect_request::Body::Hello(h))
        .receive()
        .expect("an unknown step kind is accepted");
    let Some(connect_request::Body::Hello(h)) = received.body else {
        panic!("the body is kept");
    };
    assert_eq!(h.step_kinds, vec![i32::from(StepKind::Gates), 99]);
}

#[test]
fn an_empty_id_is_an_empty_id() {
    refused(
        request(connect_request::Body::Claim(Claim {
            request_id: String::new(),
            slots: 1,
        }))
        .receive(),
        REQUEST,
        "body.claim.request_id",
        Rule::EmptyId,
    );
    let mut h = hello();
    h.harnesses[0].id = String::new();
    refused(
        request(connect_request::Body::Hello(h)).receive(),
        REQUEST,
        "body.hello.harnesses[0].id",
        Rule::EmptyId,
    );
    refused(
        RegisterResponse::default().receive(),
        "mintswarm.runner.v1.RegisterResponse",
        "runner_id",
        Rule::EmptyId,
    );
    let mut ack = accepted_hello();
    ack.pending_directives[0].directive_id = String::new();
    refused(
        response(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(ack)),
        }))
        .receive(),
        RESPONSE,
        "body.hello_ack.result.accepted.pending_directives[0].directive_id",
        Rule::EmptyId,
    );
}

#[test]
fn a_malformed_sha256_is_malformed() {
    for bad in [
        "AB".repeat(32),
        "ab".repeat(31),
        "ab".repeat(33),
        "xy".repeat(32),
        String::new(),
    ] {
        refused(
            PutBlobResponse {
                sha256: bad.clone(),
                size: 1,
            }
            .receive(),
            "mintswarm.runner.v1.PutBlobResponse",
            "sha256",
            Rule::MalformedSha256,
        );
        refused(
            StatBlobsRequest {
                sha256: vec![sha(), bad.clone()],
            }
            .receive(),
            "mintswarm.runner.v1.StatBlobsRequest",
            "sha256[1]",
            Rule::MalformedSha256,
        );
        refused(
            PutBlobRequest {
                part: Some(put_blob_request::Part::Header(PutBlobHeader {
                    sha256: bad.clone(),
                    ..put_blob_header()
                })),
            }
            .receive(),
            "mintswarm.runner.v1.PutBlobRequest",
            "part.header.sha256",
            Rule::MalformedSha256,
        );
        refused(
            request(connect_request::Body::Heartbeat(Heartbeat {
                capabilities_digest: bad,
                ..heartbeat()
            }))
            .receive(),
            REQUEST,
            "body.heartbeat.capabilities_digest",
            Rule::MalformedSha256,
        );
    }
}

#[test]
fn a_zero_seq_or_lease_epoch_is_zero() {
    refused(
        GetBlobRequest {
            lease_epoch: 0,
            ..get_blob_request()
        }
        .receive(),
        "mintswarm.runner.v1.GetBlobRequest",
        "lease_epoch",
        Rule::Zero,
    );
    let mut event = job_event(runner_event::Body::Started(AttemptStarted {}));
    event.seq = 0;
    refused(
        events(vec![event]).receive(),
        REQUEST,
        "body.events.events[0].seq",
        Rule::Zero,
    );
    refused(
        response(connect_response::Body::NeedBlobs(NeedBlobs {
            seq: 0,
            sha256: vec![sha()],
        }))
        .receive(),
        RESPONSE,
        "body.need_blobs.seq",
        Rule::Zero,
    );
    refused(
        events(vec![job_event(runner_event::Body::Artefact(ArtefactPut {
            revision: 0,
            ..artefact_put()
        }))])
        .receive(),
        REQUEST,
        "body.events.events[0].body.artefact.revision",
        Rule::Zero,
    );
}

#[test]
fn a_job_event_needs_its_fence() {
    refused(
        events(vec![runner_level(runner_event::Body::Started(
            AttemptStarted {},
        ))])
        .receive(),
        REQUEST,
        "body.events.events[0].job_id",
        Rule::EmptyId,
    );
}

#[test]
fn facts_need_spans_or_logs() {
    refused(
        events(vec![job_event(runner_event::Body::Facts(Facts::default()))]).receive(),
        REQUEST,
        "body.events.events[0].body.facts.spans",
        Rule::Missing,
    );
}

#[test]
fn facts_need_their_fence() {
    refused(
        events(vec![runner_level(runner_event::Body::Facts(Facts {
            spans: Some(ExportTraceServiceRequest::default()),
            logs: None,
        }))])
        .receive(),
        REQUEST,
        "body.events.events[0].job_id",
        Rule::EmptyId,
    );
}

#[test]
fn telemetry_needs_its_metrics() {
    refused(
        request(connect_request::Body::Telemetry(Telemetry::default())).receive(),
        REQUEST,
        "body.telemetry.metrics",
        Rule::Missing,
    );
}

#[test]
fn a_partial_fence_is_refused() {
    let mut event = job_event(warning());
    event.attempt_id = String::new();
    refused(
        events(vec![event]).receive(),
        REQUEST,
        "body.events.events[0].attempt_id",
        Rule::PartialFence,
    );
    let mut event = runner_level(warning());
    event.lease_epoch = 3;
    refused(
        events(vec![event]).receive(),
        REQUEST,
        "body.events.events[0].job_id",
        Rule::PartialFence,
    );
}

#[test]
fn a_nested_stage_result_reports_its_first_violation() {
    let mut result = stage_result();
    result.status = StageStatus::Unspecified.into();
    refused(
        events(vec![job_event(runner_event::Body::StageResult(result))]).receive(),
        REQUEST,
        "body.events.events[0].body.stage_result.status",
        Rule::Unspecified,
    );
}

#[test]
fn an_unknown_outcome_kind_is_accepted_as_failed_with_the_raw_value_kept() {
    let received = events(vec![job_event(outcome(99))])
        .receive()
        .expect("an unknown outcome kind is accepted");
    let Some(connect_request::Body::Events(batch)) = received.body else {
        panic!("the body is kept");
    };
    let Some(runner_event::Body::Outcome(outcome)) = &batch.events[0].body else {
        panic!("the outcome is kept");
    };
    assert_eq!(outcome.kind, 99);
    assert_eq!(outcome.effective_kind(), AttemptOutcomeKind::Failed);
    let known = AttemptOutcome {
        kind: AttemptOutcomeKind::TimedOut.into(),
        reason: String::new(),
        head: None,
    };
    assert_eq!(known.effective_kind(), AttemptOutcomeKind::TimedOut);
}

#[test]
fn the_default_instance_of_every_checked_type_is_refused() {
    fn refuses<M: Receive<Error = ReceiveError> + Default + std::fmt::Debug>() {
        let error = M::default()
            .receive()
            .expect_err("the default instance is refused");
        assert!(!error.field.is_empty(), "{error}");
    }
    refuses::<RegisterRequest>();
    refuses::<AuthenticateRequest>();
    refuses::<StatBlobsRequest>();
    refuses::<PutBlobRequest>();
    refuses::<GetBlobRequest>();
    refuses::<ConnectRequest>();
    refuses::<RegisterResponse>();
    refuses::<AuthenticateResponse>();
    refuses::<PutBlobResponse>();
    refuses::<GetBlobResponse>();
    refuses::<ConnectResponse>();
}

#[test]
fn the_default_stat_blobs_response_is_accepted() {
    // The plane holding every blob; exempt from the default-instance rule.
    accepted(StatBlobsResponse::default());
}

#[test]
fn each_envelope_with_a_default_body_case_returns_without_a_panic() {
    use connect_request::Body as Req;
    use connect_response::Body as Res;
    for body in [
        Req::Hello(Hello::default()),
        Req::Claim(Claim::default()),
        Req::CancelClaim(CancelClaim::default()),
        Req::Heartbeat(Heartbeat::default()),
        Req::Events(EventBatch::default()),
        Req::Events(EventBatch {
            events: vec![RunnerEvent::default()],
        }),
        Req::Events(EventBatch {
            events: vec![RunnerEvent {
                body: Some(runner_event::Body::Suspended(AttemptSuspended::default())),
                ..RunnerEvent::default()
            }],
        }),
        Req::Reauthenticate(Reauthenticate::default()),
        Req::Capabilities(CapabilitiesUpdate::default()),
        Req::Events(EventBatch {
            events: vec![RunnerEvent {
                body: Some(runner_event::Body::Facts(Facts::default())),
                ..RunnerEvent::default()
            }],
        }),
        Req::Goodbye(Goodbye::default()),
        Req::Telemetry(Telemetry::default()),
    ] {
        let _ = request(body).receive();
    }
    for body in [
        Res::HelloAck(HelloAck::default()),
        Res::ClaimResult(ClaimResult::default()),
        Res::ClaimResult(ClaimResult {
            assignments: vec![Assignment::default()],
            ..ClaimResult::default()
        }),
        Res::HeartbeatAck(HeartbeatAck::default()),
        Res::Ack(Ack::default()),
        Res::Directive(Directive::default()),
        Res::Reauthenticated(Reauthenticated::default()),
        Res::NeedBlobs(NeedBlobs::default()),
        Res::Resend(Resend::default()),
        Res::GoAway(GoAway::default()),
    ] {
        let _ = response(body).receive();
    }
}

#[test]
fn errors_display_the_message_the_field_and_the_rule() {
    let error = ConnectRequest { body: None }
        .receive()
        .expect_err("no body is refused");
    assert_eq!(
        error.to_string(),
        "mintswarm.runner.v1.ConnectRequest: body: has no body case this build knows"
    );
}

#[test]
fn a_hello_lists_zero_one_or_two_repositories() {
    for repositories in [
        Vec::new(),
        vec![hello_store("app")],
        vec![hello_store("app"), hello_store("lib")],
    ] {
        let mut h = hello();
        h.repositories = repositories;
        accepted(request(connect_request::Body::Hello(h)));
    }
    let mut m = register_request();
    m.repositories = Vec::new();
    accepted(m);
}

#[test]
fn a_listed_repository_needs_a_key_and_a_remote() {
    for index in [0, 1] {
        let mut h = hello();
        h.repositories = vec![hello_store("app"), hello_store("lib")];
        h.repositories[index].repo_key = String::new();
        refused(
            request(connect_request::Body::Hello(h)).receive(),
            REQUEST,
            &format!("body.hello.repositories[{index}].repo_key"),
            Rule::Missing,
        );
        let mut h = hello();
        h.repositories = vec![hello_store("app"), hello_store("lib")];
        h.repositories[index].remote = String::new();
        refused(
            request(connect_request::Body::Hello(h)).receive(),
            REQUEST,
            &format!("body.hello.repositories[{index}].remote"),
            Rule::Missing,
        );
        let message = "mintswarm.runner.v1.RegisterRequest";
        let mut m = register_request();
        m.repositories = vec![store("app"), store("lib")];
        m.repositories[index].repo_key = String::new();
        refused(
            m.receive(),
            message,
            &format!("repositories[{index}].repo_key"),
            Rule::Missing,
        );
        let mut m = register_request();
        m.repositories = vec![store("app"), store("lib")];
        m.repositories[index].remote = String::new();
        refused(
            m.receive(),
            message,
            &format!("repositories[{index}].remote"),
            Rule::Missing,
        );
    }
}

#[test]
fn a_repo_key_is_one_path_component() {
    for key in [".hidden", "a/b", "a\0b"] {
        let mut h = hello();
        h.repositories[0].repo_key = key.to_owned();
        refused(
            request(connect_request::Body::Hello(h)).receive(),
            REQUEST,
            "body.hello.repositories[0].repo_key",
            Rule::InvalidRepoKey,
        );
        let mut m = register_request();
        m.repositories[0].repo_key = key.to_owned();
        refused(
            m.receive(),
            "mintswarm.runner.v1.RegisterRequest",
            "repositories[0].repo_key",
            Rule::InvalidRepoKey,
        );
        let mut registered = register_response();
        registered.repositories[0].repo_key = key.to_owned();
        refused(
            registered.receive(),
            "mintswarm.runner.v1.RegisterResponse",
            "repositories[0].repo_key",
            Rule::InvalidRepoKey,
        );
    }
}

#[test]
fn plane_sent_repository_lists_are_non_empty_and_valid() {
    let message = "mintswarm.runner.v1.RegisterResponse";
    let mut registered = register_response();
    registered.repositories = Vec::new();
    refused(registered.receive(), message, "repositories", Rule::Missing);
    let mut registered = register_response();
    registered.repositories[0].remote = String::new();
    refused(
        registered.receive(),
        message,
        "repositories[0].remote",
        Rule::Missing,
    );
    let mut registered = register_response();
    registered.repositories[0].work_branch = String::new();
    refused(
        registered.receive(),
        message,
        "repositories[0].work_branch",
        Rule::Missing,
    );
    let mut registered = register_response();
    registered.repositories[0].work_branch = "a..b".to_owned();
    refused(
        registered.receive(),
        message,
        "repositories[0].work_branch",
        Rule::InvalidBranch,
    );

    let ack = |accepted: HelloAccepted| {
        response(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(accepted)),
        }))
        .receive()
    };
    let path = "body.hello_ack.result.accepted.repositories";
    let mut accepted = accepted_hello();
    accepted.repositories = Vec::new();
    refused(ack(accepted), RESPONSE, path, Rule::Missing);
    let mut accepted = accepted_hello();
    accepted.repositories[0].work_branch = String::new();
    refused(
        ack(accepted),
        RESPONSE,
        &format!("{path}[0].work_branch"),
        Rule::Missing,
    );
    let mut accepted = accepted_hello();
    accepted.repositories[0].work_branch = "a..b".to_owned();
    refused(
        ack(accepted),
        RESPONSE,
        &format!("{path}[0].work_branch"),
        Rule::InvalidBranch,
    );
    let mut accepted = accepted_hello();
    accepted.repositories = vec![project_repository("app"), project_repository("lib")];
    self::accepted(response(connect_response::Body::HelloAck(HelloAck {
        result: Some(hello_ack::Result::Accepted(accepted)),
    })));
}

#[test]
fn an_assignment_needs_its_work_and_lease() {
    for valid in [stage_assignment(), step_assignment()] {
        let mut a = valid.clone();
        a.work = None;
        refused(
            granted(vec![a]).receive(),
            RESPONSE,
            &format!("{FIRST}.work"),
            Rule::Missing,
        );
        let mut a = valid.clone();
        a.lease = None;
        refused(
            granted(vec![a]).receive(),
            RESPONSE,
            &format!("{FIRST}.lease"),
            Rule::Missing,
        );
        let mut a = valid.clone();
        a.lease = Some(Lease {
            epoch: 1,
            expires_at: None,
        });
        refused(
            granted(vec![a]).receive(),
            RESPONSE,
            &format!("{FIRST}.lease.expires_at"),
            Rule::Missing,
        );
        let mut a = valid.clone();
        a.lease = Some(Lease {
            epoch: 0,
            expires_at: at(),
        });
        refused(
            granted(vec![a]).receive(),
            RESPONSE,
            &format!("{FIRST}.lease.epoch"),
            Rule::Zero,
        );
        let mut a = valid.clone();
        a.checkpoint = Some(Checkpoint {
            wip_commit: String::new(),
            ..checkpoint()
        });
        refused(
            granted(vec![a]).receive(),
            RESPONSE,
            &format!("{FIRST}.checkpoint.wip_commit"),
            Rule::Missing,
        );
        let mut a = valid;
        let mut bad = checkpoint();
        bad.files[0].sha256 = "AB".repeat(32);
        a.checkpoint = Some(bad);
        refused(
            granted(vec![a]).receive(),
            RESPONSE,
            &format!("{FIRST}.checkpoint.files[0].sha256"),
            Rule::MalformedSha256,
        );
    }
}

#[test]
fn a_later_assignment_is_checked_too() {
    let mut second = step_assignment();
    second.lease = None;
    refused(
        granted(vec![stage_assignment(), second]).receive(),
        RESPONSE,
        "body.claim_result.assignments[1].lease",
        Rule::Missing,
    );
}

#[test]
fn a_stage_job_keeps_its_rules() {
    let stage = |job: StageJob| Assignment {
        work: Some(assignment::Work::Stage(job)),
        ..stage_assignment()
    };
    let path = format!("{FIRST}.work.stage");
    refused(
        granted(vec![stage(StageJob {
            job_id: String::new(),
            ..stage_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.job_id"),
        Rule::EmptyId,
    );
    refused(
        granted(vec![stage(StageJob {
            round: 0,
            ..stage_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.round"),
        Rule::Zero,
    );
    refused(
        granted(vec![stage(StageJob {
            artefact: ArtefactKind::Unspecified.into(),
            ..stage_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.artefact"),
        Rule::Unspecified,
    );
    refused(
        granted(vec![stage(StageJob {
            inputs: vec![InputFile {
                sha256: "ab".repeat(31),
                ..input()
            }],
            ..stage_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.inputs[0].sha256"),
        Rule::MalformedSha256,
    );
}

#[test]
fn a_step_job_keeps_its_rules() {
    let step = |job: StepJob| Assignment {
        work: Some(assignment::Work::Step(job)),
        ..step_assignment()
    };
    let path = format!("{FIRST}.work.step");
    refused(
        granted(vec![step(StepJob {
            job_id: String::new(),
            ..step_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.job_id"),
        Rule::EmptyId,
    );
    refused(
        granted(vec![step(StepJob {
            attempt_id: String::new(),
            ..step_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.attempt_id"),
        Rule::EmptyId,
    );
    refused(
        granted(vec![step(StepJob {
            step: StepKind::Unspecified.into(),
            ..step_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.step"),
        Rule::Unspecified,
    );
    refused(
        granted(vec![step(StepJob {
            base: String::new(),
            ..step_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.base"),
        Rule::Missing,
    );
    refused(
        granted(vec![step(StepJob {
            inputs: vec![InputFile {
                sha256: String::new(),
                ..input()
            }],
            ..step_job()
        })])
        .receive(),
        RESPONSE,
        &format!("{path}.inputs[0].sha256"),
        Rule::MalformedSha256,
    );
}

#[test]
fn a_step_assignment_with_an_unknown_step_kind_is_kept() {
    let job = StepJob {
        step: 99,
        ..step_job()
    };
    let message = granted(vec![Assignment {
        work: Some(assignment::Work::Step(job)),
        ..step_assignment()
    }]);
    accepted(message);
}

#[test]
fn a_claim_result_has_assignments_or_a_result_case() {
    refused(
        response(connect_response::Body::ClaimResult(ClaimResult {
            request_id: "r1".to_owned(),
            assignments: vec![step_assignment()],
            result: Some(claim_result_refused()),
        }))
        .receive(),
        RESPONSE,
        "body.claim_result.result",
        Rule::Exclusive,
    );
    refused(
        granted(Vec::new()).receive(),
        RESPONSE,
        "body.claim_result.result",
        Rule::Missing,
    );
}

#[test]
fn a_claim_asks_for_at_least_one_slot() {
    refused(
        request(connect_request::Body::Claim(Claim {
            request_id: "r1".to_owned(),
            slots: 0,
        }))
        .receive(),
        REQUEST,
        "body.claim.slots",
        Rule::Zero,
    );
}

#[test]
fn a_heartbeat_names_its_kept_jobs_and_budget_limits() {
    refused(
        request(connect_request::Body::Heartbeat(Heartbeat {
            suspended_kept: vec!["j0".to_owned(), String::new()],
            ..heartbeat()
        }))
        .receive(),
        REQUEST,
        "body.heartbeat.suspended_kept[1]",
        Rule::EmptyId,
    );
    refused(
        request(connect_request::Body::Heartbeat(Heartbeat {
            budget: vec![usage::Limit::default()],
            ..heartbeat()
        }))
        .receive(),
        REQUEST,
        "body.heartbeat.budget[0].name",
        Rule::Missing,
    );
}

#[test]
fn a_suspension_needs_its_reason_and_checkpoint() {
    refused(
        events(vec![job_event(runner_event::Body::Suspended(
            AttemptSuspended {
                reason: SuspendReason::Unspecified.into(),
                ..suspended()
            },
        ))])
        .receive(),
        REQUEST,
        "body.events.events[0].body.suspended.reason",
        Rule::Unspecified,
    );
    refused(
        events(vec![job_event(runner_event::Body::Suspended(
            AttemptSuspended {
                checkpoint: None,
                ..suspended()
            },
        ))])
        .receive(),
        REQUEST,
        "body.events.events[0].body.suspended.checkpoint",
        Rule::Missing,
    );
    refused(
        events(vec![job_event(runner_event::Body::Suspended(
            AttemptSuspended {
                checkpoint: Some(Checkpoint {
                    attempt_id: String::new(),
                    ..checkpoint()
                }),
                ..suspended()
            },
        ))])
        .receive(),
        REQUEST,
        "body.events.events[0].body.suspended.checkpoint.attempt_id",
        Rule::EmptyId,
    );
    let mut event = job_event(runner_event::Body::Suspended(suspended()));
    event.attempt_id = "a9".to_owned();
    refused(
        events(vec![event]).receive(),
        REQUEST,
        "body.events.events[0].body.suspended.checkpoint.attempt_id",
        Rule::Mismatch,
    );
    refused(
        events(vec![runner_level(runner_event::Body::Suspended(
            suspended(),
        ))])
        .receive(),
        REQUEST,
        "body.events.events[0].job_id",
        Rule::EmptyId,
    );
}

#[test]
fn a_blob_call_states_its_purpose() {
    refused(
        PutBlobRequest {
            part: Some(put_blob_request::Part::Header(PutBlobHeader {
                purpose: BlobPurpose::Unspecified.into(),
                ..put_blob_header()
            })),
        }
        .receive(),
        "mintswarm.runner.v1.PutBlobRequest",
        "part.header.purpose",
        Rule::Unspecified,
    );
    refused(
        GetBlobRequest {
            purpose: BlobPurpose::Unspecified.into(),
            ..get_blob_request()
        }
        .receive(),
        "mintswarm.runner.v1.GetBlobRequest",
        "purpose",
        Rule::Unspecified,
    );
}

#[test]
fn an_exclusive_rule_displays_its_wording() {
    assert_eq!(
        Rule::Exclusive.to_string(),
        "is set together with a field it excludes"
    );
}
