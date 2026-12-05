//! The lifecycle states of the state projection: the ten fixed values from `none` to `done` that
//! an issue's `msw-state` takes.
//!
//! The ten values are [`LifecycleState`], fixed in code, and its names are the only Rust copy of
//! each: the constants [`NONE`] to [`DONE`] and [`VALUES`] derive from it, and `crates/config`
//! re-exports them and requires every one of them in `tracker.state.options`. The projection
//! itself, `project`, and the kind table, `kind_projection`, live in
//! `mintswarm_proto::job::projection`. `docs/architecture/job-queue.md`, "Issue state", describes
//! the rules as a whole.

use crate::names::named_enum;

named_enum! {
    /// A lifecycle state: one of the ten places in the factory's lifecycle a work item can be
    /// in, in lifecycle order. The states are fixed in code; settings only map each to an option
    /// name and a status.
    pub enum LifecycleState {
        /// An issue with no work at hand: not a mintswarm item, de-admitted, or with no own jobs.
        None => "none",
        /// An issue whose work has not started: its entry job `pin` is pinning it, or its
        /// `prepare` waits for its first runner.
        Queued => "queued",
        /// An issue whose job at hand waits only on other issues.
        Blocked => "blocked",
        /// An issue in agent work before an approval.
        Planning => "planning",
        /// An issue whose design, decomposition or plan waits for a person's approval.
        AwaitingApproval => "awaiting approval",
        /// An issue being implemented, or a decomposed parent waiting on its children.
        Implementing => "implementing",
        /// An issue in review and address rounds, or in its landing floor, judge and decision.
        InReview => "in review",
        /// An issue whose pull request waits to be merged, or is being merged and released.
        AwaitingMerge => "awaiting merge",
        /// An issue that needs a person.
        Escalated => "escalated",
        /// An issue that is closed.
        Done => "done",
    }
}

impl LifecycleState {
    /// The state of exactly that name, `None` for any other name.
    pub fn from_name(name: &str) -> Option<LifecycleState> {
        Self::ALL
            .iter()
            .copied()
            .find(|state| state.as_str() == name)
    }
}

/// The value of an issue with no work at hand: not a mintswarm item, de-admitted, or with no
/// own jobs.
pub const NONE: &str = LifecycleState::None.as_str();
/// The value of an issue whose work has not started: its entry job `pin` is pinning it, or its
/// `prepare` waits for its first runner.
pub const QUEUED: &str = LifecycleState::Queued.as_str();
/// The value of an issue whose job at hand waits only on other issues.
pub const BLOCKED: &str = LifecycleState::Blocked.as_str();
/// The value of an issue in agent work before an approval.
pub const PLANNING: &str = LifecycleState::Planning.as_str();
/// The value of an issue whose design, decomposition or plan waits for a person's approval.
pub const AWAITING_APPROVAL: &str = LifecycleState::AwaitingApproval.as_str();
/// The value of an issue being implemented, or of a decomposed parent waiting on its children.
pub const IMPLEMENTING: &str = LifecycleState::Implementing.as_str();
/// The value of an issue in review and address rounds, or in its landing floor, judge and
/// decision.
pub const IN_REVIEW: &str = LifecycleState::InReview.as_str();
/// The value of an issue whose pull request waits to be merged, or is being merged and released.
pub const AWAITING_MERGE: &str = LifecycleState::AwaitingMerge.as_str();
/// The value of an issue that needs a person.
pub const ESCALATED: &str = LifecycleState::Escalated.as_str();
/// The value of an issue that is closed.
pub const DONE: &str = LifecycleState::Done.as_str();

/// The ten values, in lifecycle order: the names of [`LifecycleState::ALL`].
pub const VALUES: [&str; 10] = {
    assert!(LifecycleState::ALL.len() == 10);
    let mut values = [""; 10];
    let mut index = 0;
    while index < values.len() {
        values[index] = LifecycleState::ALL[index].as_str();
        index += 1;
    }
    values
};
