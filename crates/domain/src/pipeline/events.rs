//! The external events an `await_event` call waits for: the closed catalogue of event names, the
//! event sources that give them and the `github` source's predicates.
//!
//! [`Event`] is the catalogue, and [`EVENT_NAMES`] spells it as the `await_event` signature's
//! outcomes. [`GITHUB`] describes the one event source: the tracker kind it reads, the subject it
//! watches and the events it gives. [`holds`] is each event's pure rule over a
//! [`GithubSnapshot`], the state of one pull request and of the listener waiting on it, as
//! `docs/architecture/pipelines.md`, "Event sources", states them; [`first_holding`] picks the
//! first event that holds in the listener's order. Deriving the snapshot from the tracker's reads
//! is not this module's job.

use std::collections::BTreeSet;

use crate::hosting::Host;
use crate::item_dag::pull::PullState;
use crate::names::named_enum;
use crate::tracker::Login;

named_enum! {
    /// An external event of the closed catalogue, which an `await_event` call names in its
    /// `events` param and takes as an outcome.
    pub enum Event {
        /// The required and counted checks at the head passed.
        ChecksPassed => "checks_passed",
        /// A counted check at the head failed.
        ChecksFailed => "checks_failed",
        /// The pull request conflicts with its base.
        Conflict => "conflict",
        /// The pull request merges cleanly into its base.
        Mergeable => "mergeable",
        /// A new review approved the pull request.
        Approved => "approved",
        /// A new review requested changes.
        ChangesRequested => "changes_requested",
        /// A new review commented.
        Commented => "commented",
        /// The pull request was merged.
        Merged => "merged",
        /// The pull request was closed without a merge.
        Closed => "closed",
    }
}

/// The catalogue's names, in [`Event::ALL`] order: the `await_event` signature's outcomes.
pub const EVENT_NAMES: [&str; 9] = [
    Event::ChecksPassed.as_str(),
    Event::ChecksFailed.as_str(),
    Event::Conflict.as_str(),
    Event::Mergeable.as_str(),
    Event::Approved.as_str(),
    Event::ChangesRequested.as_str(),
    Event::Commented.as_str(),
    Event::Merged.as_str(),
    Event::Closed.as_str(),
];

impl Event {
    /// The event named `name`, `None` for a name outside the catalogue.
    pub fn parse(name: &str) -> Option<Event> {
        Event::ALL
            .iter()
            .copied()
            .find(|event| event.as_str() == name)
    }

    /// Whether a wait that ends with this event outputs its `refusal` artefact: true for
    /// `checks_failed`, `conflict` and `changes_requested` only.
    pub const fn carries_refusal(self) -> bool {
        matches!(
            self,
            Event::ChecksFailed | Event::Conflict | Event::ChangesRequested
        )
    }
}

/// The kind of subject an event source watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectKind {
    /// A pull request.
    PullRequest,
}

/// An event source: where the events of a wait come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventSource {
    /// The source's name, as a listener records it.
    pub name: &'static str,
    /// The tracker kind whose reads it judges.
    pub tracker: Host,
    /// The kind of subject it watches.
    pub subject: SubjectKind,
    /// The events it gives.
    pub events: &'static [Event],
}

/// The `github` event source: a pull request on GitHub, giving every event of the catalogue.
pub const GITHUB: EventSource = EventSource {
    name: "github",
    tracker: Host::Github,
    subject: SubjectKind::PullRequest,
    events: Event::ALL,
};

named_enum! {
    /// The checks state at a pull request's head, as the plane derives it from its reads.
    pub enum ChecksState {
        /// Neither passed nor failed yet, as while runs are in progress.
        Pending => "pending",
        /// The keeper's check guard passes at the head.
        Passed => "passed",
        /// A counted run or suite at the head completed with a failing conclusion.
        Failed => "failed",
    }
}

named_enum! {
    /// Whether a pull request merges into its base at the read head and base, as the plane
    /// derives it from its reads.
    pub enum MergeableState {
        /// GitHub reports it mergeable.
        Clean => "clean",
        /// GitHub reports it not mergeable, with `mergeable_state` `dirty`.
        Conflict => "conflict",
        /// Not worked out: `mergeable` null, or a transient not-mergeable state.
        Unknown => "unknown",
    }
}

named_enum! {
    /// The state of a review on a pull request.
    pub enum ReviewState {
        /// `APPROVED`.
        Approved => "approved",
        /// `CHANGES_REQUESTED`.
        ChangesRequested => "changes_requested",
        /// `COMMENTED`.
        Commented => "commented",
        /// `DISMISSED`.
        Dismissed => "dismissed",
        /// `PENDING`, not submitted yet.
        Pending => "pending",
    }
}

/// One review in a [`GithubSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotReview {
    /// The review's id on the tracker.
    pub id: u64,
    /// Its state.
    pub state: ReviewState,
    /// Its author's login.
    pub author: Login,
    /// Whether its author is one of the factory's Apps.
    pub author_is_factory_app: bool,
}

/// The state of one pull request and of the listener waiting on it, as the `github` source's
/// predicates judge it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubSnapshot {
    /// The derived checks state at the head.
    pub checks: ChecksState,
    /// The derived mergeable state at the head and base.
    pub mergeable: MergeableState,
    /// Whether the pull request is open, merged or closed without a merge.
    pub state: PullState,
    /// The pull request's reviews.
    pub reviews: Vec<SnapshotReview>,
    /// The listener's known reviews, the ids of the reviews when the wait began; `None` while
    /// unknown, when no review event holds.
    pub known_reviews: Option<BTreeSet<u64>>,
}

impl GithubSnapshot {
    /// Whether a review in `state` holds as a new review: its id is not in the listener's known
    /// reviews and its author is not one of the factory's Apps.
    fn new_review(&self, state: ReviewState) -> bool {
        let Some(known) = &self.known_reviews else {
            return false;
        };
        self.reviews.iter().any(|review| {
            review.state == state && !review.author_is_factory_app && !known.contains(&review.id)
        })
    }
}

/// Whether `event` holds on `snapshot`, by the `github` source's rule for it.
pub fn holds(event: Event, snapshot: &GithubSnapshot) -> bool {
    match event {
        Event::ChecksPassed => snapshot.checks == ChecksState::Passed,
        Event::ChecksFailed => snapshot.checks == ChecksState::Failed,
        Event::Conflict => snapshot.mergeable == MergeableState::Conflict,
        Event::Mergeable => snapshot.mergeable == MergeableState::Clean,
        Event::Approved => snapshot.new_review(ReviewState::Approved),
        Event::ChangesRequested => snapshot.new_review(ReviewState::ChangesRequested),
        Event::Commented => snapshot.new_review(ReviewState::Commented),
        Event::Merged => snapshot.state == PullState::Merged,
        Event::Closed => snapshot.state == PullState::Closed,
    }
}

/// The first of `events`, in the listener's order, that holds on `snapshot`; `None` when none
/// holds.
pub fn first_holding(events: &[Event], snapshot: &GithubSnapshot) -> Option<Event> {
    events.iter().copied().find(|&event| holds(event, snapshot))
}
