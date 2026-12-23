//! A person's cancel in `engine::step`, driven over small programs through the test applier and
//! driver of [`super::engine_drive`]: a cancel at a failed rewind's escalation, at a kept
//! `prepare`'s, the entry's or a failover's, at a failed assignment release's while the run is
//! closing, at a kept `await_merged`'s and at the escalation of the cancel path's own job, and
//! the rewind chains that go on, or are given up, once the run has given up its worktree.
//!
//! A drive spends a job outside any call with [`spend`], and cancels at an escalation with
//! [`cancel`]; every run closes as the cancel path closes it, with [`to_the_close`].

use mintswarm_domain::engine::{
    Cause, EdgeEnd, EscalationAnswer, Finished, FrameStatus, InteractionKind, JobRef, JobResult,
    LiveJob, LiveWork, Owner, PayloadChange, Plan, Planned, PlannedWork, RunEnding,
};
use mintswarm_domain::ids::{JobId, ResourceId};
use mintswarm_domain::pipeline::StatusKey;

use super::engine_drive::{DRIVE_LIMIT, Drive, Halt, Script, in_rewind};
use super::engine_failover::{chain_script, deletes, failover, rewinding};
use super::engine_rewinds::{CHAIN, DEFAULT};
use super::engine_step::program_of;

// ── Programs ─────────────────────────────────────────────────────────────────────────────────

/// Two agent calls, `a` and `b`.
const TWO: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: a
        as: b
"#;

/// As [`CHAIN`], with `undoable`'s `rewind` chain starting with a sequence call, `undo`, whose
/// frame calls `v` on the runner.
const NESTED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  m:
    impl: { kind: agent, agent: coder }
  u:
    impl: { kind: agent, agent: coder }
  v:
    impl: { kind: agent, agent: coder }
  undo:
    impl: { kind: sequence, calls: [{ call: v }] }
  undoable:
    impl: { kind: sequence, calls: [{ call: m }, { call: m, as: m2 }] }
    rewind: [undo, u]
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

/// As [`CHAIN`], with `undoable`'s `rewind` chain starting with `mark_pr_ready`, a built-in whose
/// own job runs on the plane, with an `after` hook `h` that runs on the runner.
const HOOKED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  m:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: agent, agent: coder }
  u:
    impl: { kind: agent, agent: coder }
  undoable:
    impl: { kind: sequence, calls: [{ call: m }] }
    rewind: [{ call: mark_pr_ready, after: [h] }, u]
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
"#;

/// A human call `hum` with an assignment, as a `before` hook of `y`, then `a`, whose `again`
/// rematches and whose `over` hands over to an escalation.
const ASSIGNED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again, over]
  y:
    impl: { kind: agent, agent: coder }
  hum:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: y
        before: [hum]
      - call: a
        outcome: { again: [rematch], over: [escalate, stop] }
"#;

/// A status leaves a sequence that owns a draft PR, and the root's handler exits.
const EXIT: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
  inner:
    impl:
      kind: sequence
      calls:
        - call: open_draft_pr
          with: { body: { template: "A change" } }
        - call: w
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: inner
        on_status: { failed: [{ exit: out }] }
"#;

// ── Helpers ──────────────────────────────────────────────────────────────────────────────────

/// Spends the retries of `job`, a job outside any call, and gives the escalation it is kept
/// behind.
fn spend(drive: &mut Drive<'_>, job: &JobId) -> JobId {
    let spent = drive.step(Finished::Spent { job: job.clone() });
    assert!(matches!(spent, Ok(Planned::Plan(_))), "{spent:?}");
    assert!(drive.kept.contains(job));
    kept_behind(drive, job)
}

/// The live escalation that blocks `job`.
fn kept_behind(drive: &Drive<'_>, job: &JobId) -> JobId {
    drive
        .state
        .jobs
        .iter()
        .find(|live| {
            live.work == LiveWork::Interaction(Some(InteractionKind::Escalation))
                && live.blocks.contains(job)
        })
        .expect("the escalation the job is kept behind")
        .id
        .clone()
}

/// Cancels at `escalation`, and gives the plan.
fn cancel(drive: &mut Drive<'_>, escalation: &JobId) -> Plan {
    match drive.answer(escalation, EscalationAnswer::Cancel) {
        Planned::Plan(plan) => plan,
        Planned::Closing => panic!("the cancel at {escalation:?} is refused"),
    }
}

/// Runs `drive` past closing until a plan closes it, and checks that it closed as `stopped`
/// through the cancel path: the plan that ends the cancel path's job closes the run, behind a
/// `cancelled` interaction that blocks `release`, and no frame is active.
fn to_the_close(drive: &mut Drive<'_>) {
    drive.past_closing = true;
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
    assert_eq!(drive.closed, Some(RunEnding::Stopped));
    let last = drive.history.last().unwrap();
    assert!(
        matches!(
            last.finished,
            Finished::CancelPath { .. } | Finished::Escalation { .. }
        ),
        "{:?}",
        last.finished
    );
    assert!(cancelled(&last.plan).is_some(), "{:#?}", last.plan);
    let interaction = drive
        .state
        .jobs
        .iter()
        .find(|job| job.work == LiveWork::Interaction(Some(InteractionKind::Cancelled)))
        .expect("the cancelled interaction");
    assert!(interaction.blocks.contains(&JobId("j-0".to_owned())));
    assert!(no_frame_active(drive));
}

/// What the `cancelled` interaction that `plan` inserts names as left.
fn cancelled(plan: &Plan) -> Option<&Vec<ResourceId>> {
    plan.jobs.iter().find_map(|job| match &job.work {
        PlannedWork::Cancelled { left } => Some(left),
        _ => None,
    })
}

/// Whether no frame of the run is active.
fn no_frame_active(drive: &Drive<'_>) -> bool {
    drive
        .state
        .frames
        .iter()
        .all(|frame| frame.state.status != FrameStatus::Active)
}

/// The stored resources the work item owns.
fn item_owns(drive: &Drive<'_>) -> Vec<ResourceId> {
    drive
        .state
        .resources
        .iter()
        .filter(|resource| resource.owner == Owner::WorkItem)
        .map(|resource| resource.id.clone())
        .collect()
}

/// The resources whose effect is `effect`.
fn made(drive: &Drive<'_>, effect: &str) -> Vec<ResourceId> {
    drive
        .state
        .resources
        .iter()
        .filter(|resource| resource.effect == effect)
        .map(|resource| resource.id.clone())
        .collect()
}

/// Whether `plan` moves every one of `resources` to the work item.
fn moves_to_the_item(plan: &Plan, resources: &[ResourceId]) -> bool {
    resources
        .iter()
        .all(|id| plan.moved.contains(&(id.clone(), Owner::WorkItem)))
}

/// Whether any plan of `drive` from step `from` on inserts a job at a rewind place.
fn plans_a_rewind_from(drive: &Drive<'_>, from: usize) -> bool {
    drive.history[from..].iter().any(|stepped| {
        stepped
            .plan
            .jobs
            .iter()
            .any(|job| matches!(&job.work, PlannedWork::Call { place, .. } if in_rewind(place)))
    })
}

/// The live call jobs at a rewind place.
fn live_rewinds(drive: &Drive<'_>) -> Vec<JobId> {
    drive
        .state
        .jobs
        .iter()
        .filter(|job| matches!(&job.work, LiveWork::Call { place, .. } if in_rewind(place)))
        .map(|job| job.id.clone())
        .collect()
}

/// The live escalation of a failed rewind.
fn rewind_failure(drive: &Drive<'_>) -> Option<LiveJob> {
    drive
        .state
        .jobs
        .iter()
        .find(|live| matches!(live.cause, Some(Cause::RewindFailed { .. })))
        .cloned()
}

/// Drives `CHAIN` until its rewind chain has failed: `last` fails, which restarts the run at `a`
/// and abandons `body`, and `u2` fails, whose handler `h` passes the failure up. Gives the
/// escalation.
fn failed_chain(drive: &mut Drive<'_>) -> LiveJob {
    for _ in 0..DRIVE_LIMIT {
        if let Some(escalation) = rewind_failure(drive) {
            return escalation;
        }
        let job = drive.ready().expect("a job is ready before the failure");
        drive.end(&job);
    }
    panic!("the drive reached its bound");
}

fn failing_chain_script() -> Script {
    chain_script().status("p/body/undoable/u2", 1, StatusKey::Failed)
}

// ── Criteria 3 and 6 ─────────────────────────────────────────────────────────────────────────

#[test]
fn a_cancel_at_a_failed_rewind_gives_its_chain_to_the_work_item() {
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(&program, "p", failing_chain_script());
    let escalation = failed_chain(&mut drive);
    let a = drive.job_at("p/a").expect("the waiting call");
    let reruns: Vec<JobId> = escalation
        .blocks
        .iter()
        .filter(|blocked| live_rewinds(&drive).contains(blocked))
        .cloned()
        .collect();
    assert!(!reruns.is_empty(), "the rerun waits behind the escalation");
    let tickets = made(&drive, "ticket");
    assert!(!tickets.is_empty());

    let plan = cancel(&mut drive, &escalation.id);
    assert!(deletes(&plan, &a), "{plan:#?}");
    for rerun in &reruns {
        assert!(deletes(&plan, rerun));
    }
    assert!(moves_to_the_item(&plan, &tickets), "{:?}", plan.moved);
    assert_eq!(
        plan.closing.as_ref().map(|closing| &closing.ending),
        Some(&RunEnding::Stopped)
    );
    let cancelled_at = drive.history.len();

    to_the_close(&mut drive);
    assert!(!plans_a_rewind_from(&drive, cancelled_at));
    // The cancel path's job was done, so it retired what the item owned.
    let last = &drive.history.last().unwrap().plan;
    assert_eq!(cancelled(last), Some(&Vec::new()));
    assert!(drive.state.resources.is_empty());
}

#[test]
fn a_cancel_at_the_spent_cancel_path_closes_with_what_is_left() {
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(&program, "p", failing_chain_script());
    let escalation = failed_chain(&mut drive);
    let tickets = made(&drive, "ticket");
    cancel(&mut drive, &escalation.id);
    drive.past_closing = true;
    let cancel_path = loop {
        let job = drive
            .ready()
            .expect("a job is ready before the cancel path");
        let live = drive.state.jobs.iter().find(|live| live.id == job).unwrap();
        if live.work == LiveWork::CancelPath {
            break job;
        }
        drive.end(&job);
    };
    assert_eq!(drive.closed, None);

    let escalation = spend(&mut drive, &cancel_path);
    assert_eq!(drive.closed, None);
    let plan = cancel(&mut drive, &escalation);
    assert!(deletes(&plan, &cancel_path));
    assert_eq!(plan.closed, Some(RunEnding::Stopped));
    assert!(plan.retired.is_empty());
    assert_eq!(cancelled(&plan), Some(&tickets));
    assert_eq!(item_owns(&drive), tickets);
    assert!(no_frame_active(&drive));
}

// ── Criterion 4 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_cancel_at_a_kept_entry_prepare_stops_the_run() {
    let program = program_of("two.yaml", TWO);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    let prepare = JobId("j-prepare".to_owned());
    drive.state.jobs.push(LiveJob {
        id: prepare.clone(),
        leased: false,
        work: LiveWork::Prepare,
        cause: None,
        blocks: vec![a.clone()],
    });
    let escalation = spend(&mut drive, &prepare);
    let plan = cancel(&mut drive, &escalation);
    assert!(deletes(&plan, &prepare));
    assert!(deletes(&plan, &a));
    let closing = plan.closing.expect("the run stops");
    assert_eq!(closing.ending, RunEnding::Stopped);
    assert!(closing.worktree_lost);
    to_the_close(&mut drive);
}

/// Drives `CHAIN` until its rewind chain's first job, `u1`'s hook `h` on the runner, waits behind
/// a `capacity` interaction, loses the home there, and spends the failover's `prepare`. Gives the
/// rewind job and the escalation the `prepare` is kept behind.
fn failover_prepare_kept(drive: &mut Drive<'_>) -> (JobId, JobId) {
    let job = rewinding(drive);
    drive.capacity(&job);
    let plan = drive.lose_home(&job);
    failover(&plan).expect("a prepare");
    let prepares = drive.prepares();
    assert_eq!(prepares.len(), 1);
    assert!(
        drive
            .state
            .jobs
            .iter()
            .any(|live| live.id == prepares[0] && live.blocks.contains(&job))
    );
    let escalation = spend(drive, &prepares[0]);
    (job, escalation)
}

#[test]
fn a_cancel_at_a_kept_failover_prepare_gives_up_its_bound_rewind() {
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(&program, "p", chain_script());
    let (job, escalation) = failover_prepare_kept(&mut drive);
    let tickets = made(&drive, "ticket");
    assert!(!tickets.is_empty());

    let plan = cancel(&mut drive, &escalation);
    assert!(deletes(&plan, &job));
    assert!(
        live_rewinds(&drive).is_empty(),
        "{:?}",
        live_rewinds(&drive)
    );
    assert!(moves_to_the_item(&plan, &tickets), "{:?}", plan.moved);
    let closing = plan.closing.expect("the run stops");
    assert_eq!(closing.ending, RunEnding::Stopped);
    assert!(closing.worktree_lost);
    let cancelled_at = drive.history.len();
    to_the_close(&mut drive);
    assert!(!plans_a_rewind_from(&drive, cancelled_at));
}

#[test]
fn a_leased_bound_rewind_is_marked_late_by_the_cancel() {
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(&program, "p", chain_script());
    let (job, escalation) = failover_prepare_kept(&mut drive);
    let tickets = made(&drive, "ticket");
    let lease = |drive: &mut Drive<'_>, leased: bool| {
        let live = drive.state.jobs.iter_mut().find(|live| live.id == job);
        live.unwrap().leased = leased;
    };
    lease(&mut drive, true);

    let plan = cancel(&mut drive, &escalation);
    assert!(!deletes(&plan, &job));
    assert!(
        plan.payloads
            .iter()
            .any(|update| update.job == job && update.change == PayloadChange::Late)
    );
    assert!(moves_to_the_item(&plan, &tickets), "{:?}", plan.moved);
    // The run waits for the late job, and plans no cancel path's job yet.
    drive.past_closing = true;
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Waiting);
    assert_eq!(drive.closed, None);
    assert!(
        !drive
            .state
            .jobs
            .iter()
            .any(|live| live.work == LiveWork::CancelPath)
    );

    // Once the late job has ended, the cancel path follows and closes the run.
    lease(&mut drive, false);
    drive.end(&job);
    to_the_close(&mut drive);
}

// ── Criterion 5 ──────────────────────────────────────────────────────────────────────────────

/// Drives `ASSIGNED` until `a` ends with `outcome` while the assignment's release is live, then
/// fails that release. Gives the release's escalation and the assignment.
fn failed_release<'p>(drive: &mut Drive<'p>, outcome: &str) -> (JobId, ResourceId) {
    let assign = drive.ready().unwrap();
    drive.end(&assign);
    let hum = drive.job_at("p/y/hum").expect("the human call");
    drive.end(&hum);
    let assigned = made(drive, "assign");
    assert_eq!(assigned.len(), 1);
    let release = drive
        .default_rewind_of(&assigned[0])
        .expect("the assignment's release");
    let y = drive.job_at("p/y").expect("`y`");
    drive.end(&y);
    let a = drive.job_at("p/a").expect("`a`");
    drive.end_with(
        &a,
        JobResult::Outcome {
            outcome: super::outcome(outcome),
            outputs: Vec::new(),
            facts: Vec::new(),
            made: Vec::new(),
        },
    );
    if outcome == "over" {
        let escalate = drive.job_at("p/a/escalate").expect("the `escalate` call");
        drive.end(&escalate);
    }
    assert!(drive.state.closing.is_some(), "the run is closing");
    assert_eq!(drive.closed, None, "the release keeps it open");
    drive.end(&release);
    let escalation = rewind_failure(drive).expect("the release's escalation");
    (escalation.id, assigned[0].clone())
}

fn release_script() -> Script {
    Script::default().undo_status("p/y/hum/assign", 1, StatusKey::Failed)
}

#[test]
fn a_cancel_at_a_failed_release_keeps_an_exit() {
    let program = program_of("assigned.yaml", ASSIGNED);
    let mut drive = Drive::start(&program, "p", release_script());
    let (escalation, assigned) = failed_release(&mut drive, "done");
    let plan = cancel(&mut drive, &escalation);
    assert!(plan.closing.is_none(), "{:?}", plan.closing);
    assert!(moves_to_the_item(&plan, std::slice::from_ref(&assigned)));
    assert_eq!(plan.closed, Some(RunEnding::Exit(super::outcome("done"))));
    assert!(live_rewinds(&drive).is_empty());
    assert_eq!(item_owns(&drive), [assigned]);
}

#[test]
fn a_cancel_at_a_failed_release_keeps_a_hand_over() {
    let program = program_of("assigned.yaml", ASSIGNED);
    let mut drive = Drive::start(&program, "p", release_script());
    let (escalation, assigned) = failed_release(&mut drive, "over");
    let heir = match &drive.state.closing.as_ref().unwrap().heir {
        Some(Owner::Interaction(heir)) => heir.clone(),
        other => panic!("the heir is {other:?}"),
    };
    let plan = cancel(&mut drive, &escalation);
    assert!(plan.closing.is_none(), "{:?}", plan.closing);
    assert!(
        plan.moved
            .contains(&(assigned.clone(), Owner::Interaction(JobRef::Live(heir))))
    );
    assert_eq!(plan.closed, Some(RunEnding::Failed));
}

#[test]
fn a_cancel_at_a_failed_release_turns_a_rematch_into_stopped() {
    let program = program_of("assigned.yaml", ASSIGNED);
    let mut drive = Drive::start(&program, "p", release_script());
    let (escalation, assigned) = failed_release(&mut drive, "again");
    assert_eq!(
        drive.state.closing.as_ref().map(|closing| &closing.ending),
        Some(&RunEnding::Rematched)
    );
    let cancelled_at = drive.history.len();
    let plan = cancel(&mut drive, &escalation);
    let closing = plan.closing.as_ref().expect("the closing value changes");
    assert_eq!(closing.ending, RunEnding::Stopped);
    assert_eq!(closing.heir, None);
    assert!(moves_to_the_item(&plan, std::slice::from_ref(&assigned)));
    to_the_close(&mut drive);
    let pins = drive.history[cancelled_at..].iter().any(|stepped| {
        stepped.plan.clear_pins
            || stepped
                .plan
                .jobs
                .iter()
                .any(|job| matches!(job.work, PlannedWork::Pin { .. }))
    });
    assert!(!pins, "a pin is planned");
}

// ── Criterion 9 ──────────────────────────────────────────────────────────────────────────────

/// Loses the home while `p/body/last` waits for it, and spends the failover's `prepare`, then
/// cancels at its escalation. Gives the plan of the cancel.
fn cancel_the_failover_prepare(drive: &mut Drive<'_>) -> Plan {
    let last = drive.run_until("p/body/last");
    failover(&drive.lose_home(&last)).expect("a prepare");
    let prepares = drive.prepares();
    assert_eq!(prepares.len(), 1);
    let escalation = spend(drive, &prepares[0]);
    let plan = cancel(drive, &escalation);
    let closing = plan.closing.as_ref().expect("the run stops");
    assert!(closing.worktree_lost);
    plan
}

#[test]
fn after_a_cancelled_prepare_a_plane_chain_still_rewinds() {
    let program = program_of("default.yaml", DEFAULT);
    let mut drive = Drive::start(&program, "p", Script::default());
    let plan = cancel_the_failover_prepare(&mut drive);
    let prs = made(&drive, "open_draft_pr");
    assert_eq!(prs.len(), 1);
    // The draft PR's default rewind runs on the plane, and is planned.
    let rewinds = plan
        .jobs
        .iter()
        .filter(|job| matches!(&job.work, PlannedWork::Call { place, .. } if in_rewind(place)))
        .count();
    assert_eq!(rewinds, 1, "{plan:#?}");
    to_the_close(&mut drive);
    assert!(drive.retired().contains(&prs[0]));
}

#[test]
fn after_a_cancelled_prepare_a_bound_chain_is_given_up() {
    // A bound call placed directly in the chain: `u1`'s hook `h`.
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(
        &program,
        "p",
        Script::default().makes("p/body/undoable/m", "ticket"),
    );
    let plan = cancel_the_failover_prepare(&mut drive);
    let tickets = made(&drive, "ticket");
    assert_eq!(tickets.len(), 1);
    assert!(
        !plan
            .jobs
            .iter()
            .any(|job| matches!(job.work, PlannedWork::Call { .. })),
        "{plan:#?}"
    );
    assert!(moves_to_the_item(&plan, &tickets), "{:?}", plan.moved);
    let body = drive.frame_at("p/body");
    assert_eq!(drive.frame(&body).state.status, FrameStatus::Abandoned);
    to_the_close(&mut drive);

    // A bound call inside a frame that a call of the chain entered: `undo`'s `v`.
    let program = program_of("nested.yaml", NESTED);
    let mut drive = Drive::start(
        &program,
        "p",
        Script::default().makes("p/body/undoable/m", "ticket"),
    );
    let plan = cancel_the_failover_prepare(&mut drive);
    let tickets = made(&drive, "ticket");
    assert_eq!(tickets.len(), 1);
    assert!(
        !plan
            .jobs
            .iter()
            .any(|job| matches!(job.work, PlannedWork::Call { .. })),
        "{plan:#?}"
    );
    assert!(moves_to_the_item(&plan, &tickets), "{:?}", plan.moved);
    let undo = drive.frame_at("p/body/undoable/undo");
    assert_eq!(drive.frame(&undo).state.status, FrameStatus::Abandoned);
    assert!(
        plan.frames
            .iter()
            .all(|frame| frame.state.status == FrameStatus::Abandoned)
    );
    to_the_close(&mut drive);
}

#[test]
fn after_a_cancelled_prepare_a_bound_hook_gives_its_chain_up() {
    let program = program_of("hooked.yaml", HOOKED);
    let script = Script::default().makes("p/body/undoable/m", "ticket");
    let mut drive = Drive::start(&program, "p", script);
    let plan = cancel_the_failover_prepare(&mut drive);
    let tickets = made(&drive, "ticket");
    assert_eq!(tickets.len(), 1);
    // The chain's first call runs on the plane, and is planned.
    let planned: Vec<_> = plan
        .jobs
        .iter()
        .filter(|job| matches!(&job.work, PlannedWork::Call { place, .. } if in_rewind(place)))
        .collect();
    assert_eq!(planned.len(), 1, "{plan:#?}");
    let ready = drive.ready().expect("the chain's first call");
    let live = drive.state.jobs.iter().find(|job| job.id == ready).unwrap();
    assert!(matches!(&live.work, LiveWork::Call { place, .. } if in_rewind(place)));

    // Its end would plan the `after` hook on the runner: the chain is given up instead, and the
    // call's result is still recorded.
    let Planned::Plan(plan) = drive.end(&ready) else {
        panic!("the end of the chain's first call is refused");
    };
    assert!(
        !plan
            .jobs
            .iter()
            .any(|job| matches!(job.work, PlannedWork::Call { .. })),
        "{plan:#?}"
    );
    // No edge names a job that the plan does not insert.
    let jobs = plan.jobs.len();
    let named = |end: &EdgeEnd| matches!(end, EdgeEnd::Job(JobRef::New(index)) if *index >= jobs);
    assert!(
        !plan
            .edges
            .iter()
            .any(|edge| named(&edge.blocked) || named(&edge.blocker)),
        "{plan:#?}"
    );
    assert_eq!(plan.results.len(), 1, "{:?}", plan.results);
    assert!(moves_to_the_item(&plan, &tickets), "{:?}", plan.moved);
    to_the_close(&mut drive);
}

// ── A kept `await_merged` ────────────────────────────────────────────────────────────────────

/// Adds a live `await_merged` to `drive`, and gives it.
fn await_merged(drive: &mut Drive<'_>) -> JobId {
    let job = JobId("j-await".to_owned());
    drive.state.jobs.push(LiveJob {
        id: job.clone(),
        leased: false,
        work: LiveWork::AwaitMerged,
        cause: None,
        blocks: Vec::new(),
    });
    job
}

#[test]
fn a_cancel_at_a_kept_await_merged_stops_an_active_run() {
    let program = program_of("two.yaml", TWO);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    let job = await_merged(&mut drive);
    let escalation = spend(&mut drive, &job);
    let plan = cancel(&mut drive, &escalation);
    assert!(deletes(&plan, &job));
    assert!(deletes(&plan, &a));
    let closing = plan.closing.expect("the run stops");
    assert_eq!(closing.ending, RunEnding::Stopped);
    assert!(!closing.worktree_lost);
    to_the_close(&mut drive);
}

#[test]
fn a_cancel_at_a_kept_await_merged_keeps_an_exit() {
    let program = program_of("exit.yaml", EXIT);
    let script = Script::default().status("p/inner/w", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
    assert_eq!(
        drive.state.closing.as_ref().map(|closing| &closing.ending),
        Some(&RunEnding::Exit(super::outcome("out")))
    );
    assert_eq!(live_rewinds(&drive).len(), 1, "the draft PR's rewind runs");
    let job = await_merged(&mut drive);
    let escalation = spend(&mut drive, &job);
    let plan = cancel(&mut drive, &escalation);
    assert!(deletes(&plan, &job));
    assert!(plan.closing.is_none());
    assert_eq!(plan.closed, None);
    drive.past_closing = true;
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
    assert_eq!(drive.closed, Some(RunEnding::Exit(super::outcome("out"))));
    assert!(
        !drive
            .state
            .jobs
            .iter()
            .any(|live| live.work == LiveWork::AwaitMerged)
    );
}
