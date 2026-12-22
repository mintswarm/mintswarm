//! A test applier and a scripted driver for `engine::step`.
//!
//! The applier writes a whole plan into a run's state as a writer would, in a test-only order: it
//! mints `f-N`, `j-N` and `r-N` in order, and applies jobs, edges, deletions, the finished job's
//! fate, frames, revisions, resources and results. The driver ends the first job that nothing
//! blocks from a script, by call path and visit, and checks at every step that the step gives
//! the same result twice and for the state read back from its JSON.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::engine::{
    Advanced, Bound, Closing, EdgeEnd, EnteredBy, EscalationAnswer, Fate, Finished, Frame,
    FrameRef, FrameState, InteractionKind, Invocations, JobEnd, JobRef, JobResult, LiveJob,
    LiveWork, NewFrame, NewResource, Owner, PayloadChange, Plan, Planned, PlannedWork, PreviousRun,
    RecordedResult, ReportedFact, Resource, Revision, RevisionKey, RunEnding, RunState, StepError,
    Validity, step,
};
use mintswarm_domain::ids::{FrameId, JobId, ResourceId, RunId};
use mintswarm_domain::pipeline::builtins;
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, PlacedCall, ProgramFrameKey, Sha256,
};
use mintswarm_domain::pipeline::{CallPath, Name, Outcome, StatusKey};
use serde_json::json;

use super::against_the_simulation::{Lcg, Visits};

/// The job ends after which a scripted criterion drive gives up.
pub(super) const DRIVE_LIMIT: usize = 1000;

/// The run every drive runs.
pub(super) const RUN: &str = "run-1";

/// An outcome no call resolves.
const UNKNOWN: &str = "no_such_outcome";

/// How a drive stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Halt {
    /// The run is closing or closed.
    Ended,
    /// No job is ready: the run waits on a person, or on a job no drive ends.
    Waiting,
    /// The drive reached its bound.
    Limit,
}

/// The outcomes, statuses and other ends of each visit of each call.
#[derive(Debug, Clone, Default)]
pub(super) struct Script {
    /// The outcome of each visit.
    pub(super) visits: Visits,
    /// The visits that end with a status instead.
    pub(super) statuses: BTreeMap<(CallPath, u32), StatusKey>,
    /// A generator that, when present, ends some visits with a status or an unknown outcome.
    pub(super) chaos: Option<u64>,
}

impl Script {
    pub(super) fn outcome(mut self, path: &str, outcome: &str) -> Script {
        self.visits
            .defaults
            .insert(super::path(path), super::outcome(outcome));
        self
    }

    pub(super) fn visit(mut self, path: &str, visit: u32, outcome: &str) -> Script {
        self.visits
            .overrides
            .insert((super::path(path), visit), super::outcome(outcome));
        self
    }

    pub(super) fn status(mut self, path: &str, visit: u32, status: StatusKey) -> Script {
        self.statuses.insert((super::path(path), visit), status);
        self
    }
}

/// One step of a drive: the state it read, its input and its plan.
#[derive(Debug, Clone)]
pub(super) struct Stepped {
    pub(super) before: RunState,
    pub(super) finished: Finished,
    pub(super) plan: Plan,
    pub(super) after: RunState,
    /// Whether the run was closed before the step.
    pub(super) closed_before: bool,
    /// Whether the plan closed the run.
    pub(super) closed: bool,
}

/// A driven run.
pub(super) struct Drive<'p> {
    pub(super) program: &'p CompiledProgram,
    pub(super) state: RunState,
    pub(super) opening: Option<PreviousRun>,
    /// The ending the run closed with, once a plan closes it.
    pub(super) closed: Option<RunEnding>,
    /// The kept jobs that wait to be re-opened.
    pub(super) kept: BTreeSet<JobId>,
    /// What each planned call job carries.
    pub(super) bindings: BTreeMap<JobId, Bound>,
    /// The visits of each call path so far.
    pub(super) seen: BTreeMap<CallPath, u32>,
    pub(super) history: Vec<Stepped>,
    pub(super) script: Script,
    /// The job ends so far.
    pub(super) ends: usize,
    /// Whether to write and read back the state after every step.
    pub(super) read_back: bool,
    minted: usize,
    drafts: BTreeSet<FrameId>,
    chaos: Option<Lcg>,
}

fn frame_id(text: &str) -> FrameId {
    FrameId(text.to_owned())
}

pub(super) fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

/// The state of a run that has not started: its root frame and the item's `release`.
fn empty_state(pipeline: &str) -> RunState {
    RunState {
        run: RunId(RUN.to_owned()),
        closing: None,
        frames: vec![Frame {
            id: frame_id("f-0"),
            path: CallPath(vec![name(pipeline)]),
            entered_by: None,
            state: FrameState::entered(),
        }],
        revisions: Vec::new(),
        resources: Vec::new(),
        results: Vec::new(),
        jobs: vec![LiveJob {
            id: JobId("j-0".to_owned()),
            leased: false,
            work: LiveWork::Release,
            blocks: Vec::new(),
        }],
        previous: None,
    }
}

/// An opening run whose root frame of `implementation` produced `plan:plan`, which the recovery
/// pipelines read through `origin_run`.
pub(super) fn opening_run() -> PreviousRun {
    let root = frame_id("o-0");
    PreviousRun {
        run: RunId("run-0".to_owned()),
        frames: vec![Frame {
            id: root.clone(),
            path: CallPath(vec![name("implementation")]),
            entered_by: None,
            state: FrameState::entered(),
        }],
        revisions: vec![Revision {
            key: RevisionKey {
                frame: root,
                place: CallPlace {
                    pass: 1,
                    site: name("plan"),
                    steps: Vec::new(),
                },
                path: super::path("implementation/plan"),
                output: name("plan"),
            },
            kind: name("plan"),
            sha256: Sha256("opening-plan".to_owned()),
            validity: Validity::Valid,
        }],
        results: Vec::new(),
    }
}

impl<'p> Drive<'p> {
    /// Starts a run of `pipeline`: plans its first site, entering the frames of sequence calls
    /// that stand first, as the run's entry would.
    pub(super) fn start(program: &'p CompiledProgram, pipeline: &str, script: Script) -> Drive<'p> {
        let chaos = script.chaos.map(Lcg);
        let mut drive = Drive {
            program,
            state: empty_state(pipeline),
            opening: None,
            closed: None,
            kept: BTreeSet::new(),
            bindings: BTreeMap::new(),
            seen: BTreeMap::new(),
            history: Vec::new(),
            script,
            ends: 0,
            read_back: false,
            minted: 1,
            drafts: BTreeSet::new(),
            chaos,
        };
        if ["fix_checks", "resolve_conflict", "address_changes"].contains(&pipeline) {
            drive.opening = Some(opening_run());
        }
        drive.enter_first(frame_id("f-0"));
        drive
    }

    /// Plans the first site of `frame`, and of each frame a sequence there enters.
    fn enter_first(&mut self, mut frame: FrameId) {
        loop {
            let key = self.key(&frame);
            let list = self.program.frame(&key).unwrap();
            let place = CallPlace {
                pass: 1,
                site: site_name(&list.sites[0]),
                steps: Vec::new(),
            };
            let mut plan = Plan::default();
            let invocations = Invocations {
                program: self.program,
                state: &self.state,
                opening: self.opening.as_ref(),
                finished: None,
            };
            let advanced = invocations
                .plan_call(&mut plan, &FrameRef::Stored(frame.clone()), &place)
                .unwrap();
            match advanced {
                Advanced::Goes => {
                    self.apply(&plan, None);
                    return;
                }
                Advanced::Enter {
                    frame: parent,
                    place,
                } => {
                    let path = self.placed(&frame, &place).path;
                    plan.frames.push(NewFrame {
                        path,
                        entered_by: Some(EnteredBy { parent, place }),
                        state: FrameState::entered(),
                    });
                    self.apply(&plan, None);
                    frame = self.state.frames.last().unwrap().id.clone();
                }
                other => panic!("the first site gives {other:?}"),
            }
        }
    }

    /// The key of `frame` in the program.
    pub(super) fn key(&self, frame: &FrameId) -> ProgramFrameKey {
        let mut entered = Vec::new();
        let mut at = frame.clone();
        let root = loop {
            let seen = self.state.frames.iter().find(|f| f.id == at).unwrap();
            match &seen.entered_by {
                Some(by) => {
                    entered.push(by.place.clone());
                    at = by.parent.clone();
                }
                None => break seen.path.0[0].clone(),
            }
        };
        let mut key = self.program.root_frame(&root).unwrap();
        for place in entered.into_iter().rev() {
            key = self
                .program
                .resolve_place(&key, &place)
                .unwrap()
                .expands
                .unwrap();
        }
        key
    }

    /// The call at `place` in `frame`.
    pub(super) fn placed(&self, frame: &FrameId, place: &CallPlace) -> PlacedCall<'p> {
        let key = self.key(frame);
        self.program.resolve_place(&key, place).unwrap()
    }

    /// The call path of the call at `place` in `frame`.
    pub(super) fn path(&self, frame: &FrameId, place: &CallPlace) -> CallPath {
        self.placed(frame, place).path
    }

    fn mint(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.minted);
        self.minted += 1;
        id
    }

    /// The live call job whose call path is `path`, the newest first.
    pub(super) fn job_at(&self, path: &str) -> Option<JobId> {
        let path = super::path(path);
        self.state
            .jobs
            .iter()
            .rev()
            .find_map(|job| match &job.work {
                LiveWork::Call {
                    frame,
                    place,
                    assessment: false,
                    ..
                } if self.path(frame, place) == path => Some(job.id.clone()),
                _ => None,
            })
    }

    /// The first live call job that is unleased, not kept and blocked by no live job.
    pub(super) fn ready(&self) -> Option<JobId> {
        self.state
            .jobs
            .iter()
            .filter(|job| matches!(job.work, LiveWork::Call { .. }))
            .filter(|job| !job.leased && !self.kept.contains(&job.id))
            .find(|job| {
                !self
                    .state
                    .jobs
                    .iter()
                    .any(|other| other.blocks.contains(&job.id))
            })
            .map(|job| job.id.clone())
    }

    /// Runs `finished` through the step three times, on the state, a clone and the state read
    /// back from its JSON, asserts that the three agree, and applies a plan.
    pub(super) fn step(&mut self, finished: Finished) -> Result<Planned, StepError> {
        let opening = self.opening.as_ref();
        let first = step(self.program, &self.state, opening, &finished);
        let cloned = self.state.clone();
        let second = step(self.program, &cloned, opening, &finished);
        let text = serde_json::to_string(&self.state).unwrap();
        let back: RunState = serde_json::from_str(&text).unwrap();
        let third = step(self.program, &back, opening, &finished);
        assert_eq!(first, second, "a step on a clone");
        assert_eq!(first, third, "a step on the state read back");
        if let Ok(Planned::Plan(plan)) = &first {
            let before = self.state.clone();
            let closed_before = self.closed.is_some();
            let job = match &finished {
                Finished::Job(end) => end.job.clone(),
                Finished::Answered { interaction } => interaction.clone(),
                Finished::Spent { job } => job.clone(),
                Finished::Escalation { escalation, .. } => escalation.clone(),
            };
            self.apply(plan, Some(&job));
            if self.read_back {
                self.round_trip();
            }
            self.history.push(Stepped {
                before,
                finished,
                plan: plan.clone(),
                after: self.state.clone(),
                closed_before,
                closed: plan.closed.is_some(),
            });
        }
        first
    }

    /// Writes the state as JSON and reads it back.
    pub(super) fn round_trip(&mut self) {
        let text = serde_json::to_string(&self.state).unwrap();
        let back: RunState = serde_json::from_str(&text).unwrap();
        assert_eq!(back, self.state);
        self.state = back;
    }

    /// Ends the job `job` as the script says, and steps.
    pub(super) fn end(&mut self, job: &JobId) -> Planned {
        let end = self.end_of(job);
        self.ends += 1;
        self.step(Finished::Job(end))
            .unwrap_or_else(|error| panic!("the step refuses {job:?}: {error}"))
    }

    /// Ends the job `job` with `result`, and steps.
    pub(super) fn end_with(&mut self, job: &JobId, result: JobResult) -> Planned {
        let end = JobEnd {
            job: job.clone(),
            bindings: self.bindings.get(job).cloned().unwrap_or_default(),
            result,
        };
        self.ends += 1;
        self.step(Finished::Job(end))
            .unwrap_or_else(|error| panic!("the step refuses {job:?}: {error}"))
    }

    /// Answers the escalation `escalation`.
    pub(super) fn answer(&mut self, escalation: &JobId, answer: EscalationAnswer) -> Planned {
        self.step(Finished::Escalation {
            escalation: escalation.clone(),
            answer,
        })
        .unwrap()
    }

    /// The end of `job` that the script gives.
    fn end_of(&mut self, job: &JobId) -> JobEnd {
        let live = self.state.jobs.iter().find(|live| live.id == *job).unwrap();
        let LiveWork::Call {
            frame,
            place,
            assessment,
            ..
        } = live.work.clone()
        else {
            panic!("{job:?} is no call job");
        };
        let bindings = self.bindings.get(job).cloned().unwrap_or_default();
        let placed = self.placed(&frame, &place);
        let path = placed.path.clone();
        let builtin = placed.occurrence.action.is_none();
        let call = placed.site.call.as_str().to_owned();
        if assessment {
            return JobEnd {
                job: job.clone(),
                bindings,
                result: JobResult::Outcome {
                    outcome: super::outcome("done"),
                    outputs: vec![(name("verdict"), Sha256(format!("{path}/assessment")))],
                    facts: Vec::new(),
                    made: Vec::new(),
                },
            };
        }
        let visit = {
            let count = self.seen.entry(path.clone()).or_default();
            *count += 1;
            *count
        };
        let chaos = self.chaos.as_mut().map(|lcg| lcg.next(24));
        if let Some(status) = self.script.statuses.get(&(path.clone(), visit)).copied() {
            return JobEnd {
                job: job.clone(),
                bindings,
                result: JobResult::Status(status),
            };
        }
        match chaos {
            Some(0) | Some(1) => {
                let status = if chaos == Some(0) {
                    StatusKey::Failed
                } else {
                    StatusKey::CannotProceed
                };
                return JobEnd {
                    job: job.clone(),
                    bindings,
                    result: JobResult::Status(status),
                };
            }
            Some(2) => {
                return JobEnd {
                    job: job.clone(),
                    bindings,
                    result: JobResult::Outcome {
                        outcome: super::outcome(UNKNOWN),
                        outputs: Vec::new(),
                        facts: Vec::new(),
                        made: Vec::new(),
                    },
                };
            }
            _ => {}
        }
        let outcome = match self.script.visits.outcome(&path, visit) {
            Some(outcome) => outcome.clone(),
            None => default_outcome(&placed),
        };
        let mut outputs: Vec<(Name, Sha256)> = bindings
            .required
            .iter()
            .map(|output| (output.clone(), Sha256(format!("{path}@{visit}/{output}"))))
            .collect();
        if builtin && call == "check_verdict" {
            outputs.push((name("verdict"), Sha256(format!("{path}@{visit}/verdict"))));
        }
        let mut facts = Vec::new();
        let mut made = Vec::new();
        if builtin && call == "escalate" {
            let escalation = JobId(self.mint("j"));
            self.state.jobs.push(LiveJob {
                id: escalation.clone(),
                leased: false,
                work: LiveWork::Interaction(Some(InteractionKind::Escalation)),
                blocks: Vec::new(),
            });
            facts.push(ReportedFact::Escalated(escalation));
        }
        let effect = match call.as_str() {
            "open_draft_pr" if builtin && self.drafts.insert(frame.clone()) => Some(call.clone()),
            "assign" if builtin => Some(call.clone()),
            _ => None,
        };
        if let Some(effect) = effect {
            made.push(NewResource {
                effect,
                resource: json!({ "made_by": path.to_string(), "visit": visit }),
                owner: Owner::WorkItem,
            });
        }
        JobEnd {
            job: job.clone(),
            bindings,
            result: JobResult::Outcome {
                outcome,
                outputs,
                facts,
                made,
            },
        }
    }

    /// Ends ready jobs until the run ends, waits or `limit` job ends are reached.
    pub(super) fn run(&mut self, limit: usize) -> Halt {
        loop {
            if self.state.closing.is_some() || self.closed.is_some() {
                return Halt::Ended;
            }
            if self.ends >= limit {
                return Halt::Limit;
            }
            let Some(job) = self.ready() else {
                return Halt::Waiting;
            };
            self.end(&job);
        }
    }

    /// Runs as [`Drive::run`] does, and panics when the drive reaches `limit`.
    pub(super) fn run_to_wait(&mut self, limit: usize) -> Halt {
        let halt = self.run(limit);
        assert_ne!(
            halt,
            Halt::Limit,
            "the drive reached its bound of {limit} ends"
        );
        halt
    }

    /// Ends ready jobs until the job of the call at `path` is ready, and gives it.
    pub(super) fn run_until(&mut self, path: &str) -> JobId {
        let path = super::path(path);
        for _ in 0..DRIVE_LIMIT {
            let job = self
                .ready()
                .unwrap_or_else(|| panic!("nothing is ready before {path}"));
            let live = self.state.jobs.iter().find(|live| live.id == job).unwrap();
            if let LiveWork::Call {
                frame,
                place,
                assessment: false,
                ..
            } = &live.work
                && self.path(frame, place) == path
            {
                return job;
            }
            self.end(&job);
            assert!(self.state.closing.is_none(), "the run ended before {path}");
        }
        panic!("the drive reached its bound before {path}");
    }

    /// The live escalations.
    pub(super) fn escalations(&self) -> Vec<JobId> {
        self.state
            .jobs
            .iter()
            .filter(|job| job.work == LiveWork::Interaction(Some(InteractionKind::Escalation)))
            .map(|job| job.id.clone())
            .collect()
    }

    /// The id of the live job a plan's edge end names.
    fn edge_job(&self, end: &EdgeEnd, jobs: &[JobId], finished: Option<&JobId>) -> Option<JobId> {
        match end {
            EdgeEnd::Job(JobRef::Live(job)) => Some(job.clone()),
            EdgeEnd::Job(JobRef::New(index)) => jobs.get(*index).cloned(),
            EdgeEnd::Kept => finished.cloned(),
            EdgeEnd::Prepare => self
                .state
                .jobs
                .iter()
                .rev()
                .find(|job| job.work == LiveWork::Prepare)
                .map(|job| job.id.clone()),
            EdgeEnd::Release => self
                .state
                .jobs
                .iter()
                .find(|job| job.work == LiveWork::Release)
                .map(|job| job.id.clone()),
        }
    }

    /// Writes `plan` into the state; `finished` is the job whose end the plan handles.
    pub(super) fn apply(&mut self, plan: &Plan, finished: Option<&JobId>) {
        let frames: Vec<FrameId> = plan
            .frames
            .iter()
            .map(|_| frame_id(&self.mint("f")))
            .collect();
        let jobs: Vec<JobId> = plan.jobs.iter().map(|_| JobId(self.mint("j"))).collect();
        let resources: Vec<ResourceId> = plan
            .resources
            .iter()
            .map(|_| ResourceId(self.mint("r")))
            .collect();
        let frame_of = |frame: &FrameRef| match frame {
            FrameRef::Stored(id) => id.clone(),
            FrameRef::New(index) => frames[*index].clone(),
        };
        let job_of = |job: &JobRef| match job {
            JobRef::Live(id) => id.clone(),
            JobRef::New(index) => jobs[*index].clone(),
        };
        let owner_of = |owner: &Owner<FrameId, JobRef>| match owner {
            Owner::Frame(frame) => Owner::Frame(frame.clone()),
            Owner::Interaction(job) => Owner::Interaction(job_of(job)),
            Owner::WorkItem => Owner::WorkItem,
        };
        for (index, new) in plan.frames.iter().enumerate() {
            self.state.frames.push(Frame {
                id: frames[index].clone(),
                path: new.path.clone(),
                entered_by: new.entered_by.as_ref().map(|by| EnteredBy {
                    parent: frame_of(&by.parent),
                    place: by.place.clone(),
                }),
                state: new.state.clone(),
            });
        }
        for (index, new) in plan.jobs.iter().enumerate() {
            let work = match &new.work {
                PlannedWork::Call {
                    frame,
                    place,
                    bindings,
                    assessment,
                    ..
                } => {
                    self.bindings.insert(jobs[index].clone(), bindings.clone());
                    LiveWork::Call {
                        frame: frame_of(frame),
                        place: place.clone(),
                        late: false,
                        assessment: *assessment,
                    }
                }
                PlannedWork::Answer => LiveWork::Interaction(Some(InteractionKind::Answer)),
                PlannedWork::Escalation { .. } => {
                    LiveWork::Interaction(Some(InteractionKind::Escalation))
                }
                PlannedWork::Cancelled => LiveWork::Interaction(Some(InteractionKind::Cancelled)),
                PlannedWork::Prepare => LiveWork::Prepare,
                PlannedWork::Pin { .. } => LiveWork::Other,
                PlannedWork::AwaitMerged => LiveWork::AwaitMerged,
            };
            self.state.jobs.push(LiveJob {
                id: jobs[index].clone(),
                leased: false,
                work,
                blocks: Vec::new(),
            });
        }
        for edge in &plan.edges {
            let blocker = self.edge_job(&edge.blocker, &jobs, finished);
            let blocked = self.edge_job(&edge.blocked, &jobs, finished);
            let (Some(blocker), Some(blocked)) = (blocker, blocked) else {
                panic!("an edge names no job: {edge:?}");
            };
            let live = self
                .state
                .jobs
                .iter_mut()
                .find(|job| job.id == blocker)
                .unwrap();
            if !live.blocks.contains(&blocked) {
                live.blocks.push(blocked);
            }
        }
        for update in &plan.payloads {
            if update.change == PayloadChange::Late {
                let live = self
                    .state
                    .jobs
                    .iter_mut()
                    .find(|job| job.id == update.job)
                    .unwrap();
                if let LiveWork::Call { late, .. } = &mut live.work {
                    *late = true;
                }
            }
        }
        for reopened in &plan.reopened {
            self.kept.remove(&reopened.job);
        }
        let mut gone: Vec<JobId> = plan.deletions.iter().map(|d| d.job.clone()).collect();
        match (plan.finished, finished) {
            (Some(Fate::Ended), Some(job)) => gone.push(job.clone()),
            (Some(Fate::Kept), Some(job)) => {
                self.kept.insert(job.clone());
            }
            _ => {}
        }
        self.state.jobs.retain(|job| !gone.contains(&job.id));
        for job in &mut self.state.jobs {
            job.blocks.retain(|blocked| !gone.contains(blocked));
        }
        for (id, state) in &plan.frame_states {
            let frame = self.state.frames.iter_mut().find(|f| f.id == *id).unwrap();
            frame.state = state.clone();
        }
        for planned in &plan.revisions {
            self.state.revisions.push(planned.revision.clone());
        }
        for (key, validity) in &plan.validities {
            let revision = self
                .state
                .revisions
                .iter_mut()
                .find(|revision| revision.key == *key)
                .unwrap();
            revision.validity = *validity;
        }
        for (index, new) in plan.resources.iter().enumerate() {
            self.state.resources.push(Resource {
                id: resources[index].clone(),
                effect: new.effect.clone(),
                resource: new.resource.clone(),
                owner: owner_of(&new.owner),
            });
        }
        for (id, owner) in &plan.moved {
            let resource = self
                .state
                .resources
                .iter_mut()
                .find(|r| r.id == *id)
                .unwrap();
            resource.owner = owner_of(owner);
        }
        self.state
            .resources
            .retain(|r| !plan.retired.contains(&r.id));
        for result in &plan.results {
            self.state.results.push(RecordedResult {
                frame: frame_of(&result.frame),
                place: result.place.clone(),
                path: result.path.clone(),
                end: result.end.clone(),
                read: result.read.clone(),
                produced: result.produced.clone(),
                made: result
                    .made
                    .iter()
                    .map(|at| resources[*at].clone())
                    .collect(),
                facts: result.facts.clone(),
                late: result.late,
            });
        }
        if let Some(closing) = &plan.closing {
            self.state.closing = Some(Closing {
                ending: closing.ending.clone(),
                heir: closing.heir.as_ref().map(owner_of),
            });
        }
        if let Some(ending) = &plan.closed {
            self.closed = Some(ending.clone());
        }
    }

    /// The frame of the newest frame entered at the call path `path`.
    pub(super) fn frame_at(&self, path: &str) -> FrameId {
        let path = super::path(path);
        self.state
            .frames
            .iter()
            .rev()
            .find(|frame| frame.path == path)
            .unwrap_or_else(|| panic!("no frame at {path}"))
            .id
            .clone()
    }

    /// The state of `frame`.
    pub(super) fn frame(&self, frame: &FrameId) -> &Frame {
        self.state.frames.iter().find(|f| f.id == *frame).unwrap()
    }
}

/// The name of a call site in its call list: its `as`, else its `call`.
fn site_name(site: &mintswarm_domain::pipeline::CallSite) -> Name {
    site.as_.clone().unwrap_or_else(|| site.call.clone())
}

/// The outcome a call answers with when the script names none: a built-in's first signature
/// outcome, an action's first declared one, else `done` when the call can give it, else the
/// first it can give.
fn default_outcome(placed: &PlacedCall<'_>) -> Outcome {
    if placed.occurrence.action.is_none()
        && let Some(signature) = builtins::signature(placed.site.call.as_str())
    {
        return super::outcome(signature.outcomes[0]);
    }
    if let Some(first) = placed
        .occurrence
        .action
        .as_ref()
        .and_then(|action| action.outcomes.first())
    {
        return first.clone();
    }
    let outcomes = &placed.occurrence.routing.outcomes;
    let done = super::outcome("done");
    if outcomes.contains_key(&done) {
        return done;
    }
    outcomes.keys().next().cloned().unwrap_or(done)
}
