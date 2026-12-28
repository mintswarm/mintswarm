//! The resolver: a step's [`Plan`] as the ordered writes of one transaction ([`Write`]), found and
//! checked before the first of them.
//!
//! The writes keep what does not exist yet symbolic: a frame or a job the plan adds by its index
//! ([`FrameRef::New`], [`JobRef::New`]), a resource by its index in the plan, and a revision by
//! its run and key ([`RevisionRef`]). The apply phase mints nothing of its own: it maps each
//! reference through the ids the store's inserts return.
//!
//! The order is fixed: frames, then the plan's jobs with their edges, then the finished job's end,
//! payloads and re-openings, the run's tables (frame states, revisions and validities, resources
//! and moves, results, retirements), the deletions by reason, the guard against a resource that
//! names a removed job, the closing value and the run's end, the pins, and the session's continued
//! grants last.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::engine::{
    Closing, DeletionReason, EdgeEnd, EdgeReason, Fate, FrameRef, JobRef, Judged, LiveWork, Owner,
    PayloadChange, Plan, PlannedWork, RevisionRef, RevisionSource, RunEnding, RunState, RunView,
    last_push,
};
use mintswarm_domain::ids::{AttemptId, FrameId, JobId, RepoKey, RevId};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::permissions::Capability;
use mintswarm_domain::pipeline::action::ActionImpl;
use mintswarm_domain::pipeline::builtins::Executor;
use mintswarm_domain::pipeline::load::{CallPlace, CompiledProgram, PlacedCall, ProgramFrameKey};
use mintswarm_domain::pipeline::{FrontmatterDecl, Name, ParamArg, ParamValue};
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::executor_of;
use mintswarm_proto::job::queue::{NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{
    BlockReason, Executor as QueueExecutor, InteractionKind, JobKind, WorkItemKind,
};
use mintswarm_rules::frontmatter::{DataForm, read_data_document};
use serde_json::Value;

use super::WriterError;
use super::convert::{
    CallPayload, PrepareFrom, cancelled_subject, counter_rows, escalation_subject, human_subject,
    in_rewind, pin_payload, place_value, prepare_payload, stored_frame, stored_key, stored_ref,
    stored_resource, stored_revision, stored_state, stored_validity,
};
use super::load::{Loaded, payload};
use crate::blob::BlobStore;
use crate::queue::Attempts;
use crate::runs::{self, DocumentFacts, JudgedRevision, ProducedFacts, RevisionFacts};

/// The reason a `deadline` deletion records.
pub(crate) const DEADLINE_REASON: &str = "a timeout chain ended the wait of this human call";
/// The reason a `withdrawn` deletion records.
pub(crate) const WITHDRAWN_REASON: &str = "the run's plan no longer needs this job";

/// A planned job, to insert with its starting attempts. A call job's payload names its frame once
/// the frame's id is known.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Insert {
    /// The job and its record, a call job's payload without its frame.
    pub(crate) job: RecordedJob,
    /// Its starting attempts.
    pub(crate) attempts: u32,
    /// The frame a call job's payload names.
    pub(crate) frame: Option<FrameRef>,
    /// Whether the job is bound to the run, so that only the run's home runner takes it: a
    /// command job, a runner built-in, an agent job whose agent declares `edit`, and a
    /// failover's `prepare` in a plan that keeps the run open.
    pub(crate) bound: bool,
}

/// One end of an edge the plan adds, resolved but for the jobs the plan inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum End {
    /// A live job, the finished one or the item's `prepare` or `release` among them.
    Live(JobId),
    /// The job at this index of the plan's jobs.
    New(usize),
}

/// An edge the plan adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edge {
    /// The job that waits.
    pub(crate) blocked: End,
    /// The job it waits for.
    pub(crate) blocker: End,
    /// Why.
    pub(crate) reason: BlockReason,
}

/// One write of a resolved plan, in the order the apply phase makes them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Write {
    /// A frame the plan enters, at its index, with a parent it may enter too.
    Frame {
        /// Its index in the plan.
        index: usize,
        /// Its parent; `None` for a root frame.
        parent: Option<FrameRef>,
        /// The frame, its parent left out.
        frame: runs::NewFrame,
        /// Its counters.
        counters: Vec<(String, String, u32)>,
    },
    /// The plan's jobs and edges, in one insert.
    Jobs {
        /// The jobs, in the plan's order.
        jobs: Vec<Insert>,
        /// The edges.
        edges: Vec<Edge>,
    },
    /// The finished job's end, as the writer's input says.
    End {
        /// What happens to it.
        fate: Option<Fate>,
    },
    /// A live job's new payload.
    Payload {
        /// The job.
        job: JobId,
        /// Its payload.
        payload: Value,
    },
    /// A kept job re-opened.
    Reopen {
        /// The job.
        job: JobId,
        /// What happens to its attempts.
        attempts: Attempts,
    },
    /// The new state of a stored frame.
    FrameState {
        /// The frame.
        frame: runs::FrameId,
        /// Its state.
        state: runs::FrameState,
        /// Its counters.
        counters: Vec<(String, String, u32)>,
    },
    /// A revision, with its facts.
    Revision {
        /// The revision by its run and key.
        reference: RevisionRef,
        /// The revision.
        revision: runs::NewRevision,
        /// Its facts.
        facts: RevisionFacts,
    },
    /// A stored revision's new validity.
    Validity {
        /// The revision.
        key: runs::RevisionKey,
        /// Its validity.
        validity: runs::Validity,
    },
    /// A resource, at its index in the plan.
    Resource {
        /// Its index.
        index: usize,
        /// Its effect.
        effect: String,
        /// What the effect made.
        resource: Value,
        /// Its owner.
        owner: Owner<FrameId, JobRef>,
    },
    /// A stored resource's new owner.
    Move {
        /// The resource.
        resource: runs::ResourceId,
        /// Its owner.
        owner: Owner<FrameId, JobRef>,
    },
    /// A result.
    Result {
        /// Its frame.
        frame: FrameRef,
        /// The result, its frame, revisions and resources left out.
        result: runs::NewResult,
        /// The revisions it read, of any run.
        read: Vec<RevisionRef>,
        /// The revisions it produced, of this run.
        produced: Vec<RevisionRef>,
        /// The plan's resources it made, by index.
        made: Vec<usize>,
    },
    /// A resource whose rewind has ended.
    Retire {
        /// The resource.
        resource: runs::ResourceId,
    },
    /// The jobs the plan deletes for one reason, the blockers `keep` kept.
    Delete {
        /// How their interactions end.
        rule: EndingRule,
        /// The jobs.
        jobs: Vec<JobId>,
        /// The blockers kept.
        keep: Vec<JobId>,
    },
    /// The live jobs whose wait for a home starts afresh: their stamps are cleared.
    HomeWaits {
        /// The jobs.
        jobs: Vec<JobId>,
    },
    /// The check that no resource of the item names a job the write removed.
    Guard,
    /// The run's closing value.
    Closing {
        /// The value, its heir maybe a job the plan inserts.
        closing: Closing<JobRef>,
    },
    /// The run's end, and the release of its ownership.
    Close {
        /// The ending.
        ending: RunEnding,
        /// Whether the run's home runner is cleared.
        clear_home: bool,
    },
    /// The run's home runner cleared, for a plan that does not close the run.
    ClearHome,
    /// The work item's pins cleared.
    ClearPins,
    /// The session's continued grants.
    Grants,
}

/// What the writer's input says of the finished job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Finished {
    /// The job; `None` for a timeout step and a lost home.
    pub(crate) job: Option<JobId>,
    /// Its attempt; `None` for an interaction and a job ended without a lease.
    pub(crate) attempt: Option<AttemptId>,
    /// The frame and place of its call, for a call job.
    pub(crate) call: Option<(FrameId, CallPlace)>,
}

/// What a plan is resolved against beside the plan and the state.
pub(crate) struct Context<'a> {
    /// The compiled program.
    pub(crate) program: &'a CompiledProgram,
    /// The loaded run.
    pub(crate) loaded: &'a Loaded,
    /// The finished job.
    pub(crate) finished: &'a Finished,
    /// The work item's pinned bases, read when a failover's `prepare` needs them.
    pub(crate) bases: Option<&'a BTreeMap<RepoKey, RevId>>,
    /// The work item's project and number.
    pub(crate) item: (
        &'a mintswarm_domain::ids::ProjectId,
        &'a mintswarm_domain::ids::IssueNumber,
    ),
    /// Whether the loaded run is admitted: false for an entry plan that admits none, whose
    /// interaction records name no run.
    pub(crate) admitted: bool,
}

/// What the resolver refuses as the finished job's output, before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A document of a kind with a summary does not read.
    Document(String),
}

/// The data kinds whose documents the writer opens and stores a summary of.
fn has_summary(kind: ArtefactKind) -> bool {
    matches!(
        kind,
        ArtefactKind::ReviewResult | ArtefactKind::GateReport | ArtefactKind::ApprovalRecord
    )
}

/// The data kind of a revision of `kind`, and the form its document holds the data in: the whole
/// text for a data-only kind, the frontmatter for a custom kind whose frontmatter is one.
pub(crate) fn data_kind(
    program: &CompiledProgram,
    kind: &Name,
) -> Option<(ArtefactKind, DataForm)> {
    let data_only = |name: &str| {
        ArtefactKind::ALL
            .into_iter()
            .find(|kind| kind.is_data_only() && kind.as_str() == name)
    };
    if let Some(data) = data_only(kind.as_str()) {
        return Some((data, DataForm::Bare));
    }
    match program.kinds.get(kind)?.frontmatter.as_ref()? {
        FrontmatterDecl::Builtin(builtin) => {
            data_only(builtin.as_str()).map(|data| (data, DataForm::Frontmatter))
        }
        FrontmatterDecl::Schema(_) => None,
    }
}

/// The key of the program frame that `frame` runs, of the state or of the plan.
pub(crate) fn program_key(
    program: &CompiledProgram,
    state: &RunState,
    plan: &Plan,
    frame: &FrameRef,
) -> Result<ProgramFrameKey, WriterError> {
    let unknown = || WriterError::Step(format!("the run has no frame {frame:?}"));
    let mut entered = Vec::new();
    let mut at = frame.clone();
    let most = state.frames.len() + plan.frames.len();
    let root = loop {
        let (path, entered_by) = match &at {
            FrameRef::Stored(id) => {
                let seen = state
                    .frames
                    .iter()
                    .find(|seen| seen.id == *id)
                    .ok_or_else(unknown)?;
                (
                    &seen.path,
                    seen.entered_by
                        .as_ref()
                        .map(|by| (FrameRef::Stored(by.parent.clone()), &by.place)),
                )
            }
            FrameRef::New(index) => {
                let new = plan.frames.get(*index).ok_or_else(unknown)?;
                (
                    &new.path,
                    new.entered_by
                        .as_ref()
                        .map(|by| (by.parent.clone(), &by.place)),
                )
            }
        };
        let Some((parent, place)) = entered_by else {
            break path;
        };
        if entered.len() > most {
            return Err(unknown());
        }
        entered.push(place);
        at = parent;
    };
    let mut key = root
        .0
        .first()
        .and_then(|pipeline| program.root_frame(pipeline))
        .ok_or_else(unknown)?;
    for place in entered.into_iter().rev() {
        key = program
            .resolve_place(&key, place)
            .map_err(|error| WriterError::Step(error.to_string()))?
            .expands
            .ok_or_else(unknown)?;
    }
    Ok(key)
}

/// The call at `place` in `frame`; the answer reads a human call's action through it.
pub(super) fn placed<'p>(
    program: &'p CompiledProgram,
    state: &RunState,
    plan: &Plan,
    frame: &FrameRef,
    place: &CallPlace,
) -> Result<PlacedCall<'p>, WriterError> {
    let key = program_key(program, state, plan, frame)?;
    program
        .resolve_place(&key, place)
        .map_err(|error| WriterError::Step(error.to_string()))
}

/// The call path of the live call at `place` in the stored frame `frame`: the tests' driver.
#[cfg(test)]
pub(crate) fn path_of(
    program: &CompiledProgram,
    state: &RunState,
    frame: &FrameId,
    place: &CallPlace,
) -> Result<mintswarm_domain::pipeline::CallPath, WriterError> {
    let frame = FrameRef::Stored(frame.clone());
    Ok(placed(program, state, &Plan::default(), &frame, place)?.path)
}

/// The queue kind of a planned call job at `placed`.
fn call_kind(program: &CompiledProgram, placed: &PlacedCall<'_>, assessment: bool) -> Kind {
    let of_impl = |action: &ActionImpl| match action {
        ActionImpl::Agent { .. } => Kind::Job(JobKind::AgentCall),
        ActionImpl::Command { .. } => Kind::Job(JobKind::CommandCall),
        ActionImpl::Human { .. } => Kind::Interaction(InteractionKind::HumanCall),
        ActionImpl::Sequence { .. } => Kind::Job(JobKind::BuiltinCall),
    };
    if assessment {
        let named =
            placed
                .site
                .params
                .iter()
                .find_map(|(name, value)| match (name.as_str(), value) {
                    ("assessment", ParamArg::Text(ParamValue::Value(named))) => {
                        Name::parse(named).ok()
                    }
                    _ => None,
                });
        return named
            .and_then(|name| program.actions.get(&name))
            .map_or(Kind::Job(JobKind::AgentCall), |action| {
                of_impl(&action.impl_)
            });
    }
    match &placed.occurrence.action {
        Some(action) => of_impl(&action.impl_),
        None => Kind::Job(JobKind::BuiltinCall),
    }
}

/// Whether a call job of `kind`, stored with `executor`, at `placed` is bound to its run: a
/// command job, a runner built-in, and an agent job whose agent declares
/// [`Capability::Edit`]; for an assessment, the agent of the action its `assessment` param names.
/// A read-only agent job, a plane built-in and a human call are not.
fn call_binds(
    program: &CompiledProgram,
    placed: &PlacedCall<'_>,
    assessment: bool,
    kind: Kind,
    executor: QueueExecutor,
) -> bool {
    if executor != QueueExecutor::Runner {
        return false;
    }
    match kind {
        Kind::Job(JobKind::CommandCall | JobKind::BuiltinCall) => true,
        Kind::Job(JobKind::AgentCall) => {
            let action = if assessment {
                placed
                    .site
                    .params
                    .iter()
                    .find_map(|(name, value)| match (name.as_str(), value) {
                        ("assessment", ParamArg::Text(ParamValue::Value(named))) => {
                            Name::parse(named).ok()
                        }
                        _ => None,
                    })
                    .and_then(|name| program.actions.get(&name))
            } else {
                placed.occurrence.action.as_ref()
            };
            match action.map(|action| &action.impl_) {
                Some(ActionImpl::Agent { agent, .. }) => program
                    .agents
                    .get(agent)
                    .is_some_and(|agent| agent.capabilities.contains(&Capability::Edit)),
                _ => false,
            }
        }
        _ => false,
    }
}

/// The queue's executor of a built-in's executor.
fn queue_executor(executor: Executor) -> QueueExecutor {
    match executor {
        Executor::Plane => QueueExecutor::Plane,
        Executor::Runner => QueueExecutor::Runner,
        Executor::Interactive => QueueExecutor::Interactive,
        Executor::External => QueueExecutor::External,
    }
}

/// The queue's reason of an edge reason.
fn block_reason(reason: EdgeReason) -> BlockReason {
    match reason {
        EdgeReason::Pipeline => BlockReason::Pipeline,
        EdgeReason::Interaction => BlockReason::Interaction,
    }
}

/// An out-of-range index of the plan.
fn out_of_range(what: &str, index: usize) -> WriterError {
    WriterError::Step(format!(
        "the plan names {what} {index}, which it does not add"
    ))
}

/// Resolves `plan` into its ordered writes, or the refusal of the finished job's output; nothing
/// is written either way. Documents are read from `blobs`, only for the data kinds with a summary.
pub(crate) async fn resolve<B: BlobStore>(
    plan: &Plan,
    context: &Context<'_>,
    blobs: &B,
) -> Result<Result<Vec<Write>, Refusal>, WriterError> {
    let state = &context.loaded.state;
    let program = context.program;
    let mut writes = Vec::new();

    // Frames, parents first: a plan names a parent it adds by a lower index.
    for (index, new) in plan.frames.iter().enumerate() {
        let parent = new.entered_by.as_ref().map(|by| by.parent.clone());
        if let Some(FrameRef::New(at)) = &parent
            && *at >= index
        {
            return Err(out_of_range("the parent frame", *at));
        }
        writes.push(Write::Frame {
            index,
            parent,
            frame: runs::NewFrame {
                parent: None,
                call_path: new.path.to_string(),
                entered_by: new.entered_by.as_ref().map(|by| place_value(&by.place)),
                state: stored_state(&new.state),
            },
            counters: counter_rows(&new.state.counters),
        });
    }

    // Jobs and edges.
    let view = RunView {
        program,
        state,
        plan,
        opening: context.loaded.opening.as_ref(),
    };
    let head = last_push(&view).map(|push| push.head.clone());
    let mut jobs = Vec::new();
    for new in &plan.jobs {
        jobs.push(insert(
            plan,
            context,
            &new.work,
            new.attempts,
            head.as_ref(),
        )?);
    }
    let mut edges = Vec::new();
    for edge in &plan.edges {
        edges.push(Edge {
            blocked: end(plan, context, &edge.blocked)?,
            blocker: end(plan, context, &edge.blocker)?,
            reason: block_reason(edge.reason),
        });
    }
    writes.push(Write::Jobs { jobs, edges });

    // The finished job's end.
    writes.push(Write::End {
        fate: plan.finished,
    });

    // Payloads, each change applied to the payload read, then re-openings.
    let mut changed: BTreeMap<JobId, CallPayload> = BTreeMap::new();
    for update in &plan.payloads {
        let Some(stored) = payload(context.loaded, &update.job) else {
            return Err(WriterError::UnknownJob(update.job.clone()));
        };
        let call = match changed.remove(&update.job) {
            Some(call) => call,
            None => CallPayload::from_value(stored)?,
        };
        let mut call = call;
        match &update.change {
            PayloadChange::Late => call.late = true,
            PayloadChange::Verdict(sha256) => call.verdict = Some(sha256.clone()),
            PayloadChange::Fired(step) => {
                let clock = call
                    .timeouts
                    .get_mut(*step)
                    .ok_or_else(|| out_of_range("the timeout step", *step))?;
                clock.fired = true;
            }
            PayloadChange::TimedOut => call.timed_out = true,
        }
        changed.insert(update.job.clone(), call);
    }
    for (job, call) in changed {
        writes.push(Write::Payload {
            job,
            payload: call.to_value(),
        });
    }
    for reopening in &plan.reopened {
        writes.push(Write::Reopen {
            job: reopening.job.clone(),
            attempts: match reopening.attempts {
                mintswarm_domain::engine::Attempts::Keep => Attempts::Keep,
                mintswarm_domain::engine::Attempts::Reset => Attempts::Reset,
            },
        });
    }

    // The run's tables.
    for (frame, new) in &plan.frame_states {
        writes.push(Write::FrameState {
            frame: stored_frame(frame)?,
            state: stored_state(new),
            counters: counter_rows(&new.counters),
        });
    }
    for planned in &plan.revisions {
        let facts = match &planned.source {
            RevisionSource::Copy { of } => RevisionFacts::Copy {
                of: stored_ref(of)?,
            },
            RevisionSource::Produced {
                at_review_cap,
                judged,
                responds_to,
            } => {
                let document = match document(
                    program,
                    &planned.revision.kind,
                    &planned.revision.sha256.0,
                    blobs,
                )
                .await?
                {
                    Ok(document) => document,
                    Err(refusal) => return Ok(Err(refusal)),
                };
                let job = context.finished.job.clone().ok_or_else(|| {
                    WriterError::Step("a produced revision without a finished job".to_owned())
                })?;
                RevisionFacts::Produced(ProducedFacts {
                    job,
                    attempt: context.finished.attempt.clone(),
                    at_review_cap: *at_review_cap,
                    judged: judged_of(judged, context)?,
                    responds_to: responds_to.as_ref().map(stored_ref).transpose()?,
                    document,
                })
            }
        };
        writes.push(Write::Revision {
            reference: RevisionRef {
                run: state.run.clone(),
                key: planned.revision.key.clone(),
            },
            revision: stored_revision(&planned.revision)?,
            facts,
        });
    }
    for (key, validity) in &plan.validities {
        writes.push(Write::Validity {
            key: stored_key(key)?,
            validity: stored_validity(*validity),
        });
    }
    for (index, new) in plan.resources.iter().enumerate() {
        check_owner(plan, &new.owner)?;
        writes.push(Write::Resource {
            index,
            effect: new.effect.clone(),
            resource: new.resource.clone(),
            owner: new.owner.clone(),
        });
    }
    for (resource, owner) in &plan.moved {
        check_owner(plan, owner)?;
        writes.push(Write::Move {
            resource: stored_resource(resource)?,
            owner: owner.clone(),
        });
    }
    for planned in &plan.results {
        if let FrameRef::New(index) = &planned.frame
            && *index >= plan.frames.len()
        {
            return Err(out_of_range("the frame", *index));
        }
        if let Some(index) = planned.made.iter().find(|at| **at >= plan.resources.len()) {
            return Err(out_of_range("the resource", *index));
        }
        let (status, outcome, cause) = super::convert::end_columns(&planned.end);
        let ours = match (&context.finished.call, &planned.frame) {
            (Some((frame, place)), FrameRef::Stored(at)) => at == frame && planned.place == *place,
            _ => false,
        };
        writes.push(Write::Result {
            frame: planned.frame.clone(),
            result: runs::NewResult {
                frame: runs::FrameId(uuid::Uuid::nil()),
                call_path: planned.path.to_string(),
                pass: planned.place.pass,
                place: place_value(&planned.place),
                job: if ours {
                    context.finished.job.clone()
                } else {
                    None
                },
                attempt: if ours {
                    context.finished.attempt.clone()
                } else {
                    None
                },
                status,
                outcome,
                cause,
                read: Vec::new(),
                produced: Vec::new(),
                made: Vec::new(),
                facts: super::convert::facts_value(&planned.facts),
                late: planned.late,
            },
            read: planned.read.clone(),
            produced: planned
                .produced
                .iter()
                .map(|key| RevisionRef {
                    run: state.run.clone(),
                    key: key.clone(),
                })
                .collect(),
            made: planned.made.clone(),
        });
    }
    for resource in &plan.retired {
        writes.push(Write::Retire {
            resource: stored_resource(resource)?,
        });
    }

    // Deletions, one call per reason, a rewind chain's live jobs kept.
    let named: BTreeSet<&JobId> = plan
        .deletions
        .iter()
        .map(|deletion| &deletion.job)
        .collect();
    let keep: Vec<JobId> = state
        .jobs
        .iter()
        .filter(|live| matches!(&live.work, LiveWork::Call { place, .. } if in_rewind(place)))
        .filter(|live| !named.contains(&live.id))
        .map(|live| live.id.clone())
        .collect();
    for (reason, text) in [
        (DeletionReason::Deadline, DEADLINE_REASON),
        (DeletionReason::Withdrawn, WITHDRAWN_REASON),
    ] {
        let jobs: Vec<JobId> = plan
            .deletions
            .iter()
            .filter(|deletion| deletion.reason == reason)
            .map(|deletion| deletion.job.clone())
            .collect();
        if jobs.is_empty() {
            continue;
        }
        writes.push(Write::Delete {
            rule: EndingRule {
                ending: reason,
                reason: text.to_owned(),
                extent: Extent::Run,
            },
            jobs,
            keep: keep.clone(),
        });
    }
    // The kept jobs whose wait for a home starts afresh, before the run's home is cleared.
    if !plan.home_waits.is_empty() {
        writes.push(Write::HomeWaits {
            jobs: plan.home_waits.clone(),
        });
    }
    writes.push(Write::Guard);

    // The run's state, its end and the pins.
    if let Some(closing) = &plan.closing {
        if let Some(owner) = &closing.heir {
            check_owner(plan, owner)?;
        }
        writes.push(Write::Closing {
            closing: closing.clone(),
        });
    }
    match &plan.closed {
        Some(ending) => writes.push(Write::Close {
            ending: ending.clone(),
            clear_home: plan.clear_home,
        }),
        None if plan.clear_home => writes.push(Write::ClearHome),
        None => {}
    }
    if plan.clear_pins {
        writes.push(Write::ClearPins);
    }
    writes.push(Write::Grants);
    Ok(Ok(writes))
}

/// The error unless an interaction owner `owner` names a job the plan adds.
fn check_owner(plan: &Plan, owner: &Owner<FrameId, JobRef>) -> Result<(), WriterError> {
    match owner {
        Owner::Interaction(JobRef::New(index)) if *index >= plan.jobs.len() => {
            Err(out_of_range("the job", *index))
        }
        _ => Ok(()),
    }
}

/// The end `end` of a new edge.
fn end(plan: &Plan, context: &Context<'_>, end: &EdgeEnd) -> Result<End, WriterError> {
    let item = &context.loaded.item;
    match end {
        EdgeEnd::Job(JobRef::Live(job)) => Ok(End::Live(job.clone())),
        EdgeEnd::Job(JobRef::New(index)) if *index < plan.jobs.len() => Ok(End::New(*index)),
        EdgeEnd::Job(JobRef::New(index)) => Err(out_of_range("the job", *index)),
        EdgeEnd::Kept => context.finished.job.clone().map(End::Live).ok_or_else(|| {
            WriterError::Step("an edge names a kept job, and none ended".to_owned())
        }),
        EdgeEnd::Prepare => {
            let planned = plan
                .jobs
                .iter()
                .rposition(|job| matches!(job.work, PlannedWork::Prepare { .. }));
            match (planned, &item.prepare) {
                (Some(index), _) => Ok(End::New(index)),
                (None, Some(prepare)) => Ok(End::Live(prepare.clone())),
                (None, None) => Err(WriterError::Step(
                    "an edge names no live prepare".to_owned(),
                )),
            }
        }
        EdgeEnd::Release => item
            .release
            .clone()
            .map(End::Live)
            .ok_or_else(|| WriterError::Step("an edge names no live release".to_owned())),
    }
}

/// The job `work` plans, with its record and payload.
fn insert(
    plan: &Plan,
    context: &Context<'_>,
    work: &PlannedWork,
    attempts: u32,
    head: Option<&RevId>,
) -> Result<Insert, WriterError> {
    let state = &context.loaded.state;
    let run = &state.run;
    let record = |subject: Value, call_path: Option<String>| NewInteraction {
        run: context
            .admitted
            .then(|| mintswarm_domain::ids::RunId(run.0.clone())),
        call_path,
        subject,
        ..NewInteraction::default()
    };
    let mut bound = false;
    let (kind, executor, payload, record, frame) = match work {
        PlannedWork::Call {
            frame,
            place,
            bindings,
            executor,
            worktree,
            assessment,
            timeouts,
            timeout,
            // The event wait's listener is written with its queue kind (#2412).
            wait: _,
        } => {
            if let FrameRef::New(index) = frame
                && *index >= plan.frames.len()
            {
                return Err(out_of_range("the frame", *index));
            }
            let at = placed(context.program, state, plan, frame, place)?;
            let kind = call_kind(context.program, &at, *assessment);
            let payload = CallPayload {
                run: run.clone(),
                frame: FrameId(String::new()),
                place: place.clone(),
                bindings: bindings.clone(),
                executor: *executor,
                worktree: *worktree,
                assessment: *assessment,
                timeouts: timeouts
                    .iter()
                    .map(|after| mintswarm_domain::engine::TimeoutClock {
                        after: *after,
                        fired: false,
                    })
                    .collect(),
                timeout: *timeout,
                late: false,
                timed_out: false,
                verdict: None,
                head: head.cloned(),
            };
            let record = match &at.occurrence.action {
                Some(action) if kind == Kind::Interaction(InteractionKind::HumanCall) => {
                    let prompt = match &action.impl_ {
                        ActionImpl::Human { prompt, .. } => prompt.to_string(),
                        _ => String::new(),
                    };
                    Some(record(
                        human_subject(&prompt, bindings),
                        Some(at.path.to_string()),
                    ))
                }
                _ => None,
            };
            let executor = match kind {
                Kind::Job(JobKind::BuiltinCall) => queue_executor(*executor),
                kind => executor_of(kind),
            };
            bound = call_binds(context.program, &at, *assessment, kind, executor);
            (
                kind,
                executor,
                payload.to_value(),
                record,
                Some(frame.clone()),
            )
        }
        PlannedWork::Answer => interaction(
            InteractionKind::Answer,
            record(Value::Object(Default::default()), None),
        ),
        PlannedWork::Escalation { cause } => interaction(
            InteractionKind::Escalation,
            record(escalation_subject(cause.as_ref()), None),
        ),
        PlannedWork::Cancelled { left } => interaction(
            InteractionKind::Cancelled,
            record(cancelled_subject(left), None),
        ),
        PlannedWork::CancelPath => plain(JobKind::CancelPath, Value::Object(Default::default())),
        PlannedWork::Prepare { head } => {
            let from = match (head, context.bases) {
                (Some(head), _) => PrepareFrom::Head(head.clone()),
                (None, Some(bases)) if plan.clear_home => PrepareFrom::Bases(bases.clone()),
                (None, _) => PrepareFrom::Pins,
            };
            // A failover's `prepare` in a plan that keeps the run open is the run's; a closing
            // plan's belongs to the next run, which admission binds.
            bound = plan.clear_home && plan.closed.is_none();
            plain(JobKind::Prepare, prepare_payload(&from))
        }
        PlannedWork::Pin { rematched } => plain(JobKind::Pin, pin_payload(rematched.as_ref())),
        PlannedWork::AwaitMerged => plain(JobKind::AwaitMerged, Value::Object(Default::default())),
    };
    let (project, issue) = context.item;
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project.clone(),
            issue: issue.clone(),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind,
        executor,
        requirements: Value::Object(Default::default()),
        payload,
        priority: 0,
        delay: std::time::Duration::ZERO,
        coalesce_key: None,
    };
    Ok(Insert {
        job: RecordedJob { job, record },
        attempts,
        frame,
        bound,
    })
}

/// What [`insert`] gives for a job with no call.
type Planned = (
    Kind,
    QueueExecutor,
    Value,
    Option<NewInteraction>,
    Option<FrameRef>,
);

/// An interaction job of `kind` with its record.
fn interaction(kind: InteractionKind, record: NewInteraction) -> Planned {
    let kind = Kind::Interaction(kind);
    (
        kind,
        executor_of(kind),
        Value::Object(Default::default()),
        Some(record),
        None,
    )
}

/// A job of `kind` with `payload` and no record.
fn plain(kind: JobKind, payload: Value) -> Planned {
    let kind = Kind::Job(kind);
    (kind, executor_of(kind), payload, None, None)
}

/// What a produced revision judged, a diff's or a delta's with the head its job ran on.
fn judged_of(judged: &Judged, context: &Context<'_>) -> Result<runs::Judged, WriterError> {
    let head = || -> Result<Option<String>, WriterError> {
        let Some(job) = &context.finished.job else {
            return Ok(None);
        };
        let Some(stored) = payload(context.loaded, job) else {
            return Ok(None);
        };
        Ok(CallPayload::from_value(stored)?.head.map(|head| head.0))
    };
    let diff = |kind: &str| -> Result<runs::Judged, WriterError> {
        Ok(match head()? {
            Some(revision) => runs::Judged::Revision(JudgedRevision {
                kind: kind.to_owned(),
                revision,
            }),
            None => runs::Judged::Nothing,
        })
    };
    Ok(match judged {
        Judged::Nothing => runs::Judged::Nothing,
        Judged::Artefact { kind, sha256 } => runs::Judged::Revision(JudgedRevision {
            kind: kind.to_string(),
            revision: sha256.0.clone(),
        }),
        Judged::PrDiff => diff("pr_diff")?,
        Judged::PrDelta => diff("pr_delta")?,
        Judged::AsReferred => runs::Judged::AsReferred,
    })
}

/// What is stored of the document of a revision of `kind` stored under `sha256`: nothing for a
/// kind without data, the data kind alone for one without a summary, and the data read from
/// `blobs` for one with a summary, which is refused when it does not read. No other document is
/// opened.
pub(crate) async fn document<B: BlobStore>(
    program: &CompiledProgram,
    kind: &Name,
    sha256: &str,
    blobs: &B,
) -> Result<Result<DocumentFacts, Refusal>, WriterError> {
    let Some((data, form)) = data_kind(program, kind) else {
        return Ok(Ok(DocumentFacts::None));
    };
    if !has_summary(data) {
        return Ok(Ok(DocumentFacts::Kind(data)));
    }
    let bytes = blobs
        .get(sha256)
        .await
        .map_err(|error| WriterError::Blobs(error.to_string()))?;
    let Some(bytes) = bytes else {
        return Ok(Err(Refusal::Document(format!(
            "no blob is stored under {sha256}"
        ))));
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(Err(Refusal::Document(format!(
            "the blob {sha256} is not UTF-8"
        ))));
    };
    Ok(match read_data_document(data, form, &text) {
        Ok(read) => Ok(DocumentFacts::Read(Box::new(read))),
        Err(error) => Err(Refusal::Document(format!(
            "the blob {sha256} does not read as {}: {error:?}",
            data.as_str()
        ))),
    })
}
