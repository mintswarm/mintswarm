//! The run entry: which pipeline an issue's triggers start, the run lineage after a rematch, the
//! item's `prepare` and `release` when nothing matches, and the first call that reads the
//! rematched run through `previous_run`.
//!
//! Each test compiles a small definition and builds the work item by hand. A revision is told by
//! its sha256, which the tests write as a label such as `v1`. Each entry runs twice, and gives
//! the same result both times.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::engine::{
    BoundInput, Cause, Closing, DeletionReason, EdgeEnd, EdgeReason, Entered, EnteredRun, Entry,
    EntryError, Fate, Frame, FrameRef, FrameState, IssueFacts, JobRef, LineageRun, LiveJob,
    LiveWork, NewEdge, NewJob, Owner, Plan, PlannedWork, PreviousRun, Resource, ResultEnd,
    Revision, RevisionKey, RunEnding, Validity, entry,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId, RunId};
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, DocumentSet, LoadContext, LoadInput, PlaceChain, PlaceStep, Sha256,
    compile,
};
use mintswarm_domain::pipeline::{CallPath, CrossRunRef, Name, StatusKey};
use serde_json::{Value, json};

// ── Definitions ──────────────────────────────────────────────────────────────────────────────

/// An agent action with `fields` beside its `impl`.
fn agent(fields: Value) -> Value {
    with_impl(json!({ "kind": "agent", "agent": "g" }), fields)
}

/// A sequence action running `calls`, with `fields` beside its `impl`.
fn sequence(calls: Value, fields: Value) -> Value {
    with_impl(json!({ "kind": "sequence", "calls": calls }), fields)
}

fn with_impl(impl_: Value, fields: Value) -> Value {
    let mut action = json!({ "impl": impl_ });
    for (key, value) in fields.as_object().unwrap() {
        action[key] = value.clone();
    }
    action
}

/// An optional input of any kind the tests use.
fn any() -> Value {
    json!({ "kind": ["plan", "notes"], "optional": true })
}

/// The program of the actions every test shares and `actions`, with `pipelines`. Of the shared
/// ones `w` writes a plan, and `r` reads an input `a` and writes a note.
fn program(actions: Value, pipelines: Value) -> CompiledProgram {
    let mut all = json!({
        "w": agent(json!({ "outputs": { "plan": "plan" }, "outcomes": ["done"] })),
        "r": agent(json!({
            "inputs": { "a": any() },
            "outputs": { "note": "notes" },
            "outcomes": ["done", "first"],
        })),
    });
    for (name, action) in actions.as_object().unwrap() {
        all[name] = action.clone();
    }
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": {
            "plan": { "frontmatter": { "builtin": "plan_data" } },
            "notes": {},
        },
        "actions": all,
        "pipelines": pipelines,
    });
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![("p.yaml".to_owned(), document)],
            listing: [("p.yaml".to_owned(), "0".repeat(64))].into(),
            contents: BTreeMap::new(),
        },
        packs: Vec::new(),
    };
    let context = LoadContext::default();
    compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

/// A pipeline that an issue of the type `of` carrying `labels` starts, running `calls`.
fn pipeline(of: &str, labels: &[&str], calls: Value) -> Value {
    json!({
        "trigger": { "issue": { "type": of, "labels": labels } },
        "state": "implementing",
        "calls": calls,
    })
}

/// The pipelines `p`, which a `Task` starts and runs `calls`, and `old`, which an `Old` starts,
/// writes a plan at `w` and can be rematched, so that `p` may read it as `previous_run`.
fn rematched_from(actions: Value, calls: Value) -> CompiledProgram {
    let old = json!([{ "call": "w" }, { "call": "r", "outcome": { "first": ["rematch"] } }]);
    program(
        actions,
        json!({ "p": pipeline("Task", &[], calls), "old": pipeline("Old", &[], old) }),
    )
}

/// The reference to the rematched run's `w:plan`.
fn previous_plan() -> Value {
    json!({ "provided": "previous_run", "ref": "w:plan" })
}

// ── Names and places ─────────────────────────────────────────────────────────────────────────

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

fn job_id(text: &str) -> JobId {
    JobId(text.to_owned())
}

fn run_id(text: &str) -> RunId {
    RunId(text.to_owned())
}

/// The call-list site `site` in the pass `pass`.
fn at(site: &str, pass: u32) -> CallPlace {
    CallPlace {
        pass,
        site: name(site),
        steps: Vec::new(),
    }
}

/// The call at `index` of `chain` below the call at `place`.
fn nth(place: &CallPlace, chain: PlaceChain, index: usize) -> CallPlace {
    let mut place = place.clone();
    place.steps.push(PlaceStep { chain, index });
    place
}

// ── The work item ────────────────────────────────────────────────────────────────────────────

/// The work item's live job `id`, doing `work` and blocking `blocks`.
fn live(id: &str, work: LiveWork, blocks: &[&str]) -> LiveJob {
    LiveJob {
        id: job_id(id),
        leased: false,
        work,
        cause: None,
        blocks: blocks.iter().map(|blocked| job_id(blocked)).collect(),
    }
}

/// The jobs of a pinned work item: the `pin`, which blocks the `prepare` that waits for it, and
/// both of them blocking the `release`.
fn pinned() -> Vec<LiveJob> {
    vec![
        live("pin", LiveWork::Other, &["prep", "rel"]),
        live("prep", LiveWork::Prepare, &["rel"]),
        live("rel", LiveWork::Release, &[]),
    ]
}

/// A run with its root frame, of the pipeline `pipeline`, to be rematched.
fn ended_run(run: &str, pipeline: &str) -> PreviousRun {
    PreviousRun {
        run: run_id(run),
        frames: vec![Frame {
            id: FrameId(format!("{run}-root")),
            path: CallPath::parse(pipeline).unwrap(),
            entered_by: None,
            state: FrameState::entered(),
        }],
        revisions: Vec::new(),
        results: Vec::new(),
    }
}

/// The run `run` of `old`, whose `w` wrote the plans `shas`, one per pass, the last valid.
fn old_run(run: &str, shas: &[&str]) -> PreviousRun {
    let mut previous = ended_run(run, "old");
    let root = previous.frames[0].id.clone();
    for (index, sha) in shas.iter().enumerate() {
        let pass = u32::try_from(index).unwrap() + 1;
        let validity = if index + 1 == shas.len() {
            Validity::Valid
        } else {
            Validity::Superseded
        };
        previous.revisions.push(Revision {
            key: RevisionKey {
                frame: root.clone(),
                place: at("w", pass),
                path: CallPath::parse("old/w").unwrap(),
                output: name("plan"),
            },
            kind: name("plan"),
            sha256: Sha256((*sha).to_owned()),
            validity,
        });
    }
    previous
}

/// What an entry reads, but the program.
#[derive(Clone)]
struct Case {
    issue: IssueFacts,
    lineage: Vec<LineageRun>,
    previous: Option<PreviousRun>,
    jobs: Vec<LiveJob>,
    resources: Vec<Resource>,
}

impl Case {
    /// A pinned item whose issue is of the type `type_` and carries `labels`.
    fn of(type_: &str, labels: &[&str]) -> Case {
        Case {
            issue: IssueFacts {
                type_: type_.to_owned(),
                labels: labels.iter().map(|label| (*label).to_owned()).collect(),
                trusted: true,
            },
            lineage: Vec::new(),
            previous: None,
            jobs: pinned(),
            resources: Vec::new(),
        }
    }

    /// The item after a rematch that ended `previous`, whose stored lineage is `lineage`.
    fn after(mut self, lineage: &[(&str, &str)], previous: PreviousRun) -> Case {
        self.lineage = lineage
            .iter()
            .map(|(run, pipeline)| LineageRun {
                run: run_id(run),
                pipeline: name(pipeline),
            })
            .collect();
        self.previous = Some(previous);
        self
    }

    /// Enters the item twice, and gives the result after checking that both agree.
    fn enter(&self, program: &CompiledProgram) -> Result<Entered, EntryError> {
        let pin = job_id("pin");
        let input = Entry {
            run: run_id("run-new"),
            issue: self.issue.clone(),
            lineage: &self.lineage,
            previous: self.previous.as_ref(),
            subject: None,
            pin: &pin,
            jobs: &self.jobs,
            resources: &self.resources,
        };
        let first = entry(program, &input);
        assert_eq!(
            first,
            entry(program, &input),
            "the same inputs give the same result"
        );
        first
    }

    fn run(&self, program: &CompiledProgram) -> EnteredRun {
        match self.enter(program).unwrap() {
            Entered::Run(run) => run,
            other => panic!("no run: {other:?}"),
        }
    }

    fn escalation(&self, program: &CompiledProgram) -> Plan {
        match self.enter(program).unwrap() {
            Entered::Escalation(plan) => plan,
            other => panic!("no escalation: {other:?}"),
        }
    }

    fn no_run(&self, program: &CompiledProgram) -> Plan {
        match self.enter(program).unwrap() {
            Entered::NoRun(plan) => plan,
            other => panic!("a run or an escalation: {other:?}"),
        }
    }
}

// ── Plans ────────────────────────────────────────────────────────────────────────────────────

fn edge(blocked: EdgeEnd, blocker: EdgeEnd, reason: EdgeReason) -> NewEdge {
    NewEdge {
        blocked,
        blocker,
        reason,
    }
}

fn new_job(index: usize) -> EdgeEnd {
    EdgeEnd::Job(JobRef::New(index))
}

/// The plan of an entry's escalation with `cause` that receives the resources `moved`.
fn escalated(cause: Cause, moved: &[&str]) -> Plan {
    Plan {
        finished: Some(Fate::Ended),
        jobs: vec![NewJob {
            work: PlannedWork::Escalation { cause: Some(cause) },
            attempts: 0,
        }],
        edges: vec![
            edge(EdgeEnd::Prepare, new_job(0), EdgeReason::Interaction),
            edge(EdgeEnd::Release, new_job(0), EdgeReason::Interaction),
        ],
        moved: moved
            .iter()
            .map(|id| {
                let to = Owner::Interaction(JobRef::New(0));
                (ResourceId((*id).to_owned()), to)
            })
            .collect(),
        ..Plan::default()
    }
}

/// The places of the call jobs the plan inserts, in order, each with its frame.
fn calls(plan: &Plan) -> Vec<(FrameRef, CallPlace)> {
    plan.jobs
        .iter()
        .filter_map(|job| match &job.work {
            PlannedWork::Call { frame, place, .. } => Some((frame.clone(), place.clone())),
            _ => None,
        })
        .collect()
}

/// What each call job the plan inserts binds to its input `a`: the run and the sha256.
fn reads_of_a(plan: &Plan) -> Vec<(RunId, String)> {
    plan.jobs
        .iter()
        .filter_map(|job| match &job.work {
            PlannedWork::Call { bindings, .. } => bindings.inputs.get(&name("a")),
            _ => None,
        })
        .map(|input| match input {
            BoundInput::Revision(bound) => (bound.revision.run.clone(), bound.sha256.0.clone()),
            other => panic!("not a revision: {other:?}"),
        })
        .collect()
}

/// The cause of an absent `w:plan` of the rematched run `run`.
fn absent(run: &str) -> Cause {
    Cause::ProvidedAbsent {
        provider: name("previous_run"),
        run: Some(run_id(run)),
        reference: CrossRunRef::parse("w:plan").unwrap(),
    }
}

fn failed(cause: Option<Cause>) -> ResultEnd {
    ResultEnd::Status {
        status: StatusKey::Failed,
        cause,
    }
}

// ── Criterion 1: selection ───────────────────────────────────────────────────────────────────

#[test]
fn the_containing_trigger_wins_in_either_order() {
    let calls = json!([{ "call": "w" }]);
    let case = Case::of("Task", &["x", "y"]);
    for (narrow, wide) in [("a", "b"), ("b", "a")] {
        let mut pipelines = json!({});
        pipelines[narrow] = pipeline("Task", &["x"], calls.clone());
        pipelines[wide] = pipeline("Task", &["x", "y"], calls.clone());
        let compiled = program(json!({}), pipelines);
        assert_eq!(
            case.run(&compiled).pipeline,
            name(wide),
            "{wide} has [x, y]"
        );
    }
}

// ── Criterion 2 and the runner note: no match ────────────────────────────────────────────────

#[test]
fn no_match_deletes_prepare_and_release() {
    let compiled = program(
        json!({}),
        json!({ "p": pipeline("Task", &[], json!([{ "call": "w" }])) }),
    );
    let plan = Case::of("Bug", &[]).no_run(&compiled);
    assert!(plan.frames.is_empty());
    assert!(plan.jobs.is_empty());
    let gone: Vec<(JobId, DeletionReason)> = plan
        .deletions
        .iter()
        .map(|deletion| (deletion.job.clone(), deletion.reason))
        .collect();
    assert_eq!(
        gone,
        [
            (job_id("prep"), DeletionReason::Withdrawn),
            (job_id("rel"), DeletionReason::Withdrawn),
        ]
    );
    assert_eq!(plan.finished, Some(Fate::Ended));
    let deletions = plan.deletions.clone();
    assert_eq!(
        plan,
        Plan {
            finished: Some(Fate::Ended),
            deletions,
            ..Plan::default()
        }
    );
}

#[test]
fn no_match_while_the_item_owns_something_escalates() {
    let compiled = program(
        json!({}),
        json!({ "p": pipeline("Task", &[], json!([{ "call": "w" }])) }),
    );
    let mut owns_a_pr = Case::of("Bug", &[]);
    owns_a_pr.resources.push(Resource {
        id: ResourceId("pr".to_owned()),
        effect: "open_draft_pr".to_owned(),
        resource: json!({ "number": 1 }),
        owner: Owner::WorkItem,
    });
    assert_eq!(
        owns_a_pr.escalation(&compiled),
        escalated(Cause::Unmatched, &["pr"])
    );
    let mut awaits_a_merge = Case::of("Bug", &[]);
    awaits_a_merge
        .jobs
        .push(live("await", LiveWork::AwaitMerged, &["rel"]));
    assert_eq!(
        awaits_a_merge.escalation(&compiled),
        escalated(Cause::Unmatched, &[])
    );
}

// ── Criterion 3: the first batch ─────────────────────────────────────────────────────────────

#[test]
fn the_run_starts_at_pass_one_behind_prepare() {
    let first = json!([{
        "call": "w",
        "before": [{ "call": "r", "as": "h1" }, { "call": "r", "as": "h2" }],
    }]);
    let compiled = program(json!({}), json!({ "p": pipeline("Task", &[], first) }));
    let run = Case::of("Task", &[]).run(&compiled);
    let plan = &run.plan;
    assert_eq!(plan.frames.len(), 1);
    assert_eq!(plan.frames[0].path, CallPath::parse("p").unwrap());
    assert_eq!(plan.frames[0].entered_by, None);
    assert_eq!(plan.frames[0].state, FrameState::entered());
    assert_eq!(plan.frames[0].state.pass(), 1);
    assert_eq!(plan.finished, Some(Fate::Ended));
    assert_eq!(run.lineage, Vec::<RunId>::new());
    let jobs = calls(plan);
    assert_eq!(jobs.len(), 3, "two hooks and the call's own work");
    for (index, (frame, place)) in jobs.iter().enumerate() {
        assert_eq!(*frame, FrameRef::New(0));
        assert_eq!(place.pass, 1);
        let release = edge(EdgeEnd::Release, new_job(index), EdgeReason::Pipeline);
        assert!(plan.edges.contains(&release), "{index} blocks release");
        let prepare = edge(new_job(index), EdgeEnd::Prepare, EdgeReason::Pipeline);
        assert_eq!(plan.edges.contains(&prepare), index == 0, "{index}");
        if index > 0 {
            let before = edge(new_job(index), new_job(index - 1), EdgeReason::Pipeline);
            assert!(
                plan.edges.contains(&before),
                "{index} waits for {}",
                index - 1
            );
        }
    }
    assert_eq!(jobs[2].1, at("w", 1));
}

// ── Criteria 4 and 5: the lineage ────────────────────────────────────────────────────────────

/// The pipelines `a`, `b` and `c`, which the issue types `A`, `B` and `C` start.
fn lineage_program() -> CompiledProgram {
    let calls = json!([{ "call": "w" }]);
    program(
        json!({}),
        json!({
            "a": pipeline("A", &[], calls.clone()),
            "b": pipeline("B", &[], calls.clone()),
            "c": pipeline("C", &[], calls),
        }),
    )
}

#[test]
fn a_rematch_outside_the_lineage_extends_it() {
    let compiled = lineage_program();
    let earlier = [("run-a", "a")];
    for (stored, extended) in [(&earlier[..], vec!["run-a", "run-b"]), (&[], vec!["run-b"])] {
        let case = Case::of("C", &[]).after(stored, ended_run("run-b", "b"));
        assert!(!case.lineage.iter().any(|ran| ran.run == run_id("run-b")));
        let run = case.run(&compiled);
        assert_eq!(run.pipeline, name("c"));
        let extended: Vec<RunId> = extended.iter().map(|run| run_id(run)).collect();
        assert_eq!(run.lineage, extended);
        assert_eq!(run.lineage.last(), Some(&run_id("run-b")));
    }
}

#[test]
fn a_match_in_the_lineage_escalates() {
    let compiled = lineage_program();
    for (type_, pipeline, run) in [("B", "b", "run-b"), ("A", "a", "run-a")] {
        let case = Case::of(type_, &[]).after(&[("run-a", "a")], ended_run("run-b", "b"));
        let plan = case.escalation(&compiled);
        let cause = Cause::Lineage {
            pipeline: name(pipeline),
            run: run_id(run),
        };
        assert_eq!(plan, escalated(cause, &[]), "{type_}");
        assert!(plan.frames.is_empty());
        assert!(calls(&plan).is_empty());
    }
}

// ── Criteria 6 and 7: the first call reads the rematched run ─────────────────────────────────

/// A sequence `s` whose input `a` its call `r` reads.
fn passing_on() -> Value {
    json!({ "s": sequence(
        json!([{ "call": "r", "with": { "a": "$in.a" } }]),
        json!({ "inputs": { "a": any() } }),
    ) })
}

#[test]
fn the_first_call_reads_the_rematched_run() {
    let reads = || vec![(run_id("run-old"), "v2".to_owned())];
    let case = Case::of("Task", &[]).after(&[], old_run("run-old", &["v1", "v2"]));

    let plain = json!([{ "call": "r", "with": { "a": previous_plan() } }]);
    let run = case.run(&rematched_from(json!({}), plain));
    assert_eq!(calls(&run.plan), [(FrameRef::New(0), at("r", 1))]);
    assert_eq!(reads_of_a(&run.plan), reads());

    let hooked = json!([{
        "call": "w",
        "before": [{ "call": "r", "as": "hook", "with": { "a": previous_plan() } }],
    }]);
    let run = case.run(&rematched_from(json!({}), hooked));
    let hook = nth(&at("w", 1), PlaceChain::SiteBefore, 0);
    assert_eq!(calls(&run.plan)[0], (FrameRef::New(0), hook));
    assert_eq!(reads_of_a(&run.plan), reads());

    let sequenced = json!([{ "call": "s", "with": { "a": previous_plan() } }]);
    let run = case.run(&rematched_from(passing_on(), sequenced));
    assert_eq!(
        run.plan.frames.len(),
        2,
        "the root frame and the sequence's"
    );
    assert_eq!(calls(&run.plan), [(FrameRef::New(1), at("r", 1))]);
    assert_eq!(reads_of_a(&run.plan), reads());
    let prepare = edge(new_job(0), EdgeEnd::Prepare, EdgeReason::Pipeline);
    assert!(run.plan.edges.contains(&prepare));
}

#[test]
fn an_absent_previous_output_fails_the_first_call() {
    let case = Case::of("Task", &[]).after(&[], old_run("run-old", &[]));
    let uncaught = Cause::Uncaught {
        status: StatusKey::Failed,
    };
    let escalation = PlannedWork::Escalation {
        cause: Some(uncaught),
    };

    // Uncaught: the run fails and closes in the plan that admits it.
    let plain = json!([{ "call": "r", "with": { "a": previous_plan() } }, { "call": "w" }]);
    let run = case.run(&rematched_from(json!({}), plain));
    let plan = &run.plan;
    assert!(calls(plan).is_empty());
    assert_eq!(plan.results.len(), 1);
    assert_eq!(plan.results[0].frame, FrameRef::New(0));
    assert_eq!(plan.results[0].place, at("r", 1));
    assert_eq!(plan.results[0].end, failed(Some(absent("run-old"))));
    let works: Vec<&PlannedWork> = plan.jobs.iter().map(|job| &job.work).collect();
    assert_eq!(works, [&escalation]);
    assert_eq!(
        plan.closing
            .as_ref()
            .map(|closing: &Closing<JobRef>| &closing.ending),
        Some(&RunEnding::Failed)
    );
    assert_eq!(plan.closed, Some(RunEnding::Failed));
    let gone: Vec<(&JobId, DeletionReason)> = plan
        .deletions
        .iter()
        .map(|deletion| (&deletion.job, deletion.reason))
        .collect();
    assert_eq!(gone, [(&job_id("prep"), DeletionReason::Withdrawn)]);
    assert_eq!(plan.finished, Some(Fate::Ended));

    // Caught: the handler skips to the next site, whose job waits for `prepare`.
    let caught = json!([
        { "call": "r", "with": { "a": previous_plan() }, "on_status": { "failed": ["skip"] } },
        { "call": "w" },
    ]);
    let run = case.run(&rematched_from(json!({}), caught));
    let plan = &run.plan;
    assert_eq!(plan.results[0].end, failed(Some(absent("run-old"))));
    assert_eq!(calls(plan), [(FrameRef::New(0), at("w", 1))]);
    let prepare = edge(new_job(0), EdgeEnd::Prepare, EdgeReason::Pipeline);
    assert!(plan.edges.contains(&prepare));
    assert_eq!(plan.closing, None);
    assert!(plan.deletions.is_empty());

    // Inside a first sequence: the status leaves the sequence's frame, is recorded at its place
    // in the root frame, and escalates the same way.
    let inner = json!({ "s": sequence(
        json!([{ "call": "r", "with": { "a": previous_plan() } }]),
        json!({}),
    ) });
    let run = case.run(&rematched_from(inner, json!([{ "call": "s" }])));
    let plan = &run.plan;
    assert!(calls(plan).is_empty());
    let ends: Vec<(&FrameRef, &CallPlace, &ResultEnd)> = plan
        .results
        .iter()
        .map(|result| (&result.frame, &result.place, &result.end))
        .collect();
    assert_eq!(
        ends,
        [
            (
                &FrameRef::New(1),
                &at("r", 1),
                &failed(Some(absent("run-old")))
            ),
            (&FrameRef::New(0), &at("s", 1), &failed(None)),
        ]
    );
    let works: Vec<&PlannedWork> = plan.jobs.iter().map(|job| &job.work).collect();
    assert_eq!(works, [&escalation]);
    assert_eq!(plan.closed, Some(RunEnding::Failed));
}

// ── Refusals ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn incoherent_inputs_are_refused() {
    let compiled = lineage_program();
    let base = || Case::of("C", &[]);

    let mut case = base();
    case.lineage.push(LineageRun {
        run: run_id("run-a"),
        pipeline: name("a"),
    });
    assert_eq!(
        case.enter(&compiled),
        Err(EntryError::LineageWithoutPrevious)
    );

    let mut rootless = ended_run("run-b", "b");
    rootless.frames.clear();
    let case = base().after(&[], rootless);
    assert_eq!(
        case.enter(&compiled),
        Err(EntryError::NoPreviousPipeline(run_id("run-b")))
    );

    let deep = ended_run("run-b", "b/s");
    let case = base().after(&[], deep);
    assert_eq!(
        case.enter(&compiled),
        Err(EntryError::NoPreviousPipeline(run_id("run-b")))
    );

    let case = base().after(&[("run-b", "b")], ended_run("run-b", "b"));
    assert_eq!(
        case.enter(&compiled),
        Err(EntryError::RunTwice(run_id("run-b")))
    );

    let case = base().after(&[("run-a", "a"), ("run-a", "a")], ended_run("run-b", "b"));
    assert_eq!(
        case.enter(&compiled),
        Err(EntryError::RunTwice(run_id("run-a")))
    );

    let mut listless = lineage_program();
    listless.frames.remove(&CallPath::parse("c").unwrap());
    assert_eq!(
        base().enter(&listless),
        Err(EntryError::NoRootFrame(name("c")))
    );

    let mut case = base();
    case.jobs.retain(|job| job.work != LiveWork::Prepare);
    assert_eq!(case.enter(&compiled), Err(EntryError::NoPrepare));

    let mut case = base();
    case.jobs.retain(|job| job.work != LiveWork::Release);
    assert_eq!(case.enter(&compiled), Err(EntryError::NoRelease));
}

// ── Purity ───────────────────────────────────────────────────────────────────────────────────

#[test]
fn entry_reads_no_clock_id_source_or_io() {
    let source = include_str!("../src/engine/entry.rs");
    let tokens = [
        "std::time",
        "SystemTime::",
        "Instant::",
        "std::fs",
        "std::io",
        "std::net",
        "std::env",
        "rand::",
        "uuid::",
        "tracing::",
    ];
    for line in source.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        for token in tokens {
            assert!(!line.contains(token), "{line}");
        }
    }
}
