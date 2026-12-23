//! The criteria of `engine::step`, driven over the worked example's pipelines, the four-call
//! construction and small programs compiled here, through the test applier and driver of
//! [`super::engine_drive`]. The scan of the step's sources for a clock, an id source or I/O
//! stands in the domain crate's own `tests/engine_step.rs`, since a crate's tests read only
//! inside their crate.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::engine::{
    Bound, BoundInput, Cause, Closing, CounterKey, EdgeEnd, EdgeReason, EscalationAnswer, Fate,
    Finished, FrameRef, FrameState, FrameStatus, InteractionKind, JobRef, JobResult, LiveJob,
    LiveWork, NewEdge, NewJob, NewResource, Owner, Plan, Planned, PlannedWork, ReportedFact,
    ResultEnd, RevisionSource, RunEnding,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId};
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, LoadContext, PlaceChain, ProgramFrame, Sha256, compile,
};
use mintswarm_domain::pipeline::testing::{
    Ending, EventKind, FrameView, Script as SimScript, simulate,
};
use mintswarm_domain::pipeline::{CallPath, Outcome, StatusKey};
use serde_json::json;

use super::against_the_simulation::{Visits, generated};
use super::engine_drive::{DRIVE_LIMIT, Drive, Halt, Script, Stepped, in_rewind, name};
use super::{
    DEFINITIONS, FOUR_CALL, compile_fixture, compile_worked_example, fixture_input, outcome, path,
};

/// The seeds of the generated drives of each program.
const SEEDS: u64 = 8;

// ── Programs ─────────────────────────────────────────────────────────────────────────────────

/// Compiles a small program, whose human actions name the tracker action `approve`.
fn small(file: &str, text: &str) -> CompiledProgram {
    let context = LoadContext::default().with_tracker_actions(["approve"]);
    compile(fixture_input(file, text), &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

/// The head of every small program: its agent and artefact kind.
const HEAD: &str = r#"
version: 1
agents:
  coder: {}
artefacts:
  plan: { frontmatter: { builtin: plan_data } }
"#;

/// A sequence that exits with a declared output, called after a first call `a`.
const SEQUENCE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
    outcomes: [done, fine]
  s:
    impl:
      kind: sequence
      calls:
        - call: w
          outcome: { fine: [{ exit: fine }] }
    outputs: { plan: { kind: plan, from: w:plan } }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: s
        outcome: { fine: [{ exit: ok }] }
"#;

/// A handler in a sequence whose own call fails, inside a call site whose handler skips.
const FAILING_HANDLER: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: agent, agent: coder }
  inner:
    impl: { kind: sequence, calls: [{ call: w }] }
  outer:
    impl:
      kind: sequence
      calls:
        - call: inner
          on_status: { failed: [h] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: outer
        on_status: { failed: [skip] }
      - call: a
        as: last
"#;

/// Criterion 12: `x: [fix, { restart: a }]` and `y: [fix, stop]`, where `fix` is a sequence.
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

/// Criterion 13: a sequence that is a `before` and an `after` hook of one call site.
const HOOKS: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  v:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
  s:
    impl: { kind: sequence, calls: [{ call: v }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: w
        before: [s]
        after: [s]
        outcome: { done: [{ exit: fine }] }
"#;

/// Criterion 15, run-endings 2: an enclosing handler that runs a call, then passes the status up.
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

/// Criterion 15, run-endings 10: a chain of `escalate`, a call and `stop`.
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

/// A draft PR the root frame owns, then a `rematch`.
const REMATCH_WITH_PR: &str = r#"
actions:
  c:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: c
      - call: open_draft_pr
        with: { body: { template: "A change" } }
      - call: c
        as: last
        outcome: { done: [rematch] }
"#;

/// A status leaves a sequence that owns a draft PR, and the root's handler exits.
const EXIT_WITH_INNER_PR: &str = r#"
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

/// A human call with an assignment, then `[escalate, stop]`.
const HAND_OVER_WITH_ASSIGNMENT: &str = r#"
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

pub(super) fn program_of(file: &str, body: &str) -> CompiledProgram {
    small(file, &format!("{HEAD}{body}"))
}

/// The synthetic programs, by file name.
fn synthetic() -> Vec<CompiledProgram> {
    [
        ("sequence.yaml", SEQUENCE),
        ("failing-handler.yaml", FAILING_HANDLER),
        ("fix.yaml", FIX),
        ("hooks.yaml", HOOKS),
        ("passes-up.yaml", PASSES_UP),
        ("escalate-call-stop.yaml", ESCALATE_CALL_STOP),
        ("rematch.yaml", REMATCH_WITH_PR),
        ("exit.yaml", EXIT_WITH_INNER_PR),
        ("hand-over.yaml", HAND_OVER_WITH_ASSIGNMENT),
    ]
    .into_iter()
    .map(|(file, body)| program_of(file, body))
    .collect()
}

/// The four-call construction with `(b, d)` bounded at `m`.
fn four_call(m: u32) -> CompiledProgram {
    let text = FOUR_CALL.replace("max: 2", &format!("max: {m}"));
    compile_fixture("four-call.yaml", &text).unwrap()
}

/// Every call list of `program`, with its view.
fn views(program: &CompiledProgram) -> Vec<(FrameView, ProgramFrame)> {
    let mut out = Vec::new();
    for (at, frames) in &program.frames {
        for frame in frames {
            let view = match &frame.call {
                Some(call) => FrameView::from_program_at(program, at, call),
                None => FrameView::from_program(program, at),
            };
            out.push((view.unwrap_or_else(|e| panic!("{at}: {e}")), frame.clone()));
        }
    }
    out
}

/// The outcomes the generator seeded with `seed` gives every call of every call list.
pub(super) fn generated_visits(program: &CompiledProgram, seed: u64) -> Visits {
    let mut visits = Visits::default();
    for (view, _) in views(program) {
        let more = generated(&view, seed);
        visits.defaults.extend(more.defaults);
        visits.overrides.extend(more.overrides);
    }
    visits
}

/// The calls of the rewind programs that make a resource in a generated drive: every call whose
/// last path segment names one of their makers.
fn generated_makes(visits: &Visits) -> BTreeMap<CallPath, String> {
    const MAKERS: [&str; 6] = ["m", "m1", "m2", "mi", "first", "own"];
    visits
        .defaults
        .keys()
        .filter(|path| {
            let text = path.to_string();
            MAKERS.contains(&text.rsplit('/').next().unwrap_or_default())
        })
        .map(|path| (path.clone(), "ticket".to_owned()))
        .collect()
}

/// Every program and pipeline the generated drives run.
fn generated_programs() -> Vec<(CompiledProgram, Vec<String>)> {
    let mut programs = vec![compile_worked_example(DEFINITIONS)];
    programs.extend((1..=4).map(four_call));
    programs.extend(synthetic());
    programs.extend(super::engine_rewinds::programs());
    programs
        .into_iter()
        .map(|program| {
            let pipelines = program.pipelines.keys().map(|p| p.to_string()).collect();
            (program, pipelines)
        })
        .collect()
}

/// The rounds of escalation answers after which a generated drive stops.
const ANSWER_ROUNDS: usize = 16;

/// Runs every generated drive past `closing`, its scripts mixing outcomes, statuses, unknown
/// outcomes, escalation answers and fired timeout steps when `chaos` holds, and gives each
/// finished drive to `check`. Without `chaos` no timeout step fires, since the simulation does not
/// model timeouts.
///
/// With chaos, each round answers every live escalation, `continue` on even seeds and `steer` on
/// odd ones, but those whose answer the step refused as closing, which it refuses for good, and
/// runs the drive again when an answer planned something. The rounds end after one that plans
/// nothing, once the run is closed, or after [`ANSWER_ROUNDS`].
fn generated_drives(chaos: bool, mut check: impl FnMut(&Drive<'_>)) {
    for (program, pipelines) in generated_programs() {
        for pipeline in &pipelines {
            for seed in 0..SEEDS {
                let visits = generated_visits(&program, seed);
                let makes = generated_makes(&visits);
                let script = Script {
                    visits,
                    chaos: chaos.then_some(seed + 1),
                    makes,
                    timeouts: chaos.then_some(seed + 1),
                    ..Script::default()
                };
                let mut drive = Drive::start(&program, pipeline, script);
                drive.read_back = seed % 2 == 0;
                drive.past_closing = true;
                drive.run_to_wait(DRIVE_LIMIT);
                if chaos {
                    answer_in_rounds(&mut drive, seed);
                }
                check(&drive);
            }
        }
    }
}

/// Answers the live escalations of `drive` in rounds, as [`generated_drives`] says.
fn answer_in_rounds(drive: &mut Drive<'_>, seed: u64) {
    let answer = if seed.is_multiple_of(2) {
        EscalationAnswer::Continue
    } else {
        EscalationAnswer::Steer
    };
    let mut refused: BTreeSet<JobId> = BTreeSet::new();
    for _ in 0..ANSWER_ROUNDS {
        if drive.closed.is_some() {
            return;
        }
        let mut planned = false;
        for escalation in drive.escalations() {
            let live = drive.state.jobs.iter().any(|job| job.id == escalation);
            if !live || refused.contains(&escalation) {
                continue;
            }
            match drive.answer(&escalation, answer) {
                Planned::Closing => {
                    refused.insert(escalation);
                }
                Planned::Plan(_) => planned = true,
            }
        }
        if !planned {
            return;
        }
        drive.run_to_wait(DRIVE_LIMIT);
    }
}

/// Checks that no plan of `drive` retires a resource twice, that each resource a plan retires
/// was stored before its step, and that each job a plan inserts at a rewind place blocks
/// `release`.
fn check_retirements(drive: &Drive<'_>) {
    let mut retired: BTreeSet<ResourceId> = BTreeSet::new();
    for stepped in &drive.history {
        for (index, job) in stepped.plan.jobs.iter().enumerate() {
            if let PlannedWork::Call { place, .. } = &job.work
                && in_rewind(place)
            {
                assert!(
                    stepped
                        .plan
                        .edges
                        .iter()
                        .any(|edge| edge.blocked == EdgeEnd::Release
                            && edge.blocker == EdgeEnd::Job(JobRef::New(index))),
                    "the rewind job {index} does not block release"
                );
            }
        }
        for id in &stepped.plan.retired {
            assert!(
                stepped.before.resources.iter().any(|r| r.id == *id),
                "{id:?} is retired before it is stored"
            );
            assert!(retired.insert(id.clone()), "{id:?} is retired twice");
        }
    }
}

// ── Criterion 1 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn the_step_is_pure_over_generated_runs() {
    // The driver runs every step on the state, a clone and the state read back, and asserts
    // that the three agree, and so does the due rule of each ready human call with timeout steps.
    // The drives run past `closing`, so the rewinds, their failures, their reruns after an
    // answer, the fired timeout steps and the closing steps are among them.
    let mut steps = 0;
    let mut retired = 0;
    let mut reruns = 0;
    let mut fired = 0;
    generated_drives(true, |drive| {
        steps += drive.history.len();
        fired += drive.fired;
        check_retirements(drive);
        retired += drive.retired().len();
        reruns += drive
            .history
            .iter()
            .flat_map(|stepped| &stepped.plan.jobs)
            .filter(|job| match &job.work {
                PlannedWork::Call { place, .. } => place
                    .steps
                    .iter()
                    .any(|step| matches!(step.chain, PlaceChain::Rewind { run } if run > 1)),
                _ => false,
            })
            .count();
    });
    assert!(steps > 500, "{steps} steps");
    assert!(retired > 0, "no drive retires a resource");
    assert!(reruns > 0, "no drive runs a rewind again");
    assert!(fired > 0, "no drive fires a timeout step");
}

// ── Criterion 2 ──────────────────────────────────────────────────────────────────────────────

/// Whether `place` stands in a hook, a timeout or a rewind chain, which the simulation does not
/// model.
fn outside_simulation(place: &CallPlace) -> bool {
    place.steps.iter().any(|step| {
        matches!(
            step.chain,
            PlaceChain::SiteBefore
                | PlaceChain::SiteAfter { .. }
                | PlaceChain::ActionBefore
                | PlaceChain::ActionAfter { .. }
                | PlaceChain::Timeout(_)
                | PlaceChain::Rewind { .. }
        )
    })
}

/// How each frame of a drive ended, as the simulation names it; a frame that has not ended by
/// itself is left out.
fn endings(drive: &Drive<'_>) -> BTreeMap<FrameId, Ending> {
    let mut endings = BTreeMap::new();
    let length = |frame: &FrameId| drive.program.frame(&drive.key(frame)).unwrap().sites.len();
    let by_position = |frame: &FrameId, state: &FrameState, outcome: &Outcome| {
        if state.position as usize == length(frame) {
            Ending::Done
        } else {
            Ending::Exit(outcome.clone())
        }
    };
    for stepped in &drive.history {
        let plan = &stepped.plan;
        for (id, state) in &plan.frame_states {
            let before = stepped.before.frames.iter().find(|f| f.id == *id).unwrap();
            if state.status != FrameStatus::Left || before.state.status != FrameStatus::Active {
                continue;
            }
            let Some(by) = before.entered_by.as_ref() else {
                continue;
            };
            let result = plan.results.iter().find(|result| {
                result.frame == FrameRef::Stored(by.parent.clone()) && result.place == by.place
            });
            if let Some(ResultEnd::Outcome(outcome)) = result.map(|result| &result.end) {
                endings.insert(id.clone(), by_position(id, state, outcome));
            }
        }
        if plan.closing.is_none() {
            continue;
        }
        let uncaught = plan.jobs.iter().any(|job| {
            matches!(
                job.work,
                PlannedWork::Escalation {
                    cause: Some(Cause::Uncaught { .. })
                }
            )
        });
        let closing = plan.closing.as_ref().unwrap();
        let depth = |frame: &FrameId| {
            let mut depth = 0;
            let mut at = frame.clone();
            while let Some(by) = &stepped
                .after
                .frames
                .iter()
                .find(|f| f.id == at)
                .unwrap()
                .entered_by
            {
                depth += 1;
                at = by.parent.clone();
            }
            depth
        };
        let issuer = stepped
            .before
            .frames
            .iter()
            .filter(|frame| frame.state.status == FrameStatus::Active)
            .filter(|frame| !endings.contains_key(&frame.id))
            .max_by_key(|frame| depth(&frame.id));
        let Some(issuer) = issuer else {
            continue;
        };
        let after = &stepped
            .after
            .frames
            .iter()
            .find(|f| f.id == issuer.id)
            .unwrap()
            .state;
        let ending = match &closing.ending {
            RunEnding::Exit(outcome) => by_position(&issuer.id, after, outcome),
            RunEnding::Failed if uncaught => continue,
            RunEnding::Failed | RunEnding::Stopped => Ending::Stop,
            RunEnding::Rematched => Ending::Rematch,
        };
        endings.insert(issuer.id.clone(), ending);
    }
    endings
}

/// Compares each frame of `drive` that ended by itself with the simulation of its call list,
/// under a script of the outcomes the frame's calls recorded, and gives how many it compared.
fn agrees_with_the_simulation(drive: &Drive<'_>, what: &str) -> usize {
    let mut compared = 0;
    for (frame, ending) in endings(drive) {
        let results: Vec<_> = drive
            .state
            .results
            .iter()
            .filter(|result| result.frame == frame && !result.late)
            .filter(|result| !outside_simulation(&result.place))
            .collect();
        if results
            .iter()
            .any(|result| !matches!(result.end, ResultEnd::Outcome(_)))
        {
            continue;
        }
        let key = drive.key(&frame);
        let view = match &key.call {
            Some(call) => FrameView::from_program_at(drive.program, &key.path, call),
            None => FrameView::from_program(drive.program, &key.path),
        }
        .unwrap();
        let mut seen: BTreeMap<CallPath, u32> = BTreeMap::new();
        let mut script = SimScript::new();
        let mut visits = Vec::new();
        for result in &results {
            let ResultEnd::Outcome(outcome) = &result.end else {
                unreachable!();
            };
            let visit = seen.entry(result.path.clone()).or_default();
            *visit += 1;
            script = script.with_override(result.path.clone(), *visit, outcome.clone());
            visits.push((result.path.clone(), outcome.clone()));
        }
        let run = simulate(&view, &script, DRIVE_LIMIT).unwrap_or_else(|error| {
            let frames: Vec<_> = drive
                .state
                .frames
                .iter()
                .map(|f| (&f.id, f.path.to_string(), &f.state.status, f.state.position))
                .collect();
            let last = drive.history.last().unwrap();
            panic!(
                "{what}, {frame:?}: {error}\n{frames:?}\n{:?}\n{:?}\n{visits:?}",
                last.plan.closing, last.finished
            )
        });
        let simulated: Vec<(CallPath, Outcome)> = run
            .trace
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::Visit { path, outcome } => Some((path.clone(), outcome.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(visits, simulated, "{what}, {frame:?}: visits");
        assert_eq!(run.ending, ending, "{what}, {frame:?}: ending");
        let state = &drive.frame(&frame).state;
        let counters: Vec<u32> = view
            .counters
            .iter()
            .map(|counter| {
                state.counters.get(&CounterKey {
                    guarded: counter.guarded.clone(),
                    from: counter.from.clone(),
                })
            })
            .collect();
        assert_eq!(counters, run.counters, "{what}, {frame:?}: counters");
        compared += 1;
    }
    compared
}

#[test]
fn the_engine_step_agrees_with_the_simulation() {
    let mut compared = 0;
    let mut stops = 0;
    generated_drives(false, |drive| {
        let what = format!("{}", drive.state.frames[0].path);
        compared += agrees_with_the_simulation(drive, &what);
        if matches!(
            drive.state.closing.as_ref().map(|closing| &closing.ending),
            Some(RunEnding::Failed | RunEnding::Stopped | RunEnding::Rematched)
        ) {
            stops += 1;
        }
    });
    assert!(compared > 100, "{compared} frames compared");
    assert!(stops > 0, "some drive ends by a stop or a rematch");
}

#[test]
fn the_four_call_construction_ends_after_m_restarts_of_b() {
    for m in 1..=4u32 {
        let program = four_call(m);
        let script = Script::default();
        let mut drive = Drive::start(&program, "p", script);
        assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
        let closing = drive.state.closing.clone().unwrap();
        assert_eq!(closing.ending, RunEnding::Exit(outcome("x")), "m = {m}");
        let root = &drive.state.frames[0].state;
        let counter = |guarded: &str, from: &str| {
            root.counters.get(&CounterKey {
                guarded: name(guarded),
                from: name(from),
            })
        };
        assert_eq!(counter("b", "d"), m, "m = {m}");
        assert_eq!(counter("a", "c"), 3, "m = {m}");
        let b = path("p/b");
        let planned = drive
            .history
            .iter()
            .flat_map(|stepped| &stepped.plan.jobs)
            .filter(|job| match &job.work {
                PlannedWork::Call { place, .. } => place.site == name("b"),
                _ => false,
            })
            .count();
        assert_eq!(planned, 4 + m as usize, "m = {m}, {b}");
        assert_eq!(agrees_with_the_simulation(&drive, "four-call"), 1);
    }
}

// ── Criterion 3 ──────────────────────────────────────────────────────────────────────────────

/// `implement_stage` of `implementation`, where `review_code` asks for changes six times and
/// `run_gates` fails once on the sixth pass.
fn review_cap_script() -> Script {
    Script::default()
        .outcome("implementation/implement/run_gates", "pass")
        .visit("implementation/implement/run_gates", 6, "fail")
        .outcome("implementation/implement/check_review", "stale")
        .outcome("implementation/implement/review_code", "change_request")
}

fn implement_counter(guarded: &str, from: &str) -> CounterKey {
    CounterKey {
        guarded: name(guarded),
        from: name(from),
    }
}

/// Drives `implementation` to the plan that cancels the sixth transfer from `review_code`.
fn to_the_review_cap(program: &CompiledProgram) -> Drive<'_> {
    let mut drive = Drive::start(program, "implementation", review_cap_script());
    for _ in 0..DRIVE_LIMIT {
        let job = drive.ready().expect("a job is ready before the cap");
        drive.end(&job);
        let held = drive
            .history
            .last()
            .unwrap()
            .plan
            .frame_states
            .iter()
            .any(|(_, state)| state.hold.is_some());
        if held {
            return drive;
        }
    }
    panic!("the drive reached its bound before the cap");
}

#[test]
fn a_cancelled_transfer_holds_its_resets_through_a_read_back() {
    let program = compile_worked_example(DEFINITIONS);
    for choice in ["continue", "accept", "stop"] {
        let mut drive = to_the_review_cap(&program);
        let implement = drive.frame_at("implementation/implement");
        let plan = drive.history.last().unwrap().plan.clone();
        let (_, state) = plan
            .frame_states
            .iter()
            .find(|(id, _)| *id == implement)
            .unwrap();
        let hold = state.hold.as_ref().unwrap();
        let run_gates = implement_counter("write_code", "run_gates");
        let review_code = implement_counter("write_code", "review_code");
        assert_eq!(hold.resets, vec![run_gates.clone()]);
        assert_eq!(state.counters.get(&review_code), 5);
        assert_eq!(state.counters.get(&run_gates), 1);
        let own = plan
            .jobs
            .iter()
            .position(|job| matches!(&job.work, PlannedWork::Call { place, .. } if place.steps.len() == 1 && matches!(place.steps[0].chain, PlaceChain::Exceeded { .. })))
            .expect("review_cap's own job");
        let PlannedWork::Call { place, .. } = &plan.jobs[own].work else {
            unreachable!();
        };
        let review_cap = drive.path(&implement, place).to_string();
        assert!(review_cap.ends_with("/review_cap"), "{review_cap}");
        let assign = plan
            .jobs
            .iter()
            .position(|job| matches!(&job.work, PlannedWork::Call { place, .. } if place.steps.last().is_some_and(|step| step.chain == PlaceChain::ActionBefore)))
            .expect("the assign job");
        assert!(
            plan.edges.contains(&NewEdge {
                blocked: EdgeEnd::Job(JobRef::New(own)),
                blocker: EdgeEnd::Job(JobRef::New(assign)),
                reason: EdgeReason::Pipeline,
            }),
            "the assign hook blocks review_cap's own job"
        );

        let assign = drive.ready().unwrap();
        drive.end(&assign);
        let review_cap_job = drive.job_at(&review_cap).expect("review_cap waits");
        let plan = &drive.history.last().unwrap().plan;
        assert_eq!(plan.resources.len(), 1);
        assert_eq!(plan.resources[0].effect, "assign");
        assert_eq!(
            plan.resources[0].owner,
            Owner::Interaction(JobRef::Live(review_cap_job.clone()))
        );

        drive.round_trip();
        drive.script = review_cap_script().visit(&review_cap, 1, choice);
        drive.end(&review_cap_job);
        let assignment = drive
            .state
            .resources
            .iter()
            .find(|resource| resource.effect == "assign")
            .unwrap();
        assert_eq!(
            assignment.owner,
            Owner::Frame(implement.clone()),
            "{choice}"
        );
        let release = drive.ready().unwrap();
        drive.end(&release);

        let state = &drive.frame(&implement).state;
        assert_eq!(state.hold, None, "{choice}");
        match choice {
            "continue" => {
                assert_eq!(state.counters.get(&run_gates), 0);
                assert_eq!(state.counters.get(&review_code), 5);
                let write_code = drive.job_at("implementation/implement/write_code").unwrap();
                let live = drive
                    .state
                    .jobs
                    .iter()
                    .find(|job| job.id == write_code)
                    .unwrap();
                let LiveWork::Call { place, .. } = &live.work else {
                    unreachable!();
                };
                assert_eq!(place.pass, state.pass());
                assert_eq!(state.pass(), 8);
            }
            "accept" => {
                assert_eq!(state.counters.get(&run_gates), 1);
                assert_eq!(state.counters.get(&review_code), 5);
                assert_eq!(state.status, FrameStatus::Left);
                assert_eq!(state.pass(), 7);
            }
            _ => {
                assert_eq!(
                    drive.state.closing,
                    Some(Closing {
                        ending: RunEnding::Stopped,
                        heir: None,
                        worktree_lost: false,
                    })
                );
                assert_eq!(drive.closed, None);
            }
        }
    }
}

// ── Criteria 4 and 14 ────────────────────────────────────────────────────────────────────────

/// `implement_stage` runs through `push` and asks for changes, then `write_code` cannot proceed;
/// `implement` does so `times` times.
fn cannot_proceed_script(times: u32) -> Script {
    let mut script = Script::default()
        .outcome("implementation/implement/run_gates", "pass")
        .outcome("implementation/implement/check_review", "stale")
        .outcome("implementation/implement/review_code", "change_request");
    for time in 1..=times {
        script = script.status(
            "implementation/implement/write_code",
            2 * time,
            StatusKey::CannotProceed,
        );
    }
    script
}

/// Ends ready jobs until a plan records a status at `implement` in the root frame.
fn until_implement_cannot_proceed(drive: &mut Drive<'_>) -> Plan {
    let implement = CallPlace {
        pass: 0,
        site: name("implement"),
        steps: Vec::new(),
    };
    for _ in 0..DRIVE_LIMIT {
        let job = drive.ready().expect("a job is ready");
        drive.end(&job);
        let plan = &drive.history.last().unwrap().plan;
        let status = plan.results.iter().any(|result| {
            result.place.site == implement.site
                && result.place.steps.is_empty()
                && matches!(result.end, ResultEnd::Status { .. })
        });
        if status {
            return plan.clone();
        }
    }
    panic!("the drive reached its bound");
}

#[test]
fn restart_plan_raises_the_root_pass_and_rebinds_forward_references() {
    let program = compile_worked_example(DEFINITIONS);
    let mut drive = Drive::start(&program, "implementation", cannot_proceed_script(1));
    let plan = until_implement_cannot_proceed(&mut drive);
    let root = FrameId("f-0".to_owned());
    let (_, state) = plan
        .frame_states
        .iter()
        .find(|(id, _)| *id == root)
        .unwrap();
    assert_eq!(state.pass_targets, vec![1]);
    assert_eq!(state.pass(), 2);
    let write_code = drive.run_until("implementation/implement/write_code");
    let bound: &Bound = &drive.bindings[&write_code];
    let Some(BoundInput::Revision(plan)) = bound.inputs.get(&name("plan")) else {
        panic!("write_code reads no plan: {bound:?}");
    };
    assert_eq!(plan.revision.key.frame, root);
    assert_eq!(plan.revision.key.place.site, name("plan"));
    assert_eq!(plan.revision.key.place.pass, 2);
}

#[test]
fn below_the_cap_the_restart_abandons_the_inner_frame() {
    let program = compile_worked_example(DEFINITIONS);
    let mut drive = Drive::start(&program, "implementation", cannot_proceed_script(1));
    let inner = {
        let job = drive.run_until("implementation/implement/write_code");
        let LiveWork::Call { frame, .. } =
            &drive.state.jobs.iter().find(|j| j.id == job).unwrap().work
        else {
            unreachable!();
        };
        frame.clone()
    };
    let plan = until_implement_cannot_proceed(&mut drive);
    let (_, state) = plan
        .frame_states
        .iter()
        .find(|(id, _)| *id == inner)
        .unwrap();
    assert_eq!(state.status, FrameStatus::Abandoned);
    let root = plan
        .frame_states
        .iter()
        .find(|(id, _)| id.0 == "f-0")
        .unwrap();
    assert_eq!(root.1.pass(), 2);
}

#[test]
fn cannot_proceed_at_the_cap_of_plan_hands_the_draft_pr_to_the_escalation() {
    let program = compile_worked_example(DEFINITIONS);
    let mut drive = Drive::start(&program, "implementation", cannot_proceed_script(3));
    let mut frames = Vec::new();
    for _ in 0..3 {
        let job = drive.run_until("implementation/implement/write_code");
        let LiveWork::Call { frame, .. } =
            &drive.state.jobs.iter().find(|j| j.id == job).unwrap().work
        else {
            unreachable!();
        };
        frames.push(frame.clone());
        until_implement_cannot_proceed(&mut drive);
    }
    // The draft PRs of the two frames that the restarts abandoned have been undone by their
    // default rewinds, before the next call ran; the third frame's is still its own.
    let owned = |frame: &FrameId| {
        drive
            .state
            .resources
            .iter()
            .filter(|resource| resource.effect == "open_draft_pr")
            .filter(|resource| resource.owner == Owner::Frame(frame.clone()))
            .count()
    };
    assert_eq!(owned(&frames[0]), 0);
    assert_eq!(owned(&frames[1]), 0);
    assert_eq!(owned(&frames[2]), 1);
    assert_eq!(drive.retired().len(), 2);
    let current = drive
        .state
        .resources
        .iter()
        .find(|resource| resource.owner == Owner::Frame(frames[2].clone()))
        .unwrap()
        .id
        .clone();
    let escalate = drive.run_until("implementation/plan/escalate");
    drive.end(&escalate);
    let escalation = drive.escalations().pop().expect("a live escalation");
    let heir = Owner::Interaction(escalation);
    assert_eq!(
        drive.state.closing,
        Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(heir.clone()),
            worktree_lost: false,
        })
    );
    let resource = drive
        .state
        .resources
        .iter()
        .find(|r| r.id == current)
        .unwrap();
    assert_eq!(resource.owner, heir);
}

// ── Criterion 5 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_sequence_call_pushes_a_frame_and_exits_at_its_entering_place() {
    let program = program_of("sequence.yaml", SEQUENCE);
    let script = Script::default().outcome("p/s/w", "fine");
    let mut drive = Drive::start(&program, "p", script);
    let a = drive.ready().unwrap();
    drive.end(&a);
    let place = CallPlace {
        pass: 1,
        site: name("s"),
        steps: Vec::new(),
    };
    let plan = drive.history.last().unwrap().plan.clone();
    assert_eq!(plan.frames.len(), 1);
    assert_eq!(plan.frames[0].state, FrameState::entered());
    let entered = plan.frames[0].entered_by.as_ref().unwrap();
    assert_eq!(entered.parent, FrameRef::Stored(FrameId("f-0".to_owned())));
    assert_eq!(entered.place, place);

    let w = drive.ready().unwrap();
    drive.end(&w);
    let plan = drive.history.last().unwrap().plan.clone();
    let root = FrameRef::Stored(FrameId("f-0".to_owned()));
    let result = plan
        .results
        .iter()
        .find(|result| result.frame == root && result.place == place)
        .expect("the sequence call's result");
    assert_eq!(result.end, ResultEnd::Outcome(outcome("fine")));
    let copy = plan
        .revisions
        .iter()
        .find(|planned| matches!(planned.source, RevisionSource::Copy { .. }))
        .expect("a copy of the declared output");
    assert_eq!(copy.revision.key.place, place);
    assert_eq!(copy.revision.key.output, name("plan"));
    assert_eq!(result.produced, vec![copy.revision.key.clone()]);
    assert_eq!(
        plan.closing.map(|closing| closing.ending),
        Some(RunEnding::Exit(outcome("ok")))
    );
}

// ── Criterion 6 ──────────────────────────────────────────────────────────────────────────────

/// Checks criterion 6 on one step.
fn check_criterion_6(stepped: &Stepped) {
    for index in 0..stepped.plan.jobs.len() {
        let blocks = stepped.plan.edges.iter().any(|edge| {
            edge.blocked == EdgeEnd::Release && edge.blocker == EdgeEnd::Job(JobRef::New(index))
        });
        assert!(
            blocks,
            "job {index} of {:#?} blocks no release",
            stepped.plan
        );
    }
    assert!(
        stepped.closed || stepped.closed_before || has_live_job(stepped),
        "no job is live after {:#?}",
        stepped.plan
    );
}

/// Whether a job other than `release` is live after the step.
fn has_live_job(stepped: &Stepped) -> bool {
    stepped
        .after
        .jobs
        .iter()
        .any(|job| job.work != LiveWork::Release)
}

#[test]
fn every_plan_that_leaves_the_run_active_has_a_live_job() {
    // Over drives that run past `closing`: every planned job, a rewind job, a rerun and a release
    // included, blocks `release`, and a step that does not close the run leaves a live job, the
    // cancel path's job of a `Stopped` run among them. No resource is retired twice.
    let mut steps = 0;
    generated_drives(true, |drive| {
        check_retirements(drive);
        for stepped in &drive.history {
            check_criterion_6(stepped);
            steps += 1;
        }
    });
    assert!(steps > 500, "{steps} steps");
}

#[test]
fn a_stop_without_an_escalate_closes_after_the_cancel_path() {
    let program = program_of("fix.yaml", FIX);
    let script = Script::default().outcome("p/c", "y").makes("p/a", "ticket");
    let mut drive = Drive::start(&program, "p", script);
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
        assert!(drive.closed.is_none());
    };
    // The rewind of what `a` made has run, and only the cancel path's job is left.
    assert_eq!(drive.retired().len(), 1);
    let live: Vec<&LiveWork> = drive.state.jobs.iter().map(|job| &job.work).collect();
    assert_eq!(live, [&LiveWork::Release, &LiveWork::CancelPath]);
    assert_eq!(
        drive.state.closing,
        Some(Closing {
            ending: RunEnding::Stopped,
            heir: None,
            worktree_lost: false,
        })
    );
    let Planned::Plan(plan) = drive.end(&cancel_path) else {
        panic!("the cancel path's end is refused");
    };
    assert_eq!(plan.closed, Some(RunEnding::Stopped));
    assert_eq!(drive.closed, Some(RunEnding::Stopped));
    let cancelled = drive
        .state
        .jobs
        .iter()
        .find(|job| job.work == LiveWork::Interaction(Some(InteractionKind::Cancelled)))
        .expect("the cancelled interaction");
    assert!(cancelled.blocks.contains(&JobId("j-0".to_owned())));
    assert!(
        !drive
            .state
            .jobs
            .iter()
            .any(|job| job.work == LiveWork::AwaitMerged || job.work == LiveWork::CancelPath)
    );
    assert!(drive.state.resources.is_empty());
}

/// Cancels every live escalation of `fork` in rounds, those refused as closing excepted, running
/// to the next wait after each round with nothing spent, and gives whether the fork closes within
/// [`ANSWER_ROUNDS`] rounds.
fn cancels_to_the_close(mut fork: Drive<'_>) -> bool {
    fork.spend = false;
    let mut refused: BTreeSet<JobId> = BTreeSet::new();
    for _ in 0..ANSWER_ROUNDS {
        if fork.closed.is_some() {
            return true;
        }
        for escalation in fork.escalations() {
            let live = fork.state.jobs.iter().any(|job| job.id == escalation);
            if !live || refused.contains(&escalation) {
                continue;
            }
            if fork.answer(&escalation, EscalationAnswer::Cancel) == Planned::Closing {
                refused.insert(escalation);
            }
        }
        let limit = fork.ends + DRIVE_LIMIT;
        fork.run_to_wait(limit);
    }
    fork.closed.is_some()
}

/// The forks a drive took at its waited-for escalations: in all, at a failed rewind's, and at a
/// kept cancel path job's.
#[derive(Default)]
struct Forks {
    all: usize,
    rewinds: usize,
    cancel_paths: usize,
}

impl Forks {
    /// Forks `drive` when the run waits for an escalation, and checks that cancelling closes the
    /// fork.
    fn at(&mut self, drive: &Drive<'_>, what: &str) {
        let waited = drive.waited_escalations();
        if waited.is_empty() || drive.closed.is_some() {
            return;
        }
        for escalation in &waited {
            let live = drive.state.jobs.iter().find(|job| job.id == *escalation);
            let live = live.unwrap();
            if matches!(live.cause, Some(Cause::RewindFailed { .. })) {
                self.rewinds += 1;
            }
            let kept_cancel_path = live.blocks.iter().any(|blocked| {
                drive
                    .state
                    .jobs
                    .iter()
                    .any(|job| job.id == *blocked && job.work == LiveWork::CancelPath)
            });
            if kept_cancel_path {
                self.cancel_paths += 1;
            }
        }
        self.all += 1;
        assert!(
            cancels_to_the_close(drive.clone()),
            "{what}: cancelling does not close the run from {:#?}",
            drive.state
        );
    }

    /// Ends ready jobs of `drive` one at a time, forking after each step.
    fn run(&mut self, drive: &mut Drive<'_>, what: &str) {
        while drive.advance_one() {
            assert!(
                drive.ends < DRIVE_LIMIT,
                "{what}: the drive reached its bound"
            );
            self.at(drive, what);
        }
    }
}

#[test]
fn cancel_closes_the_run_from_every_waited_escalation() {
    let mut forks = Forks::default();
    for (program, pipelines) in generated_programs() {
        for pipeline in &pipelines {
            for seed in 0..SEEDS {
                let what = format!("{pipeline} {seed}");
                let visits = generated_visits(&program, seed);
                let makes = generated_makes(&visits);
                let script = Script {
                    visits,
                    chaos: Some(seed + 1),
                    makes,
                    timeouts: Some(seed + 1),
                    ..Script::default()
                };
                let mut drive = Drive::start(&program, pipeline, script);
                drive.read_back = seed % 2 == 0;
                drive.past_closing = true;
                forks.run(&mut drive, &what);
                // The answer rounds of `answer_in_rounds`, one job at a time.
                let answer = if seed.is_multiple_of(2) {
                    EscalationAnswer::Continue
                } else {
                    EscalationAnswer::Steer
                };
                let mut refused: BTreeSet<JobId> = BTreeSet::new();
                for _ in 0..ANSWER_ROUNDS {
                    if drive.closed.is_some() {
                        break;
                    }
                    let mut planned = false;
                    for escalation in drive.escalations() {
                        let live = drive.state.jobs.iter().any(|job| job.id == escalation);
                        if !live || refused.contains(&escalation) {
                            continue;
                        }
                        match drive.answer(&escalation, answer) {
                            Planned::Closing => {
                                refused.insert(escalation);
                            }
                            Planned::Plan(_) => {
                                planned = true;
                                forks.at(&drive, &what);
                            }
                        }
                    }
                    if !planned {
                        break;
                    }
                    forks.run(&mut drive, &what);
                }
            }
        }
    }
    assert!(forks.all > 0, "no fork is taken");
    assert!(forks.rewinds > 0, "no fork at a failed rewind's escalation");
    assert!(
        forks.cancel_paths > 0,
        "no fork at a kept cancel path job's escalation"
    );
}

/// Drives `body` of `file` under `script` past `closing`, and checks that the rewinds of what
/// the ending abandoned run, one job each, and that the plan which ends the last of them closes
/// the run with `ending`.
fn closes_after_its_rewinds(file: &str, body: &str, script: Script, ending: RunEnding) {
    let program = program_of(file, body);
    let mut drive = Drive::start(&program, "p", script);
    drive.past_closing = true;
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended, "{file}");
    assert_eq!(drive.closed, Some(ending.clone()), "{file}");
    let closing = drive
        .history
        .iter()
        .position(|stepped| stepped.plan.closing.is_some())
        .unwrap();
    let after: Vec<&Stepped> = drive.history[closing..].iter().collect();
    assert!(!after[0].closed, "{file}: the ending step does not close");
    for stepped in &after[..after.len() - 1] {
        assert!(has_live_job(stepped), "{file}");
        assert!(!stepped.closed, "{file}");
    }
    let last = after.last().unwrap();
    assert!(last.closed, "{file}");
    assert_eq!(drive.retired().len(), 1, "{file}");
    assert_eq!(last.plan.retired.len(), 1, "{file}");
    assert!(drive.state.resources.is_empty(), "{file}");
    if ending == RunEnding::Rematched {
        let pins = last
            .plan
            .jobs
            .iter()
            .filter(|job| {
                matches!(
                    job.work,
                    PlannedWork::Pin { .. } | PlannedWork::Prepare { .. }
                )
            })
            .count();
        assert_eq!(pins, 2, "{file}");
    }
}

#[test]
fn a_rematch_with_resources_to_undo_closes_after_its_rewind() {
    closes_after_its_rewinds(
        "rematch.yaml",
        REMATCH_WITH_PR,
        Script::default(),
        RunEnding::Rematched,
    );
}

#[test]
fn a_root_exit_with_inner_resources_to_undo_closes_after_its_rewind() {
    let script = Script::default().status("p/inner/w", 1, StatusKey::Failed);
    closes_after_its_rewinds(
        "exit.yaml",
        EXIT_WITH_INNER_PR,
        script,
        RunEnding::Exit(outcome("out")),
    );
}

// ── Criterion 7 ──────────────────────────────────────────────────────────────────────────────

/// Checks criterion 7 on one step.
fn check_criterion_7(drive: &Drive<'_>, stepped: &Stepped) {
    let plan = &stepped.plan;
    if let Finished::Job(end) = &stepped.finished {
        let live = stepped
            .before
            .jobs
            .iter()
            .find(|job| job.id == end.job)
            .unwrap();
        let LiveWork::Call {
            frame,
            place,
            assessment,
            ..
        } = &live.work
        else {
            unreachable!();
        };
        let at: Vec<_> = plan
            .results
            .iter()
            .filter(|result| {
                result.frame == FrameRef::Stored(frame.clone()) && result.place == *place
            })
            .collect();
        match &end.result {
            JobResult::Outcome { .. } if *assessment => assert!(at.is_empty()),
            JobResult::Suspended => {}
            // A default rewind declares only `done`; it never reads the routing of the call it
            // undoes.
            JobResult::Outcome { outcome, .. } if drive.is_default_rewind(frame, place) => {
                assert_eq!(at.len(), 1, "{place:?}");
                let expected = if *outcome == super::outcome("done") {
                    ResultEnd::Outcome(outcome.clone())
                } else {
                    ResultEnd::Status {
                        status: StatusKey::Failed,
                        cause: None,
                    }
                };
                assert_eq!(at[0].end, expected);
                assert!(at[0].produced.is_empty());
            }
            JobResult::Outcome { outcome, .. } => {
                assert_eq!(at.len(), 1, "{place:?}");
                let known = drive
                    .placed(frame, place)
                    .occurrence
                    .routing
                    .outcomes
                    .contains_key(outcome);
                let expected = if known {
                    ResultEnd::Outcome(outcome.clone())
                } else {
                    ResultEnd::Status {
                        status: StatusKey::Failed,
                        cause: None,
                    }
                };
                assert_eq!(at[0].end, expected);
                assert_eq!(at[0].read, end.bindings.read());
                let produced: Vec<_> = plan
                    .revisions
                    .iter()
                    .filter(|planned| matches!(planned.source, RevisionSource::Produced { .. }))
                    .filter(|planned| {
                        planned.revision.key.frame == *frame && planned.revision.key.place == *place
                    })
                    .map(|planned| planned.revision.key.clone())
                    .collect();
                assert_eq!(at[0].produced, produced);
            }
            JobResult::Status(status) => {
                assert_eq!(at.len(), 1, "{place:?}");
                assert_eq!(
                    at[0].end,
                    ResultEnd::Status {
                        status: *status,
                        cause: None,
                    }
                );
                assert_eq!(at[0].read, end.bindings.read());
            }
        }
    }
    if plan.closing.is_some() {
        return;
    }
    for (id, state) in &plan.frame_states {
        let before = stepped.before.frames.iter().find(|f| f.id == *id).unwrap();
        if state.status != FrameStatus::Left || before.state.status != FrameStatus::Active {
            continue;
        }
        let by = before.entered_by.as_ref().unwrap();
        let at: Vec<_> = plan
            .results
            .iter()
            .filter(|result| {
                result.frame == FrameRef::Stored(by.parent.clone()) && result.place == by.place
            })
            .collect();
        assert_eq!(at.len(), 1, "{id:?}");
        assert!(matches!(at[0].end, ResultEnd::Outcome(_)));
    }
}

#[test]
fn every_finished_invocation_records_one_result() {
    let mut steps = 0;
    generated_drives(true, |drive| {
        for stepped in &drive.history {
            check_criterion_7(drive, stepped);
            steps += 1;
        }
    });
    assert!(steps > 500, "{steps} steps");
}

#[test]
fn an_unknown_outcome_keeps_what_the_job_made_and_reported() {
    let program = program_of("sequence.yaml", SEQUENCE);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    drive.end(&a);
    let w = drive.ready().unwrap();
    let inner = drive.frame_at("p/s");
    let escalation = JobId("j-unknown-escalation".to_owned());
    drive.state.jobs.push(LiveJob {
        id: escalation.clone(),
        leased: false,
        work: LiveWork::Interaction(Some(mintswarm_domain::engine::InteractionKind::Escalation)),
        cause: None,
        blocks: Vec::new(),
    });
    let facts = vec![ReportedFact::Escalated(escalation.clone())];
    let result = JobResult::Outcome {
        outcome: outcome("bogus"),
        outputs: Vec::new(),
        facts: facts.clone(),
        made: vec![NewResource {
            effect: "open_draft_pr".to_owned(),
            resource: json!({}),
            owner: Owner::WorkItem,
        }],
    };
    drive.end_with(&w, result);
    let plan = &drive.history.last().unwrap().plan;
    let at: Vec<_> = plan
        .results
        .iter()
        .filter(|result| result.frame == FrameRef::Stored(inner.clone()))
        .collect();
    assert_eq!(at.len(), 1, "{:#?}", plan.results);
    assert_eq!(
        at[0].end,
        ResultEnd::Status {
            status: StatusKey::Failed,
            cause: None,
        }
    );
    assert_eq!(at[0].facts, facts);
    assert_eq!(at[0].made.len(), 1);
    // The failure passes up to the root, whose ending escalation takes what the run still owns,
    // the resource made with the unknown outcome included.
    let made = &plan.resources[at[0].made[0]];
    assert_eq!(made.effect, "open_draft_pr");
    let Owner::Interaction(JobRef::New(holder)) = made.owner else {
        panic!("{:?}", made.owner);
    };
    assert!(matches!(
        plan.jobs[holder].work,
        PlannedWork::Escalation { .. }
    ));
    let edge = NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::Live(escalation)),
        reason: EdgeReason::Interaction,
    };
    assert_eq!(
        plan.edges
            .iter()
            .filter(|planned| **planned == edge)
            .count(),
        1,
        "{:#?}",
        plan.edges
    );
}

// ── Criterion 8 ──────────────────────────────────────────────────────────────────────────────

fn failing_handler() -> (CompiledProgram, Script) {
    let script = Script::default()
        .status("p/outer/inner/w", 1, StatusKey::Failed)
        .status("p/outer/inner/h", 1, StatusKey::Failed);
    (program_of("failing-handler.yaml", FAILING_HANDLER), script)
}

#[test]
fn a_failing_handler_passes_its_failure_up_without_running_again() {
    let (program, script) = failing_handler();
    let mut drive = Drive::start(&program, "p", script);
    drive.run_to_wait(DRIVE_LIMIT);
    let outer_place = CallPlace {
        pass: 1,
        site: name("outer"),
        steps: Vec::new(),
    };
    let handlers = drive
        .history
        .iter()
        .flat_map(|stepped| &stepped.plan.jobs)
        .filter(|job| match &job.work {
            PlannedWork::Call { place, .. } => place
                .steps
                .iter()
                .any(|step| matches!(step.chain, PlaceChain::SiteStatus(_))),
            _ => false,
        })
        .count();
    assert_eq!(handlers, 1);
    let status = drive.state.results.iter().any(|result| {
        result.frame.0 == "f-0"
            && result.place == outer_place
            && result.end
                == ResultEnd::Status {
                    status: StatusKey::Failed,
                    cause: None,
                }
    });
    assert!(status);
}

#[test]
fn no_frame_is_abandoned_before_a_control_expression_takes_effect() {
    let (program, script) = failing_handler();
    let mut drive = Drive::start(&program, "p", script);
    let h = drive.run_until("p/outer/inner/h");
    let inner = drive.frame_at("p/outer/inner");
    let outer = drive.frame_at("p/outer");
    assert_eq!(drive.frame(&inner).state.status, FrameStatus::Active);
    drive.end(&h);
    let plan = &drive.history.last().unwrap().plan;
    for frame in [&inner, &outer] {
        let (_, state) = plan
            .frame_states
            .iter()
            .find(|(id, _)| id == frame)
            .unwrap();
        assert_eq!(state.status, FrameStatus::Abandoned, "{frame:?}");
    }
    assert!(drive.job_at("p/last").is_some());
}

// ── Criterion 9 ──────────────────────────────────────────────────────────────────────────────

/// Drives `sequence.yaml` to its inner `w`, leaves the inner frame and gives `w`'s job, leased
/// and late.
fn late_w(drive: &mut Drive<'_>) -> JobId {
    let a = drive.ready().unwrap();
    drive.end(&a);
    let w = drive.ready().unwrap();
    let inner = drive.frame_at("p/s");
    for frame in &mut drive.state.frames {
        if frame.id == inner {
            frame.state.status = FrameStatus::Left;
        }
    }
    for job in &mut drive.state.jobs {
        if job.id == w {
            job.leased = true;
            if let LiveWork::Call { late, .. } = &mut job.work {
                *late = true;
            }
        }
    }
    w
}

#[test]
fn a_late_job_records_its_result_and_plans_no_call() {
    let program = program_of("sequence.yaml", SEQUENCE);
    let mut drive = Drive::start(&program, "p", Script::default());
    let w = late_w(&mut drive);
    let result = JobResult::Outcome {
        outcome: outcome("done"),
        outputs: vec![(name("plan"), Sha256("late".to_owned()))],
        facts: Vec::new(),
        made: vec![NewResource {
            effect: "open_draft_pr".to_owned(),
            resource: json!({}),
            owner: Owner::WorkItem,
        }],
    };
    drive.end_with(&w, result);
    let plan = &drive.history.last().unwrap().plan;
    assert_eq!(plan.finished, Some(Fate::Ended));
    assert_eq!(plan.results.len(), 1);
    assert!(plan.results[0].late);
    assert_eq!(plan.results[0].end, ResultEnd::Outcome(outcome("done")));
    assert_eq!(plan.resources.len(), 1);
    assert_eq!(
        plan.resources[0].owner,
        Owner::Frame(FrameId("f-0".to_owned()))
    );
    assert!(plan.jobs.is_empty());
    assert!(plan.frames.is_empty());
    assert!(plan.frame_states.is_empty());
}

#[test]
fn an_escalation_a_late_job_names_blocks_release() {
    let program = program_of("sequence.yaml", SEQUENCE);
    let mut drive = Drive::start(&program, "p", Script::default());
    let w = late_w(&mut drive);
    let escalation = JobId("j-late-escalation".to_owned());
    drive.state.jobs.push(LiveJob {
        id: escalation.clone(),
        leased: false,
        work: LiveWork::Interaction(Some(mintswarm_domain::engine::InteractionKind::Escalation)),
        cause: None,
        blocks: Vec::new(),
    });
    let result = JobResult::Outcome {
        outcome: outcome("done"),
        outputs: vec![(name("plan"), Sha256("late".to_owned()))],
        facts: vec![ReportedFact::Escalated(escalation.clone())],
        made: Vec::new(),
    };
    drive.end_with(&w, result);
    let plan = &drive.history.last().unwrap().plan;
    assert!(plan.results[0].late);
    let edge = NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::Live(escalation)),
        reason: EdgeReason::Interaction,
    };
    assert_eq!(
        plan.edges
            .iter()
            .filter(|planned| **planned == edge)
            .count(),
        1,
        "{:#?}",
        plan.edges
    );
    assert!(plan.jobs.is_empty());
}

// ── Criteria 10 and 11 ───────────────────────────────────────────────────────────────────────

/// A live escalation that blocks only the item's `release`.
fn add_escalation(drive: &mut Drive<'_>, id: &str) -> JobId {
    let escalation = JobId(id.to_owned());
    drive.state.jobs.push(LiveJob {
        id: escalation.clone(),
        leased: false,
        work: LiveWork::Interaction(Some(mintswarm_domain::engine::InteractionKind::Escalation)),
        cause: None,
        blocks: vec![JobId("j-0".to_owned())],
    });
    escalation
}

#[test]
fn an_answer_to_an_unwaited_escalation_ends_only_it() {
    let program = program_of("sequence.yaml", SEQUENCE);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    for job in &mut drive.state.jobs {
        if job.id == a {
            job.leased = true;
        }
    }
    let escalation = add_escalation(&mut drive, "e-1");
    let planned = drive.answer(&escalation, EscalationAnswer::Continue);
    assert_eq!(
        planned,
        Planned::Plan(Plan {
            finished: Some(Fate::Ended),
            ..Plan::default()
        })
    );
    assert!(drive.state.jobs.iter().any(|job| job.id == a));
}

#[test]
fn a_closing_run_refuses_an_unwaited_escalation_answer() {
    let program = program_of("sequence.yaml", SEQUENCE);
    let mut drive = Drive::start(&program, "p", Script::default());
    let escalation = add_escalation(&mut drive, "e-1");
    drive.state.closing = Some(Closing {
        ending: RunEnding::Failed,
        heir: Some(Owner::Interaction(escalation.clone())),
        worktree_lost: false,
    });
    for answer in [EscalationAnswer::Continue, EscalationAnswer::Steer] {
        assert_eq!(drive.answer(&escalation, answer), Planned::Closing);
    }
}

#[test]
fn continue_and_steer_reopen_a_kept_job_while_closing() {
    let program = program_of("sequence.yaml", SEQUENCE);
    for answer in [EscalationAnswer::Continue, EscalationAnswer::Steer] {
        let mut drive = Drive::start(&program, "p", Script::default());
        let prepare = JobId("p-1".to_owned());
        drive.state.jobs.push(LiveJob {
            id: prepare.clone(),
            leased: false,
            work: LiveWork::Prepare,
            cause: None,
            blocks: Vec::new(),
        });
        let Ok(Planned::Plan(plan)) = drive.step(Finished::Spent {
            job: prepare.clone(),
        }) else {
            panic!("the spent prepare is refused");
        };
        assert_eq!(plan.finished, Some(Fate::Kept));
        assert_eq!(
            plan.jobs,
            vec![NewJob {
                work: PlannedWork::Escalation { cause: None },
                attempts: 0,
            }]
        );
        assert!(plan.edges.contains(&NewEdge {
            blocked: EdgeEnd::Kept,
            blocker: EdgeEnd::Job(JobRef::New(0)),
            reason: EdgeReason::Interaction,
        }));
        let escalation = drive.escalations().pop().unwrap();
        drive.state.closing = Some(Closing {
            ending: RunEnding::Stopped,
            heir: None,
            worktree_lost: false,
        });
        let Planned::Plan(plan) = drive.answer(&escalation, answer) else {
            panic!("the answer is refused");
        };
        assert_eq!(plan.reopened.len(), 1);
        assert_eq!(plan.reopened[0].job, prepare);
        assert_eq!(
            plan.reopened[0].attempts,
            mintswarm_domain::engine::Attempts::Reset
        );
        assert!(!drive.kept.contains(&prepare));
    }
}

// ── Criterion 12 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn fix_restarts_a_after_x_and_stops_after_y_across_a_read_back() {
    let program = program_of("fix.yaml", FIX);
    for choice in ["x", "y"] {
        let mut drive = Drive::start(&program, "p", Script::default().outcome("p/c", choice));
        let w = drive.run_until("p/c/fix/w");
        assert_eq!(
            drive.frame(&drive.frame_at("p/c/fix")).state.status,
            FrameStatus::Active
        );
        drive.round_trip();
        drive.end(&w);
        let root = &drive.state.frames[0].state;
        match choice {
            "x" => {
                assert_eq!(root.pass(), 2);
                let a = drive.job_at("p/a").expect("a is planned again");
                let live = drive.state.jobs.iter().find(|job| job.id == a).unwrap();
                let LiveWork::Call { place, .. } = &live.work else {
                    unreachable!();
                };
                assert_eq!(place.pass, 2);
            }
            _ => assert_eq!(
                drive.state.closing,
                Some(Closing {
                    ending: RunEnding::Stopped,
                    heir: None,
                    worktree_lost: false,
                })
            ),
        }
    }
}

// ── Criterion 13 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_sequence_hook_goes_on_from_before_and_after_across_a_read_back() {
    let program = program_of("hooks.yaml", HOOKS);
    let mut drive = Drive::start(&program, "p", Script::default());
    let a = drive.ready().unwrap();
    drive.end(&a);
    let v = drive.ready().unwrap();
    assert!(drive.job_at("p/w").is_none());
    drive.round_trip();
    drive.end(&v);
    let w = drive.job_at("p/w").expect("the call's own job");
    drive.end(&w);
    let v = drive.ready().unwrap();
    drive.round_trip();
    drive.end(&v);
    assert_eq!(
        drive.state.closing.map(|closing| closing.ending),
        Some(RunEnding::Exit(outcome("fine")))
    );
}

// ── Criterion 15 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn an_enclosing_handler_that_passes_up_ends_as_run_endings_2() {
    let program = program_of("passes-up.yaml", PASSES_UP);
    let script = Script::default().status("p/seq/w", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Ended);
    let plan = &drive.history.last().unwrap().plan;
    let escalation = plan
        .jobs
        .iter()
        .position(|job| {
            job.work
                == PlannedWork::Escalation {
                    cause: Some(Cause::Uncaught {
                        status: StatusKey::Failed,
                    }),
                }
        })
        .expect("the uncaught escalation");
    assert!(plan.edges.contains(&NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::New(escalation)),
        reason: EdgeReason::Interaction,
    }));
    assert_eq!(
        plan.closing,
        Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(Owner::Interaction(JobRef::New(escalation))),
            worktree_lost: false,
        })
    );
    assert!(
        plan.frame_states
            .iter()
            .all(|(_, state)| state.status != FrameStatus::Abandoned)
    );
}

#[test]
fn an_escalation_answered_while_the_call_runs_ends_as_run_endings_10() {
    let program = program_of("escalate-call-stop.yaml", ESCALATE_CALL_STOP);
    let mut drive = Drive::start(&program, "p", Script::default());
    let x = drive.run_until("p/c/x");
    let escalation = drive.escalations().pop().expect("the chain's escalation");
    let planned = drive.answer(&escalation, EscalationAnswer::Continue);
    assert_eq!(
        planned,
        Planned::Plan(Plan {
            finished: Some(Fate::Ended),
            ..Plan::default()
        })
    );
    drive.end(&x);
    let plan = &drive.history.last().unwrap().plan;
    assert_eq!(
        plan.jobs,
        vec![NewJob {
            work: PlannedWork::Escalation {
                cause: Some(Cause::HandedOver {
                    answered: escalation,
                }),
            },
            attempts: 0,
        }]
    );
    assert_eq!(
        plan.closing.as_ref().map(|closing| &closing.ending),
        Some(&RunEnding::Failed)
    );
}
