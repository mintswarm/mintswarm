//! The rewinds of `engine::step`, driven over small programs with `rewind:` chains through the
//! test applier and driver of [`super::engine_drive`]: which chain undoes a resource, the order
//! the chains run in, their failures and reruns, the release of assignments, the edges into a new
//! `assign`, and the close of a run after its last rewind.
//!
//! A scenario makes resources with the drive's `makes`, by call path, so that a frame can own as
//! many as it needs.

use mintswarm_domain::engine::{
    Bound, Cause, DeletionReason, EdgeEnd, EdgeReason, EscalationAnswer, Fate, Finished, FrameRef,
    FrameStatus, JobRef, JobResult, LiveWork, NewEdge, NewJob, Owner, PayloadChange, Plan, Planned,
    PlannedWork, PreviousRun, ResultEnd, RunEnding,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId};
use mintswarm_domain::pipeline::builtins::Executor;
use mintswarm_domain::pipeline::load::{CallPlace, CompiledProgram, PlaceChain, PlaceStep};
use mintswarm_domain::pipeline::{CallPath, StatusKey};

use super::engine_drive::{DRIVE_LIMIT, Drive, Halt, Script, in_rewind, name, opening_run};
use super::engine_step::program_of;
use super::{outcome, path};

// ── Programs ─────────────────────────────────────────────────────────────────────────────────

/// `body` makes three resources, one in a sequence that leaves before the frame ends; its last
/// call can fail, which restarts the run at `a` and abandons `body`'s frame.
pub(super) const THREE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  m:
    impl: { kind: agent, agent: coder }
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

/// `undoable` makes what `m` and `m2` make, and its `rewind` chain is `u1`, with a `before` hook
/// and an output, then `u2`, whose `failed` a handler passes up. `body` first makes one resource
/// of its own, then calls `undoable`. Its last call can fail, which restarts the run at `a`, or
/// `rematch`.
pub(super) const CHAIN: &str = r#"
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

/// `undoable` makes what `m` makes; two hooks of one call site invoke it, and in `passes` a
/// restart in the frame invokes it again in the next pass.
pub(super) const TWICE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  m:
    impl: { kind: agent, agent: coder }
  u:
    impl: { kind: agent, agent: coder }
  y:
    impl: { kind: agent, agent: coder }
  undoable:
    impl: { kind: sequence, calls: [{ call: m }] }
    rewind: [u]
  hooks:
    impl:
      kind: sequence
      calls:
        - call: y
          before: [undoable, undoable]
        - call: a
          as: last
  passes:
    impl:
      kind: sequence
      calls:
        - call: undoable
          rounds: [{ from: last, max: 3, exceeded: [skip] }]
        - call: a
          as: last
          outcome: { again: [{ restart: undoable }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: hooks, max: 3, exceeded: [stop] }]
      - call: hooks
        on_status: { failed: [{ restart: a }] }
  q:
    trigger: { issue: { type: Bug } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: passes, max: 3, exceeded: [stop] }]
      - call: passes
        on_status: { failed: [{ restart: a }] }
"#;

/// A draft PR whose call has a site `before` hook, an `after` hook and routing, in a frame that a
/// failure of `last` abandons.
pub(super) const DEFAULT: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: agent, agent: coder }
  h2:
    impl: { kind: agent, agent: coder }
  x:
    impl: { kind: agent, agent: coder }
  body:
    impl:
      kind: sequence
      calls:
        - call: open_draft_pr
          with: { body: { template: "A change" } }
          before: [h]
          after: [h2]
          outcome: { done: [x] }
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

/// A `rewind` chain whose first call's outcome chain is a control expression, `stop` or `skip`,
/// which ends the chain before its second call.
fn control(expression: &str) -> String {
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  m:
    impl: {{ kind: agent, agent: coder }}
  u:
    impl: {{ kind: agent, agent: coder }}
  undoable:
    impl: {{ kind: sequence, calls: [{{ call: m }}] }}
    rewind: [{{ call: u, outcome: {{ done: [{expression}] }} }}, u]
  body:
    impl:
      kind: sequence
      calls:
        - call: m
          as: first
        - call: undoable
        - call: a
          as: last
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
        rounds: [{{ from: body, max: 3, exceeded: [stop] }}]
      - call: body
        on_status: {{ failed: [{{ restart: a }}] }}
"#
    )
}

/// A `rewind` chain whose first entry is a sequence call, in whose frame `v`'s `done` chain is a
/// control expression, `stop` or `rematch`, before `u2`; the chain's second entry is `u`.
fn nested_control(expression: &str) -> String {
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  m:
    impl: {{ kind: agent, agent: coder }}
  u:
    impl: {{ kind: agent, agent: coder }}
  v:
    impl: {{ kind: agent, agent: coder }}
    outcomes: [done, again]
  undo:
    impl:
      kind: sequence
      calls: [{{ call: v, outcome: {{ done: [{expression}] }} }}, {{ call: u, as: u2 }}]
  undoable:
    impl: {{ kind: sequence, calls: [{{ call: m }}] }}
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
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
        rounds: [{{ from: body, max: 3, exceeded: [stop] }}]
      - call: body
        on_status: {{ failed: [{{ restart: a }}] }}
"#
    )
}

/// `undoable`'s `rewind` chain starts with `need`, which reads `w`'s plan of the run a rematch
/// ended: in a run that no rematch started it cannot bind, so the chain fails at once in each
/// run. `last`, after its hook `l`, can fail, which restarts the run at `a`, or `rematch`.
pub(super) const UNBOUND: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  m:
    impl: { kind: agent, agent: coder }
  u:
    impl: { kind: agent, agent: coder }
  l:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
  need:
    impl: { kind: agent, agent: coder }
    inputs: { plan: plan }
  undoable:
    impl: { kind: sequence, calls: [{ call: m }] }
    rewind:
      - call: need
        with: { plan: { provided: previous_run, ref: "w:plan" } }
      - u
  body:
    impl:
      kind: sequence
      calls:
        - call: undoable
        - call: a
          as: last
          before: [l]
          outcome: { again: [rematch] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
      - call: a
        rounds: [{ from: body, max: 3, exceeded: [stop] }]
      - call: body
        on_status: { failed: [{ restart: a }] }
"#;

/// A human call `{human}`, with its `assign` hook, as a `before` hook of `y`, in a frame that a
/// failure of `last` or of `y` abandons. `hum` has no `release_assignments` hook, `hum_r` has
/// one, and `hum_f` has a second `before` hook, `chk`.
pub(super) fn assigns(human: &str) -> String {
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  y:
    impl: {{ kind: agent, agent: coder }}
  chk:
    impl: {{ kind: agent, agent: coder }}
  hum:
    impl: {{ kind: human, who: {{ action: approve }}, prompt: "Well?" }}
    outcomes: [approve]
    before: [{{ call: assign, params: {{ reason: review }} }}]
  hum_r:
    impl: {{ kind: human, who: {{ action: approve }}, prompt: "Well?" }}
    outcomes: [approve]
    before: [{{ call: assign, params: {{ reason: review }} }}]
    after: [{{ call: release_assignments, params: {{ reason: review }} }}]
  hum_f:
    impl: {{ kind: human, who: {{ action: approve }}, prompt: "Well?" }}
    outcomes: [approve]
    before: [{{ call: assign, params: {{ reason: review }} }}, chk]
  body:
    impl:
      kind: sequence
      calls:
        - call: y
          before: [{human}]
        - call: a
          as: last
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
        rounds: [{{ from: body, max: 3, exceeded: [stop] }}]
      - call: body
        on_status: {{ failed: [{{ restart: a }}] }}
"#
    )
}

/// As [`assigns`], with a timeout step of a day on the `{human}` hook site whose chain is
/// `chain`, and `body`'s call site handling `failed` with `handler`. `y` allows restarts from
/// itself, and the chain may call `tc`; the handler may call `k`.
fn assigns_timed(human: &str, chain: &str, handler: &str) -> String {
    let plain = assigns(human);
    let timed = plain
        .replace(
            &format!("before: [{human}]"),
            &format!(
                "before: [{{ call: {human}, timeouts: [{{ after: 1d, then: {chain} }}] }}]\n          \
                 rounds: [{{ from: y, max: 3, exceeded: [stop] }}]"
            ),
        )
        .replace(
            "on_status: { failed: [{ restart: a }] }",
            &format!("on_status: {{ failed: {handler} }}"),
        )
        .replace(
            "  chk:\n",
            "  tc:\n    impl: { kind: agent, agent: coder }\n  k:\n    impl: { kind: agent, agent: coder }\n  chk:\n",
        );
    assert_ne!(timed, plain);
    timed
}

/// The chains and `body` handlers of the timed-out cases of the assignments' release: each chain
/// that ends the wait under the first handler, and the chain whose call fails under both.
const TIMED: [(&str, &str); 5] = [
    ("[skip]", "[{ restart: a }]"),
    ("[{ restart: y }]", "[{ restart: a }]"),
    ("[stop]", "[{ restart: a }]"),
    ("[tc]", "[{ restart: a }]"),
    ("[tc]", "[k, { restart: a }]"),
];

/// Two resources the root frame owns, then a `rematch` after a hook that can run late.
pub(super) const REMATCH: &str = r#"
actions:
  c:
    impl: { kind: agent, agent: coder }
  m:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: m
        as: m1
      - call: m
        as: m2
      - call: c
        as: last
        before: [w]
        outcome: { done: [rematch] }
"#;

/// The rewind programs, by file name, for the generated drives.
pub(super) fn programs() -> Vec<CompiledProgram> {
    let mut programs = vec![
        program_of("three.yaml", THREE),
        program_of("chain.yaml", CHAIN),
        program_of("twice.yaml", TWICE),
        program_of("default.yaml", DEFAULT),
        program_of("rematch-rewinds.yaml", REMATCH),
        program_of("stop.yaml", &control("stop")),
        program_of("skip.yaml", &control("skip")),
        program_of("nested-stop.yaml", &nested_control("stop")),
        program_of("nested-rematch.yaml", &nested_control("rematch")),
        program_of("unbound.yaml", UNBOUND),
    ];
    for human in ["hum", "hum_r", "hum_f"] {
        programs.push(program_of("assigns.yaml", &assigns(human)));
    }
    for human in ["hum", "hum_r"] {
        for (chain, handler) in TIMED {
            programs.push(program_of(
                "assigns-timed.yaml",
                &assigns_timed(human, chain, handler),
            ));
        }
    }
    programs
}

// ── Helpers ──────────────────────────────────────────────────────────────────────────────────

/// The place of the call that holds the chain of a job at `place`: its steps before the first
/// `rewind` step.
fn holder(place: &CallPlace) -> CallPlace {
    let at = place
        .steps
        .iter()
        .position(|step| matches!(step.chain, PlaceChain::Rewind { .. }))
        .unwrap();
    CallPlace {
        steps: place.steps[..at].to_vec(),
        ..place.clone()
    }
}

/// The run of the chain of a job at `place`.
fn run_of(place: &CallPlace) -> u32 {
    place
        .steps
        .iter()
        .find_map(|step| match step.chain {
            PlaceChain::Rewind { run } => Some(run),
            _ => None,
        })
        .unwrap()
}

/// The call jobs `plan` inserts at a rewind place, by index, with their frame and place.
fn rewind_jobs(plan: &Plan) -> Vec<(usize, &FrameRef, &CallPlace)> {
    plan.jobs
        .iter()
        .enumerate()
        .filter_map(|(index, job)| match &job.work {
            PlannedWork::Call { frame, place, .. } if in_rewind(place) => {
                Some((index, frame, place))
            }
            _ => None,
        })
        .collect()
}

/// The chains whose jobs the drive's plans inserted, by frame and holder, each once, in order.
fn chains_started(drive: &Drive<'_>) -> Vec<(FrameRef, CallPlace, u32)> {
    let mut chains = Vec::new();
    for stepped in &drive.history {
        for (_, frame, place) in rewind_jobs(&stepped.plan) {
            let key = (frame.clone(), holder(place), run_of(place));
            if !chains.contains(&key) {
                chains.push(key);
            }
        }
    }
    chains
}

/// Whether the job `index` of `plan` blocks `release`.
fn blocks_release(plan: &Plan, index: usize) -> bool {
    plan.edges.iter().any(|edge| {
        edge.blocked == EdgeEnd::Release && edge.blocker == EdgeEnd::Job(JobRef::New(index))
    })
}

/// Whether the live job `blocker` blocks the live job `blocked`.
fn blocks(drive: &Drive<'_>, blocker: &JobId, blocked: &JobId) -> bool {
    drive
        .state
        .jobs
        .iter()
        .any(|job| job.id == *blocker && job.blocks.contains(blocked))
}

/// The live call job, of no rewind chain, whose call calls `call`, the newest first.
fn job_calling(drive: &Drive<'_>, call: &str) -> Option<JobId> {
    drive
        .state
        .jobs
        .iter()
        .rev()
        .find_map(|job| match &job.work {
            LiveWork::Call {
                frame,
                place,
                assessment: false,
                ..
            } if !in_rewind(place) && drive.placed(frame, place).site.call == name(call) => {
                Some(job.id.clone())
            }
            _ => None,
        })
}

/// The live jobs at a rewind place.
fn live_rewinds(drive: &Drive<'_>) -> Vec<JobId> {
    drive
        .state
        .jobs
        .iter()
        .filter(|job| matches!(&job.work, LiveWork::Call { place, .. } if in_rewind(place)))
        .map(|job| job.id.clone())
        .collect()
}

/// The resources a call at `path` made, oldest first.
fn made_at(drive: &Drive<'_>, at: &str) -> Vec<ResourceId> {
    let at = path(at);
    drive
        .state
        .results
        .iter()
        .filter(|result| result.path == at)
        .flat_map(|result| result.made.iter().cloned())
        .collect()
}

/// Ends ready jobs until the job of the call at `path`, of no rewind chain, is ready, and gives
/// it, also while the run is closing.
fn ready_at(drive: &mut Drive<'_>, at: &str) -> JobId {
    for _ in 0..DRIVE_LIMIT {
        if let Some(job) = drive.job_at(at)
            && drive.ready() == Some(job.clone())
        {
            return job;
        }
        let job = drive
            .ready()
            .unwrap_or_else(|| panic!("nothing is ready before {at}"));
        drive.end(&job);
    }
    panic!("the drive reached its bound before {at}");
}

/// The last plan of `drive`.
fn last_plan<'d>(drive: &'d Drive<'_>) -> &'d Plan {
    &drive.history.last().unwrap().plan
}

/// Whether `work` is a failed rewind's escalation, whose cause names its chain.
fn is_rewind_failure(work: &PlannedWork) -> bool {
    matches!(
        work,
        PlannedWork::Escalation {
            cause: Some(Cause::RewindFailed { .. })
        }
    )
}

/// The live escalations of failed rewinds, by their cause.
fn failed_escalations(drive: &Drive<'_>) -> Vec<JobId> {
    drive
        .state
        .jobs
        .iter()
        .filter(|job| matches!(job.cause, Some(Cause::RewindFailed { .. })))
        .map(|job| job.id.clone())
        .collect()
}

// ── Criterion 1 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn three_resources_are_undone_newest_first_one_after_another() {
    let program = program_of("three.yaml", THREE);
    let script = Script::default()
        .makes("p/body/m1", "ticket")
        .makes("p/body/inner/mi", "ticket")
        .makes("p/body/m2", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let last = drive.run_until("p/body/last");
    let body = drive.frame_at("p/body");
    let owned: Vec<ResourceId> = drive
        .state
        .resources
        .iter()
        .filter(|resource| resource.owner == mintswarm_domain::engine::Owner::Frame(body.clone()))
        .map(|resource| resource.id.clone())
        .collect();
    let (m1, mi, m2) = (
        made_at(&drive, "p/body/m1"),
        made_at(&drive, "p/body/inner/mi"),
        made_at(&drive, "p/body/m2"),
    );
    // The inner frame has left and handed its resource up.
    assert_eq!(owned, [m1.clone(), mi.clone(), m2.clone()].concat());
    drive.end(&last);
    assert_eq!(drive.frame(&body).state.status, FrameStatus::Abandoned);

    // Each step plans one rewind job, which blocks `release`, until all three are retired.
    for _ in 0..3 {
        let plan = last_plan(&drive);
        let jobs = rewind_jobs(plan);
        assert_eq!(jobs.len(), 1, "{plan:#?}");
        assert!(blocks_release(plan, jobs[0].0));
        let job = live_rewinds(&drive).pop().unwrap();
        assert_eq!(drive.ready(), Some(job.clone()));
        drive.end(&job);
    }
    assert_eq!(drive.retired(), [m2, mi, m1].concat());
    assert!(rewind_jobs(last_plan(&drive)).is_empty());
    assert!(live_rewinds(&drive).is_empty());
}

// ── Criterion 2 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_two_call_chain_with_a_hook_retires_after_its_last_job() {
    let program = program_of("chain.yaml", CHAIN);
    let script = Script::default()
        .makes("p/body/first", "ticket")
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let last = drive.run_until("p/body/last");
    let first = made_at(&drive, "p/body/first");
    let made = made_at(&drive, "p/body/undoable/m");
    drive.end(&last);

    // The chain's first entry is planned with its hook before it.
    let plan = last_plan(&drive);
    let jobs = rewind_jobs(plan);
    assert_eq!(jobs.len(), 2, "{plan:#?}");
    let calls: Vec<String> = jobs
        .iter()
        .map(|(_, frame, place)| {
            let FrameRef::Stored(frame) = frame else {
                unreachable!()
            };
            drive.placed(frame, place).site.call.to_string()
        })
        .collect();
    assert_eq!(calls, ["h", "u1"]);
    assert!(jobs.iter().all(|(index, ..)| blocks_release(plan, *index)));

    // The hook, the first call and the second call run in order; nothing is retired before the
    // last of them has ended.
    let mut ran = Vec::new();
    for _ in 0..3 {
        assert!(drive.retired().is_empty());
        let job = drive.ready().unwrap();
        let live = drive.state.jobs.iter().find(|j| j.id == job).unwrap();
        let LiveWork::Call { frame, place, .. } = &live.work else {
            unreachable!()
        };
        assert!(in_rewind(place));
        ran.push(drive.placed(frame, place).site.call.to_string());
        drive.end(&job);
    }
    assert_eq!(ran, ["h", "u1", "u2"]);
    assert_eq!(drive.retired(), made);

    // The plan that retires the resource also plans the next resource's chain, a default rewind.
    let plan = last_plan(&drive);
    assert_eq!(plan.retired, made);
    let jobs = rewind_jobs(plan);
    assert_eq!(jobs.len(), 1);
    let first_job = drive.default_rewind_of(&first[0]).expect("the next chain");
    drive.end(&first_job);
    assert_eq!(drive.retired(), [made, first].concat());
}

// ── Criterion 3 ──────────────────────────────────────────────────────────────────────────────

/// Drives `pipeline` under `script` until the job of `last` has run `visits` times, gives the
/// resources that the calls at `made` have made by then, and runs the drive on to its wait.
fn drive_rewinds<'p>(
    program: &'p CompiledProgram,
    pipeline: &str,
    script: Script,
    last: &str,
    visits: usize,
    made: &[&str],
) -> (Drive<'p>, Vec<ResourceId>) {
    let mut drive = Drive::start(program, pipeline, script);
    for _ in 0..visits {
        let job = drive.run_until(last);
        drive.end(&job);
    }
    let resources = made.iter().flat_map(|at| made_at(&drive, at)).collect();
    drive.run_to_wait(DRIVE_LIMIT);
    (drive, resources)
}

/// The resources each plan of `drive` that retires any retires, in order.
fn retirements(drive: &Drive<'_>) -> Vec<Vec<ResourceId>> {
    drive
        .history
        .iter()
        .map(|stepped| stepped.plan.retired.clone())
        .filter(|retired| !retired.is_empty())
        .collect()
}

#[test]
fn one_invocation_runs_its_chain_once() {
    let program = program_of("chain.yaml", CHAIN);
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .makes("p/body/undoable/m2", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let at = ["p/body/undoable/m", "p/body/undoable/m2"];
    let (drive, made) = drive_rewinds(&program, "p", script, "p/body/last", 1, &at);
    assert_eq!(made.len(), 2);
    let chains = chains_started(&drive);
    assert_eq!(chains.len(), 1, "{chains:?}");
    assert_eq!(retirements(&drive), [made]);
}

#[test]
fn two_hook_invocations_run_two_chains() {
    let program = program_of("twice.yaml", TWICE);
    let script = Script::default()
        .makes("p/hooks/y/undoable/m", "ticket")
        .status("p/hooks/last", 1, StatusKey::Failed);
    let at = ["p/hooks/y/undoable/m"];
    let (drive, made) = drive_rewinds(&program, "p", script, "p/hooks/last", 1, &at);
    assert_eq!(made.len(), 2);
    let chains = chains_started(&drive);
    assert_eq!(chains.len(), 2, "{chains:?}");
    assert_ne!(chains[0].1, chains[1].1);
    assert_eq!(chains[0].1.pass, chains[1].1.pass);
    assert_eq!(
        retirements(&drive),
        [vec![made[1].clone()], vec![made[0].clone()]]
    );
}

#[test]
fn two_passes_run_two_chains() {
    let program = program_of("twice.yaml", TWICE);
    let script = Script::default()
        .makes("q/passes/undoable/m", "ticket")
        .visit("q/passes/last", 1, "again")
        .status("q/passes/last", 2, StatusKey::Failed);
    let at = ["q/passes/undoable/m"];
    let (drive, made) = drive_rewinds(&program, "q", script, "q/passes/last", 2, &at);
    assert_eq!(made.len(), 2);
    let chains = chains_started(&drive);
    assert_eq!(chains.len(), 2, "{chains:?}");
    assert_eq!(chains[0].1.pass, 2);
    assert_eq!(chains[1].1.pass, 1);
    assert_eq!(
        retirements(&drive),
        [vec![made[1].clone()], vec![made[0].clone()]]
    );
}

/// The default rewind job of the draft PR of `DEFAULT` at the run `run`, as the end phase inserts
/// it.
fn default_job(body: &FrameId, run: u32) -> NewJob {
    NewJob {
        work: PlannedWork::Call {
            frame: FrameRef::Stored(body.clone()),
            place: CallPlace {
                pass: 1,
                site: name("open_draft_pr"),
                steps: vec![PlaceStep {
                    chain: PlaceChain::Rewind { run },
                    index: 0,
                }],
            },
            bindings: Bound::default(),
            executor: Executor::Plane,
            worktree: false,
            assessment: false,
            timeouts: Vec::new(),
            timeout: None,
            wait: None,
        },
        attempts: 0,
    }
}

#[test]
fn no_rewind_chain_runs_the_builtin_default() {
    let program = program_of("default.yaml", DEFAULT);
    let script = Script::default().status("p/body/last", 1, StatusKey::Failed);
    for undeclared in [false, true] {
        let mut drive = Drive::start(&program, "p", script.clone());
        let last = drive.run_until("p/body/last");
        let body = drive.frame_at("p/body");
        let pr = made_at(&drive, "p/body/open_draft_pr");
        assert_eq!(pr.len(), 1);
        drive.end(&last);

        // One job for the default rewind, and no hook job of the call it undoes.
        let plan = last_plan(&drive).clone();
        let jobs = rewind_jobs(&plan);
        assert_eq!(jobs.len(), 1, "{plan:#?}");
        let index = jobs[0].0;
        assert_eq!(plan.jobs[index], default_job(&body, 1));
        let edges: Vec<&NewEdge> = plan
            .edges
            .iter()
            .filter(|edge| edge.blocker == EdgeEnd::Job(JobRef::New(index)))
            .collect();
        assert!(edges.contains(&&NewEdge {
            blocked: EdgeEnd::Release,
            blocker: EdgeEnd::Job(JobRef::New(index)),
            reason: EdgeReason::Pipeline,
        }));
        assert_eq!(
            plan.edges
                .iter()
                .filter(|edge| edge.blocked == EdgeEnd::Job(JobRef::New(index)))
                .count(),
            0,
            "the default rewind waits for nothing"
        );
        let hooks = plan.jobs.iter().filter(|job| match &job.work {
            PlannedWork::Call { place, .. } => place.site == name("open_draft_pr"),
            _ => false,
        });
        assert_eq!(hooks.count(), 1);

        let job = drive.default_rewind_of(&pr[0]).unwrap();
        if !undeclared {
            drive.end(&job);
            let plan = last_plan(&drive);
            assert_eq!(plan.retired, pr);
            assert!(rewind_jobs(plan).is_empty());
            let planned_calls: Vec<String> = plan
                .jobs
                .iter()
                .filter_map(|job| match &job.work {
                    PlannedWork::Call { frame, place, .. } => {
                        let FrameRef::Stored(frame) = frame else {
                            unreachable!()
                        };
                        Some(drive.placed(frame, place).site.call.to_string())
                    }
                    _ => None,
                })
                .collect();
            assert!(planned_calls.is_empty(), "{planned_calls:?}");
            let result = plan.results.last().unwrap();
            assert_eq!(result.end, ResultEnd::Outcome(outcome("done")));
            continue;
        }
        drive.end_with(
            &job,
            JobResult::Outcome {
                outcome: outcome("branch_gone"),
                outputs: Vec::new(),
                facts: Vec::new(),
                made: Vec::new(),
            },
        );
        let plan = last_plan(&drive).clone();
        assert_eq!(
            plan.results.last().unwrap().end,
            ResultEnd::Status {
                status: StatusKey::Failed,
                cause: None,
            }
        );
        assert!(plan.retired.is_empty());
        let escalation = plan
            .jobs
            .iter()
            .position(|job| matches!(job.work, PlannedWork::Escalation { .. }))
            .unwrap();
        let rerun = rewind_jobs(&plan)[0].0;
        assert_eq!(plan.jobs[rerun], default_job(&body, 2));
        for blocked in [EdgeEnd::Release, EdgeEnd::Job(JobRef::New(rerun))] {
            assert!(plan.edges.contains(&NewEdge {
                blocked,
                blocker: EdgeEnd::Job(JobRef::New(escalation)),
                reason: EdgeReason::Interaction,
            }));
        }
        assert!(blocks_release(&plan, rerun));
    }
}

// ── Criterion 4 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_restart_plans_the_next_call_behind_the_rewinds() {
    let program = program_of("three.yaml", THREE);
    let script = Script::default()
        .makes("p/body/m1", "ticket")
        .makes("p/body/m2", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let last = drive.run_until("p/body/last");
    drive.end(&last);

    // The restart plans `a` again and the first rewind job, which blocks it.
    let plan = last_plan(&drive);
    let a = plan
        .jobs
        .iter()
        .position(|job| matches!(&job.work, PlannedWork::Call { place, .. } if !in_rewind(place) && place.site == name("a")))
        .expect("the next call");
    let rewinds = rewind_jobs(plan);
    assert_eq!(rewinds.len(), 1);
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Job(JobRef::New(a)),
        blocker: EdgeEnd::Job(JobRef::New(rewinds[0].0)),
        reason: EdgeReason::Pipeline,
    }));
    let a = drive.job_at("p/a").unwrap();

    // The first chain ends, and the second takes over its edge into `a`.
    let first = drive.ready().unwrap();
    assert_ne!(first, a);
    drive.end(&first);
    let second = live_rewinds(&drive).pop().expect("the second chain");
    assert!(blocks(&drive, &second, &a));
    assert_eq!(drive.ready(), Some(second.clone()));
    drive.end(&second);
    assert!(live_rewinds(&drive).is_empty());
    assert_eq!(drive.ready(), Some(a));
}

// ── Criterion 5 ──────────────────────────────────────────────────────────────────────────────

/// Drives `CHAIN` until its rewind chain has failed as `script` says, and gives the drive and the
/// step's plan.
fn failed_chain(program: &CompiledProgram, script: Script) -> Drive<'_> {
    let mut drive = Drive::start(program, "p", script);
    drive.past_closing = true;
    for _ in 0..DRIVE_LIMIT {
        if !failed_escalations(&drive).is_empty() {
            return drive;
        }
        let job = drive.ready().expect("a job is ready before the failure");
        drive.end(&job);
    }
    panic!("the drive reached its bound before the failure");
}

/// The script of `CHAIN` whose `undoable` makes one resource and whose `last` fails once.
fn chain_script() -> Script {
    Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed)
}

/// Checks the plan of a failed rewind: an escalation blocks `release`, the waiting call and the
/// rerun's first job at run 2, which blocks `release` too.
fn check_failure(drive: &Drive<'_>) {
    let plan = last_plan(drive);
    let escalation = plan
        .jobs
        .iter()
        .position(|job| is_rewind_failure(&job.work))
        .expect("the failed rewind's escalation");
    let rerun = rewind_jobs(plan);
    assert!(!rerun.is_empty(), "{plan:#?}");
    assert!(rerun.iter().all(|(_, _, place)| run_of(place) == 2));
    // Its cause names the chain that reruns.
    let PlannedWork::Escalation {
        cause: Some(Cause::RewindFailed { frame, holder: at }),
    } = &plan.jobs[escalation].work
    else {
        unreachable!()
    };
    assert_eq!(&FrameRef::Stored(frame.clone()), rerun[0].1);
    assert_eq!(*at, holder(rerun[0].2));
    let blocker = EdgeEnd::Job(JobRef::New(escalation));
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Release,
        blocker: blocker.clone(),
        reason: EdgeReason::Interaction,
    }));
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Job(JobRef::New(rerun[0].0)),
        blocker: blocker.clone(),
        reason: EdgeReason::Interaction,
    }));
    assert!(blocks_release(plan, rerun[0].0));
    let waiting = drive.job_at("p/a").expect("the waiting call");
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Job(JobRef::Live(waiting)),
        blocker,
        reason: EdgeReason::Interaction,
    }));
}

#[test]
fn spent_retries_in_a_rewind_escalate() {
    let program = program_of("chain.yaml", CHAIN);
    let script = chain_script().status("p/body/undoable/u1", 1, StatusKey::Failed);
    let drive = failed_chain(&program, script);
    check_failure(&drive);
}

#[test]
fn a_handler_that_passes_up_in_a_rewind_escalates() {
    let program = program_of("chain.yaml", CHAIN);
    let script = chain_script().status("p/body/undoable/u2", 1, StatusKey::Failed);
    let drive = failed_chain(&program, script);
    check_failure(&drive);
    // The handler ran before the status passed up.
    let handled = drive.history.iter().any(|stepped| {
        stepped.plan.jobs.iter().any(|job| match &job.work {
            PlannedWork::Call { place, .. } => place
                .steps
                .last()
                .is_some_and(|step| matches!(step.chain, PlaceChain::SiteStatus(_))),
            _ => false,
        })
    });
    assert!(handled);
}

/// Answers the failed rewind's escalation of `drive` with `continue`, and checks that the answer
/// re-opens nothing and that the rerun runs to its end, which retires `made`. The call with an
/// output, `u1`, has a revision of its own in each run.
fn rerun(drive: &mut Drive<'_>, made: &[ResourceId]) {
    let escalation = failed_escalations(drive).pop().unwrap();
    assert!(drive.retired().is_empty());
    let Planned::Plan(plan) = drive.answer(&escalation, EscalationAnswer::Continue) else {
        panic!("the answer is refused");
    };
    assert_eq!(plan.finished, Some(Fate::Ended));
    assert!(plan.reopened.is_empty());
    assert!(plan.jobs.is_empty(), "{plan:#?}");
    assert!(drive.retired().is_empty());
    let rerun = drive.ready().expect("the rerun's first job");
    let live = drive.state.jobs.iter().find(|j| j.id == rerun).unwrap();
    let LiveWork::Call { place, .. } = &live.work else {
        unreachable!()
    };
    assert_eq!(run_of(place), 2);
    for _ in 0..DRIVE_LIMIT {
        if !drive.retired().is_empty() {
            break;
        }
        let job = drive.ready().expect("the rerun goes on");
        drive.end(&job);
    }
    assert_eq!(drive.retired(), made);
    let u1: Vec<&CallPlace> = drive
        .state
        .revisions
        .iter()
        .filter(|revision| revision.key.path == path("p/body/undoable/u1"))
        .map(|revision| &revision.key.place)
        .collect();
    assert_eq!(u1.len(), 2, "{u1:?}");
    assert!(u1[0].same_call(u1[0]));
    assert_ne!(run_of(u1[0]), run_of(u1[1]));
    assert_eq!(holder(u1[0]), holder(u1[1]));
}

#[test]
fn continue_reruns_a_failed_chain() {
    let program = program_of("chain.yaml", CHAIN);
    let script = chain_script().status("p/body/undoable/u2", 1, StatusKey::Failed);
    let mut drive = failed_chain(&program, script);
    let made = made_at(&drive, "p/body/undoable/m");
    rerun(&mut drive, &made);
    assert_eq!(drive.state.closing, None);
}

#[test]
fn continue_reruns_a_failed_chain_while_closing() {
    let program = program_of("chain.yaml", CHAIN);
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .outcome("p/body/last", "again")
        .status("p/body/undoable/u2", 1, StatusKey::Failed);
    let mut drive = failed_chain(&program, script);
    assert_eq!(
        drive.state.closing.as_ref().map(|closing| &closing.ending),
        Some(&RunEnding::Rematched)
    );
    let made = made_at(&drive, "p/body/undoable/m");
    rerun(&mut drive, &made);
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
    assert_eq!(drive.closed, Some(RunEnding::Rematched));
}

#[test]
fn answering_another_escalation_does_not_rerun_a_failed_chain() {
    let program = program_of("chain.yaml", CHAIN);
    for closing in [false, true] {
        let mut script = chain_script().status("p/body/undoable/u2", 1, StatusKey::Failed);
        if closing {
            script = Script::default()
                .makes("p/body/undoable/m", "ticket")
                .outcome("p/body/last", "again")
                .status("p/body/undoable/u2", 1, StatusKey::Failed);
        }
        let mut drive = failed_chain(&program, script);
        let failed = failed_escalations(&drive).pop().unwrap();
        let rerun = live_rewinds(&drive);
        // Another escalation, as an `escalate` call's, blocks only `release`.
        let other = JobId("j-other-escalation".to_owned());
        drive.state.jobs.push(mintswarm_domain::engine::LiveJob {
            id: other.clone(),
            leased: false,
            work: LiveWork::Interaction(Some(
                mintswarm_domain::engine::InteractionKind::Escalation,
            )),
            cause: None,
            blocks: vec![JobId("j-0".to_owned())],
        });
        let answered = drive.answer(&other, EscalationAnswer::Continue);
        if closing {
            assert_eq!(answered, Planned::Closing);
        } else {
            let Planned::Plan(plan) = answered else {
                unreachable!()
            };
            assert!(plan.jobs.is_empty());
            assert!(plan.retired.is_empty());
            assert!(plan.reopened.is_empty());
        }
        assert_eq!(live_rewinds(&drive), rerun);
        assert!(rerun.iter().any(|job| blocks(&drive, &failed, job)));
        assert!(drive.retired().is_empty());

        // The failed chain's own escalation runs `run: 2` once.
        drive.answer(&failed, EscalationAnswer::Continue);
        for _ in 0..DRIVE_LIMIT {
            if !drive.retired().is_empty() {
                break;
            }
            let job = drive.ready().expect("the rerun goes on");
            drive.end(&job);
        }
        let runs: Vec<u32> = chains_started(&drive)
            .into_iter()
            .map(|(_, _, run)| run)
            .collect();
        assert_eq!(runs, [1, 2], "closing: {closing}");
    }
}

/// The escalations `plan` inserts, by index.
fn planned_escalations(plan: &Plan) -> Vec<usize> {
    plan.jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| is_rewind_failure(&job.work))
        .map(|(index, _)| index)
        .collect()
}

/// The runs of `undoable`'s chain that a status left at once, by the status results recorded at
/// its first entry.
fn failed_runs(drive: &Drive<'_>) -> Vec<u32> {
    drive
        .state
        .results
        .iter()
        .filter(|result| in_rewind(&result.place))
        .filter(|result| {
            matches!(&result.end, ResultEnd::Status { status, .. } if *status == StatusKey::Failed)
        })
        .map(|result| run_of(&result.place))
        .collect()
}

#[test]
fn a_chain_whose_first_call_cannot_bind_escalates_and_reruns_on_continue() {
    let program = program_of("unbound.yaml", UNBOUND);
    for closing in [false, true] {
        let script = Script::default().makes("p/body/undoable/m", "ticket");
        let script = if closing {
            script.outcome("p/body/last", "again")
        } else {
            script.status("p/body/last", 1, StatusKey::Failed)
        };
        let mut drive = Drive::start(&program, "p", script);
        drive.past_closing = true;
        let last = drive.run_until("p/body/last");
        drive.end(&last);

        // The chain and its rerun both fail at once: no rewind job, one escalation, which blocks
        // `release` and, while running, the restarted call.
        let plan = last_plan(&drive).clone();
        assert!(rewind_jobs(&plan).is_empty(), "{plan:#?}");
        let escalations = planned_escalations(&plan);
        assert_eq!(escalations.len(), 1, "{plan:#?}");
        assert!(plan.edges.contains(&NewEdge {
            blocked: EdgeEnd::Release,
            blocker: EdgeEnd::Job(JobRef::New(escalations[0])),
            reason: EdgeReason::Interaction,
        }));
        assert_eq!(failed_runs(&drive), [1, 2], "closing: {closing}");
        let escalation = drive.escalations().pop().unwrap();
        let waiting = drive.job_at("p/a");
        if closing {
            assert_eq!(
                drive.state.closing.as_ref().map(|closing| &closing.ending),
                Some(&RunEnding::Rematched)
            );
            assert_eq!(waiting, None);
        } else {
            assert_eq!(drive.state.closing, None);
            let waiting = waiting.expect("the restarted call");
            assert!(blocks(&drive, &escalation, &waiting));
            assert_eq!(drive.ready(), None);
        }

        // `continue` is taken, also while the run is closing: it ends the escalation and runs the
        // chain again, which fails at once again behind a new escalation that holds back the same
        // call.
        let Planned::Plan(plan) = drive.answer(&escalation, EscalationAnswer::Continue) else {
            panic!("the answer is refused, closing: {closing}");
        };
        assert_eq!(plan.finished, Some(Fate::Ended));
        assert!(plan.reopened.is_empty());
        assert!(plan.retired.is_empty());
        assert_eq!(planned_escalations(&plan).len(), 1, "{plan:#?}");
        assert_eq!(failed_runs(&drive), [1, 2, 3, 4], "closing: {closing}");
        let again = drive.escalations();
        assert_eq!(again.len(), 1);
        assert_ne!(again[0], escalation);
        if let Some(waiting) = drive.job_at("p/a") {
            assert!(!closing);
            assert!(blocks(&drive, &again[0], &waiting));
            assert_eq!(drive.ready(), None);
        }
        assert_eq!(drive.closed, None);

        // The new escalation is a failed rewind's too.
        let Planned::Plan(_) = drive.answer(&again[0], EscalationAnswer::Continue) else {
            panic!("the second answer is refused, closing: {closing}");
        };
        assert_eq!(failed_runs(&drive).len(), 6, "closing: {closing}");
    }
}

/// The run a rematch ended, whose root frame of `p` has `w`'s plan, so that `UNBOUND`'s `need`
/// binds.
fn previous_with_plan() -> PreviousRun {
    let mut previous = opening_run();
    previous.frames[0].path = CallPath(vec![name("p")]);
    let key = &mut previous.revisions[0].key;
    key.place.site = name("w");
    key.path = path("p/w");
    previous
}

#[test]
fn a_hand_over_heir_is_never_taken_for_a_failed_rewinds_escalation() {
    let program = program_of("unbound.yaml", UNBOUND);
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    drive.past_closing = true;
    drive.state.previous = Some(previous_with_plan());
    let last = drive.run_until("p/body/last");
    drive.end(&last);
    let made = made_at(&drive, "p/body/undoable/m");

    // The chain runs: `need` binds, and holds back the restarted `a`.
    let need = live_rewinds(&drive);
    assert_eq!(need.len(), 1);
    let a = drive.job_at("p/a").expect("the restarted call");
    assert!(blocks(&drive, &need[0], &a));

    // A hand-over while the chain runs: `a` fails uncaught, as a job that the rewinds did not
    // hold back would. Its heir owns nothing, since the running chain keeps its resources.
    drive.end_with(&a, JobResult::Status(StatusKey::Failed));
    let closing = drive.state.closing.clone().expect("the run is closing");
    assert_eq!(closing.ending, RunEnding::Failed);
    let Some(Owner::Interaction(heir)) = closing.heir else {
        panic!("the hand-over has no escalation for its heir: {closing:?}");
    };
    assert!(matches!(
        drive
            .state
            .jobs
            .iter()
            .find(|job| job.id == heir)
            .unwrap()
            .cause,
        Some(Cause::Uncaught { .. })
    ));
    let owner = Owner::Interaction(heir.clone());
    assert!(drive.state.resources.iter().all(|r| r.owner != owner));
    assert_eq!(live_rewinds(&drive), need);

    // The chain fails, and its rerun fails at once. Dropping the run a rematch ended stands for
    // whatever lets a rerun's first entry fail where the first run's bound.
    drive.state.previous = None;
    drive.end_with(&need[0], JobResult::Status(StatusKey::Failed));
    assert!(live_rewinds(&drive).is_empty());
    assert_eq!(failed_runs(&drive), [1, 2]);
    let failed = failed_escalations(&drive);
    assert_eq!(failed.len(), 1);
    assert_ne!(failed[0], heir);

    // The heir's answer is still refused while the run is closing, and reruns nothing.
    for answer in [EscalationAnswer::Continue, EscalationAnswer::Steer] {
        assert_eq!(drive.answer(&heir, answer), Planned::Closing);
    }
    assert!(live_rewinds(&drive).is_empty());
    assert_eq!(failed_escalations(&drive), failed);
    assert_eq!(failed_runs(&drive), [1, 2]);

    // The failed rewind's own escalation runs the chain again, which binds now, and the run
    // closes after it.
    drive.state.previous = Some(previous_with_plan());
    let Planned::Plan(plan) = drive.answer(&failed[0], EscalationAnswer::Continue) else {
        panic!("the failed rewind's answer is refused");
    };
    assert_eq!(plan.finished, Some(Fate::Ended));
    let rerun = rewind_jobs(&plan);
    assert_eq!(rerun.len(), 1, "{plan:#?}");
    assert_eq!(run_of(rerun[0].2), 3);
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
    assert_eq!(drive.retired(), made);
    assert_eq!(drive.closed, Some(RunEnding::Failed));
}

#[test]
fn a_late_job_that_ends_after_a_rerun_failed_at_once_keeps_the_call_behind_the_failed_chain() {
    let program = program_of("unbound.yaml", UNBOUND);
    let script = Script::default()
        .makes("p/body/undoable/m", "ticket")
        .makes("p/body/last/l", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let l = ready_at(&mut drive, "p/body/last/l");
    for job in &mut drive.state.jobs {
        if job.id == l {
            job.leased = true;
        }
    }
    // `last` fails while its hook is leased, as a job that the hook did not hold back would: the
    // restart abandons `body`'s frame, whose chain and rerun fail at once behind one escalation.
    let last = drive.job_at("p/body/last").unwrap();
    drive.end(&last);
    assert!(live_rewinds(&drive).is_empty());
    assert_eq!(failed_runs(&drive), [1, 2]);
    let failed = failed_escalations(&drive);
    assert_eq!(failed.len(), 1);
    let a = drive.job_at("p/a").expect("the restarted call");
    assert!(blocks(&drive, &failed[0], &a));

    // The late hook ends and makes a resource in the abandoned frame: its default rewind, the
    // newest owed chain, runs at once.
    drive.end(&l);
    let undo = live_rewinds(&drive);
    assert_eq!(undo.len(), 1);
    let made = made_at(&drive, "p/body/last/l");
    assert_eq!(made.len(), 1);

    // The answer re-opens nothing: `a` waits behind the chain that runs.
    let Planned::Plan(plan) = drive.answer(&failed[0], EscalationAnswer::Continue) else {
        panic!("the failed rewind's answer is refused");
    };
    assert_eq!(plan.finished, Some(Fate::Ended));
    assert!(plan.reopened.is_empty(), "{plan:#?}");
    assert!(blocks(&drive, &undo[0], &a));
    assert_eq!(drive.ready(), Some(undo[0].clone()));

    // That chain ends; the failed one, whose escalation has been answered, runs next, fails at
    // once again, and its new escalation holds `a` back still.
    drive.end(&undo[0]);
    assert_eq!(drive.retired(), made);
    assert_eq!(failed_runs(&drive), [1, 2, 3, 4]);
    let again = failed_escalations(&drive);
    assert_eq!(again.len(), 1);
    assert_ne!(again, failed);
    assert!(blocks(&drive, &again[0], &a));
    assert_eq!(drive.ready(), None);
}

#[test]
fn a_chain_whose_rerun_failed_at_once_waits_for_its_answer_whatever_ends_before() {
    let program = program_of("unbound.yaml", UNBOUND);
    for late_makes in [false, true] {
        let mut script = Script::default()
            .makes("p/body/undoable/m", "ticket")
            .status("p/body/last", 1, StatusKey::Failed);
        if late_makes {
            script = script.makes("p/body/last/l", "ticket");
        }
        let mut drive = Drive::start(&program, "p", script);
        let l = ready_at(&mut drive, "p/body/last/l");
        for job in &mut drive.state.jobs {
            if job.id == l {
                job.leased = true;
            }
        }
        // The chain and its rerun fail at once behind one escalation, which holds back the
        // restarted `a`.
        let last = drive.job_at("p/body/last").unwrap();
        drive.end(&last);
        assert!(live_rewinds(&drive).is_empty());
        assert_eq!(failed_runs(&drive), [1, 2], "late makes: {late_makes}");
        let failed = failed_escalations(&drive);
        assert_eq!(failed.len(), 1);
        let a = drive.job_at("p/a").expect("the restarted call");
        assert!(blocks(&drive, &failed[0], &a));

        // The late hook ends before the answer. When it makes nothing, the failed chain is the
        // next one owed, and waits for its answer. When it makes a resource, the newer chain that
        // undoes it runs and ends, and the failed chain waits all the same.
        drive.end(&l);
        if late_makes {
            let undo = live_rewinds(&drive);
            assert_eq!(undo.len(), 1);
            assert!(blocks(&drive, &failed[0], &a));
            let made = made_at(&drive, "p/body/last/l");
            drive.end(&undo[0]);
            assert_eq!(drive.retired(), made);
        }
        assert!(live_rewinds(&drive).is_empty(), "late makes: {late_makes}");
        assert_eq!(failed_runs(&drive), [1, 2], "late makes: {late_makes}");
        assert_eq!(
            failed_escalations(&drive),
            failed,
            "late makes: {late_makes}"
        );
        assert!(blocks(&drive, &failed[0], &a));
        assert_eq!(drive.ready(), None);

        // The answer alone runs the chain again: it fails at once again, behind one new
        // escalation that holds `a` back still.
        let Planned::Plan(plan) = drive.answer(&failed[0], EscalationAnswer::Continue) else {
            panic!("the failed rewind's answer is refused, late makes: {late_makes}");
        };
        assert_eq!(plan.finished, Some(Fate::Ended));
        assert!(plan.reopened.is_empty(), "{plan:#?}");
        assert_eq!(planned_escalations(&plan).len(), 1, "{plan:#?}");
        assert_eq!(
            failed_runs(&drive),
            [1, 2, 3, 4],
            "late makes: {late_makes}"
        );
        let again = failed_escalations(&drive);
        assert_eq!(again.len(), 1);
        assert_ne!(again, failed);
        assert!(blocks(&drive, &again[0], &a));
        assert_eq!(drive.ready(), None);
    }
}

// ── Criterion 6 ──────────────────────────────────────────────────────────────────────────────

/// `outer` holds `CHAIN`'s `body`; a failure of `next` after it abandons `outer` above `body`'s
/// abandoned frame.
const NESTED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
  m:
    impl: { kind: agent, agent: coder }
  u:
    impl: { kind: agent, agent: coder }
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
  outer:
    impl:
      kind: sequence
      calls:
        - call: m
          as: own
        - call: a
          as: again
          rounds: [{ from: body, max: 3, exceeded: [stop] }]
        - call: body
          on_status: { failed: [{ restart: again }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds: [{ from: outer, max: 3, exceeded: [stop] }]
      - call: outer
        on_status: { failed: [{ restart: a }] }
"#;

#[test]
fn a_second_abandonment_undoes_nothing_twice() {
    let program = program_of("nested.yaml", NESTED);
    for running in [true, false] {
        let script = Script::default()
            .makes("p/outer/own", "ticket")
            .makes("p/outer/body/undoable/m", "ticket")
            .status("p/outer/body/last", 1, StatusKey::Failed)
            .status("p/outer/again", 2, StatusKey::Failed);
        let mut drive = Drive::start(&program, "p", script);
        let last = drive.run_until("p/outer/body/last");
        let own = made_at(&drive, "p/outer/own");
        let made = made_at(&drive, "p/outer/body/undoable/m");
        drive.end(&last);
        let body = drive.frame_at("p/outer/body");
        assert_eq!(drive.frame(&body).state.status, FrameStatus::Abandoned);
        let rewind = live_rewinds(&drive).pop().expect("body's chain");
        let again = drive.job_at("p/outer/again").expect("the restarted call");
        assert!(blocks(&drive, &rewind, &again));
        if !running {
            drive.end(&rewind);
            assert_eq!(drive.retired(), made);
        }
        // `again` fails, as a job the rewinds did not hold back would, and `outer` is abandoned
        // above `body`'s frame.
        drive.end(&again);
        let outer = drive.frame_at("p/outer");
        assert_eq!(drive.frame(&outer).state.status, FrameStatus::Abandoned);
        drive.run_to_wait(DRIVE_LIMIT);
        assert_eq!(drive.retired(), [made.clone(), own.clone()].concat());
        let starts = chains_started(&drive);
        let mut unique = starts.clone();
        unique.dedup();
        assert_eq!(starts, unique, "running: {running}");
        assert_eq!(starts.len(), 2, "running: {running}");
    }
}

// ── Criterion 7 ──────────────────────────────────────────────────────────────────────────────

/// Checks that `expression` in a rewind chain ends that chain only.
fn ends_only_its_chain(expression: &str) {
    let program = program_of(&format!("{expression}.yaml"), &control(expression));
    let script = Script::default()
        .makes("p/body/first", "ticket")
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let last = drive.run_until("p/body/last");
    let first = made_at(&drive, "p/body/first");
    let made = made_at(&drive, "p/body/undoable/m");
    drive.end(&last);
    let u = drive.rewind_job("p/body/undoable", 1, 0).expect("u");
    let frames_before = drive.state.frames.clone();
    drive.end(&u);
    let plan = last_plan(&drive).clone();
    assert_eq!(plan.retired, made, "{expression}");
    assert_eq!(plan.closing, None, "{expression}");
    assert!(plan.frame_states.is_empty(), "{expression}");
    assert_eq!(drive.state.frames, frames_before, "{expression}");
    assert!(drive.rewind_job("p/body/undoable", 1, 1).is_none());
    // The next chain starts in the same plan, and the waiting call runs on after it.
    let next = drive.default_rewind_of(&first[0]).expect("the next chain");
    drive.end(&next);
    let a = drive.ready().expect("the waiting call");
    assert_eq!(Some(a), drive.job_at("p/a"));
    assert_eq!(drive.state.closing, None);
}

#[test]
fn stop_in_a_rewind_chain_ends_only_it() {
    ends_only_its_chain("stop");
}

#[test]
fn skip_in_a_rewind_chain_ends_only_it() {
    ends_only_its_chain("skip");
}

/// Checks that `expression` in a sequence frame that a rewind chain's call entered ends that
/// chain only.
fn nested_ends_only_its_chain(expression: &str) {
    let program = program_of(
        &format!("nested-{expression}.yaml"),
        &nested_control(expression),
    );
    let script = Script::default()
        .makes("p/body/first", "ticket")
        .makes("p/body/undoable/m", "ticket")
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let last = drive.run_until("p/body/last");
    let first = made_at(&drive, "p/body/first");
    let made = made_at(&drive, "p/body/undoable/m");
    drive.end(&last);
    let v = drive.ready().expect("v in the chain's sequence frame");
    let live = drive.state.jobs.iter().find(|job| job.id == v).unwrap();
    let LiveWork::Call { frame, .. } = &live.work else {
        unreachable!()
    };
    let entered = drive
        .frame(frame)
        .entered_by
        .clone()
        .expect("a sequence frame");
    assert!(in_rewind(&entered.place), "{expression}");
    let frames_before = drive.state.frames.clone();
    drive.end(&v);
    let plan = last_plan(&drive).clone();
    assert_eq!(plan.retired, made, "{expression}");
    assert_eq!(plan.closing, None, "{expression}");
    assert!(plan.frame_states.is_empty(), "{expression}");
    assert!(plan.deletions.is_empty(), "{expression}");
    assert_eq!(drive.state.frames, frames_before, "{expression}");
    assert!(drive.rewind_job("p/body/undoable", 1, 1).is_none());
    // Neither `u2` nor the chain's second entry runs; the next chain starts in the same plan, and
    // the waiting call runs on after it.
    let next = drive.default_rewind_of(&first[0]).expect("the next chain");
    assert_eq!(drive.ready(), Some(next.clone()));
    drive.end(&next);
    let a = drive.ready().expect("the waiting call");
    assert_eq!(Some(a), drive.job_at("p/a"));
    assert_eq!(drive.state.closing, None);
}

#[test]
fn stop_in_a_rewind_chains_sequence_frame_ends_only_the_chain() {
    nested_ends_only_its_chain("stop");
}

#[test]
fn rematch_in_a_rewind_chains_sequence_frame_ends_only_the_chain() {
    nested_ends_only_its_chain("rematch");
}

// ── Criterion 8 ──────────────────────────────────────────────────────────────────────────────

/// Checks that each `assign` resource of `drive` had one release job, with the default rewind
/// job's fields, and was retired once.
pub(super) fn released_once(drive: &Drive<'_>, what: &str) {
    let assigned: Vec<ResourceId> = drive
        .state
        .results
        .iter()
        .filter(|result| !in_rewind(&result.place))
        .filter(|result| result.path.to_string().ends_with("/assign"))
        .flat_map(|result| result.made.iter().cloned())
        .collect();
    assert!(!assigned.is_empty(), "{what}");
    let mut releases = Vec::new();
    for stepped in &drive.history {
        for (index, frame, place) in rewind_jobs(&stepped.plan) {
            let FrameRef::Stored(frame) = frame else {
                continue;
            };
            let undone = CallPlace {
                steps: place.steps[..place.steps.len() - 1].to_vec(),
                ..place.clone()
            };
            if drive.placed(frame, &undone).site.call != name("assign") {
                continue;
            }
            assert_eq!(
                stepped.plan.jobs[index].work,
                PlannedWork::Call {
                    frame: FrameRef::Stored(frame.clone()),
                    place: place.clone(),
                    bindings: Bound::default(),
                    executor: Executor::Plane,
                    worktree: false,
                    assessment: false,
                    timeouts: Vec::new(),
                    timeout: None,
                    wait: None,
                },
                "{what}"
            );
            assert!(blocks_release(&stepped.plan, index), "{what}");
            releases.push((frame.clone(), undone));
        }
    }
    assert_eq!(releases.len(), assigned.len(), "{what}: {releases:?}");
    let mut retired = drive.retired();
    let mut expected = assigned.clone();
    retired.sort();
    expected.sort();
    assert_eq!(retired, expected, "{what}");
}

#[test]
fn assignments_are_released_once() {
    for human in ["hum", "hum_r", "hum_f"] {
        let program = program_of("assigns.yaml", &assigns(human));
        for case in ["answered", "deleted"] {
            if human == "hum_f" && case == "deleted" {
                continue;
            }
            let mut script = Script::default();
            if human == "hum_f" {
                script = script.status(&format!("p/body/y/{human}/chk"), 1, StatusKey::Failed);
            }
            let mut drive = Drive::start(&program, "p", script);
            let what = format!("{human}, {case}");
            let assign = ready_at(&mut drive, &format!("p/body/y/{human}/assign"));
            drive.end(&assign);
            if case == "deleted" {
                // `y`'s own job fails before the human call is answered, as a job the human call
                // did not hold back would, and its frame is abandoned with the human call in it.
                let y = drive.job_at("p/body/y").unwrap();
                drive.end_with(&y, JobResult::Status(StatusKey::Failed));
                let body = drive.frame_at("p/body");
                assert_eq!(
                    drive.frame(&body).state.status,
                    FrameStatus::Abandoned,
                    "{what}"
                );
            }
            drive.run_to_wait(DRIVE_LIMIT);
            released_once(&drive, &what);
        }
    }
    // A timeout chain ends the wait of `hum` or `hum_r`, which `hum_f` never reaches.
    for human in ["hum", "hum_r"] {
        for (chain, handler) in TIMED {
            let program = program_of("assigns-timed.yaml", &assigns_timed(human, chain, handler));
            let what = format!("{human}, timed out by {chain} under {handler}");
            let tc = format!("p/body/y/{human}/tc");
            let script = Script::default().status(&tc, 1, StatusKey::Failed);
            let mut drive = Drive::start(&program, "p", script);
            drive.past_closing = true;
            let assign = ready_at(&mut drive, &format!("p/body/y/{human}/assign"));
            drive.end(&assign);
            let call = drive.job_at(&format!("p/body/y/{human}")).unwrap();
            drive.held.insert(call.clone());
            let fired = drive.fire(&call, 0);
            assert!(matches!(fired, Ok(Planned::Plan(_))), "{what}: {fired:?}");
            drive.run_to_wait(DRIVE_LIMIT);
            let deleted: Vec<(usize, DeletionReason)> = drive
                .history
                .iter()
                .enumerate()
                .flat_map(|(at, stepped)| {
                    stepped
                        .plan
                        .deletions
                        .iter()
                        .filter(|deletion| deletion.job == call)
                        .map(move |deletion| (at, deletion.reason))
                })
                .collect();
            assert_eq!(deleted.len(), 1, "{what}: {deleted:?}");
            assert_eq!(deleted[0].1, DeletionReason::Deadline, "{what}");
            if handler.starts_with("[k") {
                let marked = drive
                    .history
                    .iter()
                    .position(|stepped| {
                        stepped.plan.payloads.iter().any(|update| {
                            update.job == call && update.change == PayloadChange::TimedOut
                        })
                    })
                    .unwrap_or_else(|| panic!("{what}"));
                assert!(deleted[0].0 > marked, "{what}");
            }
            released_once(&drive, &what);
        }
    }
}

#[test]
fn a_late_answer_to_a_timed_out_hook_ends_what_it_held_back() {
    let program = program_of(
        "assigns-timed.yaml",
        &assigns_timed("hum", "[tc]", "[k, { restart: a }]"),
    );
    let script = Script::default().status("p/body/y/hum/tc", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    drive.past_closing = true;
    let assign = ready_at(&mut drive, "p/body/y/hum/assign");
    drive.end(&assign);
    let hum = drive.job_at("p/body/y/hum").unwrap();
    let y = drive.job_at("p/body/y").unwrap();
    drive.held.insert(hum.clone());
    let fired = drive.fire(&hum, 0);
    assert!(matches!(fired, Ok(Planned::Plan(_))), "{fired:?}");
    // The chain's call fails: the status leaves the chain, `hum` is marked timed out and the
    // handler's `k` waits.
    let tc = drive.job_at("p/body/y/hum/tc").unwrap();
    drive.end(&tc);
    let marked = last_plan(&drive)
        .payloads
        .iter()
        .any(|update| update.job == hum && update.change == PayloadChange::TimedOut);
    assert!(marked, "{:#?}", last_plan(&drive));
    let k = drive.job_at("p/body/k").expect("the handler's call waits");
    assert!(drive.state.jobs.iter().any(|job| job.id == y));
    // The person answers `hum` while `k` waits: the answer is late, and `y`, which `hum` held
    // back in the frame the status left, is deleted as withdrawn and never becomes ready.
    drive.held.remove(&hum);
    drive.end(&hum);
    let plan = last_plan(&drive);
    assert!(
        plan.results
            .iter()
            .any(|result| result.late && result.place.steps.len() == 1),
        "{plan:#?}"
    );
    let deleted: Vec<DeletionReason> = plan
        .deletions
        .iter()
        .filter(|deletion| deletion.job == y)
        .map(|deletion| deletion.reason)
        .collect();
    assert_eq!(deleted, vec![DeletionReason::Withdrawn], "{plan:#?}");
    assert!(!plan.deletions.iter().any(|deletion| deletion.job == hum));
    assert!(!drive.state.jobs.iter().any(|job| job.id == y));
    assert_ne!(drive.ready(), Some(y.clone()));
    // The handler goes on, and the assignment is released once.
    drive.end(&k);
    drive.run_to_wait(DRIVE_LIMIT);
    let ended_y = drive
        .history
        .iter()
        .any(|stepped| matches!(&stepped.finished, Finished::Job(end) if end.job == y));
    assert!(!ended_y, "`y` ran");
    released_once(&drive, "hum answered late");
}

#[test]
fn a_failed_release_reruns_once() {
    let program = program_of("assigns.yaml", &assigns("hum"));
    let script = Script::default()
        .makes("p/body/y", "ticket")
        .undo_status("p/body/y/hum/assign", 1, StatusKey::Failed)
        .status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let assign = ready_at(&mut drive, "p/body/y/hum/assign");
    drive.end(&assign);
    let hum = drive.job_at("p/body/y/hum").unwrap();
    drive.end(&hum);
    let assigned = made_at(&drive, "p/body/y/hum/assign");
    let release = drive.default_rewind_of(&assigned[0]).expect("the release");
    drive.end(&release);

    // The escalation blocks `release` and the rerun only; the rerun waits behind it.
    let plan = last_plan(&drive).clone();
    let escalation = plan
        .jobs
        .iter()
        .position(|job| matches!(job.work, PlannedWork::Escalation { .. }))
        .unwrap();
    let blocked: Vec<&EdgeEnd> = plan
        .edges
        .iter()
        .filter(|edge| edge.blocker == EdgeEnd::Job(JobRef::New(escalation)))
        .map(|edge| &edge.blocked)
        .collect();
    let rerun = rewind_jobs(&plan);
    assert_eq!(rerun.len(), 1);
    assert_eq!(run_of(rerun[0].2), 2);
    assert_eq!(
        blocked,
        [&EdgeEnd::Release, &EdgeEnd::Job(JobRef::New(rerun[0].0))]
    );
    let escalation = drive.escalations().pop().unwrap();

    // A failed release holds back no call and no rewind chain: `last` fails, the frame is
    // abandoned, and the default rewind of what `y` made runs and retires it.
    let last = ready_at(&mut drive, "p/body/last");
    let made = made_at(&drive, "p/body/y");
    assert_eq!(made.len(), 1);
    drive.end(&last);
    let undo = drive.default_rewind_of(&made[0]).expect("the next chain");
    assert_eq!(drive.ready(), Some(undo.clone()));
    drive.end(&undo);
    assert_eq!(drive.retired(), made);

    // After a `continue`, the `run: 2` release retires the assignment once.
    drive.answer(&escalation, EscalationAnswer::Continue);
    let rerun = drive.default_rewind_of(&assigned[0]).expect("the rerun");
    drive.end(&rerun);
    assert_eq!(drive.retired(), [made, assigned].concat());
}

// ── Criterion 9 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_rematch_closes_after_its_last_rewind_and_late_job() {
    let program = program_of("rematch-rewinds.yaml", REMATCH);
    let script = Script::default()
        .makes("p/m1", "ticket")
        .makes("p/m2", "ticket");
    let mut drive = Drive::start(&program, "p", script);
    drive.past_closing = true;
    let w = ready_at(&mut drive, "p/last/w");
    for job in &mut drive.state.jobs {
        if job.id == w {
            job.leased = true;
        }
    }
    // `last` ends while its hook is leased, as a job that the hook did not hold back would.
    let last = drive.job_at("p/last").unwrap();
    drive.end(&last);
    assert_eq!(
        drive.state.closing.as_ref().map(|closing| &closing.ending),
        Some(&RunEnding::Rematched)
    );
    assert!(
        drive
            .state
            .jobs
            .iter()
            .any(|job| job.id == w && matches!(job.work, LiveWork::Call { late: true, .. }))
    );

    // Both rewinds run; the run stays open while the late hook is live.
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Waiting);
    assert_eq!(drive.retired().len(), 2);
    assert_eq!(drive.closed, None);
    assert!(
        drive
            .history
            .iter()
            .all(|stepped| stepped.plan.closed.is_none())
    );

    drive.end(&w);
    let plan = last_plan(&drive);
    assert_eq!(plan.closed, Some(RunEnding::Rematched));
    let pin = plan
        .jobs
        .iter()
        .position(|job| matches!(job.work, PlannedWork::Pin { rematched: Some(_) }))
        .expect("the new pin");
    let prepare = plan
        .jobs
        .iter()
        .position(|job| matches!(job.work, PlannedWork::Prepare { head: None }))
        .expect("the new prepare");
    assert!(blocks_release(plan, pin));
    assert!(blocks_release(plan, prepare));
    assert!(plan.clear_pins);
}

// ── Criterion 10 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_new_assign_waits_for_the_old_release() {
    let program = program_of("assigns.yaml", &assigns("hum"));
    let script = Script::default().status("p/body/last", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let assign = ready_at(&mut drive, "p/body/y/hum/assign");
    drive.end(&assign);
    let hum = drive.job_at("p/body/y/hum").unwrap();
    drive.end(&hum);
    let assigned = made_at(&drive, "p/body/y/hum/assign");
    let release = drive.default_rewind_of(&assigned[0]).expect("the release");
    // The run goes on past the release, which holds back no call, and a restart reaches `hum`
    // again while the release is live.
    let y = drive.job_at("p/body/y").unwrap();
    drive.end(&y);
    let last = drive.job_at("p/body/last").unwrap();
    drive.end(&last);
    let a = drive.job_at("p/a").unwrap();
    drive.end(&a);
    let again = job_calling(&drive, "assign").expect("the new assign");
    assert!(blocks(&drive, &release, &again));
    assert_ne!(drive.ready(), Some(again.clone()));
    drive.end(&release);
    assert_eq!(drive.ready(), Some(again));
}

#[test]
fn a_new_assign_waits_for_a_late_assign_and_its_release() {
    let program = program_of("assigns.yaml", &assigns("hum"));
    let mut drive = Drive::start(&program, "p", Script::default());
    let assign = ready_at(&mut drive, "p/body/y/hum/assign");
    for job in &mut drive.state.jobs {
        if job.id == assign {
            job.leased = true;
        }
    }
    // `y` fails while the `assign` is leased, as a job that it did not hold back would, and the
    // restart reaches `hum` again.
    let y = drive.job_at("p/body/y").unwrap();
    drive.end_with(&y, JobResult::Status(StatusKey::Failed));
    assert!(
        drive
            .state
            .jobs
            .iter()
            .any(|job| job.id == assign && matches!(job.work, LiveWork::Call { late: true, .. }))
    );
    let a = drive.job_at("p/a").unwrap();
    drive.end(&a);
    let again = job_calling(&drive, "assign").expect("the new assign");
    assert_ne!(again, assign);
    assert!(blocks(&drive, &assign, &again));

    // The late `assign` ends, and the release planned for what it made takes over its edge.
    drive.end(&assign);
    let assigned = made_at(&drive, "p/body/y/hum/assign");
    let release = drive.default_rewind_of(&assigned[0]).expect("the release");
    assert!(blocks(&drive, &release, &again));
    assert_eq!(drive.ready(), Some(release.clone()));
    drive.end(&release);
    assert_eq!(drive.ready(), Some(again));
}
