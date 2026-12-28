//! The event waits of `engine::step`, driven over small programs through the test applier and
//! driver of [`super::engine_drive`]: an `await_event` call planned as an external call on the
//! run's pull request, its ends by an event, its failures at planning, its timeout steps, the
//! `deadline` and `withdrawn` ends of its wait, and an event that ends a running timeout chain.
//!
//! A drive starts on the subject `mintswarm/mintswarm#7` of the `github` source unless a test
//! says otherwise. It holds the wait's own job, as for an event that does not come, and ends it
//! with the event as the job's outcome.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use mintswarm_domain::engine::{
    Cause, DeletionReason, EdgeEnd, EdgeReason, EscalationAnswer, EventWait, Finished, FrameRef,
    InvocationError, JobEnd, JobRef, JobResult, LiveJob, LiveWork, NewEdge, PayloadChange, Plan,
    PlaneTime, Planned, PlannedWork, ResultEnd, RunEnding, StepError, Subject, SubjectPr, due,
};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{FrameId, JobId};
use mintswarm_domain::pipeline::builtins::Executor;
use mintswarm_domain::pipeline::events::{Event, EventSource, GITHUB, SubjectKind};
use mintswarm_domain::pipeline::load::{CallPlace, CompiledProgram, PlaceChain, Sha256};
use mintswarm_domain::pipeline::{Duration, StatusKey};

use super::engine_drive::{DRIVE_LIMIT, Drive, Halt, Script, Stepped, in_rewind, name};
use super::engine_step::program_of;

// ── Programs ─────────────────────────────────────────────────────────────────────────────────

/// The actions the programs call: agents `a`, `c`, `h`, `k`, `w`, `x` and `hx`, `xh` with the
/// `before` hook `hx`, and `mitigate`, which reads an optional `refusal`.
const ACTIONS: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  c:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: agent, agent: coder }
  k:
    impl: { kind: agent, agent: coder }
  w:
    impl: { kind: agent, agent: coder }
  x:
    impl: { kind: agent, agent: coder }
  hx:
    impl: { kind: agent, agent: coder }
  xh:
    impl: { kind: agent, agent: coder }
    before: [hx]
  mitigate:
    impl: { kind: agent, agent: coder }
    inputs: { refusal: { kind: refusal, optional: true } }
"#;

/// The pipeline `p`: `first`, then `await_event` with the fields `site`, then `a` as `last`.
/// `site` holds the call site's lines, each indented by eight spaces.
fn waits_after(first: &str, site: &str) -> String {
    format!(
        r#"{ACTIONS}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
{first}
      - call: await_event
{site}
      - call: a
        as: last
"#
    )
}

/// As [`waits_after`], after a first call `a`.
fn waits(site: &str) -> String {
    waits_after("      - call: a", site)
}

/// As [`waits_after`], with `await_event` the first call of the pipeline.
fn waits_first(site: &str) -> String {
    format!(
        r#"{ACTIONS}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: await_event
{site}
      - call: a
        as: last
"#
    )
}

/// `await_event` on `[conflict, checks_passed]` after a first call `a`, with one timeout step of
/// a day whose chain is `chain`, and before `mitigate`, which reads its `refusal`.
fn timed(chain: &str) -> String {
    format!(
        r#"{ACTIONS}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: a
      - call: await_event
        params: {{ events: [conflict, checks_passed] }}
        timeouts: [{{ after: 1d, then: {chain} }}]
      - call: mitigate
        as: last
        with: {{ refusal: "await_event:refusal" }}
"#
    )
}

// ── Helpers ──────────────────────────────────────────────────────────────────────────────────

/// The path of the wait's call site in every program here.
const AT: &str = "p/await_event";

/// Pull request `number` of `mintswarm/mintswarm`.
fn pr(number: u64) -> SubjectPr {
    SubjectPr::new("mintswarm/mintswarm", NonZeroU64::new(number).unwrap())
}

/// The run's pull request `mintswarm/mintswarm#7` on the `github` source, resolving `pr_refs`.
fn subject_with(pr_refs: BTreeMap<Sha256, SubjectPr>) -> Subject {
    Subject {
        source: GITHUB,
        pr: pr(7),
        pr_refs,
    }
}

/// The run's pull request, with no `pr_ref` to resolve.
fn subject() -> Subject {
    subject_with(BTreeMap::new())
}

/// A source that gives `merged` alone.
const MERGED_ONLY: EventSource = EventSource {
    name: "merged_only",
    tracker: Host::Github,
    subject: SubjectKind::PullRequest,
    events: &[Event::Merged],
};

fn duration(text: &str) -> Duration {
    Duration::parse(text).unwrap()
}

/// A moment `days` and `hours` after plane time 0.
fn at(days: u64, hours: u64) -> PlaneTime {
    PlaneTime((days * 24 + hours) * 60 * 60)
}

/// Starts a drive of `text` on the run's pull request.
fn start<'p>(program: &'p CompiledProgram) -> Drive<'p> {
    Drive::start_on(program, "p", Script::default(), Some(subject()))
}

/// Ends ready jobs until the wait's own job is ready, holds it, and gives it.
fn hold(drive: &mut Drive<'_>) -> JobId {
    let job = drive.run_until(AT);
    drive.held.insert(job.clone());
    job
}

/// Ends the held wait `job` with `event`, with a `refusal` when the event carries one, and gives
/// the plan.
fn event(drive: &mut Drive<'_>, job: &JobId, event: &str) -> Plan {
    drive.held.remove(job);
    let carries = Event::parse(event).unwrap().carries_refusal();
    let outputs = if carries {
        vec![(name("refusal"), Sha256(format!("{event}/refusal")))]
    } else {
        Vec::new()
    };
    let result = JobResult::Outcome {
        outcome: super::outcome(event),
        outputs,
        facts: Vec::new(),
        made: Vec::new(),
    };
    match drive.end_with(job, result) {
        Planned::Plan(plan) => plan,
        Planned::Closing => panic!("the event at {job:?} is refused"),
    }
}

/// Fires the step `step` of `job`, which must plan.
fn fire(drive: &mut Drive<'_>, job: &JobId, step: usize) -> Plan {
    match drive.fire(job, step) {
        Ok(Planned::Plan(plan)) => plan,
        other => panic!("firing {job:?} gives {other:?}"),
    }
}

/// The last step the drive took.
fn last<'d>(drive: &'d Drive<'_>) -> &'d Stepped {
    drive.history.last().expect("a step")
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

/// The index in `plan` of the wait's own job, and the job's work; `None` when it plans none.
fn planned_wait(plan: &Plan) -> Option<(usize, &PlannedWork)> {
    plan.jobs.iter().enumerate().find_map(|(index, job)| {
        let PlannedWork::Call {
            place, assessment, ..
        } = &job.work
        else {
            return None;
        };
        (!*assessment && place.site == name("await_event") && place.steps.is_empty())
            .then_some((index, &job.work))
    })
}

/// The call paths of the calls `stepped` plans, outside rewind chains.
fn planned_paths(drive: &Drive<'_>, stepped: &Stepped) -> Vec<String> {
    stepped
        .plan
        .jobs
        .iter()
        .filter_map(|job| match &job.work {
            PlannedWork::Call { frame, place, .. } if !in_rewind(place) => {
                Some(drive.path(&applied(stepped, frame), place).to_string())
            }
            _ => None,
        })
        .collect()
}

/// The end of the result recorded at the wait's call site in `plan`.
fn wait_result(plan: &Plan) -> &ResultEnd {
    &plan
        .results
        .iter()
        .find(|result| result.place.site == name("await_event") && result.place.steps.is_empty())
        .unwrap_or_else(|| panic!("no result at the wait: {plan:#?}"))
        .end
}

/// The `failed` status with `cause`.
fn failed(cause: Cause) -> ResultEnd {
    ResultEnd::Status {
        status: StatusKey::Failed,
        cause: Some(cause),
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

/// Whether the job `job` is live.
fn is_live(drive: &Drive<'_>, job: &JobId) -> bool {
    drive.state.jobs.iter().any(|live| live.id == *job)
}

// ── Criterion 1 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn an_event_wait_is_planned_as_an_external_call() {
    let program = program_of(
        "planned.yaml",
        &waits(
            r#"        params: { events: [conflict, checks_passed] }
        before: [w]
        timeouts:
          - { after: 2d, then: [escalate] }
          - { after: 5d, then: [escalate] }"#,
        ),
    );
    let mut drive = start(&program);
    let w = drive.run_until("p/await_event/w");
    let plan = &last(&drive).plan;
    let (index, work) = planned_wait(plan).unwrap_or_else(|| panic!("{plan:#?}"));
    let PlannedWork::Call {
        executor,
        worktree,
        timeouts,
        timeout,
        wait,
        ..
    } = work
    else {
        unreachable!("the wait is a call");
    };
    assert_eq!(*executor, Executor::External);
    assert!(!worktree);
    assert_eq!(timeouts, &vec![duration("2d"), duration("5d")]);
    assert_eq!(*timeout, None);
    assert_eq!(
        wait,
        &Some(EventWait {
            source: "github",
            subject: pr(7),
            events: vec![Event::Conflict, Event::ChecksPassed],
        })
    );
    // Its `before` hook blocks it.
    let hook = plan
        .jobs
        .iter()
        .position(|job| {
            matches!(
                &job.work,
                PlannedWork::Call { place, .. }
                    if place.site == name("await_event")
                        && place.steps.last().map(|step| &step.chain)
                            == Some(&PlaceChain::SiteBefore)
            )
        })
        .unwrap_or_else(|| panic!("{plan:#?}"));
    assert!(
        plan.edges.contains(&NewEdge {
            blocked: EdgeEnd::Job(JobRef::New(index)),
            blocker: EdgeEnd::Job(JobRef::New(hook)),
            reason: EdgeReason::Pipeline,
        }),
        "{plan:#?}"
    );
    // The invocation is suspended: its job stays planned, and nothing is recorded at its place,
    // before or after its hook ends.
    let recorded =
        |drive: &Drive<'_>| {
            drive.state.results.iter().any(|result| {
                result.place.site == name("await_event") && result.place.steps.is_empty()
            })
        };
    let job = drive.job_at(AT).unwrap();
    assert!(!recorded(&drive));
    drive.end(&w);
    assert!(!recorded(&drive));
    assert!(is_live(&drive, &job));
    assert_eq!(drive.ready(), Some(job));
}

// ── Criterion 2 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn checks_passed_moves_to_the_next_site() {
    let program = program_of(
        "next.yaml",
        &waits("        params: { events: [conflict, checks_passed] }"),
    );
    let mut drive = start(&program);
    let wait = hold(&mut drive);
    let plan = event(&mut drive, &wait, "checks_passed");
    assert_eq!(
        *wait_result(&plan),
        ResultEnd::Outcome(super::outcome("checks_passed"))
    );
    assert_eq!(
        planned_paths(&drive, last(&drive)),
        vec!["p/last".to_owned()]
    );
}

#[test]
fn a_routed_conflict_runs_its_chain() {
    let program = program_of(
        "routed.yaml",
        &waits(
            r#"        params: { events: [conflict, checks_passed] }
        outcome: { conflict: [x] }"#,
        ),
    );
    let mut drive = start(&program);
    let wait = hold(&mut drive);
    let plan = event(&mut drive, &wait, "conflict");
    assert_eq!(
        *wait_result(&plan),
        ResultEnd::Outcome(super::outcome("conflict"))
    );
    let stepped = last(&drive);
    let chain: Vec<&CallPlace> = stepped
        .plan
        .jobs
        .iter()
        .filter_map(|job| match &job.work {
            PlannedWork::Call { place, .. } => Some(place),
            _ => None,
        })
        .collect();
    assert_eq!(chain.len(), 1, "{plan:#?}");
    assert_eq!(chain[0].site, name("await_event"));
    assert!(matches!(
        chain[0].steps.last().map(|step| &step.chain),
        Some(PlaceChain::SiteOutcome(_))
    ));
    assert_eq!(
        planned_paths(&drive, stepped),
        vec!["p/await_event/x".to_owned()]
    );
}

// ── Criterion 3 ──────────────────────────────────────────────────────────────────────────────

/// `await_event` on `[merged]` after `open_draft_pr`, with `pr` bound to the draft's `pr`.
fn bound_pr() -> String {
    waits_after(
        r#"      - call: open_draft_pr
        with: { body: { template: "A change" } }"#,
        r#"        params: { events: [merged] }
        with: { pr: "open_draft_pr:pr" }"#,
    )
}

/// The sha256 of the `pr` the drive's first visit of `open_draft_pr` produces.
fn draft_pr() -> Sha256 {
    Sha256("p/open_draft_pr@1/pr".to_owned())
}

/// Drives `program` on a subject whose `pr_refs` give `named` for the draft's `pr`, until the
/// draft has ended, and gives the drive.
fn drafted(program: &CompiledProgram, named: SubjectPr) -> Drive<'_> {
    let subject = subject_with(BTreeMap::from([(draft_pr(), named)]));
    let mut drive = Drive::start_on(program, "p", Script::default(), Some(subject));
    let draft = drive.ready().unwrap();
    drive.end(&draft);
    drive
}

/// The wait the last plan of `drive` plans.
fn wait_of(drive: &Drive<'_>) -> EventWait {
    let plan = &last(drive).plan;
    match planned_wait(plan) {
        Some((
            _,
            PlannedWork::Call {
                wait: Some(wait), ..
            },
        )) => wait.clone(),
        _ => panic!("no event wait is planned: {plan:#?}"),
    }
}

#[test]
fn an_unbound_or_own_pr_waits_on_the_runs_pr() {
    // `pr` unbound.
    let program = program_of(
        "unbound.yaml",
        &waits("        params: { events: [merged] }"),
    );
    let mut drive = start(&program);
    let a = drive.ready().unwrap();
    drive.end(&a);
    assert_eq!(wait_of(&drive).subject, pr(7));
    // `pr` bound to the run's own pull request, named in another case.
    let program = program_of("own.yaml", &bound_pr());
    let own = SubjectPr::new("Mintswarm/Mintswarm", NonZeroU64::new(7).unwrap());
    let drive = drafted(&program, own);
    let wait = wait_of(&drive);
    assert_eq!(wait.subject, pr(7));
    assert_eq!(wait.subject.repository(), "mintswarm/mintswarm");
    assert_eq!(wait.events, vec![Event::Merged]);
}

#[test]
fn another_pr_fails_with_foreign_pr() {
    let program = program_of("foreign.yaml", &bound_pr());
    let drive = drafted(&program, pr(8));
    let plan = &last(&drive).plan;
    assert_eq!(
        *wait_result(plan),
        failed(Cause::ForeignPr {
            repository: "mintswarm/mintswarm".to_owned(),
            number: NonZeroU64::new(8).unwrap(),
        })
    );
    assert!(planned_wait(plan).is_none(), "{plan:#?}");
}

#[test]
fn a_bound_pr_the_subject_does_not_resolve_is_refused() {
    let program = program_of("unresolved.yaml", &bound_pr());
    let mut drive = start(&program);
    let draft = drive.ready().unwrap();
    let end = JobEnd {
        job: draft.clone(),
        bindings: drive.bindings.get(&draft).cloned().unwrap_or_default(),
        result: JobResult::Outcome {
            outcome: super::outcome("done"),
            outputs: vec![(name("pr"), draft_pr())],
            facts: Vec::new(),
            made: Vec::new(),
        },
    };
    assert_eq!(
        drive.step(Finished::Job(end)),
        Err(StepError::Invocation(InvocationError::UnresolvedPr(Some(
            draft_pr()
        ))))
    );
}

// ── Criterion 4 ──────────────────────────────────────────────────────────────────────────────

/// `await_event` on `events`, whose `failed` its handler `h` catches.
fn routed(events: &str) -> String {
    waits(&format!(
        r#"        params: {{ events: {events} }}
        on_status: {{ failed: [h] }}"#
    ))
}

/// Ends the first call `a` of `drive`, and checks that the wait records `failed` with `cause`
/// and that its handler `h` is planned.
fn fails_and_routes(mut drive: Drive<'_>, cause: Cause) {
    let a = drive.ready().unwrap();
    drive.end(&a);
    let stepped = last(&drive);
    assert_eq!(*wait_result(&stepped.plan), failed(cause));
    assert!(planned_wait(&stepped.plan).is_none());
    assert_eq!(
        planned_paths(&drive, stepped),
        vec!["p/await_event/h".to_owned()]
    );
}

#[test]
fn no_subject_fails_and_routes() {
    let program = program_of("no-subject.yaml", &routed("[merged]"));
    let drive = Drive::start(&program, "p", Script::default());
    fails_and_routes(drive, Cause::NoSubject);
}

#[test]
fn unsupported_event_fails_and_routes() {
    let program = program_of("unsupported.yaml", &routed("[merged, conflict]"));
    let subject = Subject {
        source: MERGED_ONLY,
        ..subject()
    };
    let drive = Drive::start_on(&program, "p", Script::default(), Some(subject));
    fails_and_routes(
        drive,
        Cause::UnsupportedEvent {
            event: name("conflict"),
        },
    );
}

// ── Criterion 5 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn steps_fire_once_from_the_unblock() {
    let program = program_of(
        "steps.yaml",
        &waits(
            r#"        params: { events: [checks_passed] }
        before: [w]
        timeouts:
          - { after: 1d, then: [escalate] }
          - { after: 3d, then: [escalate] }"#,
        ),
    );
    let mut drive = start(&program);
    let w = drive.run_until("p/await_event/w");
    let wait = drive.job_at(AT).unwrap();
    // While its `before` hook runs, no step is due, whenever the wait came unblocked.
    assert_eq!(drive.due(&wait, at(30, 0)), None);
    drive.end(&w);
    drive.held.insert(wait.clone());
    let unblocked = Some(at(0, 1));
    let due_at = |drive: &Drive<'_>, now| due(&drive.state, &wait, unblocked, now).unwrap();
    assert_eq!(due(&drive.state, &wait, None, at(30, 0)).unwrap(), None);
    assert_eq!(due_at(&drive, at(1, 0)), None);
    assert_eq!(due_at(&drive, at(1, 1)), Some(0));
    // The step fires once.
    let plan = fire(&mut drive, &wait, 0);
    assert!(
        plan.payloads
            .iter()
            .any(|update| update.job == wait && update.change == PayloadChange::Fired(0)),
        "{plan:#?}"
    );
    assert!(plan.deletions.is_empty(), "{plan:#?}");
    let escalate = chain_job(&drive, "escalate");
    drive.end(&escalate);
    assert_eq!(
        drive.fire(&wait, 0),
        Err(StepError::NotDue {
            job: wait.clone(),
            step: 0
        })
    );
    assert_eq!(due_at(&drive, at(2, 0)), None);
    assert_eq!(due_at(&drive, at(3, 1)), Some(1));
}

#[test]
fn a_control_expression_ends_the_wait_as_deadline() {
    // A `skip`: the wait ends as `deadline`, and its `refusal` stays absent for `mitigate`.
    let program = program_of("skip.yaml", &timed("[skip]"));
    let mut drive = start(&program);
    let wait = hold(&mut drive);
    fire(&mut drive, &wait, 0);
    let deleted = deletions(&drive, &wait);
    assert_eq!(deleted.len(), 1, "{deleted:?}");
    assert_eq!(deleted[0].1, DeletionReason::Deadline);
    assert!(
        !drive
            .state
            .results
            .iter()
            .any(|result| result.place.site == name("await_event"))
    );
    let mitigate = drive.job_at("p/last").expect("`mitigate` is planned");
    let bound = &drive.bindings[&mitigate];
    assert!(!bound.inputs.contains_key(&name("refusal")), "{bound:?}");
    // A `stop` in an outcome chain of a call of the timeout chain.
    let program = program_of(
        "stop.yaml",
        &timed("[{ call: c, outcome: { done: [stop] } }]"),
    );
    let mut drive = start(&program);
    let wait = hold(&mut drive);
    fire(&mut drive, &wait, 0);
    assert!(deletions(&drive, &wait).is_empty());
    let c = chain_job(&drive, "c");
    drive.end(&c);
    let deleted = deletions(&drive, &wait);
    assert_eq!(deleted.len(), 1, "{deleted:?}");
    assert_eq!(deleted[0].1, DeletionReason::Deadline);
}

#[test]
fn a_chain_that_runs_out_leaves_the_wait() {
    let program = program_of("runs-out.yaml", &timed("[escalate]"));
    let mut drive = start(&program);
    let wait = hold(&mut drive);
    fire(&mut drive, &wait, 0);
    let escalate = chain_job(&drive, "escalate");
    drive.end(&escalate);
    assert_eq!(drive.run_to_wait(DRIVE_LIMIT), Halt::Waiting);
    assert!(is_live(&drive, &wait));
    assert!(deletions(&drive, &wait).is_empty());
}

// ── Criterion 6 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn an_event_ends_a_running_chain() {
    let program = program_of("ends-chain.yaml", &timed("[escalate, xh]"));
    let mut drive = start(&program);
    let wait = hold(&mut drive);
    fire(&mut drive, &wait, 0);
    let escalate = chain_job(&drive, "escalate");
    drive.end(&escalate);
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
    let plan = event(&mut drive, &wait, "checks_passed");
    assert_eq!(deletions(&drive, &xh).len(), 1);
    assert_eq!(deletions(&drive, &xh)[0].1, DeletionReason::Withdrawn);
    assert!(
        plan.payloads
            .iter()
            .any(|update| update.job == hx && update.change == PayloadChange::Late),
        "{plan:#?}"
    );
    assert!(deletions(&drive, &hx).is_empty());
    // The outcome is dispatched in the same plan: `last` is planned.
    assert_eq!(
        planned_paths(&drive, last(&drive)),
        vec!["p/last".to_owned()]
    );
}

// ── Criterion 7 ──────────────────────────────────────────────────────────────────────────────

#[test]
fn stop_withdraws_the_wait() {
    // The wait's `before` hook fails, and its routing stops the run.
    let program = program_of(
        "stop.yaml",
        &waits(
            r#"        params: { events: [checks_passed] }
        before: [{ call: w, on_status: { failed: [stop] } }]"#,
        ),
    );
    let script = Script::default().status("p/await_event/w", 1, StatusKey::Failed);
    let mut drive = Drive::start_on(&program, "p", script, Some(subject()));
    let w = drive.run_until("p/await_event/w");
    let wait = drive.job_at(AT).unwrap();
    drive.end(&w);
    let plan = &last(&drive).plan;
    assert_eq!(
        deletions(&drive, &wait),
        vec![(drive.history.len() - 1, DeletionReason::Withdrawn)]
    );
    let closing = plan.closing.as_ref().expect("the run stops");
    assert_eq!(closing.ending, RunEnding::Stopped);
    // The control case: the hook's `failed` routes to `h`, and the call site's own `failed` to
    // `k`. Once `h` has ended, the batch fails, which withdraws the wait without a `stop`.
    let program = program_of(
        "no-stop.yaml",
        &waits(
            r#"        params: { events: [checks_passed] }
        before: [{ call: w, on_status: { failed: [h] } }]
        on_status: { failed: [k] }"#,
        ),
    );
    let script = Script::default().status("p/await_event/w", 1, StatusKey::Failed);
    let mut drive = Drive::start_on(&program, "p", script, Some(subject()));
    let w = drive.run_until("p/await_event/w");
    let wait = drive.job_at(AT).unwrap();
    drive.end(&w);
    let h = drive.run_until("p/await_event/w/h");
    drive.end(&h);
    let stepped = last(&drive);
    assert_eq!(
        deletions(&drive, &wait),
        vec![(drive.history.len() - 1, DeletionReason::Withdrawn)]
    );
    assert_eq!(
        planned_paths(&drive, stepped),
        vec!["p/await_event/k".to_owned()]
    );
    assert_eq!(stepped.plan.closing, None);
}

#[test]
fn cancel_withdraws_the_wait() {
    let program = program_of(
        "cancel.yaml",
        &waits_first("        params: { events: [checks_passed] }"),
    );
    let mut drive = start(&program);
    let wait = drive.ready().unwrap();
    drive.held.insert(wait.clone());
    // The entry's `prepare`, which the wait waits for, spends its retries.
    let prepare = JobId("j-prepare".to_owned());
    drive.state.jobs.push(LiveJob {
        id: prepare.clone(),
        leased: false,
        work: LiveWork::Prepare,
        cause: None,
        blocks: vec![wait.clone()],
    });
    let spent = drive.step(Finished::Spent {
        job: prepare.clone(),
    });
    assert!(matches!(spent, Ok(Planned::Plan(_))), "{spent:?}");
    let escalation = drive.escalations()[0].clone();
    // A person cancels at its escalation.
    let plan = match drive.answer(&escalation, EscalationAnswer::Cancel) {
        Planned::Plan(plan) => plan,
        Planned::Closing => panic!("the cancel is refused"),
    };
    assert_eq!(
        deletions(&drive, &wait),
        vec![(drive.history.len() - 1, DeletionReason::Withdrawn)]
    );
    let closing = plan.closing.expect("the run stops");
    assert_eq!(closing.ending, RunEnding::Stopped);
}
