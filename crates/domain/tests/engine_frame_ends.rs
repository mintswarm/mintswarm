//! How a frame ends: a normal leave, a control expression that settles a status, abandonment, a
//! `restart` with its irreversible barrier and where a refused one's status goes, the jobs and
//! interactions that go with a frame, and who owns what a late job makes.
//!
//! Each test compiles a small definition, so the loader has accepted it, and builds the run's
//! state by hand. A revision is told by its sha256, which the tests write as a label such as `v1`.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::engine::{
    Bound, Closing, CounterKey, DeletionReason, EndingError, Endings, EnteredBy, ExceededEnd,
    Frame, FrameRef, FrameState, FrameStatus, GuardError, Hold, InteractionKind, JobRef, LiveJob,
    LiveWork, NewFrame, NewJob, NewResource, Owner, PayloadChange, Plan, PlannedResult,
    PlannedRevision, PlannedWork, RecordedResult, RefusedTo, ReportedFact, Resource, Restarted,
    ResultEnd, Revision, RevisionKey, RevisionRef, RevisionSource, RunEnding, RunState, Transfer,
    Validity,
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

/// The program of `actions` and the pipeline `p`, which runs `calls`. Every test shares `w`,
/// which writes a plan and ends with `done`, `again`, `bad` or `first`, and the human actions
/// `hum` and `ask`, of which `ask` can `continue`.
fn program(actions: Value, calls: Value) -> CompiledProgram {
    let mut all = json!({
        "w": agent(json!({
            "outputs": { "plan": "plan" },
            "outcomes": ["done", "again", "bad", "first"],
        })),
        "hum": human(json!({})),
        "ask": human(json!({ "outcomes": ["continue"] })),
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

fn outcome(text: &str) -> ResultEnd {
    ResultEnd::Outcome(Outcome::parse(text).unwrap())
}

fn status(status: StatusKey) -> ResultEnd {
    ResultEnd::Status {
        status,
        cause: None,
    }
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

/// The first call of `chain` below the call at `place`.
fn below(place: &CallPlace, chain: PlaceChain) -> CallPlace {
    nth(place, chain, 0)
}

fn on(key: &str) -> PlaceChain {
    PlaceChain::SiteOutcome(name(key))
}

fn exceeded(guarded: &str) -> PlaceChain {
    PlaceChain::Exceeded {
        guarded: name(guarded),
        rounds: 0,
    }
}

const REWIND: PlaceChain = PlaceChain::Rewind { run: 1 };

fn frame(id: &str) -> FrameId {
    FrameId(id.to_owned())
}

fn stored(id: &str) -> FrameRef {
    FrameRef::Stored(frame(id))
}

fn job(id: &str) -> JobId {
    JobId(id.to_owned())
}

fn in_frame(id: &str) -> Owner<FrameId, JobRef> {
    Owner::Frame(frame(id))
}

fn transfer(guarded: &str, issuer: &CallPlace) -> Transfer {
    Transfer {
        guarded: name(guarded),
        issuer: issuer.clone(),
        resets: Vec::new(),
    }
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
    /// A run of `p` with its root frame, `root`.
    fn new(program: &'p CompiledProgram) -> Run<'p> {
        let root = Frame {
            id: frame("root"),
            path: CallPath::parse("p").unwrap(),
            entered_by: None,
            state: FrameState::entered(),
        };
        Run {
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
        }
    }

    /// Applies `rule` to the rules over this run and to its plan.
    fn rules<R>(&mut self, rule: impl FnOnce(Endings<'_>, &mut Plan) -> R) -> R {
        let endings = Endings {
            program: self.program,
            state: &self.state,
            finished: self.finished.as_ref(),
        };
        rule(endings, &mut self.plan)
    }

    fn restart(
        &mut self,
        id: &str,
        guarded: &str,
        issuer: &CallPlace,
    ) -> Result<Restarted, EndingError> {
        let transfer = transfer(guarded, issuer);
        let none: &[RevisionRef] = &[];
        self.rules(|rules, plan| rules.restart(plan, &stored(id), &transfer, Some(none)))
    }

    fn frame_mut(&mut self, id: &str) -> &mut Frame {
        let found = self.state.frames.iter_mut().find(|f| f.id == frame(id));
        found.unwrap()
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

    fn status(&mut self, id: &str, status: FrameStatus) -> &mut Self {
        self.frame_mut(id).state.status = status;
        self
    }

    /// The counter `(guarded, from)` of the frame `id` stands at `count`.
    fn count(&mut self, id: &str, guarded: &str, from: &str, count: u32) -> &mut Self {
        let key = CounterKey {
            guarded: name(guarded),
            from: name(from),
        };
        self.frame_mut(id).state.counters.set(key, count);
        self
    }

    /// The frame `id` runs the `exceeded` chain of `guarded`'s first `rounds` entry, issued by
    /// the call at `issuer`.
    fn hold(&mut self, id: &str, issuer: &CallPlace, guarded: &str) -> &mut Self {
        self.frame_mut(id).state.hold = Some(Hold {
            issuer: issuer.clone(),
            guarded: name(guarded),
            rounds: 0,
            resets: Vec::new(),
        });
        self
    }

    fn resource(&mut self, id: &str, effect: &str, owner: Owner) -> &mut Self {
        self.state.resources.push(Resource {
            id: ResourceId(id.to_owned()),
            effect: effect.to_owned(),
            resource: json!({ "id": id }),
            owner,
        });
        self
    }

    fn live(&mut self, id: &str, leased: bool, work: LiveWork, blocks: &[&str]) -> &mut Self {
        self.state.jobs.push(LiveJob {
            id: job(id),
            leased,
            work,
            cause: None,
            blocks: blocks.iter().map(|blocked| job(blocked)).collect(),
        });
        self
    }

    /// The call job `id` of the call at `place` in the frame `of`.
    fn call(&mut self, id: &str, of: &str, place: &CallPlace, blocks: &[&str]) -> &mut Self {
        let work = LiveWork::Call {
            frame: frame(of),
            place: place.clone(),
            late: false,
            assessment: false,
            timeouts: Vec::new(),
            timed_out: false,
        };
        self.live(id, false, work, blocks)
    }

    fn interaction(
        &mut self,
        id: &str,
        kind: Option<InteractionKind>,
        blocks: &[&str],
    ) -> &mut Self {
        self.live(id, false, LiveWork::Interaction(kind), blocks)
    }

    /// The call at `place` in the frame `id` made `output`, a plan with the sha256 `sha`.
    fn made(&mut self, id: &str, place: &CallPlace, sha: &str, validity: Validity) -> &mut Self {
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
            validity,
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

    /// The last stored result came late.
    fn late(&mut self) -> &mut Self {
        self.state.results.last_mut().unwrap().late = true;
        self
    }

    /// The last stored result reports a committed merge.
    fn merged(&mut self) -> &mut Self {
        let last = self.state.results.last_mut().unwrap();
        last.facts.push(ReportedFact::MergeCommitted);
        self
    }

    /// This run with its last stored result only in the plan.
    fn with_last_result_planned(&self) -> Run<'p> {
        let mut run = self.clone();
        let last = run.state.results.pop().unwrap();
        run.plan.results.push(PlannedResult {
            frame: FrameRef::Stored(last.frame),
            place: last.place,
            path: last.path,
            end: last.end,
            read: last.read,
            produced: last.produced,
            made: Vec::new(),
            facts: last.facts,
            late: last.late,
        });
        run
    }

    /// The state of the frame `id`, the plan's when the plan changes it.
    fn state_of(&self, id: &str) -> &FrameState {
        let changed = self
            .plan
            .frame_states
            .iter()
            .rfind(|(of, _)| *of == frame(id));
        match changed {
            Some((_, state)) => state,
            None => {
                &self
                    .state
                    .frames
                    .iter()
                    .find(|f| f.id == frame(id))
                    .unwrap()
                    .state
            }
        }
    }

    fn status_of(&self, id: &str) -> FrameStatus {
        self.state_of(id).status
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

    /// The validity of the revision with the sha256 `sha`, the plan's when the plan changes it.
    fn validity(&self, sha: &str) -> Validity {
        let planned = self
            .plan
            .revisions
            .iter()
            .find(|p| p.revision.sha256.0 == sha);
        if let Some(planned) = planned {
            return planned.revision.validity;
        }
        let revision = self
            .state
            .revisions
            .iter()
            .find(|r| r.sha256.0 == sha)
            .unwrap();
        let changed = self
            .plan
            .validities
            .iter()
            .rfind(|(key, _)| *key == revision.key);
        changed.map_or(revision.validity, |(_, validity)| *validity)
    }

    /// The deletions of the plan, by job.
    fn deletions(&self) -> BTreeMap<String, DeletionReason> {
        let deletions = self.plan.deletions.iter();
        deletions.map(|d| (d.job.0.clone(), d.reason)).collect()
    }

    /// The jobs the plan marks late.
    fn marked_late(&self) -> Vec<&str> {
        let late = self.plan.payloads.iter();
        let late = late.filter(|update| update.change == PayloadChange::Late);
        late.map(|update| update.job.0.as_str()).collect()
    }
}

fn withdrawn(jobs: &[&str]) -> BTreeMap<String, DeletionReason> {
    let jobs = jobs.iter();
    jobs.map(|job| ((*job).to_owned(), DeletionReason::Withdrawn))
        .collect()
}

// ── Leaving ──────────────────────────────────────────────────────────────────────────────────

/// `outer` calls `inner`, which calls `w` and then `leaf`, a sequence of `w`, as `implement`
/// calls `implement_stage`.
fn nested() -> CompiledProgram {
    program(
        json!({
            "leaf": sequence(json!([{ "call": "w" }])),
            "inner": sequence(json!([{ "call": "w" }, { "call": "leaf" }, { "call": "undoable" }])),
            "outer": sequence(json!([{ "call": "w" }, { "call": "inner" }])),
            "undoable": agent(json!({ "rewind": [{ "call": "leaf" }] })),
        }),
        json!([{ "call": "outer" }]),
    )
}

/// A run of [`nested`] in `outer`'s frame `o` and `inner`'s frame `i`.
fn run_of_nested(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.enter("o", "root", &at("outer"))
        .enter("i", "o", &at("inner"));
    run
}

#[test]
fn a_leave_hands_on_all_but_a_due_assignment() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.made("i", &at("w"), "v1", Validity::Valid)
        .resource("pr", "open_draft_pr", Owner::Frame(frame("i")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("i")))
        .resource("assigned", "assign", Owner::Frame(frame("i")))
        .resource("mine", "open_draft_pr", Owner::Frame(frame("o")));
    run.plan.resources.push(NewResource {
        effect: "file_tickets".to_owned(),
        resource: json!({}),
        owner: in_frame("i"),
    });
    for id in ["i", "o"] {
        run.rules(|rules, plan| rules.leave(plan, &stored(id)))
            .unwrap();
    }
    for resource in ["pr", "tickets", "mine"] {
        assert_eq!(run.owner(resource), in_frame("root"), "{resource}");
    }
    assert_eq!(run.plan.resources[0].owner, in_frame("root"));
    assert_eq!(run.owner("assigned"), in_frame("i"));
    let moved: Vec<&str> = run.plan.moved.iter().map(|(id, _)| id.0.as_str()).collect();
    assert_eq!(moved, ["pr", "tickets", "mine"]);
    assert_eq!(run.status_of("i"), FrameStatus::Left);
    assert_eq!(run.status_of("o"), FrameStatus::Left);
    assert!(run.plan.deletions.is_empty());
    assert!(run.plan.retired.is_empty());
    assert!(run.plan.validities.is_empty());
    assert_eq!(run.validity("v1"), Validity::Valid);
}

#[test]
fn a_planned_frame_leaves_in_place() {
    let program = nested();
    let mut run = run_of_nested(&program);
    let path = run.path("o", &at("inner"));
    run.plan.frames.push(NewFrame {
        path,
        entered_by: Some(EnteredBy {
            parent: stored("o"),
            place: CallPlace {
                pass: 2,
                ..at("inner")
            },
        }),
        state: FrameState::entered(),
    });
    run.rules(|rules, plan| rules.leave(plan, &FrameRef::New(0)))
        .unwrap();
    assert_eq!(run.plan.frames[0].state.status, FrameStatus::Left);
    assert!(run.plan.frame_states.is_empty());
    assert!(run.plan.moved.is_empty());
}

// ── Abandonment ──────────────────────────────────────────────────────────────────────────────

#[test]
fn an_abandonment_invalidates_only_valid_revisions() {
    let program = nested();
    let mut run = run_of_nested(&program);
    let rewound = below(&at("undoable"), REWIND);
    run.enter("l", "i", &at("leaf"))
        .status("l", FrameStatus::Left)
        .enter("r", "i", &rewound)
        .made("o", &at("w"), "o1", Validity::Superseded)
        .made(
            "o",
            &CallPlace { pass: 2, ..at("w") },
            "o2",
            Validity::Valid,
        )
        .made("i", &at("w"), "i1", Validity::Valid)
        .made("l", &at("w"), "l1", Validity::Valid)
        .made("r", &at("w"), "r1", Validity::Valid)
        .resource("pr", "open_draft_pr", Owner::Frame(frame("o")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("i")));
    // A revision of the same plan supersedes `i1`.
    let i1 = run.state.revisions[2].clone();
    let mut redone = i1.clone();
    redone.key.place.pass = 2;
    redone.sha256 = Sha256("i2".to_owned());
    run.plan.validities.push((i1.key, Validity::Superseded));
    run.plan.revisions.push(PlannedRevision {
        revision: redone,
        source: RevisionSource::Copy {
            of: run.reference("l1"),
        },
    });

    run.rules(|rules, plan| rules.abandon(plan, &stored("o")))
        .unwrap();
    let validities = ["o1", "o2", "i1", "i2", "l1", "r1"].map(|sha| (sha, run.validity(sha)));
    assert_eq!(
        validities,
        [
            ("o1", Validity::Superseded),
            ("o2", Validity::Invalidated),
            ("i1", Validity::Superseded),
            ("i2", Validity::Invalidated),
            ("l1", Validity::Valid),
            ("r1", Validity::Valid),
        ]
    );
    assert_eq!(run.status_of("o"), FrameStatus::Abandoned);
    assert_eq!(run.status_of("i"), FrameStatus::Abandoned);
    assert_eq!(run.status_of("l"), FrameStatus::Left);
    assert_eq!(run.status_of("r"), FrameStatus::Active);
    assert!(run.plan.moved.is_empty());
    assert_eq!(run.owner("pr"), in_frame("o"));
    assert_eq!(run.owner("tickets"), in_frame("i"));
}

#[test]
fn an_abandoned_frame_drops_its_hold() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.hold("i", &at("leaf"), "w");
    run.rules(|rules, plan| rules.abandon(plan, &stored("o")))
        .unwrap();
    assert_eq!(run.state_of("i").hold, None);
}

// ── A status settles nothing until a control expression takes effect ────────────────────────

/// `stage` calls `plan`, guarded from `implement` with `max: 2`, and `implement`, whose
/// `cannot_proceed` handler runs the sequence `note` and then restarts `plan`, as the pack's
/// `implementation` restarts its `plan` call. `implement` calls `inner`.
fn handled() -> CompiledProgram {
    program(
        json!({
            "inner": sequence(json!([{ "call": "w" }])),
            "implement": sequence(json!([{ "call": "inner" }])),
            "note": sequence(json!([{ "call": "w" }])),
            "stage": sequence(json!([
                { "call": "w", "as": "plan", "rounds": [
                    { "from": "implement", "max": 2, "exceeded": [{ "exit": "gave_up" }] },
                ] },
                { "call": "implement", "on_status": { "cannot_proceed": [
                    { "call": "note" },
                    { "restart": "plan" },
                ] } },
            ])),
        }),
        json!([{ "call": "stage", "outcome": { "gave_up": [] } }]),
    )
}

/// A run of [`handled`] whose `implement` call has ended with `cannot_proceed`, a status that
/// left its frame `im` and `inner`'s frame `in`, which each own a pull request.
fn caught(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.enter("st", "root", &at("stage"))
        .enter("im", "st", &at("implement"))
        .enter("in", "im", &at("inner"))
        .resource("pr", "open_draft_pr", Owner::Frame(frame("im")))
        .resource("inner_pr", "open_draft_pr", Owner::Frame(frame("in")))
        .ended(
            "st",
            &at("implement"),
            status(StatusKey::CannotProceed),
            &[],
        );
    run
}

fn still_active(run: &Run<'_>, after: &str) {
    for id in ["im", "in"] {
        assert_eq!(run.status_of(id), FrameStatus::Active, "{id} after {after}");
    }
    assert_eq!(run.owner("pr"), in_frame("im"), "after {after}");
    assert_eq!(run.owner("inner_pr"), in_frame("in"), "after {after}");
}

fn abandoned(run: &Run<'_>, after: &str) {
    for id in ["im", "in"] {
        let status = run.status_of(id);
        assert_eq!(status, FrameStatus::Abandoned, "{id} after {after}");
    }
    assert_eq!(run.owner("pr"), in_frame("im"), "after {after}");
    assert_eq!(run.owner("inner_pr"), in_frame("in"), "after {after}");
}

#[test]
fn only_a_control_expression_that_takes_effect_abandons() {
    let program = handled();
    let handler = PlaceChain::SiteStatus(StatusKey::CannotProceed);
    let note = below(&at("implement"), handler);

    // The handler's own sequence leaves.
    let mut run = caught(&program);
    run.enter("n", "st", &note);
    run.rules(|rules, plan| rules.leave(plan, &stored("n")))
        .unwrap();
    still_active(&run, "the handler's sequence left");

    // The restart is cancelled at its cap.
    let mut run = caught(&program);
    run.count("st", "plan", "implement", 2);
    let restarted = run.restart("st", "plan", &at("implement")).unwrap();
    assert_eq!(
        restarted,
        Restarted::Cancelled {
            guarded: name("plan"),
            rounds: 0
        }
    );
    still_active(&run, "a cancelled restart");

    // The restart is refused, since it would cross a merge.
    let mut run = caught(&program);
    run.ended("st", &at("plan"), outcome("done"), &[]).merged();
    let restarted = run.restart("st", "plan", &at("implement")).unwrap();
    assert_eq!(restarted, Restarted::Refused(RefusedTo::Handler));
    still_active(&run, "a refused restart");

    // The restart goes ahead.
    let mut run = caught(&program);
    let restarted = run.restart("st", "plan", &at("implement")).unwrap();
    assert_eq!(restarted, Restarted::Ahead);
    abandoned(&run, "the restart");
    assert_eq!(run.state_of("st").pass(), 2);

    // `skip` and `skip_to` take effect at the call site, and `exit` leaves the frame.
    let mut run = caught(&program);
    run.rules(|rules, plan| rules.settle(plan, &stored("st")))
        .unwrap();
    abandoned(&run, "a skip");
    assert_eq!(run.status_of("st"), FrameStatus::Active);
    let mut run = caught(&program);
    run.rules(|rules, plan| rules.leave(plan, &stored("st")))
        .unwrap();
    abandoned(&run, "an exit");
    assert_eq!(run.status_of("st"), FrameStatus::Left);
}

// ── The jobs that go with a frame ────────────────────────────────────────────────────────────

/// `body` runs agent calls, the built-in `push`, the human call `h` and the call `u`, whose
/// action's `rewind` chain calls `hum` and then `w`. `e` restarts `a`.
fn jobs() -> CompiledProgram {
    program(
        json!({
            "undoable": agent(json!({ "rewind": [{ "call": "hum" }, { "call": "w" }] })),
            "body": sequence(json!([
                { "call": "w", "as": "a", "rounds": [{ "from": "e", "max": 3, "exceeded": ["skip"] }] },
                { "call": "push" },
                { "call": "w", "as": "s" },
                { "call": "w", "as": "l" },
                { "call": "hum", "as": "h" },
                { "call": "undoable", "as": "u" },
                { "call": "w", "as": "b1" },
                { "call": "w", "as": "b2" },
                { "call": "w", "as": "b3" },
                { "call": "w", "as": "e", "outcome": { "again": [{ "restart": "a" }] } },
            ])),
        }),
        json!([{ "call": "body" }]),
    )
}

/// A run of [`jobs`] with every kind of job in `body`'s frame `f`, whose call `e` has just
/// ended.
fn run_of_jobs(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    let leased = LiveWork::Call {
        frame: frame("f"),
        place: at("l"),
        late: false,
        assessment: false,
        timeouts: Vec::new(),
        timed_out: false,
    };
    run.enter("f", "root", &at("body"))
        .call("agent", "f", &at("a"), &[])
        .call("builtin", "f", &at("push"), &[])
        .call("suspended", "f", &at("s"), &[])
        .interaction("unknown", None, &["suspended"])
        .interaction("answer", Some(InteractionKind::Answer), &["unknown"])
        .live("leased", true, leased, &[])
        .call("rewind", "f", &nth(&at("u"), REWIND, 1), &[])
        .call("rewind_human", "f", &nth(&at("u"), REWIND, 0), &["b1"])
        .call("b1", "f", &at("b1"), &[])
        .interaction("escalation", Some(InteractionKind::Escalation), &["b2"])
        .call("b2", "f", &at("b2"), &[])
        .interaction("cancelled", Some(InteractionKind::Cancelled), &["b3"])
        .call("b3", "f", &at("b3"), &[])
        .call("finished", "f", &at("e"), &[]);
    run.finished = Some(job("finished"));
    run
}

#[test]
fn a_restart_and_an_abandonment_delete_the_same_jobs() {
    let program = jobs();
    let expected = withdrawn(&[
        "agent",
        "builtin",
        "suspended",
        "unknown",
        "answer",
        "b1",
        "b2",
        "b3",
    ]);

    let mut restarted = run_of_jobs(&program);
    let ahead = restarted.restart("f", "a", &at("e")).unwrap();
    assert_eq!(ahead, Restarted::Ahead);
    let mut abandoned = run_of_jobs(&program);
    abandoned
        .rules(|rules, plan| rules.abandon(plan, &stored("f")))
        .unwrap();

    for run in [&restarted, &abandoned] {
        assert_eq!(run.deletions(), expected);
        assert_eq!(run.marked_late(), ["leased"]);
    }
}

#[test]
fn a_deadline_stays_a_deadline() {
    let program = jobs();
    let mut run = run_of_jobs(&program);
    run.call("human", "f", &at("h"), &[]);
    let deadline = |run: &mut Run<'_>| {
        run.rules(|rules, plan| rules.end_job(plan, &job("human"), DeletionReason::Deadline))
            .unwrap();
    };
    let abandon = |run: &mut Run<'_>| {
        run.rules(|rules, plan| rules.abandon(plan, &stored("f")))
            .unwrap();
    };

    let mut first = run.clone();
    deadline(&mut first);
    abandon(&mut first);
    let mut then = run.clone();
    abandon(&mut then);
    deadline(&mut then);
    for run in [first, then] {
        let deletions = run.plan.deletions.iter();
        let human: Vec<_> = deletions.filter(|d| d.job == job("human")).collect();
        assert_eq!(human.len(), 1);
        assert_eq!(human[0].reason, DeletionReason::Deadline);
    }
}

#[test]
fn a_late_job_that_suspends_withdraws_what_blocks_it() {
    let program = jobs();
    let mut run = Run::new(&program);
    let leased = LiveWork::Call {
        frame: frame("f"),
        place: at("l"),
        late: true,
        assessment: false,
        timeouts: Vec::new(),
        timed_out: false,
    };
    run.enter("f", "root", &at("body"))
        .live("late", true, leased, &[])
        .interaction("answer", Some(InteractionKind::Answer), &["late"])
        .resource("assigned", "assign", Owner::Interaction(job("answer")));
    run.finished = Some(job("late"));
    run.rules(|rules, plan| rules.withdraw_blockers(plan, &job("late")))
        .unwrap();
    assert_eq!(run.deletions(), withdrawn(&["answer"]));
    assert_eq!(run.owner("assigned"), in_frame("f"));
    assert!(run.plan.payloads.is_empty());
}

// ── A deleted interaction's assignment ───────────────────────────────────────────────────────

/// `x` has the human call `gate` as its `before` hook, and `ask` waits for a person.
fn people() -> CompiledProgram {
    program(
        json!({}),
        json!([
            { "call": "w", "as": "x", "before": [{ "call": "hum", "as": "gate" }] },
            { "call": "ask" },
        ]),
    )
}

/// Asserts that the human call `human` is deleted, that the frame `root` owns the assignment,
/// and that no resource names the call.
fn released(run: &Run<'_>, human: &str, case: &str) {
    let deleted = run.deletions();
    assert_eq!(
        deleted.get(human),
        Some(&DeletionReason::Withdrawn),
        "{case}"
    );
    let call = Owner::Interaction(JobRef::Live(job(human)));
    let stored = run.state.resources.iter().map(|r| run.owner(&r.id.0));
    let planned = run.plan.resources.iter().map(|r| r.owner.clone());
    let owners: Vec<_> = stored.chain(planned).collect();
    assert!(!owners.contains(&call), "{case}: {owners:?}");
    assert!(owners.contains(&in_frame("root")), "{case}: {owners:?}");
}

#[test]
fn a_deleted_human_call_leaves_its_assignment_with_its_frame() {
    let program = people();
    let mut waiting = Run::new(&program);
    waiting.call("ask", "root", &at("ask"), &[]).resource(
        "assigned",
        "assign",
        Owner::Interaction(job("ask")),
    );

    let mut run = waiting.clone();
    run.rules(|rules, plan| rules.abandon(plan, &stored("root")))
        .unwrap();
    released(&run, "ask", "abandoned");
    let mut run = waiting.clone();
    run.rules(|rules, plan| rules.end_job(plan, &job("ask"), DeletionReason::Withdrawn))
        .unwrap();
    released(&run, "ask", "ended");

    // The assignment is recorded in the same plan, and a later hook fails.
    let mut run = Run::new(&program);
    run.call("ask", "root", &at("ask"), &[]);
    run.plan.resources.push(NewResource {
        effect: "assign".to_owned(),
        resource: json!({}),
        owner: Owner::Interaction(JobRef::Live(job("ask"))),
    });
    run.rules(|rules, plan| rules.end_job(plan, &job("ask"), DeletionReason::Withdrawn))
        .unwrap();
    released(&run, "ask", "recorded in the plan");

    // The human call is a `before` hook, and only the call it blocks is named.
    let gate = below(&at("x"), PlaceChain::SiteBefore);
    let mut run = Run::new(&program);
    run.call("gate", "root", &gate, &["x"])
        .call("x", "root", &at("x"), &[])
        .resource("assigned", "assign", Owner::Interaction(job("gate")));
    run.rules(|rules, plan| rules.end_job(plan, &job("x"), DeletionReason::Withdrawn))
        .unwrap();
    released(&run, "gate", "a hook");
    assert_eq!(run.deletions(), withdrawn(&["gate", "x"]));

    // An answered call ends as the finished job.
    let mut run = waiting.clone();
    run.finished = Some(job("ask"));
    run.rules(|rules, plan| rules.end_interaction(plan, &job("ask"), &frame("root")))
        .unwrap();
    assert_eq!(run.owner("assigned"), in_frame("root"));
    assert!(run.plan.deletions.is_empty());
}

// ── The irreversible barrier ─────────────────────────────────────────────────────────────────

/// The root call list `a`, `land`, `c`, `b` and `tail`: `land` is a sequence that merges, `b`
/// restarts `a` on `again` and `c` on `bad`, and `tail` runs `d` and `e`, which restarts `d`.
fn barrier() -> CompiledProgram {
    let guard = |from: &str| json!([{ "from": from, "max": 2, "exceeded": ["skip"] }]);
    program(
        json!({
            "merger": sequence(json!([{ "call": "w", "as": "m" }])),
            "tail": sequence(json!([
                { "call": "w", "as": "d", "rounds": guard("e") },
                { "call": "w", "as": "e", "outcome": { "again": [{ "restart": "d" }] } },
            ])),
        }),
        json!([
            { "call": "w", "as": "a", "rounds": guard("b") },
            { "call": "merger", "as": "land" },
            { "call": "w", "as": "c", "rounds": guard("b") },
            { "call": "w", "as": "b", "outcome": {
                "again": [{ "restart": "a" }],
                "bad": [{ "restart": "c" }],
            } },
            { "call": "tail" },
        ]),
    )
}

/// A run of [`barrier`] whose `land` has left after its call `m` merged, with what `then` adds,
/// and in which `b` has ended with an outcome.
fn merged_run<'p>(program: &'p CompiledProgram, then: impl FnOnce(&mut Run<'p>)) -> Run<'p> {
    let mut run = Run::new(program);
    run.made("root", &at("a"), "va", Validity::Valid)
        .enter("ld", "root", &at("land"))
        .status("ld", FrameStatus::Left)
        .ended("ld", &at("m"), outcome("done"), &[])
        .merged();
    then(&mut run);
    run.enter("t", "root", &at("tail"))
        .ended("root", &at("b"), outcome("again"), &["va"]);
    run
}

#[test]
fn a_restart_across_a_merge_fails_its_issuer() {
    let program = barrier();
    let late = merged_run(&program, |run| {
        run.late();
    });
    let planned = {
        let mut run = merged_run(&program, |_| {});
        let merge = run.state.results.remove(0);
        run.plan.results.push(PlannedResult {
            frame: FrameRef::Stored(merge.frame),
            place: merge.place,
            path: merge.path,
            end: merge.end,
            read: Vec::new(),
            produced: Vec::new(),
            made: Vec::new(),
            facts: merge.facts,
            late: false,
        });
        run
    };
    let mut at_max = merged_run(&program, |_| {});
    at_max.count("root", "a", "b", 2);
    let runs = [merged_run(&program, |_| {}), late, planned, at_max];
    for (case, mut run) in runs.into_iter().enumerate() {
        let before = run.plan.results.len();
        let restarted = run.restart("root", "a", &at("b")).unwrap();
        assert_eq!(restarted, Restarted::Refused(RefusedTo::Handler), "{case}");
        assert_eq!(run.plan.results.len(), before + 1, "{case}");
        let refusal = run.plan.results.last().unwrap();
        assert_eq!(refusal.frame, stored("root"), "{case}");
        assert_eq!(refusal.place, at("b"), "{case}");
        assert_eq!(
            refusal.end,
            ResultEnd::Status {
                status: StatusKey::Failed,
                cause: Some(mintswarm_domain::engine::Cause::CrossesMerge { restart: name("a") }),
            },
            "{case}"
        );
        assert_eq!(refusal.read, [run.reference("va")], "{case}");
        assert!(run.plan.frame_states.is_empty(), "{case}");
        assert!(run.plan.deletions.is_empty(), "{case}");
    }

    // Forward of the merge, inside `tail`, and after a merge that committed nothing.
    let mut run = merged_run(&program, |_| {});
    assert_eq!(
        run.restart("root", "c", &at("b")).unwrap(),
        Restarted::Ahead
    );
    let mut run = merged_run(&program, |_| {});
    assert_eq!(run.restart("t", "d", &at("e")).unwrap(), Restarted::Ahead);
    let mut run = merged_run(&program, |_| {});
    let merge = &mut run.state.results[0];
    merge.facts.clear();
    merge.end = outcome("conflict");
    assert_eq!(
        run.restart("root", "a", &at("b")).unwrap(),
        Restarted::Ahead
    );
}

// ── Where a refused restart's status goes ────────────────────────────────────────────────────

/// The call list `z`, `land`, `x` and `ask`, also the call list of the sequence `inner`, which
/// the root calls last. `x` has a `before` hook `h` whose `again` calls `hc`, and its `again`
/// calls `oc`; `ask` has a timeout. `z` is guarded from `x` and from `ask`.
fn refusals() -> CompiledProgram {
    let list = json!([
        { "call": "w", "as": "z", "rounds": [
            { "from": "x", "max": 1, "exceeded": ["stop"] },
            { "from": "ask", "max": 1, "exceeded": ["stop"] },
        ] },
        { "call": "w", "as": "land" },
        { "call": "w", "as": "x",
          "before": [{ "call": "w", "as": "h", "outcome": { "again": [{ "call": "w", "as": "hc" }] } }],
          "outcome": { "again": [{ "call": "w", "as": "oc" }], "bad": [{ "restart": "z" }] } },
        { "call": "ask", "timeouts": [{ "after": "2d", "then": [{ "restart": "z" }] }] },
    ]);
    let mut calls = list.as_array().unwrap().clone();
    calls.push(json!({ "call": "inner" }));
    program(json!({ "inner": sequence(list) }), Value::Array(calls))
}

/// A run of [`refusals`] with `inner`'s frame `in`, where both `land` calls have merged.
fn run_of_refusals(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.enter("in", "root", &at("inner"));
    for id in ["root", "in"] {
        run.ended(id, &at("land"), outcome("done"), &[]).merged();
    }
    run
}

/// What the chain that ends in the refused `restart` leaves at the issuing call.
#[derive(Debug, Clone, Copy)]
enum Ending {
    Before,
    After,
    Outcome,
    CannotProceed,
    Failed,
    Timeout,
    Exceeded,
    NestedExceeded,
}

#[test]
fn each_chain_and_issuer_sends_a_refusal_as_the_loader_does() {
    let program = refusals();
    let hook = below(&at("x"), PlaceChain::SiteBefore);
    let issuers = [
        ("a site of the root", "root", at("x")),
        ("a site of a sequence", "in", at("x")),
        ("a hook", "root", hook.clone()),
        (
            "a call in an outcome chain",
            "root",
            below(&at("x"), on("again")),
        ),
        (
            "a call in an outcome chain of a hook",
            "in",
            below(&hook, on("again")),
        ),
    ];
    let chains = [
        (Ending::Before, RefusedTo::Handler),
        (Ending::After, RefusedTo::Handler),
        (Ending::Outcome, RefusedTo::Handler),
        (Ending::CannotProceed, RefusedTo::Handler),
        (Ending::Failed, RefusedTo::Up),
        (Ending::Exceeded, RefusedTo::CallList),
        (Ending::NestedExceeded, RefusedTo::CallList),
    ];
    let mut rows: Vec<(String, &str, CallPlace, Ending, RefusedTo)> = Vec::new();
    for (issuer, id, place) in &issuers {
        for (ending, to) in chains {
            rows.push((issuer.to_string(), id, place.clone(), ending, to));
        }
    }
    for id in ["root", "in"] {
        let timeout = (Ending::Timeout, RefusedTo::Handler);
        rows.push((format!("ask in {id}"), id, at("ask"), timeout.0, timeout.1));
    }

    for (issuer, id, place, ending, to) in rows {
        let mut run = run_of_refusals(&program);
        match ending {
            Ending::Before | Ending::Timeout => {}
            Ending::After => {
                run.ended(id, &place, outcome("done"), &[]);
            }
            Ending::Outcome => {
                run.ended(id, &place, outcome("again"), &[]);
            }
            Ending::CannotProceed => {
                run.ended(id, &place, status(StatusKey::CannotProceed), &[]);
            }
            Ending::Failed => {
                run.ended(id, &place, status(StatusKey::Failed), &[]);
            }
            Ending::Exceeded => {
                run.ended(id, &place, outcome("bad"), &[])
                    .hold(id, &place, "z");
            }
            Ending::NestedExceeded => {
                run.ended(id, &place, status(StatusKey::Failed), &[])
                    .hold(id, &place, "land");
            }
        }
        let hold = run.state_of(id).hold.clone();
        let restarted = run.restart(id, "z", &place).unwrap();
        let case = format!("{ending:?} issued by {issuer}");
        assert_eq!(restarted, Restarted::Refused(to), "{case}");
        assert_eq!(run.state_of(id).hold, hold, "{case}");
        assert!(run.plan.frame_states.is_empty(), "{case}");
    }
}

#[test]
fn a_refusal_before_the_call_ran_is_that_call_s_status() {
    let program = refusals();
    for (issuer, place) in [("a `before` chain", at("x")), ("a timeout", at("ask"))] {
        let mut run = run_of_refusals(&program);
        run.made("root", &at("z"), "vz", Validity::Valid);
        let given = [run.reference("vz")];
        let empty: &[RevisionRef] = &[];
        let transfer = transfer("z", &place);
        for read in [&given[..], empty] {
            let mut run = run.clone();
            let restarted = run
                .rules(|rules, plan| rules.restart(plan, &stored("root"), &transfer, Some(read)))
                .unwrap();
            assert_eq!(
                restarted,
                Restarted::Refused(RefusedTo::Handler),
                "{issuer}"
            );
            assert_eq!(run.plan.results.len(), 1, "{issuer}");
            assert_eq!(run.plan.results[0].place, place, "{issuer}");
            assert_eq!(run.plan.results[0].read, read, "{issuer}");
        }
        let before = run.plan.clone();
        let refused =
            run.rules(|rules, plan| rules.restart(plan, &stored("root"), &transfer, None));
        assert_eq!(refused, Err(EndingError::NoResult(place)), "{issuer}");
        assert_eq!(run.plan, before, "{issuer}");
    }
}

/// What a step does with the result of a `restart` issued by `x` in the root frame.
struct Chains {
    /// The target of the `restart` that each outcome of `x` issues.
    outcomes: &'static [(&'static str, &'static str)],
    /// The target of the `restart` in `x`'s handler of `failed`.
    failed: Option<&'static str>,
    /// The target of the `restart` in `x`'s handler of `cannot_proceed`.
    cannot_proceed: Option<&'static str>,
    /// The target of the `restart` in the `exceeded` chain of each guarded call; `None` for a
    /// chain that stops.
    exceeded: &'static [(&'static str, Option<&'static str>)],
}

/// Drives `run` from the end `first` of `x` as the contracts say, and gives what happened.
/// Each `restart` of the run is issued by `x`, so a `restart` in an `exceeded` chain keeps its
/// issuer. It fails when more than eight transfers follow.
fn drive(run: &mut Run<'_>, first: &ResultEnd, chains: &Chains) -> Vec<String> {
    let mut next = match first {
        ResultEnd::Outcome(o) => chains
            .outcomes
            .iter()
            .find(|(key, _)| *key == o.name().as_str())
            .map(|(_, target)| *target),
        ResultEnd::Status {
            status: StatusKey::Failed,
            ..
        } => chains.failed,
        ResultEnd::Status { .. } => chains.cannot_proceed,
        other => panic!("{other:?}"),
    };
    let mut trace = Vec::new();
    let mut started = BTreeSet::new();
    for _ in 0..8 {
        let Some(target) = next else {
            trace.push("passed up".to_owned());
            return trace;
        };
        match run.restart("root", target, &at("x")).unwrap() {
            Restarted::Ahead => {
                trace.push("ahead".to_owned());
                return trace;
            }
            Restarted::Cancelled { guarded, .. } => {
                assert!(started.insert(guarded.clone()), "{guarded} ran twice");
                trace.push(format!("exceeded {guarded}"));
                let chain = chains.exceeded.iter().find(|(g, _)| *g == guarded.as_str());
                next = chain.unwrap().1;
                if next.is_none() {
                    trace.push("stop".to_owned());
                    return trace;
                }
            }
            Restarted::Refused(RefusedTo::Handler) => {
                trace.push("handler".to_owned());
                next = chains.failed;
            }
            Restarted::Refused(RefusedTo::Up) => {
                trace.push("up".to_owned());
                return trace;
            }
            Restarted::Refused(RefusedTo::CallList) => {
                trace.push("call list".to_owned());
                return trace;
            }
        }
    }
    panic!("the driver does not end: {trace:?}");
}

/// The call list `z`, `land`, `a` and `x`: `x` restarts `a` on `bad`, and `z` from its
/// handlers, and `a`'s `exceeded` chain restarts `z`. `x` has a `before` hook `h`.
fn f3() -> CompiledProgram {
    program(
        json!({}),
        json!([
            { "call": "w", "as": "z", "rounds": [{ "from": "x", "max": 1, "exceeded": ["stop"] }] },
            { "call": "w", "as": "land" },
            { "call": "w", "as": "a", "rounds": [
                { "from": "x", "max": 2, "exceeded": [{ "restart": "z" }] },
            ] },
            { "call": "w", "as": "x",
              "before": [{ "call": "w", "as": "h" }],
              "outcome": { "bad": [{ "restart": "a" }] },
              "on_status": {
                  "failed": [{ "restart": "z" }],
                  "cannot_proceed": [{ "restart": "z" }],
              } },
        ]),
    )
}

/// [`f3`] with `x`'s `bad` restarting `z` as its `failed` does.
fn f9() -> CompiledProgram {
    program(
        json!({}),
        json!([
            { "call": "w", "as": "z", "rounds": [{ "from": "x", "max": 1, "exceeded": ["stop"] }] },
            { "call": "w", "as": "land" },
            { "call": "w", "as": "x",
              "outcome": { "bad": [{ "restart": "z" }] },
              "on_status": { "failed": [{ "restart": "z" }] } },
        ]),
    )
}

fn merged_at_land(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.ended("root", &at("land"), outcome("done"), &[])
        .merged();
    run
}

#[test]
fn a_refused_restart_is_handled_at_most_once() {
    let program = f3();
    let chains = Chains {
        outcomes: &[("bad", "a")],
        failed: Some("z"),
        cannot_proceed: Some("z"),
        exceeded: &[("a", Some("z")), ("z", None)],
    };
    let cases: [(ResultEnd, u32, &[&str]); 6] = [
        (outcome("bad"), 1, &["ahead"]),
        (outcome("bad"), 2, &["exceeded a", "call list"]),
        (status(StatusKey::Failed), 1, &["up"]),
        (status(StatusKey::Failed), 2, &["up"]),
        (status(StatusKey::CannotProceed), 1, &["handler", "up"]),
        (status(StatusKey::CannotProceed), 2, &["handler", "up"]),
    ];
    for (first, count, expected) in cases {
        let mut run = merged_at_land(&program);
        run.count("root", "a", "x", count)
            .ended("root", &at("x"), first.clone(), &[]);
        let trace = drive(&mut run, &first, &chains);
        assert_eq!(trace, expected, "{first:?} with the counter at {count}");
    }

    // A hook's `cannot_proceed` is the first status of its call site.
    let mut run = merged_at_land(&program);
    let hook = below(&at("x"), PlaceChain::SiteBefore);
    run.ended("root", &hook, status(StatusKey::CannotProceed), &[])
        .ended("root", &at("x"), status(StatusKey::CannotProceed), &[]);
    let trace = drive(&mut run, &status(StatusKey::CannotProceed), &chains);
    assert_eq!(trace, ["handler", "up"]);

    // Only the `failed` result decides, and a late one does not count.
    let program = f9();
    let chains = Chains {
        outcomes: &[("bad", "z")],
        failed: Some("z"),
        cannot_proceed: None,
        exceeded: &[("z", None)],
    };
    let mut failed = merged_at_land(&program);
    failed.ended("root", &at("x"), status(StatusKey::Failed), &[]);
    for mut run in [failed.clone(), failed.with_last_result_planned()] {
        let trace = drive(&mut run, &status(StatusKey::Failed), &chains);
        assert_eq!(trace, ["up"]);
    }
    let mut late = merged_at_land(&program);
    late.ended("root", &at("x"), status(StatusKey::Failed), &[])
        .late()
        .ended("root", &at("x"), outcome("bad"), &[]);
    let trace = drive(&mut late, &outcome("bad"), &chains);
    assert_eq!(trace, ["handler", "up"]);
}

/// The call list `z`, `land`, `y`, `a` and `x`. `x` restarts `a` on `bad`. `a`'s `exceeded`
/// chain calls `g`, whose `before` hook `h` restarts `y` on `again` and from its `failed`
/// handler, and `z` on `first`, and whose `failed` handler asks a person, who can `do_step`.
/// `y`'s `exceeded` chain restarts `z`.
fn f8() -> CompiledProgram {
    let h = json!({
        "call": "w", "as": "h",
        "outcome": { "again": [{ "restart": "y" }], "first": [{ "restart": "z" }] },
        "on_status": { "failed": [{ "restart": "y" }] },
    });
    let g = json!({
        "call": "w", "as": "g",
        "before": [h],
        "on_status": { "failed": [{ "call": "ask", "outcome": { "continue": ["do_step"] } }] },
    });
    program(
        json!({}),
        json!([
            { "call": "w", "as": "z", "rounds": [{ "from": "x", "max": 1, "exceeded": ["stop"] }] },
            { "call": "w", "as": "land" },
            { "call": "w", "as": "y", "rounds": [
                { "from": "x", "max": 1, "exceeded": [{ "restart": "z" }] },
            ] },
            { "call": "w", "as": "a", "rounds": [{ "from": "x", "max": 1, "exceeded": [g] }] },
            { "call": "w", "as": "x", "outcome": { "bad": [{ "restart": "a" }] } },
        ]),
    )
}

/// `a`'s `exceeded` chain asks a person, whose timeout restarts `timeout_target`, and `y`'s
/// `exceeded` chain calls `remind` and restarts `z`. When the timeout restarts another call than
/// `y`, `x`'s `again` restarts `y`, so that the loader finds `y`'s `exceeded` chain reached.
fn f10(timeout_target: &str) -> CompiledProgram {
    let mut x = json!({ "call": "w", "as": "x", "outcome": { "bad": [{ "restart": "a" }] } });
    if timeout_target != "y" {
        x["outcome"]["again"] = json!([{ "restart": "y" }]);
    }
    let ask = json!({
        "call": "ask",
        "outcome": { "continue": ["do_step"] },
        "timeouts": [{ "after": "2d", "then": [{ "restart": timeout_target }] }],
    });
    program(
        json!({}),
        json!([
            { "call": "w", "as": "z", "rounds": [{ "from": "x", "max": 1, "exceeded": ["stop"] }] },
            { "call": "w", "as": "land" },
            { "call": "w", "as": "y", "rounds": [{ "from": "x", "max": 1, "exceeded": [
                { "call": "w", "as": "remind" },
                { "restart": "z" },
            ] }] },
            { "call": "w", "as": "a", "rounds": [{ "from": "x", "max": 1, "exceeded": [ask] }] },
            x,
        ]),
    )
}

/// A run of `program` whose loops `(a, x)` and `(y, x)` are at their `max`, `land` has merged,
/// and `x`'s `bad` has had its `restart` of `a` cancelled.
fn exhausted(program: &CompiledProgram) -> Run<'_> {
    let mut run = merged_at_land(program);
    run.count("root", "a", "x", 1)
        .count("root", "y", "x", 1)
        .ended("root", &at("x"), outcome("bad"), &[])
        .hold("root", &at("x"), "a");
    run
}

fn held_by(run: &Run<'_>) -> (CallPlace, Name) {
    let hold = run.state_of("root").hold.clone().unwrap();
    (hold.issuer, hold.guarded)
}

#[test]
fn a_refusal_below_a_hook_or_a_timeout_keeps_the_hold_a_do_step_needs() {
    let program = f8();
    let g = below(&at("x"), exceeded("a"));
    let h = below(&g, PlaceChain::SiteBefore);
    let cancelled_y = Restarted::Cancelled {
        guarded: name("y"),
        rounds: 0,
    };

    // `h` ends with `again`, and then `h` fails and its handler restarts `y`.
    for end in [outcome("again"), status(StatusKey::Failed)] {
        let mut run = exhausted(&program);
        run.ended("root", &h, end.clone(), &[]);
        assert_eq!(
            run.restart("root", "y", &h).unwrap(),
            cancelled_y,
            "{end:?}"
        );
        assert_eq!(held_by(&run), (h.clone(), name("y")), "{end:?}");
        let refused = run.restart("root", "z", &h).unwrap();
        assert_eq!(refused, Restarted::Refused(RefusedTo::CallList), "{end:?}");
    }

    // `h` restarts `z` itself: its handler, then on to `g`, and the hold stays for `ask`.
    let mut run = exhausted(&program);
    run.ended("root", &h, outcome("first"), &[]);
    let first = run.restart("root", "z", &h).unwrap();
    assert_eq!(first, Restarted::Refused(RefusedTo::Handler));
    let second = run.restart("root", "z", &h).unwrap();
    assert_eq!(second, Restarted::Refused(RefusedTo::Up));
    assert_eq!(held_by(&run), (at("x"), name("a")));
    let list = program
        .frame(&program.root_frame(&name("p")).unwrap())
        .unwrap();
    let next = run.state_of("root").end_exceeded(list, ExceededEnd::DoStep);
    let next = next.unwrap();
    assert_eq!((next.position, next.pass()), (3, 2));

    // The timeout of `ask` restarts `y`, which is cancelled, and ends the wait.
    let program = f10("y");
    let ask = below(&at("x"), exceeded("a"));
    let mut run = exhausted(&program);
    run.call("ask", "root", &ask, &[]).resource(
        "assigned",
        "assign",
        Owner::Interaction(job("ask")),
    );
    assert_eq!(run.restart("root", "y", &ask).unwrap(), cancelled_y);
    assert_eq!(held_by(&run), (ask.clone(), name("y")));
    run.rules(|rules, plan| rules.end_job(plan, &job("ask"), DeletionReason::Deadline))
        .unwrap();
    let deadline = BTreeMap::from([("ask".to_owned(), DeletionReason::Deadline)]);
    assert_eq!(run.deletions(), deadline);
    assert_eq!(run.owner("assigned"), in_frame("root"));
    assert_eq!(held_by(&run), (ask.clone(), name("y")));
    let refused = run.restart("root", "z", &ask).unwrap();
    assert_eq!(refused, Restarted::Refused(RefusedTo::CallList));

    // The timeout restarts `z`, which crosses the merge.
    let program = f10("z");
    let mut run = exhausted(&program);
    run.call("ask", "root", &ask, &[]).resource(
        "assigned",
        "assign",
        Owner::Interaction(job("ask")),
    );
    let refused = run.restart("root", "z", &ask).unwrap();
    assert_eq!(refused, Restarted::Refused(RefusedTo::Handler));
    run.rules(|rules, plan| rules.end_job(plan, &job("ask"), DeletionReason::Deadline))
        .unwrap();
    assert_eq!(run.deletions(), deadline);
    assert_eq!(run.owner("assigned"), in_frame("root"));
}

// ── Late jobs ────────────────────────────────────────────────────────────────────────────────

/// Who owns what a late job made, or why no one does.
type LateOwner = Result<Owner<FrameId, JobRef>, EndingError>;

#[test]
fn a_late_job_s_work_goes_where_its_frame_s_resources_went() {
    let program = nested();
    let base = run_of_nested(&program);
    let owner = |run: &Run<'_>, effect: &str| {
        let endings = Endings {
            program: run.program,
            state: &run.state,
            finished: None,
        };
        endings.late_owner(&run.plan, &frame("i"), effect)
    };
    let heir = Closing {
        ending: RunEnding::Failed,
        heir: Some(Owner::Interaction(job("escalation"))),
        worktree_lost: false,
    };

    let mut cases: Vec<(&str, Run<'_>, LateOwner)> = Vec::new();
    cases.push(("active", base.clone(), Ok(in_frame("i"))));
    let mut run = base.clone();
    run.status("i", FrameStatus::Abandoned).state.closing = Some(heir.clone());
    cases.push(("abandoned", run, Ok(in_frame("i"))));
    let mut run = base.clone();
    run.plan.frame_states.push((
        frame("i"),
        FrameState {
            status: FrameStatus::Left,
            ..FrameState::entered()
        },
    ));
    cases.push(("left in the plan", run, Ok(in_frame("o"))));
    let mut run = base.clone();
    run.status("i", FrameStatus::Left)
        .status("o", FrameStatus::Left);
    cases.push(("left twice", run, Ok(in_frame("root"))));
    let mut run = base.clone();
    run.status("i", FrameStatus::Left)
        .status("o", FrameStatus::Abandoned);
    cases.push(("left to an abandoned parent", run, Ok(in_frame("o"))));
    let mut all_left = base.clone();
    for id in ["i", "o", "root"] {
        all_left.status(id, FrameStatus::Left);
    }
    cases.push((
        "left without an heir",
        all_left.clone(),
        Err(EndingError::NoHeir(frame("i"))),
    ));
    let mut run = all_left.clone();
    run.state.closing = Some(heir.clone());
    let escalation = Owner::Interaction(JobRef::Live(job("escalation")));
    cases.push(("an heir in the state", run.clone(), Ok(escalation)));
    run.plan.closing = Some(Closing {
        ending: RunEnding::Exit(Outcome::parse("done").unwrap()),
        heir: Some(Owner::WorkItem),
        worktree_lost: false,
    });
    cases.push(("an heir in the plan", run, Ok(Owner::WorkItem)));

    for (case, run, expected) in cases {
        assert_eq!(owner(&run, "open_draft_pr"), expected, "{case}");
        assert_eq!(owner(&run, "assign"), Ok(in_frame("i")), "{case}");
    }
}

// ── Refusals ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn a_refusing_rule_changes_nothing() {
    let program = jobs();
    let mut run = run_of_jobs(&program);
    run.ended("f", &at("e"), outcome("again"), &[]);
    // The plan already holds a change of its own.
    run.rules(|rules, plan| rules.end_job(plan, &job("agent"), DeletionReason::Withdrawn))
        .unwrap();
    let mut planned = run.clone();
    planned.plan.jobs.push(NewJob {
        work: PlannedWork::Call {
            frame: stored("f"),
            place: CallPlace { pass: 2, ..at("a") },
            bindings: Bound::default(),
            executor: Executor::Runner,
            worktree: true,
            assessment: false,
            timeouts: Vec::new(),
            timeout: None,
            wait: None,
        },
        attempts: 0,
    });
    let mut left = run.clone();
    left.status("f", FrameStatus::Left);

    let none: &[RevisionRef] = &[];
    let unknown = transfer("nowhere", &at("e"));
    type Rule = Box<dyn Fn(Endings<'_>, &mut Plan) -> Result<(), EndingError>>;
    let cases: Vec<(&str, &Run<'_>, Rule, EndingError)> = vec![
        (
            "an unknown frame",
            &run,
            Box::new(|rules, plan| rules.abandon(plan, &stored("nowhere"))),
            EndingError::View(mintswarm_domain::engine::ViewError::UnknownFrame(stored(
                "nowhere",
            ))),
        ),
        (
            "an unknown site",
            &run,
            Box::new(move |rules, plan| {
                rules
                    .restart(plan, &stored("f"), &unknown, Some(none))
                    .map(drop)
            }),
            EndingError::Guard(GuardError::UnknownSite(name("nowhere"))),
        ),
        (
            "a frame that has left",
            &left,
            Box::new(|rules, plan| rules.abandon(plan, &stored("f"))),
            EndingError::Ended(stored("f")),
        ),
        (
            "a root frame",
            &run,
            Box::new(|rules, plan| rules.leave(plan, &stored("root"))),
            EndingError::Root(stored("root")),
        ),
        (
            "an unknown job",
            &run,
            Box::new(|rules, plan| rules.end_job(plan, &job("nowhere"), DeletionReason::Withdrawn)),
            EndingError::UnknownJob(job("nowhere")),
        ),
        (
            "a planned call",
            &planned,
            Box::new(|rules, plan| rules.abandon(plan, &stored("root"))),
            EndingError::PlannedCall(stored("f")),
        ),
    ];
    for (case, run, rule, expected) in cases {
        let mut after = run.plan.clone();
        let endings = Endings {
            program: run.program,
            state: &run.state,
            finished: run.finished.as_ref(),
        };
        assert_eq!(rule(endings, &mut after), Err(expected), "{case}");
        assert_eq!(after, run.plan, "{case}");
    }

    // The two refusals of the other tests, from a plan that holds a change.
    let mut all_left = run.clone();
    for id in ["f", "root"] {
        all_left.status(id, FrameStatus::Left);
    }
    let endings = Endings {
        program: all_left.program,
        state: &all_left.state,
        finished: None,
    };
    let late = endings.late_owner(&all_left.plan, &frame("f"), "open_draft_pr");
    assert_eq!(late, Err(EndingError::NoHeir(frame("f"))));

    let program = barrier();
    let mut run = merged_run(&program, |_| {});
    run.state.results.pop();
    run.rules(|rules, plan| rules.leave(plan, &stored("t")))
        .unwrap();
    let before = run.plan.clone();
    let transfer = transfer("a", &at("b"));
    let refused = run.rules(|rules, plan| rules.restart(plan, &stored("root"), &transfer, None));
    assert_eq!(refused, Err(EndingError::NoResult(at("b"))));
    assert_eq!(run.plan, before);
}
