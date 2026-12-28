//! How an invocation runs: its hook batches planned ahead, the assessment of a `check_verdict`
//! call, the edges into `prepare` and `release`, a failing batch, and a suspended job with its
//! answer.
//!
//! Each test compiles a small definition, so the loader has accepted it, and builds the run's
//! state by hand. A revision is told by its sha256, which the tests write as a label such as `v1`.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::engine::{
    Advanced, Attempts, Bound, BoundInput, Cause, DeletionReason, EdgeEnd, EdgeReason, EnteredBy,
    Fate, Frame, FrameRef, FrameState, InteractionKind, InvocationError, Invocations, JobEnd,
    JobRef, JobResult, LiveJob, LiveWork, NewEdge, NewJob, Owner, PayloadChange, PayloadUpdate,
    Plan, PlannedWork, RecordedResult, Reopening, Resource, ResultEnd, Revision, RevisionKey,
    RevisionRef, RunState, RunView, Validity, charged_attempts,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId, RunId};
use mintswarm_domain::pipeline::builtins::Executor;
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, DocumentSet, LoadContext, LoadInput, PlaceChain, PlaceStep,
    ProgramFrameKey, Sha256, compile,
};
use mintswarm_domain::pipeline::{CallPath, Name, Outcome, StatusKey};
use serde_json::{Value, json};

// ── Definitions ──────────────────────────────────────────────────────────────────────────────

/// An agent action with `fields` beside its `impl`.
fn agent(fields: Value) -> Value {
    with_impl(json!({ "kind": "agent", "agent": "g" }), fields)
}

/// A sequence action running `calls`.
fn sequence(calls: Value) -> Value {
    with_impl(json!({ "kind": "sequence", "calls": calls }), json!({}))
}

/// A human action with `fields` beside its `impl`.
fn human(fields: Value) -> Value {
    let who = json!({ "action": "approve" });
    with_impl(
        json!({ "kind": "human", "who": who, "prompt": "Well?" }),
        fields,
    )
}

fn with_impl(impl_: Value, fields: Value) -> Value {
    let mut action = json!({ "impl": impl_ });
    for (key, value) in fields.as_object().unwrap() {
        action[key] = value.clone();
    }
    action
}

/// A `post_comment` hook with a fixed body.
fn comment() -> Value {
    json!({ "call": "post_comment", "with": { "body": { "template": "Hello" } } })
}

/// The program of `actions` and the pipeline `p`, which runs `calls`. Every test shares `w`,
/// which writes a plan, `assess`, which reads one and gives a verdict, `seq`, a sequence of `w`,
/// and the human actions:
///
/// - `approve`, with the `before` hooks `post_comment` and `assign`, as the pack's `approve`;
/// - `approve_pr`, with the three `before` hooks of the pack's `approve_pr`;
/// - `assigned`, with the `before` hooks `assign` and then `post_comment`.
fn program(actions: Value, calls: Value) -> CompiledProgram {
    let mut all = json!({
        "w": agent(json!({ "outputs": { "plan": "plan" }, "outcomes": ["done"] })),
        "assess": agent(json!({
            "inputs": { "plan": "plan" },
            "outputs": { "verdict": "verdict" },
            "outcomes": ["done"],
        })),
        "seq": sequence(json!([{ "call": "w" }])),
        "approve": human(json!({
            "inputs": { "package": "plan" },
            "outcomes": ["approve", "reject"],
            "before": [
                { "call": "post_comment", "with": { "body": "$in.package" } },
                { "call": "assign", "params": { "reason": "review" } },
            ],
        })),
        "approve_pr": human(json!({
            "outcomes": ["approve"],
            "before": [
                "mark_pr_ready",
                "request_review",
                { "call": "assign", "params": { "reason": "pr" } },
            ],
        })),
        "assigned": human(json!({
            "outcomes": ["approve"],
            "before": [{ "call": "assign", "params": { "reason": "review" } }, comment()],
        })),
    });
    for (name, action) in actions.as_object().unwrap() {
        all[name] = action.clone();
    }
    let pipeline = json!({
        "trigger": { "issue": { "type": "Task" } },
        "state": "implementing",
        "calls": calls,
    });
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": { "plan": { "frontmatter": { "builtin": "plan_data" } } },
        "actions": all,
        "pipelines": { "p": pipeline },
    });
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![("p.yaml".to_owned(), document)],
            listing: [("p.yaml".to_owned(), "0".repeat(64))].into(),
            contents: BTreeMap::new(),
        },
        packs: Vec::new(),
    };
    let context = LoadContext::default().with_tracker_actions(["approve"]);
    compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

// ── Places ───────────────────────────────────────────────────────────────────────────────────

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

fn outcome(text: &str) -> Outcome {
    Outcome::parse(text).unwrap()
}

/// The call-list site `site` in pass 1.
fn at(site: &str) -> CallPlace {
    CallPlace {
        pass: 1,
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

fn site_after(text: &str) -> PlaceChain {
    PlaceChain::SiteAfter {
        outcome: outcome(text),
    }
}

fn action_after(text: &str) -> PlaceChain {
    PlaceChain::ActionAfter {
        outcome: outcome(text),
    }
}

fn frame(id: &str) -> FrameId {
    FrameId(id.to_owned())
}

fn root() -> FrameRef {
    FrameRef::Stored(frame("root"))
}

fn job(id: &str) -> JobId {
    JobId(id.to_owned())
}

fn new(index: usize) -> EdgeEnd {
    EdgeEnd::Job(JobRef::New(index))
}

fn live(id: &str) -> EdgeEnd {
    EdgeEnd::Job(JobRef::Live(job(id)))
}

fn edge(blocked: EdgeEnd, blocker: EdgeEnd) -> NewEdge {
    NewEdge {
        blocked,
        blocker,
        reason: EdgeReason::Pipeline,
    }
}

fn sha(label: &str) -> Sha256 {
    Sha256(label.to_owned())
}

// ── Runs ─────────────────────────────────────────────────────────────────────────────────────

/// A run of `program`: its state, built by hand, the plan of the step that reads it, and the job
/// whose end the step handles.
#[derive(Clone)]
struct Run<'p> {
    program: &'p CompiledProgram,
    state: RunState,
    plan: Plan,
    finished: Option<JobId>,
}

impl<'p> Run<'p> {
    /// A run of `p` with its root frame, `root`, and the item's `release`, `rel`.
    fn new(program: &'p CompiledProgram) -> Run<'p> {
        let root = Frame {
            id: frame("root"),
            path: CallPath::parse("p").unwrap(),
            entered_by: None,
            state: FrameState::entered(),
        };
        let mut run = Run {
            program,
            state: RunState {
                run: RunId("run".to_owned()),
                closing: None,
                frames: vec![root],
                revisions: Vec::new(),
                resources: Vec::new(),
                results: Vec::new(),
                jobs: Vec::new(),
                previous: None,
            },
            plan: Plan::default(),
            finished: None,
        };
        run.live("rel", LiveWork::Release, &[]);
        run
    }

    /// Applies `rule` to the rules over this run and to its plan.
    fn rules<R>(&mut self, rule: impl FnOnce(Invocations<'_>, &mut Plan) -> R) -> R {
        let invocations = Invocations {
            program: self.program,
            state: &self.state,
            opening: None,
            subject: None,
            finished: self.finished.as_ref(),
        };
        rule(invocations, &mut self.plan)
    }

    fn plan_call(&mut self, id: &str, place: &CallPlace) -> Result<Advanced, InvocationError> {
        let at = FrameRef::Stored(frame(id));
        self.rules(|rules, plan| rules.plan_call(plan, &at, place))
    }

    /// The job `id` has ended with `result`, having carried `bindings`.
    fn advance(
        &mut self,
        id: &str,
        bindings: Bound,
        result: JobResult,
    ) -> Result<Advanced, InvocationError> {
        self.finished = Some(job(id));
        let end = JobEnd {
            job: job(id),
            bindings,
            result,
        };
        self.rules(|rules, plan| rules.advance(plan, &end))
    }

    fn key(&self, id: &str) -> ProgramFrameKey {
        let found = self.state.frames.iter().find(|f| f.id == frame(id));
        match &found.unwrap().entered_by {
            None => self.program.root_frame(&name("p")).unwrap(),
            Some(by) => {
                let parent = self.key(&by.parent.0);
                let call = self.program.resolve_place(&parent, &by.place).unwrap();
                call.expands.unwrap()
            }
        }
    }

    /// The call path of the call at `place` in the frame `id`.
    fn path(&self, id: &str, place: &CallPlace) -> CallPath {
        let key = self.key(id);
        self.program.resolve_place(&key, place).unwrap().path
    }

    /// The name of the action the call at `place` in the frame `id` calls.
    fn called(&self, id: &str, place: &CallPlace) -> String {
        let key = self.key(id);
        let call = self.program.resolve_place(&key, place).unwrap();
        call.site.call.as_str().to_owned()
    }

    /// The call at `place` in the frame `parent` enters the frame `id`.
    fn enter(&mut self, id: &str, parent: &str, place: &CallPlace) -> &mut Self {
        let path = self.path(parent, place);
        self.state.frames.push(Frame {
            id: frame(id),
            path,
            entered_by: Some(EnteredBy {
                parent: frame(parent),
                place: place.clone(),
            }),
            state: FrameState::entered(),
        });
        self
    }

    fn live(&mut self, id: &str, work: LiveWork, blocks: &[&str]) -> &mut Self {
        self.state.jobs.push(LiveJob {
            id: job(id),
            leased: false,
            work,
            cause: None,
            blocks: blocks.iter().map(|blocked| job(blocked)).collect(),
        });
        self
    }

    /// The call job `id` of the call at `place` in the root frame.
    fn call(&mut self, id: &str, place: &CallPlace, blocks: &[&str]) -> &mut Self {
        self.call_job(id, place, false, blocks)
    }

    fn call_job(
        &mut self,
        id: &str,
        place: &CallPlace,
        assessment: bool,
        blocks: &[&str],
    ) -> &mut Self {
        let work = LiveWork::Call {
            frame: frame("root"),
            place: place.clone(),
            late: false,
            assessment,
            timeouts: Vec::new(),
            timed_out: false,
        };
        self.live(id, work, blocks)
    }

    fn interaction(&mut self, id: &str, blocks: &[&str]) -> &mut Self {
        let work = LiveWork::Interaction(Some(InteractionKind::Answer));
        self.live(id, work, blocks)
    }

    /// The call at `place` in the frame `id` made `plan`, with the sha256 `sha`.
    fn made(&mut self, id: &str, place: &CallPlace, sha: &str) -> &mut Self {
        let path = self.path(id, place);
        self.state.revisions.push(Revision {
            key: RevisionKey {
                frame: frame(id),
                place: place.clone(),
                path,
                output: name("plan"),
            },
            kind: name("plan"),
            sha256: Sha256(sha.to_owned()),
            validity: Validity::Valid,
        });
        self
    }

    /// The revision with the sha256 `sha`, of the state or of the plan.
    fn reference(&self, sha: &str) -> RevisionRef {
        let planned = self.plan.revisions.iter().map(|p| &p.revision);
        let mut all = self.state.revisions.iter().chain(planned);
        let key = all.find(|r| r.sha256.0 == sha).unwrap().key.clone();
        RevisionRef {
            run: self.state.run.clone(),
            key,
        }
    }

    /// Records how the call at `place` in the frame `id` ended, having read `read`.
    fn ended(&mut self, id: &str, place: &CallPlace, end: ResultEnd, read: &[&str]) -> &mut Self {
        let read = read.iter().map(|sha| self.reference(sha)).collect();
        self.state.results.push(RecordedResult {
            frame: frame(id),
            place: place.clone(),
            path: CallPath(vec![place.site.clone()]),
            end,
            read,
            produced: Vec::new(),
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        });
        self
    }

    /// The planned call jobs: their places, bindings, executors, worktree needs and
    /// assessment marks, with their starting attempts.
    fn planned(&self) -> Vec<(CallPlace, Bound, Executor, bool, bool, u32)> {
        self.plan
            .jobs
            .iter()
            .map(|job| match &job.work {
                PlannedWork::Call {
                    place,
                    bindings,
                    executor,
                    worktree,
                    assessment,
                    ..
                } => (
                    place.clone(),
                    bindings.clone(),
                    *executor,
                    *worktree,
                    *assessment,
                    job.attempts,
                ),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn places(&self) -> Vec<CallPlace> {
        self.planned().into_iter().map(|job| job.0).collect()
    }

    /// The deletions of the plan, by job.
    fn deletions(&self) -> BTreeMap<String, DeletionReason> {
        let deletions = self.plan.deletions.iter();
        deletions.map(|d| (d.job.0.clone(), d.reason)).collect()
    }

    /// The planned results: each place with how it ended.
    fn results(&self) -> Vec<(CallPlace, ResultEnd)> {
        let results = self.plan.results.iter();
        results.map(|r| (r.place.clone(), r.end.clone())).collect()
    }

    /// The owner of the stored resource `id`, the plan's when the plan moves it.
    fn owner(&self, id: &str) -> Owner<FrameId, JobRef> {
        let id = ResourceId(id.to_owned());
        if let Some((_, owner)) = self.plan.moved.iter().rfind(|(of, _)| *of == id) {
            return owner.clone();
        }
        let resource = self.state.resources.iter().find(|r| r.id == id).unwrap();
        match &resource.owner {
            Owner::Frame(frame) => Owner::Frame(frame.clone()),
            Owner::Interaction(job) => Owner::Interaction(JobRef::Live(job.clone())),
            Owner::WorkItem => Owner::WorkItem,
        }
    }

    /// The step's view of the run.
    fn charged(&self, id: &str, place: &CallPlace) -> u32 {
        let view = RunView {
            program: self.program,
            state: &self.state,
            plan: &self.plan,
            opening: None,
        };
        charged_attempts(&view, &FrameRef::Stored(frame(id)), place)
    }
}

fn withdrawn(jobs: &[&str]) -> BTreeMap<String, DeletionReason> {
    let jobs = jobs.iter();
    jobs.map(|job| ((*job).to_owned(), DeletionReason::Withdrawn))
        .collect()
}

fn failed() -> ResultEnd {
    ResultEnd::Status {
        status: StatusKey::Failed,
        cause: None,
    }
}

fn done(outputs: Vec<(Name, Sha256)>) -> JobResult {
    JobResult::Outcome {
        outcome: outcome("done"),
        outputs,
        facts: Vec::new(),
        made: Vec::new(),
    }
}

// ── The before batch ─────────────────────────────────────────────────────────────────────────

/// `w`, then `approve` reading its plan.
fn approval() -> CompiledProgram {
    program(
        json!({}),
        json!([{ "call": "w" }, { "call": "approve", "with": { "package": "w:plan" } }]),
    )
}

#[test]
fn two_before_hooks_plan_three_jobs_in_hook_order() {
    let program = approval();
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1");
    assert_eq!(
        run.plan_call("root", &at("approve")).unwrap(),
        Advanced::Goes
    );
    let hooks = [
        nth(&at("approve"), PlaceChain::ActionBefore, 0),
        nth(&at("approve"), PlaceChain::ActionBefore, 1),
    ];
    assert_eq!(
        run.places(),
        [hooks[0].clone(), hooks[1].clone(), at("approve")]
    );
    let called: Vec<String> = run.places().iter().map(|p| run.called("root", p)).collect();
    assert_eq!(called, ["post_comment", "assign", "approve"]);
    let executors: Vec<(Executor, bool)> = run
        .planned()
        .into_iter()
        .map(|job| (job.2, job.3))
        .collect();
    assert_eq!(
        executors,
        [
            (Executor::Plane, false),
            (Executor::Plane, false),
            (Executor::Interactive, false),
        ]
    );
    // `post_comment` reads what `approve` is bound to.
    let body = &run.planned()[0].1.inputs[&name("body")];
    let BoundInput::Revision(body) = body else {
        panic!("{body:?}");
    };
    assert_eq!(body.revision, run.reference("v1"));
    assert_eq!(
        run.plan.edges,
        [
            edge(EdgeEnd::Release, new(0)),
            edge(EdgeEnd::Release, new(1)),
            edge(new(1), new(0)),
            edge(EdgeEnd::Release, new(2)),
            edge(new(2), new(1)),
        ]
    );
    assert!(run.plan.results.is_empty());
}

#[test]
fn only_the_first_jobs_of_an_entry_wait_for_prepare() {
    let program = approval();
    let waits_for_prepare = |run: &Run<'_>| -> Vec<EdgeEnd> {
        let edges = run.plan.edges.iter();
        let edges = edges.filter(|edge| edge.blocker == EdgeEnd::Prepare);
        edges.map(|edge| edge.blocked.clone()).collect()
    };

    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1")
        .live("prep", LiveWork::Prepare, &["rel"]);
    run.plan_call("root", &at("approve")).unwrap();
    assert_eq!(run.plan.jobs.len(), 3);
    assert_eq!(waits_for_prepare(&run), [new(0)]);

    // A later call, once `prepare` has ended.
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1");
    run.plan_call("root", &at("approve")).unwrap();
    assert!(waits_for_prepare(&run).is_empty());

    // A `prepare` planned earlier in the same plan, as a failover plans one.
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1");
    run.plan.jobs.push(NewJob {
        work: PlannedWork::Prepare { head: None },
        attempts: 0,
    });
    run.plan_call("root", &at("approve")).unwrap();
    assert!(waits_for_prepare(&run).is_empty());
    assert!(run.plan.edges.contains(&NewEdge {
        blocked: new(1),
        blocker: EdgeEnd::Job(JobRef::New(0)),
        reason: EdgeReason::Pipeline,
    }));
}

#[test]
fn charged_attempts_start_a_call_and_not_another() {
    let program = program(
        json!({ "body": sequence(json!([{ "call": "w" }])) }),
        json!([{ "call": "body" }]),
    );
    let mut run = Run::new(&program);
    run.enter("f1", "root", &at("body"))
        .enter(
            "f2",
            "root",
            &CallPlace {
                pass: 2,
                ..at("body")
            },
        )
        .ended("f1", &at("w"), ResultEnd::LostAttempt, &[])
        .ended("f1", &at("w"), ResultEnd::LostAttempt, &[]);
    run.plan_call("f1", &at("w")).unwrap();
    run.plan_call("f2", &at("w")).unwrap();
    let attempts: Vec<u32> = run.planned().into_iter().map(|job| job.5).collect();
    assert_eq!(attempts, [2, 0]);
    // Both are calls of `w` at the same call path.
    assert_eq!(run.path("f1", &at("w")), run.path("f2", &at("w")));
}

#[test]
fn every_planned_job_resolves_to_its_call() {
    let program = program(
        json!({}),
        json!([{
            "call": "w",
            "before": [comment(), comment()],
            "after": [{ "call": "publish", "with": { "artefact": "w:plan" } }],
        }]),
    );
    let mut run = Run::new(&program);
    run.plan_call("root", &at("w")).unwrap();
    let places = run.places();
    let first = nth(&at("w"), PlaceChain::SiteBefore, 0);
    let second = nth(&at("w"), PlaceChain::SiteBefore, 1);
    assert_eq!(places, [first.clone(), second.clone(), at("w")]);
    assert_ne!(first, second);
    for place in &places[..2] {
        assert_eq!(run.called("root", place), "post_comment");
    }
    assert_eq!(run.called("root", &places[2]), "w");

    // Its own job ends: the `after` hook's place holds the outcome to dispatch.
    let mut run = Run::new(&program);
    run.call("jw", &at("w"), &["rel"]);
    run.advance(
        "jw",
        Bound::default(),
        done(vec![(name("plan"), sha("v1"))]),
    )
    .unwrap();
    let after = nth(&at("w"), site_after("done"), 0);
    assert_eq!(run.places(), std::slice::from_ref(&after));
    assert_eq!(run.called("root", &after), "publish");
}

#[test]
fn a_batch_stops_at_a_sequence_hook() {
    let program = program(
        json!({}),
        json!([
            { "call": "w", "before": [comment(), { "call": "seq" }] },
            { "call": "w", "as": "w2", "before": [{ "call": "seq" }] },
        ]),
    );
    let mut run = Run::new(&program);
    assert_eq!(run.plan_call("root", &at("w")).unwrap(), Advanced::Goes);
    assert_eq!(run.places(), [nth(&at("w"), PlaceChain::SiteBefore, 0)]);

    let mut run = Run::new(&program);
    let hook = nth(&at("w2"), PlaceChain::SiteBefore, 0);
    assert_eq!(
        run.plan_call("root", &at("w2")).unwrap(),
        Advanced::Enter {
            frame: root(),
            place: hook
        }
    );
    assert!(run.plan.jobs.is_empty());
}

#[test]
fn a_sequence_hook_batch_goes_on_when_its_frame_leaves() {
    let program = program(
        json!({}),
        json!([{ "call": "w", "before": [{ "call": "seq" }] }]),
    );
    let hook = nth(&at("w"), PlaceChain::SiteBefore, 0);
    let mut run = Run::new(&program);
    run.enter("s", "root", &hook);
    let advanced = run
        .rules(|rules, plan| rules.ended_with(plan, &root(), &hook, &outcome("done")))
        .unwrap();
    assert_eq!(advanced, Advanced::Goes);
    assert_eq!(run.places(), [at("w")]);
    assert_eq!(run.planned()[0].2, Executor::Runner);
    assert!(run.planned()[0].3);
}

#[test]
fn an_unexpanded_assessment_fails_the_call() {
    let program = program(
        json!({
            "hooked": agent(json!({
                "outputs": { "verdict": "verdict" },
                "before": [comment()],
            })),
        }),
        json!([{
            "call": "check_verdict",
            "before": [comment()],
            "params": { "assessment": "hooked", "mode": "judged" },
        }]),
    );
    let mut run = Run::new(&program);
    let advanced = run.plan_call("root", &at("check_verdict")).unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: at("check_verdict"),
            status: StatusKey::Failed,
        }
    );
    assert!(run.plan.jobs.is_empty());
    let cause = Cause::UnexpandedAssessment {
        action: name("hooked"),
    };
    assert_eq!(
        run.results(),
        [(
            at("check_verdict"),
            ResultEnd::Status {
                status: StatusKey::Failed,
                cause: Some(cause),
            }
        )]
    );
}

#[test]
fn a_refused_plan_call_leaves_the_plan_as_it_was() {
    let program = approval();
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1");
    run.plan_call("root", &at("w")).unwrap();
    let before = run.plan.clone();
    assert!(run.plan_call("root", &at("nowhere")).is_err());
    assert!(run.plan_call("nowhere", &at("w")).is_err());
    // `approve` reads `w:plan`, and the program has no other revision of it to read.
    run.state.revisions.clear();
    assert!(matches!(
        run.plan_call("root", &at("approve")),
        Err(InvocationError::Bind(_))
    ));
    assert_eq!(run.plan, before);
}

// ── Advancing ────────────────────────────────────────────────────────────────────────────────

#[test]
fn after_hooks_bind_the_new_outputs_and_dispatch_after_the_last() {
    let program = program(
        json!({}),
        json!([{
            "call": "w",
            "after": [{ "call": "publish", "with": { "artefact": "w:plan" } }],
        }]),
    );
    let mut run = Run::new(&program);
    run.plan_call("root", &at("w")).unwrap();
    assert_eq!(run.places(), [at("w")]);

    let mut run = Run::new(&program);
    run.call("jw", &at("w"), &["rel"]);
    let advanced = run
        .advance(
            "jw",
            Bound::default(),
            done(vec![(name("plan"), sha("v1"))]),
        )
        .unwrap();
    assert_eq!(advanced, Advanced::Goes);
    assert_eq!(run.plan.finished, Some(Fate::Ended));
    assert_eq!(run.plan.revisions.len(), 1);
    assert_eq!(
        run.results(),
        [(at("w"), ResultEnd::Outcome(outcome("done")))]
    );
    let hook = nth(&at("w"), site_after("done"), 0);
    assert_eq!(run.places(), std::slice::from_ref(&hook));
    let artefact = &run.planned()[0].1.inputs[&name("artefact")];
    let BoundInput::Revision(artefact) = artefact else {
        panic!("{artefact:?}");
    };
    assert_eq!(artefact.revision, run.reference("v1"));

    // The hook ends: only now is `done` dispatched, at the call.
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1")
        .ended("root", &at("w"), ResultEnd::Outcome(outcome("done")), &[])
        .call("jp", &hook, &["rel"]);
    let advanced = run
        .advance("jp", Bound::default(), done(Vec::new()))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Outcome {
            frame: root(),
            place: at("w"),
            outcome: outcome("done"),
        }
    );
    assert!(run.plan.jobs.is_empty());
}

/// `w`, whose `before` hooks are `aw`, an agent with an `after` hook of its own, and then
/// `post_comment`.
fn nested_hooks(aw: Value) -> CompiledProgram {
    program(
        json!({ "aw": aw }),
        json!([{ "call": "w", "before": [{ "call": "aw" }, comment()] }]),
    )
}

#[test]
fn a_nested_hooks_after_batch_runs_before_the_next_hook() {
    let program = nested_hooks(agent(json!({ "outcomes": ["done"], "after": [comment()] })));
    let first = nth(&at("w"), PlaceChain::SiteBefore, 0);
    let second = nth(&at("w"), PlaceChain::SiteBefore, 1);
    let mut run = Run::new(&program);
    run.call("a", &first, &["p", "rel"])
        .call("p", &second, &["own", "rel"])
        .call("own", &at("w"), &["rel"]);
    let advanced = run
        .advance("a", Bound::default(), done(Vec::new()))
        .unwrap();
    assert_eq!(advanced, Advanced::Goes);
    assert_eq!(run.places(), [nth(&first, action_after("done"), 0)]);
    assert_eq!(
        run.plan.edges,
        [edge(EdgeEnd::Release, new(0)), edge(live("p"), new(0))]
    );
}

#[test]
fn a_hook_with_its_own_routing_is_handed_to_the_step() {
    let program = program(
        json!({ "aw": agent(json!({ "outcomes": ["done"] })) }),
        json!([{
            "call": "w",
            "before": [{ "call": "aw", "outcome": { "done": [comment()] } }, comment()],
        }]),
    );
    let first = nth(&at("w"), PlaceChain::SiteBefore, 0);
    let mut run = Run::new(&program);
    run.call("a", &first, &["p", "rel"])
        .call(
            "p",
            &nth(&at("w"), PlaceChain::SiteBefore, 1),
            &["own", "rel"],
        )
        .call("own", &at("w"), &["rel"]);
    let advanced = run
        .advance("a", Bound::default(), done(Vec::new()))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Outcome {
            frame: root(),
            place: first.clone(),
            outcome: outcome("done"),
        }
    );
    assert!(run.plan.jobs.is_empty());

    // Once its chain has ended, the step goes on with the batch, whose next hook is waiting.
    let mut run = Run::new(&program);
    run.call(
        "p",
        &nth(&at("w"), PlaceChain::SiteBefore, 1),
        &["own", "rel"],
    )
    .call("own", &at("w"), &["rel"]);
    let advanced = run
        .rules(|rules, plan| rules.go_on(plan, &root(), &first))
        .unwrap();
    assert_eq!(advanced, Advanced::Goes);
    assert!(run.plan.jobs.is_empty());
}

#[test]
fn a_late_job_is_refused() {
    let program = approval();
    let mut run = Run::new(&program);
    let work = LiveWork::Call {
        frame: frame("root"),
        place: at("w"),
        late: true,
        assessment: false,
        timeouts: Vec::new(),
        timed_out: false,
    };
    run.live("jw", work, &["rel"]);
    let refused = run.advance("jw", Bound::default(), done(Vec::new()));
    assert_eq!(refused, Err(InvocationError::Late(job("jw"))));
    assert_eq!(run.plan, Plan::default());
}

// ── The assessment ───────────────────────────────────────────────────────────────────────────

/// `w`, then `check_verdict` of `assess` in `mode`, or without a mode, catching `failed` when
/// `caught`.
fn verdict(mode: Option<&str>, caught: bool) -> CompiledProgram {
    let mut call = json!({
        "call": "check_verdict",
        "with": { "plan": "w:plan" },
        "params": { "assessment": "assess" },
    });
    if let Some(mode) = mode {
        call["params"]["mode"] = json!(mode);
    }
    if caught {
        call["on_status"] = json!({ "failed": [comment()] });
    }
    program(json!({}), json!([{ "call": "w" }, call]))
}

#[test]
fn check_verdict_plans_its_assessment_by_mode() {
    for mode in [Some("judged"), Some("shadow")] {
        let program = verdict(mode, false);
        let mut run = Run::new(&program);
        run.made("root", &at("w"), "v1");
        run.plan_call("root", &at("check_verdict")).unwrap();
        let planned = run.planned();
        assert_eq!(planned.len(), 2, "{mode:?}");
        let (assessment, own) = (&planned[0], &planned[1]);
        assert_eq!(assessment.0, at("check_verdict"));
        assert_eq!(own.0, at("check_verdict"));
        assert_eq!(
            (assessment.2, assessment.3, assessment.4),
            (Executor::Runner, true, true)
        );
        assert_eq!((own.2, own.3, own.4), (Executor::Plane, false, false));
        assert_eq!(assessment.1, own.1);
        assert!(assessment.1.inputs.contains_key(&name("plan")));
        assert!(run.plan.edges.contains(&edge(new(1), new(0))));
    }
    for mode in [Some("human"), Some("dangerously-auto"), None] {
        let program = verdict(mode, false);
        let mut run = Run::new(&program);
        run.made("root", &at("w"), "v1");
        run.plan_call("root", &at("check_verdict")).unwrap();
        let planned = run.planned();
        assert_eq!(planned.len(), 1, "{mode:?}");
        assert!(!planned[0].4);
        assert_eq!(planned[0].2, Executor::Plane);
    }
}

/// A run of [`verdict`] whose assessment `ja` blocks the call's own job `jc`.
fn run_of_verdict(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.made("root", &at("w"), "v1")
        .call_job("ja", &at("check_verdict"), true, &["jc", "rel"])
        .call("jc", &at("check_verdict"), &["rel"]);
    run
}

#[test]
fn the_assessment_hands_its_verdict_to_the_waiting_job() {
    let program = verdict(Some("judged"), false);
    let mut run = run_of_verdict(&program);
    let advanced = run
        .advance(
            "ja",
            Bound::default(),
            done(vec![(name("verdict"), sha("s1"))]),
        )
        .unwrap();
    assert_eq!(advanced, Advanced::Goes);
    assert_eq!(run.plan.finished, Some(Fate::Ended));
    assert_eq!(
        run.plan.payloads,
        [PayloadUpdate {
            job: job("jc"),
            change: PayloadChange::Verdict(sha("s1")),
        }]
    );
    assert!(run.plan.results.is_empty());
    assert!(run.plan.revisions.is_empty());

    // The call's own job ends: one result and one `verdict` revision.
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1")
        .call("jc", &at("check_verdict"), &["rel"]);
    let ended = JobResult::Outcome {
        outcome: outcome("above_threshold"),
        outputs: vec![(name("verdict"), sha("s1"))],
        facts: Vec::new(),
        made: Vec::new(),
    };
    let advanced = run.advance("jc", Bound::default(), ended).unwrap();
    assert_eq!(
        advanced,
        Advanced::Outcome {
            frame: root(),
            place: at("check_verdict"),
            outcome: outcome("above_threshold"),
        }
    );
    assert_eq!(run.plan.results.len(), 1);
    assert_eq!(run.plan.revisions.len(), 1);
    assert_eq!(run.plan.revisions[0].revision.key.output, name("verdict"));
    assert_eq!(
        run.plan.revisions[0].revision.key.place,
        at("check_verdict")
    );
}

#[test]
fn an_assessment_without_a_verdict_is_refused() {
    let program = verdict(Some("judged"), false);
    let mut run = run_of_verdict(&program);
    let refused = run.advance("ja", Bound::default(), done(Vec::new()));
    assert_eq!(refused, Err(InvocationError::NoVerdict(job("ja"))));
    assert_eq!(run.plan, Plan::default());
}

/// The call's bindings: its plan, `v1`.
fn verdict_bindings(run: &Run<'_>) -> Bound {
    let view = RunView {
        program: run.program,
        state: &run.state,
        plan: &run.plan,
        opening: None,
    };
    match mintswarm_domain::engine::bind(&view, &root(), &at("check_verdict")).unwrap() {
        mintswarm_domain::engine::Binding::Bound(bound) => bound,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_failed_assessment_fails_the_call() {
    let program = verdict(Some("shadow"), false);
    let mut run = run_of_verdict(&program);
    let bindings = verdict_bindings(&run);
    let advanced = run
        .advance("ja", bindings, JobResult::Status(StatusKey::Failed))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: at("check_verdict"),
            status: StatusKey::Failed,
        }
    );
    assert_eq!(run.deletions(), withdrawn(&["jc"]));
    assert_eq!(run.results(), [(at("check_verdict"), failed())]);
    assert_eq!(run.plan.results[0].read, [run.reference("v1")]);
}

#[test]
fn a_caught_assessment_status_still_deletes_the_waiting_job() {
    let program = verdict(Some("judged"), true);
    let mut run = run_of_verdict(&program);
    let bindings = verdict_bindings(&run);
    let advanced = run
        .advance("ja", bindings, JobResult::Status(StatusKey::Failed))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: at("check_verdict"),
            status: StatusKey::Failed,
        }
    );
    assert_eq!(run.deletions(), withdrawn(&["jc"]));
    assert_eq!(run.results(), [(at("check_verdict"), failed())]);
}

// ── Failing batches ──────────────────────────────────────────────────────────────────────────

#[test]
fn a_failing_first_hook_deletes_the_rest_and_fails_the_call_site() {
    let program = program(json!({}), json!([{ "call": "approve_pr" }]));
    let hook = |index| nth(&at("approve_pr"), PlaceChain::ActionBefore, index);
    let mut run = Run::new(&program);
    run.call("h0", &hook(0), &["h1", "rel"])
        .call("h1", &hook(1), &["h2", "rel"])
        .call("h2", &hook(2), &["own", "rel"])
        .call("own", &at("approve_pr"), &["rel"]);
    let advanced = run
        .advance("h0", Bound::default(), JobResult::Status(StatusKey::Failed))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: at("approve_pr"),
            status: StatusKey::Failed,
        }
    );
    assert_eq!(run.deletions(), withdrawn(&["h1", "h2", "own"]));
    assert_eq!(
        run.results(),
        [(hook(0), failed()), (at("approve_pr"), failed())]
    );
}

#[test]
fn a_caught_hook_status_is_handed_to_the_step() {
    let program = program(
        json!({}),
        json!([{
            "call": "w",
            "before": [{
                "call": "post_comment",
                "with": { "body": { "template": "Hello" } },
                "on_status": { "failed": [comment()] },
            }],
        }]),
    );
    let hook = nth(&at("w"), PlaceChain::SiteBefore, 0);
    let mut run = Run::new(&program);
    run.call("h", &hook, &["own", "rel"])
        .call("own", &at("w"), &["rel"]);
    let advanced = run
        .advance("h", Bound::default(), JobResult::Status(StatusKey::Failed))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: hook.clone(),
            status: StatusKey::Failed,
        }
    );
    assert!(run.plan.deletions.is_empty());
    assert_eq!(run.results(), [(hook, failed())]);
}

#[test]
fn a_failing_after_hook_drops_the_outcome() {
    let program = program(
        json!({}),
        json!([{ "call": "w", "after": [comment(), comment()] }]),
    );
    let hook = |index| nth(&at("w"), site_after("done"), index);
    let mut run = Run::new(&program);
    run.made("root", &at("w"), "v1")
        .ended(
            "root",
            &at("w"),
            ResultEnd::Outcome(outcome("done")),
            &["v1"],
        )
        .call("a0", &hook(0), &["a1", "rel"])
        .call("a1", &hook(1), &["rel"]);
    let advanced = run
        .advance("a0", Bound::default(), JobResult::Status(StatusKey::Failed))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: at("w"),
            status: StatusKey::Failed,
        }
    );
    assert_eq!(run.deletions(), withdrawn(&["a1"]));
    assert_eq!(run.results(), [(hook(0), failed()), (at("w"), failed())]);
    // The call keeps the `read` of its first result.
    assert_eq!(run.plan.results[1].read, [run.reference("v1")]);
}

#[test]
fn a_later_hook_failure_leaves_the_assignment_with_the_frame() {
    let program = program(json!({}), json!([{ "call": "assigned" }]));
    let hook = nth(&at("assigned"), PlaceChain::ActionBefore, 1);
    let mut run = Run::new(&program);
    run.call("pc", &hook, &["human", "rel"])
        .call("human", &at("assigned"), &["rel"]);
    run.state.resources.push(Resource {
        id: ResourceId("assignment".to_owned()),
        effect: "assign".to_owned(),
        resource: json!(["someone"]),
        owner: Owner::Interaction(job("human")),
    });
    let advanced = run
        .advance("pc", Bound::default(), JobResult::Status(StatusKey::Failed))
        .unwrap();
    assert_eq!(
        advanced,
        Advanced::Status {
            frame: root(),
            place: at("assigned"),
            status: StatusKey::Failed,
        }
    );
    assert_eq!(run.deletions(), withdrawn(&["human"]));
    assert_eq!(run.owner("assignment"), Owner::Frame(frame("root")));
}

// ── Suspension ───────────────────────────────────────────────────────────────────────────────

#[test]
fn a_suspended_job_is_kept_behind_its_open_interactions() {
    let program = program(
        json!({}),
        json!([{ "call": "w" }, { "call": "w", "as": "w2" }]),
    );
    let suspended = |interaction: Option<&[&str]>| {
        let mut run = Run::new(&program);
        run.call("jw", &at("w"), &["j2", "rel"])
            .call("j2", &at("w2"), &["rel"]);
        if let Some(blocks) = interaction {
            run.interaction("q", blocks);
        }
        let advanced = run
            .advance("jw", Bound::default(), JobResult::Suspended)
            .unwrap();
        assert_eq!(advanced, Advanced::Kept);
        assert_eq!(run.plan.finished, Some(Fate::Kept));
        assert!(run.plan.jobs.is_empty());
        assert!(run.plan.results.is_empty());
        assert!(run.plan.deletions.is_empty());
        assert!(run.plan.reopened.is_empty());
        run.plan.edges
    };
    // An open interaction that already blocks `release`.
    assert!(suspended(Some(&["jw", "rel"])).is_empty());
    // One that does not.
    assert_eq!(
        suspended(Some(&["jw"])),
        [edge(EdgeEnd::Release, live("q"))]
    );
    // None open: the kept job is ready at once.
    assert!(suspended(None).is_empty());
}

#[test]
fn an_answer_reopens_the_same_job_with_its_attempts() {
    let program = program(json!({}), json!([{ "call": "w" }]));
    let mut run = Run::new(&program);
    run.ended("root", &at("w"), ResultEnd::LostAttempt, &[])
        .call("jw", &at("w"), &["rel"])
        .interaction("q", &["jw", "rel"]);
    run.finished = Some(job("q"));
    let charged = run.charged("root", &at("w"));
    assert_eq!(charged, 1);
    run.rules(|rules, plan| rules.answered(plan, &job("q")))
        .unwrap();
    assert_eq!(run.plan.finished, Some(Fate::Ended));
    assert_eq!(
        run.plan.reopened,
        [Reopening {
            job: job("jw"),
            attempts: Attempts::Keep,
        }]
    );
    assert!(run.plan.results.is_empty());
    assert!(run.plan.jobs.is_empty());
    assert_eq!(run.charged("root", &at("w")), charged);

    // It suspends again, behind the interaction its own request opened.
    let mut run = Run::new(&program);
    run.call("jw", &at("w"), &["rel"])
        .interaction("q2", &["jw"]);
    let advanced = run
        .advance("jw", Bound::default(), JobResult::Suspended)
        .unwrap();
    assert_eq!(advanced, Advanced::Kept);
    assert!(run.plan.jobs.is_empty());
    assert_eq!(run.plan.edges, [edge(EdgeEnd::Release, live("q2"))]);
}

#[test]
fn an_answer_is_refused_unless_it_is_the_finished_job() {
    let program = program(json!({}), json!([{ "call": "w" }]));
    let mut run = Run::new(&program);
    run.call("jw", &at("w"), &["rel"])
        .interaction("q", &["jw", "rel"]);
    let refused = run.rules(|rules, plan| rules.answered(plan, &job("q")));
    assert_eq!(refused, Err(InvocationError::NotFinished(job("q"))));
    run.finished = Some(job("jw"));
    let refused = run.rules(|rules, plan| rules.answered(plan, &job("q")));
    assert_eq!(refused, Err(InvocationError::NotFinished(job("q"))));
    assert_eq!(run.plan, Plan::default());
}

#[test]
fn an_answer_before_the_suspension_gives_what_it_owns_to_the_frame() {
    let program = program(json!({}), json!([{ "call": "w" }]));
    let mut run = Run::new(&program);
    run.call("jw", &at("w"), &["rel"])
        .interaction("q", &["jw", "rel"]);
    run.state.jobs[1].leased = true;
    run.state.resources.push(Resource {
        id: ResourceId("assignment".to_owned()),
        effect: "assign".to_owned(),
        resource: json!(["someone"]),
        owner: Owner::Interaction(job("q")),
    });
    run.finished = Some(job("q"));
    run.rules(|rules, plan| rules.answered(plan, &job("q")))
        .unwrap();
    assert_eq!(run.plan.finished, Some(Fate::Ended));
    // The leased job is not re-opened: its attempt goes on.
    assert!(run.plan.reopened.is_empty());
    assert_eq!(run.owner("assignment"), Owner::Frame(frame("root")));
}
