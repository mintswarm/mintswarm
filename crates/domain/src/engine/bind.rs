//! Binding a call's inputs: which revision each reference of its `with` reads, as
//! `docs/architecture/pipelines.md` §6.5 and §6.6 state it.
//!
//! Where the call stands decides what it may read ([`ReadScope`]), so no caller says whether a
//! reference is forward, backward or in a `rewind` chain.
//!
//! `$in.<name>` gives what the holder ran with, the call whose action's chain or whose sequence's
//! call list the reader stands in. The holder's own `with` is read for it, and a `$in` there leads
//! to the next holder up. Each is read in one of three ways:
//!
//! 1. **A call on the way has a result:** the holder, or a call below it that the `$in` has come
//!    through. The revisions that the result nearest to the reader names as read, whatever has
//!    happened to them since.
//! 2. **None has, and no `rewind` chain leads to the holder.** As a call that is bound now: the
//!    holder has not run yet, or it is a sequence that still runs, so nothing it reads in its run
//!    has moved.
//! 3. **None has, and a `rewind` chain leads to the holder.** As of the moment the holder was
//!    reached: it was abandoned or lost before it finished, and its frame may have gone on since.
//!
//! Without a result, a cross-run reference gives what the origin run has now, in both cases: an
//! opening run can still go on.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::plan::FrameRef;
use super::revision::{Revision, RevisionKey, RevisionRef, Validity};
use super::state::{Cause, PreviousRun, ResultEnd};
use super::view::{RunView, SeenRevision, ViewError, is_current, is_site_output};
use crate::ids::{FrameId, RunId};
use crate::pipeline::builtins::{self, Inputs};
use crate::pipeline::load::{
    CallPlace, Direction, Holder, PlaceChain, PlaceError, PlacedCall, ReadScope, Sha256,
};
use crate::pipeline::{
    ArtefactRef, CrossRunRef, InputBinding, Name, ParamArg, ParamValue, PlaceholderRef, Provider,
    Segment,
};

/// What binding a call gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// The call's inputs.
    Bound(Bound),
    /// The call cannot be made, and has the status `failed` with this cause.
    Failed(Cause),
}

/// What a call is bound to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bound {
    /// Each input that is present. An optional input that is absent is left out.
    pub inputs: BTreeMap<Name, BoundInput>,
    /// The outputs the call must produce: every declared one that is not optional, and one that
    /// is `required_when` an input only when that input is bound.
    pub required: BTreeSet<Name>,
}

impl Bound {
    /// Every revision the call reads, those of a template's placeholders included, each once.
    pub fn read(&self) -> Vec<RevisionRef> {
        fn collect(input: &BoundInput, read: &mut BTreeSet<RevisionRef>) {
            match input {
                BoundInput::Revision(bound) => {
                    read.insert(bound.revision.clone());
                }
                BoundInput::Provider(_) => {}
                BoundInput::Template(placeholders) => {
                    for (_, input) in placeholders {
                        collect(input, read);
                    }
                }
            }
        }
        let mut read = BTreeSet::new();
        for input in self.inputs.values() {
            collect(input, &mut read);
        }
        read.into_iter().collect()
    }
}

/// What one input is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundInput {
    /// A revision, of this run or of an origin run.
    Revision(BoundRevision),
    /// What the provider of this name gives.
    Provider(Name),
    /// A composed text, as what each of its placeholders is bound to, in the text's order.
    Template(Vec<(PlaceholderRef, BoundInput)>),
}

/// A revision an input is bound to, with its kind and content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundRevision {
    /// The revision.
    pub revision: RevisionRef,
    /// Its artefact kind.
    pub kind: Name,
    /// The sha256 of its content.
    pub sha256: Sha256,
}

/// What binding refuses: a definition the loader refuses, or a state that lacks what its runs
/// record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindError {
    /// The state does not fit the program.
    View(ViewError),
    /// The called action declares no such input.
    UnknownInput(Name),
    /// A reference names no site of the call list it reads.
    UnknownReference(ArtefactRef),
    /// A `$in.<name>` in a pipeline's own call list, which has no inputs.
    NoInputs(Name),
    /// A `$param.<name>` that the loader has not substituted.
    Unsubstituted(Name),
    /// A required input is absent.
    Unbound(Name),
    /// The call at this place in the frame has an output and no result that says what it read.
    NoResult(FrameRef, CallPlace),
    /// A result names a revision as read that its run does not have.
    UnknownRevision(Box<RevisionKey>),
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BindError::View(error) => write!(f, "{error}"),
            BindError::UnknownInput(input) => {
                write!(f, "the called action declares no input `{input}`")
            }
            BindError::UnknownReference(reference) => {
                write!(f, "`{reference}` names no site of the call list it reads")
            }
            BindError::NoInputs(input) => {
                write!(f, "`$in.{input}` in a call list that has no inputs")
            }
            BindError::Unsubstituted(param) => {
                write!(f, "`$param.{param}` was not substituted at load")
            }
            BindError::Unbound(input) => write!(f, "the required input `{input}` is absent"),
            BindError::NoResult(frame, place) => write!(
                f,
                "the call at {place:?} in {frame:?} has an output, but no result says what it read"
            ),
            BindError::UnknownRevision(key) => {
                write!(f, "a result read {key:?}, which its run does not have")
            }
        }
    }
}

impl std::error::Error for BindError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BindError::View(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ViewError> for BindError {
    fn from(error: ViewError) -> BindError {
        BindError::View(error)
    }
}

impl From<PlaceError> for BindError {
    fn from(error: PlaceError) -> BindError {
        BindError::View(error.into())
    }
}

/// Binds the call at `place` in `frame`: every input its call site gives, and the outputs it
/// must then produce.
///
/// A cross-run reference to a revision that the origin run does not have fails the call, whether
/// or not the input is optional.
pub fn bind(view: &RunView<'_>, frame: &FrameRef, place: &CallPlace) -> Result<Binding, BindError> {
    let call = Call::at(view, frame, place.clone())?;
    let mut inputs = BTreeMap::new();
    for (input, binding) in &call.placed.site.with {
        let optional = optional_input(view, &call.placed, input)
            .ok_or_else(|| BindError::UnknownInput(input.clone()))?;
        match call.read(view, binding, How::Now, Trail::default())? {
            Found::Present(bound) => {
                inputs.insert(input.clone(), bound);
            }
            Found::Absent if optional => {}
            Found::Absent => return Err(BindError::Unbound(input.clone())),
            Found::Failed(cause) => return Ok(Binding::Failed(cause)),
        }
    }
    let required = required_outputs(&call.placed, &inputs);
    Ok(Binding::Bound(Bound { inputs, required }))
}

/// Whether the input `input` of what `call` calls is optional; `None` when it declares none.
fn optional_input(view: &RunView<'_>, call: &PlacedCall<'_>, input: &Name) -> Option<bool> {
    if let Some(action) = &call.occurrence.action {
        return action.inputs.get(input).map(|decl| decl.optional);
    }
    match builtins::signature(call.site.call.as_str())?.inputs {
        Inputs::Fixed(inputs) => inputs
            .iter()
            .find(|sig| sig.name == input.as_str())
            .map(|sig| sig.optional),
        Inputs::OfParam(param) => {
            let (_, value) = call
                .site
                .params
                .iter()
                .find(|(name, _)| name.as_str() == param)?;
            let ParamArg::Text(ParamValue::Value(named)) = value else {
                return None;
            };
            let action = view.program.actions.get(&Name::parse(named).ok()?)?;
            action.inputs.get(input).map(|decl| decl.optional)
        }
    }
}

/// The outputs that `call` must produce when it is bound to `inputs`.
fn required_outputs(call: &PlacedCall<'_>, inputs: &BTreeMap<Name, BoundInput>) -> BTreeSet<Name> {
    match &call.occurrence.action {
        Some(action) => action
            .outputs
            .iter()
            .filter(|(_, decl)| !decl.optional)
            .filter(|(_, decl)| {
                decl.required_when
                    .as_ref()
                    .is_none_or(|input| inputs.contains_key(input))
            })
            .map(|(name, _)| name.clone())
            .collect(),
        None => builtins::signature(call.site.call.as_str())
            .into_iter()
            .flat_map(|signature| signature.outputs)
            .filter(|output| !output.optional)
            .filter_map(|output| Name::parse(output.name).ok())
            .collect(),
    }
}

/// What a binding form gives.
enum Found {
    Present(BoundInput),
    Absent,
    Failed(Cause),
}

/// How the references of a call's `with` are read.
#[derive(Clone, Copy)]
enum How<'a> {
    /// As those of a call that is bound now.
    Now,
    /// From the revisions that a result names as read: the call's own, or that of a call which
    /// read them through it.
    Recorded(&'a [RevisionRef]),
    /// As of the moment the call was reached.
    Reached,
}

/// What has led to the call whose `with` is read.
#[derive(Clone, Copy, Default)]
struct Trail<'a> {
    /// Whether a `rewind` chain has.
    rewound: bool,
    /// What the call with a result that is nearest to the reader names as read: one that has led
    /// here through `$in`, else this call.
    recorded: Option<&'a [RevisionRef]>,
}

/// A call whose `with` is read: the one that is bound, or a holder further up.
struct Call<'a> {
    frame: FrameRef,
    place: CallPlace,
    scope: ReadScope,
    placed: PlacedCall<'a>,
}

impl<'a> Call<'a> {
    /// The call at `place` in `frame`.
    fn at(view: &RunView<'a>, frame: &FrameRef, place: CallPlace) -> Result<Self, BindError> {
        let key = view.program_key(frame)?;
        Ok(Call {
            frame: frame.clone(),
            scope: view.program.read_scope(&key, &place)?,
            placed: view.program.resolve_place(&key, &place)?,
            place,
        })
    }

    /// What `binding`, one of this call's `with`, gives when its references are read as `how`
    /// says.
    fn read(
        &self,
        view: &RunView<'a>,
        binding: &InputBinding,
        how: How<'a>,
        trail: Trail<'a>,
    ) -> Result<Found, BindError> {
        match binding {
            InputBinding::Artefact(reference) => self.reference(view, reference, how),
            InputBinding::Input(input) => self.holder_input(view, &input.0, trail),
            InputBinding::Param(param) => Err(BindError::Unsubstituted(param.0.clone())),
            InputBinding::Provider(provider) => provided(view, provider, trail.recorded),
            InputBinding::Template(template) => {
                let mut bound = Vec::new();
                let mut absent = false;
                for segment in &template.0 {
                    let Segment::Placeholder(placeholder) = segment else {
                        continue;
                    };
                    let found = match placeholder {
                        PlaceholderRef::Artefact(reference) => {
                            self.reference(view, reference, how)?
                        }
                        PlaceholderRef::Input(input) => self.holder_input(view, &input.0, trail)?,
                        PlaceholderRef::Param(param) => {
                            return Err(BindError::Unsubstituted(param.0.clone()));
                        }
                    };
                    match found {
                        Found::Present(input) => bound.push((placeholder.clone(), input)),
                        Found::Absent => absent = true,
                        Found::Failed(cause) => return Ok(Found::Failed(cause)),
                    }
                }
                if absent {
                    return Ok(Found::Absent);
                }
                Ok(Found::Present(BoundInput::Template(bound)))
            }
        }
    }

    /// What `$in.<input>` gives to this call: what its holder ran with.
    fn holder_input(
        &self,
        view: &RunView<'a>,
        input: &Name,
        trail: Trail<'a>,
    ) -> Result<Found, BindError> {
        let (frame, place) = match self.scope.holder {
            Holder::Call { steps } => (self.frame.clone(), self.place.holder(steps)),
            Holder::Frame => {
                let entered_by = view.frame(&self.frame).and_then(|frame| frame.entered_by);
                let (parent, place) =
                    entered_by.ok_or_else(|| BindError::NoInputs(input.clone()))?;
                (parent, place.clone())
            }
        };
        let holder = Call::at(view, &frame, place)?;
        let Some(binding) = holder.placed.site.with.get(input) else {
            return Ok(Found::Absent);
        };
        let rewound = trail.rewound || self.scope.rewind;
        let recorded = match trail.recorded {
            Some(read) => Some(read),
            None => holder.recorded(view)?,
        };
        let how = match recorded {
            Some(read) => How::Recorded(read),
            None if rewound && !holder.scope.rewind => How::Reached,
            None => How::Now,
        };
        holder.read(view, binding, how, Trail { rewound, recorded })
    }

    /// The revisions that this call's first result names as read; `None` when it has no result.
    /// A lost attempt is none, and neither is the status of a call that was never bound. A
    /// refused `restart`, an assessment the loader does not expand, a call that a failover failed
    /// at `ATTEMPT_CAP`, or an `await_event` call that cannot wait, that names no revision is none
    /// either: the call was never bound, or read no revision, and binding it now gives the same.
    /// The causes of a run's end and of a run's entry, an uncaught status, a hand-over, a lineage
    /// match and an unmatched entry, and that of a failed rewind stand only on escalations and
    /// never on a call's result, so they read as bound, as a status without a cause does.
    fn recorded(&self, view: &RunView<'a>) -> Result<Option<&'a [RevisionRef]>, BindError> {
        let result = view.results().find(|result| {
            let bound = match result.end {
                ResultEnd::Outcome(_) | ResultEnd::Suspended => true,
                ResultEnd::Status { cause, .. } => match cause {
                    Some(Cause::ProvidedAbsent { .. }) => false,
                    Some(
                        Cause::CrossesMerge { .. }
                        | Cause::UnexpandedAssessment { .. }
                        | Cause::HomeLost
                        | Cause::NoSubject
                        | Cause::UnsupportedEvent { .. }
                        | Cause::ForeignPr { .. },
                    ) => !result.read.is_empty(),
                    Some(
                        Cause::Uncaught { .. }
                        | Cause::HandedOver { .. }
                        | Cause::RewindFailed { .. }
                        | Cause::Lineage { .. }
                        | Cause::Unmatched,
                    )
                    | None => true,
                },
                ResultEnd::LostAttempt => false,
            };
            bound && result.frame == self.frame && *result.place == self.place
        });
        if let Some(result) = result {
            return Ok(Some(result.read));
        }
        let produced = view.revisions().any(|revision| {
            FrameRef::Stored(revision.key.frame.clone()) == self.frame
                && revision.key.place == self.place
        });
        if produced {
            return Err(BindError::NoResult(self.frame.clone(), self.place.clone()));
        }
        Ok(None)
    }

    /// What `reference` gives to this call.
    fn reference(
        &self,
        view: &RunView<'a>,
        reference: &ArtefactRef,
        how: How<'a>,
    ) -> Result<Found, BindError> {
        let Some(list) = view.list_frame(&self.frame, &self.place, self.scope.holder) else {
            return Ok(Found::Absent);
        };
        let position = view
            .position(&list, &reference.call)?
            .ok_or_else(|| BindError::UnknownReference(reference.clone()))?;
        let found = match how {
            How::Now => self.now(view, &list, reference, position),
            How::Recorded(read) => {
                let run = &view.state.run;
                let named = read.iter().find(|read| {
                    read.run == *run
                        && FrameRef::Stored(read.key.frame.clone()) == list
                        && is_site_output(&read.key, reference)
                });
                match named {
                    Some(read) => Some(
                        view.revisions()
                            .find(|revision| *revision.key == read.key)
                            .ok_or_else(|| {
                                BindError::UnknownRevision(Box::new(read.key.clone()))
                            })?,
                    ),
                    None => None,
                }
            }
            How::Reached => self.reached(view, &list, reference, position),
        };
        Ok(found.map_or(Found::Absent, |revision| {
            Found::Present(bound_revision(&view.state.run, revision))
        }))
    }

    /// The revision that `reference`, to the site at `position` of the frame `list`, reads when
    /// this call is bound now.
    fn now(
        &self,
        view: &RunView<'a>,
        list: &FrameRef,
        reference: &ArtefactRef,
        position: usize,
    ) -> Option<SeenRevision<'a>> {
        if self.scope.rewind {
            return latest(view.site_revisions(list, reference));
        }
        match self.scope.direction(position) {
            Direction::Forward => view.current_revision(list, reference, position),
            Direction::Backward => latest(valid(view.site_revisions(list, reference))),
        }
    }

    /// The revision that `reference`, to the site at `position` of the frame `list`, read at the
    /// moment this call was reached, whatever its validity now.
    ///
    /// A late output is none: the frame never went on with it. In the call's own frame, which may
    /// have gone on, only what stood before the call in its pass counts. A frame that a sequence
    /// call entered had ended its passes before a chain of its action was reached.
    fn reached(
        &self,
        view: &RunView<'a>,
        list: &FrameRef,
        reference: &ArtefactRef,
        position: usize,
    ) -> Option<SeenRevision<'a>> {
        let state = view.frame(list)?.state;
        let pass = match self.scope.holder {
            Holder::Frame => self.place.pass,
            Holder::Call { .. } => state.pass(),
        };
        let stood = |made_in: u32| match self.scope.holder {
            Holder::Call { .. } => true,
            Holder::Frame => {
                made_in < pass
                    || (made_in == pass
                        && (position < self.scope.at
                            || (position == self.scope.at && self.follows_its_site())))
            }
        };
        let forward = self.scope.direction(position) == Direction::Forward;
        let late: BTreeSet<&RevisionKey> = view
            .results()
            .filter(|result| result.late)
            .flat_map(|result| result.produced)
            .collect();
        latest(
            view.site_revisions(list, reference)
                .filter(|revision| !late.contains(revision.key))
                .filter(|revision| stood(revision.key.pass()))
                .filter(|revision| {
                    !forward || is_current(state, position, revision.key.pass(), pass)
                }),
        )
    }

    /// Whether this call was reached after its call-list site had run in the same pass. An
    /// `exceeded` step does not say which chain issued the transfer; the loader refuses a
    /// reference there to the output of a site whose issuing chain runs before it.
    fn follows_its_site(&self) -> bool {
        self.place.steps.first().is_some_and(|step| {
            !matches!(
                step.chain,
                PlaceChain::SiteBefore | PlaceChain::ActionBefore | PlaceChain::Timeout(_)
            )
        })
    }
}

/// The revision of the greatest pass. A call-list site runs at most once in a pass of its frame,
/// so there is never a tie.
fn latest<'a>(revisions: impl Iterator<Item = SeenRevision<'a>>) -> Option<SeenRevision<'a>> {
    revisions.max_by_key(|revision| revision.key.pass())
}

/// Those of `revisions` that are valid.
fn valid<'a>(
    revisions: impl Iterator<Item = SeenRevision<'a>>,
) -> impl Iterator<Item = SeenRevision<'a>> {
    revisions.filter(|revision| revision.validity == Validity::Valid)
}

/// `revision` of the run `run` as an input.
fn bound_revision(run: &RunId, revision: SeenRevision<'_>) -> BoundInput {
    BoundInput::Revision(BoundRevision {
        revision: RevisionRef {
            run: run.clone(),
            key: revision.key.clone(),
        },
        kind: revision.kind.clone(),
        sha256: revision.sha256.clone(),
    })
}

/// What `provider` gives: the provider itself, or the revision its `ref` names in an origin run.
/// That is the one among `recorded`, when a call with a result has read it.
fn provided(
    view: &RunView<'_>,
    provider: &Provider,
    recorded: Option<&[RevisionRef]>,
) -> Result<Found, BindError> {
    let (origin, also_invalidated) = match provider.provided.as_str() {
        "previous_run" => (view.state.previous.as_ref(), true),
        "origin_run" => (view.opening, false),
        _ => (None, false),
    };
    let Some(reference) = &provider.reference else {
        return Ok(Found::Present(BoundInput::Provider(
            provider.provided.clone(),
        )));
    };
    if let (Some(origin), Some(recorded)) = (origin, recorded) {
        return recorded_origin_revision(origin, reference, recorded);
    }
    let found = origin.and_then(|origin| origin_revision(origin, reference, also_invalidated));
    Ok(found.map_or_else(
        || {
            Found::Failed(Cause::ProvidedAbsent {
                provider: provider.provided.clone(),
                run: origin.map(|origin| origin.run.clone()),
                reference: reference.clone(),
            })
        },
        Found::Present,
    ))
}

/// The revision of the run `origin` among `recorded`, what a call has read, that `reference`
/// names, whatever its validity now. When there is none, the call ran without the input.
///
/// A result does not say which input read which revision. When a call has read two revisions of
/// one output, the first in the order of [`RevisionRef`] counts for every input that names it.
fn recorded_origin_revision(
    origin: &PreviousRun,
    reference: &CrossRunRef,
    recorded: &[RevisionRef],
) -> Result<Found, BindError> {
    // A revision's path starts with the pipeline's name, and a reference's does not.
    let named = recorded.iter().find(|read| {
        read.run == origin.run
            && read.key.path.0.get(1..) == Some(reference.path.0.as_slice())
            && read.key.output == reference.output
    });
    let Some(named) = named else {
        return Ok(Found::Absent);
    };
    let revision = origin
        .revisions
        .iter()
        .find(|revision| revision.key == named.key)
        .ok_or_else(|| BindError::UnknownRevision(Box::new(named.key.clone())))?;
    Ok(Found::Present(origin_input(origin, revision)))
}

/// `revision` of the run `origin` as an input.
fn origin_input(origin: &PreviousRun, revision: &Revision) -> BoundInput {
    BoundInput::Revision(BoundRevision {
        revision: RevisionRef {
            run: origin.run.clone(),
            key: revision.key.clone(),
        },
        kind: revision.kind.clone(),
        sha256: revision.sha256.clone(),
    })
}

/// The revision that `reference` names in the run `origin`, which may be pinned to other
/// definitions, so only its own frames and revisions are read.
///
/// Each segment but the last is followed into the frame that the call-list site of that name
/// entered in its greatest pass. Of the last site's revisions the one of the greatest pass
/// counts: any but a late one with `also_invalidated`, else a valid one. #1250 decides whether
/// `origin_run` reads an invalidated one too.
fn origin_revision(
    origin: &PreviousRun,
    reference: &CrossRunRef,
    also_invalidated: bool,
) -> Option<BoundInput> {
    let (site, entering) = reference.path.0.split_last()?;
    let root = origin
        .frames
        .iter()
        .find(|frame| frame.entered_by.is_none())?;
    let mut at: &FrameId = &root.id;
    for segment in entering {
        let (frame, _) = origin
            .frames
            .iter()
            .filter_map(|frame| Some((frame, frame.entered_by.as_ref()?)))
            .filter(|(_, by)| {
                by.parent == *at && by.place.site == *segment && by.place.steps.is_empty()
            })
            .max_by_key(|(_, by)| by.place.pass)?;
        at = &frame.id;
    }
    let named = ArtefactRef {
        call: site.clone(),
        output: reference.output.clone(),
    };
    let late = |key: &RevisionKey| {
        origin
            .results
            .iter()
            .any(|result| result.late && result.produced.contains(key))
    };
    let revision = origin
        .revisions
        .iter()
        .filter(|revision| revision.key.frame == *at && is_site_output(&revision.key, &named))
        .filter(|revision| {
            if also_invalidated {
                !late(&revision.key)
            } else {
                revision.validity == Validity::Valid
            }
        })
        .max_by_key(|revision| revision.key.pass())?;
    Some(origin_input(origin, revision))
}
