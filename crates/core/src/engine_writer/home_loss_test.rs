//! A reported lost home through the writer, on the Postgres harness of `harness_test.rs`: a
//! bound call waits on its run's home, which is away past the affinity grace, the assigner pass
//! raises its one `capacity` job, a second runner registers, and the entry
//! `PgJobQueue::lost_homes` reports is written as `Finish::HomeLost`, with no pass in between.
//! The failover's `prepare` starts from the last push or from the pinned bases, the runner that
//! takes it becomes the home, the call site that was running starts again with the charged
//! attempt, and a kept rewind job waits afresh for the new `prepare`.

use std::time::Duration;

use mintswarm_domain::ids::{JobId, RunnerId};
use mintswarm_domain::queue::DEFAULT_ASSIGNMENT_TIMEOUT;
use mintswarm_proto::job::assignment::{HomeLoss, capacity_key};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, Expiry, Holder, Job, JobQueue, LoggedOutcome, Successors,
    TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::json;

use super::harness_test::{HOME, PROJECT, Script, World, retries};
use super::{Finish, Written};

/// Three editing calls in a row, each bound to the run: `a`, which pushes when the script says
/// so, then `m`, then `w`.
const LINE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: editor }
  m:
    impl: { kind: agent, agent: editor }
  w:
    impl: { kind: agent, agent: editor }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: m
      - call: w
"#;

/// `undoable`'s `rewind` chain is the editing call `u`, which runs on the runner and is bound to
/// the run. `body`'s last call can fail, which restarts the run at `a`.
const REWIND: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  m:
    impl: { kind: agent, agent: coder }
  u:
    impl: { kind: agent, agent: editor }
  undoable:
    impl: { kind: sequence, calls: [{ call: m }] }
    rewind: [u]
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

/// The pass's settings, under the default affinity grace of 15 minutes.
fn assign_settings() -> AssignSettings {
    AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: Duration::from_secs(60),
        retries: retries(),
        affinity_grace: AffinityGraces::default(),
    }
}

fn key(job: &JobId) -> i64 {
    job.0.parse().expect("a decimal id")
}

/// Registers `runner` as a live worker of the project with a free slot and the Claude Code
/// harness, which fits the item's runner jobs.
async fn live_runner(world: &World, runner: &str) {
    world
        .admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.runners \
             (runner_id, project_id, connected_instance, state, mode, workers_total, \
              workers_free, public_key, capabilities, last_seen) \
             VALUES ('{runner}', '{PROJECT}', 'i1', 'online', 'worker', 1, 1, \
              decode(repeat('ab', 32), 'hex'), \
              '{{\"harnesses\": [{{\"id\": \"claude\", \"version\": \"1\", \"models\": []}}]}}', \
              now())"
        ))
        .await
        .expect("the runner is stored");
}

/// Moves `runner`'s `last_seen` past the liveness window.
async fn unsee(world: &World, runner: &str) {
    world
        .admin
        .execute(
            "UPDATE mintswarm.runners SET last_seen = now() - interval '1 hour' \
             WHERE runner_id = $1",
            &[&runner],
        )
        .await
        .expect("the test database answers");
}

/// Moves the stamp of `job` an hour back, past the grace.
async fn past_the_grace(world: &World, job: &JobId) {
    let aged = world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET home_away_since = home_away_since - interval '1 hour' \
             WHERE id = $1 AND home_away_since IS NOT NULL",
            &[&key(job)],
        )
        .await
        .expect("the test database answers");
    assert_eq!(aged, 1, "the job is stamped");
}

/// Whether `job` holds a stamp.
async fn stamped(world: &World, job: &JobId) -> bool {
    world
        .admin
        .query_one(
            "SELECT home_away_since IS NOT NULL FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the job is stored")
        .get(0)
}

/// The `capacity` jobs keyed for `job`.
async fn capacity_jobs(world: &World, job: &JobId) -> i64 {
    world
        .count("jobs", &format!("coalesce_key = '{}'", capacity_key(job)))
        .await
}

/// The live `prepare` jobs of the item.
async fn prepares(world: &World) -> Vec<Job> {
    world.live_of(Kind::Job(JobKind::Prepare)).await
}

/// The root frame's pass.
async fn root_pass(world: &World) -> i32 {
    world
        .admin
        .query_one(
            "SELECT pass FROM mintswarm.run_frames WHERE run_id = $1 AND parent_frame IS NULL",
            &[&world.run.0],
        )
        .await
        .expect("the run has a root frame")
        .get(0)
}

/// One assigner pass.
async fn assign(world: &World) -> mintswarm_proto::job::queue::Assigned {
    world
        .queue
        .assign(assign_settings())
        .await
        .expect("the queue answers")
}

/// The report of the runs that have lost their home.
async fn lost_homes(world: &World) -> Vec<HomeLoss> {
    world
        .queue
        .lost_homes(&assign_settings())
        .await
        .expect("the queue answers")
}

/// `job` waits on the home, which is not live, with no other runner live: the first pass stamps
/// it, the stamp is moved past the grace, and the next pass raises its one `capacity` job.
/// Then a second fitting runner, `runner-2`, registers.
async fn waiting_past_the_grace(world: &World, job: &JobId) {
    world.register_runner().await;
    unsee(world, HOME).await;
    let pass = assign(world).await;
    assert!(pass.home_stamped.contains(job), "{pass:?}");
    assert!(lost_homes(world).await.is_empty(), "within the grace");
    past_the_grace(world, job).await;
    let pass = assign(world).await;
    assert_eq!(pass.capacity_raised, std::slice::from_ref(job), "{pass:?}");
    assert_eq!(capacity_jobs(world, job).await, 1);
    assert!(lost_homes(world).await.is_empty(), "no other runner fits");
    live_runner(world, "runner-2").await;
}

/// Writes the one entry the report gives, for `job`, as `Finish::HomeLost`, with no pass in
/// between; the `capacity` job of `job` is there before the write and gone after it.
async fn report_and_write(world: &mut World, job: &JobId) {
    let report = lost_homes(world).await;
    assert_eq!(report.len(), 1, "{report:?}");
    assert_eq!(&report[0].job, job);
    assert_eq!(
        report[0].run,
        super::convert::run_id(world.run),
        "the report names the run"
    );
    let capacity = capacity_jobs(world, job).await;
    let written = world
        .write(Finish::HomeLost {
            job: report[0].job.clone(),
        })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert_eq!(capacity, 1, "the capacity job is there before the write");
    assert_eq!(capacity_jobs(world, job).await, 0, "and gone after it");
}

/// `runner` claims its assignments through the claim path, as a runner's take does.
async fn claim(world: &World, runner: &str) -> Vec<mintswarm_proto::job::queue::Taken> {
    let runner = RunnerId(runner.to_owned());
    world
        .queue
        .take_unless_revoked(
            TakeFilter {
                executor: Executor::Runner,
                runner: Some(runner.clone()),
                kinds: None,
                limit: 1,
                retries: retries(),
            },
            Holder::Runner(runner),
            Duration::from_secs(60),
        )
        .await
        .expect("the queue answers")
        .expect("the runner is not revoked")
}

/// The run's home runner.
async fn home_of_run(world: &World) -> Option<String> {
    world.run_row().await.run.home_runner.map(|home| home.0)
}

/// Drives `LINE` with `a` pushing until `w` waits, and gives `w`'s job and the pushed head.
async fn line_waiting_on_w(world: &mut World) -> (JobId, String) {
    let script = Script::default().pushes("p/a");
    let w = world
        .drive_to(&script, |_, path| path == Some("p/w"))
        .await
        .expect("w is ready");
    let facts: String = world
        .admin
        .query_one(
            "SELECT facts::text FROM mintswarm.run_results WHERE call_path = 'p/a'",
            &[],
        )
        .await
        .expect("a's result is stored with its push")
        .get(0);
    let facts: serde_json::Value = serde_json::from_str(&facts).expect("the facts are JSON");
    let head = facts[0]["pushed"]
        .as_str()
        .unwrap_or_else(|| panic!("{facts}"))
        .to_owned();
    (w.id, head)
}

#[tokio::test]
async fn a_reported_loss_prepares_from_the_last_push() {
    let mut world = World::start(LINE).await;
    let (w, head) = line_waiting_on_w(&mut world).await;
    assert_eq!(root_pass(&world).await, 1);
    waiting_past_the_grace(&world, &w).await;
    report_and_write(&mut world, &w).await;

    assert!(world.job(&w).await.is_none(), "the waiting job is gone");
    let live = prepares(&world).await;
    assert_eq!(live.len(), 1, "{live:#?}");
    let prepare = live[0].id.clone();
    assert_eq!(live[0].payload, json!({ "from": { "head": head } }));
    assert_eq!(root_pass(&world).await, 2, "the frame's pass is raised");
    assert_eq!(
        world
            .count(
                "run_results",
                "call_path = 'p/w' AND status = 'lost_attempt'"
            )
            .await,
        1,
        "the lost attempt is recorded"
    );
    assert_eq!(
        home_of_run(&world).await,
        None,
        "the failover clears the home"
    );

    // The second runner gets the prepare and, by claiming it, becomes the home.
    let pass = assign(&world).await;
    assert!(
        pass.assigned
            .iter()
            .any(|a| a.job == prepare && a.runner.0 == "runner-2"),
        "{pass:?}"
    );
    let taken = claim(&world, "runner-2").await;
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(taken[0].job.id, prepare);
    assert_eq!(home_of_run(&world).await.as_deref(), Some("runner-2"));

    // The new home is lost before the prepare has finished: its lease runs out, so the prepare
    // waits for its home again, and a third runner is live.
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
             WHERE id = $1",
            &[&key(&prepare)],
        )
        .await
        .expect("the test database answers");
    let expired = world
        .queue
        .expire(retries())
        .await
        .expect("the queue answers");
    assert_eq!(expired.len(), 1, "{expired:?}");
    assert_eq!(expired[0].expiry, Expiry::Reopened);
    unsee(&world, "runner-2").await;
    live_runner(&world, "runner-3").await;
    let pass = assign(&world).await;
    assert!(pass.home_stamped.contains(&prepare), "{pass:?}");
    assert!(lost_homes(&world).await.is_empty(), "within the grace");
    past_the_grace(&world, &prepare).await;
    let report = lost_homes(&world).await;
    assert_eq!(report.len(), 1, "{report:?}");
    assert_eq!(report[0].job, prepare, "the report names the prepare");
    let written = world
        .write(Finish::HomeLost {
            job: report[0].job.clone(),
        })
        .await
        .expect("the write commits");
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    let live = prepares(&world).await;
    assert_eq!(live.len(), 1, "one prepare is stored: {live:#?}");
    assert_ne!(live[0].id, prepare, "the next report replaced it");
    assert_eq!(live[0].payload, json!({ "from": { "head": head } }));
    assert_eq!(home_of_run(&world).await, None);
}

#[tokio::test]
async fn the_running_site_resumes_with_the_charged_attempt() {
    let mut world = World::start(LINE).await;
    let (w, _) = line_waiting_on_w(&mut world).await;
    waiting_past_the_grace(&world, &w).await;
    report_and_write(&mut world, &w).await;
    world.end_prepare().await;

    // The site after the last push, `m`, is redone first.
    assert!(world.ready_path("p/w").await.is_none(), "w waits for m");
    let m = world.ready_one("m").await;
    assert_eq!(m.attempts, 0, "m was not charged");
    world.finish("m", "done").await;
    let next = world.ready_one("w").await;
    assert_ne!(next.id, w, "the waiting site gets a new job");
    assert_eq!(next.attempts, 1, "with the charged attempt");
    let stored: i32 = world
        .admin
        .query_one(
            "SELECT attempts FROM mintswarm.jobs WHERE id = $1",
            &[&key(&next.id)],
        )
        .await
        .expect("the job is stored")
        .get(0);
    assert_eq!(stored, 1);
    assert_eq!(
        world
            .count(
                "run_results",
                "call_path = 'p/w' AND status = 'lost_attempt'"
            )
            .await,
        1,
        "the results carry the one charged attempt"
    );
    let written = world.finish("w", "done").await;
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
}

#[tokio::test]
async fn a_reported_loss_before_any_push_prepares_at_the_pinned_bases() {
    let mut world = World::start(LINE).await;
    let base = "c".repeat(40);
    world.pin_item(&[("code", &base)]).await;
    let a = world.ready_one("a").await;
    waiting_past_the_grace(&world, &a.id).await;
    report_and_write(&mut world, &a.id).await;
    let live = prepares(&world).await;
    assert_eq!(live.len(), 1, "{live:#?}");
    assert_eq!(
        live[0].payload,
        json!({ "from": { "bases": { "code": base } } }),
        "before any push the failover prepares at the pinned bases"
    );
}

#[tokio::test]
async fn a_reported_rewind_job_waits_afresh_for_the_new_prepare() {
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status(
            "p/body/last",
            1,
            mintswarm_domain::pipeline::StatusKey::Failed,
        );
    let mut world = World::start(REWIND).await;
    let u = world
        .drive_to(&script, |job, _| {
            super::convert::place_of(&job.payload["place"])
                .is_ok_and(|place| super::convert::in_rewind(&place))
        })
        .await
        .expect("the rewind chain's job is ready");
    let u = u.id;
    waiting_past_the_grace(&world, &u).await;
    report_and_write(&mut world, &u).await;

    let job = world.job(&u).await.expect("the rewind job is still stored");
    assert_eq!(job.id, u);
    assert!(!stamped(&world, &u).await, "its wait starts afresh");
    assert_eq!(
        world
            .count(
                "job_blocks",
                &format!("blocked_id = {} AND reason = 'BLOCK_REASON_CAPACITY'", u.0)
            )
            .await,
        0,
        "the capacity job's edge is gone with it"
    );
    let live = prepares(&world).await;
    assert_eq!(live.len(), 1, "{live:#?}");
    let prepare = live[0].id.clone();
    let item = world.item().await;
    assert!(
        item.edges
            .iter()
            .any(|edge| edge.blocked == u && edge.blocker == prepare),
        "the new prepare blocks the rewind job"
    );

    // The second runner takes the prepare and becomes the home; once it has prepared, the next
    // pass gives it the rewind job.
    let pass = assign(&world).await;
    assert!(
        pass.assigned
            .iter()
            .any(|a| a.job == prepare && a.runner.0 == "runner-2"),
        "{pass:?}"
    );
    let taken = claim(&world, "runner-2").await;
    assert_eq!(taken.len(), 1, "{taken:?}");
    assert_eq!(home_of_run(&world).await.as_deref(), Some("runner-2"));
    let completed = world
        .queue
        .complete(
            taken[0].fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            json!({}),
            Successors::default(),
            None,
        )
        .await
        .expect("the queue answers");
    assert!(
        matches!(completed, mintswarm_proto::job::queue::Fenced::Accepted(_)),
        "{completed:?}"
    );
    let pass = assign(&world).await;
    assert!(
        pass.assigned
            .iter()
            .any(|a| a.job == u && a.runner.0 == "runner-2"),
        "{pass:?}"
    );
    assert!(!stamped(&world, &u).await);
}
