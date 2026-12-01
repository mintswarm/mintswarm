//! The board's events: what changed in an item between two views, kept in a [`Ring`] of the
//! last [`RING_SIZE`].
//!
//! [`derive`] compares an item's previous view with its new one and gives, in this order:
//! `state_changed`, `closed`, `pr_opened`, one `review_round` per new review, `merged`,
//! `checks_passed` when its pull request's checks all pass, `checks_failed` when some turn
//! failed, and `blocked` or `unblocked` when its open blockers turn from none to some or back. Each event is
//! `{id, at, kind, item}` with only its kind's extra keys, and its id, from [`Ids`], is
//! `<start-secs>-<counter>`.

use std::collections::VecDeque;

use serde::Serialize;

use crate::view::ItemView;

/// The most events the ring keeps.
pub const RING_SIZE: usize = 50;

/// One event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Event {
    /// `<start-secs>-<counter>`, the same in every response.
    pub id: String,
    /// When the board saw the change.
    pub at: String,
    /// The item's number.
    pub item: u64,
    /// The kind, with its extra keys.
    #[serde(flatten)]
    pub detail: Detail,
}

/// An event's kind, written as `kind`, and its extra keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Detail {
    /// The `msw-state` value changed.
    StateChanged {
        /// The value before.
        from: Option<String>,
        /// The value after.
        to: Option<String>,
    },
    /// The item got a pull request.
    PrOpened,
    /// A review was submitted on the item's pull request.
    ReviewRound {
        /// The review's place among the submitted reviews, from 1.
        round: u64,
        /// The review's state in lower case, such as `approved`.
        outcome: String,
    },
    /// The item's pull request was merged.
    Merged,
    /// The item's open blockers turned from none to some.
    Blocked,
    /// The item's open blockers turned from some to none.
    Unblocked,
    /// The issue was closed.
    Closed,
    /// Every check on the pull request's head completed and none failed.
    ChecksPassed {
        /// How many checks ran.
        total: u64,
    },
    /// Checks on the pull request's head turned from none failed to some.
    ChecksFailed {
        /// How many failed.
        failed: u64,
        /// How many there are.
        total: u64,
    },
}

/// Event ids: the board's start time in seconds and a counter from 1.
#[derive(Clone, Debug)]
pub struct Ids {
    start: u64,
    counter: u64,
}

impl Ids {
    /// Ids for a board started at `start` seconds after the epoch.
    pub fn new(start: u64) -> Self {
        Self { start, counter: 0 }
    }

    /// The next id.
    pub fn next_id(&mut self) -> String {
        self.counter += 1;
        format!("{}-{}", self.start, self.counter)
    }
}

/// The last [`RING_SIZE`] events, oldest first.
#[derive(Clone, Debug, Default)]
pub struct Ring(VecDeque<Event>);

impl Ring {
    /// Appends `event`, dropping the oldest beyond [`RING_SIZE`].
    pub fn push(&mut self, event: Event) {
        self.0.push_back(event);
        while self.0.len() > RING_SIZE {
            self.0.pop_front();
        }
    }

    /// The events, oldest first.
    pub fn to_vec(&self) -> Vec<Event> {
        self.0.iter().cloned().collect()
    }

    /// How many events the ring holds.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the ring holds no event.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The events from `old` to `new`, one item's views; `old_open` and `new_open` say whether the
/// issue was open, and `outcomes` are the states, in lower case, of every submitted review on
/// `new`'s pull request, in order.
pub fn derive(
    old: &ItemView,
    new: &ItemView,
    old_open: bool,
    new_open: bool,
    outcomes: &[String],
    at: &str,
    ids: &mut Ids,
) -> Vec<Event> {
    let mut details = Vec::new();
    if old.state != new.state {
        details.push(Detail::StateChanged {
            from: old.state.clone(),
            to: new.state.clone(),
        });
    }
    if old_open && !new_open {
        details.push(Detail::Closed);
    }
    if let Some(pr) = &new.pr {
        let before = old.pr.as_ref().filter(|old| old.number == pr.number);
        if before.is_none() {
            details.push(Detail::PrOpened);
        }
        let seen = before.map_or(0, |old| old.review_rounds);
        for round in seen + 1..=pr.review_rounds {
            let outcome = usize::try_from(round - 1)
                .ok()
                .and_then(|at| outcomes.get(at))
                .cloned()
                .unwrap_or_default();
            details.push(Detail::ReviewRound { round, outcome });
        }
        if pr.merged_at.is_some() && before.is_none_or(|old| old.merged_at.is_none()) {
            details.push(Detail::Merged);
        }
        if let Some(checks) = pr.checks {
            let was = before.and_then(|old| old.checks);
            if checks.passed() && !was.is_some_and(|was| was.passed()) {
                details.push(Detail::ChecksPassed {
                    total: checks.total,
                });
            }
            if checks.failed > 0 && was.is_none_or(|was| was.failed == 0) {
                details.push(Detail::ChecksFailed {
                    failed: checks.failed,
                    total: checks.total,
                });
            }
        }
    }
    match (old.blocked_by.is_empty(), new.blocked_by.is_empty()) {
        (true, false) => details.push(Detail::Blocked),
        (false, true) => details.push(Detail::Unblocked),
        _ => {}
    }
    details
        .into_iter()
        .map(|detail| Event {
            id: ids.next_id(),
            at: at.to_owned(),
            item: new.number,
            detail,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::view::{PrState, PrView};

    const AT: &str = "2027-01-15T08:00:00Z";

    fn item() -> ItemView {
        ItemView {
            number: 7,
            short_title: None,
            state: Some("queued".into()),
            components: Vec::new(),
            waiting_on_human: false,
            parent: None,
            blocked_by: Vec::new(),
            pr: None,
            children: None,
            legs: Some(0),
            updated_at: AT.into(),
        }
    }

    fn pr(review_rounds: u64, merged: bool) -> Option<PrView> {
        Some(PrView {
            number: 9,
            state: if merged {
                PrState::Merged
            } else {
                PrState::Open
            },
            review_rounds,
            merged_at: merged.then(|| AT.to_owned()),
            checks: None,
            conflicting: false,
        })
    }

    fn json_of(events: &[Event]) -> Vec<Value> {
        events
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect()
    }

    fn run(old: &ItemView, new: &ItemView, open: (bool, bool), outcomes: &[&str]) -> Vec<Value> {
        let outcomes = outcomes.iter().map(|o| (*o).to_owned()).collect::<Vec<_>>();
        json_of(&derive(
            old,
            new,
            open.0,
            open.1,
            &outcomes,
            AT,
            &mut Ids::new(100),
        ))
    }

    #[test]
    fn no_change_gives_no_event() {
        assert!(run(&item(), &item(), (true, true), &[]).is_empty());
    }

    #[test]
    fn each_kind_has_exactly_its_keys() {
        let old = item();
        let mut new = item();
        new.state = Some("awaiting merge".into());
        new.pr = pr(1, true);
        new.blocked_by = vec![3];
        assert_eq!(
            run(&old, &new, (true, false), &["approved"]),
            [
                json!({"id": "100-1", "at": AT, "item": 7, "kind": "state_changed",
                       "from": "queued", "to": "awaiting merge"}),
                json!({"id": "100-2", "at": AT, "item": 7, "kind": "closed"}),
                json!({"id": "100-3", "at": AT, "item": 7, "kind": "pr_opened"}),
                json!({"id": "100-4", "at": AT, "item": 7, "kind": "review_round",
                       "round": 1, "outcome": "approved"}),
                json!({"id": "100-5", "at": AT, "item": 7, "kind": "merged"}),
                json!({"id": "100-6", "at": AT, "item": 7, "kind": "blocked"}),
            ]
        );
        let mut unblocked = item();
        unblocked.blocked_by = vec![3];
        assert_eq!(
            run(&unblocked, &item(), (true, true), &[]),
            [json!({"id": "100-1", "at": AT, "item": 7, "kind": "unblocked"})]
        );
    }

    #[test]
    fn a_cleared_state_changes_to_null() {
        let mut new = item();
        new.state = None;
        assert_eq!(
            run(&item(), &new, (true, true), &[]),
            [
                json!({"id": "100-1", "at": AT, "item": 7, "kind": "state_changed",
                    "from": "queued", "to": null})
            ]
        );
    }

    #[test]
    fn one_review_round_per_new_review() {
        let mut old = item();
        old.pr = pr(1, false);
        let mut new = item();
        new.pr = pr(3, false);
        let events = run(
            &old,
            &new,
            (true, true),
            &["commented", "changes_requested", "approved"],
        );
        assert_eq!(
            events,
            [
                json!({"id": "100-1", "at": AT, "item": 7, "kind": "review_round",
                       "round": 2, "outcome": "changes_requested"}),
                json!({"id": "100-2", "at": AT, "item": 7, "kind": "review_round",
                       "round": 3, "outcome": "approved"}),
            ]
        );
    }

    #[test]
    fn merged_fires_once() {
        let mut old = item();
        old.pr = pr(0, true);
        let mut new = item();
        new.pr = pr(0, true);
        assert!(run(&old, &new, (true, true), &[]).is_empty());
    }

    #[test]
    fn blockers_changing_members_fire_nothing() {
        let mut old = item();
        old.blocked_by = vec![2];
        let mut new = item();
        new.blocked_by = vec![3];
        assert!(run(&old, &new, (true, true), &[]).is_empty());
    }

    #[test]
    fn the_ring_keeps_the_last_fifty_oldest_first() {
        let mut ring = Ring::default();
        let mut ids = Ids::new(5);
        for n in 0..60 {
            ring.push(Event {
                id: ids.next_id(),
                at: AT.into(),
                item: n,
                detail: Detail::Closed,
            });
        }
        let events = ring.to_vec();
        assert_eq!(ring.len(), RING_SIZE);
        assert_eq!(events.first().unwrap().id, "5-11");
        assert_eq!(events.last().unwrap().id, "5-60");
        assert_eq!(events.first().unwrap().item, 10);
    }

    #[test]
    fn an_id_never_changes_once_given() {
        let mut ring = Ring::default();
        let mut ids = Ids::new(5);
        ring.push(Event {
            id: ids.next_id(),
            at: AT.into(),
            item: 1,
            detail: Detail::Merged,
        });
        let first = ring.to_vec();
        ring.push(Event {
            id: ids.next_id(),
            at: AT.into(),
            item: 2,
            detail: Detail::Merged,
        });
        assert_eq!(ring.to_vec()[0], first[0]);
        assert_eq!(ring.to_vec()[1].id, "5-2");
    }
}
