//! The run entry: the pure function that turns a pinned work item into a pipeline run of the
//! pipeline its issue triggers select, with the run's root frame and first jobs; into an
//! escalation when that pipeline is in the run lineage, or when nothing matches while the item
//! still owns something; or into no run, as the section "How a run enters" of
//! `docs/architecture/pipeline-engine.md` states it.
//!
//! The first call is planned by the step's own walk from the root frame's first site, so it
//! follows every rule of a later step. Entry works on a plan of its own and gives it only when
//! every rule it calls has agreed, so an error leaves no plan. It reads no clock, makes no id and
//! does no I/O: the caller mints the new run's id, and what the plan adds is named by index.

use std::collections::BTreeSet;
use std::fmt;

use super::plan::{
    Deletion, DeletionReason, EdgeEnd, EdgeReason, Fate, FrameRef, JobRef, NewEdge, NewFrame,
    NewJob, Plan, PlannedWork,
};
use super::state::{Cause, FrameState, LiveJob, LiveWork, Owner, PreviousRun, Resource, RunState};
use super::step::StepError;
use super::subject::Subject;
use super::walk::{Item, Walk};
use crate::ids::{JobId, RunId};
use crate::pipeline::load::CompiledProgram;
use crate::pipeline::trigger::{TriggerOn, select_issue};
use crate::pipeline::{CallPath, Name};

/// What the entry reads.
#[derive(Debug, Clone)]
pub struct Entry<'a> {
    /// The new run's id, minted by the caller.
    pub run: RunId,
    /// What the triggers match the issue on.
    pub issue: IssueFacts,
    /// The run lineage of the rematched run as stored, oldest first, each run with its pipeline:
    /// the runs it was rematched from, without the rematched run itself, which the entry appends.
    /// It is empty without a rematch, and for a rematched run that no rematch started.
    pub lineage: &'a [LineageRun],
    /// The run a rematch ended, which `previous_run` reads; `None` without a rematch.
    pub previous: Option<&'a PreviousRun>,
    /// The run's pull request, which an `await_event` call among the first calls waits on; `None`
    /// when the work item has none.
    pub subject: Option<&'a Subject>,
    /// The `pin` whose end the entry handles.
    pub pin: &'a JobId,
    /// The work item's live jobs, its `prepare` and `release` among them.
    pub jobs: &'a [LiveJob],
    /// What the work item and its interactions own, oldest first.
    pub resources: &'a [Resource],
}

/// What the issue triggers match on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueFacts {
    /// The issue's type, as the tracker's type source gives it.
    pub type_: String,
    /// Its labels.
    pub labels: Vec<String>,
    /// Whether intake trust holds for it.
    pub trusted: bool,
}

/// One run of a run lineage, with its pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageRun {
    /// The run.
    pub run: RunId,
    /// Its pipeline.
    pub pipeline: Name,
}

/// What the entry gives. In each case the plan ends the `pin`: its `finished` is
/// [`Fate::Ended`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entered {
    /// A run starts.
    Run(EnteredRun),
    /// No run starts: an escalation, with the cause `lineage` or `unmatched`, blocks the item's
    /// `prepare` and `release` and receives what the work item owns. The plan enters no frame.
    Escalation(Plan),
    /// No run starts, and the item's `prepare` and `release` are deleted. The plan enters no
    /// frame and inserts no job.
    NoRun(Plan),
}

/// A run the entry starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnteredRun {
    /// Its pipeline.
    pub pipeline: Name,
    /// Its run lineage, oldest first: the stored lineage's runs followed by the rematched run;
    /// empty without a rematch.
    pub lineage: Vec<RunId>,
    /// The plan: `frames[0]` is the root frame, at pass 1. The run may settle, and close, in it,
    /// so the writer admits and closes such a run in one transaction.
    pub plan: Plan,
}

/// What the entry refuses: its inputs do not fit together, or the walk refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryError {
    /// The lineage holds runs, but no rematched run is given.
    LineageWithoutPrevious,
    /// The rematched run has no single root frame whose path is one name, so its pipeline cannot
    /// be read.
    NoPreviousPipeline(RunId),
    /// The run is in the lineage twice, or the rematched run is in it already.
    RunTwice(RunId),
    /// The selected pipeline has no root call list in the program.
    NoRootFrame(Name),
    /// The work item has no live `prepare`.
    NoPrepare,
    /// The work item has no live `release`.
    NoRelease,
    /// The walk of the first call refuses.
    Step(StepError),
}

impl fmt::Display for EntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EntryError::LineageWithoutPrevious => {
                write!(
                    f,
                    "the run lineage holds runs, but no rematched run is given"
                )
            }
            EntryError::NoPreviousPipeline(run) => write!(
                f,
                "the rematched run {run:?} has no single root frame naming its pipeline"
            ),
            EntryError::RunTwice(run) => {
                write!(f, "the run {run:?} stands in the run lineage twice")
            }
            EntryError::NoRootFrame(pipeline) => write!(
                f,
                "the selected pipeline `{pipeline}` has no root call list in the program"
            ),
            EntryError::NoPrepare => write!(f, "the work item has no live `prepare`"),
            EntryError::NoRelease => write!(f, "the work item has no live `release`"),
            EntryError::Step(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for EntryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EntryError::Step(error) => Some(error),
            _ => None,
        }
    }
}

impl From<StepError> for EntryError {
    fn from(error: StepError) -> EntryError {
        EntryError::Step(error)
    }
}

/// Enters a run of the pipeline that the issue triggers of `program` select for `input`, or
/// gives an escalation or no run.
///
/// In order: the inputs are checked and the full lineage is built, the stored lineage followed
/// by the rematched run, whose pipeline is read from its root frame. No match gives no run when
/// the item owns nothing, else an `unmatched` escalation; a match on a pipeline of the full
/// lineage gives a `lineage` escalation; any other match starts a run, whose first call the
/// step's walk plans from the root frame's first site.
///
/// The same inputs always give the same result. An error leaves no plan.
pub fn entry(program: &CompiledProgram, input: &Entry<'_>) -> Result<Entered, EntryError> {
    let lineage = full_lineage(input)?;
    let release = live_of(input.jobs, &LiveWork::Release).ok_or(EntryError::NoRelease)?;
    let prepare = live_of(input.jobs, &LiveWork::Prepare).ok_or(EntryError::NoPrepare)?;
    let labels: Vec<&str> = input.issue.labels.iter().map(String::as_str).collect();
    let triggers =
        program
            .pipelines
            .iter()
            .filter_map(|(name, pipeline)| match &pipeline.trigger.on {
                TriggerOn::Issue(trigger) => Some((name, trigger)),
                TriggerOn::Comment(_) | TriggerOn::Pr(_) => None,
            });
    let selected = select_issue(triggers, &input.issue.type_, &labels, input.issue.trusted);
    let mut plan = Plan {
        finished: Some(Fate::Ended),
        ..Plan::default()
    };
    let Some(pipeline) = selected else {
        if owns_something(input) {
            escalate(&mut plan, input, Cause::Unmatched);
            return Ok(Entered::Escalation(plan));
        }
        for job in [prepare, release] {
            plan.deletions.push(Deletion {
                job: job.clone(),
                reason: DeletionReason::Withdrawn,
            });
        }
        return Ok(Entered::NoRun(plan));
    };
    if program.root_frame(pipeline).is_none() {
        return Err(EntryError::NoRootFrame(pipeline.clone()));
    }
    if let Some(ran) = lineage.iter().rfind(|ran| ran.pipeline == *pipeline) {
        let cause = Cause::Lineage {
            pipeline: pipeline.clone(),
            run: ran.run.clone(),
        };
        escalate(&mut plan, input, cause);
        return Ok(Entered::Escalation(plan));
    }
    let state = RunState {
        run: input.run.clone(),
        closing: None,
        frames: Vec::new(),
        revisions: Vec::new(),
        resources: input.resources.to_vec(),
        results: Vec::new(),
        jobs: input.jobs.to_vec(),
        previous: input.previous.cloned(),
    };
    plan.frames.push(NewFrame {
        path: CallPath(vec![pipeline.clone()]),
        entered_by: None,
        state: FrameState::entered(),
    });
    let walk = Walk {
        program,
        state: &state,
        opening: None,
        subject: input.subject,
        finished: Some(input.pin),
    };
    walk.run(
        &mut plan,
        Item::Site {
            frame: FrameRef::New(0),
            position: 0,
        },
    )?;
    plan.finished = Some(Fate::Ended);
    Ok(Entered::Run(EnteredRun {
        pipeline: pipeline.clone(),
        lineage: lineage.into_iter().map(|ran| ran.run).collect(),
        plan,
    }))
}

/// The full lineage: the stored lineage followed by the rematched run, with its pipeline read
/// from its root frame. It refuses a lineage without a rematched run, a rematched run without a
/// pipeline, and a run that stands in it twice.
fn full_lineage(input: &Entry<'_>) -> Result<Vec<LineageRun>, EntryError> {
    let Some(previous) = input.previous else {
        if input.lineage.is_empty() {
            return Ok(Vec::new());
        }
        return Err(EntryError::LineageWithoutPrevious);
    };
    let mut roots = previous
        .frames
        .iter()
        .filter(|frame| frame.entered_by.is_none());
    let pipeline = match (roots.next(), roots.next()) {
        (Some(root), None) => match root.path.0.as_slice() {
            [pipeline] => pipeline.clone(),
            _ => return Err(EntryError::NoPreviousPipeline(previous.run.clone())),
        },
        _ => return Err(EntryError::NoPreviousPipeline(previous.run.clone())),
    };
    let mut lineage = input.lineage.to_vec();
    lineage.push(LineageRun {
        run: previous.run.clone(),
        pipeline,
    });
    let mut seen = BTreeSet::new();
    for ran in &lineage {
        if !seen.insert(&ran.run) {
            return Err(EntryError::RunTwice(ran.run.clone()));
        }
    }
    Ok(lineage)
}

/// The id of the item's live job doing `work`.
fn live_of<'a>(jobs: &'a [LiveJob], work: &LiveWork) -> Option<&'a JobId> {
    jobs.iter().find(|job| job.work == *work).map(|job| &job.id)
}

/// Whether the work item still owns something: a resource, or a live job other than its
/// `prepare`, its `release` and the `pin` that blocks its `release`.
fn owns_something(input: &Entry<'_>) -> bool {
    let releases: Vec<&JobId> = input
        .jobs
        .iter()
        .filter(|job| job.work == LiveWork::Release)
        .map(|job| &job.id)
        .collect();
    let blocks_release = input.jobs.iter().any(|job| {
        job.id != *input.pin
            && !matches!(job.work, LiveWork::Prepare | LiveWork::Release)
            && job.blocks.iter().any(|blocked| releases.contains(&blocked))
    });
    !input.resources.is_empty() || blocks_release
}

/// Plans an escalation with `cause` that blocks the item's `prepare` and `release` through
/// `interaction` edges and receives what the work item owns.
fn escalate(plan: &mut Plan, input: &Entry<'_>, cause: Cause) {
    let index = plan.jobs.len();
    plan.jobs.push(NewJob {
        work: PlannedWork::Escalation { cause: Some(cause) },
        attempts: 0,
    });
    for blocked in [EdgeEnd::Prepare, EdgeEnd::Release] {
        plan.edges.push(NewEdge {
            blocked,
            blocker: EdgeEnd::Job(JobRef::New(index)),
            reason: EdgeReason::Interaction,
        });
    }
    for resource in input.resources {
        if resource.owner == Owner::WorkItem {
            plan.moved
                .push((resource.id.clone(), Owner::Interaction(JobRef::New(index))));
        }
    }
}
