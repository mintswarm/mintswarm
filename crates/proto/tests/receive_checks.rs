//! The wire receive checks: a valid instance of each received `runner/v1`
//! message is accepted unchanged, each rule gives its typed error naming the
//! message, the field and the rule, and no default instance panics.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_proto::check::{Receive, ReceiveError, Rule};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::job::v1::{
    ItemRule, ItemRuleEffect, ItemRuleKind, PermissionAcknowledgement, PermissionAnswer,
    PermissionAnswered, PermissionDecision, PermissionJobOpened, PermissionRequest, ShellCommand,
    ShellCommands, ShellRedirection, ShellRedirectionOperator, item_rule,
    permission_acknowledgement, permission_request,
};
use mintswarm_proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use mintswarm_proto::opentelemetry::proto::collector::trace::v1::ExportTraceServiceRequest;
use mintswarm_proto::prost_types::{Duration, Timestamp};
use mintswarm_proto::runner::v1::{
    Ack, ArtefactKind, ArtefactPut, Assignment, AttemptOutcome, AttemptOutcomeKind,
    AttemptStartFailed, AttemptStartFailedReason, AttemptStarted, AttemptSuspended,
    AuthenticateRequest, AuthenticateResponse, BlobPurpose, CancelClaim, CapabilitiesUpdate,
    Checkpoint, CheckpointFile, Claim, ClaimRefusalReason, ClaimRefused, ClaimResult,
    CommitParameters, ConnectRequest, ConnectResponse, Credential, CredentialDenialReason,
    CredentialFence, CredentialRequest, CredentialResponse, CredentialTarget, Denied, Directive,
    DirectiveDisposition, DirectiveReceipt, EventBatch, Facts, FetchBinding, FieldBinding,
    GateCommand, GateResult, GatesParameters, GetBlobHeader, GetBlobRequest, GetBlobResponse,
    GoAway, GoAwayReason, Goodbye, GoodbyeReason, Harness, HeadPushed, HeadRecorded, Heartbeat,
    HeartbeatAck, HeldAttempt, Hello, HelloAccepted, HelloAck, HelloRejected, HelloRejectionStatus,
    HelloRepository, InputRef, KeepRoundKind, KeepRoundParameters, LandingFactsParameters, Lease,
    LeaseState, LoadSummary, LocationRole, LocationTarget, MemoryApprovalMode, MemoryAssessed,
    MemoryAssessmentOutcome, MemoryAssessmentRecorded, MemoryChange, MemoryChangeKind,
    MemoryProvenance, MemoryStoreLocation, MemoryStoreTarget, NeedBlobs, NoWork,
    OpenPullRequestBinding, PermissionChangeDelete, PermissionChangeFile,
    PermissionChangeParameters, PlaneAttemptState, PlaneHeldAttempt, ProbeResult, Progress,
    ProjectLocation, ProjectRepository, PushBinding, PushParameters, PutBlobHeader, PutBlobRequest,
    PutBlobResponse, Question, QuestionKind, QuestionSetAcknowledgement, QuestionSetOpened,
    QuestionSetRefusal, QuestionSetRefused, QuestionSetRequest, QuestionSetViolation,
    QuestionShape, Reauthenticate, Reauthenticated, RecordPut, RegisterRequest, RegisterResponse,
    Repository, Resend, RunnerEvent, RunnerMode, RunnerState, SessionLimits, SessionTimings,
    SourceRefs, StageJob, StageResult, StageStatus, StatBlobsRequest, StatBlobsResponse, StepJob,
    StepKind, SuspendReason, Telemetry, TrackerBinding, Usage, Warning, assignment,
    connect_request, connect_response, credential_request, credential_response, credential_target,
    directive, field_binding, get_blob_response, hello_ack, lease_state, memory_provenance,
    permission_change_file, probe_result, progress, put_blob_request, question_set_acknowledgement,
    runner_event, source_refs, step_job, usage,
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
        memory_store: Some(memory_store()),
        definitions: Some(location()),
        settings: Some(location()),
    }
}

fn memory_store() -> MemoryStoreLocation {
    MemoryStoreLocation {
        remote: "git@github.com:o/memory.git".to_owned(),
        branch: "memory".to_owned(),
    }
}

fn location() -> ProjectLocation {
    ProjectLocation {
        remote: "git@github.com:o/settings.git".to_owned(),
        git_ref: "mintswarm-settings".to_owned(),
        path: ".mintswarm".to_owned(),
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
        runner_level(runner_event::Body::Receipt(DirectiveReceipt {
            directive_id: "d2".to_owned(),
            disposition: DirectiveDisposition::Delivered.into(),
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

fn input() -> InputRef {
    InputRef {
        path: "issue.md".to_owned(),
        sha256: sha(),
        size: 1,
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
        policy_sha256: sha(),
        item_rules: vec![prefix_allow(), raw_deny()],
        tracker: None,
        sources: None,
    }
}

/// A `prefix` item rule that allows `cargo test`.
fn prefix_allow() -> ItemRule {
    ItemRule {
        kind: ItemRuleKind::Prefix.into(),
        target: Some(item_rule::Target::Matcher("cargo test".to_owned())),
        effect: ItemRuleEffect::Allow.into(),
        message: None,
    }
}

/// An `exact` item rule with `effect`.
fn exact_rule(effect: ItemRuleEffect) -> ItemRule {
    ItemRule {
        kind: ItemRuleKind::Exact.into(),
        target: Some(item_rule::Target::Matcher("make check".to_owned())),
        effect: effect.into(),
        message: None,
    }
}

/// A `raw` item rule that denies a command by its digest.
fn raw_deny() -> ItemRule {
    ItemRule {
        kind: ItemRuleKind::Raw.into(),
        target: Some(item_rule::Target::Digest(sha())),
        effect: ItemRuleEffect::Deny.into(),
        message: None,
    }
}

/// A permission request of one simple command with a redirection.
fn permission_request() -> PermissionRequest {
    PermissionRequest {
        request_id: "p1".to_owned(),
        job_id: "j1".to_owned(),
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        agent: "implement".to_owned(),
        command_sha256: sha(),
        redacted: false,
        suggestion: Some("cargo test".to_owned()),
        trace: "no grant matches `cargo test`".to_owned(),
        command: Some(permission_request::Command::Commands(ShellCommands {
            commands: vec![ShellCommand {
                argv: vec!["cargo".to_owned(), "test".to_owned()],
                redirections: vec![ShellRedirection {
                    fd: Some(2),
                    operator: ShellRedirectionOperator::Output.into(),
                    target: "build/log".to_owned(),
                }],
                unquoted_glob: false,
            }],
        })),
    }
}

/// A permission request of an `Unclassified` command.
fn unclassified_request() -> PermissionRequest {
    PermissionRequest {
        suggestion: None,
        command: Some(permission_request::Command::UnclassifiedText(
            "for f in *; do echo $f; done".to_owned(),
        )),
        ..permission_request()
    }
}

/// A permission request whose command the scrubber redacted.
fn redacted_request() -> PermissionRequest {
    PermissionRequest {
        redacted: true,
        suggestion: None,
        command: Some(permission_request::Command::RedactedText(
            "curl -H 'Authorization: [redacted]' https://example.com".to_owned(),
        )),
        ..permission_request()
    }
}

/// A question-set request of one open `must_decide` question; the wire
/// checks read none of the question's own rules.
fn question_set_request() -> QuestionSetRequest {
    QuestionSetRequest {
        request_id: "s1".to_owned(),
        job_id: "j1".to_owned(),
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        agent: "implement".to_owned(),
        questions: vec![Question {
            id: "q1".to_owned(),
            kind: QuestionKind::MustDecide.into(),
            question: "Which file?".to_owned(),
            why: "It decides the layout.".to_owned(),
            shape: QuestionShape::Open.into(),
            ..Question::default()
        }],
    }
}

/// The acknowledgement of `s1` with `result`.
fn question_set_acknowledgement(
    result: Option<question_set_acknowledgement::Result>,
) -> ConnectResponse {
    response(connect_response::Body::QuestionSetAcknowledgement(
        QuestionSetAcknowledgement {
            request_id: "s1".to_owned(),
            result,
        },
    ))
}

/// The opened set `s3` with one assumption.
fn question_set_opened() -> question_set_acknowledgement::Result {
    question_set_acknowledgement::Result::Opened(QuestionSetOpened {
        reference: "s3".to_owned(),
        assumptions: vec!["s3/q2".to_owned()],
        blocks: true,
    })
}

/// A refusal for `reason` with `violations`.
fn question_set_refused(
    reason: QuestionSetRefusal,
    violations: Vec<QuestionSetViolation>,
) -> question_set_acknowledgement::Result {
    question_set_acknowledgement::Result::Refused(QuestionSetRefused {
        reason: reason.into(),
        violations,
    })
}

/// A violation of `q1` with the rule `empty_why`.
fn set_violation() -> QuestionSetViolation {
    QuestionSetViolation {
        question_id: "q1".to_owned(),
        option_id: String::new(),
        rule: "empty_why".to_owned(),
        message: "q1: why is empty".to_owned(),
    }
}

/// An answer with `decision`, no message, and `rule`.
fn answer(decision: PermissionDecision, rule: Option<ItemRule>) -> PermissionAnswer {
    PermissionAnswer {
        decision: decision.into(),
        message: None,
        rule,
    }
}

/// An immediate answer to `p1`.
fn immediate(answer: PermissionAnswer) -> ConnectResponse {
    response(connect_response::Body::PermissionAcknowledgement(
        PermissionAcknowledgement {
            request_id: "p1".to_owned(),
            result: Some(permission_acknowledgement::Result::Answer(answer)),
        },
    ))
}

/// The later answer to `p1`, an allow similar.
fn permission_answered() -> PermissionAnswered {
    PermissionAnswered {
        request_id: "p1".to_owned(),
        job_id: "j1".to_owned(),
        attempt_id: "a1".to_owned(),
        lease_epoch: 1,
        answer: Some(answer(
            PermissionDecision::AllowSimilar,
            Some(prefix_allow()),
        )),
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
        parameters: Some(step_job::Parameters::Gates(gates_parameters())),
        tracker: None,
        sources: None,
    }
}

fn gates_parameters() -> GatesParameters {
    GatesParameters {
        gates: vec![GateCommand {
            name: "rust-test".to_owned(),
            command: "cargo nextest run".to_owned(),
            timeout_seconds: None,
        }],
    }
}

/// A full, non-zero SHA-1 commit id.
fn commit() -> String {
    "9a".repeat(20)
}

fn push_parameters() -> PushParameters {
    PushParameters {
        remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
        branch: "mintswarm/467-runner-protos".to_owned(),
        work_branch: "master".to_owned(),
        expected_remote_head: Some(commit()),
    }
}

fn keep_round_parameters() -> KeepRoundParameters {
    KeepRoundParameters {
        kind: KeepRoundKind::Review.into(),
        round: 1,
        no_address: true,
    }
}

fn permission_change_parameters() -> PermissionChangeParameters {
    PermissionChangeParameters {
        authorisation_id: "c1".to_owned(),
        remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
        base_branch: "mintswarm-settings".to_owned(),
        location_path: String::new(),
        head_branch: "mintswarm-permission-change/c1".to_owned(),
        login: "zmij".to_owned(),
        files: vec![
            PermissionChangeFile {
                path: "permissions/implement/shell/allow/cargo-test.yaml".to_owned(),
                change: Some(permission_change_file::Change::Content(
                    b"matcher: cargo test\n".to_vec(),
                )),
                base_blob: None,
            },
            PermissionChangeFile {
                path: "permissions/implement/shell/allow/cargo.yaml".to_owned(),
                change: Some(permission_change_file::Change::Delete(
                    PermissionChangeDelete {},
                )),
                base_blob: Some(commit()),
            },
        ],
    }
}

fn landing_facts_parameters() -> LandingFactsParameters {
    LandingFactsParameters {
        remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
        pull_request: 1,
        issue: 467,
        approver: "zmij".to_owned(),
        approved_at: at(),
        approval_url: None,
        approval_id: None,
    }
}

/// Each kind that takes parameters, with a valid instance of its case.
fn kinds_with_parameters() -> Vec<(StepKind, step_job::Parameters)> {
    vec![
        (
            StepKind::Push,
            step_job::Parameters::Push(push_parameters()),
        ),
        (
            StepKind::Gates,
            step_job::Parameters::Gates(gates_parameters()),
        ),
        (
            StepKind::Commit,
            step_job::Parameters::Commit(CommitParameters {
                message: "feat(api): a message".to_owned(),
            }),
        ),
        (
            StepKind::KeepRound,
            step_job::Parameters::KeepRound(keep_round_parameters()),
        ),
        (
            StepKind::LandingFacts,
            step_job::Parameters::LandingFacts(landing_facts_parameters()),
        ),
        (
            StepKind::PermissionChange,
            step_job::Parameters::PermissionChange(permission_change_parameters()),
        ),
    ]
}

/// Every kind a plane may name that takes no parameters.
const KINDS_WITHOUT_PARAMETERS: [StepKind; 5] = [
    StepKind::Prepare,
    StepKind::Bundle,
    StepKind::DependencyInputs,
    StepKind::TrackerEffects,
    StepKind::FileChildren,
];

/// A step assignment of `kind` with `parameters`, on a full head.
fn step_of(kind: StepKind, parameters: Option<step_job::Parameters>) -> Assignment {
    Assignment {
        work: Some(assignment::Work::Step(StepJob {
            step: kind.into(),
            head: Some("56".repeat(20)),
            parameters,
            ..step_job()
        })),
        ..step_assignment()
    }
}

/// A step assignment with `parameters` set to `case`.
fn with_parameters(case: step_job::Parameters) -> Assignment {
    let kind = kinds_with_parameters()
        .into_iter()
        .find(|(_, valid)| std::mem::discriminant(valid) == std::mem::discriminant(&case))
        .map(|(kind, _)| kind)
        .expect("a kind takes the case");
    step_of(kind, Some(case))
}

/// The path of the first assignment's step parameters.
fn parameters_path(case: &str) -> String {
    format!("{FIRST}.work.step.parameters.{case}")
}

fn repo_target(repo_key: &str) -> Option<CredentialTarget> {
    Some(CredentialTarget {
        place: Some(credential_target::Place::RepoKey(repo_key.to_owned())),
    })
}

fn memory_store_target() -> Option<CredentialTarget> {
    Some(CredentialTarget {
        place: Some(credential_target::Place::MemoryStore(MemoryStoreTarget {})),
    })
}

fn location_target(role: i32) -> Option<CredentialTarget> {
    Some(CredentialTarget {
        place: Some(credential_target::Place::Location(LocationTarget { role })),
    })
}

/// Both known location roles, as their wire values.
const LOCATION_ROLES: [LocationRole; 2] = [LocationRole::Definitions, LocationRole::Settings];

fn fence() -> CredentialFence {
    CredentialFence {
        job_id: "j2".to_owned(),
        attempt_id: "a2".to_owned(),
        lease_epoch: 1,
    }
}

fn fetch_request() -> CredentialRequest {
    CredentialRequest {
        request_id: "c1".to_owned(),
        target: repo_target("app"),
        fence: Some(fence()),
        binding: Some(credential_request::Binding::Fetch(FetchBinding {})),
    }
}

fn push_binding() -> PushBinding {
    PushBinding {
        branch: "mintswarm/467-runner-protos".to_owned(),
        commit: commit(),
        expected_remote_head: Some("78".repeat(20)),
        changes_bundle_sha256: sha(),
        memory_change: None,
    }
}

fn push_request() -> CredentialRequest {
    CredentialRequest {
        binding: Some(credential_request::Binding::Push(push_binding())),
        ..fetch_request()
    }
}

fn open_pull_request_binding() -> OpenPullRequestBinding {
    OpenPullRequestBinding {
        head_branch: "mintswarm/467-runner-protos".to_owned(),
        base_branch: "main".to_owned(),
        head_commit: commit(),
    }
}

fn open_pull_request_request() -> CredentialRequest {
    CredentialRequest {
        binding: Some(credential_request::Binding::OpenPullRequest(
            open_pull_request_binding(),
        )),
        ..fetch_request()
    }
}

/// A valid request of each intention, all fenced and on a repository.
fn credential_requests() -> [CredentialRequest; 3] {
    [fetch_request(), push_request(), open_pull_request_request()]
}

fn credential() -> CredentialResponse {
    CredentialResponse {
        request_id: "c1".to_owned(),
        result: Some(credential_response::Result::Credential(Credential {
            token: secret("token"),
            expires_at: at(),
            permissions: vec!["contents: write".to_owned()],
        })),
    }
}

fn denied() -> CredentialResponse {
    CredentialResponse {
        request_id: "c1".to_owned(),
        result: Some(credential_response::Result::Denied(Denied {
            reason: CredentialDenialReason::NotBound.into(),
            detail: String::new(),
        })),
    }
}

/// A stage assignment that resumes from a checkpoint.
fn stage_assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Stage(stage_job())),
        lease: lease(),
        checkpoint: Some(checkpoint()),
        attempt_number: 2,
        api_key: secret("key"),
    }
}

/// A fresh step assignment.
fn step_assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Step(step_job())),
        lease: lease(),
        checkpoint: None,
        attempt_number: 1,
        api_key: None,
    }
}

/// A tracker binding with one field-mode and one labels-mode entry.
fn tracker_binding() -> TrackerBinding {
    TrackerBinding {
        tracker_key: "mintswarm".to_owned(),
        mapping_name: "default".to_owned(),
        fields: [
            (
                "size".to_owned(),
                FieldBinding {
                    mode: Some(field_binding::Mode::Field(field_binding::Field {
                        id: "IFSS_kwDO1".to_owned(),
                    })),
                },
            ),
            (
                "priority".to_owned(),
                FieldBinding {
                    mode: Some(field_binding::Mode::Labels(field_binding::Labels {})),
                },
            ),
        ]
        .into(),
    }
}

/// No receive check reads the tracker binding: its oneof keeps an id to field mode, so a full
/// binding, an empty one and one whose entry sets no mode are all accepted unchanged.
#[test]
fn a_tracker_binding_is_left_unchecked() {
    let stage = |tracker| Assignment {
        work: Some(assignment::Work::Stage(StageJob {
            tracker: Some(tracker),
            ..stage_job()
        })),
        ..stage_assignment()
    };
    let step = |tracker| Assignment {
        work: Some(assignment::Work::Step(StepJob {
            tracker: Some(tracker),
            ..step_job()
        })),
        ..step_assignment()
    };
    accepted(granted(vec![
        stage(tracker_binding()),
        step(tracker_binding()),
    ]));
    accepted(granted(vec![stage(TrackerBinding::default())]));
    accepted(granted(vec![step(TrackerBinding::default())]));
    let no_mode = TrackerBinding {
        fields: [("size".to_owned(), FieldBinding { mode: None })].into(),
        ..tracker_binding()
    };
    accepted(granted(vec![stage(no_mode.clone()), step(no_mode)]));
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
            // Not required, so a heartbeat whose limits have no measurement time still passes.
            observed_at: None,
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
        request(connect_request::Body::CredentialRequest(fetch_request())),
        request(connect_request::Body::CredentialRequest(push_request())),
        request(connect_request::Body::CredentialRequest(
            open_pull_request_request(),
        )),
        request(connect_request::Body::CredentialRequest(
            CredentialRequest {
                target: memory_store_target(),
                fence: None,
                ..push_request()
            },
        )),
        request(connect_request::Body::CredentialRequest(
            CredentialRequest {
                binding: Some(credential_request::Binding::Push(PushBinding {
                    expected_remote_head: None,
                    commit: "9a".repeat(32),
                    ..push_binding()
                })),
                ..push_request()
            },
        )),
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
        request(connect_request::Body::HeadPushed(head_pushed())),
        request(connect_request::Body::PermissionRequest(
            permission_request(),
        )),
        request(connect_request::Body::PermissionRequest(
            unclassified_request(),
        )),
        request(connect_request::Body::PermissionRequest(redacted_request())),
        request(connect_request::Body::QuestionSetRequest(
            question_set_request(),
        )),
        request(connect_request::Body::MemoryAssessed(memory_assessed())),
    ]
}

fn memory_change() -> MemoryChange {
    MemoryChange {
        kind: MemoryChangeKind::Edit.into(),
        path: "stage/implement/gates.md".to_owned(),
        text_sha256: sha(),
    }
}

fn memory_assessed() -> MemoryAssessed {
    MemoryAssessed {
        request_id: "m1".to_owned(),
        store: Some(MemoryStoreTarget {}),
        change: Some(memory_change()),
        provenance: Some(MemoryProvenance {
            source: Some(memory_provenance::Source::Job(memory_provenance::Job {
                job_id: "j1".to_owned(),
                step: "write_code".to_owned(),
                pin: commit(),
            })),
        }),
        mode: MemoryApprovalMode::Judged.into(),
        threshold: 60,
        hard_triggers: vec!["secret".to_owned()],
        outcome: MemoryAssessmentOutcome::Pass.into(),
        definitions_commit: commit(),
        attempt_id: "a9".to_owned(),
        usage: None,
        document_sha256: sha(),
    }
}

fn head_pushed() -> HeadPushed {
    HeadPushed {
        request_id: "h1".to_owned(),
        repo_key: "mintswarm".to_owned(),
        branch: "mintswarm/641-approval-shape".to_owned(),
        previous_head: "9a".repeat(20),
        head: "9b".repeat(20),
        shape_kept: true,
    }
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
        memory_store: Some(memory_store()),
        definitions: Some(location()),
        settings: Some(location()),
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
        with(directive::Kind::ProposeMemoryRemoval(
            propose_memory_removal(),
        )),
    ]
}

fn propose_memory_removal() -> directive::ProposeMemoryRemoval {
    directive::ProposeMemoryRemoval {
        store: Some(MemoryStoreTarget {}),
        path: "stage/implement/leak.md".to_owned(),
        text_sha256: sha(),
        record_id: "r9".to_owned(),
    }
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
        granted(
            kinds_with_parameters()
                .into_iter()
                .map(|(kind, case)| step_of(kind, Some(case)))
                .chain(
                    KINDS_WITHOUT_PARAMETERS
                        .into_iter()
                        .map(|kind| step_of(kind, None)),
                )
                .collect(),
        ),
        response(connect_response::Body::CredentialResponse(credential())),
        response(connect_response::Body::CredentialResponse(denied())),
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
        response(connect_response::Body::HeadRecorded(HeadRecorded {
            request_id: "h1".to_owned(),
            recorded: false,
            detail: "no such repository".to_owned(),
        })),
        response(connect_response::Body::MemoryAssessmentRecorded(
            MemoryAssessmentRecorded {
                request_id: "m1".to_owned(),
                recorded: true,
                detail: String::new(),
                record_id: "r9".to_owned(),
            },
        )),
        response(connect_response::Body::MemoryAssessmentRecorded(
            MemoryAssessmentRecorded {
                request_id: "m1".to_owned(),
                recorded: false,
                detail: "the development service records no memory assessment".to_owned(),
                record_id: String::new(),
            },
        )),
        immediate(answer(
            PermissionDecision::Allow,
            Some(exact_rule(ItemRuleEffect::Allow)),
        )),
        immediate(PermissionAnswer {
            message: Some("use the gates instead".to_owned()),
            ..answer(PermissionDecision::Reject, Some(raw_deny()))
        }),
        immediate(answer(PermissionDecision::Reject, None)),
        response(connect_response::Body::PermissionAcknowledgement(
            PermissionAcknowledgement {
                request_id: "p1".to_owned(),
                result: Some(permission_acknowledgement::Result::JobOpened(
                    PermissionJobOpened {
                        interaction_id: "0194c1a2-0000-7000-8000-000000000009".to_owned(),
                    },
                )),
            },
        )),
        response(connect_response::Body::PermissionAnswered(
            permission_answered(),
        )),
        question_set_acknowledgement(Some(question_set_opened())),
        question_set_acknowledgement(Some(question_set_refused(
            QuestionSetRefusal::Violations,
            vec![set_violation()],
        ))),
        question_set_acknowledgement(Some(question_set_refused(
            QuestionSetRefusal::StaleFence,
            Vec::new(),
        ))),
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
    accepted(stage_assignment());
    accepted(step_assignment());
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
fn a_runner_level_blob_header_has_no_fence() {
    accepted(PutBlobRequest {
        part: Some(put_blob_request::Part::Header(PutBlobHeader {
            attempt_id: String::new(),
            lease_epoch: 0,
            ..put_blob_header()
        })),
    });
}

#[test]
fn a_partial_blob_fence_is_refused() {
    refused(
        PutBlobRequest {
            part: Some(put_blob_request::Part::Header(PutBlobHeader {
                lease_epoch: 0,
                ..put_blob_header()
            })),
        }
        .receive(),
        "mintswarm.runner.v1.PutBlobRequest",
        "part.header.lease_epoch",
        Rule::PartialFence,
    );
    refused(
        PutBlobRequest {
            part: Some(put_blob_request::Part::Header(PutBlobHeader {
                attempt_id: String::new(),
                ..put_blob_header()
            })),
        }
        .receive(),
        "mintswarm.runner.v1.PutBlobRequest",
        "part.header.attempt_id",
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
    refuses::<Assignment>();
    refuses::<HelloAccepted>();
    refuses::<HelloRejected>();
    refuses::<Directive>();
    refuses::<Credential>();
}

#[test]
fn a_message_a_link_returns_is_checked_on_its_own() {
    accepted(accepted_hello());
    accepted(HelloRejected {
        status: HelloRejectionStatus::UpgradeRequired.into(),
        detail: String::new(),
        min_protocol_minor: 2,
        plane_version: String::new(),
    });
    directives().into_iter().for_each(accepted);
    let Some(credential_response::Result::Credential(granted)) = credential().result else {
        panic!("the credential is kept");
    };
    accepted(granted);

    refused(
        HelloAccepted::default().receive(),
        "mintswarm.runner.v1.HelloAccepted",
        "session_id",
        Rule::EmptyId,
    );
    refused(
        HelloRejected::default().receive(),
        "mintswarm.runner.v1.HelloRejected",
        "status",
        Rule::Unspecified,
    );
    refused(
        Directive::default().receive(),
        "mintswarm.runner.v1.Directive",
        "directive_id",
        Rule::EmptyId,
    );
    refused(
        Credential::default().receive(),
        "mintswarm.runner.v1.Credential",
        "token",
        Rule::Missing,
    );
    refused(
        HelloAccepted {
            pending_directives: vec![Directive::default()],
            ..accepted_hello()
        }
        .receive(),
        "mintswarm.runner.v1.HelloAccepted",
        "pending_directives[0].directive_id",
        Rule::EmptyId,
    );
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
        Req::CredentialRequest(CredentialRequest::default()),
        Req::CredentialRequest(CredentialRequest {
            binding: Some(credential_request::Binding::Fetch(FetchBinding::default())),
            ..CredentialRequest::default()
        }),
        Req::CredentialRequest(CredentialRequest {
            binding: Some(credential_request::Binding::Push(PushBinding::default())),
            ..CredentialRequest::default()
        }),
        Req::CredentialRequest(CredentialRequest {
            target: Some(CredentialTarget::default()),
            fence: Some(CredentialFence::default()),
            binding: Some(credential_request::Binding::OpenPullRequest(
                OpenPullRequestBinding::default(),
            )),
            ..CredentialRequest::default()
        }),
        Req::PermissionRequest(PermissionRequest::default()),
        Req::PermissionRequest(PermissionRequest {
            command: Some(permission_request::Command::Commands(ShellCommands {
                commands: vec![ShellCommand {
                    redirections: vec![ShellRedirection::default()],
                    ..ShellCommand::default()
                }],
            })),
            ..PermissionRequest::default()
        }),
        Req::PermissionRequest(PermissionRequest {
            command: Some(permission_request::Command::RedactedText(String::new())),
            ..PermissionRequest::default()
        }),
        Req::QuestionSetRequest(QuestionSetRequest::default()),
        Req::QuestionSetRequest(QuestionSetRequest {
            questions: vec![Question::default()],
            ..QuestionSetRequest::default()
        }),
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
        Res::CredentialResponse(CredentialResponse::default()),
        Res::CredentialResponse(CredentialResponse {
            result: Some(credential_response::Result::Credential(
                Credential::default(),
            )),
            ..CredentialResponse::default()
        }),
        Res::CredentialResponse(CredentialResponse {
            result: Some(credential_response::Result::Denied(Denied::default())),
            ..CredentialResponse::default()
        }),
        Res::ClaimResult(ClaimResult {
            assignments: vec![Assignment {
                work: Some(assignment::Work::Stage(StageJob {
                    item_rules: vec![ItemRule::default()],
                    ..StageJob::default()
                })),
                ..Assignment::default()
            }],
            ..ClaimResult::default()
        }),
        Res::PermissionAcknowledgement(PermissionAcknowledgement::default()),
        Res::PermissionAcknowledgement(PermissionAcknowledgement {
            result: Some(permission_acknowledgement::Result::Answer(
                PermissionAnswer {
                    rule: Some(ItemRule::default()),
                    ..PermissionAnswer::default()
                },
            )),
            ..PermissionAcknowledgement::default()
        }),
        Res::PermissionAcknowledgement(PermissionAcknowledgement {
            result: Some(permission_acknowledgement::Result::JobOpened(
                PermissionJobOpened::default(),
            )),
            ..PermissionAcknowledgement::default()
        }),
        Res::PermissionAnswered(PermissionAnswered::default()),
        Res::PermissionAnswered(PermissionAnswered {
            answer: Some(PermissionAnswer::default()),
            ..PermissionAnswered::default()
        }),
        Res::QuestionSetAcknowledgement(QuestionSetAcknowledgement::default()),
        Res::QuestionSetAcknowledgement(QuestionSetAcknowledgement {
            result: Some(question_set_acknowledgement::Result::Opened(
                QuestionSetOpened {
                    assumptions: vec![String::new()],
                    ..QuestionSetOpened::default()
                },
            )),
            ..QuestionSetAcknowledgement::default()
        }),
        Res::QuestionSetAcknowledgement(QuestionSetAcknowledgement {
            result: Some(question_set_acknowledgement::Result::Refused(
                QuestionSetRefused {
                    violations: vec![QuestionSetViolation::default()],
                    ..QuestionSetRefused::default()
                },
            )),
            ..QuestionSetAcknowledgement::default()
        }),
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
            inputs: vec![InputRef {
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
            inputs: vec![InputRef {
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

const ASSIGNMENT: &str = "mintswarm.runner.v1.Assignment";

/// A step assignment whose `StepKind` this build does not know.
fn unknown_kind() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Step(StepJob {
            step: 99,
            parameters: None,
            ..step_job()
        })),
        ..step_assignment()
    }
}

#[test]
fn an_unknown_step_kind_passes_the_envelope_with_the_assignments_beside_it() {
    let message = granted(vec![unknown_kind(), step_assignment()]);
    let received = message.clone().receive().expect("the envelope is accepted");
    assert_eq!(received, message);
    let Some(connect_response::Body::ClaimResult(result)) = received.body else {
        panic!("the claim result is kept");
    };
    assert_eq!(result.assignments, vec![unknown_kind(), step_assignment()]);
    // An unknown kind skips the parameter checks, whatever case it carries.
    let mut odd = unknown_kind();
    if let Some(assignment::Work::Step(step)) = &mut odd.work {
        step.parameters = Some(step_job::Parameters::Commit(CommitParameters::default()));
    }
    accepted(granted(vec![odd]));
}

#[test]
fn assignment_receive_refuses_an_unknown_step_kind_as_unsupported() {
    let error = unknown_kind()
        .receive()
        .expect_err("an unknown kind is refused");
    assert_eq!(
        (error.message.as_str(), error.field.as_str(), &error.rule),
        (ASSIGNMENT, "work.step.step", &Rule::Unsupported { raw: 99 }),
        "{error}"
    );
    assert!(!error.rule.closes_stream());
    assert!(error.to_string().contains("unsupported"), "{error}");
    accepted(stage_assignment());
    accepted(step_assignment());
}

#[test]
fn a_fatal_violation_beside_an_unknown_step_kind_is_still_refused() {
    let mut broken = unknown_kind();
    broken.lease = None;
    refused(
        granted(vec![broken.clone()]).receive(),
        RESPONSE,
        &format!("{FIRST}.lease"),
        Rule::Missing,
    );
    let mut second = step_assignment();
    second.lease = None;
    refused(
        granted(vec![unknown_kind(), second]).receive(),
        RESPONSE,
        "body.claim_result.assignments[1].lease",
        Rule::Missing,
    );
    // The fatal rule comes first in the assignment's own check too.
    let error = broken.receive().expect_err("a missing lease is refused");
    assert_eq!(error.rule, Rule::Missing);
    assert!(error.rule.closes_stream());
}

#[test]
fn only_no_body_and_unsupported_keep_the_stream() {
    assert!(!Rule::NoBody.closes_stream());
    assert!(!Rule::Unsupported { raw: 99 }.closes_stream());
    for rule in [
        Rule::Missing,
        Rule::Unspecified,
        Rule::UnknownValue { raw: 99 },
        Rule::EmptyId,
        Rule::Zero,
        Rule::Exclusive,
        Rule::CaseMismatch,
        Rule::MalformedCommit,
    ] {
        assert!(rule.closes_stream(), "{rule:?}");
    }
}

#[test]
fn each_step_kind_takes_its_own_parameters_case() {
    let cases = kinds_with_parameters();
    for (index, (kind, case)) in cases.iter().enumerate() {
        accepted(granted(vec![step_of(*kind, Some(case.clone()))]));
        refused(
            granted(vec![step_of(*kind, None)]).receive(),
            RESPONSE,
            &format!("{FIRST}.work.step.parameters"),
            Rule::Missing,
        );
        let (_, other) = &cases[(index + 1) % cases.len()];
        let other_name = parameters_name(other);
        refused(
            granted(vec![step_of(*kind, Some(other.clone()))]).receive(),
            RESPONSE,
            &parameters_path(other_name),
            Rule::CaseMismatch,
        );
    }
    for kind in KINDS_WITHOUT_PARAMETERS {
        accepted(granted(vec![step_of(kind, None)]));
        for (_, case) in &cases {
            refused(
                granted(vec![step_of(kind, Some(case.clone()))]).receive(),
                RESPONSE,
                &parameters_path(parameters_name(case)),
                Rule::CaseMismatch,
            );
        }
    }
}

/// The oneof name of a step job's parameters.
fn parameters_name(case: &step_job::Parameters) -> &'static str {
    match case {
        step_job::Parameters::Push(_) => "push",
        step_job::Parameters::Gates(_) => "gates",
        step_job::Parameters::Commit(_) => "commit",
        step_job::Parameters::KeepRound(_) => "keep_round",
        step_job::Parameters::LandingFacts(_) => "landing_facts",
        step_job::Parameters::PermissionChange(_) => "permission_change",
    }
}

/// Refuses `case` at `field` of its parameters message with `rule`.
fn refused_parameters(case: step_job::Parameters, field: &str, rule: Rule) {
    let name = parameters_name(&case);
    refused(
        granted(vec![with_parameters(case)]).receive(),
        RESPONSE,
        &format!("{}.{field}", parameters_path(name)),
        rule,
    );
}

#[test]
fn push_parameters_need_their_fields_and_full_commit_ids() {
    use step_job::Parameters::Push;
    let push = |change: fn(&mut PushParameters)| {
        let mut parameters = push_parameters();
        change(&mut parameters);
        Push(parameters)
    };
    refused_parameters(push(|p| p.remote.clear()), "remote", Rule::Missing);
    refused_parameters(push(|p| p.branch.clear()), "branch", Rule::Missing);
    refused_parameters(
        push(|p| p.branch = "a..b".to_owned()),
        "branch",
        Rule::InvalidBranch,
    );
    refused_parameters(
        push(|p| p.work_branch = "a..b".to_owned()),
        "work_branch",
        Rule::InvalidBranch,
    );
    for head in [
        "9a9a9a9",
        &"9A".repeat(20),
        &"0".repeat(40),
        &"0".repeat(64),
    ] {
        let mut parameters = push_parameters();
        parameters.expected_remote_head = Some(head.to_owned());
        refused_parameters(
            Push(parameters),
            "expected_remote_head",
            Rule::MalformedCommit,
        );
    }
    for head in [Some("9a".repeat(20)), Some("9a".repeat(32)), None] {
        let mut parameters = push_parameters();
        parameters.expected_remote_head = head;
        accepted(granted(vec![with_parameters(Push(parameters))]));
    }
}

#[test]
fn gates_parameters_need_named_commands() {
    use step_job::Parameters::Gates;
    refused_parameters(
        Gates(GatesParameters { gates: Vec::new() }),
        "gates",
        Rule::Missing,
    );
    let gates = |change: fn(&mut GateCommand)| {
        let mut parameters = gates_parameters();
        change(&mut parameters.gates[0]);
        Gates(parameters)
    };
    refused_parameters(gates(|g| g.name.clear()), "gates[0].name", Rule::Missing);
    refused_parameters(
        gates(|g| g.command.clear()),
        "gates[0].command",
        Rule::Missing,
    );
    refused_parameters(
        gates(|g| g.timeout_seconds = Some(0)),
        "gates[0].timeout_seconds",
        Rule::Zero,
    );
    accepted(granted(vec![with_parameters(gates(|g| {
        g.timeout_seconds = Some(1);
    }))]));
}

#[test]
fn commit_parameters_need_a_message() {
    refused_parameters(
        step_job::Parameters::Commit(CommitParameters::default()),
        "message",
        Rule::Missing,
    );
}

#[test]
fn keep_round_parameters_need_a_kind_and_round() {
    use step_job::Parameters::KeepRound;
    let round = |change: fn(&mut KeepRoundParameters)| {
        let mut parameters = keep_round_parameters();
        change(&mut parameters);
        KeepRound(parameters)
    };
    refused_parameters(round(|r| r.kind = 0), "kind", Rule::Unspecified);
    refused_parameters(round(|r| r.kind = 9), "kind", Rule::UnknownValue { raw: 9 });
    refused_parameters(round(|r| r.round = 0), "round", Rule::Zero);
    refused_parameters(
        round(|r| r.kind = KeepRoundKind::Gates.into()),
        "no_address",
        Rule::Exclusive,
    );
    accepted(granted(vec![with_parameters(round(|r| {
        r.kind = KeepRoundKind::Gates.into();
        r.no_address = false;
    }))]));
    accepted(granted(vec![with_parameters(round(|r| {
        r.no_address = false
    }))]));
}

#[test]
fn landing_facts_parameters_need_the_landing_and_its_approval() {
    use step_job::Parameters::LandingFacts;
    let facts = |change: fn(&mut LandingFactsParameters)| {
        let mut parameters = landing_facts_parameters();
        change(&mut parameters);
        LandingFacts(parameters)
    };
    refused_parameters(facts(|f| f.remote.clear()), "remote", Rule::Missing);
    refused_parameters(facts(|f| f.pull_request = 0), "pull_request", Rule::Zero);
    refused_parameters(facts(|f| f.issue = 0), "issue", Rule::Zero);
    refused_parameters(facts(|f| f.approver.clear()), "approver", Rule::Missing);
    refused_parameters(
        facts(|f| f.approved_at = None),
        "approved_at",
        Rule::Missing,
    );
    accepted(granted(vec![with_parameters(facts(|f| {
        f.approval_url = Some("https://example.com/approval".to_owned());
        f.approval_id = Some("42".to_owned());
    }))]));
}

#[test]
fn keep_round_and_landing_facts_need_a_full_head() {
    for (kind, case) in kinds_with_parameters() {
        let needs_head = matches!(kind, StepKind::KeepRound | StepKind::LandingFacts);
        let with_head = |head: Option<String>| {
            let mut a = step_of(kind, Some(case.clone()));
            if let Some(assignment::Work::Step(step)) = &mut a.work {
                step.head = head;
            }
            granted(vec![a])
        };
        if !needs_head {
            accepted(with_head(None));
            continue;
        }
        let field = format!("{FIRST}.work.step.head");
        refused(with_head(None).receive(), RESPONSE, &field, Rule::Missing);
        for bad in [
            String::new(),
            "5656565".to_owned(),
            "5A".repeat(20),
            "0".repeat(40),
        ] {
            refused(
                with_head(Some(bad)).receive(),
                RESPONSE,
                &field,
                Rule::MalformedCommit,
            );
        }
        accepted(with_head(Some("56".repeat(32))));
    }
}

#[test]
fn set_optional_texts_and_permissions_are_not_empty() {
    use step_job::Parameters::LandingFacts;
    let mut facts = landing_facts_parameters();
    facts.approval_url = Some(String::new());
    refused_parameters(LandingFacts(facts), "approval_url", Rule::Missing);
    let mut facts = landing_facts_parameters();
    facts.approval_id = Some(String::new());
    refused_parameters(LandingFacts(facts), "approval_id", Rule::Missing);
    let m = CredentialResponse {
        result: Some(credential_response::Result::Credential(Credential {
            token: secret("token"),
            expires_at: at(),
            permissions: vec!["contents: write".to_owned(), String::new()],
        })),
        ..credential()
    };
    refused(
        response(connect_response::Body::CredentialResponse(m)).receive(),
        RESPONSE,
        "body.credential_response.result.credential.permissions[1]",
        Rule::Missing,
    );
}

#[test]
fn an_assignment_needs_an_attempt_number_and_a_valued_api_key() {
    let mut a = step_assignment();
    a.attempt_number = 0;
    refused(
        granted(vec![a]).receive(),
        RESPONSE,
        &format!("{FIRST}.attempt_number"),
        Rule::Zero,
    );
    let mut a = stage_assignment();
    a.api_key = secret("");
    refused(
        granted(vec![a]).receive(),
        RESPONSE,
        &format!("{FIRST}.api_key.value"),
        Rule::Missing,
    );
}

const CREDENTIAL_REQUEST: &str = "body.credential_request";

/// Refuses `m` as a `credential_request` at `field` with `rule`.
fn refused_request(m: CredentialRequest, field: &str, rule: Rule) {
    refused(
        request(connect_request::Body::CredentialRequest(m)).receive(),
        REQUEST,
        &format!("{CREDENTIAL_REQUEST}.{field}"),
        rule,
    );
}

/// A push request with its binding changed by `change`.
fn push_with(change: impl FnOnce(&mut PushBinding)) -> CredentialRequest {
    let mut binding = push_binding();
    change(&mut binding);
    CredentialRequest {
        binding: Some(credential_request::Binding::Push(binding)),
        ..push_request()
    }
}

#[test]
fn a_credential_request_needs_its_id_and_intention() {
    for valid in credential_requests() {
        let m = CredentialRequest {
            request_id: String::new(),
            ..valid.clone()
        };
        refused_request(m, "request_id", Rule::EmptyId);
        let m = CredentialRequest {
            binding: None,
            ..valid
        };
        refused_request(m, "binding", Rule::Missing);
    }
}

#[test]
fn credential_request_without_target_is_missing() {
    for valid in credential_requests() {
        let m = CredentialRequest {
            target: None,
            ..valid.clone()
        };
        refused_request(m, "target", Rule::Missing);
        let m = CredentialRequest {
            target: Some(CredentialTarget::default()),
            ..valid.clone()
        };
        refused_request(m, "target.place", Rule::Missing);
        let m = CredentialRequest {
            target: repo_target(""),
            ..valid.clone()
        };
        refused_request(m, "target.place.repo_key", Rule::Missing);
        let m = CredentialRequest {
            target: repo_target("a/b"),
            ..valid.clone()
        };
        refused_request(m, "target.place.repo_key", Rule::InvalidRepoKey);
        let m = CredentialRequest {
            target: location_target(0),
            ..valid.clone()
        };
        refused_request(m, "target.place.location.role", Rule::Unspecified);
        let m = CredentialRequest {
            target: location_target(9),
            ..valid.clone()
        };
        refused_request(
            m,
            "target.place.location.role",
            Rule::UnknownValue { raw: 9 },
        );
        for role in LOCATION_ROLES {
            accepted(request(connect_request::Body::CredentialRequest(
                CredentialRequest {
                    target: location_target(role.into()),
                    ..valid.clone()
                },
            )));
        }
        accepted(request(connect_request::Body::CredentialRequest(
            CredentialRequest {
                target: memory_store_target(),
                ..valid
            },
        )));
    }
}

#[test]
fn credential_request_with_a_partial_fence_is_refused() {
    for valid in credential_requests() {
        let with_fence = |change: fn(&mut CredentialFence)| {
            let mut fence = fence();
            change(&mut fence);
            CredentialRequest {
                fence: Some(fence),
                ..valid.clone()
            }
        };
        refused_request(
            with_fence(|f| f.job_id.clear()),
            "fence.job_id",
            Rule::EmptyId,
        );
        refused_request(
            with_fence(|f| f.attempt_id.clear()),
            "fence.attempt_id",
            Rule::EmptyId,
        );
        refused_request(
            with_fence(|f| f.lease_epoch = 0),
            "fence.lease_epoch",
            Rule::Zero,
        );
        refused_request(
            CredentialRequest {
                fence: Some(CredentialFence::default()),
                ..valid
            },
            "fence.job_id",
            Rule::EmptyId,
        );
    }
}

#[test]
fn credential_request_without_a_fence_is_accepted() {
    for valid in credential_requests() {
        for target in [
            repo_target("app"),
            memory_store_target(),
            location_target(LocationRole::Definitions.into()),
            location_target(LocationRole::Settings.into()),
        ] {
            accepted(request(connect_request::Body::CredentialRequest(
                CredentialRequest {
                    target,
                    fence: None,
                    ..valid.clone()
                },
            )));
        }
    }
}

/// An open-pull-request request with its binding changed by `change`.
fn open_pull_request_with(change: impl FnOnce(&mut OpenPullRequestBinding)) -> CredentialRequest {
    let mut binding = open_pull_request_binding();
    change(&mut binding);
    CredentialRequest {
        binding: Some(credential_request::Binding::OpenPullRequest(binding)),
        ..open_pull_request_request()
    }
}

#[test]
fn open_pull_request_needs_branches_and_a_full_commit() {
    let path = "binding.open_pull_request";
    refused_request(
        open_pull_request_with(|b| b.head_branch.clear()),
        &format!("{path}.head_branch"),
        Rule::Missing,
    );
    refused_request(
        open_pull_request_with(|b| b.base_branch.clear()),
        &format!("{path}.base_branch"),
        Rule::Missing,
    );
    refused_request(
        open_pull_request_with(|b| b.head_branch = "a..b".to_owned()),
        &format!("{path}.head_branch"),
        Rule::InvalidBranch,
    );
    refused_request(
        open_pull_request_with(|b| b.base_branch = "a..b".to_owned()),
        &format!("{path}.base_branch"),
        Rule::InvalidBranch,
    );
    for bad in [
        String::new(),
        "9a9a9a9".to_owned(),
        "0".repeat(40),
        "9A".repeat(20),
    ] {
        refused_request(
            open_pull_request_with(move |b| b.head_commit = bad),
            &format!("{path}.head_commit"),
            Rule::MalformedCommit,
        );
    }
    for good in ["9a".repeat(20), "9a".repeat(32)] {
        accepted(request(connect_request::Body::CredentialRequest(
            open_pull_request_with(move |b| b.head_commit = good),
        )));
    }
}

#[test]
fn memory_store_location_is_checked_when_present() {
    let register = "mintswarm.runner.v1.RegisterResponse";
    let ack = |accepted: HelloAccepted| {
        response(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(accepted)),
        }))
    };
    let path = "body.hello_ack.result.accepted.memory_store";
    for location in [Some(memory_store()), None] {
        accepted(RegisterResponse {
            memory_store: location.clone(),
            ..register_response()
        });
        accepted(ack(HelloAccepted {
            memory_store: location,
            ..accepted_hello()
        }));
    }
    type Case = (fn(&mut MemoryStoreLocation), &'static str, Rule);
    let cases: [Case; 3] = [
        (|m| m.remote.clear(), "remote", Rule::Missing),
        (|m| m.branch.clear(), "branch", Rule::Missing),
        (
            |m| m.branch = "a..b".to_owned(),
            "branch",
            Rule::InvalidBranch,
        ),
    ];
    for (change, field, rule) in cases {
        let mut location = memory_store();
        change(&mut location);
        refused(
            RegisterResponse {
                memory_store: Some(location.clone()),
                ..register_response()
            }
            .receive(),
            register,
            &format!("memory_store.{field}"),
            rule.clone(),
        );
        refused(
            ack(HelloAccepted {
                memory_store: Some(location),
                ..accepted_hello()
            })
            .receive(),
            RESPONSE,
            &format!("{path}.{field}"),
            rule,
        );
    }
}

#[test]
fn project_locations_are_checked_when_present() {
    let register = "mintswarm.runner.v1.RegisterResponse";
    let ack = |accepted: HelloAccepted| {
        response(connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(accepted)),
        }))
    };
    let path = "body.hello_ack.result.accepted";
    let registered = |name: &str, location: Option<ProjectLocation>| match name {
        "definitions" => RegisterResponse {
            definitions: location,
            ..register_response()
        },
        _ => RegisterResponse {
            settings: location,
            ..register_response()
        },
    };
    let hello = |name: &str, location: Option<ProjectLocation>| match name {
        "definitions" => ack(HelloAccepted {
            definitions: location,
            ..accepted_hello()
        }),
        _ => ack(HelloAccepted {
            settings: location,
            ..accepted_hello()
        }),
    };
    let root = ProjectLocation {
        path: String::new(),
        ..location()
    };
    for name in ["definitions", "settings"] {
        for location in [Some(location()), Some(root.clone()), None] {
            accepted(registered(name, location.clone()));
            accepted(hello(name, location));
        }
        type Case = (fn(&mut ProjectLocation), &'static str, Rule);
        let cases: [Case; 8] = [
            (|m| m.remote.clear(), "remote", Rule::Missing),
            (|m| m.git_ref.clear(), "git_ref", Rule::Missing),
            (
                |m| m.git_ref = "a..b".to_owned(),
                "git_ref",
                Rule::InvalidBranch,
            ),
            (
                |m| m.path = "/abs".to_owned(),
                "path",
                Rule::InvalidLocationPath,
            ),
            (
                |m| m.path = "a/./b".to_owned(),
                "path",
                Rule::InvalidLocationPath,
            ),
            (
                |m| m.path = "a/../b".to_owned(),
                "path",
                Rule::InvalidLocationPath,
            ),
            (
                |m| m.path = ".".to_owned(),
                "path",
                Rule::InvalidLocationPath,
            ),
            (
                |m| m.path = "..".to_owned(),
                "path",
                Rule::InvalidLocationPath,
            ),
        ];
        for (change, field, rule) in cases {
            let mut changed = location();
            change(&mut changed);
            refused(
                registered(name, Some(changed.clone())).receive(),
                register,
                &format!("{name}.{field}"),
                rule.clone(),
            );
            refused(
                hello(name, Some(changed)).receive(),
                RESPONSE,
                &format!("{path}.{name}.{field}"),
                rule,
            );
        }
    }
}

#[test]
fn a_credential_binding_needs_its_fields() {
    refused_request(
        push_with(|b| b.branch.clear()),
        "binding.push.branch",
        Rule::Missing,
    );
    refused_request(
        push_with(|b| b.branch = "a..b".to_owned()),
        "binding.push.branch",
        Rule::InvalidBranch,
    );
    refused_request(
        push_with(|b| b.changes_bundle_sha256 = "AB".repeat(32)),
        "binding.push.changes_bundle_sha256",
        Rule::MalformedSha256,
    );
    for bad in [
        String::new(),
        "9a9a9a9".to_owned(),
        "9A".repeat(20),
        "0".repeat(40),
        "0".repeat(64),
        "9a".repeat(21),
    ] {
        let value = bad.clone();
        refused_request(
            push_with(move |b| b.commit = value),
            "binding.push.commit",
            Rule::MalformedCommit,
        );
        refused_request(
            push_with(move |b| b.expected_remote_head = Some(bad)),
            "binding.push.expected_remote_head",
            Rule::MalformedCommit,
        );
    }
    for good in ["9a".repeat(20), "9a".repeat(32)] {
        let value = good.clone();
        accepted(request(connect_request::Body::CredentialRequest(
            push_with(move |b| b.commit = value),
        )));
        accepted(request(connect_request::Body::CredentialRequest(
            push_with(move |b| b.expected_remote_head = Some(good)),
        )));
    }
}

#[test]
fn a_credential_response_carries_a_credential_or_a_known_denial() {
    let path = "body.credential_response";
    let refused_response = |m: CredentialResponse, field: &str, rule: Rule| {
        refused(
            response(connect_response::Body::CredentialResponse(m)).receive(),
            RESPONSE,
            &format!("{path}.{field}"),
            rule,
        );
    };
    for valid in [credential(), denied()] {
        let m = CredentialResponse {
            request_id: String::new(),
            ..valid.clone()
        };
        refused_response(m, "request_id", Rule::EmptyId);
        let m = CredentialResponse {
            result: None,
            ..valid
        };
        refused_response(m, "result", Rule::Missing);
    }
    let with_credential = |change: fn(&mut Credential)| {
        let mut granted = Credential {
            token: secret("token"),
            expires_at: at(),
            permissions: Vec::new(),
        };
        change(&mut granted);
        CredentialResponse {
            result: Some(credential_response::Result::Credential(granted)),
            ..credential()
        }
    };
    refused_response(
        with_credential(|c| c.token = None),
        "result.credential.token",
        Rule::Missing,
    );
    refused_response(
        with_credential(|c| c.token = secret("")),
        "result.credential.token.value",
        Rule::Missing,
    );
    refused_response(
        with_credential(|c| c.expires_at = None),
        "result.credential.expires_at",
        Rule::Missing,
    );
    accepted(response(connect_response::Body::CredentialResponse(
        with_credential(|_| {}),
    )));
    for (reason, rule) in [(0, Rule::Unspecified), (9, Rule::UnknownValue { raw: 9 })] {
        let m = CredentialResponse {
            result: Some(credential_response::Result::Denied(Denied {
                reason,
                detail: String::new(),
            })),
            ..denied()
        };
        refused_response(m, "result.denied.reason", rule);
    }
}

#[test]
fn the_default_instance_of_each_new_checked_case_is_refused() {
    let refused_field = |error: ReceiveError| assert!(!error.field.is_empty(), "{error}");
    for case in [
        step_job::Parameters::Push(PushParameters::default()),
        step_job::Parameters::Gates(GatesParameters::default()),
        step_job::Parameters::Gates(GatesParameters {
            gates: vec![GateCommand::default()],
        }),
        step_job::Parameters::Commit(CommitParameters::default()),
        step_job::Parameters::KeepRound(KeepRoundParameters::default()),
        step_job::Parameters::LandingFacts(LandingFactsParameters::default()),
    ] {
        refused_field(
            granted(vec![with_parameters(case)])
                .receive()
                .expect_err("the default parameters are refused"),
        );
    }
    for body in [
        CredentialRequest::default(),
        CredentialRequest {
            target: Some(CredentialTarget::default()),
            ..fetch_request()
        },
        CredentialRequest {
            fence: Some(CredentialFence::default()),
            ..fetch_request()
        },
        CredentialRequest {
            binding: Some(credential_request::Binding::Push(PushBinding::default())),
            ..push_request()
        },
        CredentialRequest {
            binding: Some(credential_request::Binding::OpenPullRequest(
                OpenPullRequestBinding::default(),
            )),
            ..open_pull_request_request()
        },
    ] {
        refused_field(
            request(connect_request::Body::CredentialRequest(body))
                .receive()
                .expect_err("the default request is refused"),
        );
    }
    for body in [
        CredentialResponse::default(),
        CredentialResponse {
            result: Some(credential_response::Result::Credential(
                Credential::default(),
            )),
            ..credential()
        },
        CredentialResponse {
            result: Some(credential_response::Result::Denied(Denied::default())),
            ..denied()
        },
    ] {
        refused_field(
            response(connect_response::Body::CredentialResponse(body))
                .receive()
                .expect_err("the default response is refused"),
        );
    }
}

#[test]
fn the_new_rules_display_their_wording() {
    assert_eq!(
        Rule::CaseMismatch.to_string(),
        "is a case that does not match its selector"
    );
    assert_eq!(
        Rule::MalformedCommit.to_string(),
        "is not a full non-zero commit id of 40 or 64 lowercase hex characters"
    );
    assert_eq!(
        Rule::Unsupported { raw: 99 }.to_string(),
        "has the step kind 99, which is unsupported"
    );
    assert_eq!(Rule::OutOfRange.to_string(), "lies outside its range");
    assert!(Rule::OutOfRange.closes_stream());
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

#[test]
fn a_head_pushed_needs_its_id_repository_branch_and_commits() {
    let refused_pushed = |change: fn(&mut HeadPushed), field: &str, rule: Rule| {
        let mut m = head_pushed();
        change(&mut m);
        refused(
            request(connect_request::Body::HeadPushed(m)).receive(),
            REQUEST,
            &format!("body.head_pushed.{field}"),
            rule,
        );
    };
    refused_pushed(|m| m.request_id.clear(), "request_id", Rule::EmptyId);
    refused_pushed(|m| m.repo_key.clear(), "repo_key", Rule::Missing);
    refused_pushed(
        |m| m.repo_key = "a/b".to_owned(),
        "repo_key",
        Rule::InvalidRepoKey,
    );
    refused_pushed(|m| m.branch.clear(), "branch", Rule::Missing);
    refused_pushed(
        |m| m.branch = "a..b".to_owned(),
        "branch",
        Rule::InvalidBranch,
    );
    refused_pushed(
        |m| m.previous_head = "0".repeat(40),
        "previous_head",
        Rule::MalformedCommit,
    );
    refused_pushed(
        |m| m.head = "9a9a9a9".to_owned(),
        "head",
        Rule::MalformedCommit,
    );
    accepted(request(connect_request::Body::HeadPushed(HeadPushed {
        shape_kept: false,
        head: "9c".repeat(32),
        ..head_pushed()
    })));
}

#[test]
fn a_head_recorded_needs_its_id() {
    refused(
        response(connect_response::Body::HeadRecorded(HeadRecorded {
            request_id: String::new(),
            recorded: true,
            detail: String::new(),
        }))
        .receive(),
        RESPONSE,
        "body.head_recorded.request_id",
        Rule::EmptyId,
    );
    accepted(response(connect_response::Body::HeadRecorded(
        HeadRecorded {
            request_id: "h1".to_owned(),
            recorded: true,
            detail: String::new(),
        },
    )));
}

const PERMISSION_REQUEST: &str = "body.permission_request";

/// Refuses `m`, sent as a permission request, at `field` with `rule`.
fn refused_permission_request(m: PermissionRequest, field: &str, rule: Rule) {
    refused(
        request(connect_request::Body::PermissionRequest(m)).receive(),
        REQUEST,
        &format!("{PERMISSION_REQUEST}.{field}"),
        rule,
    );
}

#[test]
fn a_permission_request_keeps_its_command_shape() {
    accepted(request(connect_request::Body::PermissionRequest(
        permission_request(),
    )));
    accepted(request(connect_request::Body::PermissionRequest(
        unclassified_request(),
    )));
    accepted(request(connect_request::Body::PermissionRequest(
        redacted_request(),
    )));

    // `redacted` is true exactly for the redacted text.
    refused_permission_request(
        PermissionRequest {
            redacted: true,
            ..permission_request()
        },
        "command.commands",
        Rule::CaseMismatch,
    );
    refused_permission_request(
        PermissionRequest {
            redacted: true,
            ..unclassified_request()
        },
        "command.unclassified_text",
        Rule::CaseMismatch,
    );
    refused_permission_request(
        PermissionRequest {
            redacted: false,
            ..redacted_request()
        },
        "command.redacted_text",
        Rule::CaseMismatch,
    );
    // A redacted request carries no suggestion.
    refused_permission_request(
        PermissionRequest {
            suggestion: Some("curl".to_owned()),
            ..redacted_request()
        },
        "suggestion",
        Rule::Exclusive,
    );
    refused_permission_request(
        PermissionRequest {
            suggestion: Some(String::new()),
            ..permission_request()
        },
        "suggestion",
        Rule::Missing,
    );

    // The command case and its contents.
    refused_permission_request(
        PermissionRequest {
            command: None,
            ..permission_request()
        },
        "command",
        Rule::Missing,
    );
    refused_permission_request(
        PermissionRequest {
            command: Some(permission_request::Command::Commands(
                ShellCommands::default(),
            )),
            ..permission_request()
        },
        "command.commands.commands",
        Rule::Missing,
    );
    refused_permission_request(
        PermissionRequest {
            command: Some(permission_request::Command::Commands(ShellCommands {
                commands: vec![ShellCommand::default()],
            })),
            ..permission_request()
        },
        "command.commands.commands[0].argv",
        Rule::Missing,
    );
    refused_permission_request(
        PermissionRequest {
            command: Some(permission_request::Command::Commands(ShellCommands {
                commands: vec![ShellCommand {
                    argv: vec!["cat".to_owned()],
                    redirections: vec![ShellRedirection::default()],
                    unquoted_glob: false,
                }],
            })),
            ..permission_request()
        },
        "command.commands.commands[0].redirections[0].operator",
        Rule::Unspecified,
    );
    refused_permission_request(
        PermissionRequest {
            command: Some(permission_request::Command::UnclassifiedText(String::new())),
            ..unclassified_request()
        },
        "command.unclassified_text",
        Rule::Missing,
    );
    refused_permission_request(
        PermissionRequest {
            command: Some(permission_request::Command::RedactedText(String::new())),
            ..redacted_request()
        },
        "command.redacted_text",
        Rule::Missing,
    );

    // The request id, the fence, the agent, the digest and the trace.
    refused_permission_request(
        PermissionRequest {
            request_id: String::new(),
            ..permission_request()
        },
        "request_id",
        Rule::EmptyId,
    );
    refused_permission_request(
        PermissionRequest {
            attempt_id: String::new(),
            ..permission_request()
        },
        "attempt_id",
        Rule::EmptyId,
    );
    refused_permission_request(
        PermissionRequest {
            lease_epoch: 0,
            ..permission_request()
        },
        "lease_epoch",
        Rule::Zero,
    );
    refused_permission_request(
        PermissionRequest {
            agent: String::new(),
            ..permission_request()
        },
        "agent",
        Rule::Missing,
    );
    refused_permission_request(
        PermissionRequest {
            command_sha256: "AB".repeat(32),
            ..permission_request()
        },
        "command_sha256",
        Rule::MalformedSha256,
    );
    refused_permission_request(
        PermissionRequest {
            trace: String::new(),
            ..permission_request()
        },
        "trace",
        Rule::Missing,
    );
}

const QUESTION_SET_REQUEST: &str = "body.question_set_request";

#[test]
fn a_question_set_request_carries_its_fence_and_questions() {
    let refuses = |m: QuestionSetRequest, field: &str, rule: Rule| {
        refused(
            request(connect_request::Body::QuestionSetRequest(m)).receive(),
            REQUEST,
            &format!("{QUESTION_SET_REQUEST}.{field}"),
            rule,
        );
    };
    accepted(request(connect_request::Body::QuestionSetRequest(
        question_set_request(),
    )));
    // A question that breaks its own rules still passes the wire: the plane
    // answers it with the violations.
    accepted(request(connect_request::Body::QuestionSetRequest(
        QuestionSetRequest {
            questions: vec![Question::default()],
            ..question_set_request()
        },
    )));
    refuses(
        QuestionSetRequest {
            request_id: String::new(),
            ..question_set_request()
        },
        "request_id",
        Rule::EmptyId,
    );
    refuses(
        QuestionSetRequest {
            job_id: String::new(),
            ..question_set_request()
        },
        "job_id",
        Rule::EmptyId,
    );
    refuses(
        QuestionSetRequest {
            attempt_id: String::new(),
            ..question_set_request()
        },
        "attempt_id",
        Rule::EmptyId,
    );
    refuses(
        QuestionSetRequest {
            lease_epoch: 0,
            ..question_set_request()
        },
        "lease_epoch",
        Rule::Zero,
    );
    refuses(
        QuestionSetRequest {
            agent: String::new(),
            ..question_set_request()
        },
        "agent",
        Rule::Missing,
    );
    refuses(
        QuestionSetRequest {
            questions: Vec::new(),
            ..question_set_request()
        },
        "questions",
        Rule::Missing,
    );
}

#[test]
fn a_question_set_acknowledgement_is_opened_or_refused() {
    const AT: &str = "body.question_set_acknowledgement";
    accepted(question_set_acknowledgement(Some(question_set_opened())));
    accepted(question_set_acknowledgement(Some(
        question_set_acknowledgement::Result::Opened(QuestionSetOpened {
            reference: "s1".to_owned(),
            assumptions: Vec::new(),
            blocks: true,
        }),
    )));
    accepted(question_set_acknowledgement(Some(question_set_refused(
        QuestionSetRefusal::Violations,
        vec![set_violation()],
    ))));
    accepted(question_set_acknowledgement(Some(question_set_refused(
        QuestionSetRefusal::StaleFence,
        Vec::new(),
    ))));
    let refuses = |result, field: &str, rule: Rule| {
        refused(
            question_set_acknowledgement(result).receive(),
            RESPONSE,
            &format!("{AT}.{field}"),
            rule,
        );
    };
    refuses(None, "result", Rule::Missing);
    refuses(
        Some(question_set_acknowledgement::Result::Opened(
            QuestionSetOpened {
                reference: String::new(),
                ..QuestionSetOpened::default()
            },
        )),
        "result.opened.reference",
        Rule::Missing,
    );
    refuses(
        Some(question_set_acknowledgement::Result::Opened(
            QuestionSetOpened {
                reference: "s1".to_owned(),
                assumptions: vec!["s1/q1".to_owned(), String::new()],
                blocks: false,
            },
        )),
        "result.opened.assumptions[1]",
        Rule::Missing,
    );
    refuses(
        Some(question_set_refused(
            QuestionSetRefusal::Unspecified,
            Vec::new(),
        )),
        "result.refused.reason",
        Rule::Unspecified,
    );
    refuses(
        Some(question_set_acknowledgement::Result::Refused(
            QuestionSetRefused {
                reason: 9,
                violations: Vec::new(),
            },
        )),
        "result.refused.reason",
        Rule::UnknownValue { raw: 9 },
    );
    refuses(
        Some(question_set_refused(
            QuestionSetRefusal::Violations,
            Vec::new(),
        )),
        "result.refused.violations",
        Rule::Missing,
    );
    refuses(
        Some(question_set_refused(
            QuestionSetRefusal::StaleFence,
            vec![set_violation()],
        )),
        "result.refused.violations",
        Rule::Exclusive,
    );
    refuses(
        Some(question_set_refused(
            QuestionSetRefusal::Violations,
            vec![QuestionSetViolation {
                rule: String::new(),
                ..set_violation()
            }],
        )),
        "result.refused.violations[0].rule",
        Rule::Missing,
    );
    refuses(
        Some(question_set_refused(
            QuestionSetRefusal::Violations,
            vec![QuestionSetViolation {
                message: String::new(),
                ..set_violation()
            }],
        )),
        "result.refused.violations[0].message",
        Rule::Missing,
    );
    refused(
        response(connect_response::Body::QuestionSetAcknowledgement(
            QuestionSetAcknowledgement {
                request_id: String::new(),
                result: Some(question_set_opened()),
            },
        ))
        .receive(),
        RESPONSE,
        &format!("{AT}.request_id"),
        Rule::EmptyId,
    );
}

#[test]
fn a_permission_acknowledgement_is_an_answer_or_job_opened() {
    let acknowledgement = |result| {
        response(connect_response::Body::PermissionAcknowledgement(
            PermissionAcknowledgement {
                request_id: "p1".to_owned(),
                result,
            },
        ))
    };
    accepted(acknowledgement(Some(
        permission_acknowledgement::Result::Answer(answer(PermissionDecision::Allow, None)),
    )));
    accepted(acknowledgement(Some(
        permission_acknowledgement::Result::JobOpened(PermissionJobOpened {
            interaction_id: "0194c1a2-0000-7000-8000-000000000009".to_owned(),
        }),
    )));
    refused(
        acknowledgement(None).receive(),
        RESPONSE,
        "body.permission_acknowledgement.result",
        Rule::Missing,
    );
    refused(
        acknowledgement(Some(permission_acknowledgement::Result::JobOpened(
            PermissionJobOpened::default(),
        )))
        .receive(),
        RESPONSE,
        "body.permission_acknowledgement.result.job_opened.interaction_id",
        Rule::EmptyId,
    );
    refused(
        response(connect_response::Body::PermissionAcknowledgement(
            PermissionAcknowledgement {
                request_id: String::new(),
                ..PermissionAcknowledgement::default()
            },
        ))
        .receive(),
        RESPONSE,
        "body.permission_acknowledgement.request_id",
        Rule::EmptyId,
    );
}

#[test]
fn a_permission_answer_keeps_its_decision_and_rule() {
    let path = "body.permission_acknowledgement.result.answer";
    let refuses = |m: PermissionAnswer, field: &str, rule: Rule| {
        refused(
            immediate(m).receive(),
            RESPONSE,
            &format!("{path}.{field}"),
            rule,
        );
    };
    accepted(immediate(answer(
        PermissionDecision::AllowSimilar,
        Some(prefix_allow()),
    )));
    accepted(immediate(answer(
        PermissionDecision::Reject,
        Some(exact_rule(ItemRuleEffect::Deny)),
    )));

    refuses(
        answer(PermissionDecision::Unspecified, None),
        "decision",
        Rule::Unspecified,
    );
    refuses(
        PermissionAnswer {
            message: Some("go ahead".to_owned()),
            ..answer(PermissionDecision::Allow, None)
        },
        "message",
        Rule::Exclusive,
    );
    refuses(
        PermissionAnswer {
            message: Some(String::new()),
            ..answer(PermissionDecision::Reject, None)
        },
        "message",
        Rule::Missing,
    );
    refuses(
        answer(PermissionDecision::AllowSimilar, None),
        "rule",
        Rule::Missing,
    );
    refuses(
        answer(
            PermissionDecision::AllowSimilar,
            Some(exact_rule(ItemRuleEffect::Allow)),
        ),
        "rule.kind",
        Rule::Mismatch,
    );
    refuses(
        answer(PermissionDecision::Allow, Some(prefix_allow())),
        "rule.kind",
        Rule::Mismatch,
    );
    refuses(
        answer(
            PermissionDecision::Reject,
            Some(ItemRule {
                effect: ItemRuleEffect::Deny.into(),
                ..prefix_allow()
            }),
        ),
        "rule.kind",
        Rule::Mismatch,
    );
    refuses(
        answer(PermissionDecision::Allow, Some(raw_deny())),
        "rule.effect",
        Rule::Mismatch,
    );
    refuses(
        answer(
            PermissionDecision::Reject,
            Some(exact_rule(ItemRuleEffect::Allow)),
        ),
        "rule.effect",
        Rule::Mismatch,
    );
    refuses(
        answer(
            PermissionDecision::AllowSimilar,
            Some(ItemRule {
                effect: ItemRuleEffect::Deny.into(),
                ..prefix_allow()
            }),
        ),
        "rule.effect",
        Rule::Mismatch,
    );
}

#[test]
fn a_stage_job_needs_its_policy_and_well_formed_item_rules() {
    let stage = |job: StageJob| {
        granted(vec![Assignment {
            work: Some(assignment::Work::Stage(job)),
            ..stage_assignment()
        }])
    };
    let path = format!("{FIRST}.work.stage");
    let refuses = |job: StageJob, field: &str, rule: Rule| {
        refused(
            stage(job).receive(),
            RESPONSE,
            &format!("{path}.{field}"),
            rule,
        );
    };
    let with_rule = |rule: ItemRule| StageJob {
        item_rules: vec![rule],
        ..stage_job()
    };
    accepted(stage(with_rule(exact_rule(ItemRuleEffect::Deny))));

    refuses(
        StageJob {
            policy_sha256: String::new(),
            ..stage_job()
        },
        "policy_sha256",
        Rule::MalformedSha256,
    );
    refuses(
        StageJob {
            policy_sha256: "ab".repeat(31),
            ..stage_job()
        },
        "policy_sha256",
        Rule::MalformedSha256,
    );
    refuses(
        with_rule(ItemRule {
            kind: ItemRuleKind::Unspecified.into(),
            ..prefix_allow()
        }),
        "item_rules[0].kind",
        Rule::Unspecified,
    );
    refuses(
        with_rule(ItemRule {
            effect: ItemRuleEffect::Unspecified.into(),
            ..prefix_allow()
        }),
        "item_rules[0].effect",
        Rule::Unspecified,
    );
    refuses(
        with_rule(ItemRule {
            target: None,
            ..prefix_allow()
        }),
        "item_rules[0].target",
        Rule::Missing,
    );
    refuses(
        with_rule(ItemRule {
            target: Some(item_rule::Target::Matcher("curl".to_owned())),
            ..raw_deny()
        }),
        "item_rules[0].target.matcher",
        Rule::CaseMismatch,
    );
    refuses(
        with_rule(ItemRule {
            target: Some(item_rule::Target::Digest(sha())),
            ..prefix_allow()
        }),
        "item_rules[0].target.digest",
        Rule::CaseMismatch,
    );
    refuses(
        with_rule(ItemRule {
            target: Some(item_rule::Target::Matcher(String::new())),
            ..prefix_allow()
        }),
        "item_rules[0].target.matcher",
        Rule::Missing,
    );
    refuses(
        with_rule(ItemRule {
            target: Some(item_rule::Target::Digest("ab".repeat(31))),
            ..raw_deny()
        }),
        "item_rules[0].target.digest",
        Rule::MalformedSha256,
    );
    accepted(stage(with_rule(ItemRule {
        message: Some("use the gates instead".to_owned()),
        ..raw_deny()
    })));
    refuses(
        with_rule(ItemRule {
            message: Some("go ahead".to_owned()),
            ..prefix_allow()
        }),
        "item_rules[0].message",
        Rule::Exclusive,
    );
    refuses(
        with_rule(ItemRule {
            message: Some(String::new()),
            ..raw_deny()
        }),
        "item_rules[0].message",
        Rule::Missing,
    );
}

#[test]
fn a_later_permission_answer_needs_its_fence_and_request() {
    let path = "body.permission_answered";
    let refuses = |m: PermissionAnswered, field: &str, rule: Rule| {
        refused(
            response(connect_response::Body::PermissionAnswered(m)).receive(),
            RESPONSE,
            &format!("{path}.{field}"),
            rule,
        );
    };
    refuses(
        PermissionAnswered {
            request_id: String::new(),
            ..permission_answered()
        },
        "request_id",
        Rule::EmptyId,
    );
    refuses(
        PermissionAnswered {
            job_id: String::new(),
            ..permission_answered()
        },
        "job_id",
        Rule::EmptyId,
    );
    refuses(
        PermissionAnswered {
            attempt_id: String::new(),
            ..permission_answered()
        },
        "attempt_id",
        Rule::EmptyId,
    );
    refuses(
        PermissionAnswered {
            lease_epoch: 0,
            ..permission_answered()
        },
        "lease_epoch",
        Rule::Zero,
    );
    refuses(
        PermissionAnswered {
            answer: None,
            ..permission_answered()
        },
        "answer",
        Rule::Missing,
    );
    refuses(
        PermissionAnswered {
            answer: Some(answer(PermissionDecision::AllowSimilar, None)),
            ..permission_answered()
        },
        "answer.rule",
        Rule::Missing,
    );
}

#[test]
fn permission_change_parameters_need_the_authorisation_and_their_files() {
    use step_job::Parameters::PermissionChange;
    let change = |edit: fn(&mut PermissionChangeParameters)| {
        let mut parameters = permission_change_parameters();
        edit(&mut parameters);
        PermissionChange(parameters)
    };
    accepted(granted(vec![with_parameters(change(|c| {
        c.location_path = "teams/web".to_owned();
    }))]));
    refused_parameters(
        change(|c| c.authorisation_id.clear()),
        "authorisation_id",
        Rule::EmptyId,
    );
    refused_parameters(change(|c| c.remote.clear()), "remote", Rule::Missing);
    refused_parameters(
        change(|c| c.base_branch.clear()),
        "base_branch",
        Rule::Missing,
    );
    refused_parameters(
        change(|c| c.base_branch = "bad..branch".to_owned()),
        "base_branch",
        Rule::InvalidBranch,
    );
    refused_parameters(
        change(|c| c.head_branch = "bad branch".to_owned()),
        "head_branch",
        Rule::InvalidBranch,
    );
    refused_parameters(change(|c| c.login.clear()), "login", Rule::Missing);
    refused_parameters(change(|c| c.files.clear()), "files", Rule::Missing);
    refused_parameters(
        change(|c| c.files[0].path.clear()),
        "files[0].path",
        Rule::Missing,
    );
    refused_parameters(
        change(|c| c.files[0].change = None),
        "files[0].change",
        Rule::Missing,
    );
    for bad in ["9a".repeat(19), "0".repeat(40), "9A".repeat(20)] {
        let mut parameters = permission_change_parameters();
        parameters.files[1].base_blob = Some(bad);
        refused_parameters(
            PermissionChange(parameters),
            "files[1].base_blob",
            Rule::MalformedCommit,
        );
    }
}

/// Source references of `sources`, each a locator and its forks.
fn sources(sources: &[(&str, &[&str])]) -> Option<SourceRefs> {
    Some(SourceRefs {
        sources: sources
            .iter()
            .map(|(locator, forks)| source_refs::SourceRepo {
                locator: (*locator).to_owned(),
                forks: forks.iter().map(|fork| (*fork).to_owned()).collect(),
            })
            .collect(),
    })
}

/// A stage and a step assignment whose jobs carry `refs`, each with the path
/// of its job.
fn with_sources(refs: &Option<SourceRefs>) -> [(Assignment, &'static str); 2] {
    [
        (
            Assignment {
                work: Some(assignment::Work::Stage(StageJob {
                    sources: refs.clone(),
                    ..stage_job()
                })),
                ..stage_assignment()
            },
            "work.stage",
        ),
        (
            Assignment {
                work: Some(assignment::Work::Step(StepJob {
                    sources: refs.clone(),
                    ..step_job()
                })),
                ..step_assignment()
            },
            "work.step",
        ),
    ]
}

/// Asserts that a stage and a step assignment carrying `refs` are refused
/// with `rule` at `field` under `sources` of the job.
fn refused_sources(refs: Option<SourceRefs>, field: &str, rule: &Rule) {
    for (message, job) in with_sources(&refs) {
        refused(
            message.receive(),
            ASSIGNMENT,
            &format!("{job}.sources.{field}"),
            rule.clone(),
        );
    }
}

#[test]
fn an_assignment_accepts_well_formed_source_refs() {
    let good = [
        None,
        Some(SourceRefs::default()),
        sources(&[
            ("upstream/repo", &["mintswarm/repo", "Mintswarm/Repo"]),
            ("other/tool", &["mintswarm/repo"]),
            ("third/lib", &[]),
        ]),
    ];
    for refs in good {
        for (message, _) in with_sources(&refs) {
            accepted(message);
        }
    }
}

#[test]
fn an_assignment_refuses_a_malformed_source_or_fork_locator() {
    for bad in ["no-slash", "bad owner/x", "owner/", "/name"] {
        refused_sources(
            sources(&[(bad, &[])]),
            "sources[0].locator",
            &Rule::InvalidRepoLocator,
        );
        refused_sources(
            sources(&[("upstream/repo", &["mintswarm/repo", bad])]),
            "sources[0].forks[1]",
            &Rule::InvalidRepoLocator,
        );
    }
    refused_sources(sources(&[("", &[])]), "sources[0].locator", &Rule::Missing);
    refused_sources(
        sources(&[("upstream/repo", &[""])]),
        "sources[0].forks[0]",
        &Rule::Missing,
    );
}

#[test]
fn an_assignment_refuses_a_source_listed_twice_ignoring_ascii_case() {
    refused_sources(
        sources(&[("owner/repo", &[]), ("Owner/Repo", &[])]),
        "sources[1].locator",
        &Rule::DuplicateSource,
    );
    refused_sources(
        sources(&[("a/b", &[]), ("owner/repo", &[]), ("owner/repo", &[])]),
        "sources[2].locator",
        &Rule::DuplicateSource,
    );
}

#[test]
fn the_source_rules_close_the_stream() {
    assert!(Rule::InvalidRepoLocator.closes_stream());
    assert!(Rule::DuplicateSource.closes_stream());
}

#[test]
fn a_jobs_source_refs_refuse_at_the_jobs_root() {
    let refs = sources(&[("owner/repo", &[]), ("OWNER/repo", &[])]);
    refused(
        StageJob {
            sources: refs.clone(),
            ..stage_job()
        }
        .source_refs(),
        "mintswarm.runner.v1.StageJob",
        "sources.sources[1].locator",
        Rule::DuplicateSource,
    );
    refused(
        StepJob {
            sources: sources(&[("upstream/repo", &["bad"])]),
            ..step_job()
        }
        .source_refs(),
        "mintswarm.runner.v1.StepJob",
        "sources.sources[0].forks[0]",
        Rule::InvalidRepoLocator,
    );
}

/// Refuses a `memory_assessed` changed by `change` at `field` with `rule`.
fn refused_assessed(change: impl FnOnce(&mut MemoryAssessed), field: &str, rule: Rule) {
    let mut m = memory_assessed();
    change(&mut m);
    refused(
        request(connect_request::Body::MemoryAssessed(m)).receive(),
        REQUEST,
        &format!("body.memory_assessed.{field}"),
        rule,
    );
}

#[test]
fn a_memory_assessed_needs_its_ids_change_provenance_mode_and_outcome() {
    refused_assessed(|m| m.request_id.clear(), "request_id", Rule::EmptyId);
    refused_assessed(|m| m.store = None, "store", Rule::Missing);
    refused_assessed(|m| m.change = None, "change", Rule::Missing);
    refused_assessed(
        |m| m.change.as_mut().expect("a change").kind = 0,
        "change.kind",
        Rule::Unspecified,
    );
    refused_assessed(
        |m| m.change.as_mut().expect("a change").path.clear(),
        "change.path",
        Rule::Missing,
    );
    refused_assessed(
        |m| m.change.as_mut().expect("a change").text_sha256 = "AB".repeat(32),
        "change.text_sha256",
        Rule::MalformedSha256,
    );
    refused_assessed(|m| m.provenance = None, "provenance", Rule::Missing);
    refused_assessed(
        |m| m.provenance = Some(MemoryProvenance { source: None }),
        "provenance.source",
        Rule::Missing,
    );
    let job = |change: fn(&mut memory_provenance::Job)| {
        move |m: &mut MemoryAssessed| {
            if let Some(MemoryProvenance {
                source: Some(memory_provenance::Source::Job(job)),
            }) = m.provenance.as_mut()
            {
                change(job);
            }
        }
    };
    refused_assessed(
        job(|job| job.job_id.clear()),
        "provenance.source.job.job_id",
        Rule::EmptyId,
    );
    refused_assessed(
        job(|job| job.step.clear()),
        "provenance.source.job.step",
        Rule::Missing,
    );
    refused_assessed(
        job(|job| job.pin = "0".repeat(40)),
        "provenance.source.job.pin",
        Rule::MalformedCommit,
    );
    refused_assessed(
        |m| {
            m.provenance = Some(MemoryProvenance {
                source: Some(memory_provenance::Source::Person(
                    memory_provenance::Person {
                        login: String::new(),
                    },
                )),
            });
        },
        "provenance.source.person.login",
        Rule::Missing,
    );
    refused_assessed(|m| m.mode = 0, "mode", Rule::Unspecified);
    refused_assessed(|m| m.mode = 9, "mode", Rule::UnknownValue { raw: 9 });
    refused_assessed(|m| m.threshold = 101, "threshold", Rule::OutOfRange);
    refused_assessed(|m| m.threshold = -101, "threshold", Rule::OutOfRange);
    refused_assessed(
        |m| m.hard_triggers = vec![String::new()],
        "hard_triggers[0]",
        Rule::Missing,
    );
    refused_assessed(|m| m.outcome = 0, "outcome", Rule::Unspecified);
    refused_assessed(
        |m| m.definitions_commit = "abc".to_owned(),
        "definitions_commit",
        Rule::MalformedCommit,
    );
    refused_assessed(|m| m.attempt_id.clear(), "attempt_id", Rule::EmptyId);
    refused_assessed(
        |m| m.document_sha256.clear(),
        "document_sha256",
        Rule::MalformedSha256,
    );
    for threshold in [-100, 0, 100] {
        accepted(request(connect_request::Body::MemoryAssessed(
            MemoryAssessed {
                threshold,
                ..memory_assessed()
            },
        )));
    }
    for source in [
        memory_provenance::Source::Session(memory_provenance::Session {}),
        memory_provenance::Source::Person(memory_provenance::Person {
            login: "octocat".to_owned(),
        }),
    ] {
        accepted(request(connect_request::Body::MemoryAssessed(
            MemoryAssessed {
                provenance: Some(MemoryProvenance {
                    source: Some(source),
                }),
                hard_triggers: Vec::new(),
                usage: Some(Usage::default()),
                ..memory_assessed()
            },
        )));
    }
}

#[test]
fn a_memory_assessment_recorded_has_a_record_id_exactly_when_recorded() {
    let recorded = |recorded: bool, record_id: &str| {
        response(connect_response::Body::MemoryAssessmentRecorded(
            MemoryAssessmentRecorded {
                request_id: "m1".to_owned(),
                recorded,
                detail: String::new(),
                record_id: record_id.to_owned(),
            },
        ))
    };
    refused(
        recorded(true, "").receive(),
        RESPONSE,
        "body.memory_assessment_recorded.record_id",
        Rule::EmptyId,
    );
    refused(
        recorded(false, "r9").receive(),
        RESPONSE,
        "body.memory_assessment_recorded.record_id",
        Rule::Exclusive,
    );
    refused(
        response(connect_response::Body::MemoryAssessmentRecorded(
            MemoryAssessmentRecorded {
                request_id: String::new(),
                recorded: false,
                detail: String::new(),
                record_id: String::new(),
            },
        ))
        .receive(),
        RESPONSE,
        "body.memory_assessment_recorded.request_id",
        Rule::EmptyId,
    );
    accepted(recorded(true, "r9"));
    accepted(recorded(false, ""));
}

#[test]
fn a_propose_memory_removal_needs_its_store_path_subject_and_record() {
    let refused_removal =
        |change: fn(&mut directive::ProposeMemoryRemoval), field: &str, rule: Rule| {
            let mut removal = propose_memory_removal();
            change(&mut removal);
            refused(
                Directive {
                    directive_id: "d1".to_owned(),
                    kind: Some(directive::Kind::ProposeMemoryRemoval(removal)),
                }
                .receive(),
                "mintswarm.runner.v1.Directive",
                &format!("kind.propose_memory_removal.{field}"),
                rule,
            );
        };
    refused_removal(|m| m.store = None, "store", Rule::Missing);
    refused_removal(|m| m.path.clear(), "path", Rule::Missing);
    refused_removal(
        |m| m.text_sha256 = "ab".to_owned(),
        "text_sha256",
        Rule::MalformedSha256,
    );
    refused_removal(|m| m.record_id.clear(), "record_id", Rule::EmptyId);
    accepted(Directive {
        directive_id: "d1".to_owned(),
        kind: Some(directive::Kind::ProposeMemoryRemoval(
            propose_memory_removal(),
        )),
    });
}

/// A memory store push with `memory_change` set to `change`.
fn memory_store_push(change: Option<MemoryChange>) -> CredentialRequest {
    CredentialRequest {
        target: memory_store_target(),
        fence: None,
        ..push_with(|binding| binding.memory_change = change)
    }
}

#[test]
fn a_memory_change_is_checked_on_a_memory_store_push_and_refused_elsewhere() {
    accepted(request(connect_request::Body::CredentialRequest(
        memory_store_push(Some(memory_change())),
    )));
    accepted(request(connect_request::Body::CredentialRequest(
        memory_store_push(None),
    )));
    refused_request(
        memory_store_push(Some(MemoryChange {
            text_sha256: "xyz".to_owned(),
            ..memory_change()
        })),
        "binding.push.memory_change.text_sha256",
        Rule::MalformedSha256,
    );
    refused_request(
        memory_store_push(Some(MemoryChange {
            kind: 0,
            ..memory_change()
        })),
        "binding.push.memory_change.kind",
        Rule::Unspecified,
    );
    refused_request(
        memory_store_push(Some(MemoryChange {
            path: String::new(),
            ..memory_change()
        })),
        "binding.push.memory_change.path",
        Rule::Missing,
    );
    refused_request(
        push_with(|binding| binding.memory_change = Some(memory_change())),
        "binding.push.memory_change",
        Rule::Exclusive,
    );
    refused_request(
        CredentialRequest {
            target: location_target(LocationRole::Definitions.into()),
            ..push_with(|binding| binding.memory_change = Some(memory_change()))
        },
        "binding.push.memory_change",
        Rule::Exclusive,
    );
}

#[test]
fn a_memory_assessment_blob_is_put_without_a_fence() {
    accepted(PutBlobRequest {
        part: Some(put_blob_request::Part::Header(PutBlobHeader {
            attempt_id: String::new(),
            lease_epoch: 0,
            purpose: BlobPurpose::MemoryAssessment.into(),
            ..put_blob_header()
        })),
    });
}
