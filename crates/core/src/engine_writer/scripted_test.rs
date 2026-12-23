//! Whole runs driven through the writer on Postgres: the two runs of the engine step's
//! criterion 12, straight and with the writer dropped and built again while the frame of `fix` is
//! active. The harness checks after every commit that `release` is not ready while the run is
//! active and that no resource names a job that is gone.

use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::{InteractionKind, JobKind};
use serde_json::json;

use super::harness_test::World;
use super::{Finish, Written};
use crate::runs::EndedBy;

/// The engine step's criterion 12: `x: [fix, { restart: a }]` and `y: [fix, stop]`, where `fix`
/// is a sequence.
const FIX: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  c:
    impl: { kind: agent, agent: coder }
    outcomes: [x, y]
  w:
    impl: { kind: agent, agent: coder }
  fix:
    impl: { kind: sequence, calls: [{ call: w }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: c, max: 3, exceeded: [skip] }]
      - call: c
        outcome: { x: [fix, { restart: a }], y: [fix, stop] }
"#;

/// What a run leaves that does not depend on its ids: the run's row, its frames, its results and
/// the item's live jobs.
async fn outcome(world: &World) -> Vec<String> {
    let mut rows = Vec::new();
    for query in [
        "SELECT status || ' ' || coalesce(outcome, '-') || ' ' || coalesce(ended_by, '-') \
         || ' ' || coalesce(closing::text, '-') FROM mintswarm.pipeline_runs",
        "SELECT call_path || ' ' || position || ' ' || pass || ' ' || status || ' ' \
         || coalesce(held_resets::text, '-') FROM mintswarm.run_frames ORDER BY 1",
        "SELECT call_path || ' ' || pass || ' ' || status || ' ' || coalesce(outcome, '-') \
         || ' ' || late FROM mintswarm.run_results ORDER BY recorded_at, result_id",
        "SELECT kind || ' ' || status FROM mintswarm.jobs ORDER BY kind, status",
    ] {
        for row in world
            .admin
            .query(query, &[])
            .await
            .unwrap_or_else(|error| panic!("{query}: {error}"))
        {
            rows.push(row.get::<_, String>(0));
        }
    }
    rows
}

/// Ends the cancel path's job through the writer.
async fn end_cancel_path(world: &mut World) {
    let item = world.item().await;
    let job = item
        .jobs
        .iter()
        .find(|job| job.kind == Kind::Job(JobKind::CancelPath))
        .expect("the cancel path's job is live")
        .id
        .clone();
    let fence = world.lease(&job).await;
    let written = world
        .write(Finish::Leased {
            job,
            fence,
            end: super::harness_test::outcome_of("done"),
            usage: json!({}),
            continue_for: None,
        })
        .await
        .expect("the cancel path ends");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
}

/// Drives the run of [`FIX`] whose `c` answers `outcomes` in turn, rebuilding the writer while
/// the frame of `fix` is active when `rebuild` holds.
async fn drive(outcomes: &[&str], rebuild: bool) -> Vec<String> {
    let mut world = World::start(FIX).await;
    for c in outcomes {
        world.finish("a", "done").await;
        world.finish("c", c).await;
        assert_eq!(
            world
                .count(
                    "run_frames",
                    "parent_frame IS NOT NULL AND status = 'active'"
                )
                .await,
            1,
            "the frame of fix is active"
        );
        if rebuild {
            world.rebuild().await;
        }
        world.finish("w", "done").await;
    }
    assert!(
        world.run_row().await.ended_at.is_none(),
        "the stop goes through the cancel path"
    );
    end_cancel_path(&mut world).await;
    let ended = world.run_row().await;
    assert!(ended.ended_at.is_some(), "the run has ended");
    assert_eq!(
        ended.ended_by,
        Some(EndedBy::Engine),
        "a stop ends the run by the engine"
    );
    let item = world.item().await;
    let release = item.release.clone().expect("release is live");
    let cancelled: Vec<_> = item
        .jobs
        .iter()
        .filter(|job| job.kind == Kind::Interaction(InteractionKind::Cancelled))
        .collect();
    assert_eq!(
        cancelled.len(),
        1,
        "the cancel path leaves one cancelled interaction"
    );
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release && edge.blocker == cancelled[0].id),
        "the cancelled interaction blocks release after the run has ended"
    );
    let after = world.dump().await;
    let written = world
        .write(Finish::Refused {
            job: cancelled[0].id.clone(),
        })
        .await;
    assert_eq!(written.ok(), Some(Written::NoActiveRun));
    assert_eq!(
        world.dump().await,
        after,
        "a write after the run has ended changes nothing"
    );
    outcome(&world).await
}

#[tokio::test]
async fn step_12_ends_the_same_across_a_rebuild() {
    for outcomes in [&["y"][..], &["x", "y"][..]] {
        let straight = drive(outcomes, false).await;
        let rebuilt = drive(outcomes, true).await;
        assert_eq!(straight, rebuilt, "the run of {outcomes:?} ends the same");
    }
}
