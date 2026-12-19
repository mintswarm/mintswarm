//! The job loop's and the job queue's rules over the job vocabulary, beside the generated
//! `job/v1` package: the pipeline table, its planner and the counters and facts its guards read,
//! the queue model in [`queue`], the assigner pass's rules in [`assignment`], the claim order
//! both dispatch steps follow in [`claim_order`], the offer rule of the session executor's
//! directives in [`offer`], the kind
//! projection in [`projection`], the records of interaction jobs in [`interaction`] and the rules
//! of the kind vocabulary in [`kind`].
//!
//! The generated `Executor`, `JobStatus`, `BlockReason`, `WorkItemKind`, `JobKind`,
//! `InteractionKind`, `EscalationCause`, `JobState`, `Event` and `AssignReason` are the job
//! loop's and the job DAG's stored vocabulary, and `runner/v1`'s `AttemptOutcomeKind` is the
//! attempt log's: each writes its `as_str_name()` through `Display`, and [`specified`] walks the
//! values of any of them. `Event` is always named qualified, as `v1::Event`.
//! `AttemptOutcomeKind` also carries the stage table's retry rules: `event`, `counts_as_attempt`
//! and `retries`.

use crate::runner::v1::AttemptOutcomeKind;

/// Version 1 of the job vocabulary, generated from `job.proto`.
pub use crate::mintswarm::job::v1;

pub mod assignment;
pub mod claim_order;
pub mod counters;
pub mod interaction;
pub mod kind;
pub mod offer;
pub mod planner;
pub mod projection;
pub mod queue;
pub mod table;

/// Implements `Display` as `as_str_name()` for generated enums, so log and error text names a
/// value as it is stored.
macro_rules! display_as_str_name {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ::std::fmt::Display for $ty {
                fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    f.write_str(self.as_str_name())
                }
            }
        )+
    };
}

display_as_str_name!(
    v1::Executor,
    v1::JobStatus,
    v1::BlockReason,
    v1::WorkItemKind,
    v1::JobKind,
    v1::InteractionKind,
    v1::EscalationCause,
    v1::JobState,
    v1::Event,
    v1::AssignReason,
    AttemptOutcomeKind,
);

/// The stage table's rules over how one stage attempt ended (§6, "Failure, retry, cap and
/// escalation").
///
/// `Unspecified` is read as `Failed` in each of them: it is the kind a runner reports that the
/// plane does not know, and the receive checks' `effective_kind` reads it so (§10).
impl AttemptOutcomeKind {
    /// The event this outcome raises in the stage's state. `succeeded` raises none: the envelope
    /// raises `EVENT_STAGE_COMPLETE` or `EVENT_STAGE_NEEDS_INPUT`.
    pub const fn event(self) -> Option<v1::Event> {
        match self {
            Self::Unspecified => Some(v1::Event::AttemptFailed),
            Self::Succeeded => None,
            Self::Failed | Self::TimedOut | Self::Stalled | Self::InvalidOutput | Self::Lost => {
                Some(v1::Event::AttemptFailed)
            }
            Self::Throttled => Some(v1::Event::AttemptThrottled),
            Self::ModelUnavailable => Some(v1::Event::ModelUnavailable),
            Self::Cancelled => Some(v1::Event::AttemptCancelled),
        }
    }

    /// Whether the outcome raises the stage's `EVENT_ATTEMPT_FAILED` and counts against
    /// [`ATTEMPT_CAP`](mintswarm_domain::queue::ATTEMPT_CAP) in the stage table: only the failures
    /// that retry.
    ///
    /// It is the stage table's rule. The job queue's `fail` counts every failure it is given
    /// against `max_attempts`, `throttled` included.
    pub const fn counts_as_attempt(self) -> bool {
        match self {
            Self::Unspecified => true,
            Self::Failed | Self::TimedOut | Self::Stalled | Self::InvalidOutput | Self::Lost => {
                true
            }
            Self::Succeeded | Self::Cancelled | Self::Throttled | Self::ModelUnavailable => false,
        }
    }

    /// Whether the outcome is retryable in principle: every outcome but `succeeded` and
    /// `model_unavailable`. Whether the stage actually runs again is the table's call, through
    /// the guards `attempts_left` (counted failures) and `job_not_cancelled` (`cancelled`).
    pub const fn retries(self) -> bool {
        match self {
            Self::Unspecified => true,
            Self::Succeeded | Self::ModelUnavailable => false,
            Self::Failed
            | Self::TimedOut
            | Self::Stalled
            | Self::Cancelled
            | Self::Throttled
            | Self::InvalidOutput
            | Self::Lost => true,
        }
    }
}

/// Every value of a generated enum other than its `*_UNSPECIFIED`, in number order: `E::try_from`
/// over the numbers from 1 up to the first one that does not convert.
///
/// The generated enums are numbered without gaps, so this walks every specified value without a
/// table of their names.
pub fn specified<E: TryFrom<i32>>() -> impl Iterator<Item = E> {
    (1..).map_while(|number| E::try_from(number).ok())
}
