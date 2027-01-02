//! The `mintswarm.runner.v1` `Connect` stream: the envelopes have the cases
//! of design §5.1 at the design's field numbers, with the credential cases in
//! 6 on both sides; the session, claim, assignment, heartbeat, directive and
//! credential messages carry every field of design §6.1, §6.2, §7.1, §7.2,
//! §7.3, §7.6 and §9.5; and the enums have exactly their values.
//!
//! The struct literals are exhaustive and the matches have no wildcard, so a
//! field or case that is added, dropped or renamed fails compilation.

#![cfg(test)]

use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::job::v1::{
    ItemRule, ItemRuleEffect, ItemRuleKind, PermissionAcknowledgement, PermissionAnswer,
    PermissionAnswered, PermissionDecision, PermissionJobOpened, PermissionRequest, ShellCommand,
    ShellCommands, item_rule, permission_acknowledgement, permission_request,
};
use mintswarm_proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use mintswarm_proto::runner::v1::{
    Ack, ArtefactKind, Assignment, BlobPurpose, CancelClaim, CapabilitiesUpdate, Checkpoint,
    CheckpointFile, Claim, ClaimRefusalReason, ClaimRefused, ClaimResult, CommitParameters,
    ConnectRequest, ConnectResponse, Credential, CredentialDenialReason, CredentialFence,
    CredentialRequest, CredentialResponse, CredentialTarget, Denied, Directive, EventBatch,
    FetchBinding, FieldBinding, GateCommand, GatesParameters, GoAway, GoAwayReason, Goodbye,
    GoodbyeReason, Harness, HeadPushed, HeadRecorded, Heartbeat, HeartbeatAck, HeldAttempt, Hello,
    HelloAccepted, HelloAck, HelloRejected, HelloRejectionStatus, HelloRepository, InputRef,
    KeepRoundKind, KeepRoundParameters, LandingFactsParameters, Lease, LeaseState, LoadSummary,
    LocationRole, LocationTarget, MemoryApprovalMode, MemoryAssessed, MemoryAssessmentOutcome,
    MemoryAssessmentRecorded, MemoryChange, MemoryChangeKind, MemoryProvenance,
    MemoryStoreLocation, MemoryStoreTarget, NeedBlobs, NoWork, OpenPullRequestBinding,
    PermissionChangeDelete, PermissionChangeFile, PermissionChangeParameters, PlaneAttemptState,
    PlaneHeldAttempt, ProbeResult, ProjectLocation, ProjectRepository, PushBinding, PushParameters,
    Question, QuestionKind, QuestionOption, QuestionRecommendation, QuestionSetAcknowledgement,
    QuestionSetOpened, QuestionSetRefusal, QuestionSetRefused, QuestionSetRequest,
    QuestionSetViolation, QuestionShape, Reauthenticate, Reauthenticated, Resend, RunnerMode,
    RunnerState, SessionLimits, SessionTimings, SourceRefs, StageJob, StepJob, StepKind,
    SuspendReason, Telemetry, TrackerBinding, Usage, assignment, claim_result, connect_request,
    connect_response, credential_request, credential_response, credential_target, directive,
    field_binding, hello_ack, lease_state, memory_provenance, permission_change_file, probe_result,
    question_set_acknowledgement, source_refs, step_job, usage,
};
use prost::Message;
use std::collections::{BTreeMap, HashMap};

fn at(seconds: i64) -> Option<mintswarm_proto::prost_types::Timestamp> {
    Some(mintswarm_proto::prost_types::Timestamp { seconds, nanos: 0 })
}

fn harness() -> Harness {
    Harness {
        id: "claude-code".to_owned(),
        version: "2.1.0".to_owned(),
        logged_in: true,
        credential_mode: "subscription".to_owned(),
        models: vec!["opus".to_owned(), "sonnet".to_owned()],
    }
}

/// One fact of each case.
fn facts() -> BTreeMap<String, probe_result::Fact> {
    let fact = |value| probe_result::Fact { value: Some(value) };
    BTreeMap::from([
        (
            "logged_in".to_owned(),
            fact(probe_result::fact::Value::Flag(true)),
        ),
        (
            "jobs".to_owned(),
            fact(probe_result::fact::Value::Integer(8)),
        ),
        (
            "channel".to_owned(),
            fact(probe_result::fact::Value::Text("stable".to_owned())),
        ),
    ])
}

fn probe() -> ProbeResult {
    ProbeResult {
        id: "tool.cargo.version".to_owned(),
        source: "cargo --version".to_owned(),
        observed_at: at(1_800_000_000),
        result: Some(probe_result::Result::Known(probe_result::Known {
            version: Some("1.87.0".to_owned()),
            facts: facts(),
        })),
    }
}

fn held() -> HeldAttempt {
    HeldAttempt {
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 3,
        phase: "running".to_owned(),
    }
}

fn load() -> LoadSummary {
    LoadSummary {
        cpu_pct: 42.5,
        load_1m: 1.25,
        mem_used_pct: 63.0,
        disk_low: false,
    }
}

fn hello() -> Hello {
    Hello {
        runner_version: "0.1.0".to_owned(),
        protocol_minor: 0,
        features: vec!["step_jobs".to_owned(), "progress_events".to_owned()],
        step_kinds: vec![StepKind::Prepare.into(), StepKind::Gates.into()],
        outbox_epoch: "0f1e2d3c4b5a69788796a5b4c3d2e1f0".to_owned(),
        first_unacked_seq: 41,
        last_seq: 57,
        host: "build-1".to_owned(),
        os: "linux".to_owned(),
        arch: "aarch64".to_owned(),
        harnesses: vec![harness()],
        capabilities: vec![probe()],
        tags: vec!["gpu".to_owned()],
        account: "main".to_owned(),
        workers_total: 2,
        repositories: vec![HelloRepository {
            repo_key: "mintswarm".to_owned(),
            remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
            work_branch_head: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        }],
        mode: RunnerMode::Worker.into(),
        held_attempts: vec![held()],
    }
}

fn heartbeat() -> Heartbeat {
    Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 1,
        workers_total: 2,
        load: Some(load()),
        throttled_until: at(1_800_000_600),
        held: vec![held()],
        last_seq: 57,
        capabilities_digest: "ab".repeat(32),
        suspended_kept: vec!["job-7".to_owned()],
        budget: vec![usage::Limit {
            name: "five_hour".to_owned(),
            used_percent: 42.5,
            resets_at: at(1_800_018_000),
            observed_at: at(1_800_000_000),
        }],
    }
}

/// A tracker binding with one field-mode entry, `size`, and one labels-mode
/// entry, `priority`.
fn tracker_binding() -> TrackerBinding {
    TrackerBinding {
        tracker_key: "mintswarm".to_owned(),
        mapping_name: "default".to_owned(),
        fields: HashMap::from([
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
        ]),
    }
}

/// Source references with one source and its fork.
fn source_refs() -> SourceRefs {
    SourceRefs {
        sources: vec![source_refs::SourceRepo {
            locator: "upstream/repo".to_owned(),
            forks: vec!["mintswarm/repo".to_owned()],
        }],
    }
}

/// A stage assignment that resumes from a checkpoint.
fn stage_assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Stage(StageJob {
            job_id: "job-7".to_owned(),
            attempt_id: "attempt-2".to_owned(),
            issue: 804,
            components: vec!["api".to_owned(), "domain".to_owned()],
            stage: "implement".to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            effort: Some("high".to_owned()),
            base: "ab".repeat(20),
            instructions: "cd".repeat(20),
            artefact: ArtefactKind::Handoff.into(),
            round: 1,
            inputs: vec![InputRef {
                path: "issue.md".to_owned(),
                sha256: "ef".repeat(32),
                size: 2_048,
            }],
            policy_sha256: "12".repeat(32),
            item_rules: vec![ItemRule {
                kind: ItemRuleKind::Exact.into(),
                target: Some(item_rule::Target::Matcher("make check".to_owned())),
                effect: ItemRuleEffect::Allow.into(),
                message: None,
            }],
            tracker: Some(tracker_binding()),
            sources: Some(source_refs()),
        })),
        lease: Some(Lease {
            epoch: 4,
            expires_at: at(1_800_000_060),
        }),
        checkpoint: Some(Checkpoint {
            attempt_id: "attempt-1".to_owned(),
            wip_ref: "refs/mintswarm/wip/job-7/attempt-1".to_owned(),
            wip_commit: "12".repeat(20),
            files: vec![CheckpointFile {
                path: "continuation.md".to_owned(),
                sha256: "34".repeat(32),
                size: 512,
            }],
        }),
        attempt_number: 2,
        api_key: Some(Secret {
            value: "key".to_owned(),
        }),
    }
}

/// A fresh step assignment, with no checkpoint.
fn step_assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Step(StepJob {
            job_id: "job-8".to_owned(),
            attempt_id: "attempt-3".to_owned(),
            step: StepKind::Gates.into(),
            base: "ab".repeat(20),
            head: Some("56".repeat(20)),
            inputs: Vec::new(),
            parameters: Some(step_job::Parameters::Gates(gates_parameters())),
            tracker: Some(tracker_binding()),
            sources: Some(source_refs()),
        })),
        lease: Some(Lease {
            epoch: 1,
            expires_at: at(1_800_000_060),
        }),
        checkpoint: None,
        attempt_number: 1,
        api_key: None,
    }
}

fn gates_parameters() -> GatesParameters {
    GatesParameters {
        gates: vec![GateCommand {
            name: "rust-test".to_owned(),
            command: "cargo nextest run".to_owned(),
            timeout_seconds: Some(600),
        }],
    }
}

/// One `StepJob` per `parameters` case, in field-number order.
fn step_jobs() -> Vec<StepJob> {
    let job = |step: StepKind, parameters| StepJob {
        job_id: "job-9".to_owned(),
        attempt_id: "attempt-4".to_owned(),
        step: step.into(),
        base: "ab".repeat(20),
        head: Some("56".repeat(20)),
        inputs: vec![InputRef {
            path: "issue.md".to_owned(),
            sha256: "ef".repeat(32),
            size: 1,
        }],
        parameters: Some(parameters),
        tracker: None,
        sources: None,
    };
    vec![
        job(
            StepKind::Push,
            step_job::Parameters::Push(PushParameters {
                remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
                branch: "mintswarm/467-runner-protos".to_owned(),
                work_branch: "master".to_owned(),
                expected_remote_head: Some("78".repeat(20)),
            }),
        ),
        job(
            StepKind::Gates,
            step_job::Parameters::Gates(gates_parameters()),
        ),
        job(
            StepKind::Commit,
            step_job::Parameters::Commit(CommitParameters {
                message: "feat(api): assignment protos\n\nThe body.".to_owned(),
            }),
        ),
        job(
            StepKind::KeepRound,
            step_job::Parameters::KeepRound(KeepRoundParameters {
                kind: KeepRoundKind::Review.into(),
                round: 2,
                no_address: true,
            }),
        ),
        job(
            StepKind::LandingFacts,
            step_job::Parameters::LandingFacts(LandingFactsParameters {
                remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
                pull_request: 1_240,
                issue: 467,
                approver: "zmij".to_owned(),
                approved_at: at(1_800_000_000),
                approval_url: Some("https://example.com/approval".to_owned()),
                approval_id: Some("7173079793".to_owned()),
            }),
        ),
        job(
            StepKind::PermissionChange,
            step_job::Parameters::PermissionChange(PermissionChangeParameters {
                authorisation_id: "change-1".to_owned(),
                remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
                base_branch: "mintswarm-settings".to_owned(),
                location_path: String::new(),
                head_branch: "mintswarm-permission-change/change-1".to_owned(),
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
                        base_blob: Some("9a".repeat(20)),
                    },
                ],
            }),
        ),
    ]
}

/// A permission request of one simple command.
fn permission_request() -> PermissionRequest {
    PermissionRequest {
        request_id: "permission-1".to_owned(),
        job_id: "job-7".to_owned(),
        attempt_id: "attempt-2".to_owned(),
        lease_epoch: 4,
        agent: "implement".to_owned(),
        command_sha256: "ab".repeat(32),
        redacted: false,
        suggestion: Some("cargo test".to_owned()),
        trace: "no grant matches".to_owned(),
        command: Some(permission_request::Command::Commands(ShellCommands {
            commands: vec![ShellCommand {
                argv: vec!["cargo".to_owned(), "test".to_owned()],
                redirections: Vec::new(),
                unquoted_glob: false,
            }],
        })),
    }
}

/// A question-set request of one assumption.
fn question_set_request() -> QuestionSetRequest {
    let option = |id: &str, recommended: u32, selected: bool| QuestionOption {
        id: id.to_owned(),
        label: format!("Option {id}"),
        consequence: "It follows.".to_owned(),
        trade_off: None,
        recommended: Some(recommended),
        selected: Some(selected),
    };
    QuestionSetRequest {
        request_id: "0194c1a2-0000-7000-8000-000000000009".to_owned(),
        job_id: "job-7".to_owned(),
        attempt_id: "attempt-2".to_owned(),
        lease_epoch: 4,
        agent: "implement".to_owned(),
        questions: vec![Question {
            id: "q1".to_owned(),
            kind: QuestionKind::Assumption.into(),
            question: "Which file?".to_owned(),
            why: "It decides the layout.".to_owned(),
            shape: QuestionShape::One.into(),
            options: vec![option("a", 80, true), option("b", 20, false)],
            recommendation: Some(QuestionRecommendation {
                answer: None,
                reason: "It is simpler.".to_owned(),
                confidence: None,
            }),
            references: Vec::new(),
        }],
    }
}

/// An allow similar answer with its prefix rule.
fn permission_answer() -> PermissionAnswer {
    PermissionAnswer {
        decision: PermissionDecision::AllowSimilar.into(),
        message: None,
        rule: Some(ItemRule {
            kind: ItemRuleKind::Prefix.into(),
            target: Some(item_rule::Target::Matcher("cargo test".to_owned())),
            effect: ItemRuleEffect::Allow.into(),
            message: None,
        }),
    }
}

/// A credential request of each intention on a repository with a fence, in
/// field order (fetch, push, open pull request), then each on the memory
/// store without one.
fn credential_requests() -> Vec<CredentialRequest> {
    let bindings = [
        credential_request::Binding::Fetch(FetchBinding {}),
        credential_request::Binding::Push(PushBinding {
            branch: "mintswarm/467-runner-protos".to_owned(),
            commit: "9a".repeat(20),
            expected_remote_head: None,
            changes_bundle_sha256: "bc".repeat(32),
            memory_change: None,
        }),
        credential_request::Binding::OpenPullRequest(OpenPullRequestBinding {
            head_branch: "mintswarm/467-runner-protos".to_owned(),
            base_branch: "master".to_owned(),
            head_commit: "9a".repeat(20),
        }),
    ];
    let repo = CredentialTarget {
        place: Some(credential_target::Place::RepoKey("mintswarm".to_owned())),
    };
    let memory_store = CredentialTarget {
        place: Some(credential_target::Place::MemoryStore(MemoryStoreTarget {})),
    };
    let fence = CredentialFence {
        job_id: "job-8".to_owned(),
        attempt_id: "attempt-3".to_owned(),
        lease_epoch: 1,
    };
    let fenced = bindings.iter().map(|binding| CredentialRequest {
        request_id: "cred-1".to_owned(),
        target: Some(repo.clone()),
        fence: Some(fence.clone()),
        binding: Some(binding.clone()),
    });
    let unfenced = bindings.iter().map(|binding| CredentialRequest {
        request_id: "cred-2".to_owned(),
        target: Some(memory_store.clone()),
        fence: None,
        binding: Some(binding.clone()),
    });
    let locations =
        [LocationRole::Definitions, LocationRole::Settings].map(|role| CredentialRequest {
            request_id: "cred-3".to_owned(),
            target: Some(CredentialTarget {
                place: Some(credential_target::Place::Location(LocationTarget {
                    role: role.into(),
                })),
            }),
            fence: Some(fence.clone()),
            binding: Some(credential_request::Binding::Fetch(FetchBinding {})),
        });
    fenced.chain(unfenced).chain(locations).collect()
}

/// A credential response of each result, the credential first.
fn credential_responses() -> Vec<CredentialResponse> {
    let response = |result| CredentialResponse {
        request_id: "cred-1".to_owned(),
        result: Some(result),
    };
    vec![
        response(credential_response::Result::Credential(Credential {
            token: Some(Secret {
                value: "token".to_owned(),
            }),
            expires_at: at(1_800_003_600),
            permissions: vec!["contents: write".to_owned()],
        })),
        response(credential_response::Result::Denied(Denied {
            reason: CredentialDenialReason::StaleFence.into(),
            detail: "the lease moved on".to_owned(),
        })),
    ]
}

/// One directive of every kind, in the order of design §7.6.
fn directives() -> Vec<Directive> {
    let kinds = vec![
        directive::Kind::Cancel(directive::Cancel {
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 3,
        }),
        directive::Kind::Interrupt(directive::Interrupt {
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 3,
            message: Some("stop and summarise".to_owned()),
        }),
        directive::Kind::Deliver(directive::Deliver {
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 3,
            message: "use the new fixture".to_owned(),
        }),
        directive::Kind::Drain(directive::Drain {
            deadline: at(1_800_003_600),
        }),
        directive::Kind::Upgrade(directive::UpgradeRequired {
            min_protocol_minor: 1,
            detail: "this plane needs minor 1".to_owned(),
        }),
        directive::Kind::ProposeMemoryRemoval(directive::ProposeMemoryRemoval {
            store: Some(MemoryStoreTarget {}),
            path: "stage/implement/leak.md".to_owned(),
            text_sha256: "ef".repeat(32),
            record_id: "0194c1a2-0000-7000-8000-00000000000a".to_owned(),
        }),
    ];
    kinds
        .into_iter()
        .zip(1_u32..)
        .map(|(kind, n)| Directive {
            directive_id: format!("d-{n}"),
            kind: Some(kind),
        })
        .collect()
}

fn hello_accepted() -> HelloAccepted {
    HelloAccepted {
        session_id: "session-1".to_owned(),
        protocol_minor: 0,
        features: vec!["step_jobs".to_owned()],
        acked_seq: 40,
        limits: Some(SessionLimits {
            max_message_bytes: 4 * 1024 * 1024,
            max_blob_bytes: 64 * 1024 * 1024,
            max_in_flight_events: 1_024,
            max_in_flight_bytes: 4 * 1024 * 1024,
            claim_wait_seconds: 30,
        }),
        timings: Some(SessionTimings {
            heartbeat_seconds: 10,
            lease_seconds: 60,
            metrics_seconds: 30,
        }),
        held_attempts: vec![PlaneHeldAttempt {
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 3,
            state: PlaneAttemptState::Started.into(),
        }],
        pending_directives: directives(),
        repositories: vec![ProjectRepository {
            repo_key: "mintswarm".to_owned(),
            remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
            work_branch: "develop".to_owned(),
        }],
        memory_store: Some(MemoryStoreLocation {
            remote: "https://github.com/mintswarm/memory.git".to_owned(),
            branch: "memory".to_owned(),
        }),
        definitions: Some(ProjectLocation {
            remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
            git_ref: "develop".to_owned(),
            path: ".mintswarm".to_owned(),
        }),
        settings: Some(ProjectLocation {
            remote: "https://github.com/mintswarm/settings.git".to_owned(),
            git_ref: "mintswarm-settings".to_owned(),
            path: String::new(),
        }),
    }
}

/// Every runner envelope case, in field-number order.
fn request_bodies() -> Vec<connect_request::Body> {
    vec![
        connect_request::Body::Hello(hello()),
        connect_request::Body::Claim(Claim {
            request_id: "claim-1".to_owned(),
            slots: 2,
        }),
        connect_request::Body::CancelClaim(CancelClaim {
            request_id: "claim-1".to_owned(),
        }),
        connect_request::Body::Heartbeat(heartbeat()),
        connect_request::Body::Events(EventBatch { events: Vec::new() }),
        connect_request::Body::CredentialRequest(
            credential_requests().into_iter().next().expect("a request"),
        ),
        connect_request::Body::Reauthenticate(Reauthenticate {
            access_token: Some(Secret {
                value: "token".to_owned(),
            }),
        }),
        connect_request::Body::Capabilities(CapabilitiesUpdate {
            capabilities: vec![probe()],
            harnesses: vec![harness()],
        }),
        connect_request::Body::Goodbye(Goodbye {
            reason: GoodbyeReason::Drained.into(),
        }),
        connect_request::Body::Telemetry(Telemetry {
            metrics: Some(ExportMetricsServiceRequest::default()),
        }),
        connect_request::Body::HeadPushed(HeadPushed {
            request_id: "head-1".to_owned(),
            repo_key: "mintswarm".to_owned(),
            branch: "mintswarm/641-approval-shape".to_owned(),
            previous_head: "a".repeat(40),
            head: "b".repeat(40),
            shape_kept: true,
        }),
        connect_request::Body::PermissionRequest(permission_request()),
        connect_request::Body::QuestionSetRequest(question_set_request()),
        connect_request::Body::MemoryAssessed(memory_assessed()),
    ]
}

/// A memory change: an add.
fn memory_change() -> MemoryChange {
    MemoryChange {
        kind: MemoryChangeKind::Add.into(),
        path: "stage/implement/gates.md".to_owned(),
        text_sha256: "ab".repeat(32),
    }
}

/// A whole memory assessment report, of a job's memory.
fn memory_assessed() -> MemoryAssessed {
    MemoryAssessed {
        request_id: "assessed-1".to_owned(),
        store: Some(MemoryStoreTarget {}),
        change: Some(memory_change()),
        provenance: Some(MemoryProvenance {
            source: Some(memory_provenance::Source::Job(memory_provenance::Job {
                job_id: "job-7".to_owned(),
                step: "write_code".to_owned(),
                pin: "c".repeat(40),
            })),
        }),
        mode: MemoryApprovalMode::Shadow.into(),
        threshold: 60,
        hard_triggers: vec!["secret".to_owned()],
        outcome: MemoryAssessmentOutcome::Drop.into(),
        definitions_commit: "d".repeat(40),
        attempt_id: "0194c1a2-0000-7000-8000-00000000000b".to_owned(),
        usage: Some(Usage {
            source: "reported".to_owned(),
            ..Usage::default()
        }),
        document_sha256: "cd".repeat(32),
    }
}

/// Every plane envelope case, in field-number order.
fn response_bodies() -> Vec<connect_response::Body> {
    let directive = directives().into_iter().next().expect("a directive");
    vec![
        connect_response::Body::HelloAck(HelloAck {
            result: Some(hello_ack::Result::Accepted(hello_accepted())),
        }),
        connect_response::Body::ClaimResult(ClaimResult {
            request_id: "claim-1".to_owned(),
            assignments: Vec::new(),
            result: Some(claim_result::Result::NoWork(NoWork {})),
        }),
        connect_response::Body::HeartbeatAck(HeartbeatAck {
            leases: vec![LeaseState {
                attempt_id: "attempt-1".to_owned(),
                lease_epoch: 3,
                state: Some(lease_state::State::ExpiresAt(
                    mintswarm_proto::prost_types::Timestamp {
                        seconds: 1_800_000_060,
                        nanos: 0,
                    },
                )),
            }],
            plane_time: at(1_800_000_000),
            resend_capabilities: false,
        }),
        connect_response::Body::Ack(Ack { seq: 57 }),
        connect_response::Body::Directive(directive),
        connect_response::Body::CredentialResponse(
            credential_responses()
                .into_iter()
                .next()
                .expect("a response"),
        ),
        connect_response::Body::Reauthenticated(Reauthenticated {
            expires_at: at(1_800_003_600),
        }),
        connect_response::Body::NeedBlobs(NeedBlobs {
            seq: 42,
            sha256: vec!["cd".repeat(32)],
        }),
        connect_response::Body::Resend(Resend { from: 41 }),
        connect_response::Body::GoAway(GoAway {
            reason: GoAwayReason::Superseded.into(),
            reconnect_after: None,
        }),
        connect_response::Body::HeadRecorded(HeadRecorded {
            request_id: "head-1".to_owned(),
            recorded: true,
            detail: String::new(),
        }),
        connect_response::Body::PermissionAcknowledgement(PermissionAcknowledgement {
            request_id: "permission-1".to_owned(),
            result: Some(permission_acknowledgement::Result::JobOpened(
                PermissionJobOpened {
                    interaction_id: "0194c1a2-0000-7000-8000-000000000008".to_owned(),
                },
            )),
        }),
        connect_response::Body::PermissionAnswered(PermissionAnswered {
            request_id: "permission-1".to_owned(),
            job_id: "job-7".to_owned(),
            attempt_id: "attempt-2".to_owned(),
            lease_epoch: 4,
            answer: Some(permission_answer()),
        }),
        connect_response::Body::QuestionSetAcknowledgement(QuestionSetAcknowledgement {
            request_id: "0194c1a2-0000-7000-8000-000000000009".to_owned(),
            result: Some(question_set_acknowledgement::Result::Opened(
                QuestionSetOpened {
                    reference: "s3".to_owned(),
                    assumptions: vec!["s3/q1".to_owned()],
                    blocks: false,
                },
            )),
        }),
        connect_response::Body::MemoryAssessmentRecorded(MemoryAssessmentRecorded {
            request_id: "assessed-1".to_owned(),
            recorded: true,
            detail: String::new(),
            record_id: "0194c1a2-0000-7000-8000-00000000000c".to_owned(),
        }),
    ]
}

/// The design's field number of a runner envelope case; wildcard-free.
fn request_number(body: &connect_request::Body) -> u8 {
    match body {
        connect_request::Body::Hello(_) => 1,
        connect_request::Body::Claim(_) => 2,
        connect_request::Body::CancelClaim(_) => 3,
        connect_request::Body::Heartbeat(_) => 4,
        connect_request::Body::Events(_) => 5,
        connect_request::Body::CredentialRequest(_) => 6,
        connect_request::Body::Reauthenticate(_) => 7,
        connect_request::Body::Capabilities(_) => 8,
        connect_request::Body::Goodbye(_) => 10,
        connect_request::Body::Telemetry(_) => 11,
        connect_request::Body::HeadPushed(_) => 12,
        connect_request::Body::PermissionRequest(_) => 13,
        connect_request::Body::QuestionSetRequest(_) => 14,
        connect_request::Body::MemoryAssessed(_) => 15,
    }
}

/// The design's field number of a plane envelope case; wildcard-free.
fn response_number(body: &connect_response::Body) -> u8 {
    match body {
        connect_response::Body::HelloAck(_) => 1,
        connect_response::Body::ClaimResult(_) => 2,
        connect_response::Body::HeartbeatAck(_) => 3,
        connect_response::Body::Ack(_) => 4,
        connect_response::Body::Directive(_) => 5,
        connect_response::Body::CredentialResponse(_) => 6,
        connect_response::Body::Reauthenticated(_) => 7,
        connect_response::Body::NeedBlobs(_) => 8,
        connect_response::Body::Resend(_) => 9,
        connect_response::Body::GoAway(_) => 10,
        connect_response::Body::HeadRecorded(_) => 11,
        connect_response::Body::PermissionAcknowledgement(_) => 12,
        connect_response::Body::PermissionAnswered(_) => 13,
        connect_response::Body::QuestionSetAcknowledgement(_) => 14,
        connect_response::Body::MemoryAssessmentRecorded(_) => 15,
    }
}

/// The first byte of an encoded message: the tag of its first field, which
/// for a length-delimited field numbered below 16 is `(n << 3) | 2`.
fn first_tag(encoded: &[u8]) -> u8 {
    *encoded.first().expect("the message is not empty")
}

#[test]
fn connect_request_cases_have_the_design_numbers() {
    let bodies = request_bodies();
    let numbers: Vec<u8> = bodies.iter().map(request_number).collect();
    assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15]);
    for body in bodies {
        let n = request_number(&body);
        let request = ConnectRequest { body: Some(body) };
        let encoded = request.encode_to_vec();
        assert_eq!(first_tag(&encoded), (n << 3) | 2, "case {n}");
        let decoded = ConnectRequest::decode(encoded.as_slice()).expect("decodes");
        assert_eq!(decoded, request);
    }
}

#[test]
fn connect_response_cases_have_the_design_numbers() {
    let bodies = response_bodies();
    let numbers: Vec<u8> = bodies.iter().map(response_number).collect();
    assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
    for body in bodies {
        let n = response_number(&body);
        let response = ConnectResponse { body: Some(body) };
        let encoded = response.encode_to_vec();
        assert_eq!(first_tag(&encoded), (n << 3) | 2, "case {n}");
        let decoded = ConnectResponse::decode(encoded.as_slice()).expect("decodes");
        assert_eq!(decoded, response);
    }
}

#[test]
fn hello_carries_the_design_fields() {
    let Hello {
        runner_version,
        protocol_minor,
        features,
        step_kinds,
        outbox_epoch,
        first_unacked_seq,
        last_seq,
        host,
        os,
        arch,
        harnesses,
        capabilities,
        tags,
        account,
        workers_total,
        repositories,
        mode,
        held_attempts,
    } = hello();
    assert_eq!(runner_version, "0.1.0");
    assert_eq!(protocol_minor, 0);
    assert_eq!(features.len(), 2);
    assert_eq!(
        step_kinds,
        [i32::from(StepKind::Prepare), i32::from(StepKind::Gates)]
    );
    assert_eq!(outbox_epoch.len(), 32);
    assert!(first_unacked_seq <= last_seq);
    assert_eq!(
        (host.as_str(), os.as_str(), arch.as_str()),
        ("build-1", "linux", "aarch64")
    );
    let [
        Harness {
            id,
            version,
            logged_in,
            credential_mode,
            models,
        },
    ] = harnesses.as_slice()
    else {
        panic!("one harness, got {harnesses:?}");
    };
    assert_eq!((id.as_str(), version.as_str()), ("claude-code", "2.1.0"));
    assert!(*logged_in);
    assert_eq!(credential_mode, "subscription");
    assert_eq!(models.len(), 2);
    let [
        ProbeResult {
            id,
            source,
            observed_at,
            result,
        },
    ] = capabilities.as_slice()
    else {
        panic!("one probe result, got {capabilities:?}");
    };
    assert_eq!(id, "tool.cargo.version");
    let Some(probe_result::Result::Known(probe_result::Known {
        version,
        facts: found,
    })) = result
    else {
        panic!("a known result, got {result:?}");
    };
    assert_eq!(version.as_deref(), Some("1.87.0"));
    assert_eq!(*found, facts());
    assert!(!source.is_empty());
    assert!(observed_at.is_some());
    assert_eq!(tags, ["gpu"]);
    assert_eq!(account, "main");
    assert_eq!(workers_total, 2);
    let [
        HelloRepository {
            repo_key,
            remote,
            work_branch_head,
        },
    ] = repositories.as_slice()
    else {
        panic!("one store, got {repositories:?}");
    };
    assert_eq!(repo_key, "mintswarm");
    assert!(remote.ends_with(".git"));
    assert_eq!(work_branch_head.len(), 40);
    assert_eq!(mode, i32::from(RunnerMode::Worker));
    let [
        HeldAttempt {
            attempt_id,
            lease_epoch,
            phase,
        },
    ] = held_attempts.as_slice()
    else {
        panic!("one held attempt, got {held_attempts:?}");
    };
    assert_eq!((attempt_id.as_str(), *lease_epoch), ("attempt-1", 3));
    assert_eq!(phase, "running");
}

/// The oneof name of a `HelloAck` result; wildcard-free.
fn hello_ack_name(result: &hello_ack::Result) -> &'static str {
    match result {
        hello_ack::Result::Rejected(_) => "rejected",
        hello_ack::Result::Accepted(_) => "accepted",
    }
}

#[test]
fn hello_ack_is_a_rejection_or_an_acceptance() {
    let rejected = HelloAck {
        result: Some(hello_ack::Result::Rejected(HelloRejected {
            status: HelloRejectionStatus::UpgradeRequired.into(),
            detail: "upgrade to minor 1".to_owned(),
            min_protocol_minor: 1,
            plane_version: "0.2.0".to_owned(),
        })),
    };
    let accepted = HelloAck {
        result: Some(hello_ack::Result::Accepted(hello_accepted())),
    };
    let names: Vec<&str> = [&rejected, &accepted]
        .iter()
        .filter_map(|ack| ack.result.as_ref().map(hello_ack_name))
        .collect();
    assert_eq!(names, ["rejected", "accepted"]);

    let HelloAccepted {
        session_id,
        protocol_minor,
        features,
        acked_seq,
        limits,
        timings,
        held_attempts,
        pending_directives,
        repositories,
        memory_store,
        definitions,
        settings,
    } = hello_accepted();
    assert_eq!(session_id, "session-1");
    assert_eq!(protocol_minor, 0);
    assert_eq!(features, ["step_jobs"]);
    assert_eq!(acked_seq, 40);
    let SessionLimits {
        max_message_bytes,
        max_blob_bytes,
        max_in_flight_events,
        max_in_flight_bytes,
        claim_wait_seconds,
    } = limits.expect("limits are set");
    assert_eq!(max_message_bytes, 4 * 1024 * 1024);
    assert_eq!(max_blob_bytes, 64 * 1024 * 1024);
    assert_eq!(max_in_flight_events, 1_024);
    assert_eq!(max_in_flight_bytes, 4 * 1024 * 1024);
    assert_eq!(claim_wait_seconds, 30);
    let SessionTimings {
        heartbeat_seconds,
        lease_seconds,
        metrics_seconds,
    } = timings.expect("timings are set");
    assert_eq!(
        (heartbeat_seconds, lease_seconds, metrics_seconds),
        (10, 60, 30)
    );
    assert_eq!(held_attempts.len(), 1);
    assert_eq!(pending_directives.len(), 6);
    let [
        ProjectRepository {
            repo_key,
            remote,
            work_branch,
        },
    ] = repositories.as_slice()
    else {
        panic!("one repository, got {repositories:?}");
    };
    assert_eq!(repo_key, "mintswarm");
    assert!(remote.ends_with(".git"));
    assert_eq!(work_branch, "develop");
    let MemoryStoreLocation { remote, branch } = memory_store.expect("the memory store is set");
    assert!(remote.ends_with("memory.git"));
    assert_eq!(branch, "memory");
    let ProjectLocation {
        remote,
        git_ref,
        path,
    } = definitions.expect("the definitions location is set");
    assert!(remote.ends_with("mintswarm.git"));
    assert_eq!((git_ref.as_str(), path.as_str()), ("develop", ".mintswarm"));
    let ProjectLocation {
        remote,
        git_ref,
        path,
    } = settings.expect("the settings location is set");
    assert!(remote.ends_with("settings.git"));
    assert_eq!(
        (git_ref.as_str(), path.as_str()),
        ("mintswarm-settings", "")
    );

    for ack in [rejected, accepted] {
        let decoded = HelloAck::decode(ack.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(decoded, ack);
    }
}

/// The oneof name of a `ProbeResult` result; wildcard-free.
fn probe_result_name(result: &probe_result::Result) -> &'static str {
    match result {
        probe_result::Result::Unknown(_) => "unknown",
        probe_result::Result::Known(_) => "known",
    }
}

/// The oneof name of a probe fact's value; wildcard-free.
fn fact_name(value: &probe_result::fact::Value) -> &'static str {
    match value {
        probe_result::fact::Value::Flag(_) => "flag",
        probe_result::fact::Value::Integer(_) => "integer",
        probe_result::fact::Value::Text(_) => "text",
    }
}

#[test]
fn probe_result_is_unknown_or_known() {
    let unknown = ProbeResult {
        id: "harness.codex.version".to_owned(),
        source: "codex --version".to_owned(),
        observed_at: at(1_800_000_000),
        result: Some(probe_result::Result::Unknown(probe_result::Unknown {})),
    };
    let known = probe();
    let names: Vec<&str> = [&unknown, &known]
        .iter()
        .filter_map(|probe| probe.result.as_ref().map(probe_result_name))
        .collect();
    assert_eq!(names, ["unknown", "known"]);

    let Some(probe_result::Result::Known(probe_result::Known { facts, .. })) = &known.result else {
        panic!("a known result, got {:?}", known.result);
    };
    // An explicit type: a map that is not generated as a `BTreeMap` fails
    // compilation here.
    let facts: &BTreeMap<String, probe_result::Fact> = facts;
    let fact_names: Vec<&str> = facts
        .values()
        .filter_map(|fact| fact.value.as_ref().map(fact_name))
        .collect();
    // In key order: `channel`, `jobs`, `logged_in`.
    assert_eq!(fact_names, ["text", "integer", "flag"]);

    for probe in [unknown, known] {
        let decoded = ProbeResult::decode(probe.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(decoded, probe);
    }
}

/// The oneof name of a `ClaimResult` result; wildcard-free.
fn claim_result_name(result: &claim_result::Result) -> &'static str {
    match result {
        claim_result::Result::NoWork(_) => "no_work",
        claim_result::Result::Refused(_) => "refused",
    }
}

#[test]
fn claim_result_is_no_work_or_refused() {
    let results = [
        ClaimResult {
            request_id: "claim-1".to_owned(),
            assignments: Vec::new(),
            result: Some(claim_result::Result::NoWork(NoWork {})),
        },
        ClaimResult {
            request_id: "claim-2".to_owned(),
            assignments: Vec::new(),
            result: Some(claim_result::Result::Refused(ClaimRefused {
                reason: ClaimRefusalReason::Observer.into(),
            })),
        },
    ];
    let names: Vec<&str> = results
        .iter()
        .filter_map(|result| result.result.as_ref().map(claim_result_name))
        .collect();
    assert_eq!(names, ["no_work", "refused"]);
}

/// The oneof name of an assignment's work; wildcard-free.
fn work_name(work: &assignment::Work) -> &'static str {
    match work {
        assignment::Work::Stage(_) => "stage",
        assignment::Work::Step(_) => "step",
    }
}

#[test]
fn claim_result_carries_assignments() {
    let result = ClaimResult {
        request_id: "claim-3".to_owned(),
        assignments: vec![stage_assignment(), step_assignment()],
        result: None,
    };
    let decoded = ClaimResult::decode(result.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, result);
    let names: Vec<&str> = decoded
        .assignments
        .iter()
        .filter_map(|assignment| assignment.work.as_ref().map(work_name))
        .collect();
    assert_eq!(names, ["stage", "step"]);
    let Assignment {
        work: _,
        lease,
        checkpoint,
        attempt_number,
        api_key,
    } = stage_assignment();
    assert_eq!(attempt_number, 2);
    assert!(api_key.is_some());
    let Lease { epoch, expires_at } = lease.expect("the lease is set");
    assert_eq!(epoch, 4);
    assert!(expires_at.is_some());
    let Checkpoint {
        attempt_id,
        wip_ref,
        wip_commit,
        files,
    } = checkpoint.expect("the checkpoint is set");
    assert_eq!(attempt_id, "attempt-1");
    assert_eq!(wip_ref, "refs/mintswarm/wip/job-7/attempt-1");
    assert_eq!(wip_commit.len(), 40);
    assert_eq!(files.len(), 1);
    assert!(step_assignment().checkpoint.is_none());
}

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

fn message(name: &str) -> prost_reflect::MessageDescriptor {
    pool()
        .get_message_by_name(&format!("mintswarm.runner.v1.{name}"))
        .unwrap_or_else(|| panic!("{name} is defined"))
}

#[test]
fn credential_request_shape_in_the_descriptor() {
    assert!(
        pool()
            .get_enum_by_name("mintswarm.runner.v1.CredentialPurpose")
            .is_none()
    );
    assert_eq!(message("FetchBinding").fields().count(), 0);
    let request = message("CredentialRequest");
    let fields: Vec<(u32, String)> = request
        .fields()
        .map(|field| (field.number(), field.name().to_owned()))
        .collect();
    assert_eq!(
        fields,
        [
            (1, "request_id".to_owned()),
            (2, "target".to_owned()),
            (3, "fence".to_owned()),
            (6, "fetch".to_owned()),
            (7, "push".to_owned()),
            (8, "open_pull_request".to_owned()),
        ]
    );
    let oneofs: Vec<String> = request
        .oneofs()
        .map(|oneof| oneof.name().to_owned())
        .collect();
    assert_eq!(oneofs, ["binding"]);
    let target = message("CredentialTarget");
    let places: Vec<(u32, String)> = target
        .fields()
        .map(|field| (field.number(), field.name().to_owned()))
        .collect();
    assert_eq!(
        places,
        [
            (1, "repo_key".to_owned()),
            (2, "memory_store".to_owned()),
            (3, "location".to_owned()),
        ]
    );
    assert_eq!(
        enum_values("mintswarm.runner.v1.LocationRole"),
        [
            "LOCATION_ROLE_UNSPECIFIED",
            "LOCATION_ROLE_DEFINITIONS",
            "LOCATION_ROLE_SETTINGS",
        ]
    );
    let roles: Vec<i32> = pool()
        .get_enum_by_name("mintswarm.runner.v1.LocationRole")
        .expect("LocationRole is defined")
        .values()
        .map(|value| value.number())
        .collect();
    assert_eq!(roles, [0, 1, 2]);
    let location = message("LocationTarget");
    let fields: Vec<(u32, String)> = location
        .fields()
        .map(|field| (field.number(), field.name().to_owned()))
        .collect();
    assert_eq!(fields, [(1, "role".to_owned())]);
    for name in ["HelloAccepted", "RegisterResponse"] {
        let field = message(name)
            .get_field_by_name("memory_store")
            .unwrap_or_else(|| panic!("{name} has memory_store"));
        let prost_reflect::Kind::Message(kind) = field.kind() else {
            panic!("memory_store is a message");
        };
        assert_eq!(kind.full_name(), "mintswarm.runner.v1.MemoryStoreLocation");
    }
    for (name, numbers) in [("HelloAccepted", [11, 12]), ("RegisterResponse", [7, 8])] {
        for (field_name, number) in ["definitions", "settings"].into_iter().zip(numbers) {
            let field = message(name)
                .get_field_by_name(field_name)
                .unwrap_or_else(|| panic!("{name} has {field_name}"));
            assert_eq!(field.number(), number, "{name}.{field_name}");
            let prost_reflect::Kind::Message(kind) = field.kind() else {
                panic!("{field_name} is a message");
            };
            assert_eq!(kind.full_name(), "mintswarm.runner.v1.ProjectLocation");
        }
    }
    let fields: Vec<(u32, String)> = message("ProjectLocation")
        .fields()
        .map(|field| (field.number(), field.name().to_owned()))
        .collect();
    assert_eq!(
        fields,
        [
            (1, "remote".to_owned()),
            (2, "git_ref".to_owned()),
            (3, "path".to_owned()),
        ]
    );
}

#[test]
fn claim_result_field_2_is_repeated_assignment() {
    let field = message("ClaimResult")
        .get_field(2)
        .expect("ClaimResult has field 2");
    assert_eq!(field.name(), "assignments");
    assert!(field.is_list());
    assert!(field.containing_oneof().is_none());
    let prost_reflect::Kind::Message(kind) = field.kind() else {
        panic!("field 2 is a message");
    };
    assert_eq!(kind.full_name(), "mintswarm.runner.v1.Assignment");

    let assignment = message("Assignment");
    let oneofs: Vec<String> = assignment
        .oneofs()
        .map(|oneof| oneof.name().to_owned())
        .collect();
    assert_eq!(oneofs, ["work"]);
    let fields: Vec<String> = assignment
        .fields()
        .map(|field| field.name().to_owned())
        .collect();
    assert_eq!(
        fields,
        [
            "stage",
            "step",
            "lease",
            "checkpoint",
            "attempt_number",
            "api_key"
        ]
    );
    let lease: Vec<String> = message("Lease")
        .fields()
        .map(|field| field.name().to_owned())
        .collect();
    assert_eq!(lease, ["epoch", "expires_at"]);
}

/// The message type of `field`.
fn message_type(field: &prost_reflect::FieldDescriptor) -> String {
    let prost_reflect::Kind::Message(kind) = field.kind() else {
        panic!("{} is a message", field.name());
    };
    kind.full_name().to_owned()
}

#[test]
fn telemetry_is_case_11_and_heartbeat_alone_holds_the_load() {
    let request = message("ConnectRequest");
    let field = request.get_field(11).expect("ConnectRequest has field 11");
    assert_eq!(field.name(), "telemetry");
    assert_eq!(
        field
            .containing_oneof()
            .map(|oneof| oneof.name().to_owned()),
        Some("body".to_owned())
    );
    assert_eq!(message_type(&field), "mintswarm.runner.v1.Telemetry");
    assert!(request.get_field(9).is_none());
    assert_eq!(request.reserved_ranges().count(), 0);
    assert_eq!(request.reserved_names().count(), 0);

    let telemetry = message("Telemetry");
    let fields: Vec<String> = telemetry
        .fields()
        .map(|field| field.name().to_owned())
        .collect();
    assert_eq!(fields, ["metrics"]);
    let metrics = telemetry.get_field(1).expect("Telemetry has field 1");
    assert_eq!(metrics.name(), "metrics");
    assert_eq!(
        message_type(&metrics),
        "opentelemetry.proto.collector.metrics.v1.ExportMetricsServiceRequest"
    );

    // Only `Heartbeat.load` holds a `LoadSummary`: no other message reports
    // the host's load.
    let holders: Vec<String> = pool()
        .all_messages()
        .flat_map(|message| message.fields().collect::<Vec<_>>())
        .filter(|field| {
            matches!(field.kind(), prost_reflect::Kind::Message(kind)
                if kind.full_name() == "mintswarm.runner.v1.LoadSummary")
        })
        .map(|field| field.full_name().to_owned())
        .collect();
    assert_eq!(holders, ["mintswarm.runner.v1.Heartbeat.load"]);
    let comment =
        mintswarm_proto::leading_comment("mintswarm.runner.v1.SessionTimings.metrics_seconds")
            .expect("metrics_seconds is documented");
    assert!(comment.contains("Telemetry"), "{comment}");
}

#[test]
fn claim_carries_slots_and_no_worker_id() {
    let claim = message("Claim");
    let field = claim.get_field(2).expect("Claim has field 2");
    assert_eq!(field.name(), "slots");
    assert!(claim.get_field_by_name("worker_id").is_none());
    let heartbeat = message("Heartbeat");
    assert!(heartbeat.get_field_by_name("suspended_kept").is_some());
    assert!(heartbeat.get_field_by_name("budget").is_some());
}

#[test]
fn heartbeat_carries_the_design_fields() {
    let Heartbeat {
        state,
        workers_free,
        workers_total,
        load,
        throttled_until,
        held,
        last_seq,
        capabilities_digest,
        suspended_kept,
        budget,
    } = heartbeat();
    assert_eq!(state, i32::from(RunnerState::Online));
    assert!(workers_free <= workers_total);
    let LoadSummary {
        cpu_pct,
        load_1m,
        mem_used_pct,
        disk_low,
    } = load.expect("load is set");
    assert!(cpu_pct > 0.0 && load_1m > 0.0 && mem_used_pct > 0.0);
    assert!(!disk_low);
    assert!(throttled_until.is_some());
    assert_eq!(held.len(), 1);
    assert_eq!(last_seq, 57);
    assert_eq!(capabilities_digest.len(), 64);
    assert_eq!(suspended_kept, ["job-7"]);
    let [
        usage::Limit {
            name,
            used_percent,
            resets_at,
            observed_at,
        },
    ] = budget.as_slice()
    else {
        panic!("one budget limit");
    };
    assert_eq!(name, "five_hour");
    assert!(*used_percent > 0.0);
    assert!(resets_at.is_some());
    assert!(observed_at.is_some());
}

/// The oneof name of a lease's state; wildcard-free.
fn lease_state_name(state: &lease_state::State) -> &'static str {
    match state {
        lease_state::State::ExpiresAt(_) => "expires_at",
        lease_state::State::Revoked(_) => "revoked",
    }
}

#[test]
fn heartbeat_ack_carries_the_design_fields() {
    let ack = HeartbeatAck {
        leases: vec![
            LeaseState {
                attempt_id: "attempt-1".to_owned(),
                lease_epoch: 3,
                state: Some(lease_state::State::ExpiresAt(
                    mintswarm_proto::prost_types::Timestamp {
                        seconds: 1_800_000_060,
                        nanos: 0,
                    },
                )),
            },
            LeaseState {
                attempt_id: "attempt-2".to_owned(),
                lease_epoch: 1,
                state: Some(lease_state::State::Revoked(lease_state::Revoked {})),
            },
        ],
        plane_time: at(1_800_000_000),
        resend_capabilities: true,
    };
    let names: Vec<&str> = ack
        .leases
        .iter()
        .filter_map(|lease| lease.state.as_ref().map(lease_state_name))
        .collect();
    assert_eq!(names, ["expires_at", "revoked"]);
    let decoded = HeartbeatAck::decode(ack.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, ack);
}

/// The oneof name of a directive's kind; wildcard-free.
fn directive_name(kind: &directive::Kind) -> &'static str {
    match kind {
        directive::Kind::Cancel(_) => "cancel",
        directive::Kind::Interrupt(_) => "interrupt",
        directive::Kind::Deliver(_) => "deliver",
        directive::Kind::Drain(_) => "drain",
        directive::Kind::Upgrade(_) => "upgrade",
        directive::Kind::ProposeMemoryRemoval(_) => "propose_memory_removal",
    }
}

#[test]
fn directive_has_every_kind() {
    let all = directives();
    let names: Vec<&str> = all
        .iter()
        .filter_map(|directive| directive.kind.as_ref().map(directive_name))
        .collect();
    assert_eq!(
        names,
        [
            "cancel",
            "interrupt",
            "deliver",
            "drain",
            "upgrade",
            "propose_memory_removal"
        ]
    );
    assert_eq!(oneof_cases("mintswarm.runner.v1.Directive", "kind"), names);
    let ids: Vec<&str> = all.iter().map(|d| d.directive_id.as_str()).collect();
    assert_eq!(ids, ["d-1", "d-2", "d-3", "d-4", "d-5", "d-6"]);
    for directive in all {
        let decoded = Directive::decode(directive.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(decoded, directive);
    }
}

#[test]
fn go_away_keeps_an_unset_reconnect_after_apart_from_zero() {
    let unset = GoAway {
        reason: GoAwayReason::Shutdown.into(),
        reconnect_after: None,
    };
    let zero = GoAway {
        reason: GoAwayReason::Shutdown.into(),
        reconnect_after: Some(mintswarm_proto::prost_types::Duration::default()),
    };
    let decoded_unset = GoAway::decode(unset.encode_to_vec().as_slice()).expect("decodes");
    let decoded_zero = GoAway::decode(zero.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded_unset.reconnect_after, None);
    assert_eq!(
        decoded_zero.reconnect_after,
        Some(mintswarm_proto::prost_types::Duration::default())
    );
    assert_ne!(decoded_unset, decoded_zero);
}

#[test]
fn claim_refusal_reasons() {
    let all = [
        ClaimRefusalReason::Unspecified,
        ClaimRefusalReason::Draining,
        ClaimRefusalReason::Throttled,
        ClaimRefusalReason::Observer,
        ClaimRefusalReason::Paused,
    ];
    for reason in all {
        // Wildcard-free: a value added to the enum fails compilation here.
        match reason {
            ClaimRefusalReason::Unspecified
            | ClaimRefusalReason::Draining
            | ClaimRefusalReason::Throttled
            | ClaimRefusalReason::Observer
            | ClaimRefusalReason::Paused => {}
        }
    }
    let names = [
        "CLAIM_REFUSAL_REASON_UNSPECIFIED",
        "CLAIM_REFUSAL_REASON_DRAINING",
        "CLAIM_REFUSAL_REASON_THROTTLED",
        "CLAIM_REFUSAL_REASON_OBSERVER",
        "CLAIM_REFUSAL_REASON_PAUSED",
    ];
    let resolved: Vec<Option<ClaimRefusalReason>> = names
        .iter()
        .map(|name| ClaimRefusalReason::from_str_name(name))
        .collect();
    assert_eq!(resolved, all.map(Some));
}

#[test]
fn go_away_reasons() {
    let all = [
        GoAwayReason::Unspecified,
        GoAwayReason::Superseded,
        GoAwayReason::TokenExpired,
        GoAwayReason::Shutdown,
    ];
    for reason in all {
        // Wildcard-free: a value added to the enum fails compilation here.
        match reason {
            GoAwayReason::Unspecified
            | GoAwayReason::Superseded
            | GoAwayReason::TokenExpired
            | GoAwayReason::Shutdown => {}
        }
    }
    let names = [
        "GO_AWAY_REASON_UNSPECIFIED",
        "GO_AWAY_REASON_SUPERSEDED",
        "GO_AWAY_REASON_TOKEN_EXPIRED",
        "GO_AWAY_REASON_SHUTDOWN",
    ];
    let resolved: Vec<Option<GoAwayReason>> = names
        .iter()
        .map(|name| GoAwayReason::from_str_name(name))
        .collect();
    assert_eq!(resolved, all.map(Some));
}

#[test]
fn hello_rejection_statuses() {
    let all = [
        HelloRejectionStatus::Unspecified,
        HelloRejectionStatus::UpgradeRequired,
        HelloRejectionStatus::Revoked,
        HelloRejectionStatus::RepositoryMismatch,
    ];
    for status in all {
        // Wildcard-free: a value added to the enum fails compilation here.
        match status {
            HelloRejectionStatus::Unspecified
            | HelloRejectionStatus::UpgradeRequired
            | HelloRejectionStatus::Revoked
            | HelloRejectionStatus::RepositoryMismatch => {}
        }
    }
    let names = [
        "HELLO_REJECTION_STATUS_UNSPECIFIED",
        "HELLO_REJECTION_STATUS_UPGRADE_REQUIRED",
        "HELLO_REJECTION_STATUS_REVOKED",
        "HELLO_REJECTION_STATUS_REPOSITORY_MISMATCH",
    ];
    let resolved: Vec<Option<HelloRejectionStatus>> = names
        .iter()
        .map(|name| HelloRejectionStatus::from_str_name(name))
        .collect();
    assert_eq!(resolved, all.map(Some));
}

#[test]
fn runner_modes_and_states() {
    let modes = [
        RunnerMode::Unspecified,
        RunnerMode::Worker,
        RunnerMode::Observer,
    ];
    for mode in modes {
        // Wildcard-free: a value added to the enum fails compilation here.
        match mode {
            RunnerMode::Unspecified | RunnerMode::Worker | RunnerMode::Observer => {}
        }
    }
    let resolved: Vec<Option<RunnerMode>> = [
        "RUNNER_MODE_UNSPECIFIED",
        "RUNNER_MODE_WORKER",
        "RUNNER_MODE_OBSERVER",
    ]
    .iter()
    .map(|name| RunnerMode::from_str_name(name))
    .collect();
    assert_eq!(resolved, modes.map(Some));

    let states = [
        RunnerState::Unspecified,
        RunnerState::Online,
        RunnerState::Draining,
        RunnerState::Paused,
    ];
    for state in states {
        // Wildcard-free: a value added to the enum fails compilation here.
        match state {
            RunnerState::Unspecified
            | RunnerState::Online
            | RunnerState::Draining
            | RunnerState::Paused => {}
        }
    }
    let resolved: Vec<Option<RunnerState>> = [
        "RUNNER_STATE_UNSPECIFIED",
        "RUNNER_STATE_ONLINE",
        "RUNNER_STATE_DRAINING",
        "RUNNER_STATE_PAUSED",
    ]
    .iter()
    .map(|name| RunnerState::from_str_name(name))
    .collect();
    assert_eq!(resolved, states.map(Some));
}

#[test]
fn step_kinds() {
    let all = [
        StepKind::Unspecified,
        StepKind::Prepare,
        StepKind::Commit,
        StepKind::Gates,
        StepKind::Push,
        StepKind::Bundle,
        StepKind::KeepRound,
        StepKind::DependencyInputs,
        StepKind::LandingFacts,
        StepKind::TrackerEffects,
        StepKind::FileChildren,
        StepKind::PermissionChange,
    ];
    for kind in all {
        // Wildcard-free: a value added to the enum fails compilation here.
        match kind {
            StepKind::Unspecified
            | StepKind::Prepare
            | StepKind::Commit
            | StepKind::Gates
            | StepKind::Push
            | StepKind::Bundle
            | StepKind::KeepRound
            | StepKind::DependencyInputs
            | StepKind::LandingFacts
            | StepKind::TrackerEffects
            | StepKind::FileChildren
            | StepKind::PermissionChange => {}
        }
    }
    let names: Vec<&str> = all.iter().map(|kind| kind.as_str_name()).collect();
    assert_eq!(
        names,
        [
            "STEP_KIND_UNSPECIFIED",
            "STEP_KIND_PREPARE",
            "STEP_KIND_COMMIT",
            "STEP_KIND_GATES",
            "STEP_KIND_PUSH",
            "STEP_KIND_BUNDLE",
            "STEP_KIND_KEEP_ROUND",
            "STEP_KIND_DEPENDENCY_INPUTS",
            "STEP_KIND_LANDING_FACTS",
            "STEP_KIND_TRACKER_EFFECTS",
            "STEP_KIND_FILE_CHILDREN",
            "STEP_KIND_PERMISSION_CHANGE",
        ]
    );
}

#[test]
fn smaller_enums() {
    for state in [
        PlaneAttemptState::Unspecified,
        PlaneAttemptState::Assigned,
        PlaneAttemptState::Started,
    ] {
        // Wildcard-free: a value added to the enum fails compilation here.
        match state {
            PlaneAttemptState::Unspecified
            | PlaneAttemptState::Assigned
            | PlaneAttemptState::Started => {}
        }
    }
    for reason in [GoodbyeReason::Unspecified, GoodbyeReason::Drained] {
        // Wildcard-free: a value added to the enum fails compilation here.
        match reason {
            GoodbyeReason::Unspecified | GoodbyeReason::Drained => {}
        }
    }
    for reason in [
        SuspendReason::Unspecified,
        SuspendReason::NeedsInput,
        SuspendReason::Drain,
    ] {
        // Wildcard-free: a value added to the enum fails compilation here.
        match reason {
            SuspendReason::Unspecified | SuspendReason::NeedsInput | SuspendReason::Drain => {}
        }
    }
    for purpose in [
        BlobPurpose::Unspecified,
        BlobPurpose::Outbox,
        BlobPurpose::Checkpoint,
        BlobPurpose::Policy,
        BlobPurpose::MemoryAssessment,
    ] {
        // Wildcard-free: a value added to the enum fails compilation here.
        match purpose {
            BlobPurpose::Unspecified
            | BlobPurpose::Outbox
            | BlobPurpose::Checkpoint
            | BlobPurpose::Policy
            | BlobPurpose::MemoryAssessment => {}
        }
    }
    assert_eq!(
        BlobPurpose::from_str_name("BLOB_PURPOSE_MEMORY_ASSESSMENT"),
        Some(BlobPurpose::MemoryAssessment)
    );
    assert_eq!(BlobPurpose::MemoryAssessment as i32, 4);
    assert_eq!(
        SuspendReason::from_str_name("SUSPEND_REASON_NEEDS_INPUT"),
        Some(SuspendReason::NeedsInput)
    );
    assert_eq!(
        BlobPurpose::from_str_name("BLOB_PURPOSE_CHECKPOINT"),
        Some(BlobPurpose::Checkpoint)
    );
    assert_eq!(
        BlobPurpose::from_str_name("BLOB_PURPOSE_POLICY"),
        Some(BlobPurpose::Policy)
    );
    assert_eq!(
        PlaneAttemptState::from_str_name("PLANE_ATTEMPT_STATE_ASSIGNED"),
        Some(PlaneAttemptState::Assigned)
    );
    assert_eq!(
        GoodbyeReason::from_str_name("GOODBYE_REASON_DRAINED"),
        Some(GoodbyeReason::Drained)
    );
}

/// The oneof name of a step job's parameters; wildcard-free.
fn parameters_name(parameters: &step_job::Parameters) -> &'static str {
    match parameters {
        step_job::Parameters::Push(_) => "push",
        step_job::Parameters::Gates(_) => "gates",
        step_job::Parameters::Commit(_) => "commit",
        step_job::Parameters::KeepRound(_) => "keep_round",
        step_job::Parameters::LandingFacts(_) => "landing_facts",
        step_job::Parameters::PermissionChange(_) => "permission_change",
    }
}

#[test]
fn step_jobs_carry_one_parameters_case_each() {
    let jobs = step_jobs();
    let names: Vec<&str> = jobs
        .iter()
        .filter_map(|job| job.parameters.as_ref().map(parameters_name))
        .collect();
    assert_eq!(
        names,
        [
            "push",
            "gates",
            "commit",
            "keep_round",
            "landing_facts",
            "permission_change"
        ]
    );
    for job in jobs {
        let decoded = StepJob::decode(job.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(decoded, job);
    }
    let StepJob {
        job_id,
        attempt_id,
        step,
        base,
        head,
        inputs,
        parameters,
        tracker,
        sources,
    } = step_jobs().remove(0);
    assert_eq!(
        (job_id.as_str(), attempt_id.as_str()),
        ("job-9", "attempt-4")
    );
    assert_eq!(step, i32::from(StepKind::Push));
    assert_eq!(base.len(), 40);
    assert!(head.is_some());
    let InputRef { path, sha256, size } = inputs.into_iter().next().expect("an input");
    assert_eq!((path.as_str(), sha256.len(), size), ("issue.md", 64, 1));
    let Some(step_job::Parameters::Push(PushParameters {
        remote,
        branch,
        work_branch,
        expected_remote_head,
    })) = parameters
    else {
        panic!("the first job pushes");
    };
    assert!(remote.ends_with(".git"));
    assert_eq!(branch, "mintswarm/467-runner-protos");
    assert_eq!(work_branch, "master");
    assert_eq!(expected_remote_head.map(|head| head.len()), Some(40));
    assert_eq!(tracker, None);
    assert_eq!(sources, None);
}

#[test]
fn tracker_binding_has_the_key_the_mapping_and_each_fields_mode() {
    // The exact field lists leave no room for a mapping section or a
    // settings commit.
    assert_eq!(
        fields_of("mintswarm.runner.v1.TrackerBinding"),
        ["tracker_key", "mapping_name", "fields"]
    );
    let fields = message("TrackerBinding")
        .get_field_by_name("fields")
        .expect("TrackerBinding has fields");
    assert!(fields.is_map());
    let prost_reflect::Kind::Message(entry) = fields.kind() else {
        panic!("fields is a map");
    };
    assert_eq!(
        message_type(&entry.map_entry_value_field()),
        "mintswarm.runner.v1.FieldBinding"
    );

    assert_eq!(
        fields_of("mintswarm.runner.v1.FieldBinding"),
        ["field", "labels"]
    );
    assert_eq!(
        oneof_cases("mintswarm.runner.v1.FieldBinding", "mode"),
        ["field", "labels"]
    );
    assert_eq!(fields_of("mintswarm.runner.v1.FieldBinding.Field"), ["id"]);
    assert!(fields_of("mintswarm.runner.v1.FieldBinding.Labels").is_empty());

    for job in ["StageJob", "StepJob"] {
        let tracker = message(job)
            .get_field_by_name("tracker")
            .unwrap_or_else(|| panic!("{job} has tracker"));
        assert!(!tracker.is_list() && !tracker.is_map());
        assert!(tracker.containing_oneof().is_none());
        assert_eq!(message_type(&tracker), "mintswarm.runner.v1.TrackerBinding");
    }
}

#[test]
fn stage_and_step_jobs_carry_the_source_refs() {
    assert_eq!(fields_of("mintswarm.runner.v1.SourceRefs"), ["sources"]);
    assert_eq!(
        fields_of("mintswarm.runner.v1.SourceRefs.SourceRepo"),
        ["locator", "forks"]
    );
    let sources = message("SourceRefs")
        .get_field_by_name("sources")
        .expect("SourceRefs has sources");
    assert!(sources.is_list());
    assert_eq!(
        message_type(&sources),
        "mintswarm.runner.v1.SourceRefs.SourceRepo"
    );

    for job in ["StageJob", "StepJob"] {
        let sources = message(job)
            .get_field_by_name("sources")
            .unwrap_or_else(|| panic!("{job} has sources"));
        assert!(!sources.is_list() && !sources.is_map());
        assert!(sources.containing_oneof().is_none());
        assert_eq!(message_type(&sources), "mintswarm.runner.v1.SourceRefs");
    }
}

/// The mode of the entry `name` of `binding`.
fn mode_of<'binding>(
    binding: &'binding TrackerBinding,
    name: &str,
) -> &'binding field_binding::Mode {
    binding
        .fields
        .get(name)
        .and_then(|entry| entry.mode.as_ref())
        .unwrap_or_else(|| panic!("the binding has a mode for {name}"))
}

/// The decoded binding holds `size` in field mode with its id, and
/// `priority` in labels mode.
fn assert_binding_modes(binding: Option<&TrackerBinding>) {
    let binding = binding.expect("the decoded job has a binding");
    assert_eq!(
        mode_of(binding, "size"),
        &field_binding::Mode::Field(field_binding::Field {
            id: "IFSS_kwDO1".to_owned(),
        })
    );
    assert_eq!(
        mode_of(binding, "priority"),
        &field_binding::Mode::Labels(field_binding::Labels {})
    );
}

#[test]
fn stage_and_step_jobs_with_a_tracker_binding_encode_and_decode_equal() {
    let Some(assignment::Work::Stage(stage)) = stage_assignment().work else {
        panic!("the stage assignment holds a stage job");
    };
    let decoded = StageJob::decode(stage.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, stage);
    assert_binding_modes(decoded.tracker.as_ref());

    let Some(assignment::Work::Step(step)) = step_assignment().work else {
        panic!("the step assignment holds a step job");
    };
    let decoded = StepJob::decode(step.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, step);
    assert_binding_modes(decoded.tracker.as_ref());
}

#[test]
fn credential_messages_carry_the_design_fields() {
    for request in credential_requests() {
        let decoded =
            CredentialRequest::decode(request.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(decoded, request);
    }
    for response in credential_responses() {
        let decoded =
            CredentialResponse::decode(response.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(decoded, response);
    }
    let mut requests = credential_requests().into_iter();
    let CredentialRequest {
        request_id,
        target,
        fence,
        binding,
    } = requests.next().expect("a fetch request");
    assert_eq!(request_id, "cred-1");
    let Some(CredentialTarget {
        place: Some(credential_target::Place::RepoKey(repo_key)),
    }) = target
    else {
        panic!("the first request targets a repository");
    };
    assert_eq!(repo_key, "mintswarm");
    let CredentialFence {
        job_id,
        attempt_id,
        lease_epoch,
    } = fence.expect("the first request is fenced");
    assert_eq!(
        (job_id.as_str(), attempt_id.as_str()),
        ("job-8", "attempt-3")
    );
    assert_eq!(lease_epoch, 1);
    let Some(credential_request::Binding::Fetch(FetchBinding {})) = binding else {
        panic!("the first request fetches");
    };
    let Some(credential_request::Binding::Push(PushBinding {
        branch,
        commit,
        expected_remote_head,
        changes_bundle_sha256,
        memory_change,
    })) = requests.next().expect("a push request").binding
    else {
        panic!("the second request pushes");
    };
    assert_eq!(branch, "mintswarm/467-runner-protos");
    assert_eq!(commit.len(), 40);
    assert!(expected_remote_head.is_none());
    assert_eq!(changes_bundle_sha256.len(), 64);
    assert!(memory_change.is_none());
    let Some(credential_request::Binding::OpenPullRequest(OpenPullRequestBinding {
        head_branch,
        base_branch,
        head_commit,
    })) = requests
        .next()
        .expect("an open pull request request")
        .binding
    else {
        panic!("the third request opens a pull request");
    };
    assert_eq!(
        (head_branch.as_str(), base_branch.as_str()),
        ("mintswarm/467-runner-protos", "master")
    );
    assert_eq!(head_commit.len(), 40);
    let unfenced = requests.next().expect("an unfenced request");
    assert!(unfenced.fence.is_none());
    assert!(matches!(
        unfenced.target.and_then(|target| target.place),
        Some(credential_target::Place::MemoryStore(MemoryStoreTarget {}))
    ));
    let roles: Vec<LocationRole> = requests
        .filter_map(
            |request| match request.target.and_then(|target| target.place) {
                Some(credential_target::Place::Location(LocationTarget { role })) => {
                    Some(LocationRole::try_from(role).expect("a known role"))
                }
                _ => None,
            },
        )
        .collect();
    assert_eq!(roles, [LocationRole::Definitions, LocationRole::Settings]);

    let mut responses = credential_responses().into_iter();
    let CredentialResponse { request_id, result } = responses.next().expect("a credential");
    assert_eq!(request_id, "cred-1");
    let Some(credential_response::Result::Credential(Credential {
        token,
        expires_at,
        permissions,
    })) = result
    else {
        panic!("the first response grants");
    };
    assert!(token.is_some());
    assert!(expires_at.is_some());
    assert_eq!(permissions, ["contents: write"]);
    let Some(credential_response::Result::Denied(Denied { reason, detail })) =
        responses.next().expect("a denial").result
    else {
        panic!("the second response denies");
    };
    assert_eq!(reason, i32::from(CredentialDenialReason::StaleFence));
    assert!(!detail.is_empty());
}

#[test]
fn field_6_of_each_envelope_is_its_credential_case() {
    for (envelope, name, kind) in [
        (
            "ConnectRequest",
            "credential_request",
            "mintswarm.runner.v1.CredentialRequest",
        ),
        (
            "ConnectResponse",
            "credential_response",
            "mintswarm.runner.v1.CredentialResponse",
        ),
    ] {
        let field = message(envelope)
            .get_field(6)
            .unwrap_or_else(|| panic!("{envelope} has field 6"));
        assert_eq!(field.name(), name);
        assert_eq!(
            field
                .containing_oneof()
                .map(|oneof| oneof.name().to_owned()),
            Some("body".to_owned()),
            "{envelope}"
        );
        assert_eq!(message_type(&field), kind);
    }
}

#[test]
fn step_job_parameters_has_one_message_per_kind_that_takes_parameters() {
    let step_job = message("StepJob");
    let oneof = step_job
        .oneofs()
        .find(|oneof| oneof.name() == "parameters")
        .expect("StepJob has a parameters oneof");
    let cases: Vec<(u32, String, String)> = oneof
        .fields()
        .map(|field| {
            (
                field.number(),
                field.name().to_owned(),
                message_type(&field),
            )
        })
        .collect();
    let expected: Vec<(u32, String, String)> = [
        (10, "push", "PushParameters"),
        (11, "gates", "GatesParameters"),
        (12, "commit", "CommitParameters"),
        (13, "keep_round", "KeepRoundParameters"),
        (14, "landing_facts", "LandingFactsParameters"),
        (15, "permission_change", "PermissionChangeParameters"),
    ]
    .into_iter()
    .map(|(number, name, kind)| {
        (
            number,
            name.to_owned(),
            format!("mintswarm.runner.v1.{kind}"),
        )
    })
    .collect();
    assert_eq!(cases, expected);
}

#[test]
fn credential_and_parameter_enums() {
    let reasons = [
        CredentialDenialReason::Unspecified,
        CredentialDenialReason::StaleFence,
        CredentialDenialReason::NotBound,
        CredentialDenialReason::Policy,
        CredentialDenialReason::Unavailable,
        CredentialDenialReason::UnknownTarget,
        CredentialDenialReason::IntentionNotAllowed,
        CredentialDenialReason::NoInstallation,
        CredentialDenialReason::HostRefused,
    ];
    for reason in reasons {
        // Wildcard-free: a value added to the enum fails compilation here.
        match reason {
            CredentialDenialReason::Unspecified
            | CredentialDenialReason::StaleFence
            | CredentialDenialReason::NotBound
            | CredentialDenialReason::Policy
            | CredentialDenialReason::Unavailable
            | CredentialDenialReason::UnknownTarget
            | CredentialDenialReason::IntentionNotAllowed
            | CredentialDenialReason::NoInstallation
            | CredentialDenialReason::HostRefused => {}
        }
    }
    let names: Vec<&str> = reasons.iter().map(|reason| reason.as_str_name()).collect();
    assert_eq!(
        names,
        [
            "CREDENTIAL_DENIAL_REASON_UNSPECIFIED",
            "CREDENTIAL_DENIAL_REASON_STALE_FENCE",
            "CREDENTIAL_DENIAL_REASON_NOT_BOUND",
            "CREDENTIAL_DENIAL_REASON_POLICY",
            "CREDENTIAL_DENIAL_REASON_UNAVAILABLE",
            "CREDENTIAL_DENIAL_REASON_UNKNOWN_TARGET",
            "CREDENTIAL_DENIAL_REASON_INTENTION_NOT_ALLOWED",
            "CREDENTIAL_DENIAL_REASON_NO_INSTALLATION",
            "CREDENTIAL_DENIAL_REASON_HOST_REFUSED",
        ]
    );
    for kind in [
        KeepRoundKind::Unspecified,
        KeepRoundKind::Gates,
        KeepRoundKind::Review,
    ] {
        // Wildcard-free: a value added to the enum fails compilation here.
        match kind {
            KeepRoundKind::Unspecified | KeepRoundKind::Gates | KeepRoundKind::Review => {}
        }
    }
    for (name, reason) in [
        (
            "CREDENTIAL_DENIAL_REASON_UNKNOWN_TARGET",
            CredentialDenialReason::UnknownTarget,
        ),
        (
            "CREDENTIAL_DENIAL_REASON_INTENTION_NOT_ALLOWED",
            CredentialDenialReason::IntentionNotAllowed,
        ),
        (
            "CREDENTIAL_DENIAL_REASON_NO_INSTALLATION",
            CredentialDenialReason::NoInstallation,
        ),
        (
            "CREDENTIAL_DENIAL_REASON_HOST_REFUSED",
            CredentialDenialReason::HostRefused,
        ),
    ] {
        assert_eq!(CredentialDenialReason::from_str_name(name), Some(reason));
    }
    assert_eq!(
        KeepRoundKind::from_str_name("KEEP_ROUND_KIND_REVIEW"),
        Some(KeepRoundKind::Review)
    );
}

/// The field names of the message `full_name`, in field order.
fn fields_of(full_name: &str) -> Vec<String> {
    pool()
        .get_message_by_name(full_name)
        .unwrap_or_else(|| panic!("{full_name} is defined"))
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
}

/// The cases of the oneof `oneof` of the message `full_name`.
fn oneof_cases(full_name: &str, oneof: &str) -> Vec<String> {
    pool()
        .get_message_by_name(full_name)
        .unwrap_or_else(|| panic!("{full_name} is defined"))
        .oneofs()
        .find(|found| found.name() == oneof)
        .unwrap_or_else(|| panic!("{full_name} has the oneof {oneof}"))
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
}

/// The value names of the enum `full_name`, in number order.
fn enum_values(full_name: &str) -> Vec<String> {
    pool()
        .get_enum_by_name(full_name)
        .unwrap_or_else(|| panic!("{full_name} is defined"))
        .values()
        .map(|value| value.name().to_owned())
        .collect()
}

#[test]
fn permission_messages_carry_the_contract_fields() {
    const JOB: &str = "mintswarm.job.v1";
    assert_eq!(
        fields_of(&format!("{JOB}.PermissionRequest")),
        [
            "request_id",
            "job_id",
            "attempt_id",
            "lease_epoch",
            "agent",
            "command_sha256",
            "redacted",
            "suggestion",
            "trace",
            "commands",
            "unclassified_text",
            "redacted_text",
        ]
    );
    assert_eq!(
        oneof_cases(&format!("{JOB}.PermissionRequest"), "command"),
        ["commands", "unclassified_text", "redacted_text"]
    );
    assert_eq!(fields_of(&format!("{JOB}.ShellCommands")), ["commands"]);
    assert_eq!(
        fields_of(&format!("{JOB}.ShellCommand")),
        ["argv", "redirections", "unquoted_glob"]
    );
    assert_eq!(
        fields_of(&format!("{JOB}.ShellRedirection")),
        ["fd", "operator", "target"]
    );
    assert_eq!(
        enum_values(&format!("{JOB}.PermissionDecision")),
        [
            "PERMISSION_DECISION_UNSPECIFIED",
            "PERMISSION_DECISION_ALLOW",
            "PERMISSION_DECISION_REJECT",
            "PERMISSION_DECISION_ALLOW_SIMILAR",
        ]
    );
    assert_eq!(
        fields_of(&format!("{JOB}.PermissionAnswer")),
        ["decision", "message", "rule"]
    );
    assert_eq!(
        oneof_cases(&format!("{JOB}.PermissionAcknowledgement"), "result"),
        ["answer", "job_opened"]
    );
    assert_eq!(
        fields_of(&format!("{JOB}.PermissionJobOpened")),
        ["interaction_id"]
    );
    assert_eq!(
        fields_of(&format!("{JOB}.PermissionAnswered")),
        [
            "request_id",
            "job_id",
            "attempt_id",
            "lease_epoch",
            "answer"
        ]
    );

    // The item rule: its kind, its matcher or digest, its effect and a
    // deny's message.
    assert_eq!(
        fields_of(&format!("{JOB}.ItemRule")),
        ["kind", "matcher", "digest", "effect", "message"]
    );
    assert_eq!(
        oneof_cases(&format!("{JOB}.ItemRule"), "target"),
        ["matcher", "digest"]
    );
    assert_eq!(
        enum_values(&format!("{JOB}.ItemRuleKind")),
        [
            "ITEM_RULE_KIND_UNSPECIFIED",
            "ITEM_RULE_KIND_PREFIX",
            "ITEM_RULE_KIND_EXACT",
            "ITEM_RULE_KIND_RAW",
        ]
    );
    assert_eq!(
        enum_values(&format!("{JOB}.ItemRuleEffect")),
        [
            "ITEM_RULE_EFFECT_UNSPECIFIED",
            "ITEM_RULE_EFFECT_ALLOW",
            "ITEM_RULE_EFFECT_DENY",
        ]
    );

    // The stage job's policy and item rules.
    let stage_job = message("StageJob");
    let policy = stage_job
        .get_field_by_name("policy_sha256")
        .expect("StageJob has policy_sha256");
    assert_eq!(policy.kind(), prost_reflect::Kind::String);
    let rules = stage_job
        .get_field_by_name("item_rules")
        .expect("StageJob has item_rules");
    assert!(rules.is_list());
    assert_eq!(message_type(&rules), format!("{JOB}.ItemRule"));

    // The change order: the authorisation, its location, the login, and each
    // path's content or delete marker with its base blob.
    assert_eq!(
        fields_of("mintswarm.runner.v1.PermissionChangeParameters"),
        [
            "authorisation_id",
            "remote",
            "base_branch",
            "location_path",
            "head_branch",
            "login",
            "files",
        ]
    );
    assert_eq!(
        fields_of("mintswarm.runner.v1.PermissionChangeFile"),
        ["path", "content", "delete", "base_blob"]
    );
    assert_eq!(
        oneof_cases("mintswarm.runner.v1.PermissionChangeFile", "change"),
        ["content", "delete"]
    );
    assert_eq!(message("PermissionChangeDelete").fields().count(), 0);

    // Each message round-trips.
    let request = permission_request();
    let decoded = PermissionRequest::decode(request.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, request);
    let answer = permission_answer();
    let decoded = PermissionAnswer::decode(answer.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, answer);
    assert_eq!(decoded.decision(), PermissionDecision::AllowSimilar);
}

#[test]
fn question_set_messages_carry_the_contract_fields() {
    assert_eq!(
        fields_of("mintswarm.runner.v1.QuestionSetRequest"),
        [
            "request_id",
            "job_id",
            "attempt_id",
            "lease_epoch",
            "agent",
            "questions",
        ]
    );
    // The questions are the one `Question` of `events.proto`.
    let questions = message("QuestionSetRequest")
        .get_field_by_name("questions")
        .expect("QuestionSetRequest has questions");
    assert!(questions.is_list());
    assert_eq!(message_type(&questions), "mintswarm.runner.v1.Question");
    assert_eq!(
        message("Question").parent_file().name(),
        "mintswarm/runner/v1/events.proto"
    );
    assert_eq!(
        fields_of("mintswarm.runner.v1.QuestionSetAcknowledgement"),
        ["request_id", "opened", "refused"]
    );
    assert_eq!(
        oneof_cases("mintswarm.runner.v1.QuestionSetAcknowledgement", "result"),
        ["opened", "refused"]
    );
    assert_eq!(
        fields_of("mintswarm.runner.v1.QuestionSetOpened"),
        ["reference", "assumptions", "blocks"]
    );
    assert_eq!(
        fields_of("mintswarm.runner.v1.QuestionSetRefused"),
        ["reason", "violations"]
    );
    assert_eq!(
        enum_values("mintswarm.runner.v1.QuestionSetRefusal"),
        [
            "QUESTION_SET_REFUSAL_UNSPECIFIED",
            "QUESTION_SET_REFUSAL_VIOLATIONS",
            "QUESTION_SET_REFUSAL_STALE_FENCE",
        ]
    );
    assert_eq!(
        fields_of("mintswarm.runner.v1.QuestionSetViolation"),
        ["question_id", "option_id", "rule", "message"]
    );

    // Each message round-trips.
    let request = question_set_request();
    let decoded = QuestionSetRequest::decode(request.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, request);
    let refused = QuestionSetAcknowledgement {
        request_id: request.request_id.clone(),
        result: Some(question_set_acknowledgement::Result::Refused(
            QuestionSetRefused {
                reason: QuestionSetRefusal::Violations.into(),
                violations: vec![QuestionSetViolation {
                    question_id: "q1".to_owned(),
                    option_id: String::new(),
                    rule: "missing_recommendation".to_owned(),
                    message: "q1: a recommended or assumption question needs a recommendation"
                        .to_owned(),
                }],
            },
        )),
    };
    let decoded =
        QuestionSetAcknowledgement::decode(refused.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, refused);
}

/// The name, number and type of each field of the message `full_name`, in
/// field order: a scalar's kind, an enum's or a message's full name, with
/// `repeated ` before a list.
fn field_shapes(full_name: &str) -> Vec<(String, u32, String)> {
    message(full_name.trim_start_matches("mintswarm.runner.v1."))
        .fields()
        .map(|field| {
            let kind = match field.kind() {
                prost_reflect::Kind::Message(kind) => kind.full_name().to_owned(),
                prost_reflect::Kind::Enum(kind) => kind.full_name().to_owned(),
                other => format!("{other:?}").to_ascii_lowercase(),
            };
            let kind = if field.is_list() {
                format!("repeated {kind}")
            } else {
                kind
            };
            (field.name().to_owned(), field.number(), kind)
        })
        .collect()
}

/// `shapes` as owned strings, for comparing with [`field_shapes`].
fn shapes(shapes: &[(&str, u32, &str)]) -> Vec<(String, u32, String)> {
    shapes
        .iter()
        .map(|(name, number, kind)| ((*name).to_owned(), *number, (*kind).to_owned()))
        .collect()
}

#[test]
fn memory_messages_carry_the_contract_fields() {
    assert_eq!(
        field_shapes("mintswarm.runner.v1.MemoryAssessed"),
        shapes(&[
            ("request_id", 1, "string"),
            ("store", 2, "mintswarm.runner.v1.MemoryStoreTarget"),
            ("change", 3, "mintswarm.runner.v1.MemoryChange"),
            ("provenance", 4, "mintswarm.runner.v1.MemoryProvenance"),
            ("mode", 5, "mintswarm.runner.v1.MemoryApprovalMode"),
            ("threshold", 6, "int32"),
            ("hard_triggers", 7, "repeated string"),
            ("outcome", 8, "mintswarm.runner.v1.MemoryAssessmentOutcome"),
            ("definitions_commit", 9, "string"),
            ("attempt_id", 10, "string"),
            ("usage", 11, "mintswarm.runner.v1.Usage"),
            ("document_sha256", 12, "string"),
        ])
    );
    assert_eq!(
        field_shapes("mintswarm.runner.v1.MemoryAssessmentRecorded"),
        shapes(&[
            ("request_id", 1, "string"),
            ("recorded", 2, "bool"),
            ("detail", 3, "string"),
            ("record_id", 4, "string"),
        ])
    );
    assert_eq!(
        field_shapes("mintswarm.runner.v1.Directive.ProposeMemoryRemoval"),
        shapes(&[
            ("store", 1, "mintswarm.runner.v1.MemoryStoreTarget"),
            ("path", 2, "string"),
            ("text_sha256", 3, "string"),
            ("record_id", 4, "string"),
        ])
    );
    assert_eq!(
        field_shapes("mintswarm.runner.v1.MemoryChange"),
        shapes(&[
            ("kind", 1, "mintswarm.runner.v1.MemoryChangeKind"),
            ("path", 2, "string"),
            ("text_sha256", 3, "string"),
        ])
    );
    assert_eq!(
        oneof_cases("mintswarm.runner.v1.MemoryProvenance", "source"),
        ["session", "job", "person"]
    );
    assert_eq!(
        field_shapes("mintswarm.runner.v1.MemoryProvenance"),
        shapes(&[
            ("session", 1, "mintswarm.runner.v1.MemoryProvenance.Session"),
            ("job", 2, "mintswarm.runner.v1.MemoryProvenance.Job"),
            ("person", 3, "mintswarm.runner.v1.MemoryProvenance.Person"),
        ])
    );
    assert!(fields_of("mintswarm.runner.v1.MemoryProvenance.Session").is_empty());
    assert_eq!(
        field_shapes("mintswarm.runner.v1.MemoryProvenance.Job"),
        shapes(&[
            ("job_id", 1, "string"),
            ("step", 2, "string"),
            ("pin", 3, "string"),
        ])
    );
    assert_eq!(
        field_shapes("mintswarm.runner.v1.MemoryProvenance.Person"),
        shapes(&[("login", 1, "string")])
    );
    let push = field_shapes("mintswarm.runner.v1.PushBinding");
    assert_eq!(
        push.last(),
        Some(&(
            "memory_change".to_owned(),
            5,
            "mintswarm.runner.v1.MemoryChange".to_owned()
        ))
    );
    let assessed = memory_assessed();
    let decoded = MemoryAssessed::decode(assessed.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, assessed);
}

#[test]
fn memory_enums_have_exactly_their_values() {
    assert_eq!(
        enum_values("mintswarm.runner.v1.MemoryChangeKind"),
        [
            "MEMORY_CHANGE_KIND_UNSPECIFIED",
            "MEMORY_CHANGE_KIND_ADD",
            "MEMORY_CHANGE_KIND_EDIT",
            "MEMORY_CHANGE_KIND_REMOVE"
        ]
    );
    assert_eq!(
        enum_values("mintswarm.runner.v1.MemoryApprovalMode"),
        [
            "MEMORY_APPROVAL_MODE_UNSPECIFIED",
            "MEMORY_APPROVAL_MODE_SHADOW",
            "MEMORY_APPROVAL_MODE_JUDGED"
        ]
    );
    assert_eq!(
        enum_values("mintswarm.runner.v1.MemoryAssessmentOutcome"),
        [
            "MEMORY_ASSESSMENT_OUTCOME_UNSPECIFIED",
            "MEMORY_ASSESSMENT_OUTCOME_PASS",
            "MEMORY_ASSESSMENT_OUTCOME_DROP"
        ]
    );
    assert_eq!(
        enum_values("mintswarm.runner.v1.BlobPurpose")
            .last()
            .map(String::as_str),
        Some("BLOB_PURPOSE_MEMORY_ASSESSMENT")
    );
}

#[test]
fn a_memory_store_push_binding_carries_its_memory_change() {
    let binding = PushBinding {
        branch: "mintswarm-memory-change/gates".to_owned(),
        commit: "e".repeat(40),
        expected_remote_head: None,
        changes_bundle_sha256: "12".repeat(32),
        memory_change: Some(memory_change()),
    };
    let decoded = PushBinding::decode(binding.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded, binding);
    let change = decoded.memory_change.expect("the change");
    assert_eq!(change.kind(), MemoryChangeKind::Add);
    assert_eq!(change.path, "stage/implement/gates.md");
    assert_eq!(change.text_sha256.len(), 64);
}
