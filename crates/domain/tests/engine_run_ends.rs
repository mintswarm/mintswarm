//! How a run ends: a root exit, a hand-over to an escalation after `[escalate, stop]` or for a
//! status that nothing catches, a `stop` without an `escalate`, a `rematch`, and the closing rule.
//!
//! Each test compiles a small definition, so the loader has accepted it, and builds the run's
//! state by hand, as `engine_frame_ends.rs` does. A revision is told by its sha256, which the
//! tests write as a label such as `v1`.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::engine::{
    Bound, Cause, Closing, DeletionReason, EdgeEnd, EdgeReason, EndingError, Endings, EnteredBy,
    Frame, FrameRef, FrameState, FrameStatus, InteractionKind, JobRef, LiveJob, LiveWork, NewEdge,
    NewJob, Owner, PayloadChange, Plan, PlannedWork, RecordedResult, ReportedFact, Resource,
    ResultEnd, Revision, RevisionKey, RunEnding, RunState, Validity,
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

/// `outer` calls `inner`, which calls `w`, then `leaf`, a sequence of `w`, then `undoable`, whose
/// rewind calls `leaf`.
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

/// `body` holds every kind of call job: agent and built-in calls, a human call and the call
/// `undoable`, whose rewind calls `hum` and `w`.
fn jobs() -> CompiledProgram {
    program(
        json!({
            "undoable": agent(json!({ "rewind": [{ "call": "hum" }, { "call": "w" }] })),
            "body": sequence(json!([
                { "call": "w", "as": "a" },
                { "call": "push" },
                { "call": "w", "as": "s" },
                { "call": "w", "as": "l" },
                { "call": "hum", "as": "h" },
                { "call": "undoable", "as": "u" },
                { "call": "w", "as": "b1" },
                { "call": "w", "as": "b2" },
                { "call": "w", "as": "b3" },
                { "call": "w", "as": "e" },
            ])),
        }),
        json!([{ "call": "body" }]),
    )
}

/// `w` and then `ask`, which waits for a person.
fn people() -> CompiledProgram {
    program(
        json!({}),
        json!([{ "call": "w", "as": "x" }, { "call": "ask" }]),
    )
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

const REWIND: PlaceChain = PlaceChain::Rewind { run: 1 };

fn frame(id: &str) -> FrameId {
    FrameId(id.to_owned())
}

fn job(id: &str) -> JobId {
    JobId(id.to_owned())
}

fn in_frame(id: &str) -> Owner<FrameId, JobRef> {
    Owner::Frame(frame(id))
}

fn live_owner(id: &str) -> Owner<FrameId, JobRef> {
    Owner::Interaction(JobRef::Live(job(id)))
}

fn new_owner(index: usize) -> Owner<FrameId, JobRef> {
    Owner::Interaction(JobRef::New(index))
}

const ESCALATION: LiveWork = LiveWork::Interaction(Some(InteractionKind::Escalation));

/// The edge by which the job the plan inserts at `index` blocks `release`.
fn into_release(index: usize, reason: EdgeReason) -> NewEdge {
    NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::New(index)),
        reason,
    }
}

fn new_job(work: PlannedWork) -> NewJob {
    NewJob { work, attempts: 0 }
}

fn escalation(cause: Cause) -> NewJob {
    new_job(PlannedWork::Escalation { cause: Some(cause) })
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

    fn exit_root(&mut self, with: &str) -> bool {
        let with = outcome(with);
        self.rules(|rules, plan| rules.exit_root(plan, &with))
            .unwrap()
    }

    fn hand_over(&mut self, escalation: &str) -> bool {
        let escalation = job(escalation);
        self.rules(|rules, plan| rules.hand_over(plan, &escalation))
            .unwrap()
    }

    fn uncaught(&mut self, status: StatusKey) -> bool {
        self.rules(|rules, plan| rules.escalate_uncaught(plan, status))
            .unwrap()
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

    /// The call at `place` in the frame `id` ended with `done`, reporting `facts`.
    fn ended(&mut self, id: &str, place: &CallPlace, facts: Vec<ReportedFact>) -> &mut Self {
        self.state.results.push(RecordedResult {
            frame: frame(id),
            place: place.clone(),
            path: CallPath(vec![place.site.clone()]),
            end: ResultEnd::Outcome(outcome("done")),
            read: Vec::new(),
            produced: Vec::new(),
            made: Vec::new(),
            facts,
            late: false,
        });
        self
    }

    /// The call at `place` in the frame `id` ended with `done`, having made the stored resources
    /// `made`.
    fn made_by(&mut self, id: &str, place: &CallPlace, made: &[&str]) -> &mut Self {
        let path = self.path(id, place);
        self.state.results.push(RecordedResult {
            frame: frame(id),
            place: place.clone(),
            path,
            end: ResultEnd::Outcome(outcome("done")),
            read: Vec::new(),
            produced: Vec::new(),
            made: made
                .iter()
                .map(|made| ResourceId((*made).to_owned()))
                .collect(),
            facts: Vec::new(),
            late: false,
        });
        self
    }

    /// The status of the frame `id`, the plan's when the plan changes it.
    fn status_of(&self, id: &str) -> FrameStatus {
        let changed = self
            .plan
            .frame_states
            .iter()
            .rfind(|(of, _)| *of == frame(id));
        match changed {
            Some((_, state)) => state.status,
            None => {
                let stored = self.state.frames.iter().find(|f| f.id == frame(id));
                stored.unwrap().state.status
            }
        }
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
        let revision = self.state.revisions.iter().find(|r| r.sha256.0 == sha);
        let revision = revision.unwrap();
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

    /// Whether the plan abandons any frame.
    fn abandons(&self) -> bool {
        let states = self.plan.frame_states.iter();
        states
            .map(|(_, state)| state.status)
            .any(|status| status == FrameStatus::Abandoned)
    }
}

fn withdrawn(jobs: &[&str]) -> BTreeMap<String, DeletionReason> {
    let jobs = jobs.iter();
    jobs.map(|job| ((*job).to_owned(), DeletionReason::Withdrawn))
        .collect()
}

/// A run of [`nested`] in `outer`'s frame `o` and `inner`'s frame `i`, both active.
fn run_of_nested(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.enter("o", "root", &at("outer"))
        .enter("i", "o", &at("inner"));
    run
}

// ── Root exit ────────────────────────────────────────────────────────────────────────────────

#[test]
fn a_root_exit_hands_the_root_frames_resources_to_the_work_item() {
    let program = nested();
    let mut run = Run::new(&program);
    run.resource("tickets", "file_tickets", Owner::Frame(frame("root")))
        .resource("assigned", "assign", Owner::Frame(frame("root")))
        .made("root", &at("outer"), "v1");

    let closed = run.exit_root("done");

    assert_eq!(run.owner("tickets"), Owner::WorkItem);
    assert_eq!(run.owner("assigned"), in_frame("root"));
    assert_eq!(run.status_of("root"), FrameStatus::Left);
    assert_eq!(run.validity("v1"), Validity::Valid);
    assert!(run.plan.validities.is_empty());
    assert!(!run.abandons());
    assert!(run.plan.jobs.is_empty());
    assert!(run.plan.deletions.is_empty());
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Exit(outcome("done")),
            heir: Some(Owner::WorkItem),
            worktree_lost: false,
        })
    );
    // The assignment is due for release, so the run stays closing.
    assert!(!closed);
    assert_eq!(run.plan.closed, None);
}

#[test]
fn a_root_exit_settles_the_inner_frames_and_ends_the_roots_calls() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.call("outer", "root", &at("outer"), &[])
        .resource("draft", "open_draft_pr", Owner::Frame(frame("i")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("root")));

    let closed = run.exit_root("done");

    assert_eq!(run.status_of("root"), FrameStatus::Left);
    for id in ["o", "i"] {
        assert_eq!(run.status_of(id), FrameStatus::Abandoned, "{id}");
    }
    assert_eq!(run.deletions(), withdrawn(&["outer"]));
    assert_eq!(run.owner("draft"), in_frame("i"));
    assert_eq!(run.owner("tickets"), Owner::WorkItem);
    // The abandoned frame's PR is still to be undone, so the run stays closing.
    assert!(!closed);
    assert_eq!(run.plan.closed, None);
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Exit(outcome("done")),
            heir: Some(Owner::WorkItem),
            worktree_lost: false,
        })
    );
}

#[test]
fn a_root_exit_awaits_an_open_draft_pr_once() {
    let program = nested();
    let mut first = Run::new(&program);
    first.resource("pr", "open_draft_pr", Owner::Frame(frame("root")));
    assert!(first.exit_root("checks_failed"));
    assert_eq!(first.owner("pr"), Owner::WorkItem);
    assert_eq!(first.plan.jobs, [new_job(PlannedWork::AwaitMerged)]);
    assert_eq!(first.plan.edges, [into_release(0, EdgeReason::Pipeline)]);
    assert_eq!(
        first.plan.closed,
        Some(RunEnding::Exit(outcome("checks_failed")))
    );

    // A later run of the item exits for the same PR, which the work item owns already, while the
    // first exit's wait is live.
    let mut second = Run::new(&program);
    second
        .resource("pr", "open_draft_pr", Owner::WorkItem)
        .live("await", false, LiveWork::AwaitMerged, &[]);
    assert!(second.exit_root("checks_failed"));
    assert!(second.plan.jobs.is_empty());
    assert!(second.plan.edges.is_empty());

    // Without the live wait, the PR the item owns is waited for.
    let mut owned = Run::new(&program);
    owned.resource("pr", "open_draft_pr", Owner::WorkItem);
    owned.exit_root("checks_failed");
    assert_eq!(owned.plan.jobs, [new_job(PlannedWork::AwaitMerged)]);
}

#[test]
fn a_root_exit_after_a_merge_awaits_nothing() {
    let program = nested();
    let mut run = Run::new(&program);
    run.resource("pr", "open_draft_pr", Owner::Frame(frame("root")))
        .ended("root", &at("outer"), vec![ReportedFact::MergeCommitted]);
    assert!(run.exit_root("done"));
    assert_eq!(run.owner("pr"), Owner::WorkItem);
    assert!(run.plan.jobs.is_empty());
    assert!(run.plan.edges.is_empty());
}

#[test]
fn a_root_exit_awaits_no_glossary_pr() {
    let program = nested();
    let mut run = Run::new(&program);
    run.resource("glossary", "propose_glossary", Owner::Frame(frame("root")));
    assert!(run.exit_root("done"));
    assert_eq!(run.owner("glossary"), Owner::WorkItem);
    assert!(run.plan.jobs.is_empty());
}

// ── Hand-over ────────────────────────────────────────────────────────────────────────────────

#[test]
fn an_uncaught_status_hands_everything_to_the_engines_escalation() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.resource("draft", "open_draft_pr", Owner::Frame(frame("i")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("o")))
        .resource("pr", "open_draft_pr", Owner::WorkItem)
        .made("i", &at("w"), "v1");

    let closed = run.uncaught(StatusKey::Failed);

    for id in ["root", "o", "i"] {
        assert_eq!(run.status_of(id), FrameStatus::Left, "{id}");
    }
    assert!(!run.abandons());
    assert_eq!(
        run.plan.jobs,
        [escalation(Cause::Uncaught {
            status: StatusKey::Failed
        })]
    );
    assert_eq!(run.plan.edges, [into_release(0, EdgeReason::Interaction)]);
    for id in ["draft", "tickets", "pr"] {
        assert_eq!(run.owner(id), new_owner(0), "{id}");
    }
    assert_eq!(run.validity("v1"), Validity::Invalidated);
    assert!(closed);
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(new_owner(0)),
            worktree_lost: false,
        })
    );
    assert_eq!(run.plan.closed, Some(RunEnding::Failed));
}

#[test]
fn a_stop_gives_a_left_frames_draft_pr_to_the_open_escalation() {
    let program = nested();
    let mut run = run_of_nested(&program);
    // A status left `i`, which stays active while the chain escalates and stops.
    run.resource("draft", "open_draft_pr", Owner::Frame(frame("i")))
        .live("escalation", false, ESCALATION, &[]);

    run.hand_over("escalation");

    assert_eq!(run.owner("draft"), live_owner("escalation"));
    assert_eq!(run.status_of("i"), FrameStatus::Left);
    assert!(run.plan.jobs.is_empty());
    assert!(!run.abandons());
}

#[test]
fn a_stop_after_an_escalate_hands_everything_over_and_fails() {
    let program = nested();
    let mut run = run_of_nested(&program);
    // `x`, which `leaf` entered, was abandoned by an earlier restart, and its rewind has not
    // started.
    run.enter("x", "i", &at("leaf"))
        .status("x", FrameStatus::Abandoned)
        .resource("draft", "open_draft_pr", Owner::Frame(frame("i")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("root")))
        .resource("pr", "open_draft_pr", Owner::WorkItem)
        .resource("pending", "file_tickets", Owner::Frame(frame("x")))
        .resource("assigned", "assign", Owner::Frame(frame("i")))
        .live("escalation", false, ESCALATION, &[]);

    let closed = run.hand_over("escalation");

    for id in ["draft", "tickets", "pr", "pending"] {
        assert_eq!(run.owner(id), live_owner("escalation"), "{id}");
    }
    assert_eq!(run.owner("assigned"), in_frame("i"));
    assert!(!run.abandons());
    assert_eq!(run.status_of("x"), FrameStatus::Abandoned);
    assert!(run.plan.jobs.is_empty());
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(live_owner("escalation")),
            worktree_lost: false,
        })
    );
    // The assignment is due for release, so the run stays closing.
    assert!(!closed);
    assert_eq!(run.plan.closed, None);
}

/// `body` calls `undoable`, whose rewind calls `w`, then `w` as `other` and an `assign`.
fn undo() -> CompiledProgram {
    program(
        json!({
            "undoable": agent(json!({ "rewind": [{ "call": "w" }] })),
            "body": sequence(json!([
                { "call": "undoable" },
                { "call": "w", "as": "other" },
                { "call": "assign", "params": { "reason": "review" } },
            ])),
        }),
        json!([{ "call": "body" }]),
    )
}

/// A run of `undo` whose `body` frame, `b`, is abandoned. One invocation of `undoable` made
/// `older` and `newer`, `other` made `third`, and the `assign` made `assigned`; the frame owns
/// them all.
fn run_of_undo(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program);
    run.enter("b", "root", &at("body"))
        .status("b", FrameStatus::Abandoned)
        .resource("older", "file_tickets", Owner::Frame(frame("b")))
        .resource("newer", "open_draft_pr", Owner::Frame(frame("b")))
        .resource("third", "open_draft_pr", Owner::Frame(frame("b")))
        .resource("assigned", "assign", Owner::Frame(frame("b")))
        .made_by("b", &at("undoable"), &["older", "newer"])
        .made_by("b", &at("other"), &["third"])
        .made_by("b", &at("assign"), &["assigned"])
        .live("escalation", false, ESCALATION, &[]);
    run
}

#[test]
fn a_hand_over_keeps_the_running_rewinds_resources() {
    let program = undo();

    // Both resources of the invocation whose chain runs stay with it.
    let mut run = run_of_undo(&program);
    run.call("rewinding", "b", &nth(&at("undoable"), REWIND, 0), &[]);
    let closed = run.hand_over("escalation");
    assert_eq!(run.owner("older"), in_frame("b"));
    assert_eq!(run.owner("newer"), in_frame("b"));
    assert_eq!(run.owner("third"), live_owner("escalation"));
    assert_eq!(run.owner("assigned"), in_frame("b"));
    assert!(run.plan.deletions.is_empty());
    assert!(!closed);

    // A live assignment release is no running rewind, and withholds nothing.
    let mut releasing = run_of_undo(&program);
    releasing.call("release", "b", &nth(&at("assign"), REWIND, 0), &[]);
    releasing.hand_over("escalation");
    for id in ["older", "newer", "third"] {
        assert_eq!(releasing.owner(id), live_owner("escalation"), "{id}");
    }
    assert_eq!(releasing.owner("assigned"), in_frame("b"));

    // Without a running rewind, all but the assignment go.
    let mut idle = run_of_undo(&program);
    idle.hand_over("escalation");
    for id in ["older", "newer", "third"] {
        assert_eq!(idle.owner(id), live_owner("escalation"), "{id}");
    }

    // The rewind's job is the finished one, so no rewind is running, and all but the assignment
    // go.
    let mut ended = run_of_undo(&program);
    ended.call("rewinding", "b", &nth(&at("undoable"), REWIND, 0), &[]);
    ended.finished = Some(job("rewinding"));
    ended.hand_over("escalation");
    for id in ["older", "newer", "third"] {
        assert_eq!(ended.owner(id), live_owner("escalation"), "{id}");
    }
}

#[test]
fn a_hand_over_deletes_only_unleased_call_jobs() {
    let program = jobs();
    let mut run = Run::new(&program);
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

    run.hand_over("escalation");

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
    assert_eq!(run.deletions(), expected);
    assert_eq!(run.marked_late(), ["leased"]);
    assert!(run.plan.jobs.is_empty());
}

#[test]
fn a_deleted_human_calls_assignment_stays_with_its_frame() {
    let program = people();
    let mut run = Run::new(&program);
    run.call("ask", "root", &at("ask"), &[])
        .resource("assigned", "assign", Owner::Interaction(job("ask")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("root")))
        .live("escalation", false, ESCALATION, &[]);

    run.hand_over("escalation");

    assert_eq!(run.deletions(), withdrawn(&["ask"]));
    assert_eq!(run.owner("assigned"), in_frame("root"));
    assert_eq!(run.owner("tickets"), live_owner("escalation"));
}

#[test]
fn a_stop_after_an_answered_escalation_raises_a_new_one() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.resource("draft", "open_draft_pr", Owner::Frame(frame("i")))
        .resource("tickets", "file_tickets", Owner::Frame(frame("root")))
        .resource("pr", "open_draft_pr", Owner::WorkItem);

    let closed = run.hand_over("answered");

    assert_eq!(
        run.plan.jobs,
        [escalation(Cause::HandedOver {
            answered: job("answered")
        })]
    );
    assert_eq!(run.plan.edges, [into_release(0, EdgeReason::Interaction)]);
    for id in ["draft", "tickets", "pr"] {
        assert_eq!(run.owner(id), new_owner(0), "{id}");
    }
    assert!(!run.abandons());
    assert!(closed);
    assert_eq!(run.plan.closed, Some(RunEnding::Failed));
}

// ── Stop and rematch ─────────────────────────────────────────────────────────────────────────

#[test]
fn a_rematch_with_nothing_to_undo_closes_and_pins_again() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.resource("pr", "open_draft_pr", Owner::WorkItem).live(
        "prepare",
        false,
        LiveWork::Prepare,
        &[],
    );

    let closed = run.rules(|rules, plan| rules.rematch(plan)).unwrap();

    assert!(closed);
    for id in ["root", "o", "i"] {
        assert_eq!(run.status_of(id), FrameStatus::Abandoned, "{id}");
    }
    assert_eq!(run.owner("pr"), Owner::WorkItem);
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Rematched,
            heir: None,
            worktree_lost: false,
        })
    );
    assert_eq!(run.plan.closed, Some(RunEnding::Rematched));
    assert!(run.plan.clear_pins);
    assert_eq!(run.deletions(), withdrawn(&["prepare"]));
    assert_eq!(
        run.plan.jobs,
        [
            new_job(PlannedWork::Pin {
                rematched: Some(RunId("run".to_owned())),
            }),
            new_job(PlannedWork::Prepare { head: None }),
        ]
    );
    assert_eq!(
        run.plan.edges,
        [
            NewEdge {
                blocked: EdgeEnd::Job(JobRef::New(1)),
                blocker: EdgeEnd::Job(JobRef::New(0)),
                reason: EdgeReason::Pipeline,
            },
            into_release(0, EdgeReason::Pipeline),
            into_release(1, EdgeReason::Pipeline),
        ]
    );
}

#[test]
fn a_rematch_with_something_to_undo_stays_open() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.resource("draft", "open_draft_pr", Owner::Frame(frame("i")));

    let closed = run.rules(|rules, plan| rules.rematch(plan)).unwrap();

    assert!(!closed);
    assert_eq!(run.owner("draft"), in_frame("i"));
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Rematched,
            heir: None,
            worktree_lost: false,
        })
    );
    assert_eq!(run.plan.closed, None);
    assert!(!run.plan.clear_pins);
    assert!(run.plan.jobs.is_empty());
}

// ── The table of endings ─────────────────────────────────────────────────────────────────────

/// Whether the plan leaves a blocker of `release`: an edge into it, or a live escalation it does
/// not delete.
fn blocks_release(run: &Run<'_>) -> bool {
    let edge = run.plan.edges.iter().any(|e| e.blocked == EdgeEnd::Release);
    let escalation = run.state.jobs.iter().any(|live| {
        live.work == ESCALATION && !run.plan.deletions.iter().any(|d| d.job == live.id)
    });
    edge || escalation
}

#[test]
fn each_ending_settles_the_table_outcome_and_leaves_a_release_blocker() {
    let program = nested();
    let base = run_of_nested(&program);

    let mut exit = Run::new(&program);
    exit.resource("pr", "open_draft_pr", Owner::Frame(frame("root")));
    exit.exit_root("checks_failed");
    assert_eq!(
        exit.plan.closed,
        Some(RunEnding::Exit(outcome("checks_failed")))
    );
    assert_eq!(exit.plan.jobs, [new_job(PlannedWork::AwaitMerged)]);
    assert!(blocks_release(&exit), "root exit");

    let mut handed = base.clone();
    handed.live("escalation", false, ESCALATION, &[]);
    handed.hand_over("escalation");
    assert_eq!(handed.plan.closed, Some(RunEnding::Failed));
    assert!(blocks_release(&handed), "hand-over");

    let mut answered = base.clone();
    answered.hand_over("answered");
    assert_eq!(answered.plan.closed, Some(RunEnding::Failed));
    assert!(blocks_release(&answered), "hand-over after an answer");

    let mut uncaught = base.clone();
    uncaught.uncaught(StatusKey::CannotProceed);
    assert_eq!(uncaught.plan.closed, Some(RunEnding::Failed));
    assert!(blocks_release(&uncaught), "uncaught status");

    let mut rematched = base.clone();
    rematched.rules(|rules, plan| rules.rematch(plan)).unwrap();
    assert_eq!(rematched.plan.closed, Some(RunEnding::Rematched));
    assert!(blocks_release(&rematched), "rematch");

    // A `stop` without an `escalate` with resources to undo, and a rematch with them, stay open
    // until the step's end phase has run their rewinds, and the stop's cancel path follows; only
    // their outcome is checked.
    let mut stopped = base.clone();
    stopped.resource("draft", "open_draft_pr", Owner::Frame(frame("i")));
    stopped.rules(|rules, plan| rules.stop(plan)).unwrap();
    assert_eq!(
        stopped.plan.closing,
        Some(Closing {
            ending: RunEnding::Stopped,
            heir: None,
            worktree_lost: false,
        })
    );
    assert_eq!(stopped.plan.closed, None);
    for id in ["root", "o", "i"] {
        assert_eq!(stopped.status_of(id), FrameStatus::Abandoned, "{id}");
    }
    let mut open = base.clone();
    open.resource("draft", "open_draft_pr", Owner::Frame(frame("i")));
    open.rules(|rules, plan| rules.rematch(plan)).unwrap();
    let closing = open.plan.closing.as_ref().map(|c| c.ending.clone());
    assert_eq!(closing, Some(RunEnding::Rematched));

    // A root exit that plans no `await_merged` leaves no blocker.
    let mut bare = Run::new(&program);
    bare.exit_root("done");
    assert_eq!(bare.plan.closed, Some(RunEnding::Exit(outcome("done"))));
    assert!(!blocks_release(&bare), "root exit without a PR");
}

// ── A person's cancel and the cancel path ───────────────────────────────────────────────────

/// A run of [`nested`] whose frames have all ended, stored as closing with `ending` and `heir`.
fn closing_as(program: &CompiledProgram, ending: RunEnding, heir: Option<Owner>) -> Run<'_> {
    let mut run = run_of_nested(program);
    for id in ["root", "o", "i"] {
        run.status(id, FrameStatus::Abandoned);
    }
    run.state.closing = Some(Closing {
        ending,
        heir,
        worktree_lost: false,
    });
    run
}

#[test]
fn a_cancel_stops_an_active_run() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.rules(|rules, plan| rules.cancel(plan, true)).unwrap();
    for id in ["root", "o", "i"] {
        assert_eq!(run.status_of(id), FrameStatus::Abandoned, "{id}");
    }
    assert_eq!(
        run.plan.closing,
        Some(Closing {
            ending: RunEnding::Stopped,
            heir: None,
            worktree_lost: true,
        })
    );
    assert_eq!(run.plan.closed, None);
}

#[test]
fn a_cancel_turns_a_rematch_into_a_stop_and_keeps_other_endings() {
    let program = nested();
    let mut rematched = closing_as(&program, RunEnding::Rematched, None);
    rematched
        .rules(|rules, plan| rules.cancel(plan, false))
        .unwrap();
    assert_eq!(
        rematched.plan.closing,
        Some(Closing {
            ending: RunEnding::Stopped,
            heir: None,
            worktree_lost: false,
        })
    );
    let heir = Owner::Interaction(job("escalation"));
    for (ending, heir) in [
        (RunEnding::Exit(outcome("done")), Some(Owner::WorkItem)),
        (RunEnding::Failed, Some(heir)),
        (RunEnding::Stopped, None),
    ] {
        let mut kept = closing_as(&program, ending.clone(), heir.clone());
        kept.rules(|rules, plan| rules.cancel(plan, false)).unwrap();
        assert_eq!(kept.plan, Plan::default(), "{ending:?}");
        let receiver = kept.rules(|rules, plan| rules.receiver(plan));
        let expected = match heir {
            Some(Owner::Interaction(job)) => Owner::Interaction(JobRef::Live(job)),
            _ => Owner::WorkItem,
        };
        assert_eq!(receiver, expected, "{ending:?}");
        kept.rules(|rules, plan| rules.cancel(plan, true)).unwrap();
        let closing = kept.plan.closing.as_ref().unwrap();
        assert_eq!(closing.ending, ending);
        assert!(closing.worktree_lost, "{ending:?}");
    }
}

#[test]
fn a_stop_with_nothing_left_plans_one_cancel_path_job_and_stays_open() {
    let program = nested();
    let mut run = run_of_nested(&program);
    run.rules(|rules, plan| rules.stop(plan)).unwrap();
    let closed = run.rules(|rules, plan| rules.close(plan)).unwrap();
    assert!(!closed);
    assert_eq!(run.plan.closed, None);
    assert_eq!(run.plan.jobs, [new_job(PlannedWork::CancelPath)]);
    assert_eq!(run.plan.edges, [into_release(0, EdgeReason::Pipeline)]);
    // A second close in the same plan plans none.
    let closed = run.rules(|rules, plan| rules.close(plan)).unwrap();
    assert!(!closed);
    assert_eq!(run.plan.jobs.len(), 1);

    // With the cancel path's job live, the closing rule plans no other.
    let mut live = closing_as(&program, RunEnding::Stopped, None);
    live.live("cancel", false, LiveWork::CancelPath, &[]);
    let closed = live.rules(|rules, plan| rules.close(plan)).unwrap();
    assert!(!closed);
    assert_eq!(live.plan, Plan::default());

    // With something left to undo, it plans no job yet.
    let mut owed = closing_as(&program, RunEnding::Stopped, None);
    owed.resource("draft", "open_draft_pr", Owner::Frame(frame("i")));
    let closed = owed.rules(|rules, plan| rules.close(plan)).unwrap();
    assert!(!closed);
    assert_eq!(owed.plan, Plan::default());
}

#[test]
fn the_cancel_paths_end_retires_what_the_item_owns_and_closes_as_stopped() {
    let program = nested();
    let mut run = closing_as(&program, RunEnding::Stopped, None);
    run.resource("pr", "open_draft_pr", Owner::WorkItem)
        .resource("tickets", "file_tickets", Owner::WorkItem)
        .live("cancel", false, LiveWork::CancelPath, &[])
        .live("await", false, LiveWork::AwaitMerged, &[])
        .live("prepare", false, LiveWork::Prepare, &[]);
    run.finished = Some(job("cancel"));
    let given_up = run.clone();

    run.rules(|rules, plan| rules.cancelled(plan, false))
        .unwrap();
    assert_eq!(
        run.plan.retired,
        [
            ResourceId("pr".to_owned()),
            ResourceId("tickets".to_owned())
        ]
    );
    assert_eq!(run.deletions(), withdrawn(&["await", "prepare"]));
    assert_eq!(
        run.plan.jobs,
        [new_job(PlannedWork::Cancelled { left: Vec::new() })]
    );
    assert_eq!(run.plan.edges, [into_release(0, EdgeReason::Interaction)]);
    assert_eq!(run.plan.closed, Some(RunEnding::Stopped));
    assert!(!run.plan.clear_pins);

    // Given up, it retires nothing, and the interaction names what the item still owns.
    let mut given_up = given_up;
    given_up
        .rules(|rules, plan| rules.cancelled(plan, true))
        .unwrap();
    assert!(given_up.plan.retired.is_empty());
    assert_eq!(given_up.deletions(), withdrawn(&["await", "prepare"]));
    assert_eq!(
        given_up.plan.jobs,
        [new_job(PlannedWork::Cancelled {
            left: vec![
                ResourceId("pr".to_owned()),
                ResourceId("tickets".to_owned())
            ],
        })]
    );
    assert_eq!(given_up.plan.closed, Some(RunEnding::Stopped));

    // A run that is not closing is refused.
    let mut active = run_of_nested(&program);
    let refused = active.rules(|rules, plan| rules.cancelled(plan, false));
    assert_eq!(refused, Err(EndingError::NotClosing));
}

// ── Refusals and the closing rule ────────────────────────────────────────────────────────────

type Rule = Box<dyn Fn(Endings<'_>, &mut Plan) -> Result<(), EndingError>>;

/// The five ending rules, each with what it gives dropped.
fn ending_rules() -> Vec<(&'static str, Rule)> {
    vec![
        (
            "exit_root",
            Box::new(|rules, plan| rules.exit_root(plan, &outcome("done")).map(drop)),
        ),
        (
            "hand_over",
            Box::new(|rules, plan| rules.hand_over(plan, &job("escalation")).map(drop)),
        ),
        (
            "escalate_uncaught",
            Box::new(|rules, plan| rules.escalate_uncaught(plan, StatusKey::Failed).map(drop)),
        ),
        ("stop", Box::new(|rules, plan| rules.stop(plan))),
        (
            "rematch",
            Box::new(|rules, plan| rules.rematch(plan).map(drop)),
        ),
    ]
}

/// Asserts that every ending rule refuses `run` with `expected` and leaves its plan as it was.
fn refused(run: &Run<'_>, expected: &EndingError, case: &str) {
    for (name, rule) in ending_rules() {
        let mut after = run.plan.clone();
        let endings = Endings {
            program: run.program,
            state: &run.state,
            finished: run.finished.as_ref(),
        };
        assert_eq!(
            rule(endings, &mut after),
            Err(expected.clone()),
            "{case}: {name}"
        );
        assert_eq!(after, run.plan, "{case}: {name}");
    }
}

/// A run of [`nested`] whose plan already holds a change of its own.
fn with_a_change(program: &CompiledProgram) -> Run<'_> {
    let mut run = run_of_nested(program);
    run.live("escalation", false, ESCALATION, &[]);
    run.plan
        .moved
        .push((ResourceId("r".to_owned()), Owner::WorkItem));
    run
}

#[test]
fn an_ending_refuses_a_run_that_is_closing() {
    let program = nested();
    let mut stored = with_a_change(&program);
    stored.state.closing = Some(Closing {
        ending: RunEnding::Stopped,
        heir: None,
        worktree_lost: false,
    });
    refused(&stored, &EndingError::Closing, "in the state");

    let mut planned = with_a_change(&program);
    planned.plan.closing = Some(Closing {
        ending: RunEnding::Failed,
        heir: Some(live_owner("escalation")),
        worktree_lost: false,
    });
    refused(&planned, &EndingError::Closing, "in the plan");
}

#[test]
fn an_ending_refuses_a_run_without_a_root() {
    let program = nested();
    let mut run = with_a_change(&program);
    run.state.frames.clear();
    refused(&run, &EndingError::NoRoot, "no root");
}

#[test]
fn close_closes_a_stored_closing_run_with_nothing_left() {
    let program = nested();
    let mut run = run_of_nested(&program);
    for id in ["root", "o", "i"] {
        run.status(id, FrameStatus::Left);
    }
    run.live("escalation", false, ESCALATION, &[]).resource(
        "pr",
        "open_draft_pr",
        Owner::Interaction(job("escalation")),
    );
    run.state.closing = Some(Closing {
        ending: RunEnding::Failed,
        heir: Some(Owner::Interaction(job("escalation"))),
        worktree_lost: false,
    });

    let closed = run.rules(|rules, plan| rules.close(plan)).unwrap();

    assert!(closed);
    assert_eq!(run.plan.closed, Some(RunEnding::Failed));
    assert!(!run.plan.clear_pins);
    assert!(run.plan.jobs.is_empty());

    // A late job still running keeps it closing.
    let late = LiveWork::Call {
        frame: frame("i"),
        place: at("w"),
        late: true,
        assessment: false,
        timeouts: Vec::new(),
        timed_out: false,
    };
    let mut waiting = run_of_nested(&program);
    waiting.state.closing = run.state.closing.clone();
    waiting.live("late", true, late, &[]);
    let closed = waiting.rules(|rules, plan| rules.close(plan)).unwrap();
    assert!(!closed);
    assert_eq!(waiting.plan, Plan::default());
}

#[test]
fn close_waits_for_a_call_job_the_plan_inserts() {
    let program = nested();
    let mut run = run_of_nested(&program);
    for id in ["root", "o", "i"] {
        run.status(id, FrameStatus::Left);
    }
    run.state.closing = Some(Closing {
        ending: RunEnding::Rematched,
        heir: None,
        worktree_lost: false,
    });
    let mut planned = run.clone();
    // A rewind chain's call, which the same step has planned.
    planned.plan.jobs.push(new_job(PlannedWork::Call {
        frame: FrameRef::Stored(frame("i")),
        place: nth(&at("undoable"), REWIND, 0),
        bindings: Bound::default(),
        executor: Executor::Runner,
        worktree: true,
        assessment: false,
        timeouts: Vec::new(),
        timeout: None,
        wait: None,
    }));
    let before = planned.plan.clone();

    let closed = planned.rules(|rules, plan| rules.close(plan)).unwrap();

    assert!(!closed);
    assert_eq!(planned.plan.closed, None);
    assert_eq!(planned.plan, before);

    // Without the planned call the run closes.
    let closed = run.rules(|rules, plan| rules.close(plan)).unwrap();
    assert!(closed);
    assert_eq!(run.plan.closed, Some(RunEnding::Rematched));
}

#[test]
fn close_refuses_a_run_that_is_not_closing() {
    let program = nested();
    let run = with_a_change(&program);
    let mut after = run.plan.clone();
    let endings = Endings {
        program: run.program,
        state: &run.state,
        finished: None,
    };
    assert_eq!(endings.close(&mut after), Err(EndingError::NotClosing));
    assert_eq!(after, run.plan);
}
