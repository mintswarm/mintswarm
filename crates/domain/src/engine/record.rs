//! Recording revisions, as `docs/architecture/pipelines.md` §6.6 states it: one rule builds every
//! [`PlannedRevision`], whether a call's own job produced it or a sequence's frame left with it,
//! and gives it the facts the review log reads.
//!
//! The facts follow from declarations and bindings alone. No name of an action, an outcome or a
//! custom kind decides any of them.

use std::fmt;

use super::bind::{Bound, BoundInput, BoundRevision};
use super::plan::{FrameRef, Plan};
use super::revision::{
    Judged, PlannedRevision, Revision, RevisionKey, RevisionRef, RevisionSource, Validity,
};
use super::state::RunState;
use super::view::{RunView, ViewError};
use crate::artefact::ArtefactKind;
use crate::ids::{FrameId, RunId};
use crate::pipeline::load::{
    CallPlace, CompiledProgram, PlaceChain, PlaceError, PlacedCall, Sha256,
};
use crate::pipeline::{ArtefactRef, EvidenceSubject, FrontmatterDecl, Name, builtins};

/// A call's job that has ended, with what it produced.
#[derive(Debug, Clone, Copy)]
pub struct Ended<'a> {
    /// The frame of the call.
    pub frame: &'a FrameId,
    /// Its place in the frame.
    pub place: &'a CallPlace,
    /// What its job carried as the call's inputs, never a new binding: a late job read what it
    /// was bound to when it was planned.
    pub inputs: &'a Bound,
    /// Whether the job came late.
    pub late: bool,
    /// Each output it produced, with the sha256 of its content.
    pub outputs: &'a [(Name, Sha256)],
}

/// What recording refuses, before it changes the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordError {
    /// The state does not fit the program.
    View(ViewError),
    /// The called action declares no such output.
    UndeclaredOutput(Name),
    /// A declared output's `from` names no site of the sequence's call list.
    UnknownReference(ArtefactRef),
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordError::View(error) => write!(f, "{error}"),
            RecordError::UndeclaredOutput(output) => {
                write!(f, "the called action declares no output `{output}`")
            }
            RecordError::UnknownReference(reference) => {
                write!(f, "`{reference}` names no site of the sequence's call list")
            }
        }
    }
}

impl std::error::Error for RecordError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RecordError::View(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ViewError> for RecordError {
    fn from(error: ViewError) -> RecordError {
        RecordError::View(error)
    }
}

impl From<PlaceError> for RecordError {
    fn from(error: PlaceError) -> RecordError {
        RecordError::View(error.into())
    }
}

/// Records the outputs of the ended job `ended` in `plan`, and gives their keys.
///
/// Each supersedes every valid revision of its frame, call path and output, at whatever place. A
/// late job's output is recorded as invalidated: it supersedes nothing, and no reference but a
/// rewind's reads it.
pub fn record_outputs(
    program: &CompiledProgram,
    state: &RunState,
    plan: &mut Plan,
    ended: &Ended<'_>,
) -> Result<Vec<RevisionKey>, RecordError> {
    let view = RunView {
        program,
        state,
        plan,
        opening: None,
    };
    let key = view.program_key(&FrameRef::Stored(ended.frame.clone()))?;
    let call = program.resolve_place(&key, ended.place)?;
    let source = produced(program, &state.run, &call, ended);
    let recorded = ended
        .outputs
        .iter()
        .map(|(output, sha256)| {
            let kind = declared_kind(&call, output)
                .ok_or_else(|| RecordError::UndeclaredOutput(output.clone()))?;
            let revision = Revision {
                key: RevisionKey {
                    frame: ended.frame.clone(),
                    place: ended.place.clone(),
                    path: call.path.clone(),
                    output: output.clone(),
                },
                kind,
                sha256: sha256.clone(),
                validity: if ended.late {
                    Validity::Invalidated
                } else {
                    Validity::Valid
                },
            };
            Ok(PlannedRevision {
                revision,
                source: source.clone(),
            })
        })
        .collect::<Result<Vec<_>, RecordError>>()?;
    Ok(append(program, state, plan, recorded))
}

/// Records in `plan` the declared outputs of the sequence whose frame `frame` leaves, as copies in
/// the frame of the call that entered it, and gives their keys. A root frame has none.
///
/// Each declared output whose `from` has a valid, current revision gets one, whatever the exit.
/// The caller keeps two orders:
///
/// - When an exit also ends the call site it was issued from, through an ordinary `skip` or a
///   status, that site's revisions of this pass are marked invalidated in the plan first, then
///   come the copies, and only then does the parent go on. Otherwise the parent would get a valid
///   copy of an output that counts as absent.
/// - An inner frame leaves before the frame around it, so an original stands before its copies.
pub fn record_copies(
    program: &CompiledProgram,
    state: &RunState,
    plan: &mut Plan,
    frame: &FrameId,
) -> Result<Vec<RevisionKey>, RecordError> {
    let view = RunView {
        program,
        state,
        plan,
        opening: None,
    };
    let left = FrameRef::Stored(frame.clone());
    let seen = view
        .frame(&left)
        .ok_or_else(|| ViewError::UnknownFrame(left.clone()))?;
    let Some((parent, place)) = seen.entered_by else {
        return Ok(Vec::new());
    };
    let FrameRef::Stored(parent_id) = &parent else {
        return Err(ViewError::UnknownFrame(parent).into());
    };
    let call = program.resolve_place(&view.program_key(&parent)?, place)?;
    let mut copies = Vec::new();
    let outputs = call.occurrence.action.iter().flat_map(|a| &a.outputs);
    for (output, decl) in outputs {
        let Some(from) = &decl.from else {
            continue;
        };
        let position = view
            .position(&left, &from.call)?
            .ok_or_else(|| RecordError::UnknownReference(from.clone()))?;
        let Some(original) = view.current_revision(&left, from, position) else {
            continue;
        };
        copies.push(PlannedRevision {
            revision: Revision {
                key: RevisionKey {
                    frame: parent_id.clone(),
                    place: place.clone(),
                    path: seen.path.clone(),
                    output: output.clone(),
                },
                kind: decl.kind.clone(),
                sha256: original.sha256.clone(),
                validity: Validity::Valid,
            },
            source: RevisionSource::Copy {
                of: RevisionRef {
                    run: state.run.clone(),
                    key: original.key.clone(),
                },
            },
        });
    }
    Ok(append(program, state, plan, copies))
}

/// Appends `recorded` to `plan`, each valid one superseding the valid revisions of its frame, call
/// path and output, and gives their keys.
fn append(
    program: &CompiledProgram,
    state: &RunState,
    plan: &mut Plan,
    recorded: Vec<PlannedRevision>,
) -> Vec<RevisionKey> {
    let mut keys = Vec::new();
    for new in recorded {
        let key = new.revision.key.clone();
        if new.revision.validity == Validity::Valid {
            supersede(program, state, plan, &key);
        }
        plan.revisions.push(new);
        keys.push(key);
    }
    keys
}

/// Marks superseded every valid revision of the frame, call path and output of `key`: one of the
/// plan itself in place, and a stored one through the plan's validities.
fn supersede(program: &CompiledProgram, state: &RunState, plan: &mut Plan, key: &RevisionKey) {
    let view = RunView {
        program,
        state,
        plan,
        opening: None,
    };
    let replaced: Vec<RevisionKey> = view
        .revisions()
        .filter(|old| old.validity == Validity::Valid)
        .map(|old| old.key)
        .filter(|old| old.frame == key.frame && old.path == key.path && old.output == key.output)
        .cloned()
        .collect();
    for old in replaced {
        set_validity(plan, &old, Validity::Superseded);
    }
}

/// Gives the revision `key` the validity `validity` in `plan`: one of the plan itself in place,
/// and a stored one through the plan's validities, where a later change replaces an earlier one.
pub(super) fn set_validity(plan: &mut Plan, key: &RevisionKey, validity: Validity) {
    let planned = plan
        .revisions
        .iter_mut()
        .find(|planned| planned.revision.key == *key);
    if let Some(planned) = planned {
        planned.revision.validity = validity;
        return;
    }
    match plan.validities.iter_mut().find(|(of, _)| of == key) {
        Some((_, changed)) => *changed = validity,
        None => plan.validities.push((key.clone(), validity)),
    }
}

/// The declared kind of the output `output` of what `call` calls.
fn declared_kind(call: &PlacedCall<'_>, output: &Name) -> Option<Name> {
    if let Some(action) = &call.occurrence.action {
        return action.outputs.get(output).map(|decl| decl.kind.clone());
    }
    let signature = builtins::signature(call.site.call.as_str())?;
    let declared = signature
        .outputs
        .iter()
        .find(|sig| sig.name == output.as_str())?;
    Name::parse(declared.kind.as_str()).ok()
}

/// Where the outputs of `ended`, the job of `call` in the run `run`, come from, with the facts of
/// the review log. A late output refers to no review, so it is never at a review cap, and what it
/// judged stays unless that comes from the review.
fn produced(
    program: &CompiledProgram,
    run: &RunId,
    call: &PlacedCall<'_>,
    ended: &Ended<'_>,
) -> RevisionSource {
    let action = call.occurrence.action.as_ref();
    let evidence = action.and_then(|action| action.evidence.as_ref());
    let subject = evidence.map(|evidence| &evidence.subject);
    let responds_to = if ended.late {
        None
    } else {
        review_referred_to(program, subject, ended.inputs)
    };
    let in_exceeded = ended
        .place
        .steps
        .iter()
        .any(|step| matches!(step.chain, PlaceChain::Exceeded { .. }));
    // Every `exceeded` step of a place has the place's own site as its `from`.
    let at_review_cap = in_exceeded
        && responds_to.as_ref().is_some_and(|review| {
            review.run == *run
                && review.key.frame == *ended.frame
                && review.key.place.site == ended.place.site
                && review.key.place.steps.is_empty()
        });
    RevisionSource::Produced {
        at_review_cap,
        judged: judged(program, subject, ended),
        responds_to,
    }
}

/// The review that a call with the evidence subject `subject` refers to: the one bound to the
/// subject's input, else the one bound to the only input that holds a review.
fn review_referred_to(
    program: &CompiledProgram,
    subject: Option<&EvidenceSubject>,
    inputs: &Bound,
) -> Option<RevisionRef> {
    let review = |input: &BoundInput| match input {
        BoundInput::Revision(bound) if is_review(program, bound) => Some(bound.revision.clone()),
        _ => None,
    };
    if let Some(EvidenceSubject::Input(input)) = subject
        && let Some(found) = inputs.inputs.get(input).and_then(review)
    {
        return Some(found);
    }
    let mut reviews = inputs.inputs.values().filter_map(review);
    let only = reviews.next()?;
    reviews.next().is_none().then_some(only)
}

/// What `ended` judged, from what its evidence subject `subject` is bound to.
fn judged(
    program: &CompiledProgram,
    subject: Option<&EvidenceSubject>,
    ended: &Ended<'_>,
) -> Judged {
    let provider = |name: &Name| match name.as_str() {
        "pr_diff" => Judged::PrDiff,
        "pr_delta" => Judged::PrDelta,
        _ => Judged::Nothing,
    };
    match subject {
        None => Judged::Nothing,
        Some(EvidenceSubject::Provider(declared)) => provider(&declared.provided),
        Some(EvidenceSubject::Input(input)) => match ended.inputs.inputs.get(input) {
            Some(BoundInput::Revision(bound)) if is_review(program, bound) => {
                if ended.late {
                    Judged::Nothing
                } else {
                    Judged::AsReferred
                }
            }
            Some(BoundInput::Revision(bound)) => Judged::Artefact {
                kind: bound.kind.clone(),
                sha256: bound.sha256.clone(),
            },
            Some(BoundInput::Provider(name)) => provider(name),
            Some(BoundInput::Template(_)) | None => Judged::Nothing,
        },
    }
}

/// Whether `bound` is a review result: of the built-in kind, or of a custom kind whose
/// frontmatter is that built-in.
fn is_review(program: &CompiledProgram, bound: &BoundRevision) -> bool {
    let review = ArtefactKind::ReviewResult.as_str();
    let frontmatter = program
        .kinds
        .get(&bound.kind)
        .and_then(|kind| kind.frontmatter.as_ref());
    match frontmatter {
        Some(FrontmatterDecl::Builtin(builtin)) => builtin.as_str() == review,
        _ => bound.kind.as_str() == review,
    }
}
