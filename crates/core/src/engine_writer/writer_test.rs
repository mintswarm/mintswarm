//! The writer on Postgres, through the harness of `harness_test.rs`: what one write commits
//! together, what a refused or stale write leaves, how a run closes, what a spent job routes,
//! what an unreadable review does, and what the writer refuses outside a call.

use mintswarm_domain::engine::JobResult;
use mintswarm_domain::ids::{AttemptId, Fence, LeaseEpoch};
use mintswarm_domain::pipeline::load::Sha256;
use mintswarm_domain::pipeline::{Name, Outcome};
use serde_json::json;

use super::harness_test::World;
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
