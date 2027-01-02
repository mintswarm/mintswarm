#![cfg(test)]
//! The acceptance tests of the pipeline table (§6) and its planner: the table's rows against the
//! frozen base table, and what the planner plans for them.

use mintswarm_domain::ids::{IssueNumber, JobId, LeaseEpoch, WorkItemId};
use mintswarm_domain::projection::VALUES;
use mintswarm_domain::queue::{ATTEMPT_CAP, Retries};
use mintswarm_domain::records::{Mode, ReviewCaps, ReviewClear};
use mintswarm_domain::review::Severity;
use mintswarm_proto::job::counters::{
    CounterWrite, Facts, GATE_ROUND_CAP, JobCounterWrite, JobCounters, ReleaseWrite, WorkItem,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::{
    BlockedFate, ChildDependency, EscalationPayload, FiledChild, PlanEnd, PlanInput, Planned,
    PlannedEdge, PlannedJob, ResumeTarget, enter, executor_of, exhausted, job_executor, plan,
};
use mintswarm_proto::job::queue::{Job, JobScope};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::table::{
    ActionClass, Guard, Lifecycle, PlanError, Row, Target, rows_for, table,
};
use mintswarm_proto::job::v1;
use mintswarm_proto::job::v1::{
    BlockReason, EscalationCause, Executor, InteractionKind, JobKind, JobState, JobStatus,
    WorkItemKind,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::SystemTime;

/// Four different review caps, the artefact caps both below and above the code cap.
const REVIEW_CAPS: ReviewCaps = ReviewCaps {
    plan: 2,
    design: 4,
    decomposition: 5,
    code: 3,
};

/// The clear threshold the cases run under, the setting's default.
const CLEAR: ReviewClear = ReviewClear::Major;

/// The base table, dumped from the transition table before it was re-keyed.
const BASE_ROWS: &str = include_str!("fixtures/job-table/base-rows.tsv");

/// The key mapping: each base state's job or interaction kind and `running` flag.
const KEY_OF: &[(&str, &str, bool)] = &[
    ("JOB_STATE_PREPARING", "JOB_KIND_PREPARE", true),
    ("JOB_STATE_ANALYSING", "JOB_KIND_ANALYSE", true),
    ("JOB_STATE_RECLASSIFYING", "JOB_KIND_RECLASSIFY", true),
    ("JOB_STATE_DESIGNING", "JOB_KIND_DESIGN", true),
    ("JOB_STATE_DECOMPOSING", "JOB_KIND_DECOMPOSE", true),
    ("JOB_STATE_FILING_CHILDREN", "JOB_KIND_FILE_CHILDREN", true),
    ("JOB_STATE_PLANNING", "JOB_KIND_PLAN", true),
    ("JOB_STATE_PLAN_FLOOR", "JOB_KIND_PLAN_FLOOR", true),
    ("JOB_STATE_ASSESSING", "JOB_KIND_ASSESS", true),
    ("JOB_STATE_DECIDING", "JOB_KIND_DECIDE_PLAN", true),
    ("JOB_STATE_IMPLEMENTING", "JOB_KIND_IMPLEMENT", true),
    ("JOB_STATE_COMMITTING", "JOB_KIND_COMMIT", true),
    ("JOB_STATE_GATING", "JOB_KIND_GATES", true),
    (
        "JOB_STATE_SUMMARISING_GATES",
        "JOB_KIND_SUMMARISE_GATES",
        true,
    ),
    ("JOB_STATE_PUSHING", "JOB_KIND_PUSH", true),
    ("JOB_STATE_REVIEWING", "JOB_KIND_REVIEW", true),
    ("JOB_STATE_ADDRESSING", "JOB_KIND_ADDRESS", true),
    ("JOB_STATE_LANDING_FLOOR", "JOB_KIND_LANDING_FLOOR", true),
    ("JOB_STATE_LANDING_JUDGING", "JOB_KIND_LANDING_JUDGE", true),
    (
        "JOB_STATE_LANDING_DECIDING",
        "JOB_KIND_DECIDE_LANDING",
        true,
    ),
    ("JOB_STATE_RELEASING", "JOB_KIND_RELEASE", true),
    ("JOB_STATE_QUEUED", "JOB_KIND_PREPARE", false),
    ("JOB_STATE_AWAITING_CHILDREN", "JOB_KIND_RELEASE", false),
    ("JOB_STATE_MERGING", "JOB_KIND_AWAIT_MERGED", false),
    ("JOB_STATE_AWAITING_INPUT", "INTERACTION_KIND_ANSWER", false),
    (
        "JOB_STATE_AWAITING_DESIGN_APPROVAL",
        "INTERACTION_KIND_APPROVE_DESIGN",
        false,
    ),
    (
        "JOB_STATE_AWAITING_DECOMPOSITION_APPROVAL",
        "INTERACTION_KIND_APPROVE_DECOMPOSITION",
        false,
    ),
    (
        "JOB_STATE_AWAITING_PLAN_APPROVAL",
        "INTERACTION_KIND_APPROVE_PLAN",
        false,
    ),
    ("JOB_STATE_READY", "INTERACTION_KIND_REVIEW_PR", false),
    (
        "JOB_STATE_AWAITING_EXTERNAL_STEPS",
        "INTERACTION_KIND_EXTERNAL_STEPS",
        false,
    ),
    ("JOB_STATE_ESCALATED", "INTERACTION_KIND_ESCALATION", false),
];

fn key_of(state: &str) -> Option<(&'static str, bool)> {
    KEY_OF
        .iter()
        .find(|(base, _, _)| *base == state)
        .map(|(_, kind, running)| (*kind, *running))
}

/// What a row is planned with: the work item, the finished job's counters, the escalation being
/// answered, the facts and the blocked job that remains.
struct Case {
    item: WorkItem,
    job: JobCounters,
    escalation: Option<EscalationPayload>,
    facts: Facts,
    blocked: Option<Kind>,
}

impl Case {
    fn input<'a>(&'a self, row: &Row, children: &'a [FiledChild]) -> PlanInput<'a> {
        PlanInput {
            kind: row.from,
            running: row.running,
            event: row.event,
            item: self.item,
            job: self.job,
            retries: Retries::default(),
            escalation: self.escalation,
            blocked: self.blocked,
            admitted: true,
            facts: &self.facts,
            children,
        }
    }
}

fn analyse() -> Kind {
    Kind::Job(JobKind::Analyse)
}

fn escalation_kind() -> Kind {
    Kind::Interaction(InteractionKind::Escalation)
}

/// The escalation read back from the subject and the payload `job` is planned with.
fn planned_escalation(job: &PlannedJob) -> Option<EscalationPayload> {
    EscalationPayload::from_parts(job.subject.as_ref()?, &job.payload)
}

/// A case under which `row.guard` holds, with the blocked job remaining.
fn setup(row: &Row) -> Case {
    let mut item = WorkItem::new(WorkItemKind::Implementation);
    let mut job = JobCounters::default();
    let mut facts = Facts::new(REVIEW_CAPS, CLEAR, Mode::Shadow, Mode::Shadow);
    let mut escalation = None;
    let blocked = Some(analyse());
    if row.from == Kind::Interaction(InteractionKind::Answer) {
        item.counters.resume = Some(JobKind::Analyse);
    }
    if row.from == escalation_kind() {
        escalation = Some(EscalationPayload {
            cause: EscalationCause::AttemptsExhausted,
            resume: analyse(),
        });
    }
    let review_cap = Some(EscalationPayload {
        cause: EscalationCause::ReviewCap,
        resume: Kind::Job(JobKind::Address),
    });
    let c = &mut item.counters;
    match row.guard {
        Guard::Always
        | Guard::AnalysisNoSplit
        | Guard::Replannable
        | Guard::DecisionHuman
        | Guard::AttemptsLeft
        | Guard::JobNotCancelled
        | Guard::NotYetPushed
        | Guard::GateRoundsLeft
        | Guard::NoBlockingFindings
        | Guard::MergedHeadDiffers
        | Guard::NoExternalSteps
        | Guard::EscalatedOtherwise
        | Guard::PlanFloorRuns
        | Guard::PlanAssessed
        | Guard::LandingFloorRuns
        | Guard::LandingAssessed => {}
        Guard::Dispatchable => facts.dispatchable = true,
        Guard::AnalysisSplit => facts.split_proposed = true,
        Guard::KindDesign => item.kind = WorkItemKind::Design,
        Guard::KindPlan => item.kind = WorkItemKind::Plan,
        Guard::ArtefactApproved => facts.approval_matches = true,
        Guard::PlanApproved => {
            facts.approval_matches = true;
            facts.base_current = true;
        }
        Guard::DecisionAuto => facts.decision_auto = true,
        Guard::TrustedAnswer => facts.trusted_answer = true,
        Guard::AttemptsExhausted => job.attempts = ATTEMPT_CAP - 1,
        Guard::JobCancelled => facts.item_cancelled = true,
        Guard::AgentRoundPush => facts.pushed_before = true,
        Guard::HumanRoundPush => {
            facts.pushed_before = true;
            c.human_round = true;
        }
        Guard::GateRoundsLeftSummarised => facts.gates_summary_agent = true,
        Guard::GateRoundsExhausted => job.gate_rounds = GATE_ROUND_CAP - 1,
        Guard::ReviewRoundsLeft => {
            facts.heaviest_open_finding = Some(Severity::Major);
            c.review_round = 1;
        }
        Guard::ReviewCapReached => {
            facts.heaviest_open_finding = Some(Severity::Major);
            c.review_round = REVIEW_CAPS.code;
        }
        Guard::NoBlockingFindingsLandingHuman | Guard::LandingModeHuman => {
            facts.landing_mode = Mode::Human;
        }
        Guard::MergeReady => facts.merge_ready = true,
        Guard::MergedHeadMatches => facts.merged_head_matches = true,
        Guard::ExternalSteps => facts.external_steps = true,
        Guard::EscalatedByReviewCap | Guard::ReviewCapAcceptedFloor => escalation = review_cap,
        Guard::ReviewCapAcceptedHuman => {
            escalation = review_cap;
            facts.landing_mode = Mode::Human;
        }
        Guard::PlanModeHuman => facts.plan_mode = Mode::Human,
        Guard::PlanFloorOnly => facts.plan_mode = Mode::DangerouslyAuto,
        Guard::LandingFloorOnly => facts.landing_mode = Mode::DangerouslyAuto,
    }
    Case {
        item,
        job,
        escalation,
        facts,
        blocked,
    }
}

/// Plans `row` under its [`setup`], which must match it.
fn plan_row(row: &Row) -> Planned {
    plan_case(row, &setup(row))
}

fn plan_case(row: &Row, case: &Case) -> Planned {
    let planned = plan(&case.input(row, &[])).unwrap_or_else(|e| panic!("{e} for {row:?}"));
    let index = table().iter().position(|r| r == row).unwrap();
    assert_eq!(planned.row, Some(index), "{row:?}");
    planned
}

fn the_row(from: Kind, running: bool, event: v1::Event, guard: Guard) -> &'static Row {
    rows_for(from, running, event)
        .expect("a key of the table")
        .into_iter()
        .map(|(_, row)| row)
        .find(|row| row.guard == guard)
        .expect("a row of the table")
}

fn edge(blocked: PlanEnd, blocker: PlanEnd, reason: BlockReason) -> PlannedEdge {
    PlannedEdge {
        blocked,
        blocker,
        reason,
    }
}

/// The edges whose blocker is `blocker`, as a set.
fn blocked_by(planned: &Planned, blocker: &PlanEnd) -> BTreeSet<String> {
    planned
        .edges
        .iter()
        .filter(|e| e.blocker == *blocker)
        .map(|e| format!("{:?}<-{:?}", e.blocked, e.reason))
        .collect()
}

fn set(edges: &[(PlanEnd, BlockReason)]) -> BTreeSet<String> {
    edges
        .iter()
        .map(|(blocked, reason)| format!("{blocked:?}<-{reason:?}"))
        .collect()
}

fn effect_actions(planned: &Planned) -> Vec<String> {
    planned
        .effects
        .iter()
        .map(|e| e.payload["action"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn every_base_row_has_a_counterpart() {
    let pairs: HashSet<_> = KEY_OF.iter().map(|(_, k, r)| (*k, *r)).collect();
    assert_eq!(pairs.len(), KEY_OF.len(), "two base states share a key");
    let mut lines = BASE_ROWS.lines();
    assert_eq!(
        lines.next(),
        Some("base_state\tkind\trunning\tevent\tguard\tbase_target\tnew_target\tactions")
    );
    let mut matched = BTreeSet::new();
    let mut states: BTreeMap<&str, BTreeSet<(&str, bool)>> = BTreeMap::new();
    let mut count = 0;
    for line in lines {
        count += 1;
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 8, "{line}");
        let [
            base,
            kind,
            running,
            event,
            guard,
            base_target,
            new_target,
            actions,
        ] = cols[..].try_into().unwrap();
        let running = running == "true";
        assert!(
            JobState::from_str_name(base).is_some_and(|s| s != JobState::Unspecified),
            "{line}"
        );
        assert!(
            v1::Event::from_str_name(event).is_some_and(|e| e != v1::Event::Unspecified),
            "{line}"
        );
        assert!(
            JobState::from_str_name(base_target).is_some_and(|s| s != JobState::Unspecified)
                || ["resume", "current_step"].contains(&base_target),
            "{line}"
        );
        assert_eq!(key_of(base), Some((kind, running)), "{line}");
        states.entry(base).or_default().insert((kind, running));
        let rows: Vec<_> = table()
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.from.as_str_name() == kind
                    && r.running == running
                    && r.event.as_str_name() == event
                    && r.guard.as_str() == guard
            })
            .collect();
        assert_eq!(rows.len(), 1, "{line}");
        let (index, row) = rows[0];
        assert!(matched.insert(index), "{line}");
        assert_eq!(row.target.to_string(), new_target, "{line}");
        let names: Vec<_> = row.actions.iter().map(|a| a.to_string()).collect();
        // A row with no actions has `-` in the fixture, so no line ends in whitespace.
        let actions = if actions == "-" { "" } else { actions };
        assert_eq!(names.join(" "), actions, "{line}");
        let named = new_target
            .strip_prefix("job(")
            .or_else(|| new_target.strip_prefix("interaction("))
            .and_then(|rest| rest.strip_suffix(')'));
        if let Some(named) = named {
            assert_eq!(key_of(base_target).map(|k| k.0), Some(named), "{line}");
        } else {
            let others = [
                "start",
                "retry",
                "resume",
                "current_step",
                "release",
                "end",
                "lifecycle(cancel)",
                "lifecycle(restart)",
            ];
            assert!(others.contains(&new_target), "{line}");
        }
    }
    assert_eq!(count, table().len());
    assert_eq!(matched.len(), table().len());
    for (state, keys) in states {
        assert_eq!(keys.len(), 1, "{state} maps to {keys:?}");
    }
}

#[test]
fn every_row_is_planned() {
    for row in table() {
        plan_row(row);
    }
}

#[test]
fn the_plane_takes_an_interaction_deadline() {
    assert_eq!(
        executor_of(Kind::Job(JobKind::InteractionDeadline)),
        Executor::Plane
    );
}

#[test]
fn an_unspecified_kind_has_no_executor() {
    assert_eq!(
        executor_of(Kind::Job(JobKind::Unspecified)),
        Executor::Unspecified
    );
}

/// The kinds of the engine's calls, each with the executor its kind fixes.
const CALL_KINDS: [(Kind, Executor); 5] = [
    (Kind::Job(JobKind::AgentCall), Executor::Runner),
    (Kind::Job(JobKind::CommandCall), Executor::Runner),
    (Kind::Job(JobKind::BuiltinCall), Executor::Unspecified),
    (Kind::Job(JobKind::EventWait), Executor::External),
    (
        Kind::Interaction(InteractionKind::HumanCall),
        Executor::Interactive,
    ),
];

#[test]
fn no_row_names_a_call_kind() {
    for row in table() {
        for (kind, _) in CALL_KINDS {
            assert_ne!(row.from, kind, "{row:?}");
            assert!(!row.targets().contains(&kind), "{row:?} leads to {kind}");
        }
    }
}

/// An open job of `kind` stored with `executor`.
fn stored(kind: Kind, executor: Executor) -> Job {
    let at = SystemTime::UNIX_EPOCH;
    Job {
        id: JobId("1".to_owned()),
        scope: JobScope::Item(WorkItemId("7".to_owned())),
        kind,
        executor,
        status: JobStatus::Open,
        requirements: Value::Null,
        payload: Value::Null,
        priority: 0,
        not_before: at,
        open_since: at,
        created_at: at,
        attempts: 0,
        gate_rounds: 0,
        coalesce_key: None,
        rerun: false,
        assigned_runner: None,
        assigned_at: None,
        last_executor: None,
        lease: None,
        lease_epoch: LeaseEpoch(0),
        refused_at: None,
    }
}

#[test]
fn a_built_in_call_takes_its_stored_executor() {
    for (kind, executor) in CALL_KINDS {
        assert_eq!(executor_of(kind), executor, "{kind}");
    }
    for executor in [Executor::Plane, Executor::Runner, Executor::External] {
        let call = stored(Kind::Job(JobKind::BuiltinCall), executor);
        assert_eq!(job_executor(&call), executor);
    }
    let implement = stored(Kind::Job(JobKind::Implement), Executor::Plane);
    assert_eq!(
        job_executor(&implement),
        Executor::Runner,
        "any other kind fixes the executor, whatever is stored"
    );
}

#[test]
fn unknown_keys_are_refused() {
    let facts = Facts::new(REVIEW_CAPS, CLEAR, Mode::Shadow, Mode::Shadow);
    let case = Case {
        item: WorkItem::new(WorkItemKind::Implementation),
        job: JobCounters::default(),
        escalation: None,
        facts,
        blocked: None,
    };
    let row = Row {
        from: Kind::Job(JobKind::Land),
        running: true,
        event: v1::Event::Dispatch,
        guard: Guard::Always,
        target: Target::End,
        actions: Vec::new(),
    };
    assert_eq!(
        plan(&case.input(&row, &[])).err(),
        Some(PlanError::NotInTable {
            from: row.from,
            running: true,
            event: v1::Event::Dispatch
        })
    );
    // `dispatch` without the facts that allow it.
    let row = the_row(
        Kind::Job(JobKind::Prepare),
        false,
        v1::Event::Dispatch,
        Guard::Dispatchable,
    );
    assert!(matches!(
        plan(&case.input(row, &[])),
        Err(PlanError::GuardRefused { .. })
    ));
}

#[test]
fn entering_plans_pin_prepare_and_release() {
    let item = WorkItem::new(WorkItemKind::Plan);
    let planned = enter(item);
    let kinds: Vec<_> = planned.jobs.iter().map(|j| j.kind).collect();
    assert_eq!(
        kinds,
        [
            Kind::Job(JobKind::Pin),
            Kind::Job(JobKind::Prepare),
            Kind::Job(JobKind::Release)
        ]
    );
    assert_eq!(planned.jobs[0].executor, Executor::Plane);
    assert_eq!(planned.jobs[1].executor, Executor::Runner);
    assert_eq!(
        planned.edges,
        [
            edge(PlanEnd::Job(1), PlanEnd::Job(0), BlockReason::Pipeline),
            edge(PlanEnd::Job(2), PlanEnd::Job(1), BlockReason::Pipeline),
        ]
    );
    assert_eq!(planned.item, item);
    assert!(planned.effects.is_empty());
}

#[test]
fn file_children_plans_children_and_edges() {
    let row = the_row(
        Kind::Job(JobKind::FileChildren),
        true,
        v1::Event::ChildrenFiled,
        Guard::Always,
    );
    let children = [
        FiledChild {
            issue: IssueNumber(10),
            kind: WorkItemKind::Implementation,
            blocked_by: Vec::new(),
        },
        FiledChild {
            issue: IssueNumber(11),
            kind: WorkItemKind::Implementation,
            blocked_by: vec![ChildDependency::Sibling(0)],
        },
        FiledChild {
            issue: IssueNumber(12),
            kind: WorkItemKind::Plan,
            blocked_by: vec![ChildDependency::Issue(IssueNumber(99))],
        },
    ];
    let case = setup(row);
    let planned = plan(&case.input(row, &children)).unwrap();
    assert_eq!(
        planned.release_write,
        Some(ReleaseWrite::CompletesOnUnblock)
    );
    assert_eq!(planned.children.len(), 3);
    for (child, filed) in planned.children.iter().zip(&children) {
        assert_eq!(child.issue, filed.issue);
        assert_eq!(child.kind, filed.kind);
        assert_eq!(child.entry.kind, Kind::Job(JobKind::Pin));
        assert_eq!(child.prepare.kind, Kind::Job(JobKind::Prepare));
        assert_eq!(child.release.kind, Kind::Job(JobKind::Release));
    }
    let of_reason = |reason| {
        planned
            .edges
            .iter()
            .filter(|e| e.reason == reason)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        of_reason(BlockReason::Children),
        (0..3)
            .map(|i| edge(
                PlanEnd::Release,
                PlanEnd::ChildRelease(i),
                BlockReason::Children
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        of_reason(BlockReason::BlockedBy),
        [
            edge(
                PlanEnd::ChildEntry(1),
                PlanEnd::ChildRelease(0),
                BlockReason::BlockedBy
            ),
            edge(
                PlanEnd::ChildEntry(2),
                PlanEnd::Issue(IssueNumber(99)),
                BlockReason::BlockedBy
            ),
        ]
    );
    assert_eq!(
        of_reason(BlockReason::Pipeline),
        (0..3)
            .flat_map(|i| [
                edge(
                    PlanEnd::ChildPrepare(i),
                    PlanEnd::ChildEntry(i),
                    BlockReason::Pipeline
                ),
                edge(
                    PlanEnd::ChildRelease(i),
                    PlanEnd::ChildPrepare(i),
                    BlockReason::Pipeline
                ),
            ])
            .collect::<Vec<_>>()
    );
    assert!(planned.jobs.is_empty());

    // A child that names itself is refused.
    let bad = [FiledChild {
        issue: IssueNumber(10),
        kind: WorkItemKind::Implementation,
        blocked_by: vec![ChildDependency::Sibling(0)],
    }];
    assert_eq!(
        plan(&case.input(row, &bad)).err(),
        Some(PlanError::BadChildDependency {
            child: 0,
            sibling: 0
        })
    );

    // No other row writes to the release job.
    for other in table() {
        if other != row {
            assert_eq!(plan_row(other).release_write, None, "{other:?}");
        }
    }
}

#[test]
fn effects_name_no_msw_state_value() {
    let states: HashSet<&str> = specified::<JobState>()
        .map(|s| s.as_str_name())
        .chain(VALUES)
        .collect();
    let effect_names: HashSet<&str> = table()
        .iter()
        .flat_map(|r| r.actions.iter())
        .filter(|a| a.class() == ActionClass::Effect)
        .map(|a| a.as_str())
        .collect();
    let forbidden =
        |text: &str| states.contains(text) || text == "msw-state" || text == "msw_state";
    let mut seen = 0;
    for row in table() {
        let planned = plan_row(row);
        for effect in &planned.effects {
            seen += 1;
            let payload = effect.payload.as_object().expect("an object");
            let keys: BTreeSet<_> = payload.keys().map(String::as_str).collect();
            assert_eq!(keys, BTreeSet::from(["action", "args"]), "{row:?}");
            let action = payload["action"].as_str().expect("a name");
            assert!(effect_names.contains(action), "{action}");
            assert!(!forbidden(action), "{action}");
            let args = payload["args"].as_object().expect("an object");
            let allowed: &[&str] = if action == "assign" { &["reason"] } else { &[] };
            for (key, value) in args {
                assert!(allowed.contains(&key.as_str()), "{action}: {key}");
                assert!(!forbidden(key), "{action}: {key}");
                if let Value::String(text) = value {
                    assert!(!forbidden(text), "{action}: {text}");
                }
            }
        }
    }
    assert!(seen > 100, "{seen}");
}

#[test]
fn io_actions_become_effect_jobs() {
    for row in table() {
        let planned = plan_row(row);
        let expected: Vec<_> = row
            .actions
            .iter()
            .filter(|a| a.class() == ActionClass::Effect)
            .map(|a| a.as_str().to_owned())
            .collect();
        assert_eq!(effect_actions(&planned), expected, "{row:?}");
        for effect in &planned.effects {
            assert_eq!(effect.kind, Kind::Job(JobKind::Effect));
            assert_eq!(effect.executor, Executor::Plane);
        }
        let ends: Vec<(PlanEnd, BlockReason)> = match row.target {
            Target::Lifecycle(_) => {
                assert!(planned.lifecycle.is_some(), "{row:?}");
                Vec::new()
            }
            _ if row.post_release() => match planned.jobs.first() {
                Some(_) => vec![(PlanEnd::Job(0), BlockReason::Pipeline)],
                None => Vec::new(),
            },
            Target::Job(_) | Target::CurrentStep | Target::Interaction(_) => vec![
                (PlanEnd::Release, BlockReason::Pipeline),
                (PlanEnd::Job(0), BlockReason::Pipeline),
            ],
            Target::Resume => vec![
                (PlanEnd::Release, BlockReason::Pipeline),
                (PlanEnd::Resumed, BlockReason::Pipeline),
            ],
            Target::Retry => vec![
                (PlanEnd::Release, BlockReason::Pipeline),
                (PlanEnd::Finished, BlockReason::Pipeline),
            ],
            Target::Release | Target::End => vec![(PlanEnd::Release, BlockReason::Pipeline)],
            Target::Start => {
                assert!(planned.effects.is_empty(), "{row:?}");
                Vec::new()
            }
        };
        if !matches!(row.target, Target::Lifecycle(_)) {
            assert_eq!(planned.lifecycle, None, "{row:?}");
        }
        for effect in 0..planned.effects.len() {
            assert_eq!(
                blocked_by(&planned, &PlanEnd::Effect(effect)),
                set(&ends),
                "{row:?}"
            );
        }
    }

    // The release step escalates: the escalation blocks release through one `interaction` edge
    // only, and its effects block release and the escalation.
    let release = Kind::Job(JobKind::Release);
    let row = the_row(release, true, v1::Event::InputUnusable, Guard::Always);
    let planned = plan_row(row);
    assert_eq!(planned.jobs.len(), 1);
    assert_eq!(planned.jobs[0].kind, escalation_kind());
    assert_eq!(
        blocked_by(&planned, &PlanEnd::Job(0)),
        set(&[(PlanEnd::Release, BlockReason::Interaction)])
    );
    for effect in 0..planned.effects.len() {
        assert_eq!(
            blocked_by(&planned, &PlanEnd::Effect(effect)),
            set(&[
                (PlanEnd::Release, BlockReason::Pipeline),
                (PlanEnd::Job(0), BlockReason::Pipeline)
            ])
        );
    }

    // The cancel rows of release, running or waiting, and of the external steps.
    let external = Kind::Interaction(InteractionKind::ExternalSteps);
    for (from, running) in [(release, true), (release, false), (external, false)] {
        let row = the_row(from, running, v1::Event::Cancel, Guard::Always);
        let planned = plan_row(row);
        assert_eq!(planned.lifecycle, Some(Lifecycle::Cancel), "{row:?}");
        assert!(planned.edges.is_empty(), "{row:?}");
        assert!(planned.jobs.is_empty(), "{row:?}");
        assert!(!planned.effects.is_empty(), "{row:?}");
    }
}

#[test]
fn release_completion_plans_post_release_jobs() {
    let release = Kind::Job(JobKind::Release);
    let row = the_row(release, true, v1::Event::Released, Guard::ExternalSteps);
    let planned = plan_row(row);
    assert_eq!(planned.jobs.len(), 1);
    assert_eq!(
        planned.jobs[0].kind,
        Kind::Interaction(InteractionKind::ExternalSteps)
    );
    assert!(
        planned.edges.iter().all(|e| e.blocked != PlanEnd::Release),
        "{:?}",
        planned.edges
    );
    assert_eq!(
        effect_actions(&planned),
        ["release_issue", "post_external_steps_comment", "assign"]
    );
    for effect in 0..planned.effects.len() {
        assert_eq!(
            blocked_by(&planned, &PlanEnd::Effect(effect)),
            set(&[(PlanEnd::Job(0), BlockReason::Pipeline)])
        );
    }

    let row = the_row(release, true, v1::Event::Released, Guard::NoExternalSteps);
    let planned = plan_row(row);
    assert_eq!(row.target, Target::End);
    assert!(planned.jobs.is_empty());
    assert!(planned.edges.is_empty());
    assert_eq!(effect_actions(&planned), ["release_issue", "close_issue"]);
}

#[test]
fn decomposed_parent_release_completes_on_children_done() {
    let row = the_row(
        Kind::Job(JobKind::Release),
        false,
        v1::Event::ChildrenDone,
        Guard::Always,
    );
    assert!(row.post_release());
    let planned = plan_row(row);
    assert_eq!(row.target, Target::End);
    assert!(planned.jobs.is_empty());
    assert!(planned.edges.is_empty());
    assert_eq!(effect_actions(&planned), ["release_issue", "close_issue"]);
}

#[test]
fn answer_resumes_the_asking_stage() {
    let asking = the_row(analyse(), true, v1::Event::StageNeedsInput, Guard::Always);
    let planned = plan_row(asking);
    assert_eq!(planned.jobs.len(), 1);
    assert_eq!(
        planned.jobs[0].kind,
        Kind::Interaction(InteractionKind::Answer)
    );
    assert_eq!(planned.jobs[0].executor, Executor::Interactive);
    assert_eq!(
        blocked_by(&planned, &PlanEnd::Job(0)),
        set(&[
            (PlanEnd::Finished, BlockReason::Interaction),
            (PlanEnd::Release, BlockReason::Pipeline)
        ])
    );
    assert_eq!(planned.kept, Some(JobCounterWrite::default()));
    assert_eq!(planned.item.counters.resume, Some(JobKind::Analyse));

    let answer = Kind::Interaction(InteractionKind::Answer);
    let answered = the_row(answer, false, v1::Event::Answered, Guard::TrustedAnswer);
    let mut case = setup(answered);
    case.item = planned.item;
    let resumed = plan_case(answered, &case);
    let resume = resumed.resume.clone().expect("a resume");
    assert_eq!(resume.job, ResumeTarget::Blocked);
    assert_eq!(resume.counters, JobCounterWrite::default());
    assert_eq!(resumed.item.counters.resume, None);
    let add_answer = effect_actions(&resumed)
        .iter()
        .position(|a| a == "add_answer_input")
        .expect("the answer's input");
    assert_eq!(
        blocked_by(&resumed, &PlanEnd::Effect(add_answer)),
        set(&[
            (PlanEnd::Release, BlockReason::Pipeline),
            (PlanEnd::Resumed, BlockReason::Pipeline)
        ])
    );
    assert!(resumed.jobs.is_empty());

    // The asking job no longer remains: the recorded kind is planned anew.
    case.blocked = None;
    case.item.counters.resume = Some(JobKind::Plan);
    let fallback = plan_case(answered, &case);
    let resume = fallback.resume.clone().expect("a resume");
    let ResumeTarget::New(job) = resume.job else {
        panic!("a new job, not {resume:?}");
    };
    assert_eq!(job.kind, Kind::Job(JobKind::Plan));
    assert_eq!(job.executor, Executor::Runner);
    let into_release: Vec<_> = fallback
        .edges
        .iter()
        .filter(|e| e.blocker == PlanEnd::Resumed && e.blocked == PlanEnd::Release)
        .collect();
    assert_eq!(into_release.len(), 1);
    assert_eq!(into_release[0].reason, BlockReason::Pipeline);

    // With no recorded kind either, there is nothing to resume.
    case.item.counters.resume = None;
    assert!(matches!(
        plan(&case.input(answered, &[])),
        Err(PlanError::NoResumeKind { .. })
    ));
}

#[test]
fn dispatching_a_queued_item_plans_nothing() {
    let row = the_row(
        Kind::Job(JobKind::Prepare),
        false,
        v1::Event::Dispatch,
        Guard::Dispatchable,
    );
    assert_eq!(row.target, Target::Start);
    let planned = plan_row(row);
    assert!(planned.jobs.is_empty());
    assert!(planned.edges.is_empty());
    assert!(planned.effects.is_empty());
    assert_eq!(planned.kept, Some(JobCounterWrite::default()));
    assert_eq!(planned.resume, None);
}

#[test]
fn planned_jobs_carry_their_counters() {
    let gates = Kind::Job(JobKind::Gates);
    let row = the_row(gates, true, v1::Event::GatesFailed, Guard::GateRoundsLeft);
    let mut case = setup(row);
    case.job = JobCounters {
        attempts: 2,
        gate_rounds: 1,
    };
    let planned = plan_case(row, &case);
    assert_eq!(planned.jobs[0].kind, Kind::Job(JobKind::Implement));
    assert_eq!(
        planned.jobs[0].counters,
        JobCounters {
            attempts: 0,
            gate_rounds: 2
        }
    );

    let row = the_row(
        Kind::Job(JobKind::Commit),
        true,
        v1::Event::Committed,
        Guard::Always,
    );
    let mut case = setup(row);
    case.job = JobCounters {
        attempts: 1,
        gate_rounds: 1,
    };
    let planned = plan_case(row, &case);
    assert_eq!(
        planned.jobs[0].counters,
        JobCounters {
            attempts: 0,
            gate_rounds: 1
        }
    );

    let row = the_row(
        Kind::Job(JobKind::Push),
        true,
        v1::Event::PushConflict,
        Guard::Always,
    );
    let mut case = setup(row);
    case.job = JobCounters {
        attempts: 1,
        gate_rounds: 2,
    };
    let planned = plan_case(row, &case);
    assert_eq!(planned.jobs[0].counters, JobCounters::default());

    // A retry keeps the job and counts the failure on it.
    let row = the_row(
        analyse(),
        true,
        v1::Event::AttemptFailed,
        Guard::AttemptsLeft,
    );
    let planned = plan_row(row);
    assert_eq!(
        planned.kept,
        Some(JobCounterWrite {
            attempts: CounterWrite::Count,
            gate_rounds: CounterWrite::Keep
        })
    );
    assert!(planned.jobs.is_empty());
}

#[test]
fn escalation_continue_and_steer_reset_the_resumed_job() {
    let fresh = JobCounterWrite {
        attempts: CounterWrite::Reset,
        gate_rounds: CounterWrite::Reset,
    };
    for event in [v1::Event::Continue, v1::Event::Steer] {
        let row = the_row(escalation_kind(), false, event, Guard::EscalatedOtherwise);
        let planned = plan_row(row);
        let resume = planned.resume.clone().expect("a resume");
        assert_eq!(resume.job, ResumeTarget::Blocked, "{event}");
        assert_eq!(resume.counters, fresh, "{event}");

        // The blocked job no longer remains: the escalation's resume kind is planned anew.
        let mut case = setup(row);
        case.blocked = None;
        case.job = JobCounters {
            attempts: 0,
            gate_rounds: 2,
        };
        let planned = plan_case(row, &case);
        let resume = planned.resume.clone().expect("a resume");
        let ResumeTarget::New(job) = resume.job else {
            panic!("a new job, not {resume:?}");
        };
        assert_eq!(job.kind, analyse(), "{event}");
        assert_eq!(job.counters, JobCounters::default(), "{event}");

        // The blocked job is release: it is re-opened, and the effects block only release.
        let mut case = setup(row);
        case.blocked = Some(Kind::Job(JobKind::Release));
        let planned = plan_case(row, &case);
        assert_eq!(
            planned.resume.clone().expect("a resume").job,
            ResumeTarget::Blocked
        );
        for effect in 0..planned.effects.len() {
            assert_eq!(
                blocked_by(&planned, &PlanEnd::Effect(effect)),
                set(&[(PlanEnd::Release, BlockReason::Pipeline)])
            );
        }

        // A merge at another head resumes release, which always remains: nothing new is planned.
        let mut case = setup(row);
        case.blocked = None;
        case.escalation = Some(EscalationPayload {
            cause: EscalationCause::MergedHeadMismatch,
            resume: Kind::Job(JobKind::Release),
        });
        let planned = plan_case(row, &case);
        assert_eq!(planned.resume, None);
        assert!(planned.jobs.is_empty());
    }
}

#[test]
fn superseding_an_escalation_drops_the_blocked_job() {
    // `replan` after an `attempts_exhausted` escalation whose failed job stays: the job is
    // dropped, and `plan` is planned in its place.
    let row = the_row(
        escalation_kind(),
        false,
        v1::Event::Replan,
        Guard::Replannable,
    );
    let mut case = setup(row);
    case.blocked = Some(Kind::Job(JobKind::Implement));
    case.escalation = Some(EscalationPayload {
        cause: EscalationCause::AttemptsExhausted,
        resume: Kind::Job(JobKind::Implement),
    });
    let planned = plan_case(row, &case);
    assert_eq!(planned.blocked, Some(BlockedFate::Drop));
    assert_eq!(planned.resume, None);
    assert_eq!(planned.jobs[0].kind, Kind::Job(JobKind::Plan));

    // Nothing remains to drop.
    case.blocked = None;
    assert_eq!(plan_case(row, &case).blocked, None);

    // The release job is never dropped: after `exhausted(release)` and `replan`, it is re-opened
    // with its attempts reset, and the new `plan` job blocks it.
    case.blocked = Some(Kind::Job(JobKind::Release));
    case.escalation = Some(EscalationPayload {
        cause: EscalationCause::AttemptsExhausted,
        resume: Kind::Job(JobKind::Release),
    });
    let planned = plan_case(row, &case);
    assert_eq!(planned.blocked, Some(BlockedFate::Reopen));
    let resume = planned.resume.clone().expect("release re-opened");
    assert_eq!(resume.job, ResumeTarget::Blocked);
    assert_eq!(resume.counters.attempts, CounterWrite::Reset);
    assert_eq!(planned.jobs[0].kind, Kind::Job(JobKind::Plan));
    assert!(planned.edges.contains(&edge(
        PlanEnd::Release,
        PlanEnd::Job(0),
        BlockReason::Pipeline
    )));

    // A resume re-opens it, and cancel leaves it to the lifecycle work.
    let resume = the_row(
        escalation_kind(),
        false,
        v1::Event::Continue,
        Guard::EscalatedOtherwise,
    );
    assert_eq!(plan_row(resume).blocked, Some(BlockedFate::Reopen));
    let cancel = the_row(escalation_kind(), false, v1::Event::Cancel, Guard::Always);
    assert_eq!(plan_row(cancel).blocked, None);

    // Only the rows of an answer or an escalation decide it.
    for other in table() {
        let decides = matches!(
            other.from,
            Kind::Interaction(InteractionKind::Answer | InteractionKind::Escalation)
        );
        if !decides {
            assert_eq!(plan_row(other).blocked, None, "{other:?}");
        }
    }
}

#[test]
fn the_review_cap_guard_reads_the_code_cap() {
    let rounds_left = |review_caps: ReviewCaps, review_round: u32, extensions: u32| {
        let row = table()
            .iter()
            .find(|row| row.guard == Guard::ReviewRoundsLeft)
            .expect("a row of the table");
        let mut case = setup(row);
        case.facts.review_caps = review_caps;
        case.item.counters.review_round = review_round;
        case.item.counters.review_cap_extensions = extensions;
        let planned = plan(&case.input(row, &[])).expect("a planned row");
        let index = planned.row.expect("a matched row");
        match table()[index].guard {
            Guard::ReviewRoundsLeft => true,
            Guard::ReviewCapReached => false,
            other => panic!("{other:?}"),
        }
    };
    let others_moved = [
        REVIEW_CAPS,
        ReviewCaps {
            plan: 9,
            ..REVIEW_CAPS
        },
        ReviewCaps {
            design: 1,
            ..REVIEW_CAPS
        },
        ReviewCaps {
            decomposition: 1,
            ..REVIEW_CAPS
        },
    ];
    for caps in others_moved {
        assert!(rounds_left(caps, REVIEW_CAPS.code - 1, 0), "{caps:?}");
        assert!(!rounds_left(caps, REVIEW_CAPS.code, 0), "{caps:?}");
        assert!(rounds_left(caps, REVIEW_CAPS.code, 1), "{caps:?}");
    }
    let raised = ReviewCaps {
        code: REVIEW_CAPS.code + 1,
        ..REVIEW_CAPS
    };
    assert!(rounds_left(raised, REVIEW_CAPS.code, 0));
    assert!(!rounds_left(raised, raised.code, 0));
    // The highest cap takes extensions without overflowing.
    let highest = ReviewCaps {
        code: u32::MAX,
        ..REVIEW_CAPS
    };
    assert!(rounds_left(highest, u32::MAX - 1, 1));
    assert!(!rounds_left(highest, u32::MAX, 1));
}

#[test]
fn the_review_guards_follow_the_clear() {
    let below = REVIEW_CAPS.code - 1;
    let at = REVIEW_CAPS.code;
    let guard = |clear: ReviewClear, heaviest: Option<Severity>, round: u32, landing: Mode| {
        let row = table()
            .iter()
            .find(|row| row.guard == Guard::ReviewRoundsLeft)
            .expect("a row of the table");
        let mut case = setup(row);
        case.facts.clear = clear;
        case.facts.heaviest_open_finding = heaviest;
        case.facts.landing_mode = landing;
        case.item.counters.review_round = round;
        let planned = plan(&case.input(row, &[])).expect("a planned row");
        table()[planned.row.expect("a matched row")].guard
    };
    let shadow = Mode::Shadow;
    for severity in [Severity::Minor, Severity::Nit] {
        let open = Some(severity);
        // At `nit`, a minor or nit finding keeps the rounds going, and reaches the cap.
        assert_eq!(
            guard(ReviewClear::Nit, open, below, shadow),
            Guard::ReviewRoundsLeft,
            "{severity:?}"
        );
        assert_eq!(
            guard(ReviewClear::Nit, open, at, shadow),
            Guard::ReviewCapReached,
            "{severity:?}"
        );
        // At `major`, it leaves the review as the guard did before the clear.
        for round in [below, at] {
            assert_eq!(
                guard(ReviewClear::Major, open, round, shadow),
                Guard::NoBlockingFindings,
                "{severity:?} at {round}"
            );
            assert_eq!(
                guard(ReviewClear::Major, open, round, Mode::Human),
                Guard::NoBlockingFindingsLandingHuman,
                "{severity:?} at {round}"
            );
        }
    }
    for severity in [Severity::Blocker, Severity::Major] {
        assert_eq!(
            guard(ReviewClear::Major, Some(severity), below, shadow),
            Guard::ReviewRoundsLeft,
            "{severity:?}"
        );
    }
    assert_eq!(
        guard(ReviewClear::Minor, Some(Severity::Nit), below, shadow),
        Guard::NoBlockingFindings
    );
    assert_eq!(
        guard(ReviewClear::Minor, Some(Severity::Minor), below, shadow),
        Guard::ReviewRoundsLeft
    );
    for clear in [
        ReviewClear::Blocker,
        ReviewClear::Major,
        ReviewClear::Minor,
        ReviewClear::Nit,
    ] {
        assert_eq!(
            guard(clear, None, below, shadow),
            Guard::NoBlockingFindings,
            "{clear:?}"
        );
    }
}

/// An escalation's cause is planned for its record and its resume kind for its job, for every
/// cause, and the two read back as the escalation; no other job has a subject.
#[test]
fn an_escalation_is_planned_in_two_parts() {
    let mut causes = BTreeSet::new();
    for row in table() {
        let planned = plan_row(row);
        for job in planned.jobs.iter().chain(&planned.effects) {
            if job.kind != escalation_kind() {
                assert_eq!(job.subject, None, "{}", job.kind);
                continue;
            }
            let escalation = planned_escalation(job).expect("a planned escalation");
            let cause = escalation.cause.as_str_name();
            assert_eq!(job.subject, Some(json!({ "cause": cause })));
            let resume = escalation.resume.as_str_name();
            assert_eq!(job.payload, json!({ "resume": resume }));
            causes.insert(cause);
        }
    }
    let every: BTreeSet<&str> = specified::<EscalationCause>()
        .map(|cause| cause.as_str_name())
        .collect();
    assert_eq!(causes, every);
}

#[test]
fn an_escalation_reads_back_only_from_both_known_names() {
    for cause in specified::<EscalationCause>() {
        for resume in cause.resume_candidates() {
            let escalation = EscalationPayload { cause, resume };
            let read = EscalationPayload::from_parts(&escalation.subject(), &escalation.payload());
            assert_eq!(read, Some(escalation));
        }
    }
    let subject = json!({ "cause": "ESCALATION_CAUSE_GATE_CAP" });
    let payload = json!({ "resume": "JOB_KIND_IMPLEMENT" });
    assert!(EscalationPayload::from_parts(&subject, &payload).is_some());
    for other in [
        json!({}),
        json!({ "cause": null }),
        json!({ "cause": "gate_cap" }),
        json!({ "cause": "ESCALATION_CAUSE_UNSPECIFIED" }),
    ] {
        assert_eq!(
            EscalationPayload::from_parts(&other, &payload),
            None,
            "{other}"
        );
    }
    for other in [
        json!({}),
        json!({ "resume": "implement" }),
        json!({ "resume": "JOB_KIND_UNSPECIFIED" }),
    ] {
        assert_eq!(
            EscalationPayload::from_parts(&subject, &other),
            None,
            "{other}"
        );
    }
}

#[test]
fn exhaustion_plans_one_escalation_blocking_the_job() {
    let facts = Facts::new(REVIEW_CAPS, CLEAR, Mode::Shadow, Mode::Shadow);
    let item = WorkItem::new(WorkItemKind::Implementation);
    let counters = JobCounters {
        attempts: ATTEMPT_CAP,
        gate_rounds: 1,
    };
    for kind in [
        analyse(),
        Kind::Job(JobKind::Push),
        Kind::Job(JobKind::Evaluate),
    ] {
        let planned = exhausted(kind, item, counters, true, &facts).unwrap();
        assert_eq!(planned.jobs.len(), 1, "{kind}");
        let job = &planned.jobs[0];
        assert_eq!(job.kind, escalation_kind());
        assert_eq!(
            planned_escalation(job),
            Some(EscalationPayload {
                cause: EscalationCause::AttemptsExhausted,
                resume: kind
            })
        );
        assert_eq!(
            blocked_by(&planned, &PlanEnd::Job(0)),
            set(&[
                (PlanEnd::Finished, BlockReason::Interaction),
                (PlanEnd::Release, BlockReason::Pipeline)
            ]),
            "{kind}"
        );
        assert_eq!(planned.kept, Some(JobCounterWrite::default()));
        assert_eq!(
            effect_actions(&planned),
            ["assign", "post_escalation_comment"]
        );
    }

    // Release itself: the escalation blocks it through one `interaction` edge only.
    let release = Kind::Job(JobKind::Release);
    let planned = exhausted(release, item, counters, true, &facts).unwrap();
    assert_eq!(
        blocked_by(&planned, &PlanEnd::Job(0)),
        set(&[(PlanEnd::Release, BlockReason::Interaction)])
    );

    // The table's own exhaustion row plans the same, counting the failure on the kept job.
    let row = the_row(
        analyse(),
        true,
        v1::Event::AttemptFailed,
        Guard::AttemptsExhausted,
    );
    let planned = plan_row(row);
    assert_eq!(planned.jobs.len(), 1);
    assert_eq!(planned.jobs[0].kind, escalation_kind());
    assert_eq!(planned.kept.map(|k| k.attempts), Some(CounterWrite::Count));

    // Not admitted: nothing.
    let planned = exhausted(analyse(), item, counters, false, &facts).unwrap();
    assert!(planned.jobs.is_empty());
}

#[test]
fn an_exhausted_pin_plans_no_escalation() {
    let facts = Facts::new(REVIEW_CAPS, CLEAR, Mode::Shadow, Mode::Shadow);
    let item = WorkItem::new(WorkItemKind::Implementation);
    let counters = JobCounters {
        attempts: ATTEMPT_CAP,
        gate_rounds: 0,
    };
    let planned = exhausted(Kind::Job(JobKind::Pin), item, counters, true, &facts).unwrap();
    assert!(planned.jobs.is_empty());
    assert!(planned.edges.is_empty());
    assert!(planned.effects.is_empty());
    assert_eq!(planned.row, None);
    assert_eq!(planned.item, item);
    // `pin` has no row of the pipeline table: its outcome is the executor's.
    assert!(
        table()
            .iter()
            .all(|row| row.from != Kind::Job(JobKind::Pin))
    );
    assert!(!JobKind::Pin.is_step() && !JobKind::Pin.is_stage());
}

#[test]
fn deadmitted_item_plans_nothing() {
    for row in table() {
        let case = setup(row);
        let mut input = case.input(row, &[]);
        input.admitted = false;
        let planned = plan(&input).unwrap();
        assert_eq!(planned.row, None);
        assert!(planned.jobs.is_empty());
        assert!(planned.edges.is_empty());
        assert!(planned.effects.is_empty());
        assert!(planned.children.is_empty());
        assert_eq!(planned.kept, None);
        assert_eq!(planned.resume, None);
        assert_eq!(planned.lifecycle, None);
        assert_eq!(planned.blocked, None);
        assert_eq!(planned.item, case.item);
    }
}

#[test]
fn escalation_cancel_names_lifecycle() {
    let row = the_row(escalation_kind(), false, v1::Event::Cancel, Guard::Always);
    let planned = plan_row(row);
    assert_eq!(planned.lifecycle, Some(Lifecycle::Cancel));
    assert_eq!(planned.resume, None);
    assert!(planned.jobs.is_empty());
    assert!(planned.edges.is_empty());
    assert_eq!(
        effect_actions(&planned),
        ["close_pr_keep_branch", "release_issue"]
    );
}
