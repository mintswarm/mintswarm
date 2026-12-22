//! The view the rules read a run through: the compiled program, the stored state and the plan a
//! step has built so far. What the plan adds or changes is seen as if it were stored, so a rule
//! that records something appends it to the plan, and the next rule finds it.

use std::fmt;

use super::plan::{FrameRef, JobRef, Plan};
use super::revision::{RevisionKey, RevisionRef, Validity};
use super::state::{
    FrameState, Owner, PreviousRun, RecordedResult, ReportedFact, ResultEnd, RunState,
};
use crate::ids::{FrameId, JobId, ResourceId};
use crate::pipeline::load::{
    CallPlace, CompiledProgram, Holder, PlaceError, ProgramFrameKey, Sha256, site_name,
};
use crate::pipeline::{ArtefactRef, CallPath, Name};

/// A run as one step sees it.
#[derive(Debug, Clone, Copy)]
pub struct RunView<'a> {
    /// The run's compiled program.
    pub program: &'a CompiledProgram,
    /// Its stored state.
    pub state: &'a RunState,
    /// The plan built so far.
    pub plan: &'a Plan,
    /// The opening run, which `origin_run` reads; `None` when there is none.
    pub opening: Option<&'a PreviousRun>,
}

/// A recorded result, of the state or of the plan. It leaves out the resources it made, which the
/// two name differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultView<'a> {
    /// Its position in commit order, one count through the state's results and then the plan's.
    pub at: usize,
    /// The frame it ran in.
    pub frame: FrameRef,
    /// Its place in the frame.
    pub place: &'a CallPlace,
    /// How it ended.
    pub end: &'a ResultEnd,
    /// The revisions it read.
    pub read: &'a [RevisionRef],
    /// The revisions it produced.
    pub produced: &'a [RevisionKey],
    /// The facts its built-in reported.
    pub facts: &'a [ReportedFact],
    /// Whether its job came late.
    pub late: bool,
}

/// What a view refuses: a state that does not fit its program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewError {
    /// Neither the state nor the plan has the frame, or no root frame is above it.
    UnknownFrame(FrameRef),
    /// The call that entered the frame is no sequence call of the program.
    NotEntered(FrameRef),
    /// A place leads to no call.
    Place(PlaceError),
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ViewError::UnknownFrame(frame) => {
                write!(f, "the run has no frame {frame:?} below a root frame")
            }
            ViewError::NotEntered(frame) => {
                write!(f, "no sequence call of the program enters {frame:?}")
            }
            ViewError::Place(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ViewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ViewError::Place(error) => Some(error),
            ViewError::UnknownFrame(_) | ViewError::NotEntered(_) => None,
        }
    }
}

impl From<PlaceError> for ViewError {
    fn from(error: PlaceError) -> ViewError {
        ViewError::Place(error)
    }
}

/// A frame of the state or of the plan.
#[derive(Debug, Clone)]
pub(super) struct SeenFrame<'a> {
    /// The call path of its call list.
    pub(super) path: &'a CallPath,
    /// The frame and the place of the call that entered it; `None` for the root frame.
    pub(super) entered_by: Option<(FrameRef, &'a CallPlace)>,
    /// Its state, the plan's when the plan changes it.
    pub(super) state: &'a FrameState,
}

/// A revision of the state or of the plan.
#[derive(Debug, Clone, Copy)]
pub(super) struct SeenRevision<'a> {
    /// Its key.
    pub(super) key: &'a RevisionKey,
    /// Its artefact kind.
    pub(super) kind: &'a Name,
    /// The sha256 of its content.
    pub(super) sha256: &'a Sha256,
    /// Its validity, the plan's when the plan changes it.
    pub(super) validity: Validity,
}

/// A resource of the state, by its id, or one the plan records, by its index in
/// [`Plan::resources`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResourceRef {
    /// A resource that exists.
    Stored(ResourceId),
    /// A resource the plan records.
    New(usize),
}

/// A resource of the state or of the plan.
#[derive(Debug, Clone)]
pub(super) struct SeenResource<'a> {
    /// The resource.
    pub(super) id: ResourceRef,
    /// Its effect.
    pub(super) effect: &'a str,
    /// Its owner, the plan's when the plan moves it.
    pub(super) owner: Owner<FrameId, JobRef>,
}

/// Whether a revision at the site position `position`, produced in the pass `made_in`, is current
/// in the pass `as_of` of a frame with the passes of `state`: no transfer that started a pass
/// after `made_in`, up to `as_of`, went back to that position or above it.
pub(super) fn is_current(state: &FrameState, position: usize, made_in: u32, as_of: u32) -> bool {
    let started = |pass: u32| usize::try_from(pass.saturating_sub(1)).unwrap_or(usize::MAX);
    state
        .pass_targets
        .iter()
        .take(started(as_of))
        .skip(started(made_in))
        .all(|target| usize::try_from(*target).is_ok_and(|target| target > position))
}

/// Whether a revision is a call-list site's own, of the site and output that `reference` names.
pub(super) fn is_site_output(key: &RevisionKey, reference: &ArtefactRef) -> bool {
    key.place.steps.is_empty() && key.place.site == reference.call && key.output == reference.output
}

impl<'a> RunView<'a> {
    /// The recorded results: the state's in commit order, then the plan's.
    pub fn results(&self) -> impl Iterator<Item = ResultView<'a>> + use<'a> {
        let stored = self.state.results.iter();
        let planned = self.plan.results.iter();
        stored
            .map(|result| seen_result(result, FrameRef::Stored(result.frame.clone())))
            .chain(planned.map(|result| seen_result(result, result.frame.clone())))
            .enumerate()
            .map(|(at, result)| ResultView { at, ..result })
    }

    /// The frame `frame`.
    pub(super) fn frame(&self, frame: &FrameRef) -> Option<SeenFrame<'a>> {
        match frame {
            FrameRef::Stored(id) => {
                let stored = self.state.frames.iter().find(|frame| frame.id == *id)?;
                let changed = self.plan.frame_states.iter().rfind(|(of, _)| of == id);
                Some(SeenFrame {
                    path: &stored.path,
                    entered_by: stored
                        .entered_by
                        .as_ref()
                        .map(|by| (FrameRef::Stored(by.parent.clone()), &by.place)),
                    state: changed.map_or(&stored.state, |(_, state)| state),
                })
            }
            FrameRef::New(index) => {
                let new = self.plan.frames.get(*index)?;
                Some(SeenFrame {
                    path: &new.path,
                    entered_by: new
                        .entered_by
                        .as_ref()
                        .map(|by| (by.parent.clone(), &by.place)),
                    state: &new.state,
                })
            }
        }
    }

    /// Every frame: the state's, then those the plan enters.
    pub(super) fn frames(&self) -> impl Iterator<Item = FrameRef> + use<'a> {
        let stored = self
            .state
            .frames
            .iter()
            .map(|frame| FrameRef::Stored(frame.id.clone()));
        stored.chain((0..self.plan.frames.len()).map(FrameRef::New))
    }

    /// The frame that the call at `place` in `frame` entered, whatever its status; `None` when it
    /// has entered none.
    pub(super) fn entered(&self, frame: &FrameRef, place: &CallPlace) -> Option<FrameRef> {
        self.frames().find(|entered| {
            self.frame(entered)
                .and_then(|entered| entered.entered_by)
                .is_some_and(|(parent, at)| parent == *frame && at == place)
        })
    }

    /// The key of `frame` in the program, resolved from the root frame through the place that
    /// entered each frame on the way down.
    pub(super) fn program_key(&self, frame: &FrameRef) -> Result<ProgramFrameKey, ViewError> {
        let unknown = || ViewError::UnknownFrame(frame.clone());
        let most = self.state.frames.len() + self.plan.frames.len();
        let mut entered = Vec::new();
        let mut at = frame.clone();
        let root = loop {
            let seen = self.frame(&at).ok_or_else(unknown)?;
            let Some((parent, place)) = seen.entered_by else {
                break seen.path;
            };
            if entered.len() == most {
                return Err(unknown());
            }
            entered.push((at, place));
            at = parent;
        };
        let mut key = root
            .0
            .first()
            .and_then(|pipeline| self.program.root_frame(pipeline))
            .ok_or(PlaceError::UnknownFrame)?;
        for (below, place) in entered.into_iter().rev() {
            key = self
                .program
                .resolve_place(&key, place)?
                .expands
                .ok_or(ViewError::NotEntered(below))?;
        }
        Ok(key)
    }

    /// The frame whose call list a reader with the holder `holder`, at `place` in `frame`, reads;
    /// `None` when the holder is a call that has entered no frame.
    pub(super) fn list_frame(
        &self,
        frame: &FrameRef,
        place: &CallPlace,
        holder: Holder,
    ) -> Option<FrameRef> {
        match holder {
            Holder::Frame => Some(frame.clone()),
            Holder::Call { steps } => self.entered(frame, &place.holder(steps)),
        }
    }

    /// The position of the site `site` in the call list of `frame`, in the program; `None` when
    /// the list has no such site.
    pub(super) fn position(
        &self,
        frame: &FrameRef,
        site: &Name,
    ) -> Result<Option<usize>, ViewError> {
        let key = self.program_key(frame)?;
        let list = self.program.frame(&key).ok_or(PlaceError::UnknownFrame)?;
        Ok(list.sites.iter().position(|found| site_name(found) == site))
    }

    /// The resources: the state's, oldest first, with the owner the plan gives them, then those
    /// the plan records, in its order. A resource that the plan retires is left out, so a
    /// retirement takes effect within its own plan.
    pub(super) fn resources(&self) -> impl Iterator<Item = SeenResource<'a>> + use<'a> {
        let moved = &self.plan.moved;
        let retired = &self.plan.retired;
        let kept = self
            .state
            .resources
            .iter()
            .filter(move |resource| !retired.contains(&resource.id));
        let stored = kept.map(|resource| {
            let changed = moved.iter().rfind(|(id, _)| *id == resource.id);
            SeenResource {
                id: ResourceRef::Stored(resource.id.clone()),
                effect: &resource.effect,
                owner: changed
                    .map_or_else(|| live_owner(&resource.owner), |(_, owner)| owner.clone()),
            }
        });
        let planned = self
            .plan
            .resources
            .iter()
            .enumerate()
            .map(|(index, resource)| SeenResource {
                id: ResourceRef::New(index),
                effect: &resource.effect,
                owner: resource.owner.clone(),
            });
        stored.chain(planned)
    }

    /// The frame and the place of the result that made `resource`; `None` when no result names
    /// it.
    pub(super) fn maker(&self, resource: &ResourceRef) -> Option<(FrameRef, &'a CallPlace)> {
        match resource {
            ResourceRef::Stored(id) => self
                .state
                .results
                .iter()
                .find(|result| result.made.contains(id))
                .map(|result| (FrameRef::Stored(result.frame.clone()), &result.place)),
            ResourceRef::New(index) => self
                .plan
                .results
                .iter()
                .find(|result| result.made.contains(index))
                .map(|result| (result.frame.clone(), &result.place)),
        }
    }

    /// The revisions: the state's, with the validity the plan gives them, then the plan's own.
    pub(super) fn revisions(&self) -> impl Iterator<Item = SeenRevision<'a>> + use<'a> {
        let validities = &self.plan.validities;
        let stored = self.state.revisions.iter().map(|revision| {
            let changed = validities.iter().rfind(|(key, _)| *key == revision.key);
            (
                revision,
                changed.map_or(revision.validity, |(_, validity)| *validity),
            )
        });
        let planned = self
            .plan
            .revisions
            .iter()
            .map(|planned| (&planned.revision, planned.revision.validity));
        stored
            .chain(planned)
            .map(|(revision, validity)| SeenRevision {
                key: &revision.key,
                kind: &revision.kind,
                sha256: &revision.sha256,
                validity,
            })
    }

    /// The revisions of the call-list site and the output that `reference` names in `frame`. A
    /// frame that the plan enters has none.
    pub(super) fn site_revisions(
        &self,
        frame: &FrameRef,
        reference: &ArtefactRef,
    ) -> impl Iterator<Item = SeenRevision<'a>> {
        let stored: Option<&FrameId> = match frame {
            FrameRef::Stored(id) => Some(id),
            FrameRef::New(_) => None,
        };
        self.revisions().filter(move |revision| {
            Some(&revision.key.frame) == stored && is_site_output(revision.key, reference)
        })
    }

    /// The valid, current revision that `reference` names in `frame`, as a reader after its
    /// producer reads it.
    pub(super) fn current_revision(
        &self,
        frame: &FrameRef,
        reference: &ArtefactRef,
        position: usize,
    ) -> Option<SeenRevision<'a>> {
        let state = self.frame(frame)?.state;
        self.site_revisions(frame, reference)
            .filter(|revision| revision.validity == Validity::Valid)
            .filter(|revision| is_current(state, position, revision.key.pass(), state.pass()))
            .max_by_key(|revision| revision.key.pass())
    }
}

/// `owner`, a stored owner, as a plan names it.
fn live_owner(owner: &Owner<FrameId, JobId>) -> Owner<FrameId, JobRef> {
    match owner {
        Owner::Frame(frame) => Owner::Frame(frame.clone()),
        Owner::Interaction(job) => Owner::Interaction(JobRef::Live(job.clone())),
        Owner::WorkItem => Owner::WorkItem,
    }
}

/// `result` in the frame `frame`, at a position that the caller gives.
fn seen_result<F, R>(result: &RecordedResult<F, R>, frame: FrameRef) -> ResultView<'_> {
    ResultView {
        at: 0,
        frame,
        place: &result.place,
        end: &result.end,
        read: &result.read,
        produced: &result.produced,
        facts: &result.facts,
        late: result.late,
    }
}
