//! The subject of an event wait, and the rule that plans an `await_event` call as one, as "Event
//! waits at planning" in the section "How an invocation runs" of
//! `docs/architecture/pipeline-engine.md` states it.
//!
//! The engine reads no store, so the caller gives the run's pull request as a [`Subject`]: the
//! event source that judges it, the pull request itself, and the pull request each `pr_ref`
//! revision the call can bind names. `event_wait` checks an `await_event` call against it when
//! the walk reaches the call's own work, and gives the [`EventWait`] its own job carries, or the
//! cause of the `failed` status the call records instead.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use super::bind::{Bound, BoundInput};
use super::invocation::InvocationError;
use super::state::Cause;
use crate::pipeline::Name;
use crate::pipeline::builtins;
use crate::pipeline::events::{Event, EventSource};
use crate::pipeline::load::{PlacedCall, Sha256};

/// The built-in that waits for an external event.
const AWAIT_EVENT: &str = "await_event";

/// The input of an `await_event` call that names the pull request it waits on.
const PR: &str = "pr";

/// A pull request an event wait watches, or a bound `pr` names: its repository, folded to ASCII
/// lower case, and its number.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubjectPr {
    repository: String,
    number: NonZeroU64,
}

impl SubjectPr {
    /// Pull request `number` of `repository` (`owner/name`, any case).
    pub fn new(repository: impl Into<String>, number: NonZeroU64) -> SubjectPr {
        let mut repository = repository.into();
        repository.make_ascii_lowercase();
        SubjectPr { repository, number }
    }

    /// Its repository, in lower case.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// Its number.
    pub fn number(&self) -> NonZeroU64 {
        self.number
    }
}

/// What the caller gives of the run's pull request, the subject of its event waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// The event source that judges the pull request.
    pub source: EventSource,
    /// The run's pull request.
    pub pr: SubjectPr,
    /// The pull request each `pr_ref` revision the call can bind names, keyed by the content
    /// sha256 of the revision: every `pr_ref` revision of the run itself, of its opening run
    /// (`origin_run`) and of the run a rematch ended (`previous_run`).
    pub pr_refs: BTreeMap<Sha256, SubjectPr>,
}

/// What the own job of an `await_event` call waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventWait {
    /// The name of the event source that judges the events.
    pub source: &'static str,
    /// The pull request it watches: the run's own.
    pub subject: SubjectPr,
    /// The events its call site names, in the call site's order, each once.
    pub events: Vec<Event>,
}

/// Whether `placed` calls the built-in `await_event`.
pub(super) fn is_await_event(placed: &PlacedCall<'_>) -> bool {
    placed.occurrence.action.is_none() && placed.site.call.as_str() == AWAIT_EVENT
}

/// What [`event_wait`] gives for a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Waits {
    /// The call is no `await_event` call.
    No,
    /// The call waits as this says.
    Wait(EventWait),
    /// The call cannot wait, and records the status `failed` with this cause.
    Fails(Cause),
}

/// The event wait of the call `placed`, bound to `bound`, over the caller's `subject`.
///
/// Any call but one of the built-in `await_event` gives [`Waits::No`]. An `await_event` call
/// fails, the first that applies:
///
/// 1. with [`Cause::NoSubject`] when there is no subject, as for a run with no pull request;
/// 2. with [`Cause::ForeignPr`] when its bound `pr` names another pull request than the
///    subject's;
/// 3. with [`Cause::UnsupportedEvent`] for the first event, in the call site's order, that the
///    subject's source does not give.
///
/// Otherwise it waits on the subject's pull request for the events its call site names. A bound
/// `pr` that is no revision the subject resolves is refused
/// ([`InvocationError::UnresolvedPr`]): the caller gives the identity of every `pr_ref` the call
/// can bind.
pub(super) fn event_wait(
    placed: &PlacedCall<'_>,
    bound: &Bound,
    subject: Option<&Subject>,
) -> Result<Waits, InvocationError> {
    if !is_await_event(placed) {
        return Ok(Waits::No);
    }
    let Some(subject) = subject else {
        return Ok(Waits::Fails(Cause::NoSubject));
    };
    if let Some(bound) = bound.inputs.iter().find(|(name, _)| name.as_str() == PR) {
        let named = match bound.1 {
            BoundInput::Revision(revision) => subject
                .pr_refs
                .get(&revision.sha256)
                .ok_or_else(|| InvocationError::UnresolvedPr(Some(revision.sha256.clone())))?,
            BoundInput::Provider(_) | BoundInput::Template(_) => {
                return Err(InvocationError::UnresolvedPr(None));
            }
        };
        if *named != subject.pr {
            return Ok(Waits::Fails(Cause::ForeignPr {
                repository: named.repository.clone(),
                number: named.number,
            }));
        }
    }
    let signature = builtins::signature(AWAIT_EVENT)
        .ok_or_else(|| InvocationError::UnknownBuiltin(placed.site.call.clone()))?;
    let events: Vec<Event> = builtins::known_outcomes(signature, &placed.site.params)
        .into_iter()
        .filter_map(Event::parse)
        .collect();
    if let Some(event) = events
        .iter()
        .find(|event| !subject.source.events.contains(event))
    {
        let event =
            Name::parse(event.as_str()).expect("every name of the event catalogue is a name");
        return Ok(Waits::Fails(Cause::UnsupportedEvent { event }));
    }
    Ok(Waits::Wait(EventWait {
        source: subject.source.name,
        subject: subject.pr.clone(),
        events,
    }))
}
