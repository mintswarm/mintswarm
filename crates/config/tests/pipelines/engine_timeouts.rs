//! The timeouts of `engine::step`, driven over small programs and the worked example through the
//! test applier and driver of [`super::engine_drive`]: the timeout a planned job carries, the due
//! rule, the firing of a step, the `deadline` deletion of every wait a timeout chain ends, and an
//! answer that ends a running chain.
//!
//! A drive holds the human call it fires the steps of, as for a person who does not answer, so
//! that only its timeout chain ends its wait.

use mintswarm_domain::engine::{
    Cause, CounterKey, DeletionReason, FrameRef, FrameStatus, JobResult, LiveWork, PayloadChange,
    Plan, PlaneTime, Planned, PlannedWork, ReportedFact, ResultEnd, StepError,
};
use mintswarm_domain::ids::{FrameId, JobId};
use mintswarm_domain::pipeline::action::ActionImpl;
use mintswarm_domain::pipeline::load::{CallPlace, CompiledProgram, PlaceChain};
use mintswarm_domain::pipeline::{Duration, StatusKey};

use super::engine_drive::{DRIVE_LIMIT, Drive, Halt, Script, Stepped, in_rewind, name};
use super::engine_step::{generated_visits, program_of};
use super::{DEFINITIONS, compile_worked_example};

/// The seeds of the generated drives over the worked example.
const SEEDS: u64 = 8;

// ── Programs ─────────────────────────────────────────────────────────────────────────────────

/// The human action `h`, with its `assign` hook and a second `before` hook `w`.
const HUMAN: &str = r#"
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }, w]
  w:
    impl: { kind: agent, agent: coder }
"#;

/// `h` with the timeouts of the pack's `approve_plan`: `escalate` after two days, then a
/// `post_comment` after five.
fn approve() -> String {
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
{HUMAN}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
      - call: h
        timeouts:
          - {{ after: 2d, then: [escalate] }}
          - {{ after: 5d, then: [{{ call: post_comment, with: {{ body: {{ template: "Still waiting" }} }} }}] }}
      - call: a
        as: last
"#
    )
}

/// After a first call, whose job the drive's entry plans, an agent call site with a `2h`
/// timeout, a command one with `30m`, and an agent one with none.
const ATTEMPTS: &str = r#"
actions:
  coded:
    impl: { kind: agent, agent: coder }
  gates:
    impl: { kind: command, argv: ["true"], exit_codes: { 0: pass } }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: coded
        as: start
      - call: coded
        timeout: 2h
      - call: gates
        timeout: 30m
      - call: coded
        as: bare
"#;

/// `h` at the root, after `a` and before `last`, with one timeout step of a day whose chain is
/// `chain`; `rounds` stands on `a`.
fn at_root(chain: &str, rounds: &str) -> String {
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  x:
    impl: {{ kind: agent, agent: coder }}
  hx:
    impl: {{ kind: agent, agent: coder }}
  xh:
    impl: {{ kind: agent, agent: coder }}
    before: [hx]
{HUMAN}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
        {rounds}
      - call: h
        timeouts: [{{ after: 1d, then: {chain} }}]
      - call: a
        as: last
"#
    )
}

/// `h` in the sequence `body`, after `first` and before `last`, with one timeout step of a day
/// whose chain is `chain`; `body`'s call site at the root handles `failed` with `handler`, or
/// nothing when it is empty.
fn in_body(chain: &str, handler: &str) -> String {
    let on_status = if handler.is_empty() {
        String::new()
    } else {
        format!("on_status: {{ failed: {handler} }}")
    };
    format!(
        r#"
actions:
  a:
    impl: {{ kind: agent, agent: coder }}
  c:
    impl: {{ kind: agent, agent: coder }}
  k:
    impl: {{ kind: agent, agent: coder }}
  s:
    impl: {{ kind: sequence, calls: [{{ call: c }}] }}
{HUMAN}
  body:
    impl:
      kind: sequence
      calls:
        - call: a
          as: first
          rounds: [{{ from: h, max: 3, exceeded: [stop] }}]
        - call: h
          timeouts: [{{ after: 1d, then: {chain} }}]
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
        {on_status}
"#
    )
}

// ── Helpers ──────────────────────────────────────────────────────────────────────────────────

/// A moment `days` and `hours` after plane time 0.
fn at(days: u64, hours: u64) -> PlaneTime {
    PlaneTime((days * 24 + hours) * 60 * 60)
}

fn duration(text: &str) -> Duration {
    Duration::parse(text).unwrap()
}

/// Ends ready jobs until the own job of the human call at `at` is ready, holds it, and gives it.
fn wait_at(drive: &mut Drive<'_>, at: &str) -> JobId {
    let job = drive.run_until(at);
    drive.held.insert(job.clone());
    job
}

/// Fires the step `step` of `job`, which must plan.
fn fire(drive: &mut Drive<'_>, job: &JobId, step: usize) -> Plan {
    match drive.fire(job, step) {
        Ok(Planned::Plan(plan)) => plan,
        other => panic!("firing {job:?} gives {other:?}"),
    }
}

/// The deletions of `job` in the drive's plans, each with the index of its step.
fn deletions(drive: &Drive<'_>, job: &JobId) -> Vec<(usize, DeletionReason)> {
    drive
        .history
        .iter()
        .enumerate()
        .flat_map(|(at, stepped)| {
            stepped
                .plan
                .deletions
                .iter()
                .filter(|deletion| deletion.job == *job)
                .map(move |deletion| (at, deletion.reason))
        })
        .collect()
}

/// The index of the step whose plan marks `job` timed out.
fn timed_out_in(drive: &Drive<'_>, job: &JobId) -> Option<usize> {
    drive.history.iter().position(|stepped| {
        stepped
            .plan
            .payloads
            .iter()
            .any(|update| update.job == *job && update.change == PayloadChange::TimedOut)
    })
}

/// Asserts that the drive's plans delete `job` once, as `deadline`.
fn deleted_as_deadline(drive: &Drive<'_>, job: &JobId, what: &str) -> usize {
    let found = deletions(drive, job);
    assert_eq!(found.len(), 1, "{what}: {found:?}");
    assert_eq!(found[0].1, DeletionReason::Deadline, "{what}");
    found[0].0
}

/// The call jobs `plan` inserts, with their frame and place.
fn planned_calls(plan: &Plan) -> Vec<(&FrameRef, &CallPlace)> {
    plan.jobs
        .iter()
        .filter_map(|job| match &job.work {
            PlannedWork::Call { frame, place, .. } => Some((frame, place)),
            _ => None,
        })
        .collect()
}

/// Whether `place` stands in a timeout chain.
fn in_timeout(place: &CallPlace) -> bool {
    place
        .steps
        .iter()
        .any(|step| matches!(step.chain, PlaceChain::Timeout(_)))
}

/// The live job of a timeout chain whose call calls `call`.
fn chain_job(drive: &Drive<'_>, call: &str) -> JobId {
    drive
        .state
        .jobs
        .iter()
        .find_map(|job| match &job.work {
            LiveWork::Call { frame, place, .. }
                if in_timeout(place) && drive.placed(frame, place).site.call == name(call) =>
            {
                Some(job.id.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no live chain job calls {call}"))
}

/// Whether the live job `job` is live.
fn is_live(drive: &Drive<'_>, job: &JobId) -> bool {
    drive.state.jobs.iter().any(|live| live.id == *job)
}

/// The live job of the item's `release`.
fn release(drive: &Drive<'_>) -> JobId {
    drive
        .state
        .jobs
        .iter()
        .find(|job| job.work == LiveWork::Release)
        .unwrap()
        .id
        .clone()
}

/// The frame a planned frame reference names once `stepped` is applied.
fn applied(stepped: &Stepped, frame: &FrameRef) -> FrameId {
    match frame {
        FrameRef::Stored(id) => id.clone(),
        FrameRef::New(index) => stepped.after.frames[stepped.before.frames.len() + index]
            .id
            .clone(),
    }
}

// ── Criterion 7 ──────────────────────────────────────────────────────────────────────────────

/// Checks that each call job the drive's plans insert carries its call site's timeouts: an agent
/// or a command its `timeout`, a human call its steps' durations, and any other none. Gives the
/// number of jobs with an attempt timeout and with timeout steps.
fn check_carried(drive: &Drive<'_>) -> (usize, usize) {
    let mut carried = (0, 0);
    for stepped in &drive.history {
        for job in &stepped.plan.jobs {
            let PlannedWork::Call {
                frame,
                place,
                assessment,
                timeouts,
                timeout,
                ..
            } = &job.work
            else {
                continue;
            };
            let placed = drive.placed(&applied(stepped, frame), place);
            let kind = placed
                .occurrence
                .action
                .as_ref()
                .map(|action| &action.impl_);
            let (steps, attempt) = match kind {
                _ if *assessment => (Vec::new(), None),
                Some(ActionImpl::Human { .. }) => (
                    placed.site.timeouts.iter().map(|step| step.after).collect(),
                    None,
                ),
                Some(ActionImpl::Agent { .. } | ActionImpl::Command { .. }) => {
                    (Vec::new(), placed.site.timeout)
                }
                _ => (Vec::new(), None),
            };
            assert_eq!((timeouts, timeout), (&steps, &attempt), "{}", placed.path);
            carried.0 += usize::from(timeout.is_some());
            carried.1 += usize::from(!timeouts.is_empty());
        }
    }
    carried
}

#[test]
fn planned_jobs_carry_their_call_sites_timeout() {
    let program = program_of("attempts.yaml", ATTEMPTS);
    let mut drive = Drive::start(&program, "p", Script::default());
    drive.run_to_wait(DRIVE_LIMIT);
    let carried: Vec<(&str, Option<Duration>)> = ["coded", "gates", "bare"]
        .into_iter()
        .map(|site| {
            let timeout = drive
                .history
                .iter()
                .flat_map(|stepped| &stepped.plan.jobs)
                .find_map(|job| match &job.work {
                    PlannedWork::Call { place, timeout, .. }
                        if place.site == name(site) && place.steps.is_empty() =>
                    {
                        Some(*timeout)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no job of {site} is planned"));
            (site, timeout)
        })
        .collect();
    assert_eq!(
        carried,
        vec![
            ("coded", Some(duration("2h"))),
            ("gates", Some(duration("30m"))),
            ("bare", None),
        ]
    );
    check_carried(&drive);
    // Over generated drives of the worked example, every planned job carries what its call site
    // sets.
    let program = compile_worked_example(DEFINITIONS);
    let mut totals = (0, 0);
    for pipeline in program.pipelines.keys() {
        for seed in 0..SEEDS {
            let script = Script {
                visits: generated_visits(&program, seed),
                ..Script::default()
            };
            let mut drive = Drive::start(&program, pipeline.as_str(), script);
            drive.past_closing = true;
            drive.run(DRIVE_LIMIT);
            let (attempts, steps) = check_carried(&drive);
            totals.0 += attempts;
            totals.1 += steps;
        }
    }
    assert!(totals.0 > 0, "no job carries an attempt timeout");
    assert!(totals.1 > 0, "no human call carries timeout steps");
}

// ── Criterion 4 and the due rule ─────────────────────────────────────────────────────────────

#[test]
fn no_step_is_due_while_before_hooks_run() {
    let program = program_of("approve.yaml", &approve());
    let mut drive = Drive::start(&program, "p", Script::default());
    let w = drive.run_until("p/h/w");
    let h = drive.job_at("p/h").unwrap();
    // `h` waits for its `before` hook, so no step is due, whenever it came unblocked.
    assert_eq!(drive.due(&h, at(30, 0)), None);
    assert_eq!(
        drive.fire(&h, 0),
        Err(StepError::NotDue {
            job: h.clone(),
            step: 0
        })
    );
    drive.end(&w);
    assert_eq!(drive.due(&h, at(30, 0)), Some(0));
}

#[test]
fn a_two_day_step_counts_from_the_unblock() {
    let program = program_of("approve.yaml", &approve());
    let mut drive = Drive::start(&program, "p", Script::default());
    let w = drive.run_until("p/h/w");
    let h = drive.job_at("p/h").unwrap();
    // The job is inserted at 0, and its `before` hooks take an hour.
    let inserted = PlaneTime(0);
    let unblocked = Some(at(0, 1));
    let due = |drive: &Drive<'_>, now| {
        mintswarm_domain::engine::due(&drive.state, &h, unblocked, now).unwrap()
    };
    assert_eq!(due(&drive, inserted.after(duration("2d"))), None);
    drive.end(&w);
    assert_eq!(
        mintswarm_domain::engine::due(&drive.state, &h, None, at(30, 0)).unwrap(),
        None,
        "nothing is due before the unblock is known"
    );
    assert_eq!(due(&drive, inserted.after(duration("2d"))), None);
    assert_eq!(due(&drive, at(2, 1)), Some(0));
}

// ── Criterion 1 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn an_escalate_step_plans_the_escalation_and_is_not_due_again() {
    let program = program_of("approve.yaml", &approve());
    let mut drive = Drive::start(&program, "p", Script::default());
    let h = wait_at(&mut drive, "p/h");
    assert_eq!(drive.due(&h, at(2, 0)), Some(0));
    let plan = fire(&mut drive, &h, 0);
    assert_eq!(plan.finished, None);
    assert!(
        plan.payloads
            .iter()
            .any(|update| update.job == h && update.change == PayloadChange::Fired(0)),
        "{plan:#?}"
    );
    assert!(plan.deletions.is_empty(), "{plan:#?}");
    let calls = planned_calls(&plan);
    assert_eq!(calls.len(), 1, "{plan:#?}");
    let (_, place) = calls[0];
    assert_eq!(place.steps.last().unwrap().chain, PlaceChain::Timeout(0));
    assert!(is_live(&drive, &h));
    // The chain's `escalate` runs and raises its escalation, and the call still waits.
    let escalate = chain_job(&drive, "escalate");
    assert_eq!(drive.due(&h, at(9, 0)), None, "the chain runs");
    drive.end(&escalate);
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Waiting);
    assert!(is_live(&drive, &h));
    let escalations = drive.escalations();
    assert_eq!(escalations.len(), 1);
    let blocks = &drive
        .state
        .jobs
        .iter()
        .find(|job| job.id == escalations[0])
        .unwrap()
        .blocks;
    assert!(blocks.contains(&release(&drive)), "{blocks:?}");
    // The step has fired: only the second one falls due, after five days.
    assert_eq!(drive.due(&h, at(3, 0)), None);
    assert_eq!(drive.due(&h, at(5, 0)), Some(1));
    assert_eq!(
        drive.fire(&h, 0),
        Err(StepError::NotDue {
            job: h.clone(),
            step: 0
        })
    );
}

#[test]
fn a_step_due_while_a_chain_runs_fires_after_it() {
    let program = program_of("approve.yaml", &approve());
    let mut drive = Drive::start(&program, "p", Script::default());
    let h = wait_at(&mut drive, "p/h");
    fire(&mut drive, &h, 0);
    // Six days have passed, so the second step's time has come, but the first's chain runs.
    assert_eq!(drive.due(&h, at(6, 0)), None);
    assert_eq!(
        drive.fire(&h, 1),
        Err(StepError::NotDue {
            job: h.clone(),
            step: 1
        })
    );
    let escalate = chain_job(&drive, "escalate");
    drive.end(&escalate);
    assert_eq!(drive.due(&h, at(6, 0)), Some(1));
    let plan = fire(&mut drive, &h, 1);
    let calls = planned_calls(&plan);
    assert_eq!(calls.len(), 1, "{plan:#?}");
    assert_eq!(
        calls[0].1.steps.last().unwrap().chain,
        PlaceChain::Timeout(1)
    );
    let comment = chain_job(&drive, "post_comment");
    drive.end(&comment);
    assert_eq!(drive.due(&h, at(30, 0)), None, "every step has fired");
    assert!(is_live(&drive, &h));
}

// ── Criterion 2 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn skip_ends_the_call_as_deadline_and_goes_on() {
    let program = program_of("skip.yaml", &at_root("[skip]", ""));
    let mut drive = Drive::start(&program, "p", Script::default());
    drive.past_closing = true;
    let h = wait_at(&mut drive, "p/h");
    let plan = fire(&mut drive, &h, 0);
    let what = "skip";
    deleted_as_deadline(&drive, &h, what);
    // The call's outputs stay absent: nothing is recorded at it.
    assert!(plan.revisions.is_empty(), "{plan:#?}");
    assert!(
        !plan
            .results
            .iter()
            .any(|result| result.place.site == name("h")),
        "{plan:#?}"
    );
    // It goes on after its call site, and its assignment is released.
    let calls: Vec<&CallPlace> = planned_calls(&plan)
        .into_iter()
        .map(|(_, place)| place)
        .filter(|place| !in_rewind(place))
        .collect();
    assert_eq!(calls.len(), 1, "{plan:#?}");
    assert_eq!(calls[0].site, name("last"));
    let releases = planned_calls(&plan)
        .into_iter()
        .filter(|(_, place)| in_rewind(place))
        .count();
    assert_eq!(releases, 1, "{plan:#?}");
    drive.run_to_wait(DRIVE_LIMIT);
    super::engine_rewinds::released_once(&drive, what);
}

// ── Criterion 3 ──────────────────────────────────────────────────────────────────────────────

/// `h`'s timeout restarts `a`, which allows one restart from `h` before its `exceeded` chain
/// `[x]` runs in its place.
fn restarting() -> String {
    at_root(
        "[{ restart: a }]",
        "rounds: [{ from: h, max: 1, exceeded: [x] }]",
    )
}

#[test]
fn a_timeout_restart_passes_the_guard() {
    let program = program_of("restart.yaml", &restarting());
    let counter = CounterKey {
        guarded: name("a"),
        from: name("h"),
    };
    let mut drive = Drive::start(&program, "p", Script::default());
    let root = drive.frame_at("p");
    // Ahead: the counter rises and the next pass starts at `a`.
    let first = wait_at(&mut drive, "p/h");
    let plan = fire(&mut drive, &first, 0);
    deleted_as_deadline(&drive, &first, "ahead");
    assert_eq!(drive.frame(&root).state.counters.get(&counter), 1);
    assert_eq!(drive.frame(&root).state.pass(), 2);
    assert!(
        planned_calls(&plan)
            .iter()
            .any(|(_, place)| place.site == name("a") && place.pass == 2),
        "{plan:#?}"
    );
    // Cancelled: past `max` the `exceeded` chain runs in place of `a`.
    let second = wait_at(&mut drive, "p/h");
    let plan = fire(&mut drive, &second, 0);
    deleted_as_deadline(&drive, &second, "cancelled");
    assert!(
        planned_calls(&plan).iter().any(|(_, place)| matches!(
            place.steps.last().map(|step| &step.chain),
            Some(PlaceChain::Exceeded { .. })
        )),
        "{plan:#?}"
    );
    assert!(drive.frame(&root).state.hold.is_some());
    // Refused: a committed merge after the target refuses the restart at `h`.
    let mut drive = Drive::start(&program, "p", Script::default());
    let third = wait_at(&mut drive, "p/h");
    let merged = drive
        .state
        .results
        .iter_mut()
        .find(|result| result.place.site == name("a"))
        .unwrap();
    merged.facts.push(ReportedFact::MergeCommitted);
    let plan = fire(&mut drive, &third, 0);
    deleted_as_deadline(&drive, &third, "refused");
    let refusal = plan
        .results
        .iter()
        .find(|result| result.place.site == name("h"))
        .unwrap_or_else(|| panic!("{plan:#?}"));
    assert_eq!(
        refusal.end,
        ResultEnd::Status {
            status: StatusKey::Failed,
            cause: Some(Cause::CrossesMerge { restart: name("a") }),
        }
    );
    assert_eq!(drive.frame(&root).state.counters.get(&counter), 0);
}

// ── Criterion 8 ──────────────────────────────────────────────────────────────────────────────

/// Fires the step of `h` in `body` of the program `in_body(chain, handler)`, with `script`, and
/// runs the drive past closing to its wait; gives the drive and `h`'s job.
fn ended_by_timeout<'p>(program: &'p CompiledProgram, script: Script) -> (Drive<'p>, JobId) {
    let mut drive = Drive::start(program, "p", script);
    drive.past_closing = true;
    let h = wait_at(&mut drive, "p/body/h");
    fire(&mut drive, &h, 0);
    drive.run_to_wait(DRIVE_LIMIT);
    (drive, h)
}

/// The path of the call `c` in `h`'s timeout chain.
const CHAIN_CALL: &str = "p/body/h/c";

#[test]
fn timeout_endings_are_deadline() {
    let failing = || Script::default().status(CHAIN_CALL, 1, StatusKey::Failed);
    let cases: Vec<(&str, String, Script)> = vec![
        (
            "a restart in the call's frame",
            in_body("[{ restart: first }]", "[{ restart: a }]"),
            Script::default(),
        ),
        (
            "a caught status whose restart abandons the call's frame",
            in_body("[c]", "[{ restart: a }]"),
            failing(),
        ),
        ("a stop", in_body("[stop]", ""), Script::default()),
        (
            "a caught status after the handler's call has run",
            in_body("[c]", "[k, { restart: a }]"),
            failing(),
        ),
        (
            "an exit",
            in_body("[{ exit: done }]", ""),
            Script::default(),
        ),
        (
            "a skip_to",
            in_body("[{ skip_to: last }]", ""),
            Script::default(),
        ),
        ("a rematch", in_body("[rematch]", ""), Script::default()),
        ("an uncaught status", in_body("[c]", ""), failing()),
        (
            "a stop in a frame the chain entered",
            in_body("[s]", "").replace(
                "calls: [{ call: c }]",
                "calls: [{ call: c, outcome: { done: [stop] } }]",
            ),
            Script::default(),
        ),
    ];
    for (what, text, script) in cases {
        let program = program_of("endings.yaml", &text);
        let (drive, h) = ended_by_timeout(&program, script);
        let deleted = deleted_as_deadline(&drive, &h, what);
        if what.contains("after the handler's call") {
            let marked = timed_out_in(&drive, &h).unwrap_or_else(|| panic!("{what}"));
            assert!(
                deleted > marked,
                "{what}: deleted at {deleted}, marked at {marked}"
            );
        }
    }
}

#[test]
fn other_deletions_stay_withdrawn() {
    // `h`'s `before` hook `w` fails, which deletes the call with its batch.
    let program = program_of("approve.yaml", &approve());
    let script = Script::default().status("p/h/w", 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let w = drive.run_until("p/h/w");
    let h = drive.job_at("p/h").unwrap();
    drive.end(&w);
    assert_eq!(
        deletions(&drive, &h),
        vec![(drive.history.len() - 1, DeletionReason::Withdrawn)]
    );
    // `y` fails while `hum` waits as its `before` hook, and `body`'s handler abandons the frame.
    let program = program_of("assigns.yaml", &super::engine_rewinds::assigns("hum"));
    let mut drive = Drive::start(&program, "p", Script::default());
    let assign = drive.run_until("p/body/y/hum/assign");
    drive.end(&assign);
    let hum = drive.job_at("p/body/y/hum").unwrap();
    let y = drive.job_at("p/body/y").unwrap();
    drive.end_with(&y, JobResult::Status(StatusKey::Failed));
    let body = drive.frame_at("p/body");
    assert_eq!(drive.frame(&body).state.status, FrameStatus::Abandoned);
    assert_eq!(
        deletions(&drive, &hum),
        vec![(drive.history.len() - 1, DeletionReason::Withdrawn)]
    );
}

// ── Criterion 5 and the answer ───────────────────────────────────────────────────────────────

#[test]
fn an_answer_ends_a_running_chain() {
    let program = program_of("answered.yaml", &at_root("[escalate, xh]", ""));
    let mut drive = Drive::start(&program, "p", Script::default());
    let h = wait_at(&mut drive, "p/h");
    fire(&mut drive, &h, 0);
    let escalate = chain_job(&drive, "escalate");
    drive.end(&escalate);
    let escalation = drive.escalations()[0].clone();
    // `xh` waits for its `before` hook `hx`, which a runner has leased.
    let hx = chain_job(&drive, "hx");
    let xh = chain_job(&drive, "xh");
    drive
        .state
        .jobs
        .iter_mut()
        .find(|job| job.id == hx)
        .unwrap()
        .leased = true;
    drive.held.remove(&h);
    drive.end(&h);
    let plan = &drive.history.last().unwrap().plan;
    assert_eq!(deletions(&drive, &xh).len(), 1);
    assert_eq!(deletions(&drive, &xh)[0].1, DeletionReason::Withdrawn);
    assert!(
        plan.payloads
            .iter()
            .any(|update| update.job == hx && update.change == PayloadChange::Late),
        "{plan:#?}"
    );
    assert!(deletions(&drive, &hx).is_empty());
    // The answer routes on: `last` is planned.
    assert!(
        planned_calls(plan)
            .iter()
            .any(|(_, place)| place.site == name("last")),
        "{plan:#?}"
    );
    // The leased hook ends late: its result is recorded late, and it plans no call.
    let plan = match drive.end(&hx) {
        Planned::Plan(plan) => plan,
        Planned::Closing => panic!("the late hook is refused"),
    };
    let late = plan
        .results
        .iter()
        .find(|result| in_timeout(&result.place))
        .unwrap_or_else(|| panic!("{plan:#?}"));
    assert!(late.late);
    assert!(
        planned_calls(&plan)
            .iter()
            .all(|(_, place)| in_rewind(place)),
        "{plan:#?}"
    );
    // The escalation the chain raised stays open, and blocks `release`.
    assert!(is_live(&drive, &escalation));
    let blocks = &drive
        .state
        .jobs
        .iter()
        .find(|job| job.id == escalation)
        .unwrap()
        .blocks;
    assert!(blocks.contains(&release(&drive)), "{blocks:?}");
}

#[test]
fn an_answer_after_a_status_left_the_chain_is_late() {
    let program = program_of("late.yaml", &in_body("[c]", "[k, { restart: a }]"));
    let script = Script::default().status(CHAIN_CALL, 1, StatusKey::Failed);
    let mut drive = Drive::start(&program, "p", script);
    let h = wait_at(&mut drive, "p/body/h");
    fire(&mut drive, &h, 0);
    let c = chain_job(&drive, "c");
    drive.end(&c);
    assert!(timed_out_in(&drive, &h).is_some());
    let k = drive.job_at("p/body/k").expect("the handler's call waits");
    // The person answers while the handler runs: the answer comes late.
    drive.held.remove(&h);
    let plan = match drive.end(&h) {
        Planned::Plan(plan) => plan,
        Planned::Closing => panic!("the answer is refused"),
    };
    let answered = plan
        .results
        .iter()
        .find(|result| result.place.site == name("h") && result.place.steps.is_empty())
        .unwrap_or_else(|| panic!("{plan:#?}"));
    assert!(answered.late);
    assert!(
        planned_calls(&plan)
            .iter()
            .all(|(_, place)| in_rewind(place)),
        "{plan:#?}"
    );
    // Its assignment is released, and the handler goes on: it restarts the run at `a`.
    drive.past_closing = true;
    drive.end(&k);
    let body = drive.frame_at("p/body");
    assert_eq!(drive.frame(&body).state.status, FrameStatus::Abandoned);
    assert!(deletions(&drive, &h).is_empty());
    drive.run_to_wait(DRIVE_LIMIT);
    super::engine_rewinds::released_once(&drive, "answered late");
}
