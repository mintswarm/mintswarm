//! What the rewinds of a run read from its state, as the subsection "Rewinds" of
//! `docs/architecture/pipeline-engine.md` states it: which rewind chain undoes a resource, which
//! chain is running and which runs next, which escalation is a failed rewind's, which `assign`
//! resources are due for release, and the next run number of a chain.
//!
//! Nothing here is stored: every answer is read from the frames, the resources, the results and
//! the live jobs, through the view, so what a plan has already added counts.

use super::ending::ASSIGN;
use super::plan::{FrameRef, JobRef, PlannedWork};
use super::state::{FrameStatus, InteractionKind, LiveWork, Owner, ReportedFact};
use super::view::{ResourceRef, RunView, SeenResource, ViewError};
use crate::ids::JobId;
use crate::pipeline::load::{CallPlace, PlaceChain, PlaceStep};

/// A rewind chain of the run: the `rewind` chain of one invocation of an action, or the default
/// rewind of a built-in's call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Chain {
    /// The frame of the call that holds it.
    pub(super) frame: FrameRef,
    /// The place of that call: the action's call, or, for a default rewind, the built-in's call
    /// that made the resources.
    pub(super) holder: CallPlace,
    /// Whether it is a default rewind, whose one job stands at index 0 of its `rewind` step.
    pub(super) default: bool,
}

impl Chain {
    /// The place of the entry `index` of the chain's run `run`.
    pub(super) fn place(&self, run: u32, index: usize) -> CallPlace {
        let mut place = self.holder.clone();
        place.steps.push(PlaceStep {
            chain: PlaceChain::Rewind { run },
            index,
        });
        place
    }
}

/// The chain whose job stands at `place` in `frame`, with the job's run; `None` for a job of no
/// rewind chain. The first `rewind` step of the place decides, else that of the place that entered
/// the frame or a frame above it.
pub(super) fn root(
    view: &RunView<'_>,
    frame: &FrameRef,
    place: &CallPlace,
) -> Result<Option<(Chain, u32)>, ViewError> {
    let mut at = (frame.clone(), place.clone());
    for _ in 0..=view.frames().count() {
        let (frame, place) = &at;
        if let Some(found) = place
            .steps
            .iter()
            .position(|step| matches!(step.chain, PlaceChain::Rewind { .. }))
        {
            let PlaceChain::Rewind { run } = place.steps[found].chain else {
                unreachable!("the step was found as a rewind step");
            };
            let holder = place.holder(found);
            let chain = chain_at(view, frame, holder)?;
            return Ok(Some((chain, run)));
        }
        let seen = view
            .frame(frame)
            .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
        let Some((parent, entered)) = seen.entered_by else {
            return Ok(None);
        };
        at = (parent, entered.clone());
    }
    Err(ViewError::UnknownFrame(frame.clone()))
}

/// The chain held by the call at `holder` in `frame`: its action's `rewind` chain, or the default
/// rewind when the action has none, as a built-in never has.
pub(super) fn chain_at(
    view: &RunView<'_>,
    frame: &FrameRef,
    holder: CallPlace,
) -> Result<Chain, ViewError> {
    let key = view.program_key(frame)?;
    let placed = view.program.resolve_place(&key, &holder)?;
    let default = placed
        .occurrence
        .action
        .as_ref()
        .is_none_or(|action| action.rewind.0.is_empty());
    Ok(Chain {
        frame: frame.clone(),
        holder,
        default,
    })
}

/// Whether `chain` releases an assignment: it is the default rewind of an `assign` call.
pub(super) fn is_release(view: &RunView<'_>, chain: &Chain) -> Result<bool, ViewError> {
    if !chain.default {
        return Ok(false);
    }
    let key = view.program_key(&chain.frame)?;
    let placed = view.program.resolve_place(&key, &chain.holder)?;
    Ok(placed.occurrence.action.is_none() && placed.site.call.as_str() == ASSIGN)
}

/// Whether the job at `place` in `frame` is a default rewind's: its last step is a `rewind` step
/// at index 0, below a call whose action has no `rewind` chain. An entry of an action's `rewind`
/// chain stands below a call whose chain is not empty, so it is never one.
pub(super) fn is_default_place(
    view: &RunView<'_>,
    frame: &FrameRef,
    place: &CallPlace,
) -> Result<bool, ViewError> {
    let Some(last) = place.steps.last() else {
        return Ok(false);
    };
    if last.index != 0 || !matches!(last.chain, PlaceChain::Rewind { .. }) {
        return Ok(false);
    }
    let holder = place.holder(place.steps.len() - 1);
    Ok(chain_at(view, frame, holder)?.default)
}

/// The chain that undoes `resource`; `None` when no result names it as made.
///
/// An `assign` resource is released by `assign`'s default rewind. Any other is undone by the
/// `rewind` chain of the innermost action whose own work, own chains or call list made it: the
/// making call's own action, then the action whose own chain the making call's steps stand in,
/// nearest first, then the sequence whose call list holds the making call's frame. When that
/// action has no `rewind` chain, or no action is found, the making call's default rewind undoes it.
pub(super) fn chain_of(
    view: &RunView<'_>,
    resource: &SeenResource<'_>,
) -> Result<Option<Chain>, ViewError> {
    let Some((frame, place)) = view.maker(&resource.id) else {
        return Ok(None);
    };
    let made = chain_at(view, &frame, place.clone())?;
    if resource.effect == ASSIGN || !made.default {
        return Ok(Some(made));
    }
    for (steps, step) in place.steps.iter().enumerate().rev() {
        if !is_action_chain(&step.chain) {
            continue;
        }
        let holder = chain_at(view, &frame, place.holder(steps))?;
        return Ok(Some(if holder.default { made } else { holder }));
    }
    let seen = view
        .frame(&frame)
        .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
    let Some((parent, entered)) = seen.entered_by else {
        return Ok(Some(made));
    };
    let sequence = chain_at(view, &parent, entered.clone())?;
    Ok(Some(if sequence.default { made } else { sequence }))
}

/// Whether `chain` is a chain of the called action itself, not of the call site.
fn is_action_chain(chain: &PlaceChain) -> bool {
    matches!(
        chain,
        PlaceChain::ActionOutcome(_)
            | PlaceChain::ActionStatus(_)
            | PlaceChain::ActionBefore
            | PlaceChain::ActionAfter { .. }
            | PlaceChain::Rewind { .. }
    )
}

/// Whether `resource` is still to be undone: an `assign` resource that a frame owns, whatever the
/// frame's status, or any other resource that an abandoned frame owns.
fn is_owed(view: &RunView<'_>, resource: &SeenResource<'_>) -> bool {
    let Owner::Frame(frame) = &resource.owner else {
        return false;
    };
    resource.effect == ASSIGN
        || view
            .frame(&FrameRef::Stored(frame.clone()))
            .is_some_and(|seen| seen.state.status == FrameStatus::Abandoned)
}

/// The resources that `chain` undoes and that are still to be undone, oldest first.
pub(super) fn resources(view: &RunView<'_>, chain: &Chain) -> Result<Vec<ResourceRef>, ViewError> {
    let mut found = Vec::new();
    for resource in view.resources() {
        if is_owed(view, &resource) && chain_of(view, &resource)?.as_ref() == Some(chain) {
            found.push(resource.id);
        }
    }
    Ok(found)
}

/// A job of a rewind chain, live or planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RewindJob {
    /// A live job, which is neither the finished job nor deleted by the plan.
    Live(JobId),
    /// A job the plan inserts, by its index.
    New(usize),
}

/// Every job of a rewind chain, live or planned, with its chain and run. The finished job and the
/// jobs the plan deletes are left out.
pub(super) fn jobs(
    view: &RunView<'_>,
    finished: Option<&JobId>,
) -> Result<Vec<(RewindJob, Chain, u32)>, ViewError> {
    let mut found = Vec::new();
    for job in &view.state.jobs {
        let LiveWork::Call { frame, place, .. } = &job.work else {
            continue;
        };
        let gone = view.plan.deletions.iter().any(|gone| gone.job == job.id);
        if finished == Some(&job.id) || gone {
            continue;
        }
        if let Some((chain, run)) = root(view, &FrameRef::Stored(frame.clone()), place)? {
            found.push((RewindJob::Live(job.id.clone()), chain, run));
        }
    }
    for (index, job) in view.plan.jobs.iter().enumerate() {
        let PlannedWork::Call { frame, place, .. } = &job.work else {
            continue;
        };
        if let Some((chain, run)) = root(view, frame, place)? {
            found.push((RewindJob::New(index), chain, run));
        }
    }
    Ok(found)
}

/// The rewind chain that is running: one with a live or planned job, a rerun that waits behind
/// its escalation included. An assignment release never counts.
pub(super) fn running(
    view: &RunView<'_>,
    finished: Option<&JobId>,
) -> Result<Option<Chain>, ViewError> {
    for (_, chain, _) in jobs(view, finished)? {
        if !is_release(view, &chain)? {
            return Ok(Some(chain));
        }
    }
    Ok(None)
}

/// The chain that runs next: that of the newest resource, other than an `assign` resource, that
/// an abandoned frame owns; `None` when nothing is left to undo. A resource that no result names
/// as made is refused, since nothing could undo it.
pub(super) fn next(view: &RunView<'_>) -> Result<Option<Chain>, Unmade> {
    let owed = view
        .resources()
        .filter(|resource| resource.effect != ASSIGN && is_owed(view, resource))
        .last();
    let Some(resource) = owed else {
        return Ok(None);
    };
    match chain_of(view, &resource)? {
        Some(chain) => Ok(Some(chain)),
        None => Err(Unmade::Resource(resource.id)),
    }
}

/// The `assign` resources due for release that no live or planned release is releasing yet, by
/// the release that undoes each, each release once.
pub(super) fn due_releases(
    view: &RunView<'_>,
    finished: Option<&JobId>,
) -> Result<Vec<Chain>, Unmade> {
    let releasing: Vec<Chain> = jobs(view, finished)?
        .into_iter()
        .map(|(_, chain, _)| chain)
        .collect();
    let mut due = Vec::new();
    for resource in view.resources() {
        if resource.effect != ASSIGN || !is_owed(view, &resource) {
            continue;
        }
        let Some(chain) = chain_of(view, &resource)? else {
            return Err(Unmade::Resource(resource.id));
        };
        if !releasing.contains(&chain) && !due.contains(&chain) {
            due.push(chain);
        }
    }
    Ok(due)
}

/// The next run number of `chain`: one more than the highest run among its results and its live
/// and planned jobs, the finished job included; 1 when it has none.
pub(super) fn next_run(view: &RunView<'_>, chain: &Chain) -> Result<u32, ViewError> {
    let mut highest = 0;
    for result in view.results() {
        if let Some((of, run)) = root(view, &result.frame, result.place)?
            && of == *chain
        {
            highest = highest.max(run);
        }
    }
    for (_, of, run) in jobs(view, None)? {
        if of == *chain {
            highest = highest.max(run);
        }
    }
    Ok(highest.saturating_add(1))
}

/// The chain or release whose failure the live escalation `escalation` stands for: the one whose
/// job, the rerun's first, it blocks. No other escalation blocks a job of a rewind chain.
///
/// A rerun whose first entry fails at once leaves no job to block. The escalation is then the
/// failed rewind's when no call raised it, it owns nothing, it blocks the item's `release` and
/// nothing else but call jobs of no rewind chain, and no rewind chain runs while one that has run
/// is still owed: that chain, which nothing else would start, is the one it stands for. `None` for
/// any other escalation.
pub(super) fn failed_by(
    view: &RunView<'_>,
    escalation: &JobId,
) -> Result<Option<Chain>, ViewError> {
    let Some(live) = view.state.jobs.iter().find(|job| job.id == *escalation) else {
        return Ok(None);
    };
    if live.work != LiveWork::Interaction(Some(InteractionKind::Escalation)) {
        return Ok(None);
    }
    let (mut release, mut other) = (false, false);
    for blocked in &live.blocks {
        let Some(job) = view.state.jobs.iter().find(|job| job.id == *blocked) else {
            continue;
        };
        match &job.work {
            LiveWork::Release => release = true,
            LiveWork::Call { frame, place, .. } => {
                if let Some((chain, _)) = root(view, &FrameRef::Stored(frame.clone()), place)? {
                    return Ok(Some(chain));
                }
            }
            _ => other = true,
        }
    }
    if !release || other || owns(view, escalation) || raised(view, escalation) {
        return Ok(None);
    }
    if running(view, None)?.is_some() {
        return Ok(None);
    }
    let chain = match next(view) {
        Ok(Some(chain)) => chain,
        Ok(None) | Err(Unmade::Resource(_)) => return Ok(None),
        Err(Unmade::View(error)) => return Err(error),
    };
    for result in view.results() {
        if let Some((of, _)) = root(view, &result.frame, result.place)?
            && of == chain
        {
            return Ok(Some(chain));
        }
    }
    Ok(None)
}

/// Whether the interaction `interaction` owns a resource.
fn owns(view: &RunView<'_>, interaction: &JobId) -> bool {
    view.resources().any(|resource| {
        matches!(&resource.owner, Owner::Interaction(JobRef::Live(owner)) if owner == interaction)
    })
}

/// Whether a call's result names `escalation` as one it raised.
fn raised(view: &RunView<'_>, escalation: &JobId) -> bool {
    view.state.results.iter().any(|result| {
        result
            .facts
            .contains(&ReportedFact::Escalated(escalation.clone()))
    })
}

/// A resource that is still to be undone, yet no result names it as made.
#[derive(Debug)]
pub(super) enum Unmade {
    /// The view refuses.
    View(ViewError),
    /// The resource.
    Resource(ResourceRef),
}

impl From<ViewError> for Unmade {
    fn from(error: ViewError) -> Unmade {
        Unmade::View(error)
    }
}
