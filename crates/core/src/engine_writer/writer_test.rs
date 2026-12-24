//! The writer on Postgres, through the harness of `harness_test.rs`: what one write commits
//! together, what a refused or stale write leaves, how a run closes, what a spent job routes,
//! what an unreadable review does, and what the writer refuses outside a call.

use mintswarm_domain::engine::{JobResult, NewResource, Owner, ReportedFact};
use mintswarm_domain::ids::{AttemptId, Fence, JobId, LeaseEpoch};
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::pipeline::load::Sha256;
use mintswarm_domain::pipeline::{Name, Outcome};
use std::time::Duration;

use mintswarm_domain::ids::ConsoleSessionId;
use mintswarm_proto::job::queue::{ContinueFor, Holder};
use serde_json::json;

use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::{InteractionKind, JobKind};

use super::harness_test::{World, answer, open_escalation};
use super::{Finish, WriterError, Written};
use crate::blob::BlobStore;
use crate::queue::{JobRefusal, PgJobQueueError};
use crate::runs::EndedBy;

/// Two calls in a row: `a`, then `b`, whose `bad` outcome ends the run `failed`.
const TWO: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  b:
    impl: { kind: agent, agent: coder }
    outcomes: [done, bad]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: b
        outcome: { bad: [{ exit: failed }] }
"#;

/// A review whose findings are a `review_result`.
const REVIEW: &str = r#"
actions:
  r:
    impl: { kind: agent, agent: coder }
    outputs: { findings: review_result }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: r
"#;

/// A call whose failure a handler of its call site takes.
const HANDLED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        on_status: { failed: [h] }
"#;

#[tokio::test]
async fn a_finished_job_and_its_plan_commit_together() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let fence = world.lease(&a.id).await;
    let written = world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the write commits");
    let Written::Committed {
        jobs, completed, ..
    } = written
    else {
        panic!("not committed: {written:?}");
    };
    assert!(
        completed.is_none_or(|completed| completed.continued.is_empty()),
        "nothing is granted without continue_for"
    );
    assert!(world.job(&a.id).await.is_none(), "the finished job is gone");
    let b = world.ready_one("b").await;
    assert_eq!(
        jobs,
        vec![b.id.clone()],
        "the next call is inserted in the same commit"
    );
    let item = world.item().await;
    let release = item.release.clone().expect("the item has a release");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release && edge.blocker == b.id),
        "the next call blocks release"
    );
    assert_eq!(
        world
            .count(
                "run_results",
                &format!(
                    "call_path = 'p/a' AND status = 'ok' AND outcome = 'done' AND job_id = {}",
                    a.id.0
                )
            )
            .await,
        1,
        "the finished invocation is in run_results"
    );
}

#[tokio::test]
async fn a_refused_write_leaves_every_table_as_it_was() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let fence = world.lease(&a.id).await;
    let before = world.dump().await;
    let stale = Fence {
        attempt: AttemptId("an earlier attempt".to_owned()),
        lease_epoch: LeaseEpoch(fence.lease_epoch.0 - 1),
    };
    let refused = world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence: stale,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for: None,
        })
        .await;
    assert!(
        matches!(
            refused,
            Err(WriterError::Queue(PgJobQueueError::Refused(
                JobRefusal::Stale
            )))
        ),
        "{refused:?}"
    );
    assert_eq!(world.dump().await, before, "a stale fence writes nothing");
    let unknown = world
        .write(Finish::Exhausted {
            job: mintswarm_domain::ids::JobId("999999".to_owned()),
        })
        .await;
    assert!(
        matches!(unknown, Err(WriterError::UnknownJob(_))),
        "{unknown:?}"
    );
    assert_eq!(world.dump().await, before, "an unknown job writes nothing");
}

#[tokio::test]
async fn closing_stores_the_outcome_and_releases_ownership() {
    let mut world = World::start(TWO).await;
    world.finish("a", "done").await;
    let active = world.run_row().await;
    assert_eq!(active.outcome, None, "no earlier commit holds the outcome");
    world.finish("b", "bad").await;
    let ended = world.run_row().await;
    assert_eq!(ended.outcome.as_deref(), Some("failed"));
    assert!(ended.ended_at.is_some());
    assert_eq!(
        ended.ended_by,
        Some(EndedBy::Exit),
        "a root exit ends it by exit"
    );
    assert_eq!(
        ended
            .run
            .home_runner
            .as_ref()
            .map(|runner| runner.0.as_str()),
        Some(super::harness_test::HOME),
        "the home runner is kept"
    );
    assert_eq!(
        world.count("work_item_owner", "run_id IS NOT NULL").await,
        0,
        "the ownership is released in the closing commit"
    );
    let item = world.item().await;
    let release = item.release.expect("release is still live");
    assert!(
        !item.edges.iter().any(|edge| edge.blocked == release),
        "release is ready once the run has ended"
    );
    let after = world.dump().await;
    let job = release.clone();
    let written = world.write(Finish::Exhausted { job }).await;
    assert_eq!(written.ok(), Some(Written::NoActiveRun));
    assert_eq!(
        world.dump().await,
        after,
        "a write for an ended run changes nothing"
    );
}

#[tokio::test]
async fn an_uncaught_status_ends_the_run_by_the_engine() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let written = world
        .write(Finish::Exhausted { job: a.id.clone() })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    let ended = world.run_row().await;
    assert_eq!(ended.ended_by, Some(EndedBy::Engine));
    assert_eq!(ended.outcome.as_deref(), Some("failed"));
    assert_eq!(
        world
            .count("run_results", "call_path = 'p/a' AND status = 'failed'")
            .await,
        1
    );
}

#[tokio::test]
async fn spent_retries_route_failed_to_the_call_site() {
    let mut world = World::start(HANDLED).await;
    let a = world.ready_one("a").await;
    let written = world
        .write(Finish::Exhausted { job: a.id.clone() })
        .await
        .expect("the write commits");
    let Written::Committed { jobs, .. } = written else {
        panic!("not committed: {written:?}");
    };
    assert!(world.job(&a.id).await.is_none(), "the spent job is gone");
    let handler = world.item().await.jobs;
    let handler: Vec<_> = handler
        .iter()
        .filter(|job| jobs.contains(&job.id))
        .filter(|job| {
            job.payload["place"]["steps"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty())
        })
        .collect();
    assert_eq!(handler.len(), 1, "the handler's job is inserted: {jobs:?}");
    assert_eq!(world.run_row().await.ended_at, None, "the run goes on");
}

#[tokio::test]
async fn an_unreadable_review_result_fails_the_attempt() {
    let mut world = World::start(REVIEW).await;
    let r = world.ready_one("r").await;
    let fence = world.lease(&r.id).await;
    let text = b"not: [a review".to_vec();
    let sha = mintswarm_domain::digest::sha256_hex(&text);
    world
        .writer
        .blobs()
        .put(&sha, &text)
        .await
        .expect("the document is stored");
    let before_revisions = world.count("run_revisions", "true").await;
    let before_results = world.count("run_results", "true").await;
    let written = world
        .write(Finish::Leased {
            job: r.id.clone(),
            fence,
            end: JobResult::Outcome {
                outcome: Outcome::parse("done").expect("an outcome"),
                outputs: vec![(Name::parse("findings").expect("a name"), Sha256(sha))],
                facts: Vec::new(),
                made: Vec::new(),
            },
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::OutputFailed(_)), "{written:?}");
    assert_eq!(world.count("run_revisions", "true").await, before_revisions);
    assert_eq!(world.count("run_results", "true").await, before_results);
    assert_eq!(
        world
            .count(
                "job_attempts",
                &format!(
                    "job_id = {} AND outcome = 'ATTEMPT_OUTCOME_KIND_INVALID_OUTPUT'",
                    r.id.0
                )
            )
            .await,
        1,
        "the attempt is logged as an invalid output"
    );
}

#[tokio::test]
async fn a_refused_prepare_is_refused_and_changes_nothing() {
    let mut world = World::admitted(TWO).await;
    let prepare = world.item().await.prepare.expect("a live prepare");
    let before = world.dump().await;
    let refused = world
        .write(Finish::Refused {
            job: prepare.clone(),
        })
        .await;
    assert!(
        matches!(refused, Err(WriterError::RefusedOutsideCall(ref job)) if *job == prepare),
        "{refused:?}"
    );
    assert_eq!(
        world.dump().await,
        before,
        "nothing of a refused write is stored"
    );
    let fence = world.lease(&prepare).await;
    let leased = world.dump().await;
    let ended = world
        .write(Finish::Leased {
            job: prepare,
            fence,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for: None,
        })
        .await;
    assert!(
        matches!(ended, Err(WriterError::NotAStepInput(_))),
        "{ended:?}"
    );
    assert_eq!(
        world.dump().await,
        leased,
        "a prepare's own end is no step input"
    );
}

/// A human call with an assignment before it.
const HUMAN: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: h
      - call: a
        as: last
"#;

#[tokio::test]
async fn an_answer_before_the_before_hooks_finish_is_refused() {
    let mut world = World::start(HUMAN).await;
    world.finish("a", "done").await;
    let item = world.item().await;
    let human = item
        .jobs
        .iter()
        .find(|job| job.kind == Kind::Interaction(InteractionKind::HumanCall))
        .expect("the human call is inserted")
        .id
        .clone();
    let interaction = world.interaction_of(&human).await;
    assert_eq!(
        world
            .count(
                "interactions",
                &format!(
                    "job_id = {} AND run_id = '{}' AND call_path = 'p/h'",
                    human.0, world.run.0
                )
            )
            .await,
        1,
        "the human call's record names the run and the call path"
    );
    let before = world.dump().await;
    let refused = world
        .write(Finish::Answer {
            interaction: interaction.clone(),
            answer: answer("approve"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
        })
        .await
        .expect("the writer answers");
    assert!(matches!(refused, Written::Refused(_)), "{refused:?}");
    assert_eq!(
        world.dump().await,
        before,
        "a refused answer changes nothing"
    );
    let assign = world.ready_one("h").await;
    assert_eq!(assign.kind, Kind::Job(JobKind::BuiltinCall));
    let fence = world.lease(&assign.id).await;
    world
        .write(Finish::Leased {
            job: assign.id.clone(),
            fence,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the assignment ends");
    let accepted = world
        .write(Finish::Answer {
            interaction,
            answer: answer("approve"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
        })
        .await
        .expect("the writer answers");
    assert!(
        matches!(accepted, Written::Committed { .. }),
        "{accepted:?}"
    );
    assert!(
        world.job(&human).await.is_none(),
        "the answer ends the human call"
    );
    assert_eq!(
        world
            .count(
                "run_results",
                &format!(
                    "call_path = 'p/h' AND outcome = 'approve' AND job_id = {} AND attempt IS NULL",
                    human.0
                )
            )
            .await,
        1,
        "the answer's result has its job and no attempt"
    );
    world.ready_one("last").await;
}

/// A human call with an assignment, then `[escalate, stop]`.
const HAND_OVER: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: h
      - call: a
        as: last
        outcome: { done: [escalate, stop] }
"#;

#[tokio::test]
async fn a_stop_after_escalate_hands_every_resource_to_the_escalation() {
    let mut world = World::start(HAND_OVER).await;
    let a = world.ready_one("a").await;
    let fence = world.lease(&a.id).await;
    world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence,
            end: JobResult::Outcome {
                outcome: Outcome::parse("done").expect("an outcome"),
                outputs: Vec::new(),
                facts: Vec::new(),
                made: vec![NewResource {
                    effect: "ticket".to_owned(),
                    resource: json!({ "ticket": 1 }),
                    owner: Owner::WorkItem,
                }],
            },
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("a ends");
    let assign = world.ready_one("h").await;
    let fence = world.lease(&assign.id).await;
    world
        .write(Finish::Leased {
            job: assign.id.clone(),
            fence,
            end: JobResult::Outcome {
                outcome: Outcome::parse("done").expect("an outcome"),
                outputs: Vec::new(),
                facts: Vec::new(),
                made: vec![NewResource {
                    effect: "assign".to_owned(),
                    resource: json!({ "login": "ann" }),
                    owner: Owner::WorkItem,
                }],
            },
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the assignment ends");
    assert_eq!(
        world.count("run_resources", "true").await,
        2,
        "the assignment is recorded"
    );
    let human = world
        .item()
        .await
        .jobs
        .iter()
        .find(|job| job.kind == Kind::Interaction(InteractionKind::HumanCall))
        .expect("the human call is live")
        .id
        .clone();
    let interaction = world.interaction_of(&human).await;
    world
        .write(Finish::Answer {
            interaction,
            answer: answer("approve"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
        })
        .await
        .expect("the answer is written");
    // The assignment's rewind runs once the human call has ended, and retires its row.
    world.finish("h", "done").await;
    assert_eq!(world.count("run_resources", "effect = 'assign'").await, 0);
    world.finish("last", "done").await;
    let escalate = world.ready_one("last").await;
    assert_eq!(
        escalate.kind,
        Kind::Job(JobKind::BuiltinCall),
        "escalate is a built-in"
    );
    let escalation = open_escalation(&world.queue).await;
    let fence = world.lease(&escalate.id).await;
    let written = world
        .write(Finish::Leased {
            job: escalate.id.clone(),
            fence,
            end: JobResult::Outcome {
                outcome: Outcome::parse("done").expect("an outcome"),
                outputs: Vec::new(),
                facts: vec![ReportedFact::Escalated(escalation.clone())],
                made: Vec::new(),
            },
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the stop is written");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    let item = world.item().await;
    assert_eq!(
        world
            .count(
                "run_resources",
                &format!(
                    "NOT (owner_kind = 'interaction' AND owner_interaction = {})",
                    escalation.0
                )
            )
            .await,
        0,
        "the escalation owns every resource"
    );
    assert_eq!(world.count("run_resources", "true").await, 1);
    assert!(
        !item
            .jobs
            .iter()
            .any(|job| super::convert::is_call(job.kind)),
        "no rewind job is planned for what the escalation owns"
    );
    let release = item.release.clone().expect("release is live");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release && edge.blocker == escalation),
        "the escalation blocks release"
    );
    let ended = world.run_row().await;
    assert!(ended.ended_at.is_some(), "the stop ends the run");
    assert_eq!(ended.ended_by, Some(EndedBy::Engine));
    let interaction = world.interaction_of(&escalation).await;
    let before = world.dump().await;
    let written = world
        .write(Finish::Answer {
            interaction,
            answer: answer("continue"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
        })
        .await;
    assert_eq!(written.ok(), Some(Written::NoActiveRun));
    assert_eq!(
        world.dump().await,
        before,
        "an answer after the run has ended changes nothing"
    );
}

/// The console session of the grant tests.
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

#[tokio::test]
async fn continue_for_grants_the_next_call_in_the_same_commit() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let fence = world.lease_to(&a.id, &format!("session:{SESSION}")).await;
    let written = world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for: Some(ContinueFor {
                session: ConsoleSessionId(SESSION.to_owned()),
                lease: Duration::from_secs(60),
                retries: super::harness_test::retries(),
                liveness: Duration::from_secs(60),
            }),
        })
        .await
        .expect("the write commits");
    let Written::Committed {
        jobs,
        completed: Some(completed),
        ..
    } = written
    else {
        panic!("no grants: {written:?}");
    };
    let granted: Vec<_> = completed
        .continued
        .iter()
        .map(|taken| taken.job.id.clone())
        .collect();
    assert_eq!(
        granted, jobs,
        "the next call is granted to the session in the same commit"
    );
    let b = world.job(&jobs[0]).await.expect("b is live");
    assert_eq!(
        b.lease.map(|lease| lease.holder),
        Some(Holder::Session(ConsoleSessionId(SESSION.to_owned())))
    );
}

#[tokio::test]
async fn an_observed_end_records_a_result_without_an_attempt() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let written = world
        .write(Finish::Observed {
            job: a.id.clone(),
            result: super::harness_test::outcome_of("done"),
        })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert_eq!(
        world
            .count(
                "run_results",
                &format!(
                    "job_id = {} AND attempt IS NULL AND outcome = 'done'",
                    a.id.0
                )
            )
            .await,
        1
    );
    world.ready_one("b").await;
}

#[tokio::test]
async fn a_timeout_step_that_is_not_due_is_refused() {
    let mut world = World::start(HUMAN).await;
    world.finish("a", "done").await;
    let human = world
        .item()
        .await
        .jobs
        .iter()
        .find(|job| job.kind == Kind::Interaction(InteractionKind::HumanCall))
        .expect("the human call is live")
        .id
        .clone();
    let before = world.dump().await;
    let refused = world
        .write(Finish::Timeout {
            job: human,
            step: 0,
        })
        .await;
    assert!(
        matches!(refused, Err(WriterError::NotDue { .. })),
        "{refused:?}"
    );
    assert_eq!(world.dump().await, before);
}

#[tokio::test]
async fn a_lost_home_clears_the_home_and_prepares_again() {
    let mut world = World::start(TWO).await;
    // The call waits for its home, holding no lease.
    let a = world.ready_one("a").await;
    let written = world
        .write(Finish::HomeLost { job: a.id.clone() })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    let run = world.run_row().await;
    assert_eq!(run.run.home_runner, None, "the home runner is cleared");
    assert_eq!(run.ended_at, None, "the run goes on");
    let prepare = world.item().await.prepare.expect("a new prepare");
    let prepare = world.job(&prepare).await.expect("the prepare is live");
    assert_eq!(
        prepare.payload,
        json!({ "from": { "bases": {} } }),
        "before any push a failover prepares from the pinned bases, none here"
    );
}

#[tokio::test]
async fn a_suspended_job_waits_for_its_own_request() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let fence = world.lease(&a.id).await;
    // The attempt's own request opens an `answer` interaction and its edge before it suspends.
    let request = super::harness_test::insert(
        &world.queue,
        mintswarm_proto::job::interaction::RecordedJob {
            job: super::harness_test::item_job(
                Kind::Interaction(InteractionKind::Answer),
                mintswarm_proto::job::v1::Executor::Interactive,
                json!({}),
            ),
            record: Some(mintswarm_proto::job::interaction::NewInteraction {
                subject: json!({ "question": "which?" }),
                ..Default::default()
            }),
        },
    )
    .await;
    let tx = world
        .queue
        .begin_locked()
        .await
        .expect("the transaction begins");
    let linked = crate::queue::PgJobQueue::link_in(
        &tx,
        &mintswarm_proto::job::queue::Edge {
            blocked: a.id.clone(),
            blocker: request.clone(),
            reason: mintswarm_proto::job::v1::BlockReason::Interaction,
        },
    )
    .await;
    tx.finish(linked)
        .await
        .expect("the request's edge is written");
    let written = world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence: fence.clone(),
            end: JobResult::Suspended,
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the suspension is written");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    let item = world.item().await;
    let stored = world.job(&a.id).await.expect("the suspended job stays");
    assert_eq!(stored.lease, None, "it is stored without a lease");
    let blockers: Vec<_> = item
        .edges
        .iter()
        .filter(|edge| edge.blocked == a.id)
        .map(|edge| edge.blocker.clone())
        .collect();
    assert_eq!(
        blockers,
        vec![request.clone()],
        "only its request blocks it"
    );
    let release = item.release.clone().expect("release is live");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release && edge.blocker == a.id),
        "it blocks release"
    );
    let interaction = world.interaction_of(&request).await;
    let answered = world
        .write(Finish::Answer {
            interaction,
            answer: answer("first"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
        })
        .await
        .expect("the answer is written");
    assert!(
        matches!(answered, Written::Committed { .. }),
        "{answered:?}"
    );
    let ready = world.ready_one("a").await;
    assert_eq!(ready.id, a.id, "the same job is ready again");
    assert_eq!(ready.payload, stored.payload, "with the same bindings");
    assert_eq!(ready.attempts, stored.attempts, "and the same attempts");
    // A claim by its runner takes its next attempt.
    use mintswarm_proto::job::queue::{JobQueue, TakeFilter};
    world.register_runner().await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = 'runner-1', assigned_at = now() \
             WHERE id = $1",
            &[&a.id.0.parse::<i64>().expect("an id")],
        )
        .await
        .expect("the job is assigned");
    let runner = mintswarm_domain::ids::RunnerId("runner-1".to_owned());
    let taken = world
        .queue
        .take(
            TakeFilter {
                executor: ready.executor,
                runner: Some(runner.clone()),
                kinds: None,
                limit: 1,
                retries: Default::default(),
            },
            Holder::Runner(runner),
            Duration::from_secs(60),
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1, "the job is claimed");
    assert_eq!(taken[0].job.id, a.id);
    assert_ne!(
        taken[0].fence.attempt, fence.attempt,
        "a new attempt starts"
    );
    assert!(
        taken[0].fence.lease_epoch > fence.lease_epoch,
        "under a newer lease"
    );
    assert_eq!(
        taken[0].job.attempts, stored.attempts,
        "the suspended attempt charged nothing"
    );
}

#[tokio::test]
async fn the_dangling_owner_guard_rolls_back() {
    use mintswarm_domain::engine::{Deletion, DeletionReason, JobRef, Plan};

    let mut world = World::start(TWO).await;
    let interaction = super::harness_test::insert(
        &world.queue,
        mintswarm_proto::job::interaction::RecordedJob {
            job: super::harness_test::item_job(
                Kind::Interaction(InteractionKind::Answer),
                mintswarm_proto::job::v1::Executor::Interactive,
                json!({}),
            ),
            record: Some(mintswarm_proto::job::interaction::NewInteraction {
                subject: json!({}),
                ..Default::default()
            }),
        },
    )
    .await;
    let owned = interaction.clone();
    let recorded = world
        .write_plan(
            move |_, _| Plan {
                resources: vec![NewResource {
                    effect: "assign".to_owned(),
                    resource: json!({ "login": "ann" }),
                    owner: Owner::Interaction(JobRef::Live(owned)),
                }],
                ..Plan::default()
            },
            super::resolve::Finished::default(),
            super::apply::EndOf::Nothing,
        )
        .await
        .expect("the resource is recorded");
    assert!(
        matches!(recorded, Written::Committed { .. }),
        "{recorded:?}"
    );
    let before = world.dump().await;
    let deleted = interaction.clone();
    let refused = world
        .write_plan(
            move |_, _| Plan {
                deletions: vec![Deletion {
                    job: deleted,
                    reason: DeletionReason::Withdrawn,
                }],
                ..Plan::default()
            },
            super::resolve::Finished::default(),
            super::apply::EndOf::Nothing,
        )
        .await;
    assert!(
        matches!(refused, Err(WriterError::DanglingOwner(_))),
        "{refused:?}"
    );
    assert_eq!(
        world.dump().await,
        before,
        "nothing of the refused write is committed"
    );
}

#[tokio::test]
async fn a_write_set_under_an_earlier_grants_fence_changes_nothing() {
    use mintswarm_domain::engine::{Closing, RunEnding};

    let world = World::start(TWO).await;
    let fence = world.fence().await;
    let stale = crate::runs::RunFence {
        epoch: LeaseEpoch(fence.epoch.0 - 1),
        ..fence.clone()
    };
    let writes = || {
        vec![
            super::resolve::Write::Closing {
                closing: Closing {
                    ending: RunEnding::Stopped,
                    heir: None,
                    worktree_lost: false,
                },
            },
            super::resolve::Write::Close {
                ending: RunEnding::Stopped,
                clear_home: true,
            },
        ]
    };
    let before = world.dump().await;
    let refused = world
        .writer
        .apply_set(
            &super::harness_test::project(),
            &super::harness_test::issue(),
            &stale,
            writes(),
        )
        .await;
    assert!(
        matches!(
            refused,
            Err(WriterError::Runs(crate::runs::PgRunsError::Fenced))
        ),
        "{refused:?}"
    );
    assert_eq!(
        world.dump().await,
        before,
        "a stale run fence changes nothing"
    );
    // The same writes under the current fence commit, so only the fence refused them.
    let written = world
        .writer
        .apply_set(
            &super::harness_test::project(),
            &super::harness_test::issue(),
            &fence,
            writes(),
        )
        .await;
    assert!(
        matches!(written, Ok(Written::Committed { .. })),
        "{written:?}"
    );
    assert!(world.run_row().await.ended_at.is_some());
}

#[tokio::test]
async fn a_suspension_whose_set_was_answered_is_ready_at_once() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let fence = world.lease(&a.id).await;
    let request =
        super::harness_test::open_request(&world.queue, &a.id, &json!({ "question": "which?" }))
            .await;
    let interaction = world.interaction_of(&request).await;
    let answered = world.answer(interaction, "first", Vec::new()).await;
    assert!(
        matches!(answered, Written::Committed { .. }),
        "{answered:?}"
    );
    let written = world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence,
            end: JobResult::Suspended,
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the suspension is written");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    let ready = world.ready_one("a").await;
    assert_eq!(ready.id, a.id, "the same job is ready at once");
    assert_eq!(ready.lease, None);
}

/// A call with two `before` hooks, whose failure is skipped.
const BATCH: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  k1:
    impl: { kind: agent, agent: coder }
  k2:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        before: [k1, k2]
        on_status: { failed: [skip] }
      - call: a
        as: last
"#;

#[tokio::test]
async fn a_failed_first_hook_deletes_the_hooks_behind_it() {
    let mut world = World::start(BATCH).await;
    let k1 = world
        .ready_path("p/a/k1")
        .await
        .expect("the first hook is ready");
    let k2 = world
        .live_path("p/a/k2")
        .await
        .expect("the second hook is planned");
    let own = world
        .live_path("p/a")
        .await
        .expect("the call's own job is planned");
    let written = world
        .end_leased(
            &k1.id,
            JobResult::Status(mintswarm_domain::pipeline::StatusKey::Failed),
        )
        .await;
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert!(
        world.job(&k2.id).await.is_none(),
        "the hook behind it goes in the same commit"
    );
    assert!(
        world.job(&own.id).await.is_none(),
        "and so does the call's own job"
    );
    assert_eq!(
        world
            .count("run_results", "call_path = 'p/a/k1' AND status = 'failed'")
            .await,
        1,
        "the failure is recorded in that commit"
    );
    assert!(
        world.ready_path("p/last").await.is_some(),
        "the skip goes on"
    );
}

/// A handler that runs a call, then passes the status up.
const PASSES_UP: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
  x:
    impl: { kind: agent, agent: coder }
  seq:
    impl: { kind: sequence, calls: [{ call: w }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: seq
        on_status: { failed: [x] }
"#;

#[tokio::test]
async fn an_uncaught_status_after_a_handler_hands_over() {
    let script = super::harness_test::Script::default()
        .makes("p/a", "ticket")
        .status("p/seq/w", 1, mintswarm_domain::pipeline::StatusKey::Failed);
    let mut world = World::start(PASSES_UP).await;
    assert_eq!(world.drive(&script, None).await, None);
    assert_eq!(
        world
            .count(
                "run_results",
                "place::text LIKE '%site_status%' AND status = 'ok'"
            )
            .await,
        1,
        "the handler ran its call"
    );
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1, "the uncaught status escalates");
    assert_eq!(world.count("run_resources", "true").await, 1);
    assert_eq!(
        world
            .count(
                "run_resources",
                &format!(
                    "owner_kind = 'interaction' AND owner_interaction = {}",
                    escalations[0].0
                )
            )
            .await,
        1,
        "the escalation owns every resource"
    );
    assert!(
        !world
            .item()
            .await
            .jobs
            .iter()
            .any(|job| super::convert::is_call(job.kind)),
        "no rewind job is planned"
    );
}

/// A chain of `escalate`, a call and `stop`.
const ESCALATE_CALL_STOP: &str = r#"
actions:
  c:
    impl: { kind: agent, agent: coder }
  x:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: c
        outcome: { done: [escalate, x, stop] }
"#;

#[tokio::test]
async fn an_escalation_answered_before_its_stop_hands_over_to_a_new_one() {
    let script = super::harness_test::Script::default().makes("p/c", "ticket");
    let mut world = World::start(ESCALATE_CALL_STOP).await;
    let x = world
        .drive(&script, Some("p/c/x"))
        .await
        .expect("x is ready");
    let first = world.escalations().await;
    assert_eq!(first.len(), 1, "escalate has opened one");
    let answered = world.answer_escalation(&first[0], "continue").await;
    assert!(
        matches!(answered, Written::Committed { .. }),
        "{answered:?}"
    );
    let stopped = world
        .end_leased(&x.id, super::harness_test::outcome_of("done"))
        .await;
    assert!(matches!(stopped, Written::Committed { .. }), "{stopped:?}");
    let escalations = world.escalations().await;
    let new: Vec<_> = escalations
        .iter()
        .filter(|job| !first.contains(job))
        .collect();
    assert_eq!(
        new.len(),
        1,
        "the stop raises a new escalation: {escalations:?}"
    );
    let subject: String = world
        .admin
        .query_one(
            "SELECT subject::text FROM mintswarm.interactions WHERE job_id = $1",
            &[&new[0].0.parse::<i64>().expect("an id")],
        )
        .await
        .expect("the escalation has a record")
        .get(0);
    let subject: serde_json::Value = serde_json::from_str(&subject).expect("the subject is JSON");
    assert!(
        subject["engine_cause"].get("handed_over").is_some()
            || subject["engine_cause"] == json!("handed_over"),
        "{subject}"
    );
    assert_eq!(
        world
            .count(
                "run_resources",
                &format!(
                    "NOT (owner_kind = 'interaction' AND owner_interaction = {})",
                    new[0].0
                )
            )
            .await,
        0,
        "the new escalation owns every resource in the commit of the stop"
    );
    assert_eq!(world.count("run_resources", "true").await, 1);
}

/// `a`, then `b` behind its `before` hook `k`: the next batch's first job blocks the second.
const HOOKED_NEXT: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  k:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: a
        as: b
        before: [k]
"#;

/// Ends `a` as the session's job, with `continue_for` when `continued`, and gives what was
/// granted and the batch's jobs, `k` then `b`.
async fn end_as_session(world: &mut World, continued: bool) -> (Vec<JobId>, JobId, JobId) {
    let a = world.ready_one("a").await;
    let fence = world.lease_to(&a.id, &format!("session:{SESSION}")).await;
    let continue_for = continued.then(|| ContinueFor {
        session: ConsoleSessionId(SESSION.to_owned()),
        lease: Duration::from_secs(60),
        retries: super::harness_test::retries(),
        liveness: Duration::from_secs(60),
    });
    let written = world
        .write(Finish::Leased {
            job: a.id.clone(),
            fence,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for,
        })
        .await
        .expect("the write commits");
    let Written::Committed { completed, .. } = written else {
        panic!("not committed: {written:?}");
    };
    let granted = completed
        .map(|completed| {
            completed
                .continued
                .iter()
                .map(|taken| taken.job.id.clone())
                .collect()
        })
        .unwrap_or_default();
    let k = world.live_path("p/b/k").await.expect("the hook is planned");
    let b = world.live_path("p/b").await.expect("the call is planned");
    (granted, k.id, b.id)
}

#[tokio::test]
async fn continue_for_grants_only_the_first_job_of_the_next_batch() {
    let mut world = World::start(HOOKED_NEXT).await;
    let (granted, k, b) = end_as_session(&mut world, true).await;
    assert_eq!(
        granted,
        vec![k.clone()],
        "only the batch's first job is granted"
    );
    let session = Some(Holder::Session(ConsoleSessionId(SESSION.to_owned())));
    assert_eq!(
        world
            .job(&k)
            .await
            .and_then(|job| job.lease)
            .map(|lease| lease.holder),
        session
    );
    assert_eq!(
        world.job(&b).await.and_then(|job| job.lease),
        None,
        "the job it blocks is not granted"
    );
}

#[tokio::test]
async fn continue_for_grants_nothing_that_a_live_runner_fits() {
    let mut world = World::start(HOOKED_NEXT).await;
    world.register_runner().await;
    let (granted, k, b) = end_as_session(&mut world, true).await;
    assert!(
        granted.is_empty(),
        "a live runner fits the job: {granted:?}"
    );
    assert_eq!(world.job(&k).await.and_then(|job| job.lease), None);
    assert_eq!(world.job(&b).await.and_then(|job| job.lease), None);
}

#[tokio::test]
async fn without_continue_for_nothing_is_granted() {
    let mut world = World::start(HOOKED_NEXT).await;
    let (granted, k, b) = end_as_session(&mut world, false).await;
    assert!(granted.is_empty(), "{granted:?}");
    assert_eq!(world.job(&k).await.and_then(|job| job.lease), None);
    assert_eq!(world.job(&b).await.and_then(|job| job.lease), None);
}

#[tokio::test]
async fn an_answer_to_another_items_interaction_is_refused() {
    let mut world = World::start(TWO).await;
    let escalation = open_escalation(&world.queue).await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.interactions SET issue = issue + 1 WHERE job_id = $1",
            &[&escalation.0.parse::<i64>().expect("an id")],
        )
        .await
        .expect("the record names another item");
    let interaction = world.interaction_of(&escalation).await;
    let before = world.dump().await;
    let refused = world
        .write(Finish::Answer {
            interaction,
            answer: answer("continue"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
        })
        .await;
    assert!(
        matches!(refused, Err(WriterError::OtherItem(_))),
        "{refused:?}"
    );
    assert_eq!(world.dump().await, before);
}

#[tokio::test]
async fn an_exhausted_prepare_is_kept_behind_its_escalation() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let lost = world
        .write(Finish::HomeLost { job: a.id.clone() })
        .await
        .expect("the failover is written");
    assert!(matches!(lost, Written::Committed { .. }), "{lost:?}");
    let prepare = world.item().await.prepare.expect("the failover prepares");
    let spent = world
        .write(Finish::Exhausted {
            job: prepare.clone(),
        })
        .await
        .expect("the spent prepare is written");
    assert!(matches!(spent, Written::Committed { .. }), "{spent:?}");
    let item = world.item().await;
    assert_eq!(item.prepare.as_ref(), Some(&prepare), "the prepare is kept");
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1, "the spent prepare escalates");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == prepare && edge.blocker == escalations[0]),
        "the prepare waits behind its escalation"
    );
}

#[tokio::test]
async fn a_dangling_row_from_elsewhere_does_not_block_the_item() {
    let world = World::start(TWO).await;
    // A row that names a job this commit does not remove, and that is not live either.
    world
        .admin
        .execute(
            "INSERT INTO mintswarm.run_resources \
             (resource_id, project_id, issue, run_id, effect, resource, owner_kind, \
              owner_interaction, created_at) \
             VALUES (gen_random_uuid(), 'p', 7, $1, 'assign', '{}'::jsonb, 'interaction', \
                     999999, now())",
            &[&world.run.0],
        )
        .await
        .expect("the row is planted");
    let a = world.ready_one("a").await;
    let fence = world.lease(&a.id).await;
    // Written past the harness, whose check after the commit would see the planted row.
    let written = world
        .writer
        .write(
            &super::harness_test::project(),
            &super::harness_test::issue(),
            Finish::Leased {
                job: a.id.clone(),
                fence,
                end: super::harness_test::outcome_of("done"),
                usage: json!({}),
                continue_for: None,
            },
        )
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert!(world.ready_path("p/b").await.is_some(), "the run goes on");
}

#[tokio::test]
async fn a_failover_that_closes_the_run_clears_the_home_and_ends_it() {
    let mut world = World::start(TWO).await;
    let mut waiting = world.ready_one("a").await.id;
    for loss in 1..=mintswarm_domain::queue::ATTEMPT_CAP {
        if let Some(job) = world.live_path("p/a").await {
            waiting = job.id;
        }
        let lost = world
            .write(Finish::HomeLost {
                job: waiting.clone(),
            })
            .await
            .unwrap_or_else(|error| panic!("loss {loss}: {error:?}"));
        assert!(matches!(lost, Written::Committed { .. }), "{lost:?}");
        if loss < mintswarm_domain::queue::ATTEMPT_CAP {
            world.end_prepare().await;
        }
    }
    let run = world.run_row().await;
    assert!(run.ended_at.is_some(), "the uncaught failed ends the run");
    assert_eq!(run.outcome.as_deref(), Some("failed"));
    assert_eq!(run.ended_by, Some(EndedBy::Engine));
    assert_eq!(run.run.home_runner, None, "the home is cleared");
    assert_eq!(
        world.count("work_item_owner", "run_id IS NOT NULL").await,
        0
    );
    assert_eq!(world.item().await.prepare, None, "no prepare is left");
}

/// `a`'s `done` falls off the end, `bad` exits as `failed`, and `halt` stops.
const ENDINGS: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, bad, halt]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        outcome: { bad: [{ exit: failed }], halt: [stop] }
"#;

#[tokio::test]
async fn a_root_exit_ends_by_exit_and_the_engine_endings_by_engine() {
    for (outcome, ended, by) in [
        ("done", "done", EndedBy::Exit),
        ("bad", "failed", EndedBy::Exit),
        ("halt", "stopped", EndedBy::Engine),
    ] {
        let mut world = World::start(ENDINGS).await;
        world.finish("a", outcome).await;
        if outcome == "halt" {
            // A stop closes through the cancel path.
            let cancel = world
                .live_of(Kind::Job(JobKind::CancelPath))
                .await
                .pop()
                .expect("the cancel path follows");
            world
                .end_leased(&cancel.id, super::harness_test::outcome_of("done"))
                .await;
        }
        let run = world.run_row().await;
        assert!(run.ended_at.is_some(), "{outcome}");
        assert_eq!(run.outcome.as_deref(), Some(ended), "{outcome}");
        assert_eq!(run.ended_by, Some(by), "{outcome}");
    }
}

/// Each kind of call in a row: an agent that declares `edit`, a command, the runner built-ins
/// `commit` and `index_corpus`, a read-only agent, the plane built-in `mark_pr_ready`, and a
/// human call.
const KINDS: &str = r#"
actions:
  ed:
    impl: { kind: agent, agent: editor }
  cmd:
    impl: { kind: command, argv: ["true"], exit_codes: { 0: done } }
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: ed
      - call: cmd
      - call: commit
      - call: index_corpus
      - call: a
      - call: mark_pr_ready
      - call: h
"#;

/// The run the job `job` is bound to, if any.
async fn bound_run(world: &World, job: &JobId) -> Option<uuid::Uuid> {
    let key: i64 = job.0.parse().expect("a decimal id");
    world
        .admin
        .query_one(
            "SELECT bound_run FROM mintswarm.jobs WHERE id = $1",
            &[&key],
        )
        .await
        .expect("the job is stored")
        .get(0)
}

#[tokio::test]
async fn the_writer_binds_the_jobs_that_must_stay_on_the_home() {
    let mut world = World::start(KINDS).await;
    let run = world.run.0;
    for (site, bound) in [
        ("ed", true),
        ("cmd", true),
        ("commit", true),
        ("index_corpus", true),
        ("a", false),
        ("mark_pr_ready", false),
    ] {
        let job = world.ready_one(site).await;
        let want = bound.then_some(run);
        assert_eq!(bound_run(&world, &job.id).await, want, "{site}");
        world.finish(site, "done").await;
    }
    let human = world
        .live_of(Kind::Interaction(InteractionKind::HumanCall))
        .await
        .pop()
        .expect("the human call is planned");
    assert_eq!(bound_run(&world, &human.id).await, None, "the human call");
}

#[tokio::test]
async fn a_failovers_prepare_is_bound_to_the_run() {
    let mut world = World::start(TWO).await;
    let a = world.ready_one("a").await;
    let written = world
        .write(Finish::HomeLost { job: a.id.clone() })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert_eq!(world.run_row().await.run.home_runner, None);
    let prepare = world.item().await.prepare.expect("a new prepare");
    assert_eq!(
        bound_run(&world, &prepare).await,
        Some(world.run.0),
        "the failover's prepare is the open run's"
    );
}

/// `a` can rematch, by its outcome `again` or by a `failed` status, which a failover that
/// runs out of attempts gives.
const REMATCH: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        outcome: { again: [rematch] }
        on_status: { failed: [rematch] }
"#;

#[tokio::test]
async fn a_rematchs_prepare_is_stored_unbound() {
    let mut world = World::start(REMATCH).await;
    world.finish("a", "again").await;
    let run = world.run_row().await;
    assert_eq!(run.outcome.as_deref(), Some("rematched"));
    let prepare = world
        .item()
        .await
        .prepare
        .expect("the rematch prepares again");
    assert_eq!(
        bound_run(&world, &prepare).await,
        None,
        "the closing plan's prepare is the next run's"
    );
}

#[tokio::test]
async fn a_failover_that_rematches_stores_its_prepare_unbound() {
    let mut world = World::start(REMATCH).await;
    let mut waiting = world.ready_one("a").await.id;
    for loss in 1..=mintswarm_domain::queue::ATTEMPT_CAP {
        if let Some(job) = world.live_path("p/a").await {
            waiting = job.id;
        }
        let lost = world
            .write(Finish::HomeLost {
                job: waiting.clone(),
            })
            .await
            .unwrap_or_else(|error| panic!("loss {loss}: {error:?}"));
        assert!(matches!(lost, Written::Committed { .. }), "{lost:?}");
        if loss < mintswarm_domain::queue::ATTEMPT_CAP {
            let prepare = world
                .item()
                .await
                .prepare
                .expect("a failover prepares again");
            assert_eq!(
                bound_run(&world, &prepare).await,
                Some(world.run.0),
                "loss {loss}: a failover that keeps the run open binds its prepare"
            );
            world.end_prepare().await;
        }
    }
    let run = world.run_row().await;
    assert_eq!(run.outcome.as_deref(), Some("rematched"));
    assert_eq!(run.run.home_runner, None, "the failover cleared the home");
    let prepare = world
        .item()
        .await
        .prepare
        .expect("the rematch prepares again");
    assert_eq!(
        bound_run(&world, &prepare).await,
        None,
        "the closing plan's prepare is the next run's"
    );
}
