//! Whole runs driven through the writer on Postgres: the two runs of the engine step's
//! criterion 12, straight and with the writer dropped and built again while the frame of `fix` is
//! active. The harness checks after every commit that `release` is not ready while the run is
//! active and that no resource names a job that is gone.

use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::{InteractionKind, JobKind};
use serde_json::json;

use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::pipeline::StatusKey;

use super::harness_test::{Script, World};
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
    let interaction = world.interaction_of(&cancelled[0].id).await;
    let after = world.dump().await;
    let written = world
        .write(Finish::Answer {
            interaction,
            answer: super::harness_test::answer("resume"),
            ending: InteractionEnding::Answered,
            outputs: Vec::new(),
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

/// `body` makes three resources and three plans, one in a sequence that leaves before the frame
/// ends; its last call can fail, which restarts the run at `a` and abandons `body`'s frame.
const ABANDON: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  m:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
  inner:
    impl: { kind: sequence, calls: [{ call: m, as: mi }] }
  body:
    impl:
      kind: sequence
      calls:
        - call: m
          as: m1
        - call: inner
        - call: m
          as: m2
        - call: a
          as: last
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: body, max: 3, exceeded: [stop] }]
      - call: body
        on_status: { failed: [{ restart: a }] }
"#;

/// The `made_by` of each resource row of the item, oldest first.
async fn made_by(world: &World) -> Vec<String> {
    world
        .admin
        .query(
            "SELECT resource->>'made_by' FROM mintswarm.run_resources ORDER BY created_at, resource_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn an_abandonment_rewinds_in_reverse_and_ends_after_the_rerun() {
    let script = Script::default()
        .makes("p/body/m1", "ticket")
        .makes("p/body/inner/mi", "ticket")
        .makes("p/body/m2", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut world = World::start(ABANDON).await;
    let last = world
        .drive(&script, Some("p/body/last"))
        .await
        .expect("last is ready");
    assert_eq!(
        made_by(&world).await,
        ["p/body/m1", "p/body/inner/mi", "p/body/m2"]
    );
    world
        .end_scripted(&last, Some("p/body/last"), &script)
        .await;
    assert_eq!(
        world
            .count(
                "run_frames",
                "call_path = 'p/body' AND status = 'abandoned'"
            )
            .await,
        1,
        "the frame is abandoned in the commit of the restart"
    );
    // `mi`'s plan is in the frame of `inner`, which had left before.
    let abandoned = "frame_id IN (SELECT frame_id FROM mintswarm.run_frames \
                     WHERE status = 'abandoned')";
    assert_eq!(
        world
            .count(
                "run_revisions",
                &format!("{abandoned} AND validity = 'invalidated'")
            )
            .await,
        2,
        "the revisions of the abandoned frame, with no successor, are invalidated"
    );
    assert_eq!(
        world
            .count(
                "run_revisions",
                &format!("{abandoned} AND validity <> 'invalidated'")
            )
            .await,
        0
    );
    // One rewind job at a time, the newest resource first; each row goes with its chain's job.
    let mut undone = Vec::new();
    for _ in 0..3 {
        let before = made_by(&world).await;
        let paths = world.paths().await;
        let item = world.item().await;
        let ready: Vec<_> = item
            .jobs
            .iter()
            .filter(|job| super::convert::is_call(job.kind))
            .filter(|job| !item.edges.iter().any(|edge| edge.blocked == job.id))
            .cloned()
            .collect();
        assert_eq!(ready.len(), 1, "one rewind job is ready: {ready:#?}");
        let path = paths.get(&ready[0].id).cloned();
        assert_ne!(
            path.as_deref(),
            Some("p/a"),
            "the restart waits for the rewinds"
        );
        world
            .end_scripted(&ready[0], path.as_deref(), &script)
            .await;
        let after = made_by(&world).await;
        let gone: Vec<_> = before
            .into_iter()
            .filter(|made| !after.contains(made))
            .collect();
        assert_eq!(gone.len(), 1, "each commit retires one row");
        undone.extend(gone);
    }
    assert_eq!(undone, ["p/body/m2", "p/body/inner/mi", "p/body/m1"]);
    assert!(
        world.ready_path("p/a").await.is_some(),
        "the restart runs after the rewinds"
    );
}

/// `undoable` makes what `m` makes, and its `rewind` chain is `u1`, with a `before` hook, then
/// `u2`, whose `failed` a handler passes up. Its `last` call can `rematch`.
const CHAIN: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  m:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: agent, agent: coder }
  u1:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
    before: [h]
  u2:
    impl: { kind: agent, agent: coder }
  undoable:
    impl: { kind: sequence, calls: [{ call: m }, { call: m, as: m2 }] }
    rewind:
      - u1
      - call: u2
        on_status: { failed: [h] }
  body:
    impl:
      kind: sequence
      calls:
        - call: m
          as: first
        - call: undoable
        - call: a
          as: last
          outcome: { again: [rematch] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: body, max: 3, exceeded: [stop] }]
      - call: body
        on_status: { failed: [{ restart: a }] }
      - call: a
        as: after
"#;

#[tokio::test]
async fn a_failed_chain_reruns_on_continue_and_the_rematch_closes_after_it() {
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .outcome("p/body/last", "again")
        .status("p/body/undoable/u2", 1, StatusKey::Failed);
    let mut world = World::start(CHAIN).await;
    world.pin_item(&[("code", &"c".repeat(40))]).await;
    assert_eq!(
        world.drive(&script, None).await,
        None,
        "the run waits for a person"
    );
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1, "the failed chain escalates");
    let run = world.run_row().await;
    assert_eq!(
        run.ended_at, None,
        "the run does not end while its chain has failed"
    );
    assert_eq!(world.count("run_resources", "true").await, 1);
    let continued = world.answer_escalation(&escalations[0], "continue").await;
    assert!(
        matches!(continued, Written::Committed { .. }),
        "{continued:?}"
    );
    assert_eq!(world.drive(&script, None).await, None);
    let ended = world.run_row().await;
    assert!(
        ended.ended_at.is_some(),
        "the run ends once the chain has run again"
    );
    assert_eq!(ended.ended_by, Some(EndedBy::Engine));
    assert_eq!(ended.outcome.as_deref(), Some("rematched"));
    assert_eq!(
        world.count("run_resources", "true").await,
        0,
        "the rerun retired the row"
    );
    assert_eq!(
        world.count("work_item_pins", "true").await,
        0,
        "the pins are cleared"
    );
    assert_eq!(
        world.count("work_item_owner", "run_id IS NOT NULL").await,
        0
    );
    let pins = world.live_of(Kind::Job(JobKind::Pin)).await;
    assert_eq!(pins.len(), 1, "one new pin");
    assert_eq!(
        pins[0].payload,
        json!({ "rematched": world.run.0.hyphenated().to_string() })
    );
    let prepares = world.live_of(Kind::Job(JobKind::Prepare)).await;
    assert_eq!(prepares.len(), 1, "one new prepare");
    assert!(
        prepares[0].payload["from"].get("bases").is_none(),
        "{:?}",
        prepares[0].payload
    );
}

/// A gate whose `fail` restarts `w`, and a review whose `change_request` resets the gate's rounds
/// and restarts `w`, guarded by two rounds, past which a person decides at `cap`.
const CAP: &str = r#"
actions:
  w:
    impl: { kind: agent, agent: coder }
  g:
    impl: { kind: agent, agent: coder }
    outcomes: [pass, fail]
  r:
    impl: { kind: agent, agent: coder }
    outcomes: [clean, change_request]
  cap:
    impl: { kind: human, who: { action: approve }, prompt: "Go on?" }
    outcomes: [continue, accept, stop]
    outcome: { continue: [do_step], accept: [skip], stop: [stop] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
        rounds:
          - { from: g, max: 3, exceeded: [stop] }
          - { from: r, max: 2, exceeded: [cap] }
      - call: g
        outcome: { fail: [{ restart: w }] }
      - call: r
        outcome:
          change_request:
            - reset: { call: w, rounds: g }
            - restart: w
      - call: w
        as: after
"#;

/// The count of the root frame's rounds of `w` from `from`.
async fn rounds(world: &World, from: &str) -> i64 {
    world
        .admin
        .query_opt(
            "SELECT count::bigint FROM mintswarm.frame_counters \
             WHERE guarded_call = 'w' AND from_call = $1",
            &[&from],
        )
        .await
        .expect("the test database answers")
        .map_or(0, |row| row.get(0))
}

/// The root frame's held resets and pass.
async fn root_hold(world: &World) -> (Option<String>, i32) {
    let row = world
        .admin
        .query_one(
            "SELECT held_resets::text, pass FROM mintswarm.run_frames WHERE parent_frame IS NULL",
            &[],
        )
        .await
        .expect("the run has a root frame");
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn a_hold_at_the_review_cap_survives_a_rebuild() {
    let script = Script::default()
        .outcome("p/g", "pass")
        .outcome_at("p/g", 3, "fail")
        .outcome("p/r", "change_request");
    for choice in ["continue", "accept", "stop"] {
        let mut world = World::start(CAP).await;
        let cap = world
            .drive_to(&script, |job, _| World::is_human(job))
            .await
            .expect("the cap's human call is ready");
        let (held, pass) = root_hold(&world).await;
        assert!(held.is_some(), "the hold is written with the cap's call");
        assert_eq!(cap.lease, None, "the human call holds no lease");
        assert_eq!(
            rounds(&world, "g").await,
            1,
            "the cancelled transfer's reset is held"
        );
        world.rebuild().await;
        let interaction = world.interaction_of(&cap.id).await;
        let answered = world.answer(interaction, choice, Vec::new()).await;
        assert!(
            matches!(answered, Written::Committed { .. }),
            "{choice}: {answered:?}"
        );
        assert!(
            world.job(&cap.id).await.is_none(),
            "the answer ends the interaction"
        );
        let (held, after) = root_hold(&world).await;
        assert_eq!(held, None, "{choice} drops the hold");
        match choice {
            "continue" => {
                assert_eq!(after, pass + 1, "do_step starts the next pass");
                let w = world.ready_path("p/w").await.expect("w runs again");
                assert_eq!(w.payload["place"]["pass"], json!(after));
                assert_eq!(rounds(&world, "g").await, 0, "the held reset is applied");
            }
            "accept" => {
                assert_eq!(after, pass);
                assert_eq!(rounds(&world, "g").await, 1, "accept drops the held reset");
                assert!(
                    world.ready_path("p/after").await.is_some(),
                    "accept goes on"
                );
            }
            _ => {
                let closing = world.run_row().await.closing.expect("the run is closing");
                assert_eq!(closing["ending"], json!("stopped"), "{closing}");
            }
        }
    }
}

/// Whether `job`'s place stands in a rewind chain.
fn rewinding(job: &mintswarm_proto::job::queue::Job) -> bool {
    super::convert::place_of(&job.payload["place"])
        .is_ok_and(|place| super::convert::in_rewind(&place))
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
async fn an_escalation_answered_during_the_release_keeps_everything() {
    let script = Script::default().makes("p/a", "ticket");
    let mut world = World::start(HAND_OVER).await;
    let release = world
        .drive_to(&script, |job, _| rewinding(job))
        .await
        .expect("the assignment's release is ready");
    let last = world.ready_path("p/last").await.expect("last is ready");
    world.end_scripted(&last, Some("p/last"), &script).await;
    let escalate = world
        .drive_to(&script, |_, path| {
            path.is_some_and(|path| path.ends_with("/escalate"))
        })
        .await
        .expect("escalate is ready");
    let path = world.paths().await.get(&escalate.id).cloned();
    world
        .end_scripted(&escalate, path.as_deref(), &script)
        .await;
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1);
    let run = world.run_row().await;
    assert!(
        run.closing.is_some() && run.ended_at.is_none(),
        "the release keeps the run open"
    );
    let before = world.dump().await;
    let answered = world.answer_escalation(&escalations[0], "continue").await;
    assert_eq!(
        answered,
        Written::Closing,
        "the closing run keeps its escalation"
    );
    assert_eq!(world.dump().await, before);
    assert_eq!(world.escalations().await, escalations);
    let ended = world
        .end_leased(&release.id, super::harness_test::outcome_of("done"))
        .await;
    assert!(matches!(ended, Written::Committed { .. }), "{ended:?}");
    let run = world.run_row().await;
    assert!(run.ended_at.is_some(), "the run closes after the release");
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
        "the escalation still owns every resource"
    );
    let item = world.item().await;
    let release_job = item.release.clone().expect("release is live");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release_job && edge.blocker == escalations[0]),
        "release is not ready"
    );
}

#[tokio::test]
async fn an_exhausted_late_call_job_ends_and_the_stopped_run_closes() {
    use mintswarm_proto::job::queue::{JobQueue, RetrySettings};

    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed)
        .status("p/body/undoable/u2", 1, StatusKey::Failed);
    let mut world = World::start(CHAIN).await;
    assert_eq!(
        world.drive(&script, None).await,
        None,
        "the failed chain waits for a person"
    );
    let escalation = world
        .escalations()
        .await
        .pop()
        .expect("the chain's escalation");
    let rerun = world
        .item()
        .await
        .jobs
        .into_iter()
        .find(|job| super::convert::is_call(job.kind) && rewinding(job))
        .expect("the rerun's first job");
    // The rerun's job runs while the person cancels.
    world.lease(&rerun.id).await;
    let cancelled = world.answer_escalation(&escalation, "cancel").await;
    assert!(
        matches!(cancelled, Written::Committed { .. }),
        "{cancelled:?}"
    );
    let late = world.job(&rerun.id).await.expect("the leased job stays");
    assert_eq!(
        late.payload["late"],
        json!(true),
        "the cancel leaves it late"
    );
    let closing = world.run_row().await.closing.expect("the run is closing");
    assert_eq!(closing["ending"], json!("stopped"), "{closing}");
    // Its lease lapses until its one attempt is spent.
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
             WHERE id = $1",
            &[&rerun.id.0.parse::<i64>().expect("an id")],
        )
        .await
        .expect("the lease lapses");
    let one = mintswarm_domain::queue::Retries {
        max_attempts: 1,
        backoff_seconds: 0,
    };
    world
        .queue
        .expire(RetrySettings {
            default: one,
            by_kind: Default::default(),
        })
        .await
        .expect("the queue expires the lease");
    let spent = world
        .write(Finish::Exhausted {
            job: rerun.id.clone(),
        })
        .await
        .expect("the spent job is written");
    assert!(matches!(spent, Written::Committed { .. }), "{spent:?}");
    assert!(world.job(&rerun.id).await.is_none(), "the job is gone");
    assert_eq!(
        world
            .count(
                "run_results",
                &format!("job_id = {} AND status = 'failed' AND late", rerun.id.0)
            )
            .await,
        1,
        "its result is recorded late with failed"
    );
    let cancel_path = world.live_of(Kind::Job(JobKind::CancelPath)).await;
    assert_eq!(cancel_path.len(), 1, "the cancel path follows");
    let item = world.item().await;
    let release = item.release.clone().expect("release is live");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release && edge.blocker == cancel_path[0].id)
    );
    assert!(
        world.run_row().await.ended_at.is_none(),
        "the run is still active"
    );
    end_cancel_path(&mut world).await;
    let ended = world.run_row().await;
    assert_eq!(ended.outcome.as_deref(), Some("stopped"));
    assert_eq!(ended.ended_by, Some(EndedBy::Engine));
    assert_eq!(
        world.count("work_item_owner", "run_id IS NOT NULL").await,
        0
    );
    let cancelled = world
        .live_of(Kind::Interaction(InteractionKind::Cancelled))
        .await;
    assert_eq!(cancelled.len(), 1);
    assert_eq!(
        world
            .count(
                "interactions",
                &format!(
                    "job_id = {} AND kind = 'INTERACTION_KIND_CANCELLED'",
                    cancelled[0].id.0
                )
            )
            .await,
        1,
        "the cancelled interaction has its record"
    );
}

/// The human call `h` at the root, with its `assign` hook and a second hook `w`, and one timeout
/// step of an hour whose chain skips it.
const TIMED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }, w]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: h
        timeouts: [{ after: 1h, then: [skip] }]
      - call: a
        as: last
"#;

/// The resource rows that name the interaction `job`.
async fn owned_by(world: &World, job: &mintswarm_domain::ids::JobId) -> i64 {
    world
        .count(
            "run_resources",
            &format!(
                "owner_kind = 'interaction' AND owner_interaction = {}",
                job.0
            ),
        )
        .await
}

#[tokio::test]
async fn no_resource_names_a_gone_job_through_a_timeout() {
    let script = Script::default();
    let mut world = World::start(TIMED).await;
    let h = world
        .drive_to(&script, |job, _| World::is_human(job))
        .await
        .expect("the human call waits");
    assert_eq!(
        owned_by(&world, &h.id).await,
        1,
        "the assignment belongs to the call"
    );
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET open_since = now() - interval '2 hours' WHERE id = $1",
            &[&h.id.0.parse::<i64>().expect("an id")],
        )
        .await
        .expect("the wait is backdated");
    let fired = world
        .write(Finish::Timeout {
            job: h.id.clone(),
            step: 0,
        })
        .await
        .expect("the timeout is written");
    assert!(matches!(fired, Written::Committed { .. }), "{fired:?}");
    assert!(
        world.job(&h.id).await.is_none(),
        "the timeout deletes the call"
    );
    assert_eq!(
        owned_by(&world, &h.id).await,
        0,
        "the assignment was moved first"
    );
    assert_eq!(world.count("run_resources", "effect = 'assign'").await, 1);
    assert_eq!(
        world
            .count(
                "interaction_outcomes",
                &format!(
                    "ending = 'deadline' AND interaction_id IN \
                     (SELECT interaction_id FROM mintswarm.interactions WHERE job_id = {})",
                    h.id.0
                )
            )
            .await,
        1,
        "the call ends as deadline"
    );
}

/// `y`'s `before` hook is the human call `hum` with an assignment, in `body`, whose failure
/// restarts the run at `a`.
const ASSIGNS: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  y:
    impl: { kind: agent, agent: coder }
  hum:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
  body:
    impl:
      kind: sequence
      calls:
        - call: y
          before: [hum]
        - call: a
          as: last
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: body, max: 3, exceeded: [stop] }]
      - call: body
        on_status: { failed: [{ restart: a }] }
"#;

#[tokio::test]
async fn no_resource_names_a_gone_job_through_an_abandonment() {
    let script = Script::default();
    let mut world = World::start(ASSIGNS).await;
    let hum = world
        .drive_to(&script, |job, _| World::is_human(job))
        .await
        .expect("the human call waits");
    assert_eq!(owned_by(&world, &hum.id).await, 1);
    let y = world
        .live_path("p/body/y")
        .await
        .expect("y waits for its hook");
    let failed = world
        .end_leased(
            &y.id,
            mintswarm_domain::engine::JobResult::Status(StatusKey::Failed),
        )
        .await;
    assert!(matches!(failed, Written::Committed { .. }), "{failed:?}");
    assert_eq!(
        world
            .count(
                "run_frames",
                "call_path = 'p/body' AND status = 'abandoned'"
            )
            .await,
        1
    );
    assert!(
        world.job(&hum.id).await.is_none(),
        "the abandonment deletes the human call"
    );
    assert_eq!(
        owned_by(&world, &hum.id).await,
        0,
        "its assignment was moved first"
    );
    world.drive(&script, None).await;
}

#[tokio::test]
async fn no_resource_names_a_gone_job_through_a_failover() {
    let script = Script::default();
    let mut world = World::start(ASSIGNS).await;
    let hum = world
        .drive_to(&script, |job, _| World::is_human(job))
        .await
        .expect("the human call waits");
    let mut waiting = world.live_path("p/body/y").await.expect("y waits").id;
    let mut human = hum.id.clone();
    for loss in 1..=mintswarm_domain::queue::ATTEMPT_CAP {
        if let Some(job) = world.live_path("p/body/y").await {
            waiting = job.id;
        }
        if let Some(job) = world.live_path("p/body/y/hum").await {
            human = job.id;
        }
        assert_eq!(owned_by(&world, &human).await, 1, "loss {loss}");
        let lost = world
            .write(Finish::HomeLost {
                job: waiting.clone(),
            })
            .await
            .unwrap_or_else(|error| panic!("loss {loss}: {error:?}"));
        assert!(matches!(lost, Written::Committed { .. }), "{lost:?}");
        assert!(
            world.job(&human).await.is_none(),
            "loss {loss}: the failover deletes the human call of the batch"
        );
        assert_eq!(
            owned_by(&world, &human).await,
            0,
            "loss {loss}: its assignment was moved first"
        );
        if loss < mintswarm_domain::queue::ATTEMPT_CAP {
            world.end_prepare().await;
            world
                .drive_to(&script, |job, _| World::is_human(job))
                .await
                .expect("the human call waits again");
        }
    }
    assert!(
        world.job(&waiting).await.is_none(),
        "the failover at the cap fails the call"
    );
}

/// `undoable`'s `rewind` chain is the human call `hh`.
const HUMAN_REWIND: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  m:
    impl: { kind: agent, agent: coder }
  hh:
    impl: { kind: human, who: { action: approve }, prompt: "Undo?" }
    outcomes: [approve]
  undoable:
    impl: { kind: sequence, calls: [{ call: m }] }
    rewind: [hh]
  body:
    impl:
      kind: sequence
      calls:
        - call: undoable
        - call: a
          as: last
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: body, max: 3, exceeded: [stop] }]
      - call: body
        on_status: { failed: [{ restart: a }] }
"#;

#[tokio::test]
async fn a_rewind_chains_human_call_stays_when_the_job_it_blocks_goes() {
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut world = World::start(HUMAN_REWIND).await;
    let hh = world
        .drive_to(&script, |job, _| World::is_human(job))
        .await
        .expect("the rewind chain's human call waits");
    assert!(rewinding(&hh));
    let a = world
        .live_path("p/a")
        .await
        .expect("the restart waits for the rewinds");
    let item = world.item().await;
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == a.id && edge.blocker == hh.id),
        "the human call blocks the waiting job"
    );
    // Each loss replaces the waiting job; the loss at the cap fails it.
    let mut waiting = a.id.clone();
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
    assert!(
        world.job(&waiting).await.is_none(),
        "the failover at the cap deletes the waiting job"
    );
    assert!(
        world.job(&hh.id).await.is_some(),
        "the human call is still open"
    );
    assert_eq!(
        world
            .count(
                "interaction_outcomes",
                &format!(
                    "interaction_id IN \
                     (SELECT interaction_id FROM mintswarm.interactions WHERE job_id = {})",
                    hh.id.0
                )
            )
            .await,
        0,
        "with no outcome"
    );
    let item = world.item().await;
    let release = item.release.clone().expect("release is live");
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == release && edge.blocker == hh.id),
        "and it blocks release"
    );
}

#[tokio::test]
async fn a_resources_row_goes_when_its_whole_chain_has_ended() {
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut world = World::start(CHAIN).await;
    let u2 = world
        .drive_to(&script, |job, path| {
            rewinding(job) && path.is_some_and(|path| path.ends_with("u2"))
        })
        .await
        .expect("the chain's last call is ready");
    assert_eq!(
        world
            .count("run_results", "call_path LIKE '%u1' AND status = 'ok'")
            .await,
        1,
        "the chain's first call has ended"
    );
    assert_eq!(
        world.count("run_resources", "true").await,
        1,
        "the row stays while its chain runs"
    );
    let path = world.paths().await.get(&u2.id).cloned();
    world.end_scripted(&u2, path.as_deref(), &script).await;
    assert_eq!(
        world.count("run_resources", "true").await,
        0,
        "the row goes with the chain's last job"
    );
    assert_eq!(world.drive(&script, None).await, None);
    assert!(world.run_row().await.ended_at.is_some());
}

/// `s` suspends, `y`'s `before` hook `k` fails and `y` skips, and `last` fails once, which
/// abandons `body` and restarts the run.
const WHOLE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  s:
    impl: { kind: agent, agent: coder }
  k:
    impl: { kind: agent, agent: coder }
  y:
    impl: { kind: agent, agent: coder }
  body:
    impl:
      kind: sequence
      calls:
        - call: s
        - call: y
          before: [k]
          on_status: { failed: [skip] }
        - call: a
          as: last
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: body, max: 3, exceeded: [stop] }]
      - call: body
        on_status: { failed: [{ restart: a }] }
"#;

#[tokio::test]
async fn release_is_never_ready_before_a_whole_scripted_run_ends() {
    let script = Script::default()
        .makes("p/a", "ticket")
        .suspends("p/body/s", 1)
        .status("p/body/y/k", 1, StatusKey::Failed)
        .status("p/body/last", 1, StatusKey::Failed);
    let mut world = World::start(WHOLE).await;
    // Every commit of the drive checks that `release` is blocked while the run is active.
    assert_eq!(world.drive(&script, None).await, None);
    assert_eq!(
        world
            .count(
                "run_frames",
                "call_path = 'p/body' AND status = 'abandoned'"
            )
            .await,
        1,
        "the run went through an abandonment"
    );
    assert_eq!(
        world
            .count(
                "run_results",
                "call_path = 'p/body/y/k' AND status = 'failed'"
            )
            .await,
        1,
        "and a failed hook"
    );
    assert!(
        world
            .count("interactions", "kind = 'INTERACTION_KIND_ANSWER'")
            .await
            >= 1,
        "and a suspension"
    );
    let run = world.run_row().await;
    assert!(run.ended_at.is_some(), "the run has ended");
    let item = world.item().await;
    let release = item.release.clone().expect("release is live");
    assert!(
        !item.edges.iter().any(|edge| edge.blocked == release),
        "release is ready once the run has ended"
    );
}

/// `a` pushes, `m` merges, and `w`'s `again` restarts the run at `a`, across the merge.
const MERGED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  m:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: w, max: 3, exceeded: [stop] }]
      - call: m
      - call: w
        outcome: { again: [{ restart: a }] }
"#;

#[tokio::test]
async fn the_last_push_and_a_merge_are_read_from_the_results_after_the_log_is_pruned() {
    use mintswarm_domain::engine::{JobResult, ReportedFact};

    let script = Script::default().pushes("p/a");
    let mut world = World::start(MERGED).await;
    let m = world
        .drive_to(&script, |_, path| path == Some("p/m"))
        .await
        .expect("m is ready");
    let pushed: String = world
        .admin
        .query_one(
            "SELECT facts::text FROM mintswarm.run_results WHERE call_path = 'p/a'",
            &[],
        )
        .await
        .expect("a's result is stored with its push")
        .get(0);
    let pushed: serde_json::Value = serde_json::from_str(&pushed).expect("the facts are JSON");
    let head = pushed[0]["pushed"]
        .as_str()
        .unwrap_or_else(|| panic!("{pushed}"))
        .to_owned();
    let merged = world
        .end_leased(
            &m.id,
            JobResult::Outcome {
                outcome: mintswarm_domain::pipeline::Outcome::parse("done").expect("an outcome"),
                outputs: Vec::new(),
                facts: vec![ReportedFact::MergeCommitted],
                made: Vec::new(),
            },
        )
        .await;
    assert!(matches!(merged, Written::Committed { .. }), "{merged:?}");
    assert_eq!(
        world
            .count(
                "run_results",
                "call_path = 'p/m' AND facts::text LIKE '%merge%'"
            )
            .await,
        1,
        "the merge is in the commit that ends its job"
    );
    world
        .queue
        .prune_attempts(std::time::Duration::ZERO)
        .await
        .expect("the attempt log is pruned");
    assert_eq!(
        world.count("job_attempts", "true").await,
        0,
        "the log is gone"
    );
    world.rebuild().await;
    let w = world.ready_path("p/w").await.expect("w is ready");
    let lost = world
        .write(Finish::HomeLost { job: w.id.clone() })
        .await
        .expect("the failover is written");
    assert!(matches!(lost, Written::Committed { .. }), "{lost:?}");
    let prepares = world.live_of(Kind::Job(JobKind::Prepare)).await;
    assert_eq!(prepares.len(), 1);
    assert_eq!(
        prepares[0].payload,
        json!({ "from": { "head": head } }),
        "the failover's prepare starts from the last push"
    );
    world.end_prepare().await;
    // The calls after the last push run again in the new worktree.
    let m = world.ready_path("p/m").await.expect("m runs again");
    world
        .end_leased(&m.id, super::harness_test::outcome_of("done"))
        .await;
    let w = world.ready_path("p/w").await.expect("w is ready again");
    let again = world
        .end_leased(&w.id, super::harness_test::outcome_of("again"))
        .await;
    assert!(matches!(again, Written::Committed { .. }), "{again:?}");
    assert_eq!(
        world
            .count(
                "run_results",
                "call_path = 'p/w' AND status = 'failed' AND cause::text LIKE '%crosses_merge%'"
            )
            .await,
        1,
        "the restart across the merge is refused"
    );
    assert!(
        world.ready_path("p/a").await.is_none(),
        "and plans no restart"
    );
}

/// A planning sequence whose review judges its plan and whose declared output copies it, a
/// pushing `code`, a gate round, and a diff review guarded by one round past which a person
/// decides at `cap`.
const REVISIONS: &str = r#"
actions:
  wp:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
  rp:
    impl: { kind: agent, agent: coder }
    inputs: { subject: { kind: [plan] } }
    outputs: { findings: review_result }
    outcomes: [clean, change_request]
    evidence: { subject: subject, pass: [clean] }
  planning:
    impl:
      kind: sequence
      calls:
        - call: wp
        - call: rp
          with: { subject: wp:plan }
    outputs: { plan: { kind: plan, from: wp:plan } }
  code:
    impl: { kind: agent, agent: coder }
  g:
    impl: { kind: agent, agent: coder }
    outputs: { report: gate_report }
  rd:
    impl: { kind: agent, agent: coder }
    outputs: { findings: review_result }
    outcomes: [clean, change_request]
    evidence: { subject: { provided: pr_diff }, pass: [clean] }
  cap:
    impl: { kind: human, who: { action: approve }, prompt: "Go on?" }
    inputs: { findings: review_result }
    outputs: { steer: steer }
    outcomes: [continue, accept, stop]
    evidence: { subject: findings, pass: [accept] }
    outcome: { continue: [do_step], accept: [skip], stop: [stop] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: planning
      - call: code
        rounds:
          - from: rd
            max: 1
            exceeded: [{ call: cap, with: { findings: rd:findings } }]
      - call: g
      - call: rd
        outcome: { change_request: [{ restart: code }] }
"#;

/// A stored revision's facts, as the review log reads them.
#[derive(Debug)]
struct Facts {
    id: String,
    path: String,
    output: String,
    sha256: String,
    data_kind: Option<String>,
    job: Option<i64>,
    attempt: Option<String>,
    at_review_cap: bool,
    judged: Option<(String, String)>,
    refers_to: Option<String>,
}

/// Every stored revision's facts, in commit order.
async fn revision_facts(world: &World) -> Vec<Facts> {
    world
        .admin
        .query(
            "SELECT revision_id::text, call_path, output, sha256, data_kind, job_id, attempt, \
             at_review_cap, judged_kind, judged_revision, refers_to::text \
             FROM mintswarm.run_revisions ORDER BY revision_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .into_iter()
        .map(|row| {
            let kind: Option<String> = row.get(8);
            let revision: Option<String> = row.get(9);
            Facts {
                id: row.get(0),
                path: row.get(1),
                output: row.get(2),
                sha256: row.get(3),
                data_kind: row.get(4),
                job: row.get(5),
                attempt: row.get(6),
                at_review_cap: row.get(7),
                judged: kind.zip(revision),
                refers_to: row.get(10),
            }
        })
        .collect()
}

#[tokio::test]
async fn stored_revisions_carry_their_facts() {
    use crate::blob::BlobStore;
    use mintswarm_domain::digest::sha256_hex;
    use mintswarm_domain::pipeline::Name;
    use mintswarm_domain::pipeline::load::Sha256;

    let review = "verdict: changes_required\nfindings: []\n";
    let gate = json!({
        "round": 1, "commit": "c".repeat(40), "verdict": "passed", "passed": 1, "failed": 0,
        "skipped": 0, "gates": [{ "name": "rust-test", "status": "passed" }],
    })
    .to_string();
    let script = Script::default()
        .pushes("p/code")
        .document("p/planning/rp", "findings", review)
        .document("p/rd", "findings", review)
        .document("p/g", "report", &gate)
        .outcome("p/planning/rp", "clean")
        .outcome("p/rd", "change_request");
    let mut world = World::start(REVISIONS).await;
    let cap = world
        .drive_to(&script, |job, _| World::is_human(job))
        .await
        .expect("the review cap asks a person");
    let steer = b"text: go on\n".to_vec();
    let sha = sha256_hex(&steer);
    world
        .writer
        .blobs()
        .put(&sha, &steer)
        .await
        .expect("the steer is stored");
    let interaction = world.interaction_of(&cap.id).await;
    let answered = world
        .answer(
            interaction,
            "accept",
            vec![(Name::parse("steer").expect("a name"), Sha256(sha.clone()))],
        )
        .await;
    assert!(
        matches!(answered, Written::Committed { .. }),
        "{answered:?}"
    );
    assert_eq!(world.drive(&script, None).await, None);
    assert!(world.run_row().await.ended_at.is_some(), "the run ends");

    let facts = revision_facts(&world).await;
    let find = |path: &str, output: &str| -> Vec<&Facts> {
        facts
            .iter()
            .filter(|fact| fact.path == path && fact.output == output)
            .collect()
    };
    // Every revision a job produced names the job and its attempt.
    for fact in facts.iter().filter(|fact| fact.path != "p/planning") {
        assert!(fact.job.is_some(), "{fact:?}");
        if fact.output != "steer" {
            assert!(fact.attempt.is_some(), "{fact:?}");
        }
    }
    let plan = find("p/planning/wp", "plan");
    assert_eq!(plan.len(), 1);
    let plan_review = find("p/planning/rp", "findings");
    assert_eq!(plan_review.len(), 1);
    assert_eq!(
        plan_review[0].judged,
        Some(("plan".to_owned(), plan[0].sha256.clone())),
        "the plan review judged the plan"
    );
    assert_eq!(plan_review[0].data_kind.as_deref(), Some("review_result"));
    let copy = find("p/planning", "plan");
    assert_eq!(
        copy.len(),
        1,
        "the leaving sequence copies its plan: {facts:#?}"
    );
    assert_eq!(copy[0].job, None, "a copy has no job");
    assert_eq!(copy[0].attempt, None);
    assert_eq!(copy[0].refers_to.as_deref(), Some(plan[0].id.as_str()));
    let gates = find("p/g", "report");
    assert!(!gates.is_empty());
    assert!(
        gates
            .iter()
            .all(|fact| fact.data_kind.as_deref() == Some("gate_report"))
    );
    // Each diff review judged the head of the push before it; `accept` goes on past the second.
    let diff_reviews = find("p/rd", "findings");
    assert_eq!(diff_reviews.len(), 2, "{facts:#?}");
    let pushed = |visit: u32| sha256_hex(format!("p/code@{visit}").as_bytes())[..40].to_owned();
    assert_eq!(
        diff_reviews[0].judged,
        Some(("pr_diff".to_owned(), pushed(1))),
        "the diff review judged the head its job ran on"
    );
    assert_eq!(
        diff_reviews[1].judged,
        Some(("pr_diff".to_owned(), pushed(2)))
    );
    // The person's answer: no attempt, at the review cap, and referring to the review.
    let answers: Vec<&Facts> = facts.iter().filter(|fact| fact.output == "steer").collect();
    assert_eq!(answers.len(), 1, "{facts:#?}");
    let answer = answers[0];
    assert_eq!(answer.job, Some(cap.id.0.parse().expect("an id")));
    assert_eq!(answer.attempt, None, "a person's answer has no attempt");
    assert!(answer.at_review_cap, "the answer is at the review cap");
    assert_eq!(
        answer.refers_to.as_deref(),
        Some(diff_reviews[1].id.as_str()),
        "it refers to the review it was given"
    );
}

/// In `p`, `w` writes a plan and `a` can `rematch`; in `q`, which a label selects, `need` reads
/// `w`'s plan of the run the rematch ended.
const PREVIOUS: &str = r#"
actions:
  w:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
    outcome: { again: [rematch] }
  b:
    impl: { kind: agent, agent: coder }
  need:
    impl: { kind: agent, agent: coder }
    inputs: { plan: plan }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
      - call: a
  q:
    trigger: { issue: { type: Task, labels: [again] } }
    state: implementing
    calls:
      - call: b
      - call: need
        with: { plan: { provided: previous_run, ref: "w:plan" } }
"#;

#[tokio::test]
async fn a_previous_run_binding_gets_the_rematched_runs_latest_revision() {
    let script = Script::default().outcome("p/a", "again");
    let mut world = World::start(PREVIOUS).await;
    assert_eq!(world.drive(&script, None).await, None);
    let first = world.run;
    let closed = world.run_row().await;
    assert_eq!(closed.outcome.as_deref(), Some("rematched"));
    let result: String = world
        .admin
        .query_one(
            "SELECT result_id::text FROM mintswarm.run_results \
             WHERE run_id = $1 AND call_path = 'p/w'",
            &[&first.0],
        )
        .await
        .expect("w's result is stored")
        .get(0);
    let (latest, sha): (String, String) = {
        let row = world
            .admin
            .query_one(
                "SELECT revision_id::text, sha256 FROM mintswarm.run_revisions \
                 WHERE run_id = $1 AND call_path = 'p/w'",
                &[&first.0],
            )
            .await
            .expect("w's plan is stored");
        (row.get(0), row.get(1))
    };
    // A job of `w` that came late in that run, at a greater pass, with its revision. Its ids
    // follow the original's within the same millisecond, so later ids still follow them.
    let after = |id: &str| format!("{}ffffffffffff", &id[..id.len() - 12]);
    let late = after(&latest);
    world
        .admin
        .execute(
            "INSERT INTO mintswarm.run_revisions \
             (run_id, frame_id, call_path, output, pass, kind, sha256, validity, recorded_at, \
              revision_id, data_kind, job_id, attempt, place) \
             SELECT run_id, frame_id, call_path, output, pass + 1, kind, repeat('e', 64), \
                    'invalidated', recorded_at + interval '1 second', $2::text::uuid, data_kind, \
                    job_id + 1000, attempt, jsonb_set(place, '{pass}', to_jsonb(pass + 1)) \
             FROM mintswarm.run_revisions WHERE run_id = $1 AND call_path = 'p/w'",
            &[&first.0, &late],
        )
        .await
        .expect("the late revision is stored");
    world
        .admin
        .execute(
            "INSERT INTO mintswarm.run_results \
             (result_id, run_id, frame_id, call_path, pass, place, job_id, attempt, status, \
              outcome, cause, read_revisions, produced_revisions, made_resources, facts, late, \
              recorded_at) \
             SELECT $3::text::uuid, run_id, frame_id, call_path, \
                    pass + 1, jsonb_set(place, '{pass}', to_jsonb(pass + 1)), job_id + 1000, attempt, status, outcome, cause, \
                    read_revisions, ARRAY[$2::text::uuid], made_resources, facts, true, \
                    recorded_at + interval '1 second' \
             FROM mintswarm.run_results WHERE run_id = $1 AND call_path = 'p/w'",
            &[&first.0, &late, &after(&result)],
        )
        .await
        .expect("the late result is stored");
    let pin = world
        .live_of(Kind::Job(JobKind::Pin))
        .await
        .pop()
        .expect("the rematch pins again");
    world.enter(&pin.id, vec![first], "q", &["again"]).await;
    assert_ne!(world.run, first, "a new run is active");
    // The new run's `a` ends as an ordinary job, and the writer plans `need` after it.
    let need = world
        .drive_to(&script, |_, path| path == Some("q/need"))
        .await
        .expect("need is ready");
    let bound = need.payload["bindings"].to_string();
    assert!(
        bound.contains(&sha),
        "need binds the latest revision: {bound}"
    );
    assert!(
        !bound.contains(&"e".repeat(64)),
        "never the late one: {bound}"
    );
    let path = world.paths().await.get(&need.id).cloned();
    world.end_scripted(&need, path.as_deref(), &script).await;
    let read: String = world
        .admin
        .query_one(
            "SELECT read_revisions::text FROM mintswarm.run_results \
             WHERE run_id = $1 AND call_path = 'q/need'",
            &[&world.run.0],
        )
        .await
        .expect("need's result is stored")
        .get(0);
    assert_eq!(
        read,
        format!("{{{latest}}}"),
        "its result reads the rematched run's revision"
    );
    assert!(world.run_row().await.ended_at.is_some());
}

#[tokio::test]
async fn an_ended_runs_escalation_is_answered_with_no_active_run() {
    use mintswarm_domain::engine::LiveWork;

    let script = Script::default().outcome("p/a", "again");
    let mut world = World::start(PREVIOUS).await;
    assert_eq!(world.drive(&script, None).await, None);
    let first = world.run;
    assert_eq!(world.run_row().await.outcome.as_deref(), Some("rematched"));
    // An escalation the first run opened outlives it.
    let escalation = super::harness_test::open_escalation(&world.queue).await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.interactions SET run_id = $2 WHERE job_id = $1",
            &[&escalation.0.parse::<i64>().expect("an id"), &first.0],
        )
        .await
        .expect("the record names the first run");
    let pin = world
        .live_of(Kind::Job(JobKind::Pin))
        .await
        .pop()
        .expect("the rematch pins again");
    world.enter(&pin.id, vec![first], "q", &["again"]).await;
    assert_ne!(world.run, first, "a later run is active");
    let loaded = world.loaded().await.expect("the later run loads");
    let live = loaded
        .state
        .jobs
        .iter()
        .find(|job| job.id == escalation)
        .expect("the escalation is a live job of the item");
    assert_eq!(
        live.work,
        LiveWork::Other,
        "it is not the later run's interaction"
    );
    let before = world.dump().await;
    let answered = world.answer_escalation(&escalation, "continue").await;
    assert_eq!(answered, Written::NoActiveRun);
    assert_eq!(world.dump().await, before, "the answer changes nothing");
}
