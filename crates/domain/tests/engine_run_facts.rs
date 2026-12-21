//! The rules that read and record a run's facts: which revision a reference reads, what `$in`
//! gives, the recording of revisions with the facts of the review log, and the last push, the
//! committed merges and the charged attempts.
//!
//! Each test compiles a small definition and builds the run's state by hand. A revision is told
//! by its sha256, which the tests write as a label such as `v1`.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::engine::{
    BindError, Binding, Bound, BoundInput, BoundRevision, Cause, Ended, EnteredBy, Frame, FrameRef,
    FrameState, FrameStatus, Judged, NewFrame, Plan, PreviousRun, Push, RecordedResult,
    ReportedFact, ResultEnd, Revision, RevisionKey, RevisionRef, RevisionSource, RunState, RunView,
    Validity, bind, charged_attempts, committed_merges, last_push, record_copies, record_outputs,
};
use mintswarm_domain::ids::{FrameId, RevId, RunId};
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, DocumentSet, LoadContext, LoadInput, PlaceChain, PlaceStep,
    ProgramFrameKey, Sha256, compile,
};
use mintswarm_domain::pipeline::{CallPath, CrossRunRef, Name, Outcome, PlaceholderRef, StatusKey};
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

/// An optional input of any kind the tests use.
fn any() -> Value {
    json!({ "kind": ["plan", "notes", "review_result"], "optional": true })
}

/// The program of the actions every test shares and `actions`, with `pipelines`. Of the shared
/// ones `w` writes a plan and perhaps notes, `r` reads up to three inputs and writes a note,
/// `need` needs a plan, and `review` judges its subject.
fn program(actions: Value, pipelines: Value) -> CompiledProgram {
    let mut all = json!({
        "w": agent(json!({
            "outputs": { "plan": "plan", "extra": { "kind": "notes", "optional": true } },
            "outcomes": ["done", "again"],
        })),
        "r": agent(json!({
            "inputs": { "a": any(), "b": any(), "c": any() },
            "outputs": { "note": "notes" },
            "outcomes": ["done", "again", "first"],
        })),
        "need": agent(json!({ "inputs": { "plan": "plan" } })),
        "review": agent(json!({
            "inputs": { "subject": { "kind": ["plan", "pr_diff", "pr_delta"] } },
            "outputs": { "findings": "review_result" },
            "outcomes": ["no_findings", "change_request"],
            "evidence": { "subject": "subject", "pass": ["no_findings"] },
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
            "own_review": { "frontmatter": { "builtin": "review_result" } },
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
    let context = LoadContext::default().with_tracker_actions(["approve"]);
    compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

/// A pipeline that an issue of the type `of` starts, running `calls`.
fn pipeline(of: &str, calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": of } }, "state": "implementing", "calls": calls })
}

/// The pipeline `p` alone, running `calls`.
fn p(calls: Value) -> Value {
    json!({ "p": pipeline("Task", calls) })
}

/// A `rounds` entry from `from` that goes on when it runs out.
fn from(from: &str) -> Value {
    json!({ "from": from, "max": 3, "exceeded": ["skip"] })
}

/// An outcome map that restarts `target` on `again`.
fn again(target: &str) -> Value {
    json!({ "again": [{ "restart": target }] })
}

// ── Places ───────────────────────────────────────────────────────────────────────────────────

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

fn done() -> Outcome {
    Outcome::parse("done").unwrap()
}

/// The call-list site `site` in the pass `pass`.
fn at(site: &str, pass: u32) -> CallPlace {
    CallPlace {
        pass,
        site: name(site),
        steps: Vec::new(),
    }
}

/// The first call of `chain` below the call at `place`.
fn below(place: &CallPlace, chain: PlaceChain) -> CallPlace {
    nth(place, chain, 0)
}

/// The call at `index` of `chain` below the call at `place`.
fn nth(place: &CallPlace, chain: PlaceChain, index: usize) -> CallPlace {
    let mut place = place.clone();
    place.steps.push(PlaceStep { chain, index });
    place
}

fn site_after() -> PlaceChain {
    PlaceChain::SiteAfter { outcome: done() }
}

fn own_after() -> PlaceChain {
    PlaceChain::ActionAfter { outcome: done() }
}

fn own_failed() -> PlaceChain {
    PlaceChain::ActionStatus(StatusKey::Failed)
}

fn on(outcome: &str) -> PlaceChain {
    PlaceChain::SiteOutcome(name(outcome))
}

fn exceeded(guarded: &str, rounds: usize) -> PlaceChain {
    PlaceChain::Exceeded {
        guarded: name(guarded),
        rounds,
    }
}

const REWIND: PlaceChain = PlaceChain::Rewind { run: 1 };

fn failed(cause: Option<Cause>) -> ResultEnd {
    ResultEnd::Status {
        status: StatusKey::Failed,
        cause,
    }
}

// ── Runs ─────────────────────────────────────────────────────────────────────────────────────

/// A run of `program`: its state, built by hand, and the plan of the step that reads it.
#[derive(Clone)]
struct Run<'p> {
    program: &'p CompiledProgram,
    state: RunState,
    plan: Plan,
    opening: Option<PreviousRun>,
}

fn frame(id: &str) -> FrameId {
    FrameId(id.to_owned())
}

fn stored(id: &str) -> FrameRef {
    FrameRef::Stored(frame(id))
}

impl<'p> Run<'p> {
    /// A run of `pipeline` with its root frame, `root`.
    fn new(program: &'p CompiledProgram, pipeline: &str) -> Run<'p> {
        let root = Frame {
            id: frame("root"),
            path: CallPath::parse(pipeline).unwrap(),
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
            opening: None,
        }
    }

    fn view(&self) -> RunView<'_> {
        RunView {
            program: self.program,
            state: &self.state,
            plan: &self.plan,
            opening: self.opening.as_ref(),
        }
    }

    fn frame_mut(&mut self, id: &str) -> &mut Frame {
        let found = self.state.frames.iter_mut().find(|f| f.id == frame(id));
        found.unwrap()
    }

    fn key(&self, id: &str) -> ProgramFrameKey {
        let found = self.state.frames.iter().find(|f| f.id == frame(id));
        let found = found.unwrap();
        match &found.entered_by {
            None => self.program.root_frame(&found.path.0[0]).unwrap(),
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

    /// The frame `id` has started a pass at each of `targets`.
    fn passes(&mut self, id: &str, targets: &[u32]) -> &mut Self {
        self.frame_mut(id).state.pass_targets = targets.to_vec();
        self
    }

    fn status(&mut self, id: &str, status: FrameStatus) -> &mut Self {
        self.frame_mut(id).state.status = status;
        self
    }

    /// The call at `place` in the frame `id` made `output`, a plan with the sha256 `sha`, which
    /// supersedes what its path made before.
    fn made(&mut self, id: &str, place: &CallPlace, output: &str, sha: &str) -> &mut Self {
        let path = self.path(id, place);
        for old in &mut self.state.revisions {
            if old.validity == Validity::Valid
                && old.key.frame == frame(id)
                && old.key.path == path
                && old.key.output == name(output)
            {
                old.validity = Validity::Superseded;
            }
        }
        self.made_as(id, place, output, sha, Validity::Valid)
    }

    /// As [`Run::made`], with the validity `validity` and superseding nothing.
    fn made_as(
        &mut self,
        id: &str,
        place: &CallPlace,
        output: &str,
        sha: &str,
        validity: Validity,
    ) -> &mut Self {
        let path = self.path(id, place);
        self.state.revisions.push(Revision {
            key: RevisionKey {
                frame: frame(id),
                place: place.clone(),
                path,
                output: name(output),
            },
            kind: name("plan"),
            sha256: Sha256(sha.to_owned()),
            validity,
        });
        self
    }

    /// The stored revision with the sha256 `sha` gets the validity `validity`.
    fn mark(&mut self, sha: &str, validity: Validity) -> &mut Self {
        let mut all = self.state.revisions.iter_mut();
        all.find(|r| r.sha256.0 == sha).unwrap().validity = validity;
        self
    }

    /// The key of the revision with the sha256 `sha`.
    fn key_of(&self, sha: &str) -> RevisionKey {
        let planned = self.plan.revisions.iter().map(|p| &p.revision);
        let mut all = self.state.revisions.iter().chain(planned);
        all.find(|r| r.sha256.0 == sha).unwrap().key.clone()
    }

    fn reference(&self, sha: &str) -> RevisionRef {
        RevisionRef {
            run: self.state.run.clone(),
            key: self.key_of(sha),
        }
    }

    /// Records how the call at `place` in the frame `id` ended, with the revisions `read` by
    /// their sha256. What it produced are the stored revisions of its place.
    fn ended(&mut self, id: &str, place: &CallPlace, end: ResultEnd, read: &[&str]) -> &mut Self {
        let read = read.iter().map(|sha| self.reference(sha)).collect();
        let own = |r: &&Revision| r.key.frame == frame(id) && r.key.place == *place;
        let all = self.state.revisions.iter();
        let produced = all.filter(own).map(|r| r.key.clone()).collect();
        self.state.results.push(RecordedResult {
            frame: frame(id),
            place: place.clone(),
            path: CallPath(vec![place.site.clone()]),
            end,
            read,
            produced,
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        });
        self
    }

    fn finished(&mut self, id: &str, place: &CallPlace, read: &[&str]) -> &mut Self {
        self.ended(id, place, ResultEnd::Outcome(done()), read)
    }

    /// The last stored result came late.
    fn late(&mut self) -> &mut Self {
        self.state.results.last_mut().unwrap().late = true;
        self
    }

    /// The last stored result reports `fact`.
    fn reports(&mut self, fact: ReportedFact) -> &mut Self {
        self.state.results.last_mut().unwrap().facts.push(fact);
        self
    }

    /// This run with its last stored result only in the plan.
    fn with_last_result_planned(&self) -> Run<'p> {
        let mut run = self.clone();
        let last = run.state.results.pop().unwrap();
        run.plan.results.insert(
            0,
            RecordedResult {
                frame: FrameRef::Stored(last.frame),
                place: last.place,
                path: last.path,
                end: last.end,
                read: last.read,
                produced: last.produced,
                made: Vec::new(),
                facts: last.facts,
                late: last.late,
            },
        );
        run
    }

    /// Applies the plan to the state, as the writer does, and starts a new plan.
    fn apply(&mut self) -> &mut Self {
        let plan = std::mem::take(&mut self.plan);
        for (id, state) in plan.frame_states {
            self.frame_mut(&id.0).state = state;
        }
        for (key, validity) in plan.validities {
            let mut all = self.state.revisions.iter_mut();
            all.find(|r| r.key == key).unwrap().validity = validity;
        }
        let recorded = plan.revisions.into_iter().map(|p| p.revision);
        self.state.revisions.extend(recorded);
        self
    }

    /// What the call at `place` in the frame `id` is bound to.
    fn bound(&self, id: &str, place: &CallPlace) -> Bound {
        match bind(&self.view(), &stored(id), place) {
            Ok(Binding::Bound(bound)) => bound,
            other => panic!("{place:?} is not bound: {other:#?}"),
        }
    }

    fn cause(&self, id: &str, place: &CallPlace) -> Cause {
        match bind(&self.view(), &stored(id), place) {
            Ok(Binding::Failed(cause)) => cause,
            other => panic!("{place:?} does not fail: {other:#?}"),
        }
    }

    /// The inputs of the call at `place` in the frame `id`, as `<input>=<sha256>`.
    fn reads(&self, id: &str, place: &CallPlace) -> String {
        let bound = self.bound(id, place);
        let inputs = bound.inputs.iter();
        let shown: Vec<String> = inputs.map(|(i, b)| format!("{i}={}", shown(b))).collect();
        shown.join(" ")
    }

    /// Records in the plan that the call at `place` in the frame `id`, bound to `inputs`, ended
    /// with `outputs`.
    fn record(
        &mut self,
        id: &str,
        place: &CallPlace,
        inputs: &Bound,
        late: bool,
        outputs: &[(&str, &str)],
    ) -> Vec<RevisionKey> {
        let outputs: Vec<(Name, Sha256)> = outputs
            .iter()
            .map(|(output, sha)| (name(output), Sha256((*sha).to_owned())))
            .collect();
        let ended = Ended {
            frame: &frame(id),
            place,
            inputs,
            late,
            outputs: &outputs,
        };
        record_outputs(self.program, &self.state, &mut self.plan, &ended).unwrap()
    }

    /// As [`Run::record`], with the inputs the call is bound to now; the source recorded.
    fn source(&mut self, id: &str, place: &CallPlace, output: &str) -> RevisionSource {
        let inputs = self.bound(id, place);
        self.record(id, place, &inputs, false, &[(output, "new")]);
        self.plan.revisions.last().unwrap().source.clone()
    }

    fn copy(&mut self, id: &str) -> Vec<RevisionKey> {
        record_copies(self.program, &self.state, &mut self.plan, &frame(id)).unwrap()
    }

    /// The sha256 and validity of each planned revision.
    fn planned(&self) -> Vec<(&str, Validity)> {
        let planned = self.plan.revisions.iter().map(|p| &p.revision);
        planned.map(|r| (r.sha256.0.as_str(), r.validity)).collect()
    }

    /// This run as the one that a rematch ended, or that opened the PR.
    fn as_origin(&self) -> PreviousRun {
        PreviousRun {
            run: RunId("old".to_owned()),
            frames: self.state.frames.clone(),
            revisions: self.state.revisions.clone(),
            results: self.state.results.clone(),
        }
    }
}

fn shown(input: &BoundInput) -> String {
    match input {
        BoundInput::Revision(bound) => bound.sha256.0.clone(),
        BoundInput::Provider(provider) => format!("<{provider}>"),
        BoundInput::Template(placeholders) => {
            let parts = placeholders.iter();
            let parts: Vec<String> = parts.map(|(p, b)| format!("{p}:{}", shown(b))).collect();
            format!("[{}]", parts.join(","))
        }
    }
}

// ── Which revision a reference reads ─────────────────────────────────────────────────────────

#[test]
fn a_forward_reference_reads_only_a_current_revision() {
    let program = program(
        json!({}),
        p(json!([
            { "call": "w", "as": "above", "rounds": [from("end")] },
            { "call": "w", "as": "target", "rounds": [from("end")] },
            { "call": "w", "as": "under" },
            {
                "call": "r",
                "as": "end",
                "with": { "a": "above:plan", "b": "target:plan", "c": "under:plan" },
                "outcome": { "again": [{ "restart": "target" }], "first": [{ "restart": "above" }] },
            },
        ])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("above", 1), "plan", "above1")
        .made("root", &at("target", 1), "plan", "target1")
        .made("root", &at("under", 1), "plan", "under1");
    assert_eq!(
        run.reads("root", &at("end", 1)),
        "a=above1 b=target1 c=under1"
    );

    run.passes("root", &[1]);
    assert_eq!(run.reads("root", &at("end", 2)), "a=above1");
    run.made("root", &at("target", 2), "plan", "target2");
    assert_eq!(run.reads("root", &at("end", 2)), "a=above1 b=target2");
    run.made("root", &at("under", 2), "plan", "under2");
    assert_eq!(
        run.reads("root", &at("end", 2)),
        "a=above1 b=target2 c=under2"
    );

    run.passes("root", &[1, 0]);
    assert_eq!(run.reads("root", &at("end", 3)), "");
    run.made("root", &at("above", 3), "plan", "above3");
    assert_eq!(run.reads("root", &at("end", 3)), "a=above3");

    // What a pass redid stays current when a later pass starts below it.
    run.passes("root", &[1, 0, 1]);
    assert_eq!(run.reads("root", &at("end", 4)), "a=above3");
}

/// `write` takes the feedback of `judge`, which stands below it.
fn feedback() -> CompiledProgram {
    program(
        json!({}),
        p(json!([
            { "call": "r", "as": "write", "with": { "a": "judge:note" }, "rounds": [from("mid"), from("judge")] },
            { "call": "r", "as": "mid", "outcome": again("write") },
            { "call": "r", "as": "judge", "outcome": again("write") },
        ])),
    )
}

#[test]
fn a_backward_reference_reads_the_latest_valid_revision() {
    let program = feedback();
    let mut run = Run::new(&program, "p");
    assert_eq!(run.reads("root", &at("write", 1)), "");
    run.made("root", &at("judge", 1), "note", "n1")
        .passes("root", &[0, 0]);
    assert_eq!(run.reads("root", &at("write", 3)), "a=n1", "made in pass 1");
    run.made("root", &at("judge", 3), "note", "n3")
        .passes("root", &[0, 0, 0]);
    assert_eq!(run.reads("root", &at("write", 4)), "a=n3");
}

#[test]
fn a_new_revision_supersedes_the_earlier_one() {
    let program = program(
        json!({ "s": sequence(json!([
            { "call": "w", "rounds": [from("end")] },
            { "call": "w", "as": "other" },
            { "call": "r", "as": "end", "outcome": again("w") },
        ]), json!({})) }),
        p(json!([
            { "call": "s", "rounds": [from("last")] },
            { "call": "r", "as": "last", "outcome": again("s") },
        ])),
    );
    let mut run = Run::new(&program, "p");
    run.enter("first", "root", &at("s", 1))
        .enter("second", "root", &at("s", 2))
        .passes("root", &[0])
        .passes("second", &[0])
        .made("first", &at("w", 1), "plan", "another frame")
        .made("second", &at("w", 1), "plan", "old")
        .made("second", &at("w", 1), "extra", "another output")
        .made("second", &at("other", 1), "plan", "another path");
    let old = run.key_of("old");
    assert_eq!(old.path, run.key_of("another frame").path);
    run.record(
        "second",
        &at("w", 2),
        &Bound::default(),
        false,
        &[("plan", "new")],
    );
    assert_eq!(run.plan.validities, [(old, Validity::Superseded)]);
    assert_eq!(run.planned(), [("new", Validity::Valid)]);

    // One that the plan has invalidated already is not valid, so it is not superseded.
    let mut run = run.clone();
    run.plan = Plan::default();
    let marked = (run.key_of("old"), Validity::Invalidated);
    run.plan.validities.push(marked.clone());
    run.record(
        "second",
        &at("w", 2),
        &Bound::default(),
        false,
        &[("plan", "new")],
    );
    assert_eq!(run.plan.validities, [marked]);
}

#[test]
fn a_site_s_own_chains_read_its_output_as_the_loader_decides() {
    let read = |as_: &str| json!({ "call": "r", "as": as_, "with": { "a": "c:plan" } });
    let hooked = |as_: &str| {
        let hook = read("inner");
        json!({ "call": "r", "as": as_, "with": { "a": "c:plan" }, "before": [hook], "after": [hook] })
    };
    let program = program(
        json!({ "ask": human(json!({
            "outputs": { "plan": "plan" },
            "outcomes": ["done", "again"],
        })) }),
        p(json!([{
            "call": "ask",
            "as": "c",
            "before": [hooked("b")],
            "after": [hooked("f")],
            "on_status": { "failed": [read("s"), "stop"] },
            "timeouts": [{ "after": "1d", "then": [read("t")] }],
            "outcome": { "again": [hooked("o"), { "restart": "c" }] },
            "rounds": [{ "from": "c", "max": 1, "exceeded": [read("e"), "skip"] }],
        }])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("c", 1), "plan", "v1")
        .passes("root", &[0]);
    let c = at("c", 2);
    let chains = [
        // Backward: the output of pass 1 is the latest valid one.
        (PlaceChain::SiteBefore, "a=v1", true),
        (PlaceChain::SiteStatus(StatusKey::Failed), "a=v1", false),
        (PlaceChain::Timeout(0), "a=v1", false),
        // Forward: it is stale in pass 2.
        (site_after(), "", true),
        (on("again"), "", true),
        (exceeded("c", 0), "", false),
    ];
    for (chain, reads, has_hooks) in chains {
        let call = below(&c, chain);
        assert_eq!(run.reads("root", &call), reads, "{call:?}");
        if has_hooks {
            // A chain of a chain call reads as the call that holds it, in either hook.
            for hook in [PlaceChain::SiteBefore, site_after()] {
                let inner = below(&call, hook);
                assert_eq!(run.reads("root", &inner), reads, "{inner:?}");
            }
        }
    }
    // An `exceeded` chain reads forward also when a call in a backward chain issued it.
    let mut run = run.clone();
    run.made("root", &c, "plan", "v2");
    assert_eq!(run.reads("root", &below(&c, exceeded("c", 0))), "a=v2");
}

/// A sequence `s` with every reader of its site `w`: `fb` backward, `last` forward, and its
/// `rewind` chain. `p` can open the PR and be rematched, so `q` reads it as `previous_run`, and
/// the recovery `rec` as `origin_run`.
fn readers() -> CompiledProgram {
    let mut pipelines = json!({
        "p": pipeline("Task", json!([
            { "call": "s", "rounds": [from("end")] },
            { "call": "open_draft_pr", "with": { "body": "s:plan" } },
            { "call": "need", "as": "use", "with": { "plan": "s:plan" } },
            { "call": "r", "as": "end", "outcome": { "again": [{ "restart": "s" }], "first": ["rematch"] } },
        ])),
        "q": pipeline("Feature", json!([
            { "call": "r", "with": { "a": { "provided": "previous_run", "ref": "s/w:plan" } } },
            { "call": "need", "with": { "plan": { "provided": "previous_run", "ref": "s:plan" } } },
        ])),
    });
    pipelines["rec"] = json!({
        "trigger": { "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } },
        "state": "implementing",
        "calls": [{ "call": "r", "with": { "a": { "provided": "origin_run", "ref": "s/w:plan" } } }],
    });
    program(
        json!({ "s": sequence(json!([
            { "call": "r", "as": "fb", "with": { "a": "w:plan" }, "rounds": [from("last")] },
            { "call": "w" },
            { "call": "r", "as": "last", "with": { "a": "w:plan" }, "outcome": again("fb") },
        ]), json!({
            "outputs": { "plan": { "kind": "plan", "from": "w:plan" } },
            "rewind": [{ "call": "r", "as": "undo", "with": { "a": "w:plan" } }],
        })) }),
        pipelines,
    )
}

/// A run of `readers`' `p` whose `s` entered the frame `s1`.
fn run_of_s(program: &CompiledProgram) -> Run<'_> {
    let mut run = Run::new(program, "p");
    run.enter("s1", "root", &at("s", 1));
    run
}

/// What `q` reads from `origin` as `previous_run`: the binding of its call `r`.
fn previous<'p>(program: &'p CompiledProgram, origin: &Run<'_>) -> Run<'p> {
    let mut run = Run::new(program, "q");
    run.state.previous = Some(origin.as_origin());
    run
}

/// The cause of an absent `s/w:plan` in the run `old`.
fn absent(provider: &str, run: Option<&str>, reference: &str) -> Cause {
    Cause::ProvidedAbsent {
        provider: name(provider),
        run: run.map(|run| RunId(run.to_owned())),
        reference: CrossRunRef::parse(reference).unwrap(),
    }
}

#[test]
fn only_a_rewind_and_previous_run_read_invalidated_revisions() {
    let program = readers();
    let mut run = run_of_s(&program);
    run.made_as("s1", &at("w", 1), "plan", "v1", Validity::Invalidated)
        .status("s1", FrameStatus::Abandoned);
    let undo = below(&at("s", 1), REWIND);
    assert_eq!(run.reads("root", &undo), "a=v1");
    let q = previous(&program, &run);
    assert_eq!(q.reads("root", &at("r", 1)), "a=v1");
    let BoundInput::Revision(bound) = &q.bound("root", &at("r", 1)).inputs[&name("a")] else {
        panic!("a revision is bound");
    };
    assert_eq!(bound.revision.run, RunId("old".to_owned()));

    assert_eq!(run.reads("s1", &at("last", 1)), "", "forward");
    let mut recovery = Run::new(&program, "rec");
    recovery.opening = Some(run.as_origin());
    assert_eq!(
        recovery.cause("root", &at("r", 1)),
        absent("origin_run", Some("old"), "s/w:plan")
    );
    assert_eq!(run.copy("s1"), [], "nothing is copied");
    run.passes("s1", &[0]);
    assert_eq!(run.reads("s1", &at("fb", 2)), "", "backward");

    // The same readers with a valid revision.
    run.mark("v1", Validity::Valid);
    assert_eq!(run.reads("s1", &at("fb", 2)), "a=v1");
    recovery.opening = Some(run.as_origin());
    assert_eq!(recovery.reads("root", &at("r", 1)), "a=v1");
}

#[test]
fn a_rewind_of_a_frame_that_left_reads_its_latest_revision() {
    let program = readers();
    let mut run = run_of_s(&program);
    // `w`'s output is valid, and stale since the restart that the frame was left after.
    run.made("s1", &at("w", 1), "plan", "v1")
        .passes("s1", &[0])
        .status("s1", FrameStatus::Left);
    assert_eq!(run.reads("root", &below(&at("s", 1), REWIND)), "a=v1");
}

#[test]
fn a_skipped_output_is_read_only_by_a_rewind_and_previous_run() {
    let program = readers();
    let mut run = run_of_s(&program);
    run.made("s1", &at("w", 1), "plan", "v1")
        .finished("s1", &at("w", 1), &[]);
    let key = run.key_of("v1");
    run.plan.validities.push((key, Validity::Invalidated));
    assert_eq!(run.reads("s1", &at("last", 1)), "");
    assert_eq!(run.copy("s1"), []);
    let undo = below(&at("s", 1), REWIND);
    assert_eq!(run.reads("root", &undo), "a=v1");
    run.apply();
    assert_eq!(previous(&program, &run).reads("root", &at("r", 1)), "a=v1");
    // Only the result that names it tells a late output from a skipped one.
    run.late();
    assert_eq!(run.reads("root", &undo), "a=v1");
    let q = previous(&program, &run);
    assert_eq!(
        q.cause("root", &at("r", 1)),
        absent("previous_run", Some("old"), "s/w:plan")
    );
}

#[test]
fn an_absent_cross_run_reference_fails_with_its_cause() {
    let program = readers();
    let nested = || absent("previous_run", Some("old"), "s/w:plan");
    // `r`'s input is optional, and `need`'s is required.
    let mut origin = run_of_s(&program);
    let q = previous(&program, &origin);
    assert_eq!(q.cause("root", &at("r", 1)), nested(), "no such output");
    assert_eq!(
        q.cause("root", &at("need", 1)),
        absent("previous_run", Some("old"), "s:plan")
    );
    let q = previous(&program, &Run::new(&program, "p"));
    assert_eq!(q.cause("root", &at("r", 1)), nested(), "no nested frame");

    let mut q = Run::new(&program, "q");
    assert_eq!(
        q.cause("root", &at("r", 1)),
        absent("previous_run", None, "s/w:plan"),
        "no origin run"
    );
    // The opening run is no previous run.
    origin.made("s1", &at("w", 1), "plan", "v1");
    q.opening = Some(origin.as_origin());
    assert_eq!(
        q.cause("root", &at("r", 1)),
        absent("previous_run", None, "s/w:plan")
    );

    // An output of an earlier entry of the frame is not used.
    assert_eq!(
        previous(&program, &origin).reads("root", &at("r", 1)),
        "a=v1"
    );
    origin.passes("root", &[0]).enter("s2", "root", &at("s", 2));
    assert_eq!(
        previous(&program, &origin).cause("root", &at("r", 1)),
        nested()
    );
}

#[test]
fn an_origin_s_call_path_need_not_be_in_the_program() {
    let program = readers();
    let mut origin = run_of_s(&program);
    origin.made("s1", &at("w", 1), "plan", "v1");
    let mut q = previous(&program, &origin);
    let old = q.state.previous.as_mut().unwrap();
    for (index, path) in ["gone", "gone/s"].iter().enumerate() {
        old.frames[index].path = CallPath::parse(path).unwrap();
    }
    old.revisions[0].key.path = CallPath::parse("gone/s/w").unwrap();
    assert_eq!(q.reads("root", &at("r", 1)), "a=v1");
}

#[test]
fn a_reference_never_reads_a_hook_s_revision() {
    let program = program(
        json!({}),
        p(json!([
            { "call": "r", "as": "fb", "with": { "a": "c:plan" }, "rounds": [from("end")] },
            { "call": "w", "as": "c", "after": [{ "call": "w", "as": "hook" }] },
            { "call": "r", "as": "end", "with": { "a": "c:plan" }, "outcome": again("fb") },
        ])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("c", 1), "plan", "own");
    run.made("root", &below(&at("c", 1), site_after()), "plan", "hook");
    assert_eq!(run.reads("root", &at("end", 1)), "a=own");
    run.passes("root", &[0]);
    assert_eq!(run.reads("root", &at("fb", 2)), "a=own");
}

#[test]
fn a_cross_run_reference_passes_a_hook_with_the_same_path() {
    let program = program(
        json!({ "s": sequence(json!([{ "call": "w" }]), json!({})) }),
        json!({
            "p": pipeline("Task", json!([
                {
                    "call": "s",
                    "as": "o",
                    "after": [{ "call": "w" }, { "call": "s", "as": "x" }],
                    "rounds": [from("end")],
                },
                { "call": "r", "as": "end", "outcome": { "again": [{ "restart": "o" }], "first": ["rematch"] } },
            ])),
            "q": pipeline("Feature", json!([
                { "call": "r", "with": { "a": { "provided": "previous_run", "ref": "o/w:plan" } } },
            ])),
        }),
    );
    let mut origin = Run::new(&program, "p");
    origin
        .enter("o1", "root", &at("o", 1))
        .made("o1", &at("w", 1), "plan", "nested")
        .passes("root", &[0]);
    // In a greater pass, a hook of `o` in the outer frame has the same path and output, and
    // another one has entered a frame.
    let hook = below(&at("o", 2), site_after());
    let entering = nth(&at("o", 2), site_after(), 1);
    origin
        .enter("x2", "root", &entering)
        .made("x2", &at("w", 1), "plan", "in the hook's frame")
        .made("root", &hook, "plan", "hook");
    assert_eq!(origin.key_of("hook").path, origin.key_of("nested").path);
    let q = previous(&program, &origin);
    assert_eq!(q.reads("root", &at("r", 1)), "a=nested");
}

/// A run of [`readers`] whose `w` has the outputs `v1` of pass 1 and the late `v2` of pass 2, and
/// with `redone` also `v3` of pass 3, recorded before the late one when `redone_first`.
fn late_output(program: &CompiledProgram, redone: bool, redone_first: bool) -> Run<'_> {
    let mut run = run_of_s(program);
    let invalidated = Validity::Invalidated;
    run.passes("s1", &[0, 0])
        .made_as("s1", &at("w", 1), "plan", "v1", invalidated)
        .finished("s1", &at("w", 1), &[]);
    let redo = |run: &mut Run<'_>| {
        run.made_as("s1", &at("w", 3), "plan", "v3", invalidated)
            .finished("s1", &at("w", 3), &[]);
    };
    if redone && redone_first {
        redo(&mut run);
    }
    run.made_as("s1", &at("w", 2), "plan", "v2", invalidated)
        .finished("s1", &at("w", 2), &[])
        .late();
    if redone && !redone_first {
        redo(&mut run);
    }
    run.status("s1", FrameStatus::Abandoned);
    run
}

#[test]
fn the_greatest_pass_wins_over_a_late_output() {
    let program = readers();
    for redone_first in [false, true] {
        let run = late_output(&program, true, redone_first);
        let undo = below(&at("s", 1), REWIND);
        assert_eq!(run.reads("root", &undo), "a=v3", "{redone_first}");
        let q = previous(&program, &run);
        assert_eq!(q.reads("root", &at("r", 1)), "a=v3", "{redone_first}");
    }
}

#[test]
fn a_late_output_counts_for_a_rewind_only() {
    let program = readers();
    let undo = below(&at("s", 1), REWIND);
    let mut run = late_output(&program, false, false);
    assert_eq!(run.reads("root", &undo), "a=v2");
    let q = previous(&program, &run);
    assert_eq!(q.reads("root", &at("r", 1)), "a=v1");

    run.state.revisions.remove(0);
    assert_eq!(run.reads("root", &undo), "a=v2");
    let q = previous(&program, &run);
    assert_eq!(
        q.cause("root", &at("r", 1)),
        absent("previous_run", Some("old"), "s/w:plan")
    );
}

#[test]
fn a_sequence_s_after_hook_reads_the_frame_that_left() {
    let program = program(
        json!({ "s": sequence(json!([{ "call": "w" }]), json!({
            "after": [{ "call": "r", "as": "hook", "with": { "a": "w:plan" } }],
        })) }),
        p(json!([{ "call": "w" }, { "call": "s" }])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "outer")
        .enter("s1", "root", &at("s", 1))
        .made("s1", &at("w", 1), "plan", "inner")
        .status("s1", FrameStatus::Left);
    assert_eq!(
        run.reads("root", &below(&at("s", 1), own_after())),
        "a=inner"
    );
}

#[test]
fn a_sequence_that_entered_no_frame_gives_nothing() {
    // The loader refuses a `before` chain's reference to the sequence's own list, which nothing
    // has produced yet, so the program gets it after it was compiled.
    let unread = json!({ "provided": "issue" });
    let chain = |reference: &Value| {
        json!([
            { "call": "r", "as": "direct", "with": { "a": reference } },
            { "call": "t", "with": { "a": reference } },
        ])
    };
    let compiled = program(
        json!({
            "t": sequence(
                json!([{ "call": "r", "with": { "a": "$in.a" } }]),
                json!({ "inputs": { "a": { "kind": ["plan", "issue"], "optional": true } } }),
            ),
            "r": agent(json!({
                "inputs": { "a": { "kind": ["plan", "issue"], "optional": true } },
            })),
            "s": sequence(json!([{ "call": "w" }]), json!({
                "before": chain(&unread),
                "on_status": { "failed": [
                    { "call": "r", "as": "direct", "with": { "a": "w:plan" } },
                    { "call": "t", "with": { "a": "w:plan" } },
                    "stop",
                ] },
                "rewind": chain(&json!("w:plan")),
            })),
        }),
        p(json!([{ "call": "w" }, { "call": "s" }])),
    );
    let text = serde_json::to_string(&compiled).unwrap();
    let written = r#"{"provided":"issue","ref":null}"#;
    assert!(text.contains(written), "{text}");
    let program: CompiledProgram =
        serde_json::from_str(&text.replace(written, r#""w:plan""#)).unwrap();
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "outer");
    for chain in [PlaceChain::ActionBefore, own_failed(), REWIND] {
        let direct = below(&at("s", 1), chain.clone());
        assert_eq!(run.reads("root", &direct), "", "{chain:?}");
        let mut run = run.clone();
        run.enter("t1", "root", &nth(&at("s", 1), chain.clone(), 1));
        assert_eq!(run.reads("t1", &at("r", 1)), "", "{chain:?}");
    }
}

// ── Templates, required outputs and the plan's own frames ────────────────────────────────────

#[test]
fn a_template_binds_each_placeholder() {
    let body = json!({ "template": "Waiting: {write:plan}, after {$in.a}" });
    let comment = json!({ "call": "post_comment", "with": { "body": body } });
    let program = program(
        json!({
            "ask": human(json!({})),
            "s": sequence(
                json!([
                    { "call": "w", "as": "write" },
                    { "call": "ask", "timeouts": [{ "after": "5d", "then": [comment] }] },
                    comment,
                ]),
                json!({ "inputs": { "a": "plan" } }),
            ),
        }),
        p(json!([{ "call": "w" }, { "call": "s", "with": { "a": "w:plan" } }])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "outer")
        .enter("s1", "root", &at("s", 1));
    let direct = at("post_comment", 1);
    assert_eq!(
        bind(&run.view(), &stored("s1"), &direct),
        Err(BindError::Unbound(name("body"))),
        "an absent placeholder leaves the input absent"
    );
    run.made("s1", &at("write", 1), "plan", "inner");
    let waiting = below(&at("ask", 1), PlaceChain::Timeout(0));
    for place in [&direct, &waiting] {
        assert_eq!(
            run.reads("s1", place),
            "body=[write:plan:inner,$in.a:outer]"
        );
        let mut read = run.bound("s1", place).read();
        read.sort();
        let mut expected = [run.reference("inner"), run.reference("outer")];
        expected.sort();
        assert_eq!(read, expected);
    }
}

#[test]
fn a_bound_with_a_template_reads_back_as_written() {
    let revision = BoundInput::Revision(BoundRevision {
        revision: RevisionRef {
            run: RunId("run".to_owned()),
            key: RevisionKey {
                frame: frame("root"),
                place: below(&at("w", 2), site_after()),
                path: CallPath::parse("p/w/hook").unwrap(),
                output: name("plan"),
            },
        },
        kind: name("plan"),
        sha256: Sha256("v1".to_owned()),
    });
    let provider = BoundInput::Provider(name("pr_diff"));
    let placeholders = vec![
        (PlaceholderRef::parse("w:plan").unwrap(), revision.clone()),
        (PlaceholderRef::parse("$in.a").unwrap(), provider.clone()),
    ];
    let bound = Bound {
        inputs: [
            (name("body"), BoundInput::Template(placeholders)),
            (name("diff"), provider),
            (name("plan"), revision),
        ]
        .into(),
        required: [name("note")].into(),
    };
    let written = serde_json::to_value(&bound).unwrap();
    assert_eq!(written["inputs"]["body"]["template"][0][0], "w:plan");
    assert_eq!(written["inputs"]["body"]["template"][1][0], "$in.a");
    assert_eq!(serde_json::from_value::<Bound>(written).unwrap(), bound);
    assert_eq!(bound.read().len(), 1, "a revision read twice is named once");
}

#[test]
fn an_output_is_required_while_its_input_is_bound() {
    let program = program(
        json!({ "code": agent(json!({
            "inputs": { "findings": { "kind": "notes", "optional": true } },
            "outputs": {
                "plan": "plan",
                "address": { "kind": "notes", "required_when": "findings" },
                "extra": { "kind": "notes", "optional": true },
            },
        })) }),
        p(json!([
            { "call": "code", "with": { "findings": "judge:note" }, "rounds": [from("judge")] },
            { "call": "r", "as": "judge", "outcome": again("code") },
            { "call": "plan_floor", "with": { "plan": "code:plan" } },
        ])),
    );
    let required = |run: &Run<'_>, place: &CallPlace| {
        let names: Vec<String> = run
            .bound("root", place)
            .required
            .iter()
            .map(Name::to_string)
            .collect();
        names.join(" ")
    };
    let mut run = Run::new(&program, "p");
    assert_eq!(required(&run, &at("code", 1)), "plan");
    run.made("root", &at("code", 1), "plan", "v1");
    assert_eq!(required(&run, &at("plan_floor", 1)), "record", "a built-in");
    run.made("root", &at("judge", 1), "note", "n1")
        .passes("root", &[0]);
    assert_eq!(required(&run, &at("code", 2)), "address plan");
}

#[test]
fn a_call_in_a_frame_that_only_the_plan_enters_is_bound() {
    let program = program(
        json!({ "s": sequence(
            json!([{ "call": "r", "with": { "a": "$in.a" } }]),
            json!({ "inputs": { "a": any() } }),
        ) }),
        p(json!([
            { "call": "w", "rounds": [from("s")] },
            { "call": "s", "with": { "a": "w:plan" }, "outcome": { "done": [{ "restart": "w" }] } },
        ])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "v1");
    let enter = |parent: FrameRef, pass: u32| NewFrame {
        path: CallPath::parse("p/s").unwrap(),
        entered_by: Some(EnteredBy {
            parent,
            place: at("s", pass),
        }),
        state: FrameState::entered(),
    };
    run.plan.frames.push(enter(stored("root"), 1));
    let reads = |run: &Run<'_>| match bind(&run.view(), &FrameRef::New(0), &at("r", 1)) {
        Ok(Binding::Bound(bound)) => bound.read(),
        other => panic!("{other:#?}"),
    };
    assert_eq!(reads(&run), [run.reference("v1")]);

    // The plan's state of a stored frame counts, so what it made stale is absent.
    let mut passed = FrameState::entered();
    passed.pass_targets = vec![0];
    run.plan.frames[0] = enter(stored("root"), 2);
    run.plan.frame_states.push((frame("root"), passed));
    assert_eq!(reads(&run), []);
}

// ── What `$in` gives ─────────────────────────────────────────────────────────────────────────

/// A call site `c` that binds its own output and restarts itself, for an agent action and for a
/// sequence. Each action's `before`, `after` and `done` chains read `$in.a`.
fn own_feedback() -> CompiledProgram {
    let chains = |mut fields: Value| {
        fields["inputs"] = json!({ "a": any() });
        for (key, as_) in [("before", "b"), ("after", "f")] {
            fields[key] = json!([{ "call": "r", "as": as_, "with": { "a": "$in.a" } }]);
        }
        fields["outcome"] =
            json!({ "done": [{ "call": "r", "as": "o", "with": { "a": "$in.a" } }] });
        fields
    };
    let site = |action: &str| {
        json!([{
            "call": action,
            "as": "c",
            "with": { "a": "c:note" },
            "rounds": [from("c")],
            "outcome": again("c"),
        }])
    };
    program(
        json!({
            "one": agent(chains(json!({
                "outputs": { "note": "notes" },
                "outcomes": ["done", "again"],
            }))),
            "many": sequence(
                json!([{ "call": "r", "with": { "a": "$in.a" }, "outcome": { "again": [{ "exit": "again" }] } }]),
                chains(json!({
                    "outputs": { "note": { "kind": "notes", "from": "r:note" } },
                    "outcomes": ["done", "again"],
                })),
            ),
        }),
        json!({ "p": pipeline("Task", site("one")), "q": pipeline("Feature", site("many")) }),
    )
}

/// The three own chains of the call at `place`: its `before` hook, then its `after` hook and its
/// outcome chain.
fn own_chains(place: &CallPlace) -> (CallPlace, [CallPlace; 2]) {
    let outcome = PlaceChain::ActionOutcome(name("done"));
    (
        below(place, PlaceChain::ActionBefore),
        [below(place, own_after()), below(place, outcome)],
    )
}

#[test]
fn a_call_s_own_chains_read_the_inputs_it_ran_with() {
    let program = own_feedback();
    for pipeline in ["p", "q"] {
        let mut run = Run::new(&program, pipeline);
        let enter = |run: &mut Run<'_>, id: &str, pass: u32| {
            if pipeline == "q" {
                run.enter(id, "root", &at("c", pass));
            }
        };
        let (before, after) = own_chains(&at("c", 1));
        assert_eq!(run.reads("root", &before), "", "{pipeline}");
        enter(&mut run, "c1", 1);
        run.made("root", &at("c", 1), "note", "n1")
            .finished("root", &at("c", 1), &[]);
        for run in [&run, &run.with_last_result_planned()] {
            for place in &after {
                assert_eq!(run.reads("root", place), "", "{pipeline} {place:?}");
            }
        }

        let (before, after) = own_chains(&at("c", 2));
        run.passes("root", &[0]);
        assert_eq!(run.reads("root", &before), "a=n1", "{pipeline}");
        enter(&mut run, "c2", 2);
        run.made("root", &at("c", 2), "note", "n2")
            .finished("root", &at("c", 2), &["n1"]);
        for run in [&run, &run.with_last_result_planned()] {
            for place in &after {
                assert_eq!(run.reads("root", place), "a=n1", "{pipeline} {place:?}");
            }
        }
    }
}

#[test]
fn a_call_that_ran_without_an_input_keeps_it_absent() {
    let program = own_feedback();
    let mut run = Run::new(&program, "p");
    run.passes("root", &[0, 0])
        .made("root", &at("c", 1), "note", "n1")
        .finished("root", &at("c", 1), &[])
        .made("root", &at("c", 2), "note", "n2")
        .finished("root", &at("c", 2), &["n1"])
        // A `skip` ended pass 2's call site.
        .mark("n2", Validity::Invalidated);
    let (before, after) = own_chains(&at("c", 3));
    assert_eq!(run.reads("root", &before), "");
    run.made("root", &at("c", 3), "note", "n3")
        .finished("root", &at("c", 3), &[]);
    for place in &after {
        assert_eq!(run.reads("root", place), "", "{place:?}");
    }
}

#[test]
fn a_chain_call_s_inputs_are_its_own() {
    let program = program(
        json!({
            "wr": agent(json!({ "inputs": { "a": any() }, "outputs": { "plan": "plan" } })),
            "hook": agent(json!({
                "inputs": { "a": any() },
                "after": [{ "call": "r", "with": { "a": "$in.a" } }],
            })),
        }),
        p(json!([
            { "call": "w" },
            {
                "call": "wr",
                "as": "c",
                "with": { "a": "w:plan" },
                "after": [{ "call": "hook", "with": { "a": "c:plan" } }],
            },
        ])),
    );
    let mut run = Run::new(&program, "p");
    let hook = below(&at("c", 1), site_after());
    run.made("root", &at("w", 1), "plan", "the site's input")
        .made("root", &at("c", 1), "plan", "the hook's input")
        .finished("root", &at("c", 1), &["the site's input"])
        .finished("root", &hook, &["the hook's input"]);
    assert_eq!(
        run.reads("root", &below(&hook, own_after())),
        "a=the hook's input"
    );
}

#[test]
fn a_hook_of_a_sequence_action_hands_on_what_it_read_inside() {
    let program = program(
        json!({
            "hook": agent(json!({
                "inputs": { "a": "plan" },
                "after": [{ "call": "need", "with": { "plan": "$in.a" } }],
            })),
            "s": sequence(json!([{ "call": "w" }]), json!({
                "after": [{ "call": "hook", "with": { "a": "w:plan" } }],
            })),
        }),
        p(json!([{ "call": "w" }, { "call": "s" }])),
    );
    let mut run = Run::new(&program, "p");
    let hook = below(&at("s", 1), own_after());
    run.made("root", &at("w", 1), "plan", "outer")
        .enter("s1", "root", &at("s", 1))
        .made("s1", &at("w", 1), "plan", "inner")
        .status("s1", FrameStatus::Left)
        .finished("root", &at("s", 1), &[])
        .finished("root", &hook, &["inner"]);
    assert_eq!(run.reads("root", &below(&hook, own_after())), "plan=inner");
}

/// A recovery whose site `c` calls the sequence `outer` with the opening run's plan. `outer` hands
/// it to `inner`. Both actions read it again in their `after` chain, the second time in a
/// template, and in their `rewind` chain.
fn recovering() -> CompiledProgram {
    let chains = |mut fields: Value| {
        fields["inputs"] = json!({ "a": "plan" });
        fields["after"] = json!([
            { "call": "need", "with": { "plan": "$in.a" } },
            { "call": "post_comment", "with": { "body": { "template": "From {$in.a}" } } },
        ]);
        fields["rewind"] = json!([{ "call": "need", "as": "undo", "with": { "plan": "$in.a" } }]);
        fields
    };
    let inner = agent(chains(json!({})));
    let outer = sequence(
        json!([{ "call": "inner", "with": { "a": "$in.a" } }]),
        chains(json!({})),
    );
    let mut pipelines = p(json!([
        { "call": "w" },
        { "call": "open_draft_pr", "with": { "body": "w:plan" } },
    ]));
    pipelines["rec"] = json!({
        "trigger": { "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } },
        "state": "implementing",
        "calls": [{
            "call": "outer",
            "as": "c",
            "with": { "a": { "provided": "origin_run", "ref": "w:plan" } },
        }],
    });
    program(json!({ "inner": inner, "outer": outer }), pipelines)
}

/// The opening run can still run, so what it made can move after a call of this run has read it.
#[test]
fn what_a_finished_call_read_of_the_opening_run_stays() {
    let program = recovering();
    let mut origin = Run::new(&program, "p");
    origin.made("root", &at("w", 1), "plan", "v1");
    let v1 = RevisionRef {
        run: RunId("old".to_owned()),
        key: origin.key_of("v1"),
    };
    let mut redone = origin.clone();
    redone
        .passes("root", &[0])
        .made("root", &at("w", 2), "plan", "v2");
    let mut undone = origin.clone();
    undone.mark("v1", Validity::Invalidated);

    let (c, inner) = (at("c", 1), at("inner", 1));
    let mut run = Run::new(&program, "rec");
    run.opening = Some(origin.as_origin());
    run.enter("o1", "root", &c);
    assert_eq!(run.reads("o1", &inner), "a=v1");

    // `inner` has finished, and `outer`, whose binding names the opening run, still runs.
    run.finished("o1", &inner, &[]);
    run.state.results[0].read = vec![v1.clone()];
    for origin in [&origin, &redone, &undone] {
        run.opening = Some(origin.as_origin());
        for chain in [own_after(), REWIND] {
            assert_eq!(run.reads("o1", &below(&inner, chain)), "plan=v1");
        }
        let comment = nth(&inner, own_after(), 1);
        assert_eq!(run.reads("o1", &comment), "body=[$in.a:v1]");
    }
    // A holder without a result reads what the opening run has now.
    run.opening = Some(redone.as_origin());
    assert_eq!(run.reads("root", &below(&c, REWIND)), "plan=v2");
    run.opening = Some(undone.as_origin());
    assert_eq!(
        run.cause("root", &below(&c, REWIND)),
        absent("origin_run", Some("old"), "w:plan")
    );

    run.status("o1", FrameStatus::Left)
        .finished("root", &c, &[]);
    run.state.results[1].read = vec![v1.clone()];
    for origin in [&origin, &redone, &undone] {
        run.opening = Some(origin.as_origin());
        for run in [&run, &run.with_last_result_planned()] {
            for chain in [own_after(), REWIND] {
                assert_eq!(run.reads("root", &below(&c, chain)), "plan=v1");
            }
            let comment = nth(&c, own_after(), 1);
            assert_eq!(run.reads("root", &comment), "body=[$in.a:v1]");
        }
    }

    // A result that names no such revision says that the call ran without the input.
    let hook = below(&c, own_after());
    let mut absent = run.clone();
    absent.state.results[1].read.clear();
    assert_eq!(
        bind(&absent.view(), &stored("root"), &hook),
        Err(BindError::Unbound(name("plan")))
    );

    let mut without = origin.clone();
    without.state.revisions.clear();
    run.opening = Some(without.as_origin());
    let error = bind(&run.view(), &stored("root"), &hook);
    assert_eq!(error, Err(BindError::UnknownRevision(Box::new(v1.key))));
}

/// What the `rewind` chains of `c` and of its inner call read, for every state of both calls and
/// of the opening run. `v1` stood when the inner call ran, and `c` is bound again when it ends.
#[test]
fn the_nearest_result_gives_the_opening_run_s_revision() {
    let program = recovering();
    let mut unchanged = Run::new(&program, "p");
    unchanged.made("root", &at("w", 1), "plan", "v1");
    let mut redone = unchanged.clone();
    redone
        .passes("root", &[0])
        .made("root", &at("w", 2), "plan", "v2");
    let mut undone = unchanged.clone();
    undone.mark("v1", Validity::Invalidated);
    let mut both_undone = redone.clone();
    both_undone.mark("v2", Validity::Invalidated);
    let read = |sha: &str| RevisionRef {
        run: RunId("old".to_owned()),
        key: redone.key_of(sha),
    };

    let (c, inner) = (at("c", 1), at("inner", 1));
    // What `c` read when it ended, the opening run now, and what a call without a result gets.
    for (ended, origin, resolved) in [
        (None, &unchanged, Some("v1")),
        (None, &redone, Some("v2")),
        (None, &undone, None),
        (Some("v1"), &unchanged, Some("v1")),
        (Some("v1"), &redone, Some("v1")),
        (Some("v1"), &undone, Some("v1")),
        (Some("v2"), &redone, Some("v2")),
        (Some("v2"), &both_undone, Some("v2")),
    ] {
        for inner_finished in [false, true] {
            let mut run = Run::new(&program, "rec");
            run.opening = Some(origin.as_origin());
            run.enter("o1", "root", &c);
            if inner_finished {
                run.finished("o1", &inner, &[]);
                run.state.results.last_mut().unwrap().read = vec![read("v1")];
            }
            if let Some(sha) = ended {
                run.finished("root", &c, &[]);
                run.state.results.last_mut().unwrap().read = vec![read(sha)];
            }
            let of_inner = if inner_finished { Some("v1") } else { resolved };
            for (id, place, expected) in [("root", &c, resolved), ("o1", &inner, of_inner)] {
                let undo = below(place, REWIND);
                match expected {
                    Some(sha) => assert_eq!(
                        run.reads(id, &undo),
                        format!("plan={sha}"),
                        "{id}, c read {ended:?}, inner finished: {inner_finished}"
                    ),
                    None => assert_eq!(
                        run.cause(id, &undo),
                        absent("origin_run", Some("old"), "w:plan")
                    ),
                }
            }
        }
    }
}

/// A pipeline with the producers `x` and `y` around `s`, a sequence with the optional inputs `a`
/// from `x` and `b` from `y`, whose `rewind` chain reads both. `jump` can go on at `s`, and `end`
/// restarts at `jump`.
fn rewound(extra: Value, calls: Value) -> CompiledProgram {
    let with = json!({ "a": "$in.a", "b": "$in.b" });
    let mut actions = json!({
        "s": sequence(json!([{ "call": "r", "with": with }]), json!({
            "inputs": { "a": any(), "b": any() },
            "rewind": [{ "call": "r", "as": "undo", "with": with }],
        })),
        "made": agent(json!({
            "inputs": { "a": any(), "b": any() },
            "rewind": [{ "call": "r", "as": "undo", "with": with }],
        })),
    });
    for (name, action) in extra.as_object().unwrap() {
        actions[name] = action.clone();
    }
    program(actions, p(calls))
}

/// `x`, then the call `s` of `action` with `a` from `x`, and `end`, which restarts at `x`.
fn one_producer(action: &str) -> Value {
    json!([
        { "call": "w", "as": "x", "rounds": [from("end")] },
        { "call": action, "as": "s", "with": { "a": "x:plan" } },
        { "call": "r", "as": "end", "outcome": again("x") },
    ])
}

#[test]
fn a_rewind_reads_the_recorded_inputs_of_a_finished_call() {
    for action in ["made", "s"] {
        let program = rewound(json!({}), one_producer(action));
        let mut run = Run::new(&program, "p");
        run.made("root", &at("x", 1), "plan", "v1")
            .finished("root", &at("s", 1), &["v1"])
            .passes("root", &[0])
            .made("root", &at("x", 2), "plan", "v2");
        let undo = below(&at("s", 1), REWIND);
        assert_eq!(run.reads("root", &undo), "a=v1", "{action}");
        run.late();
        assert_eq!(run.reads("root", &undo), "a=v1", "{action}, late");
    }
}

#[test]
fn a_sequence_input_is_bound_in_the_parent() {
    let program = program(
        json!({
            "inner": sequence(
                json!([{ "call": "r", "with": { "a": "$in.a", "b": "$in.b" } }]),
                json!({
                    "inputs": { "a": any(), "b": any() },
                    "after": [{ "call": "r", "as": "hook", "with": { "a": "$in.a", "b": "$in.b" } }],
                }),
            ),
            "outer": sequence(
                json!([{ "call": "w" }, { "call": "inner", "with": { "a": "$in.a" } }]),
                json!({ "inputs": { "a": any() } }),
            ),
        }),
        p(json!([{ "call": "w" }, { "call": "outer", "with": { "a": "w:plan" } }])),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "v1")
        .enter("o1", "root", &at("outer", 1))
        .made("o1", &at("w", 1), "plan", "not this one")
        .enter("i1", "o1", &at("inner", 1));
    assert_eq!(run.reads("i1", &at("r", 1)), "a=v1");
    run.status("i1", FrameStatus::Left)
        .finished("o1", &at("inner", 1), &["v1"]);
    let hook = below(&at("inner", 1), own_after());
    assert_eq!(run.reads("o1", &hook), "a=v1");
}

#[test]
fn a_rewind_reads_the_inputs_of_an_unfinished_call() {
    let outer = sequence(
        json!([{ "call": "s", "as": "i", "with": { "a": "$in.a" } }]),
        json!({ "inputs": { "a": any() } }),
    );
    let program = rewound(
        json!({ "outer": outer }),
        json!([
            { "call": "w", "as": "x", "rounds": [from("end")] },
            { "call": "s", "with": { "a": "x:plan" } },
            { "call": "outer", "with": { "a": "x:plan" } },
            { "call": "r", "as": "end", "outcome": again("x") },
        ]),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .enter("s1", "root", &at("s", 1))
        .enter("o1", "root", &at("outer", 1))
        .enter("i1", "o1", &at("i", 1))
        .passes("root", &[0]);
    // First the parent's revision is stale, then also invalidated.
    for validity in [Validity::Valid, Validity::Invalidated] {
        run.mark("v1", validity);
        let direct = below(&at("s", 1), REWIND);
        assert_eq!(run.reads("root", &direct), "a=v1", "{validity:?}");
        let nested = below(&at("i", 1), REWIND);
        assert_eq!(run.reads("o1", &nested), "a=v1", "{validity:?}");
    }
}

#[test]
fn a_rewind_does_not_read_what_was_redone_since() {
    let program = rewound(json!({}), one_producer("s"));
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .enter("s1", "root", &at("s", 1))
        .status("s1", FrameStatus::Abandoned)
        .passes("root", &[0])
        .made("root", &at("x", 2), "plan", "v2")
        .finished("s1", &at("r", 1), &["v1"])
        .late();
    for run in [&run, &run.with_last_result_planned()] {
        assert_eq!(run.reads("root", &below(&at("s", 1), REWIND)), "a=v1");
    }
}

#[test]
fn a_rewind_s_input_is_never_a_late_output() {
    let outer = sequence(
        json!([
            { "call": "s", "with": { "a": "x:plan" }, "rounds": [from("x")] },
            { "call": "w", "as": "x", "outcome": again("s") },
        ]),
        json!({ "rewind": [{ "call": "r", "as": "direct", "with": { "a": "x:plan" } }] }),
    );
    let program = rewound(json!({ "outer": outer }), json!([{ "call": "outer" }]));
    let mut run = Run::new(&program, "p");
    run.enter("o1", "root", &at("outer", 1))
        .passes("o1", &[0, 0])
        .made("o1", &at("x", 1), "plan", "good")
        .made_as("o1", &at("x", 2), "plan", "late", Validity::Invalidated)
        .finished("o1", &at("x", 2), &[])
        .late()
        .enter("s3", "o1", &at("s", 3));
    for run in [&run, &run.with_last_result_planned()] {
        assert_eq!(run.reads("o1", &below(&at("s", 3), REWIND)), "a=good");
        let direct = below(&at("outer", 1), REWIND);
        assert_eq!(run.reads("root", &direct), "a=late");
    }
}

#[test]
fn a_rewind_s_input_is_not_from_later_in_the_same_pass() {
    let strict = sequence(
        json!([{ "call": "need", "with": { "plan": "$in.a" } }]),
        json!({
            "inputs": { "a": "plan" },
            "rewind": [{ "call": "need", "as": "undo", "with": { "plan": "$in.a" } }],
        }),
    );
    let ask = human(json!({ "outputs": { "plan": "plan" } }));
    let program = rewound(
        json!({ "strict": strict, "ask": ask }),
        json!([
            {
                "call": "ask",
                "timeouts": [{ "after": "1d", "then": [
                    { "call": "s", "with": { "a": "ask:plan", "b": "end:plan" } },
                ] }],
                "on_status": { "failed": [{ "call": "s", "with": { "a": "ask:plan", "b": "end:plan" } }, "stop"] },
                "rounds": [{ "from": "end", "max": 1, "exceeded": [
                    { "call": "strict", "with": { "a": "end:plan" } },
                    "skip",
                ] }],
            },
            { "call": "w", "as": "end", "outcome": again("ask") },
        ]),
    );
    let mut run = Run::new(&program, "p");
    let waiting = below(&at("ask", 1), PlaceChain::Timeout(0));
    let handler = below(&at("ask", 1), PlaceChain::SiteStatus(StatusKey::Failed));
    let cap = below(&at("end", 1), exceeded("ask", 0));
    run.made("root", &at("ask", 1), "plan", "answer")
        .made("root", &at("end", 1), "plan", "end")
        .enter("t1", "root", &waiting)
        .enter("h1", "root", &handler)
        .enter("c1", "root", &cap);
    assert_eq!(run.reads("root", &below(&waiting, REWIND)), "");
    assert_eq!(run.reads("root", &below(&handler, REWIND)), "a=answer");
    assert_eq!(run.reads("root", &below(&cap, REWIND)), "plan=end");
    // In pass 2 the timeout chain was given what pass 1 had made.
    run.passes("root", &[0]);
    let waiting = below(&at("ask", 2), PlaceChain::Timeout(0));
    run.enter("t2", "root", &waiting);
    assert_eq!(
        run.reads("root", &below(&waiting, REWIND)),
        "a=answer b=end"
    );
}

#[test]
fn a_rewind_s_forward_input_is_current_in_its_holder_s_pass() {
    let program = rewound(
        json!({}),
        json!([
            { "call": "r", "as": "jump", "rounds": [from("end")], "outcome": { "first": [{ "skip_to": "s" }] } },
            { "call": "w", "as": "x" },
            { "call": "s", "with": { "a": "x:plan" } },
            { "call": "r", "as": "end", "outcome": again("jump") },
        ]),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .enter("s1", "root", &at("s", 1))
        .enter("s2", "root", &at("s", 2))
        .passes("root", &[0, 0]);
    assert_eq!(run.reads("root", &below(&at("s", 2), REWIND)), "");
    assert_eq!(run.reads("root", &below(&at("s", 1), REWIND)), "a=v1");
}

#[test]
fn a_hook_of_a_sequence_action_is_rewound_with_the_inner_frame() {
    let outer = sequence(
        json!([
            { "call": "w", "as": "x", "rounds": [from("again")] },
            { "call": "r", "as": "again", "outcome": again("x") },
        ]),
        json!({ "after": [{ "call": "s", "with": { "a": "x:plan" } }] }),
    );
    let program = rewound(json!({ "outer": outer }), json!([{ "call": "outer" }]));
    let mut run = Run::new(&program, "p");
    let hook = below(&at("outer", 1), own_after());
    run.enter("o1", "root", &at("outer", 1))
        .passes("o1", &[0, 0])
        .made("o1", &at("x", 1), "plan", "v1")
        .made("o1", &at("x", 3), "plan", "v3")
        .mark("v3", Validity::Invalidated)
        .enter("s1", "root", &hook);
    assert_eq!(run.reads("root", &below(&hook, REWIND)), "a=v3");
    // What the frame's last pass had made stale was absent for the hook.
    run.state.revisions.pop();
    assert_eq!(run.reads("root", &below(&hook, REWIND)), "");
}

#[test]
fn a_sequence_in_a_rewind_chain_passes_the_exception_up() {
    let undoing = sequence(
        json!([
            { "call": "w", "as": "y" },
            { "call": "r", "with": { "a": "$in.a", "b": "y:plan" } },
        ]),
        json!({ "inputs": { "a": any() } }),
    );
    let outer = sequence(
        json!([{ "call": "w", "as": "x" }]),
        json!({ "rewind": [{ "call": "undoing", "with": { "a": "x:plan" } }] }),
    );
    let program = rewound(
        json!({ "undoing": undoing, "outer": outer }),
        json!([{ "call": "outer" }]),
    );
    let mut run = Run::new(&program, "p");
    run.enter("o1", "root", &at("outer", 1))
        .made_as("o1", &at("x", 1), "plan", "undone", Validity::Invalidated)
        .status("o1", FrameStatus::Abandoned)
        .enter("u1", "root", &below(&at("outer", 1), REWIND))
        .made("u1", &at("y", 1), "plan", "own");
    assert_eq!(run.reads("u1", &at("r", 1)), "a=undone b=own");
    run.mark("own", Validity::Invalidated);
    assert_eq!(run.reads("u1", &at("r", 1)), "a=undone");
}

/// A late job of the undone frame can end while the sequence that undoes it still runs.
#[test]
fn a_finished_call_keeps_its_input_while_its_sequence_is_rewinding() {
    let undoing = sequence(
        json!([{ "call": "hooked", "with": { "a": "$in.a" } }, { "call": "r", "with": { "a": "$in.a" } }]),
        json!({ "inputs": { "a": any() } }),
    );
    let outer = sequence(
        json!([
            { "call": "r", "as": "jump", "rounds": [from("x")], "outcome": { "first": [{ "skip_to": "x" }] } },
            { "call": "w", "as": "x", "outcome": again("jump") },
        ]),
        json!({ "rewind": [{ "call": "undoing", "with": { "a": "x:plan" } }] }),
    );
    let hooked = agent(json!({
        "inputs": { "a": any() },
        "after": [{ "call": "r", "with": { "a": "$in.a" } }],
    }));
    let program = rewound(
        json!({ "hooked": hooked, "undoing": undoing, "outer": outer }),
        json!([{ "call": "outer" }]),
    );
    let hook = below(&at("hooked", 1), own_after());
    for (stood, read) in [(true, "a=good"), (false, "")] {
        let mut run = Run::new(&program, "p");
        run.enter("o1", "root", &at("outer", 1))
            .passes("o1", &[0])
            .status("o1", FrameStatus::Abandoned)
            .enter("u1", "root", &below(&at("outer", 1), REWIND));
        if stood {
            run.made_as("o1", &at("x", 1), "plan", "good", Validity::Invalidated);
        }
        assert_eq!(run.reads("u1", &at("hooked", 1)), read);
        let recorded: &[&str] = if stood { &["good"] } else { &[] };
        run.finished("u1", &at("hooked", 1), recorded)
            .made_as("o1", &at("x", 2), "plan", "late", Validity::Invalidated)
            .finished("o1", &at("x", 2), &[])
            .late();
        assert_eq!(run.reads("u1", &hook), read);
        // The next call of the sequence, bound for the first time, reads the late output.
        assert_eq!(run.reads("u1", &at("r", 1)), "a=late");
    }
}

/// `m`, whose `before` hook reads its input `a` and whose `on_status` handlers read `b` and `a`.
fn handled(a: Value) -> CompiledProgram {
    let m = agent(json!({
        "inputs": { "a": any(), "b": any() },
        "outputs": { "plan": "plan" },
        "before": [{ "call": "r", "as": "hook", "with": { "a": "$in.a" } }],
        "on_status": { "failed": [
            { "call": "r", "as": "other", "with": { "b": "$in.b" } },
            { "call": "r", "as": "same", "with": { "a": "$in.a" } },
            "stop",
        ] },
    }));
    let calls =
        json!([{ "call": "w", "as": "x" }, { "call": "m", "with": { "a": a, "b": "x:plan" } }]);
    let old = json!([{ "call": "w" }, { "call": "r", "outcome": { "first": ["rematch"] } }]);
    program(
        json!({ "m": m }),
        json!({ "p": pipeline("Task", calls), "q": pipeline("Feature", old) }),
    )
}

#[test]
fn a_result_that_was_never_bound_does_not_count() {
    let program = handled(json!("x:plan"));
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1").ended(
        "root",
        &at("m", 1),
        ResultEnd::LostAttempt,
        &[],
    );
    let hook = below(&at("m", 1), PlaceChain::ActionBefore);
    assert_eq!(run.reads("root", &hook), "a=v1");

    let program = handled(json!({ "provided": "previous_run", "ref": "w:plan" }));
    let cause = absent("previous_run", None, "w:plan");
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1");
    assert_eq!(run.cause("root", &at("m", 1)), cause);
    run.ended("root", &at("m", 1), failed(Some(cause.clone())), &[]);
    assert_eq!(run.reads("root", &below(&at("m", 1), own_failed())), "b=v1");
    let same = nth(&at("m", 1), own_failed(), 1);
    assert_eq!(run.cause("root", &same), cause);
}

#[test]
fn the_first_result_of_a_call_counts() {
    let program = handled(json!("x:plan"));
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .finished("root", &at("m", 1), &["v1"])
        .ended("root", &at("m", 1), failed(None), &[]);
    let handler = below(&at("m", 1), own_failed());
    assert_eq!(run.reads("root", &handler), "b=v1");
}

#[test]
fn an_output_without_a_result_is_an_error() {
    let program = handled(json!("x:plan"));
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .made("root", &at("m", 1), "plan", "v2");
    let handler = below(&at("m", 1), own_failed());
    assert_eq!(
        bind(&run.view(), &stored("root"), &handler),
        Err(BindError::NoResult(stored("root"), at("m", 1)))
    );
}

fn refused() -> ResultEnd {
    failed(Some(Cause::CrossesMerge {
        restart: name("x"),
    }))
}

#[test]
fn a_refusal_that_names_no_revision_does_not_count() {
    let program = handled(json!({ "provided": "previous_run", "ref": "w:plan" }));
    let cause = absent("previous_run", None, "w:plan");
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .ended("root", &at("m", 1), failed(Some(cause.clone())), &[])
        .ended("root", &at("m", 1), refused(), &[]);
    assert_eq!(run.reads("root", &below(&at("m", 1), own_failed())), "b=v1");
    let same = nth(&at("m", 1), own_failed(), 1);
    assert_eq!(run.cause("root", &same), cause);
}

#[test]
fn a_refusal_as_the_only_result_gives_what_it_names() {
    let program = handled(json!("x:plan"));
    let mut run = Run::new(&program, "p");
    run.made("root", &at("x", 1), "plan", "v1")
        .ended("root", &at("m", 1), refused(), &["v1"])
        .passes("root", &[0])
        .made("root", &at("x", 2), "plan", "v2");
    let same = nth(&at("m", 1), own_failed(), 1);
    assert_eq!(run.reads("root", &same), "a=v1");
    assert_eq!(run.reads("root", &below(&at("m", 1), own_failed())), "b=v1");
}

// ── Recording and the review facts ───────────────────────────────────────────────────────────

/// The facts of a produced revision.
fn facts(source: &RevisionSource) -> (bool, Judged, Option<RevisionRef>) {
    match source {
        RevisionSource::Produced {
            at_review_cap,
            judged,
            responds_to,
        } => (*at_review_cap, judged.clone(), responds_to.clone()),
        RevisionSource::Copy { .. } => panic!("a copy has no facts of its own"),
    }
}

#[test]
fn two_hooks_with_one_action_give_two_revisions() {
    let program = program(
        json!({}),
        p(json!([{ "call": "r", "as": "c", "before": ["w"], "after": ["w"] }])),
    );
    let before = below(&at("c", 1), PlaceChain::SiteBefore);
    let after = below(&at("c", 1), site_after());
    let mut run = Run::new(&program, "p");
    run.record(
        "root",
        &before,
        &Bound::default(),
        false,
        &[("plan", "one")],
    );
    let mut later = run.clone();
    run.record("root", &after, &Bound::default(), false, &[("plan", "two")]);
    assert_eq!(
        run.planned(),
        [("one", Validity::Superseded), ("two", Validity::Valid)]
    );
    assert_eq!(run.plan.validities, []);
    let [one, two] = &run.plan.revisions[..] else {
        panic!("two revisions");
    };
    assert_ne!(one.revision.key.place, two.revision.key.place);
    let mut same = two.clone();
    same.revision.key.place = one.revision.key.place.clone();
    same.revision.sha256 = one.revision.sha256.clone();
    same.revision.validity = one.revision.validity;
    assert_eq!(same, *one);

    // The same with the first one stored.
    later.apply();
    let first = later.key_of("one");
    later.record("root", &after, &Bound::default(), false, &[("plan", "two")]);
    assert_eq!(later.planned(), [("two", Validity::Valid)]);
    assert_eq!(later.plan.validities, [(first, Validity::Superseded)]);
}

/// `cap`, a human action that judges the review bound to `findings`; `own_cap` does so for a
/// project's own review kind, and `both` takes two reviews and declares no evidence.
fn caps() -> Value {
    let cap = |kind: &str| {
        human(json!({
            "inputs": { "findings": kind },
            "outputs": { "record": "approval_record" },
            "outcomes": ["accept", "other"],
            "evidence": { "subject": "findings", "pass": ["accept"] },
        }))
    };
    json!({
        "cap": cap("review_result"),
        "own_cap": cap("own_review"),
        "own": agent(json!({
            "inputs": { "plan": "plan" },
            "outputs": { "findings": "own_review" },
            "outcomes": ["done", "again"],
        })),
        "both": human(json!({
            "inputs": { "x": "review_result", "y": "review_result" },
            "outputs": { "record": "approval_record" },
        })),
        "caps": sequence(
            json!([{ "call": "cap", "with": { "findings": "$in.findings" } }]),
            json!({ "inputs": { "findings": "review_result" } }),
        ),
    })
}

impl Run<'_> {
    /// The revision with the sha256 `sha` is of the kind `kind`.
    fn kind(&mut self, sha: &str, kind: &str) -> &mut Self {
        let mut all = self.state.revisions.iter_mut();
        all.find(|r| r.sha256.0 == sha).unwrap().kind = name(kind);
        self
    }
}

#[test]
fn a_call_in_a_review_s_exceeded_chain_is_at_the_review_cap() {
    let cap = |call: &str| json!({ "call": call, "with": { "findings": "judge:findings" } });
    let program = program(
        caps(),
        json!({
            "p": pipeline("Task", json!([
                { "call": "w", "rounds": [
                    { "from": "judge", "max": 1, "exceeded": [cap("cap"), cap("caps"), "skip"] },
                    { "from": "gate", "max": 1, "exceeded": [cap("cap"), "skip"] },
                ] },
                {
                    "call": "review",
                    "as": "judge",
                    "with": { "subject": "w:plan" },
                    "outcome": { "change_request": [{ "restart": "w" }], "no_findings": [cap("cap")] },
                },
                { "call": "r", "as": "gate", "outcome": again("w") },
                { "call": "both", "with": { "x": "judge:findings", "y": "judge:findings" } },
            ])),
            "q": pipeline("Feature", json!([
                { "call": "w", "rounds": [
                    { "from": "judge", "max": 1, "exceeded": [cap("own_cap"), "skip"] },
                ] },
                { "call": "own", "as": "judge", "with": { "plan": "w:plan" }, "outcome": again("w") },
            ])),
        }),
    );
    let mut run = Run::new(&program, "p");
    let judge = at("judge", 1);
    run.made("root", &judge, "findings", "review")
        .kind("review", "review_result");
    let review = run.reference("review");
    let sequence = nth(&judge, exceeded("w", 0), 1);
    run.enter("caps1", "root", &sequence);
    let places = [
        ("root", below(&judge, exceeded("w", 0)), true),
        ("root", below(&judge, on("no_findings")), false),
        ("root", below(&at("gate", 1), exceeded("w", 1)), false),
        ("caps1", at("cap", 1), false),
    ];
    for (frame, place, at_cap) in places {
        let source = run.clone().source(frame, &place, "record");
        assert_eq!(
            facts(&source),
            (at_cap, Judged::AsReferred, Some(review.clone())),
            "{place:?}"
        );
    }
    let source = run.source("root", &at("both", 1), "record");
    assert_eq!(
        facts(&source),
        (false, Judged::Nothing, None),
        "two reviews"
    );

    let mut run = Run::new(&program, "q");
    run.made("root", &judge, "findings", "review")
        .kind("review", "own_review");
    let review = run.reference("review");
    let source = run.source("root", &below(&judge, exceeded("w", 0)), "record");
    assert_eq!(facts(&source), (true, Judged::AsReferred, Some(review)));
}

#[test]
fn nested_exceeded_chains_are_at_the_cap_of_their_site() {
    let cap = json!({ "call": "cap", "with": { "findings": "judge:findings" } });
    let program = program(
        caps(),
        p(json!([
            { "call": "w", "as": "first", "rounds": [
                { "from": "judge", "max": 1, "exceeded": [cap, "skip"] },
            ] },
            { "call": "w", "as": "second", "rounds": [
                { "from": "judge", "max": 1, "exceeded": [
                    { "call": "r", "outcome": { "again": [{ "restart": "first" }] } },
                    "skip",
                ] },
            ] },
            {
                "call": "review",
                "as": "judge",
                "with": { "subject": "second:plan" },
                "outcome": { "change_request": [{ "restart": "second" }] },
            },
        ])),
    );
    let mut run = Run::new(&program, "p");
    let judge = at("judge", 1);
    run.made("root", &judge, "findings", "review")
        .kind("review", "review_result");
    let review = run.reference("review");
    let outer = below(&judge, exceeded("second", 0));
    let source = run.source("root", &below(&outer, exceeded("first", 0)), "record");
    assert_eq!(facts(&source), (true, Judged::AsReferred, Some(review)));
}

#[test]
fn an_output_says_what_was_judged() {
    let mut actions = caps();
    let evidence = |subject: Value| json!({ "subject": subject, "pass": ["done"] });
    actions["triage"] = agent(json!({
        "outputs": { "note": "notes" },
        "outcomes": ["done"],
        "evidence": evidence(json!({ "provided": "pr_diff" })),
    }));
    actions["answer"] = agent(json!({
        "inputs": { "said": "steer" },
        "outputs": { "note": "notes" },
        "outcomes": ["done"],
        "evidence": evidence(json!("said")),
    }));
    let judge = |as_: &str, subject: Value| json!({ "call": "review", "as": as_, "with": { "subject": subject } });
    let program = program(
        actions,
        json!({ "p": {
            "trigger": { "comment": { "issue": { "type": "Task" }, "kind": "any", "author": "any" } },
            "state": "implementing",
            "calls": [
                { "call": "w" },
                judge("plan", json!("w:plan")),
                judge("diff", json!({ "provided": "pr_diff" })),
                judge("delta", json!({ "provided": "pr_delta" })),
                { "call": "triage" },
                { "call": "cap", "with": { "findings": "plan:findings" } },
                { "call": "answer", "with": { "said": { "provided": "comment" } } },
                { "call": "r", "with": { "a": "w:plan" } },
            ],
        } }),
    );
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "v1")
        .made("root", &at("plan", 1), "findings", "review")
        .kind("review", "review_result");
    let plan = Judged::Artefact {
        kind: name("plan"),
        sha256: Sha256("v1".to_owned()),
    };
    let cases = [
        ("plan", "findings", plan),
        ("diff", "findings", Judged::PrDiff),
        ("delta", "findings", Judged::PrDelta),
        ("triage", "note", Judged::PrDiff),
        ("cap", "record", Judged::AsReferred),
        ("answer", "note", Judged::Nothing),
        ("r", "note", Judged::Nothing),
    ];
    for (site, output, judged) in cases {
        let source = run.clone().source("root", &at(site, 1), output);
        assert_eq!(facts(&source).1, judged, "{site}");
    }
}

/// `w`, then `judge`, whose review loop ends in `cap`.
fn review_loop() -> CompiledProgram {
    program(
        caps(),
        p(json!([
            { "call": "w", "rounds": [{ "from": "judge", "max": 1, "exceeded": [
                { "call": "cap", "with": { "findings": "judge:findings" } },
                "skip",
            ] }] },
            {
                "call": "review",
                "as": "judge",
                "with": { "subject": "w:plan" },
                "outcome": { "change_request": [{ "restart": "w" }] },
            },
        ])),
    )
}

#[test]
fn a_late_output_refers_to_nothing() {
    let program = review_loop();
    let mut run = Run::new(&program, "p");
    run.made("root", &at("judge", 1), "findings", "review")
        .kind("review", "review_result");
    let cap = below(&at("judge", 1), exceeded("w", 0));
    run.made("root", &cap, "record", "an earlier record");
    let inputs = run.bound("root", &cap);
    let late = below(&at("judge", 2), exceeded("w", 0));
    run.record("root", &late, &inputs, true, &[("record", "late")]);
    let planned = &run.plan.revisions[0];
    assert_eq!(facts(&planned.source), (false, Judged::Nothing, None));
    assert_eq!(planned.revision.validity, Validity::Invalidated);
    assert_eq!(run.plan.validities, []);
}

#[test]
fn a_late_review_names_the_plan_it_read() {
    let program = review_loop();
    let mut run = Run::new(&program, "p");
    run.made("root", &at("w", 1), "plan", "old");
    let inputs = run.bound("root", &at("judge", 1));
    run.passes("root", &[0])
        .made("root", &at("w", 2), "plan", "new");
    run.record(
        "root",
        &at("judge", 1),
        &inputs,
        true,
        &[("findings", "late")],
    );
    let planned = &run.plan.revisions[0];
    let old = Judged::Artefact {
        kind: name("plan"),
        sha256: Sha256("old".to_owned()),
    };
    assert_eq!(facts(&planned.source), (false, old, None));
    assert_eq!(planned.revision.kind, name("review_result"));
    assert_eq!(planned.revision.validity, Validity::Invalidated);
    assert_eq!(run.plan.validities, []);
}

/// The sequence `inner` around `w`, `outer` around `inner`, and `need` after `outer`.
fn nested() -> CompiledProgram {
    let output = |from: &str| json!({ "outputs": { "plan": { "kind": "plan", "from": from } } });
    program(
        json!({
            "inner": sequence(json!([{ "call": "w" }]), output("w:plan")),
            "outer": sequence(json!([{ "call": "inner" }]), output("inner:plan")),
        }),
        p(json!([
            { "call": "outer" },
            { "call": "need", "with": { "plan": "outer:plan" } },
        ])),
    )
}

#[test]
fn a_sequence_s_output_is_a_copy_after_its_original() {
    let program = nested();
    let mut run = Run::new(&program, "p");
    run.enter("o1", "root", &at("outer", 1))
        .enter("i1", "o1", &at("inner", 1));
    let original = run.record(
        "i1",
        &at("w", 1),
        &Bound::default(),
        false,
        &[("plan", "v1")],
    );
    let copies = run.copy("i1");
    let [first, copy] = &run.plan.revisions[..] else {
        panic!("an original and its copy: {:#?}", run.plan.revisions);
    };
    assert_eq!(original, std::slice::from_ref(&first.revision.key));
    let expected = RevisionKey {
        frame: frame("o1"),
        place: at("inner", 1),
        path: CallPath::parse("p/outer/inner").unwrap(),
        output: name("plan"),
    };
    assert_eq!(copies, std::slice::from_ref(&expected));
    assert_eq!(copy.revision.key, expected);
    assert_eq!(copy.revision.kind, name("plan"));
    assert_eq!(copy.revision.sha256, first.revision.sha256);
    assert_eq!(copy.revision.validity, Validity::Valid);
    let of = RevisionRef {
        run: run.state.run.clone(),
        key: first.revision.key.clone(),
    };
    assert_eq!(copy.source, RevisionSource::Copy { of });
    let mut root = run.clone();
    assert_eq!(root.copy("root"), [], "a pipeline declares no output");
}

#[test]
fn nested_sequences_copy_from_the_inside_out() {
    let program = nested();
    let mut run = Run::new(&program, "p");
    run.enter("o1", "root", &at("outer", 1))
        .enter("i1", "o1", &at("inner", 1));
    run.record(
        "i1",
        &at("w", 1),
        &Bound::default(),
        false,
        &[("plan", "v1")],
    );
    run.copy("i1");
    run.copy("o1");
    let paths: Vec<String> = run
        .plan
        .revisions
        .iter()
        .map(|planned| planned.revision.key.path.to_string())
        .collect();
    assert_eq!(paths, ["p/outer/inner/w", "p/outer/inner", "p/outer"]);
    for pair in run.plan.revisions.windows(2) {
        let of = RevisionRef {
            run: run.state.run.clone(),
            key: pair[0].revision.key.clone(),
        };
        assert_eq!(pair[1].source, RevisionSource::Copy { of });
    }
    let read = run.bound("root", &at("need", 1)).read();
    assert_eq!(read[0].key, run.plan.revisions[2].revision.key);
}

#[test]
fn an_exit_copies_only_the_outputs_the_frame_has() {
    let program = program(
        json!({ "s": sequence(json!([
            { "call": "w", "as": "kept", "rounds": [from("end")] },
            { "call": "w", "as": "stale", "rounds": [from("end")] },
            { "call": "w", "as": "marked", "outcome": { "again": [{ "exit": "early" }] } },
            { "call": "r", "as": "end", "outcome": { "again": [{ "restart": "stale" }], "first": [{ "restart": "kept" }] } },
        ]), json!({
            "outcomes": ["done", "early"],
            "outputs": {
                "kept": { "kind": "plan", "from": "kept:plan" },
                "stale": { "kind": "plan", "from": "stale:plan" },
                "marked": { "kind": "plan", "from": "marked:plan" },
            },
        })) }),
        p(json!([{ "call": "s", "outcome": { "early": [] } }])),
    );
    let mut run = Run::new(&program, "p");
    run.enter("s1", "root", &at("s", 1))
        .passes("s1", &[1])
        .made("s1", &at("kept", 1), "plan", "kept")
        .made("s1", &at("stale", 1), "plan", "stale")
        .made("s1", &at("marked", 2), "plan", "marked");
    let outputs = |keys: Vec<RevisionKey>| {
        let names: Vec<String> = keys.iter().map(|key| key.output.to_string()).collect();
        names.join(" ")
    };
    assert_eq!(outputs(run.clone().copy("s1")), "kept marked");
    let marked = run.key_of("marked");
    run.plan.validities.push((marked, Validity::Invalidated));
    assert_eq!(outputs(run.copy("s1")), "kept");
}

// ── Facts from the results ───────────────────────────────────────────────────────────────────

fn lost() -> ResultEnd {
    ResultEnd::LostAttempt
}

#[test]
fn a_charge_stays_until_its_own_call_finishes() {
    let program = program(
        json!({ "hook": agent(json!({})) }),
        p(json!([
            { "call": "w", "rounds": [from("c")] },
            { "call": "r", "as": "c", "before": ["hook"], "after": ["hook"], "outcome": again("w") },
        ])),
    );
    let before = |pass| below(&at("c", pass), PlaceChain::SiteBefore);
    let after = |pass| below(&at("c", pass), site_after());
    let charged =
        |run: &Run<'_>, place: &CallPlace| charged_attempts(&run.view(), &stored("root"), place);
    let mut run = Run::new(&program, "p");
    run.ended("root", &after(1), lost(), &[])
        .finished("root", &at("w", 2), &[])
        .finished("root", &before(2), &[]);
    // The charge of pass 1 counts in pass 2, also when the hook holds another outcome.
    let mut other = after(2);
    other.steps[0].chain = PlaceChain::SiteAfter {
        outcome: Outcome::parse("again").unwrap(),
    };
    for place in [after(2), other] {
        assert_eq!(charged(&run, &place), 1, "{place:?}");
    }
    assert_eq!(charged(&run, &before(2)), 0);
    assert_eq!(charged(&run, &at("c", 2)), 0);

    let mut lost_again = run.clone();
    lost_again.ended("root", &after(2), lost(), &[]);
    assert_eq!(charged(&lost_again, &after(3)), 2);
    let planned = lost_again.with_last_result_planned();
    assert_eq!(charged(&planned, &after(3)), 2, "the new loss is planned");

    for end in [ResultEnd::Outcome(done()), failed(None)] {
        let mut ended = run.clone();
        ended.ended("root", &after(2), end, &[]);
        assert_eq!(charged(&ended, &after(3)), 0);
        let planned = ended.with_last_result_planned();
        assert_eq!(charged(&planned, &after(3)), 0, "the finish is planned");
    }
}

#[test]
fn a_late_result_neither_charges_nor_clears() {
    let program = feedback();
    let mut run = Run::new(&program, "p");
    run.ended("root", &at("mid", 1), lost(), &[]);
    for end in [ResultEnd::Outcome(done()), lost(), ResultEnd::Suspended] {
        let mut run = run.clone();
        run.ended("root", &at("mid", 1), end.clone(), &[]).late();
        let charged = charged_attempts(&run.view(), &stored("root"), &at("mid", 2));
        assert_eq!(charged, 1, "{end:?}");
    }
}

/// The merges `run` reports, by their place.
fn merges<'r>(run: &'r Run<'_>) -> Vec<&'r CallPlace> {
    committed_merges(&run.view())
        .map(|merge| merge.place)
        .collect()
}

#[test]
fn the_last_push_and_a_committed_merge_come_from_the_results() {
    let program = feedback();
    let mut run = Run::new(&program, "p");
    let pushed = |head: &str| ReportedFact::Pushed(RevId(head.to_owned()));
    let push = |run: &Run<'_>| last_push(&run.view()).map(|p| (p.at, p.head.0.clone(), p.late));
    run.finished("root", &at("write", 1), &[]);
    assert_eq!(push(&run), None);
    run.finished("root", &at("mid", 1), &[])
        .reports(pushed("h1"));
    assert_eq!(push(&run), Some((1, "h1".to_owned(), false)));
    run.finished("root", &at("judge", 1), &[])
        .finished("root", &at("mid", 2), &[])
        .reports(pushed("h2"));
    assert_eq!(push(&run), Some((3, "h2".to_owned(), false)));

    // A merge that ends without the fact was refused, whatever its outcome.
    let conflict = ResultEnd::Outcome(Outcome::parse("conflict").unwrap());
    run.ended("root", &at("write", 2), conflict, &[]);
    assert_eq!(merges(&run), [] as [&CallPlace; 0]);
    run.finished("root", &at("write", 3), &[])
        .late()
        .reports(ReportedFact::MergeCommitted);
    assert_eq!(merges(&run), [&at("write", 3)]);

    // The redone call has finished before the old job reports its push.
    run.finished("root", &at("mid", 1), &[])
        .late()
        .reports(pushed("h0"));
    assert_eq!(push(&run), Some((6, "h0".to_owned(), true)));
}

#[test]
fn a_step_sees_the_push_and_the_merge_it_has_recorded() {
    let program = feedback();
    let mut run = Run::new(&program, "p");
    let head = RevId("h1".to_owned());
    run.finished("root", &at("write", 1), &[])
        .finished("root", &at("mid", 1), &[])
        .reports(ReportedFact::Pushed(head.clone()))
        .reports(ReportedFact::MergeCommitted);
    let run = run.with_last_result_planned();
    let push = Push {
        at: 1,
        head: &head,
        late: false,
    };
    assert_eq!(last_push(&run.view()), Some(push));
    assert_eq!(merges(&run), [&at("mid", 1)]);
}
