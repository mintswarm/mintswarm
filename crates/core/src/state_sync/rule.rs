//! The `msw-state` rule, design §4: from an issue's facts and the cause of the evaluation to the
//! next value and whether to report.
//!
//! The rule is pure. It names only the five values it treats specially, `NONE`, `QUEUED`,
//! `BLOCKED` and `DONE` from `mintswarm_config`, and `IMPLEMENTING`, the value of a decomposed
//! parent waiting on its children; every other configured value is active (B14), including any
//! value added later, and `IMPLEMENTING` is active too wherever the parent rows do not apply.

use mintswarm_config::{BLOCKED, DONE, IMPLEMENTING, NONE, QUEUED};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{CloseReason, Dependency, IssueState, SubIssue};

/// What the rule reads of one issue, design §4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts<'a> {
    /// Whether the issue is closed (B2).
    pub closed: bool,
    /// The issue's open blockers, unlisted ones counted as open (B17); see [`open_blockers`].
    pub open_blockers: u64,
    /// The issue's current `msw-state` value, a configured name.
    pub current: &'a str,
    /// The children of a decomposed parent, `None` for any other issue or when the evaluation
    /// did not read them; see [`children`].
    pub children: Option<Children>,
}

/// What the rule reads of a decomposed parent's children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Children {
    /// The children still open, unlisted ones counted as open, as unlisted blockers are (B17).
    pub open: u64,
    /// The listed children closed with their work done ([`SubIssue::completed`]).
    pub completed: u64,
}

/// Why the rule runs, design §4 (B15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The periodic sweep.
    Sweep,
    /// A tracker event; the blocker changes it carries are the ones of this issue, and may be
    /// none, as for a close or reopen of the issue itself.
    Triggered {
        /// The changes to this issue's blockers.
        blocker_changes: Vec<BlockerChange>,
    },
}

/// One change to a blocker of the issue, design §4 (B15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockerChange {
    /// The blocking issue's number, in `repository`.
    pub blocker: IssueNumber,
    /// The blocking issue's repository, `owner/name`, which may be another than the blocked
    /// issue's.
    pub repository: String,
    /// What happened to it.
    pub change: BlockerChangeKind,
}

/// What happened to a blocker, design §4 (B15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockerChangeKind {
    /// The blocker was closed.
    Closed,
    /// The blocker was reopened.
    Reopened,
    /// The blocker was added.
    Added,
    /// The blocker was removed.
    Removed,
}

/// The rule's outcome, design §4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The value to set, `None` to leave the current one.
    pub next: Option<&'static str>,
    /// Whether to report the blocker change on an active issue (B15).
    pub report: bool,
    /// The state to put the issue in, `None` to leave it: a decomposed parent closed as
    /// completed, or reopened.
    pub issue: Option<IssueState>,
}

/// The open blockers of an issue: the listed ones still open, plus every blocker of `total` the
/// listing did not return, which counts as open (B17).
pub fn open_blockers(listed: &[Dependency], total: u64) -> u64 {
    let listed_count = u64::try_from(listed.len()).unwrap_or(u64::MAX);
    let open = listed.iter().filter(|dependency| dependency.open).count();
    let open = u64::try_from(open).unwrap_or(u64::MAX);
    open.saturating_add(total.saturating_sub(listed_count))
}

/// The children of a decomposed parent: the listed ones still open plus every child of `total`
/// the listing did not return, which counts as open, as for [`open_blockers`] (B17); and the
/// listed ones completed.
pub fn children(listed: &[SubIssue], total: u64) -> Children {
    let listed_count = u64::try_from(listed.len()).unwrap_or(u64::MAX);
    let count = |keep: fn(&SubIssue) -> bool| {
        u64::try_from(listed.iter().filter(|child| keep(child)).count()).unwrap_or(u64::MAX)
    };
    Children {
        open: count(|child| child.open).saturating_add(total.saturating_sub(listed_count)),
        completed: count(SubIssue::completed),
    }
}

/// How the rule treats a value (B14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    None,
    Queued,
    Blocked,
    Done,
    Active,
}

fn class(name: &str) -> Class {
    if name == NONE {
        Class::None
    } else if name == QUEUED {
        Class::Queued
    } else if name == BLOCKED {
        Class::Blocked
    } else if name == DONE {
        Class::Done
    } else {
        Class::Active
    }
}

/// The next `msw-state` value, whether to report, and the state to put the issue in, by nine
/// rows, first match wins: the two decomposed-parent rows, then the seven rows of design §4
/// (B2, B14, B15, B17).
///
/// 1. Closed, with children facts, `implementing` or `done`, and an open child: reopen, and
///    `implementing` when it is `done`.
/// 2. Open, with children facts, `implementing`, no open child and a completed one: close as
///    completed, and `done`.
/// 3. Closed and not `done`: `done`.
/// 4. Closed: unchanged.
/// 5. `done`: `blocked` with open blockers, else `queued`.
/// 6. `queued` with open blockers: `blocked`.
/// 7. `blocked` with no open blockers: `queued`.
/// 8. Active, with a cause that carries a blocker change: unchanged, reported.
/// 9. Anything else: unchanged, not reported.
pub fn decide(facts: Facts<'_>, cause: &Cause) -> Decision {
    if let Some(children) = facts.children {
        if facts.closed
            && children.open > 0
            && (facts.current == IMPLEMENTING || facts.current == DONE)
        {
            return Decision {
                next: (facts.current == DONE).then_some(IMPLEMENTING),
                report: false,
                issue: Some(IssueState::Open),
            };
        }
        if !facts.closed
            && facts.current == IMPLEMENTING
            && children.open == 0
            && children.completed > 0
        {
            return Decision {
                next: Some(DONE),
                report: false,
                issue: Some(IssueState::Closed(CloseReason::Completed)),
            };
        }
    }
    let blocked = facts.open_blockers > 0;
    let changed = match cause {
        Cause::Sweep => false,
        Cause::Triggered { blocker_changes } => !blocker_changes.is_empty(),
    };
    let (next, report) = match (facts.closed, class(facts.current), blocked, changed) {
        (true, Class::Done, _, _) => (None, false),
        (true, _, _, _) => (Some(DONE), false),
        (false, Class::Done, true, _) => (Some(BLOCKED), false),
        (false, Class::Done, false, _) => (Some(QUEUED), false),
        (false, Class::Queued, true, _) => (Some(BLOCKED), false),
        (false, Class::Blocked, false, _) => (Some(QUEUED), false),
        (false, Class::Active, _, true) => (None, true),
        (false, Class::None | Class::Queued | Class::Blocked | Class::Active, _, _) => {
            (None, false)
        }
    };
    Decision {
        next,
        report,
        issue: None,
    }
}
