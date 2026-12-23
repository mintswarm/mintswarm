//! The failover restart of `engine::step`, driven over small programs through the test applier
//! and driver of [`super::engine_drive`]: the new `prepare` and its head, the restart target and
//! pass, the charge and its cap, the jobs a failover deletes and keeps, a closing plan, and the
//! rewind chains that go on.
//!
//! A drive loses its home with [`Drive::lose_home`], and ends the new `prepare` as the queue would
//! with [`Drive::prepared`]. Every failover plan clears the run's home ([`failover`]).

use mintswarm_domain::engine::{
    Cause, EdgeEnd, EdgeReason, EscalationAnswer, FrameRef, FrameState, InteractionKind, JobRef,
    LiveJob, LiveWork, NewEdge, Plan, Planned, PlannedWork, ReportedFact, ResultEnd, RunEnding,
    StepError,
};
use mintswarm_domain::ids::{FrameId, JobId, RevId};
use mintswarm_domain::pipeline::StatusKey;
use mintswarm_domain::pipeline::load::{CallPlace, PlaceChain};

use super::engine_drive::{DRIVE_LIMIT, Drive, Script, in_rewind, name};
use super::engine_rewinds::CHAIN;
use super::engine_step::program_of;
use super::path;

// ── Programs ─────────────────────────────────────────────────────────────────────────────────

/// Six agent call sites, `a` to `e` and `last`; `b` pushes in the scripts. `e` handles `failed`
/// with `k`, and `c` does too when `handled`.
fn line(handled: bool) -> String {
    let on_c = if handled {
        "on_status: { failed: [k] }"
    } else {
        ""
    };
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  k:
    impl: {{ kind: agent, agent: coder }}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
      - call: a
        as: b
      - call: a
        as: c
        {on_c}
      - call: a
        as: d
      - call: a
        as: e
        on_status: {{ failed: [k] }}
      - call: a
        as: last
"#
    )
}

/// `w` and `c` produce a plan, `b` pushes in between, and `r` reads both plans by forward
/// references.
const READS: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
  r:
    impl: { kind: agent, agent: coder }
    inputs: { first: plan, second: plan }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
      - call: a
        as: b
      - call: w
        as: c
      - call: r
        with: { first: w:plan, second: c:plan }
"#;

/// `a` to `d`, then `e`, whose call site has the agent `h` as a `before` and an `after` hook,
/// and the human `hu` as a second `before` hook in `hooks`; `e` handles `failed` with `k`.
fn hooked(before: &str) -> String {
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  h:
    impl: {{ kind: agent, agent: coder }}
  k:
    impl: {{ kind: agent, agent: coder }}
  hu:
    impl: {{ kind: human, who: {{ action: approve }}, prompt: "Well?" }}
    outcomes: [approve]
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
      - call: a
        as: b
      - call: a
        as: c
      - call: a
        as: d
      - call: a
        as: e
        before: {before}
        after: [h]
        on_status: {{ failed: [k] }}
      - call: a
        as: last
"#
    )
}

/// `a`, a human call `hm` with its `assign` hook, then `e`, whose `again` restarts `a`; at the
/// guard's `max` of 1 its `exceeded` chain runs the agent `x`.
const HELD: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  x:
    impl: { kind: agent, agent: coder }
  hm:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: e, max: 1, exceeded: [x] }]
      - call: hm
      - call: a
        as: e
        outcome: { again: [{ restart: a }] }
"#;

/// `a`, `b` and `c`, whose `again` restarts `b`; nothing pushes.
const UNPUSHED: &str = r#"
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
      - call: a
        as: b
        rounds: [{ from: c, max: 3, exceeded: [skip] }]
      - call: a
        as: c
        outcome: { again: [{ restart: b }] }
"#;

// ── Helpers ──────────────────────────────────────────────────────────────────────────────────

/// The program of `line(handled)`.
fn line_program(handled: bool) -> mintswarm_domain::pipeline::load::CompiledProgram {
    program_of("line.yaml", &line(handled))
}

/// Checks what every failover plan holds: the home cleared, no finished job, and at most one new
/// `prepare`, which blocks `release`. Gives that `prepare`'s index and head.
pub(super) fn failover(plan: &Plan) -> Option<(usize, Option<RevId>)> {
    assert!(plan.clear_home, "the plan clears the home: {plan:#?}");
    assert_eq!(plan.finished, None);
    let prepares: Vec<(usize, Option<RevId>)> = plan
        .jobs
        .iter()
        .enumerate()
        .filter_map(|(index, job)| match &job.work {
            PlannedWork::Prepare { head } => Some((index, head.clone())),
            _ => None,
        })
        .collect();
    assert!(prepares.len() <= 1, "{prepares:?}");
    let prepare = prepares.into_iter().next()?;
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::New(prepare.0)),
        reason: EdgeReason::Pipeline,
    }));
    Some(prepare)
}

/// The index of the call job `plan` inserts at the site `site` itself, of no rewind chain.
fn planned_site(plan: &Plan, site: &str) -> Option<usize> {
    plan.jobs.iter().position(|job| {
        matches!(&job.work, PlannedWork::Call { place, .. }
            if place.site == name(site) && place.steps.is_empty())
    })
}

/// The index of the first call job `plan` inserts, in a frame that exists, that calls `call`.
fn planned_calling(drive: &Drive<'_>, plan: &Plan, call: &str) -> Option<usize> {
    plan.jobs.iter().position(|job| match &job.work {
        PlannedWork::Call {
            frame: FrameRef::Stored(frame),
            place,
            ..
        } => drive.placed(frame, place).site.call == name(call),
        _ => false,
    })
}

/// Whether the job the plan inserts at `blocker` blocks the one at `blocked`.
fn new_blocks(plan: &Plan, blocker: usize, blocked: usize) -> bool {
    plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Job(JobRef::New(blocked)),
        blocker: EdgeEnd::Job(JobRef::New(blocker)),
        reason: EdgeReason::Pipeline,
    })
}

/// Whether the plan deletes `job`.
pub(super) fn deletes(plan: &Plan, job: &JobId) -> bool {
    plan.deletions.iter().any(|deletion| deletion.job == *job)
}

/// The ends of the results recorded at the call path `at`, in commit order.
fn ends_at(drive: &Drive<'_>, at: &str) -> Vec<ResultEnd> {
    let at = path(at);
    drive
        .state
        .results
        .iter()
        .filter(|result| result.path == at)
        .map(|result| result.end.clone())
        .collect()
}

/// The ends that `plan` records at the call path `at`.
fn planned_ends(plan: &Plan, at: &str) -> Vec<ResultEnd> {
    let at = path(at);
    plan.results
        .iter()
        .filter(|result| result.path == at)
        .map(|result| result.end.clone())
        .collect()
}

/// The root frame's state.
fn root(drive: &Drive<'_>) -> FrameState {
    drive.frame(&FrameId("f-0".to_owned())).state.clone()
}

/// The live job `job`.
fn live<'d>(drive: &'d Drive<'_>, job: &JobId) -> &'d LiveJob {
    drive
        .state
        .jobs
        .iter()
        .find(|live| live.id == *job)
        .unwrap()
}

/// The place of the live call job `job`.
pub(super) fn place_of(drive: &Drive<'_>, job: &JobId) -> CallPlace {
    match &live(drive, job).work {
        LiveWork::Call { place, .. } => place.clone(),
        other => panic!("{job:?} is {other:?}"),
    }
}

/// The failed status a failover gives at the cap.
fn home_lost() -> ResultEnd {
    ResultEnd::Status {
        status: StatusKey::Failed,
        cause: Some(Cause::HomeLost),
    }
}

/// The live jobs that are ready, as [`Drive::ready`] finds them.
fn all_ready(drive: &Drive<'_>) -> Vec<JobId> {
    drive
        .state
        .jobs
        .iter()
        .filter(|job| matches!(job.work, LiveWork::Call { .. }) && !job.leased)
        .filter(|job| {
            !drive
                .state
                .jobs
                .iter()
                .any(|other| other.blocks.contains(&job.id))
        })
        .map(|job| job.id.clone())
        .collect()
}

/// Ends ready jobs until a ready job stands at a place whose last step `last` accepts, and gives
/// it.
fn ready_where(drive: &mut Drive<'_>, last: impl Fn(&CallPlace) -> bool) -> JobId {
    for _ in 0..DRIVE_LIMIT {
        let job = drive.ready().expect("a job is ready");
        if last(&place_of(drive, &job)) {
            return job;
        }
        drive.end(&job);
    }
    panic!("the drive reached its bound");
}

// ── Criterion 1 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_failover_prepares_from_the_last_push_and_restarts_after_it() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let e = drive.run_until("p/e");
    let before = root(&drive);
    let plan = drive.lose_home(&e);

    let (prepare, head) = failover(&plan).expect("a prepare");
    assert_eq!(head, Some(RevId("p/b@1".to_owned())));
    let after = root(&drive);
    // `c` stands at position 2, and is the first site that ran after `b`'s push.
    assert_eq!(after.pass_targets, [2]);
    assert_eq!(after.position, 2);
    assert_eq!(after.counters, before.counters);
    assert!(deletes(&plan, &e));
    let c = planned_site(&plan, "c").expect("the redone call");
    assert!(new_blocks(&plan, prepare, c));
    assert_eq!(planned_ends(&plan, "p/e"), [ResultEnd::LostAttempt]);
    // Nothing is ready until the new `prepare` has ended, and then the redone `c`.
    assert_eq!(drive.ready(), None);
    drive.prepared();
    let ready = drive.ready().expect("the redone call");
    assert_eq!(place_of(&drive, &ready).pass, 2);
    assert_eq!(drive.job_at("p/c"), Some(ready));
}

#[test]
fn a_late_push_gives_the_head_and_not_the_target() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let e = drive.run_until("p/e");
    // A late job at `d` reports a push after `d`'s own result.
    let mut late = drive
        .state
        .results
        .iter()
        .find(|result| result.path == path("p/d"))
        .unwrap()
        .clone();
    late.late = true;
    late.facts = vec![ReportedFact::Pushed(RevId("late".to_owned()))];
    drive.state.results.push(late);
    let plan = drive.lose_home(&e);
    let (_, head) = failover(&plan).expect("a prepare");
    assert_eq!(head, Some(RevId("late".to_owned())));
    assert_eq!(root(&drive).pass_targets, [2]);
}

// ── Criterion 2 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn references_after_a_failover_resolve_to_the_redone_revisions() {
    let program = program_of("reads.yaml", READS);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let r = drive.run_until("p/r");
    let plan = drive.lose_home(&r);
    failover(&plan).expect("a prepare");
    assert_eq!(root(&drive).pass_targets, [2]);
    drive.prepared();
    let r = drive.run_until("p/r");
    let bound = &drive.bindings[&r];
    let pass_of = |input: &str| match bound.inputs.get(&name(input)) {
        Some(mintswarm_domain::engine::BoundInput::Revision(revision)) => (
            revision.revision.key.place.site.clone(),
            revision.revision.key.place.pass,
        ),
        other => panic!("{input} is bound to {other:?}"),
    };
    // `w` stands above the target and keeps its first revision; `c`, at the target, is redone.
    assert_eq!(pass_of("first"), (name("w"), 1));
    assert_eq!(pass_of("second"), (name("c"), 2));
}

// ── Criterion 3 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn losses_two_sites_after_the_target_reach_the_cap() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    for loss in 1..=3 {
        let e = drive.run_until("p/e");
        if loss > 1 {
            // Its job starts with the attempts charged so far.
            let attempts = drive
                .history
                .iter()
                .rev()
                .flat_map(|stepped| stepped.plan.jobs.iter())
                .find_map(|job| match &job.work {
                    PlannedWork::Call { place, .. }
                        if place.site == name("e") && place.steps.is_empty() =>
                    {
                        Some(job.attempts)
                    }
                    _ => None,
                });
            assert_eq!(attempts, Some(loss - 1));
        }
        let plan = drive.lose_home(&e);
        let (prepare, _) = failover(&plan).expect("a prepare");
        if loss < 3 {
            assert_eq!(planned_ends(&plan, "p/e"), [ResultEnd::LostAttempt]);
            drive.prepared();
            continue;
        }
        assert_eq!(planned_ends(&plan, "p/e"), [home_lost()]);
        // `failed` goes to `e`'s handler, which waits for the new `prepare`; nothing restarts.
        let k = planned_calling(&drive, &plan, "k").expect("the handler");
        assert!(new_blocks(&plan, prepare, k));
        assert_eq!(planned_site(&plan, "c"), None);
    }
    // `c` and `d` finished in every pass.
    for at in ["p/c", "p/d"] {
        let finished = ends_at(&drive, at)
            .into_iter()
            .filter(|end| matches!(end, ResultEnd::Outcome(_)))
            .count();
        assert_eq!(finished, 3, "{at}");
    }
    assert_eq!(root(&drive).pass_targets, [2, 2]);
}

#[test]
fn losses_at_an_after_hook_reach_the_cap() {
    let program = program_of("hooked.yaml", &hooked("[h]"));
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let after = |place: &CallPlace| {
        place
            .steps
            .last()
            .is_some_and(|step| matches!(step.chain, PlaceChain::SiteAfter { .. }))
    };
    for loss in 1..=3 {
        let h = ready_where(&mut drive, after);
        let at = drive.path(&FrameId("f-0".to_owned()), &place_of(&drive, &h));
        let plan = drive.lose_home(&h);
        let (prepare, _) = failover(&plan).expect("a prepare");
        let ends: Vec<&ResultEnd> = plan
            .results
            .iter()
            .filter(|result| result.path == at)
            .map(|result| &result.end)
            .collect();
        if loss < 3 {
            assert_eq!(ends, [&ResultEnd::LostAttempt]);
            drive.prepared();
            continue;
        }
        // The `before` hook `h` finished each time and charged nothing; the `after` one fails,
        // and so does `e`, whose handler waits for the new `prepare`.
        assert!(ends.contains(&&home_lost()), "{ends:?}");
        let k = planned_calling(&drive, &plan, "k").expect("the handler");
        assert!(new_blocks(&plan, prepare, k));
    }
    let before_h = drive
        .state
        .results
        .iter()
        .filter(|result| {
            result.place.site == name("e")
                && result
                    .place
                    .steps
                    .last()
                    .is_some_and(|step| step.chain == PlaceChain::SiteBefore)
                && matches!(result.end, ResultEnd::Outcome(_))
        })
        .count();
    assert_eq!(before_h, 3);
}

// ── Criterion 4 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_failover_at_a_bound_hook_deletes_its_batch() {
    let program = program_of("hooked.yaml", &hooked("[h, hu]"));
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let before = |place: &CallPlace| {
        place
            .steps
            .last()
            .is_some_and(|step| step.chain == PlaceChain::SiteBefore)
    };
    let h = ready_where(&mut drive, before);
    let pass = place_of(&drive, &h).pass;
    let batch: Vec<JobId> = drive
        .state
        .jobs
        .iter()
        .filter(|job| matches!(&job.work, LiveWork::Call { place, .. } if place.site == name("e")))
        .map(|job| job.id.clone())
        .collect();
    // `h`, the human `hu` behind it, and `e`'s own job behind both.
    assert_eq!(batch.len(), 3, "{batch:?}");
    let plan = drive.lose_home(&h);
    failover(&plan).expect("a prepare");
    for job in &batch {
        assert!(deletes(&plan, job), "{job:?}");
    }
    let old = drive.state.jobs.iter().any(|job| {
        matches!(&job.work, LiveWork::Call { place, .. } if place.pass == pass) && !job.leased
    });
    assert!(!old, "a call job of the old pass is left");
    drive.prepared();
    let ready = all_ready(&drive);
    assert_eq!(ready.len(), 1, "{ready:?}");
    let place = place_of(&drive, &ready[0]);
    assert_eq!((place.site, place.pass), (name("c"), pass + 1));
}

// ── Criterion 5 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_failover_keeps_releases_and_escalations_and_drops_the_hold() {
    let program = program_of("held.yaml", HELD);
    let script = Script::default()
        .visit("p/e", 1, "again")
        .visit("p/e", 2, "again")
        .visit("p/e", 3, "again");
    let mut drive = Drive::start(&program, "p", script);
    // The release of `hm`'s assignment in the second pass is left live.
    let x = loop {
        let job = drive.ready().expect("a job is ready");
        let place = place_of(&drive, &job);
        if in_rewind(&place) && place.pass == 2 {
            drive.held.insert(job);
            continue;
        }
        if drive.placed(&FrameId("f-0".to_owned()), &place).site.call == name("x") {
            break job;
        }
        drive.end(&job);
    };
    let release = drive.held.iter().next().cloned().expect("a live release");
    assert!(root(&drive).hold.is_some());
    let escalation = JobId("j-escalation".to_owned());
    let item_release = drive
        .state
        .jobs
        .iter()
        .find(|job| job.work == LiveWork::Release)
        .unwrap()
        .id
        .clone();
    drive.state.jobs.push(LiveJob {
        id: escalation.clone(),
        leased: false,
        work: LiveWork::Interaction(Some(InteractionKind::Escalation)),
        cause: None,
        blocks: vec![item_release],
    });

    let plan = drive.lose_home(&x);
    failover(&plan).expect("a prepare");
    assert!(!deletes(&plan, &release));
    assert!(!deletes(&plan, &escalation));
    assert!(deletes(&plan, &x));
    assert_eq!(root(&drive).hold, None);

    // The release goes on, and a later cancelled transfer holds again.
    drive.held.clear();
    drive.prepared();
    for _ in 0..DRIVE_LIMIT {
        if root(&drive).hold.is_some() {
            return;
        }
        let job = drive.ready().expect("a job is ready");
        drive.end(&job);
    }
    panic!("no new hold");
}

// ── Criterion 6 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn losses_during_a_failover_prepare_charge_the_waiting_call() {
    let program = line_program(true);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let e = drive.run_until("p/e");
    failover(&drive.lose_home(&e)).expect("a prepare");
    for loss in 1..=3 {
        let prepares = drive.prepares();
        assert_eq!(prepares.len(), 1);
        let plan = drive.lose_home(&prepares[0]);
        let (prepare, _) = failover(&plan).expect("a prepare");
        assert!(deletes(&plan, &prepares[0]));
        assert_eq!(drive.prepares().len(), 1);
        if loss < 3 {
            assert_eq!(planned_ends(&plan, "p/c"), [ResultEnd::LostAttempt]);
            continue;
        }
        assert_eq!(planned_ends(&plan, "p/c"), [home_lost()]);
        let k = planned_calling(&drive, &plan, "k").expect("the handler");
        assert!(new_blocks(&plan, prepare, k));
    }
    let lost = ends_at(&drive, "p/c")
        .into_iter()
        .filter(|end| *end == ResultEnd::LostAttempt)
        .count();
    assert_eq!(lost, 2);
    assert_eq!(ends_at(&drive, "p/e"), [ResultEnd::LostAttempt]);
}

#[test]
fn a_lost_home_during_the_entrys_prepare() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    let entry = JobId("j-prepare".to_owned());
    drive.state.jobs.push(LiveJob {
        id: entry.clone(),
        leased: false,
        work: LiveWork::Prepare,
        cause: None,
        blocks: vec![a.clone()],
    });
    let plan = drive.lose_home(&entry);
    let (prepare, head) = failover(&plan).expect("a prepare");
    assert_eq!(head, None);
    assert!(deletes(&plan, &entry));
    assert!(deletes(&plan, &a));
    assert_eq!(planned_ends(&plan, "p/a"), [ResultEnd::LostAttempt]);
    let redone = planned_site(&plan, "a").unwrap();
    assert!(new_blocks(&plan, prepare, redone));
    assert_eq!(root(&drive).pass_targets, [0]);
}

// ── Criterion 7 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_failover_that_closes_the_run_leaves_no_prepare() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let e = drive.run_until("p/e");
    failover(&drive.lose_home(&e)).expect("a prepare");
    for loss in 1..=3 {
        let prepares = drive.prepares();
        let plan = drive.lose_home(&prepares[0]);
        if loss < 3 {
            failover(&plan).expect("a prepare");
            continue;
        }
        assert_eq!(failover(&plan), None, "{plan:#?}");
        assert_eq!(plan.closed, Some(RunEnding::Failed));
        assert!(deletes(&plan, &prepares[0]));
    }
    assert!(drive.prepares().is_empty());
    assert_eq!(drive.closed, Some(RunEnding::Failed));
}

// ── Criterion 9 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_failover_before_any_push() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    let plan = drive.lose_home(&a);
    let (_, head) = failover(&plan).expect("a prepare");
    assert_eq!(head, None);
    assert_eq!(root(&drive).pass_targets, [0]);
    assert_eq!(planned_ends(&plan, "p/a"), [ResultEnd::LostAttempt]);
}

#[test]
fn a_failover_before_any_push_in_the_second_pass() {
    let program = program_of("unpushed.yaml", UNPUSHED);
    let script = Script::default().visit("p/c", 1, "again");
    let mut drive = Drive::start(&program, "p", script);
    let c = drive.run_until("p/c");
    drive.end(&c);
    assert_eq!(root(&drive).pass_targets, [1]);
    let c = drive.run_until("p/c");
    assert_eq!(place_of(&drive, &c).pass, 2);
    let plan = drive.lose_home(&c);
    let (_, head) = failover(&plan).expect("a prepare");
    assert_eq!(head, None);
    // `a` ran only in the first pass, and nothing the frame committed survives.
    assert_eq!(root(&drive).pass_targets, [1, 0]);
    assert_eq!(planned_ends(&plan, "p/c"), [ResultEnd::LostAttempt]);
}

// ── Criteria 10 and 11 ───────────────────────────────────────────────────────────────────────

/// Drives `CHAIN` until `last` has ended and the rewind chain's first job is ready, and gives
/// that job.
pub(super) fn rewinding(drive: &mut Drive<'_>) -> JobId {
    let last = drive.run_until("p/body/last");
    drive.end(&last);
    let job = drive.ready().expect("the chain's first job");
    assert!(in_rewind(&place_of(drive, &job)));
    job
}

/// The script of `CHAIN` whose `undoable` makes one resource and whose `last` fails once.
pub(super) fn chain_script() -> Script {
    Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed)
}

/// Checks that `plan` keeps the live rewind job `job`, blocked by the new `prepare`, deletes the
/// `capacity` interaction `capacity`, and marks the job's wait afresh.
fn kept(plan: &Plan, job: &JobId, capacity: &JobId) {
    let (prepare, _) = failover(plan).expect("a prepare");
    assert!(!deletes(plan, job));
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Job(JobRef::Live(job.clone())),
        blocker: EdgeEnd::Job(JobRef::New(prepare)),
        reason: EdgeReason::Pipeline,
    }));
    assert!(deletes(plan, capacity));
    assert!(plan.home_waits.contains(job), "{:?}", plan.home_waits);
    for waits in &plan.home_waits {
        assert!(plan.edges.contains(&NewEdge {
            blocked: EdgeEnd::Job(JobRef::Live(waits.clone())),
            blocker: EdgeEnd::Job(JobRef::New(prepare)),
            reason: EdgeReason::Pipeline,
        }));
    }
}

#[test]
fn a_failover_keeps_a_rewind_chain() {
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(&program, "p", chain_script());
    let job = rewinding(&mut drive);
    let made: Vec<_> = drive
        .state
        .resources
        .iter()
        .map(|resource| resource.id.clone())
        .collect();
    let capacity = drive.capacity(&job);
    let plan = drive.lose_home(&job);
    kept(&plan, &job, &capacity);
    // The root frame restarts at `a`, behind the running chain and the new `prepare`.
    let a = planned_site(&plan, "a").expect("the redone call");
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Job(JobRef::New(a)),
        blocker: EdgeEnd::Job(JobRef::Live(job.clone())),
        reason: EdgeReason::Pipeline,
    }));
    drive.prepared();
    for _ in 0..DRIVE_LIMIT {
        if !drive.retired().is_empty() {
            break;
        }
        let next = drive.ready().expect("the chain goes on");
        assert!(in_rewind(&place_of(&drive, &next)));
        drive.end(&next);
    }
    assert_eq!(drive.retired(), made);
    assert_eq!(drive.ready(), drive.job_at("p/a"));
}

#[test]
fn a_failover_at_the_cap_fails_the_chain() {
    let program = program_of("chain.yaml", CHAIN);
    let mut drive = Drive::start(&program, "p", chain_script());
    let job = rewinding(&mut drive);
    for loss in 1..=3 {
        let plan = drive.lose_home(&job);
        let (prepare, _) = failover(&plan).expect("a prepare");
        if loss < 3 {
            assert!(!deletes(&plan, &job));
            continue;
        }
        assert!(deletes(&plan, &job));
        let escalation = plan
            .jobs
            .iter()
            .position(|new| {
                matches!(
                    new.work,
                    PlannedWork::Escalation {
                        cause: Some(Cause::RewindFailed { .. })
                    }
                )
            })
            .expect("the chain's escalation");
        // The rerun, at run 2, waits for the escalation and the new `prepare`, and starts with
        // no charge.
        let rerun: Vec<usize> = plan
            .jobs
            .iter()
            .enumerate()
            .filter(
                |(_, new)| matches!(&new.work, PlannedWork::Call { place, .. } if in_rewind(place)),
            )
            .map(|(index, _)| index)
            .collect();
        assert!(!rerun.is_empty());
        let first = rerun[0];
        assert_eq!(plan.jobs[first].attempts, 0);
        assert!(plan.edges.contains(&NewEdge {
            blocked: EdgeEnd::Job(JobRef::New(first)),
            blocker: EdgeEnd::Job(JobRef::New(escalation)),
            reason: EdgeReason::Interaction,
        }));
        assert!(new_blocks(&plan, prepare, first));
    }
    let escalation = drive
        .state
        .jobs
        .iter()
        .find(|live| matches!(live.cause, Some(Cause::RewindFailed { .. })))
        .unwrap()
        .id
        .clone();
    let Planned::Plan(_) = drive.answer(&escalation, EscalationAnswer::Continue) else {
        panic!("the answer is refused");
    };
    drive.prepared();
    let rerun = drive.ready().expect("the rerun");
    let place = place_of(&drive, &rerun);
    assert!(
        place
            .steps
            .iter()
            .any(|step| step.chain == PlaceChain::Rewind { run: 2 })
    );
}

#[test]
fn a_closing_run_keeps_its_rewind_through_a_failover() {
    let program = program_of("chain.yaml", CHAIN);
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .visit("p/body/last", 1, "again");
    let mut drive = Drive::start(&program, "p", script);
    drive.past_closing = true;
    let job = rewinding(&mut drive);
    assert!(drive.state.closing.is_some());
    let capacity = drive.capacity(&job);
    let plan = drive.lose_home(&job);
    kept(&plan, &job, &capacity);
    let calls = plan
        .jobs
        .iter()
        .any(|new| matches!(new.work, PlannedWork::Call { .. }));
    assert!(!calls, "{plan:#?}");
    assert_eq!(plan.closed, None);
    drive.prepared();
    assert_eq!(drive.closed, None);
    for _ in 0..DRIVE_LIMIT {
        if drive.closed.is_some() {
            break;
        }
        let next = drive.ready().expect("the chain goes on");
        drive.end(&next);
    }
    assert_eq!(drive.closed, Some(RunEnding::Rematched));
}

#[test]
fn a_failover_keeps_a_failed_chains_rerun() {
    let program = program_of("chain.yaml", CHAIN);
    let script = chain_script().status("p/body/undoable/u2", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    drive.past_closing = true;
    for _ in 0..DRIVE_LIMIT {
        if drive
            .state
            .jobs
            .iter()
            .any(|live| matches!(live.cause, Some(Cause::RewindFailed { .. })))
        {
            break;
        }
        let job = drive.ready().expect("a job is ready before the failure");
        drive.end(&job);
    }
    let escalation = drive
        .state
        .jobs
        .iter()
        .find(|live| matches!(live.cause, Some(Cause::RewindFailed { .. })))
        .unwrap()
        .clone();
    let rerun = escalation
        .blocks
        .iter()
        .find(|blocked| {
            drive.state.jobs.iter().any(|live| {
                live.id == **blocked
                    && matches!(&live.work, LiveWork::Call { place, .. } if in_rewind(place))
            })
        })
        .cloned()
        .expect("the rerun waits behind the escalation");
    let a = drive.job_at("p/a").expect("the waiting call");
    let capacity = drive.capacity(&rerun);
    let plan = drive.lose_home(&a);
    kept(&plan, &rerun, &capacity);
    assert!(!deletes(&plan, &escalation.id));
    let Planned::Plan(_) = drive.answer(&escalation.id, EscalationAnswer::Continue) else {
        panic!("the answer is refused");
    };
    drive.prepared();
    assert_eq!(drive.ready(), Some(rerun));
}

// ── Extra checks ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_late_waiting_job_is_deleted_uncharged() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let e = drive.run_until("p/e");
    let capacity = drive.capacity(&e);
    let job = drive.state.jobs.iter_mut().find(|job| job.id == e).unwrap();
    let LiveWork::Call { late, .. } = &mut job.work else {
        unreachable!()
    };
    *late = true;
    let plan = drive.lose_home(&e);
    failover(&plan).expect("a prepare");
    assert!(deletes(&plan, &e));
    assert!(deletes(&plan, &capacity));
    assert!(plan.results.is_empty(), "{:?}", plan.results);
    assert_eq!(root(&drive).pass_targets, [2]);
}

#[test]
fn a_lost_home_naming_release_is_refused() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default());
    let release = JobId("j-0".to_owned());
    assert_eq!(
        drive.try_lose_home(&release),
        Err(StepError::UnknownJob(release))
    );
}

#[test]
fn a_lost_home_naming_a_leased_job_is_refused() {
    let program = line_program(false);
    let mut drive = Drive::start(&program, "p", Script::default().pushes("p/b"));
    let e = drive.run_until("p/e");
    drive
        .state
        .jobs
        .iter_mut()
        .find(|job| job.id == e)
        .unwrap()
        .leased = true;
    assert_eq!(
        drive.try_lose_home(&e),
        Err(StepError::UnknownJob(e.clone()))
    );
    drive
        .state
        .jobs
        .iter_mut()
        .find(|job| job.id == e)
        .unwrap()
        .leased = false;
    failover(&drive.lose_home(&e)).expect("a prepare");
    let prepare = drive.prepares().pop().unwrap();
    drive
        .state
        .jobs
        .iter_mut()
        .find(|job| job.id == prepare)
        .unwrap()
        .leased = true;
    assert_eq!(
        drive.try_lose_home(&prepare),
        Err(StepError::UnknownJob(prepare))
    );
}
