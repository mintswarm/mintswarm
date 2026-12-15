//! The `msw-state` rule against its rows, the two decomposed-parent rows and the seven of design
//! §4: an exhaustive table over the configured values and the children facts, the fixpoint, the
//! unlisted-blocker and unlisted-child counts and the purity of `rule.rs`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_config::{
    AWAITING_APPROVAL, BLOCKED, DONE, ESCALATED, IMPLEMENTING, NONE, PLANNING, QUEUED,
    load_repo_config,
};
use mintswarm_core::state_sync::rule::{
    BlockerChange, BlockerChangeKind, Cause, Children, Decision, Facts, children, decide,
    open_blockers,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{CloseReason, Dependency, IssueState, SubIssue};

/// A value a later config may add; the rule must treat it as active.
const LATER_VALUE: &str = "a value added later";

fn manifest_dir() -> PathBuf {
    // gate-inputs: none
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `tracker.state.options` name of the config snapshot.
fn configured_names() -> Vec<String> {
    let config = load_repo_config(REPO_CONFIG).expect("the config snapshot loads");
    let state = config
        .state()
        .expect("the config snapshot has tracker.state");
    state.options.iter().map(|o| o.name.clone()).collect()
}

/// The names the table runs over: every configured one, plus one added later.
fn names() -> Vec<String> {
    let mut names = configured_names();
    names.push(LATER_VALUE.to_owned());
    names
}

fn dependency(number: u64, open: bool) -> Dependency {
    Dependency {
        repository: "mintswarm/mintswarm".to_owned(),
        number: IssueNumber(number),
        open,
    }
}

fn change() -> Cause {
    Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(9),
            repository: "mintswarm/mintswarm".to_owned(),
            change: BlockerChangeKind::Closed,
        }],
    }
}

fn empty_trigger() -> Cause {
    Cause::Triggered {
        blocker_changes: Vec::new(),
    }
}

fn has_change(cause: &Cause) -> bool {
    matches!(cause, Cause::Triggered { blocker_changes } if !blocker_changes.is_empty())
}

/// The four values the rule treats specially; every other name is active.
fn is_active(name: &str) -> bool {
    ![NONE, QUEUED, BLOCKED, DONE].contains(&name)
}

/// One row of the rule: when it matches, and what it gives.
struct Row {
    number: u8,
    matches: fn(&Facts<'_>, &Cause) -> bool,
    next: fn(&Facts<'_>) -> Option<&'static str>,
    report: bool,
    issue: Option<IssueState>,
}

/// The children facts' open count, `None` without children facts.
fn open_children(f: &Facts<'_>) -> Option<u64> {
    f.children.map(|c| c.open)
}

/// The rows of the rule, in order: the two decomposed-parent rows, then design §4's seven.
fn rows() -> [Row; 9] {
    [
        Row {
            number: 1,
            matches: |f, _| f.closed && open_children(f).is_some_and(|open| open > 0),
            next: |f| (f.current != IMPLEMENTING).then_some(IMPLEMENTING),
            report: false,
            issue: Some(IssueState::Open),
        },
        Row {
            number: 2,
            matches: |f, _| {
                !f.closed
                    && f.current == IMPLEMENTING
                    && f.children.is_some_and(|c| c.open == 0 && c.completed > 0)
            },
            next: |_| Some(DONE),
            report: false,
            issue: Some(IssueState::Closed(CloseReason::Completed)),
        },
        Row {
            number: 3,
            matches: |f, _| f.closed && f.current != DONE,
            next: |_| Some(DONE),
            report: false,
            issue: None,
        },
        Row {
            number: 4,
            matches: |f, _| f.closed,
            next: |_| None,
            report: false,
            issue: None,
        },
        Row {
            number: 5,
            matches: |f, _| f.current == DONE,
            next: |f| Some(if f.open_blockers > 0 { BLOCKED } else { QUEUED }),
            report: false,
            issue: None,
        },
        Row {
            number: 6,
            matches: |f, _| f.current == QUEUED && f.open_blockers > 0,
            next: |_| Some(BLOCKED),
            report: false,
            issue: None,
        },
        Row {
            number: 7,
            matches: |f, _| f.current == BLOCKED && f.open_blockers == 0,
            next: |_| Some(QUEUED),
            report: false,
            issue: None,
        },
        Row {
            number: 8,
            matches: |f, c| is_active(f.current) && has_change(c),
            next: |_| None,
            report: true,
            issue: None,
        },
        Row {
            number: 9,
            matches: |_, _| true,
            next: |_| None,
            report: false,
            issue: None,
        },
    ]
}

/// The first matching row and the decision it gives.
fn oracle(facts: &Facts<'_>, cause: &Cause) -> (u8, Decision) {
    let rows = rows();
    let row = rows
        .iter()
        .find(|row| (row.matches)(facts, cause))
        .expect("row 9 matches everything");
    (
        row.number,
        Decision {
            next: (row.next)(facts),
            report: row.report,
            issue: row.issue,
        },
    )
}

fn facts(current: &str, closed: bool, open_blockers: u64) -> Facts<'_> {
    Facts {
        closed,
        open_blockers,
        current,
        children: None,
    }
}

/// [`facts`] with children facts of `open` and `completed` children.
fn parent(current: &str, closed: bool, open: u64, completed: u64) -> Facts<'_> {
    Facts {
        children: Some(Children { open, completed }),
        ..facts(current, closed, 0)
    }
}

/// The children facts the tables run over: none, and every mix of no or one open child and no
/// or one completed child.
fn children_facts() -> [Option<Children>; 5] {
    let some = |open, completed| Some(Children { open, completed });
    [None, some(0, 0), some(0, 1), some(1, 0), some(1, 1)]
}

/// A sub-issue of the project's repository.
fn sub(number: u64, open: bool, reason: Option<&str>) -> SubIssue {
    SubIssue {
        repository: "mintswarm/mintswarm".to_owned(),
        number: IssueNumber(number),
        open,
        state_reason: reason.map(str::to_owned),
    }
}

/// Whether the issue is closed once `decision`'s state is applied.
fn closed_after(closed: bool, decision: &Decision) -> bool {
    match decision.issue {
        None => closed,
        Some(IssueState::Open) => false,
        Some(IssueState::Closed(_)) => true,
    }
}

#[test]
fn table_matches_design_rows() {
    let names = names();
    let blocker_counts = [
        open_blockers(&[dependency(2, false)], 1),
        open_blockers(&[dependency(2, true)], 1),
        open_blockers(&[], 1),
    ];
    assert_eq!(blocker_counts, [0, 1, 1]);
    let causes = [Cause::Sweep, change()];
    let mut hit = BTreeSet::new();
    let mut cases = 0;
    for name in &names {
        for closed in [false, true] {
            for &blockers in &blocker_counts {
                for children in children_facts() {
                    for cause in &causes {
                        let f = Facts {
                            children,
                            ..facts(name, closed, blockers)
                        };
                        let (row, expected) = oracle(&f, cause);
                        assert_eq!(decide(f, cause), expected, "row {row}: {f:?}, {cause:?}");
                        hit.insert(row);
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, names.len() * 2 * 3 * 5 * 2);
    assert_eq!(hit, (1..=9).collect::<BTreeSet<u8>>(), "every row is hit");
    pin_named_cases();
}

/// Pins named cases of design §4: B2, B14 and B15, a reopened `done` parent, a trigger
/// without blocker changes and a `blocked` parent with no open blocker.
fn pin_named_cases() {
    // A closed `none` issue becomes `done` (B2).
    assert_eq!(
        decide(facts(NONE, true, 0), &Cause::Sweep),
        Decision {
            next: Some(DONE),
            report: false,
            issue: None,
        }
    );
    // A reopened `done` parent with no blockers becomes `queued`.
    assert_eq!(
        decide(facts(DONE, false, 0), &Cause::Sweep),
        Decision {
            next: Some(QUEUED),
            report: false,
            issue: None,
        }
    );
    // Active values with a blocker change are reported and left alone (B14, B15).
    let configured = configured_names();
    assert!(configured.iter().any(|n| n == ESCALATED));
    for name in [ESCALATED, AWAITING_APPROVAL, LATER_VALUE] {
        assert_eq!(
            decide(facts(name, false, 1), &change()),
            Decision {
                next: None,
                report: true,
                issue: None,
            },
            "{name}"
        );
    }
    // A trigger without blocker changes reports nothing.
    assert_eq!(
        decide(facts(ESCALATED, false, 1), &empty_trigger()),
        Decision {
            next: None,
            report: false,
            issue: None,
        }
    );
    // A `blocked` issue with no open blocker is released, whatever sub-issues it has.
    assert_eq!(
        decide(facts(BLOCKED, false, 0), &Cause::Sweep),
        Decision {
            next: Some(QUEUED),
            report: false,
            issue: None,
        }
    );
    pin_parent_cases();
}

/// Pins the decomposed-parent cases.
fn pin_parent_cases() {
    let unchanged = Decision {
        next: None,
        report: false,
        issue: None,
    };
    let close = Decision {
        next: Some(DONE),
        report: false,
        issue: Some(IssueState::Closed(CloseReason::Completed)),
    };
    // The last child done closes the parent and makes it `done`.
    assert_eq!(
        decide(parent(IMPLEMENTING, false, 0, 2), &Cause::Sweep),
        close
    );
    // A parent whose children were all dropped stays open, for a person to decide.
    let dropped = children(
        &[
            sub(2, false, Some("not_planned")),
            sub(3, false, Some("duplicate")),
        ],
        2,
    );
    assert_eq!(
        dropped,
        Children {
            open: 0,
            completed: 0
        }
    );
    assert_eq!(
        decide(
            Facts {
                children: Some(dropped),
                ..facts(IMPLEMENTING, false, 0)
            },
            &Cause::Sweep
        ),
        unchanged
    );
    // An unlisted child counts as open, so the parent stays open.
    let unlisted = children(&[sub(2, false, Some("completed"))], 2);
    assert_eq!(
        unlisted,
        Children {
            open: 1,
            completed: 1
        }
    );
    assert_eq!(
        decide(
            Facts {
                children: Some(unlisted),
                ..facts(IMPLEMENTING, false, 0)
            },
            &Cause::Sweep
        ),
        unchanged
    );
    // An open parent in `done` is not closed again: it is reopened work, as row 5 has it.
    assert_eq!(
        decide(parent(DONE, false, 0, 1), &Cause::Sweep),
        Decision {
            next: Some(QUEUED),
            report: false,
            issue: None,
        }
    );
    // A reopened parent in `implementing` with an open child is unchanged.
    assert_eq!(
        decide(parent(IMPLEMENTING, false, 1, 1), &Cause::Sweep),
        unchanged
    );
    // An open parent still being planned is never closed.
    assert_eq!(
        decide(parent(PLANNING, false, 0, 1), &Cause::Sweep),
        unchanged
    );
    // A closed parent in `implementing` with no open child gets `done`: an interrupted close
    // finishes.
    assert_eq!(
        decide(parent(IMPLEMENTING, true, 0, 1), &Cause::Sweep),
        Decision {
            next: Some(DONE),
            report: false,
            issue: None,
        }
    );
    // A closed parent in `done` with an open child is reopened as `implementing`.
    assert_eq!(
        decide(parent(DONE, true, 1, 0), &Cause::Sweep),
        Decision {
            next: Some(IMPLEMENTING),
            report: false,
            issue: Some(IssueState::Open),
        }
    );
    // A closed parent in `implementing` with an open child is reopened, its value kept.
    assert_eq!(
        decide(parent(IMPLEMENTING, true, 1, 0), &Cause::Sweep),
        Decision {
            next: None,
            report: false,
            issue: Some(IssueState::Open),
        }
    );
    // A parent closed in any other value with an open child is reopened as `implementing` in
    // one step, never made `done` first.
    for name in [BLOCKED, NONE, QUEUED, PLANNING, ESCALATED] {
        assert_eq!(
            decide(parent(name, true, 1, 0), &Cause::Sweep),
            Decision {
                next: Some(IMPLEMENTING),
                report: false,
                issue: Some(IssueState::Open),
            },
            "{name}"
        );
    }
}

#[test]
fn children_counts_unlisted_as_open_and_only_completed_closes_as_completed() {
    assert_eq!(
        children(&[], 0),
        Children {
            open: 0,
            completed: 0
        }
    );
    assert_eq!(
        children(&[], 2),
        Children {
            open: 2,
            completed: 0
        }
    );
    assert_eq!(
        children(
            &[
                sub(2, true, None),
                sub(3, false, Some("completed")),
                sub(4, false, None),
                sub(5, false, Some("NOT_PLANNED")),
                sub(6, true, Some("reopened")),
            ],
            6
        ),
        Children {
            open: 3,
            completed: 2
        }
    );
    // A total below the listed count saturates: only the listed open ones count.
    assert_eq!(
        children(&[sub(2, true, None), sub(3, true, None)], 1),
        Children {
            open: 2,
            completed: 0
        }
    );
}

#[test]
fn open_blockers_counts_unlisted_as_open() {
    assert_eq!(open_blockers(&[], 0), 0);
    assert_eq!(
        open_blockers(&[dependency(2, false), dependency(3, false)], 2),
        0
    );
    assert_eq!(
        open_blockers(&[dependency(2, true), dependency(3, false)], 2),
        1
    );
    assert_eq!(open_blockers(&[dependency(2, false)], 3), 2);
    assert_eq!(open_blockers(&[dependency(2, true)], 3), 3);
    // A total below the listed count saturates: only the listed open ones count.
    assert_eq!(
        open_blockers(&[dependency(2, true), dependency(3, true)], 1),
        2
    );
}

/// The children facts an evaluation of a parent with `children` reads in `current`, as the
/// evaluation's guard has it: open in `implementing`, or closed in any value (a closed issue is
/// evaluated only on its own close or under the children mark); `None` otherwise.
fn read_children(children: Option<Children>, closed: bool, current: &str) -> Option<Children> {
    children.filter(|_| closed || current == IMPLEMENTING)
}

/// The rule reaches a fixed point in one step: from the facts one evaluation reads, applying a
/// decision's value and state and deciding again, on the facts an evaluation of the new value
/// and state reads, changes nothing. `children` is the parent's real counts, `None` for an
/// issue that is not a decomposed parent.
#[test]
fn decide_is_a_fixpoint() {
    let names = names();
    let blocker_counts = [0, 1, 2, 3, open_blockers(&[], 1)];
    let causes = [Cause::Sweep, empty_trigger(), change()];
    for name in &names {
        for closed in [false, true] {
            for &blockers in &blocker_counts {
                for children in children_facts() {
                    for cause in &causes {
                        let first = decide(
                            Facts {
                                children: read_children(children, closed, name),
                                ..facts(name, closed, blockers)
                            },
                            cause,
                        );
                        if first.next.is_none() && first.issue.is_none() {
                            continue;
                        }
                        let next = first.next.unwrap_or(name);
                        let closed_now = closed_after(closed, &first);
                        let again = decide(
                            Facts {
                                children: read_children(children, closed_now, next),
                                ..facts(next, closed_now, blockers)
                            },
                            cause,
                        );
                        assert_eq!(
                            (again.next, again.issue),
                            (None, None),
                            "{name} -> {next}: closed {closed}, blockers {blockers}, \
                             {children:?}, {cause:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn rule_source_is_pure() {
    let path = manifest_dir().join("src/state_sync/rule.rs");
    let source = std::fs::read_to_string(&path).expect("rule.rs reads");
    let code: String = source
        .lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!code.contains('"'), "rule.rs has a string literal");
    for forbidden in [
        "std::fs",
        "std::io",
        "std::net",
        "std::process",
        "std::env",
        "tokio",
        "tracing",
        "File",
        "include_str",
    ] {
        assert!(!code.contains(forbidden), "rule.rs names {forbidden}");
    }
    for constant in ["NONE", "QUEUED", "BLOCKED", "DONE", "IMPLEMENTING"] {
        assert!(code.contains(constant), "rule.rs does not name {constant}");
    }
    for constant in [
        "PLANNING",
        "AWAITING_APPROVAL",
        "PLAN_APPROVED",
        "IN_REVIEW",
        "AWAITING_MERGE",
        "ESCALATED",
        "REQUIRED_OPTIONS",
    ] {
        assert!(!code.contains(constant), "rule.rs names {constant}");
    }
}
