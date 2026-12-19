//! Contract tests: the record types against their committed fixtures, the plane types through
//! serde_json, the code host's lack of a merge, and the ten steps.

use std::convert::Infallible;
use std::fmt::Debug;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use mintswarm_domain::ids::{
    AttemptId, DirectiveId, IssueNumber, JobId, LeaseEpoch, PrNumber, RepoKey, RevId, RunnerId, Seq,
};
use mintswarm_domain::plane::{
    Assignment, AttemptPhase, AttemptSuspended, Checkpoint, CheckpointFile, Credential,
    CredentialBinding, CredentialFence, CredentialRequest, CredentialTarget, Directive,
    DirectiveDisposition, DirectiveKind, DirectiveReceipt, Fence, HarnessInfo, Heartbeat,
    HeldAttempt, HelloAck, JobEvent, JobOutcome, Lease, MemoryStoreLocation, PlaneLink,
    ProbeSummary, Record, RecordKind, RunnerInfo, RunnerMode, RunnerState, StepStatus,
    SuspendReason, Work,
};
use mintswarm_domain::records::{
    AgentEntry, ApprovalInputs, ApprovalRef, BaseRef, Bound, ConfigRef, Decision, DecisionRecord,
    FactsInput, FactsRecord, FloorRecord, Json, KickoffRecord, LandingAgents,
    LandingDecisionRecord, LandingFloorLayer, LandingFloorRecord, LandingInputs,
    LandingJudgementLayer, LandingLayers, LandingSubject, LayerStatus, Mode, RoundRecord, Ruling,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_domain::work::{
    Cost, InputFile, Limit, OutcomeStatus, StageJob, StageOutcome, StageOutput, StepJob, StepKind,
    Usage,
};
use mintswarm_domain::{
    ArtefactKind, Question, QuestionKind, QuestionOption, QuestionShape, Recommendation, Reference,
    ReferenceKind,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

const TOOLS: [&str; 6] = [
    FloorRecord::TOOL,
    DecisionRecord::TOOL,
    RoundRecord::TOOL,
    FactsRecord::TOOL,
    LandingFloorRecord::TOOL,
    LandingDecisionRecord::TOOL,
];

/// The line re-serialised through `T`, as an order-preserving tree.
fn through<T: Serialize + DeserializeOwned>(line: &str, version: u32, want: u32) -> Json {
    assert_eq!(version, want, "record version");
    let record: T = serde_json::from_str(line).expect("the record deserialises strictly");
    let text = serde_json::to_string(&record).expect("the record serialises");
    serde_json::from_str(&text).expect("the re-serialisation is JSON")
}

fn field<'a>(tree: &'a Json, key: &str) -> &'a Json {
    match tree {
        Json::Object(entries) => entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .expect("the record has the field"),
        _ => panic!("the record is not an object"),
    }
}

/// The committed `tests/fixtures/records.jsonl`.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/records.jsonl")
}

#[test]
fn records_round_trip_the_committed_fixtures() {
    let path = fixtures();
    let text = std::fs::read_to_string(&path).expect("the fixtures are readable");
    let mut seen = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let tree: Json = serde_json::from_str(line).expect("the fixture is JSON");
        let Json::String(tool) = field(&tree, "tool").clone() else {
            panic!("line {}: tool is not a string", number + 1);
        };
        let Json::Int(version) = *field(&tree, "version") else {
            panic!("line {}: version is not an integer", number + 1);
        };
        let version = u32::try_from(version).expect("version fits");
        let again = match tool.as_str() {
            FloorRecord::TOOL => through::<FloorRecord>(line, version, FloorRecord::VERSION),
            DecisionRecord::TOOL => {
                through::<DecisionRecord>(line, version, DecisionRecord::VERSION)
            }
            RoundRecord::TOOL => through::<RoundRecord>(line, version, RoundRecord::VERSION),
            FactsRecord::TOOL => through::<FactsRecord>(line, version, FactsRecord::VERSION),
            LandingFloorRecord::TOOL => {
                through::<LandingFloorRecord>(line, version, LandingFloorRecord::VERSION)
            }
            LandingDecisionRecord::TOOL => {
                through::<LandingDecisionRecord>(line, version, LandingDecisionRecord::VERSION)
            }
            other => panic!("line {}: unknown tool {other}", number + 1),
        };
        assert_eq!(
            again,
            tree,
            "line {} of {}: {tool} does not round-trip key for key",
            number + 1,
            path.display()
        );
        seen.push(tool);
    }
    for tool in TOOLS {
        assert!(seen.iter().any(|t| t == tool), "no fixture for {tool}");
    }
}

/// The first decision record among the fixtures, as a tree.
fn decision_fixture() -> Json {
    let text = std::fs::read_to_string(fixtures()).expect("the fixtures are readable");
    text.lines()
        .map(|line| serde_json::from_str::<Json>(line).expect("the fixture is JSON"))
        .find(|tree| *field(tree, "tool") == Json::String(DecisionRecord::TOOL.to_owned()))
        .expect("a decision record fixture")
}

/// `tree` with `key` appended last.
fn with_key(tree: Json, key: &str, value: Json) -> Json {
    let Json::Object(mut entries) = tree else {
        panic!("the record is not an object");
    };
    entries.push((key.to_owned(), value));
    Json::Object(entries)
}

fn maintainer(extra: Option<(&str, Json)>) -> Json {
    let mut entries = vec![
        ("ruling".to_owned(), Json::String("approved".to_owned())),
        ("approver".to_owned(), Json::String("maintainer".to_owned())),
        (
            "time".to_owned(),
            Json::String("2026-11-28T10:00:00Z".to_owned()),
        ),
        ("agrees".to_owned(), Json::Bool(true)),
        (
            "record".to_owned(),
            Json::String("https://github.com/o/r/issues/1#issuecomment-2".to_owned()),
        ),
    ];
    if let Some((key, value)) = extra {
        entries.push((key.to_owned(), value));
    }
    Json::Object(entries)
}

#[test]
fn a_decision_record_with_the_maintainer_round_trips() {
    let tree = with_key(decision_fixture(), "maintainer", maintainer(None));
    let line = serde_json::to_string(&tree).expect("the tree serialises");
    let record: DecisionRecord = serde_json::from_str(&line).expect("the record deserialises");
    let maintainer = record.maintainer.as_ref().expect("the maintainer is read");
    assert_eq!(maintainer.ruling, Ruling::Approved);
    assert!(maintainer.agrees);
    let again = through::<DecisionRecord>(&line, record.version, DecisionRecord::VERSION);
    assert_eq!(again, tree);
}

#[test]
fn an_unknown_key_in_the_maintainer_is_rejected() {
    let extra = Some(("note", Json::String("x".to_owned())));
    let tree = with_key(decision_fixture(), "maintainer", maintainer(extra));
    let line = serde_json::to_string(&tree).expect("the tree serialises");
    assert!(serde_json::from_str::<DecisionRecord>(&line).is_err());
}

/// The keys of `tree`, in order.
fn keys(tree: &Json) -> Vec<&str> {
    match tree {
        Json::Object(entries) => entries.iter().map(|(k, _)| k.as_str()).collect(),
        _ => panic!("not an object"),
    }
}

fn agent(model: &str) -> AgentEntry {
    AgentEntry {
        harness: Some("claude".into()),
        model: Some(model.into()),
        effort: None,
        configured_model: Some("opus".into()),
        model_given: model != "opus",
        model_differs: model != "opus",
    }
}

#[test]
fn a_landing_decision_record_keeps_the_docstring_key_order() {
    let base = BaseRef {
        reference: "origin/master".into(),
        commit: rev('a'),
    };
    let record = LandingDecisionRecord {
        tool: LandingDecisionRecord::TOOL.into(),
        version: LandingDecisionRecord::VERSION,
        approval: "landing".into(),
        subject: LandingSubject {
            pr: PrNumber(7),
            issue: None,
            components: vec!["domain".into()],
            plan: Bound {
                path: "plan.md".into(),
                sha256: "0".repeat(64),
            },
            base,
            head: BaseRef {
                reference: "HEAD".into(),
                commit: rev('b'),
            },
            config: ConfigRef {
                path: ".mintswarm/config.yaml".into(),
                commit: rev('a'),
            },
        },
        mode: Mode::Judged,
        min_confidence: 95,
        layers: LandingLayers {
            floor: LandingFloorLayer {
                status: LayerStatus::Unusable,
                problems: vec!["the floor verdict is missing".into()],
                path: ".mintswarm/job/outputs/landing-floor.json".into(),
                sha256: None,
                verdict: None,
                rules: Vec::new(),
                not_evaluated: Vec::new(),
                evidence: Vec::new(),
            },
            judgement: LandingJudgementLayer {
                status: LayerStatus::NotRun,
                problems: Vec::new(),
                stage: "landing".into(),
                path: String::new(),
                sha256: None,
                confidence: None,
                band: None,
                hard_triggers: Vec::new(),
                doubts: Vec::new(),
                reasons: Vec::new(),
                safety_verdicts: Vec::new(),
            },
        },
        would_be: Decision::Human,
        effective: Decision::Human,
        reasons: vec!["floor: unusable".into()],
        acts: false,
        inputs: LandingInputs {
            facts: FactsInput {
                path: "facts.json".into(),
                sha256: None,
            },
            approval: ApprovalInputs {
                approver: Some("maintainer".into()),
                approved_at: None,
                approval_ref: Some(ApprovalRef::Int(12)),
                kickoff_records: vec![KickoffRecord {
                    kind: "decision".into(),
                    path: Some("decision.json".into()),
                    sha256: None,
                }],
            },
        },
        agents: LandingAgents {
            implement: agent("opus"),
            review: agent("opus"),
            landing: agent("sonnet"),
        },
    };
    let text = serde_json::to_string(&record).expect("the record serialises");
    let tree: Json = serde_json::from_str(&text).expect("the record is JSON");
    assert_eq!(
        *field(&tree, "tool"),
        Json::String("mintswarm-landing-decision".into())
    );
    assert_eq!(*field(&tree, "version"), Json::Int(5));
    assert_eq!(
        keys(&tree),
        [
            "tool",
            "version",
            "approval",
            "subject",
            "mode",
            "min_confidence",
            "layers",
            "would_be",
            "effective",
            "reasons",
            "acts",
            "inputs",
            "agents",
        ]
    );
    assert_eq!(
        keys(field(&tree, "subject")),
        [
            "pr",
            "issue",
            "components",
            "plan",
            "base",
            "head",
            "config"
        ]
    );
    assert_eq!(
        keys(field(field(&tree, "subject"), "config")),
        ["path", "commit"]
    );
    let layers = field(&tree, "layers");
    assert_eq!(keys(layers), ["floor", "judgement"]);
    assert_eq!(
        keys(field(layers, "floor")),
        [
            "status",
            "problems",
            "path",
            "sha256",
            "verdict",
            "rules",
            "not_evaluated",
            "evidence",
        ]
    );
    assert_eq!(
        keys(field(layers, "judgement")),
        [
            "status",
            "problems",
            "stage",
            "path",
            "sha256",
            "confidence",
            "band",
            "hard_triggers",
            "doubts",
            "reasons",
        ]
    );
    let inputs = field(&tree, "inputs");
    assert_eq!(keys(inputs), ["facts", "approval"]);
    assert_eq!(keys(field(inputs, "facts")), ["path", "sha256"]);
    let approval = field(inputs, "approval");
    assert_eq!(
        keys(approval),
        ["approver", "approved_at", "approval_ref", "kickoff_records"]
    );
    assert_eq!(*field(approval, "approval_ref"), Json::Int(12));
    let Json::Array(kickoff) = field(approval, "kickoff_records") else {
        panic!("kickoff_records is not a list");
    };
    assert_eq!(keys(&kickoff[0]), ["kind", "path", "sha256"]);
    let agents = field(&tree, "agents");
    assert_eq!(keys(agents), ["implement", "review", "landing"]);
    assert_eq!(
        keys(field(agents, "landing")),
        [
            "harness",
            "model",
            "effort",
            "configured_model",
            "model_given",
            "model_differs",
        ]
    );
    round_trip(record);
}

fn round_trip<T>(value: T)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug + Send + Sync + 'static,
{
    let text = serde_json::to_string(&value).expect("the value serialises");
    let back: T = serde_json::from_str(&text).expect("the value deserialises");
    assert_eq!(back, value, "{text}");
}

fn rev(c: char) -> RevId {
    RevId(c.to_string().repeat(40))
}

fn stage_job() -> StageJob {
    StageJob {
        job: JobId("job-164".into()),
        attempt: AttemptId("att-1".into()),
        issue: IssueNumber(164),
        components: vec!["domain".into()],
        stage: "implement".into(),
        harness: "claude".into(),
        model: "opus".into(),
        effort: Some("high".into()),
        base: rev('a'),
        instructions: rev('b'),
        artefact: ArtefactKind::Handoff,
        round: 2,
        inputs: vec![InputFile {
            path: "issue.md".into(),
            sha256: "0".repeat(64),
        }],
    }
}

fn step_job() -> StepJob {
    StepJob {
        job: JobId("job-164".into()),
        attempt: AttemptId("att-2".into()),
        step: StepKind::KeepRound,
        base: rev('a'),
        head: Some(rev('c')),
        inputs: vec![],
    }
}

#[test]
fn plane_types_round_trip() {
    round_trip(RunnerInfo {
        runner: RunnerId("r1".into()),
        version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![HarnessInfo {
            id: "claude".into(),
            version: "2.0".into(),
            models: vec!["opus".into(), "sonnet".into()],
        }],
        probes: vec![ProbeSummary {
            id: "git".into(),
            passed: true,
        }],
        account: Some("work".into()),
        workers: 4,
        repository: "mintswarm/mintswarm".into(),
        mode: RunnerMode::Observer,
        features: vec!["directive_receipts".into()],
        step_kinds: vec![StepKind::Gates, StepKind::KeepRound],
        protocol_minor: 2,
        held_attempts: vec![held_attempt(AttemptPhase::Started)],
    });
    for phase in [AttemptPhase::Assigned, AttemptPhase::Started] {
        round_trip(phase);
        round_trip(held_attempt(phase));
    }
    for mode in [RunnerMode::Worker, RunnerMode::Observer] {
        round_trip(mode);
        assert_eq!(RunnerMode::from_name(mode.as_str()), Some(mode));
    }
    for state in [
        RunnerState::Online,
        RunnerState::Draining,
        RunnerState::Paused,
    ] {
        round_trip(state);
        assert_eq!(RunnerState::from_name(state.as_str()), Some(state));
    }
    assert_eq!(RunnerState::default(), RunnerState::Online);
    round_trip(LeaseEpoch(u64::MAX));
    round_trip(DirectiveId("dir-1".into()));
    round_trip(HelloAck {
        runner: RunnerId("r1".into()),
        acked: Seq(7),
        memory_store: None,
    });
    round_trip(HelloAck {
        runner: RunnerId("r1".into()),
        acked: Seq(7),
        memory_store: Some(memory_store()),
    });
    round_trip(memory_store());
    let lease = Lease {
        epoch: LeaseEpoch(3),
        expires_at: "2026-11-23T12:00:00Z".into(),
    };
    round_trip(checkpoint().files[0].clone());
    round_trip(checkpoint());
    round_trip(Assignment {
        work: Work::Stage(stage_job()),
        lease: lease.clone(),
        checkpoint: Some(checkpoint()),
    });
    round_trip(lease.clone());
    round_trip(Assignment {
        work: Work::Step(step_job()),
        lease,
        checkpoint: None,
    });
    round_trip(Heartbeat {
        runner: RunnerId("r1".into()),
        state: RunnerState::Draining,
        workers_free: 1,
        workers_total: 4,
        load: 0.5,
        throttled_until: None,
        held: vec![held_attempt(AttemptPhase::Started)],
        suspended_kept: vec![JobId("job-7".into())],
        budget: vec![Limit {
            name: "five_hour".into(),
            used_percent: 42.5,
            resets_at: Some("2026-11-23T15:00:00Z".into()),
            observed_at: Some("2026-11-23T12:00:00Z".into()),
        }],
    });
    for reason in [SuspendReason::NeedsInput, SuspendReason::Drain] {
        round_trip(reason);
        round_trip(AttemptSuspended {
            job: JobId("job-7".into()),
            seq: Seq(9),
            attempt: AttemptId("att-2".into()),
            lease_epoch: LeaseEpoch(4),
            reason,
            checkpoint: checkpoint(),
        });
    }
    let attempt = AttemptId("att-1".into());
    for kind in [
        DirectiveKind::Cancel {
            attempt: attempt.clone(),
            lease_epoch: LeaseEpoch(3),
        },
        DirectiveKind::Interrupt {
            attempt: attempt.clone(),
            lease_epoch: LeaseEpoch(3),
            message: Some("stop".into()),
        },
        DirectiveKind::Deliver {
            attempt: attempt.clone(),
            lease_epoch: LeaseEpoch(3),
            message: "a steer".into(),
        },
        DirectiveKind::Drain,
        DirectiveKind::UpgradeRequired,
    ] {
        round_trip(Directive {
            id: DirectiveId("dir-1".into()),
            kind,
        });
    }
    let fence = Fence {
        attempt: attempt.clone(),
        lease_epoch: LeaseEpoch(3),
    };
    round_trip(fence.clone());
    for disposition in DISPOSITIONS {
        for fence in [Some(fence.clone()), None] {
            round_trip(DirectiveReceipt {
                seq: Seq(12),
                directive: DirectiveId("dir-1".into()),
                fence,
                disposition,
            });
        }
    }
    let usage = Usage {
        cost: Some(Cost {
            amount: 1.25,
            currency: "USD".into(),
            basis: "reported".into(),
        }),
        limits: vec![Limit {
            name: "five_hour".into(),
            used_percent: 12.5,
            resets_at: Some("2026-11-23T15:00:00Z".into()),
            observed_at: None,
        }],
        source: "harness".into(),
        observed_at: "2026-11-23T12:00:00Z".into(),
    };
    // Token counts travel as facts, never in `Usage`.
    let usage_json = serde_json::to_value(&usage).expect("usage serialises");
    assert!(usage_json.get("tokens").is_none(), "{usage_json}");
    round_trip(JobEvent {
        job: JobId("job-164".into()),
        seq: Seq(8),
        attempt: attempt.clone(),
        lease_epoch: LeaseEpoch(3),
        outcome: Some(JobOutcome::Stage(StageOutcome {
            status: OutcomeStatus::Complete,
            artefact: ArtefactKind::Handoff,
            round: 2,
            outputs: vec![StageOutput {
                kind: ArtefactKind::Handoff,
                path: ".mintswarm/job/outputs/handoff.md".into(),
                sha256: "ab".repeat(32),
            }],
            questions: vec![],
            reason: String::new(),
            commit: Some("feat(domain): types".into()),
            pr_title: Some("feat(domain): types".into()),
        })),
        usage: Some(usage),
        warnings: vec!["inputs changed".into()],
    });
    round_trip(JobEvent {
        job: JobId("job-164".into()),
        seq: Seq(9),
        attempt: attempt.clone(),
        lease_epoch: LeaseEpoch(3),
        outcome: Some(JobOutcome::Step {
            step: StepKind::Gates,
            status: StepStatus::Failed,
            reason: "whitespace".into(),
        }),
        usage: None,
        warnings: vec![],
    });
    round_trip(Record {
        job: JobId("job-164".into()),
        seq: Seq(10),
        attempt: attempt.clone(),
        lease_epoch: LeaseEpoch(3),
        kind: RecordKind::LandingFloor,
        version: 1,
        sha256: "1".repeat(64),
        bytes: b"{}\n".to_vec(),
        bound: vec![Bound {
            path: "plan.md".into(),
            sha256: "2".repeat(64),
        }],
    });
    round_trip(JobId("job-164".into()));
    round_trip(rev('d'));
    for request in credential_requests() {
        round_trip(request);
    }
    round_trip(CredentialTarget::MemoryStore);
    round_trip(CredentialTarget::Repo(repo_key()));
    round_trip(credential_fence());
    round_trip(Credential {
        token: "secret".into(),
        expires_at: "2026-11-23T13:00:00Z".into(),
        permissions: vec!["contents:write".into()],
    });
    round_trip(Seq(11));
}

const DISPOSITIONS: [DirectiveDisposition; 5] = [
    DirectiveDisposition::AppliedInSession,
    DirectiveDisposition::AppliedAtBoundary,
    DirectiveDisposition::Cancelled,
    DirectiveDisposition::NotApplicable,
    DirectiveDisposition::Unsupported,
];

fn checkpoint() -> Checkpoint {
    Checkpoint {
        attempt: AttemptId("att-1".into()),
        wip_ref: "refs/mintswarm/wip/job-7/att-1".into(),
        wip_commit: rev('c'),
        files: vec![CheckpointFile {
            path: "continuation.md".into(),
            sha256: "ab".repeat(32),
            size: 512,
        }],
    }
}

#[test]
fn an_assignment_without_a_checkpoint_reads_as_none() {
    let fresh = Assignment {
        work: Work::Step(step_job()),
        lease: Lease {
            epoch: LeaseEpoch(1),
            expires_at: "2026-11-23T12:00:00Z".into(),
        },
        checkpoint: None,
    };
    let mut value = serde_json::to_value(&fresh).expect("the assignment serialises");
    value
        .as_object_mut()
        .expect("an object")
        .remove("checkpoint");
    let back: Assignment = serde_json::from_value(value).expect("the assignment deserialises");
    assert_eq!(back, fresh);
}

#[test]
fn a_heartbeat_without_the_new_lists_reads_them_as_empty() {
    let text =
        r#"{"runner":"r1","workers_free":1,"workers_total":2,"load":0.0,"throttled_until":null}"#;
    let heartbeat: Heartbeat = serde_json::from_str(text).expect("the heartbeat deserialises");
    assert!(heartbeat.held.is_empty());
    assert!(heartbeat.suspended_kept.is_empty());
    assert!(heartbeat.budget.is_empty());
    assert_eq!(heartbeat.state, RunnerState::Online);
}

#[test]
fn a_harness_without_models_reads_them_as_empty() {
    let harness: HarnessInfo = serde_json::from_str(r#"{"id": "claude", "version": "2.0"}"#)
        .expect("older HarnessInfo JSON reads");
    assert!(harness.models.is_empty());
}

fn held_attempt(phase: AttemptPhase) -> HeldAttempt {
    HeldAttempt {
        attempt: AttemptId("att-1".into()),
        lease_epoch: LeaseEpoch(3),
        phase,
    }
}

fn repo_key() -> RepoKey {
    RepoKey::new("app").expect("a repo key")
}

fn memory_store() -> MemoryStoreLocation {
    MemoryStoreLocation {
        remote: "https://github.com/acme/memory.git".into(),
        branch: BranchName("memory".into()),
    }
}

fn credential_fence() -> CredentialFence {
    CredentialFence {
        job: JobId("job-164".into()),
        fence: Fence {
            attempt: AttemptId("att-1".into()),
            lease_epoch: LeaseEpoch(3),
        },
    }
}

/// Every intention on a repository with a fence, pushes to an existing branch and to a new one,
/// and every intention on the memory store without a fence.
fn credential_requests() -> Vec<CredentialRequest> {
    let push = |expected_remote_head| CredentialBinding::Push {
        branch: "mintswarm/164-types".into(),
        commit: rev('e'),
        expected_remote_head,
        changes_bundle_sha256: "3".repeat(64),
    };
    let open_pull_request = CredentialBinding::OpenPullRequest {
        head_branch: "mintswarm/164-types".into(),
        base_branch: "master".into(),
        head_commit: rev('e'),
    };
    let bindings = [
        CredentialBinding::Fetch,
        push(Some(rev('f'))),
        push(None),
        open_pull_request,
    ];
    let fenced = bindings.clone().map(|binding| CredentialRequest {
        target: CredentialTarget::Repo(repo_key()),
        fence: Some(credential_fence()),
        binding,
    });
    let unfenced = bindings.map(|binding| CredentialRequest {
        target: CredentialTarget::MemoryStore,
        fence: None,
        binding,
    });
    fenced.into_iter().chain(unfenced).collect()
}

#[test]
fn credential_shapes_serialise_by_target_and_intention() {
    assert_eq!(
        serde_json::to_value(CredentialTarget::Repo(repo_key())).expect("serialises"),
        serde_json::json!({"repo": "app"})
    );
    assert_eq!(
        serde_json::to_value(CredentialTarget::MemoryStore).expect("serialises"),
        serde_json::json!("memory_store")
    );
    assert_eq!(
        serde_json::to_value(CredentialBinding::Fetch).expect("serialises"),
        serde_json::json!({"intention": "fetch"})
    );
    let open = serde_json::to_value(CredentialBinding::OpenPullRequest {
        head_branch: "h".into(),
        base_branch: "b".into(),
        head_commit: rev('e'),
    })
    .expect("serialises");
    assert_eq!(open["intention"], "open_pull_request");
}

#[test]
fn directive_dispositions_serialise_by_name() {
    let names: Vec<String> = DISPOSITIONS
        .iter()
        .map(|d| serde_json::to_string(d).expect("serialises"))
        .collect();
    assert_eq!(
        names,
        [
            "\"applied_in_session\"",
            "\"applied_at_boundary\"",
            "\"cancelled\"",
            "\"not_applicable\"",
            "\"unsupported\"",
        ]
    );
}

#[test]
fn runner_info_defaults_new_fields() {
    let info: RunnerInfo = serde_json::from_str(
        r#"{"runner": "r1", "version": "0.1.0", "host": "host", "harnesses": [], "probes": [],
            "account": null, "workers": 1, "repository": "mintswarm/mintswarm"}"#,
    )
    .expect("older RunnerInfo JSON reads");
    assert_eq!(info.mode, RunnerMode::Worker);
    assert!(info.features.is_empty());
    assert!(info.step_kinds.is_empty());
    assert_eq!(info.protocol_minor, 0);
    assert!(info.held_attempts.is_empty());
}

#[test]
fn missing_fence_is_rejected() {
    let event = r#"{"job": "job-164", "seq": 1, "attempt": "att-1", "outcome": null,
        "usage": null, "warnings": []}"#;
    assert!(serde_json::from_str::<JobEvent>(event).is_err());
    let record = r#"{"job": "job-164", "seq": 2, "attempt": "att-1", "kind": "floor",
        "version": 1, "sha256": "", "bytes": [], "bound": []}"#;
    assert!(serde_json::from_str::<Record>(record).is_err());
    // The same JSON with the epoch reads, so the failures above are the missing fence.
    let event = event.replacen('{', r#"{"lease_epoch": 1, "#, 1);
    assert!(serde_json::from_str::<JobEvent>(&event).is_ok());
    let record = record.replacen('{', r#"{"lease_epoch": 1, "#, 1);
    assert!(serde_json::from_str::<Record>(&record).is_ok());
}

/// A `PlaneLink` that implements only the required methods, so the defaults are what is tested.
struct Stub;

impl PlaneLink for Stub {
    type Error = Infallible;

    async fn hello(&self, info: RunnerInfo) -> Result<HelloAck, Infallible> {
        Ok(HelloAck {
            runner: info.runner,
            acked: Seq(0),
            memory_store: Some(memory_store()),
        })
    }

    async fn claim(&self, _slots: u32) -> Result<Vec<Assignment>, Infallible> {
        Ok(vec![])
    }

    async fn heartbeat(&self, _hb: Heartbeat) -> Result<Vec<Directive>, Infallible> {
        Ok(vec![])
    }

    async fn report(&self, _ev: JobEvent) -> Result<(), Infallible> {
        Ok(())
    }

    async fn suspend(&self, _ev: AttemptSuspended) -> Result<(), Infallible> {
        Ok(())
    }

    async fn put_record(&self, _rec: Record) -> Result<(), Infallible> {
        Ok(())
    }

    async fn credential(&self, _req: CredentialRequest) -> Result<Credential, Infallible> {
        Ok(Credential {
            token: "secret".into(),
            expires_at: "2026-11-23T13:00:00Z".into(),
            permissions: vec![],
        })
    }

    async fn acked(&self) -> Result<Seq, Infallible> {
        Ok(Seq(0))
    }
}

fn poll_once<F: Future>(future: F) -> Poll<F::Output> {
    let mut cx = Context::from_waker(Waker::noop());
    pin!(future).poll(&mut cx)
}

#[test]
fn plane_link_defaults() {
    let stub = Stub;
    let receipt = DirectiveReceipt {
        seq: Seq(1),
        directive: DirectiveId("dir-1".into()),
        fence: None,
        disposition: DirectiveDisposition::Unsupported,
    };
    assert!(matches!(
        poll_once(stub.receipt(receipt)),
        Poll::Ready(Ok(()))
    ));
    let notify = stub.directive_notify();
    assert!(poll_once(notify.notified()).is_pending());
}

#[test]
fn json_keeps_integers_above_i64() {
    let tree: Json = serde_json::from_str("[1, -1, 18446744073709551615]").expect("JSON");
    assert_eq!(
        tree,
        Json::Array(vec![Json::Int(1), Json::Int(-1), Json::UInt(u64::MAX)])
    );
    let text = serde_json::to_string(&tree).expect("serialises");
    assert_eq!(text, "[1,-1,18446744073709551615]");
}

#[test]
fn credential_debug_hides_the_token() {
    let cred = Credential {
        token: "ghs_secret".into(),
        expires_at: "2026-11-23T13:00:00Z".into(),
        permissions: vec!["contents:write".into()],
    };
    let shown = format!("{cred:?}");
    assert!(!shown.contains("ghs_secret"));
    assert!(shown.contains("contents:write"));
}

#[test]
fn code_host_declares_no_merge() {
    let source = include_str!("../src/tracker.rs");
    let start = source
        .find("pub trait CodeHost")
        .expect("tracker.rs declares CodeHost");
    let rest = &source[start..];
    let end = rest.find("\n}").expect("the CodeHost block ends");
    let block = &rest[..end];
    // Only lines that start with `fn ` declare a method; doc comments and bodies do not count.
    let names: Vec<&str> = block
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("fn "))
        .map(|s| s.split(['(', '<']).next().unwrap_or_default().trim())
        .collect();
    assert_eq!(
        names,
        ["open_pr", "mark_ready", "request_review", "read_pr"]
    );
    assert!(names.iter().all(|n| !n.contains("merge")), "{names:?}");
}

fn index(step: StepKind) -> usize {
    match step {
        StepKind::Prepare => 0,
        StepKind::Commit => 1,
        StepKind::Gates => 2,
        StepKind::Push => 3,
        StepKind::Bundle => 4,
        StepKind::KeepRound => 5,
        StepKind::DependencyInputs => 6,
        StepKind::LandingFacts => 7,
        StepKind::TrackerEffects => 8,
        StepKind::FileChildren => 9,
    }
}

#[test]
fn step_job_has_the_ten_steps() {
    let names: Vec<String> = StepKind::ALL
        .iter()
        .map(|s| serde_json::to_string(s).unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "\"prepare\"",
            "\"commit\"",
            "\"gates\"",
            "\"push\"",
            "\"bundle\"",
            "\"keep_round\"",
            "\"dependency_inputs\"",
            "\"landing_facts\"",
            "\"tracker_effects\"",
            "\"file_children\"",
        ]
    );
    for (i, step) in StepKind::ALL.iter().enumerate() {
        assert_eq!(index(*step), i);
    }
}

fn option(id: &str, trade_off: Option<&str>) -> QuestionOption {
    QuestionOption {
        id: id.into(),
        label: format!("option {id}"),
        consequence: format!("choosing {id}"),
        trade_off: trade_off.map(Into::into),
    }
}

fn reference(kind: ReferenceKind, target: &str, lines: Option<&str>) -> Reference {
    Reference {
        kind,
        target: target.into(),
        lines: lines.map(Into::into),
    }
}

#[test]
fn stage_outcome_questions_round_trip() {
    let outcome = StageOutcome {
        status: OutcomeStatus::NeedsInput,
        artefact: ArtefactKind::Analysis,
        round: 1,
        outputs: vec![StageOutput {
            kind: ArtefactKind::Analysis,
            path: ".mintswarm/job/outputs/analysis.md".into(),
            sha256: "cd".repeat(32),
        }],
        questions: vec![
            Question {
                id: "q1".into(),
                kind: QuestionKind::MustDecide,
                question: "What should the parser be called?".into(),
                why: "It names the module.".into(),
                shape: QuestionShape::Open,
                options: vec![],
                recommendation: None,
                references: vec![],
            },
            Question {
                id: "q2".into(),
                kind: QuestionKind::Recommended,
                question: "Which formats are read?".into(),
                why: "Sets the parser's scope.".into(),
                shape: QuestionShape::Several,
                options: vec![
                    option("a", Some("slower")),
                    option("b", None),
                    option("c", None),
                ],
                recommendation: Some(Recommendation {
                    choice: vec!["a".into(), "b".into()],
                    answer: None,
                    reason: "Both are in use.".into(),
                }),
                references: vec![],
            },
            Question {
                id: "q3".into(),
                kind: QuestionKind::Assumption,
                question: "Which component owns the parser?".into(),
                why: "Decides the reviewers.".into(),
                shape: QuestionShape::One,
                options: vec![option("a", None), option("b", None)],
                recommendation: Some(Recommendation {
                    choice: vec!["a".into()],
                    answer: None,
                    reason: "The types live there.".into(),
                }),
                references: vec![
                    reference(
                        ReferenceKind::File,
                        "crates/domain/src/work.rs",
                        Some("80-104"),
                    ),
                    reference(ReferenceKind::Artefact, "analysis", None),
                    reference(ReferenceKind::Ticket, "#347", None),
                    reference(ReferenceKind::Design, "#339 §4.1", None),
                    reference(ReferenceKind::Answer, "s7/q1", None),
                    reference(ReferenceKind::Url, "https://example.com/spec", None),
                ],
            },
        ],
        reason: String::new(),
        commit: None,
        pr_title: None,
    };
    outcome.check().expect("the outcome passes its checks");
    round_trip(outcome);

    let full = Question {
        id: "q1".into(),
        kind: QuestionKind::MustDecide,
        question: "Proceed?".into(),
        why: "Blocks the plan.".into(),
        shape: QuestionShape::YesNo,
        options: vec![],
        recommendation: Some(Recommendation {
            choice: vec![],
            answer: None,
            reason: "No preference.".into(),
        }),
        references: vec![],
    };
    let nulls = r#"{"id": "q1", "kind": "must_decide", "question": "Proceed?",
        "why": "Blocks the plan.", "shape": "yes_no", "options": null, "references": null,
        "recommendation": {"choice": null, "answer": null, "reason": "No preference."}}"#;
    let absent = r#"{"id": "q1", "kind": "must_decide", "question": "Proceed?",
        "why": "Blocks the plan.", "shape": "yes_no",
        "recommendation": {"reason": "No preference."}}"#;
    for text in [nulls, absent] {
        let question: Question = serde_json::from_str(text).expect("the question deserialises");
        assert_eq!(question, full, "{text}");
    }
}

/// `runners.budget` holds limits as JSON, and one stored without the measurement time still reads.
#[test]
fn a_stored_limit_without_its_measurement_time_reads_as_none() {
    let stored = r#"{"name": "five_hour", "used_percent": 42.5, "resets_at": null}"#;
    let limit: Limit = serde_json::from_str(stored).expect("the limit reads");
    assert_eq!(
        limit,
        Limit {
            name: "five_hour".into(),
            used_percent: 42.5,
            resets_at: None,
            observed_at: None,
        }
    );
}

/// A harness's name is the one serde gives it.
#[test]
fn a_harness_name_is_its_serde_name() {
    use mintswarm_domain::facts::catalogue::Harness;
    for &harness in Harness::ALL {
        let serde = serde_json::to_value(harness).unwrap();
        assert_eq!(serde.as_str(), Some(harness.name()), "{harness:?}");
    }
}
