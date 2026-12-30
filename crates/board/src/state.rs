//! The projection: the board's whole state, applied from each refresh's [`Snapshot`].
//!
//! It holds the one [`ItemGraph`] of [`ItemRef`]s, which every refresh keeps with
//! [`ItemGraph::observe`] and [`ItemGraph::set_state`], and from which alone an item's `parent`
//! and `blocked_by` are rendered, both kept to the board's repository. Beside it are each item's
//! last read values and view, its legs, the review states of each listed pull request, the
//! event ring and `generated_at`.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::item_dag::pull::item_of_branch;
use mintswarm_domain::item_graph::{ItemGraph, ItemRef, ItemState};
use mintswarm_domain::projection::{
    AWAITING_APPROVAL, AWAITING_MERGE, BLOCKED, ESCALATED, NONE, QUEUED,
};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_github::{PullState, PullSummary};

use crate::events::{Ids, Ring, derive};
use crate::reconcile::{Listings, ReadPlan, Scope, Snapshot};
use crate::view::{
    BoardView, Checks, Children, ItemComponents, ItemView, PrView, VERSION, pr_state, short_title,
};

/// The states whose entry hands an item to a person, each one leg.
pub const HANDOFF_STATES: [&str; 3] = [AWAITING_APPROVAL, ESCALATED, AWAITING_MERGE];

/// The states in which an item seen for the first time starts its legs at 0, as does one with
/// no state; any other first state leaves its legs `null`.
pub const START_STATES: [&str; 3] = [NONE, QUEUED, BLOCKED];

/// What the board keeps of one item between refreshes.
#[derive(Clone, Debug)]
struct Tracked {
    open: bool,
    state: Option<String>,
    short_title: Option<String>,
    legs: Option<u32>,
    view: ItemView,
}

/// The board's state.
#[derive(Debug)]
pub struct Projection {
    repository: String,
    poll_secs: u64,
    graph: ItemGraph<ItemRef>,
    items: BTreeMap<u64, Tracked>,
    /// The submitted reviews' states of each listed pull request whose reviews were read.
    reviews: BTreeMap<u64, Vec<String>>,
    /// Each pull request's `updated_at` when its reviews were last read.
    pulls_read: BTreeMap<u64, String>,
    /// How many pull requests have been merged, all time, as last counted.
    merged_prs: Option<u64>,
    /// How many pull requests are open, from the last listing.
    open_prs: Option<u64>,
    /// Each open pull request's head commit and its checks, as last read.
    checks: BTreeMap<u64, (String, Checks)>,
    /// Each open pull request's `mergeable`, as last read.
    mergeable: BTreeMap<u64, Option<bool>>,
    ring: Ring,
    ids: Ids,
    generated_at: Option<String>,
    /// How items' components are named, from the repository config last loaded.
    components: ItemComponents,
}

impl Projection {
    /// An empty projection of `repository` (`owner/name`), polled every `poll_secs`, for a
    /// board started at `start` seconds after the epoch.
    pub fn new(repository: &str, poll_secs: u64, start: u64) -> Self {
        Self {
            repository: repository.to_ascii_lowercase(),
            poll_secs,
            graph: ItemGraph::new(),
            items: BTreeMap::new(),
            reviews: BTreeMap::new(),
            pulls_read: BTreeMap::new(),
            merged_prs: None,
            open_prs: None,
            checks: BTreeMap::new(),
            mergeable: BTreeMap::new(),
            ring: Ring::default(),
            ids: Ids::new(start),
            generated_at: None,
            components: ItemComponents::default(),
        }
    }

    /// A fresh, empty projection of the same repository, for a full re-read built on the side
    /// while this one keeps serving.
    pub fn shadow(&self, now: u64) -> Self {
        let mut shadow = Self::new(&self.repository, self.poll_secs, now);
        shadow.components = self.components.clone();
        shadow
    }

    /// Names the components of the items rendered from now on by `components`.
    pub fn set_components(&mut self, components: ItemComponents) {
        self.components = components;
    }

    /// Takes `shadow`'s items, graph and reviews, the result of a full re-read, in one step at
    /// `now`. Each item keeps the legs counted so far, plus one when the re-read finds it handed
    /// to a person since, and what changed against the served view is appended as events, with
    /// this projection's ids.
    pub fn adopt(&mut self, shadow: Projection, now: u64) {
        let at = format_utc_seconds(now);
        let mut items = shadow.items;
        let mut events = Vec::new();
        for (number, item) in &mut items {
            if let Some(old) = self.items.get(number) {
                let legs = if old.state != item.state && is_handoff(item.state.as_deref()) {
                    old.legs.map(|legs| legs + 1)
                } else {
                    old.legs
                };
                item.legs = legs;
                item.view.legs = legs;
                let outcomes = item
                    .view
                    .pr
                    .as_ref()
                    .and_then(|pr| shadow.reviews.get(&pr.number))
                    .cloned()
                    .unwrap_or_default();
                events.extend(derive(
                    &old.view,
                    &item.view,
                    old.open,
                    item.open,
                    &outcomes,
                    &at,
                    &mut self.ids,
                ));
            }
        }
        for event in events {
            self.ring.push(event);
        }
        self.graph = shadow.graph;
        self.items = items;
        self.reviews = shadow.reviews;
        self.pulls_read = shadow.pulls_read;
        self.merged_prs = shadow.merged_prs.or(self.merged_prs);
        self.open_prs = shadow.open_prs.or(self.open_prs);
        let mut checks = shadow.checks;
        for (number, read) in std::mem::take(&mut self.checks) {
            checks.entry(number).or_insert(read);
        }
        self.checks = checks;
        let mut mergeable = shadow.mergeable;
        for (number, read) in std::mem::take(&mut self.mergeable) {
            mergeable.entry(number).or_insert(read);
        }
        self.mergeable = mergeable;
        self.stamp(now);
    }

    /// Sets `generated_at` to `now`, never backwards: a refresh served between a long read's
    /// batches may be later than that read's next batch.
    fn stamp(&mut self, now: u64) {
        let at = format_utc_seconds(now);
        if self
            .generated_at
            .as_deref()
            .is_none_or(|held| held < at.as_str())
        {
            self.generated_at = Some(at);
        }
    }

    /// Whether a refresh has been applied.
    pub fn is_ready(&self) -> bool {
        self.generated_at.is_some()
    }

    /// The per-item reads a refresh of `scope` makes after `listings`: the listed issues the
    /// scope covers or the board has not seen; the reviews of the items' pull requests the scope
    /// covers or whose reviews were not read yet; and the recent listing when the scope names a
    /// number the graph holds only as a stub.
    pub fn plan(&self, listings: &Listings, scope: &Scope) -> ReadPlan {
        let mut plan = ReadPlan::default();
        for issue in &listings.issues {
            let number = issue.number.0;
            let changed = self
                .items
                .get(&number)
                .is_none_or(|tracked| tracked.view.updated_at != issue.updated_at);
            if scope.covers(number)
                || changed && (scope.reads_changed() || !self.items.contains_key(&number))
            {
                plan.issues.insert(number, issue.blocked_by);
            }
        }
        let links = links(&listings.pulls);
        for issue in &listings.issues {
            if let Some(pull) = links.get(&issue.number.0) {
                let number = pull.number.0;
                let changed = self.pulls_read.get(&number) != Some(&pull.updated_at);
                if scope.covers(number)
                    || !self.reviews.contains_key(&number)
                    || changed && scope.reads_changed()
                {
                    plan.reviews.insert(number);
                }
                // An open pull request's checks are read again until they have all completed
                // on its current head, and whenever it is named.
                let settled = self.checks.get(&number).is_some_and(|(sha, checks)| {
                    *sha == pull.head_sha && checks.total > 0 && checks.completed == checks.total
                });
                if pull.state == PullState::Open && (scope.covers(number) || scope.reads_changed())
                {
                    plan.mergeable.insert(number);
                }
                if pull.state == PullState::Open
                    && (scope.covers(number)
                        || !settled && scope.reads_changed()
                        || !self.checks.contains_key(&number))
                {
                    plan.checks.insert(number, pull.head_sha.clone());
                }
            }
        }
        if let Scope::Named(numbers) = scope {
            plan.recent = numbers
                .iter()
                .any(|number| self.graph.is_stub(&self.node(*number)));
        }
        plan
    }

    /// Applies one refresh of `scope` at `now`: updates the graph, renders the items, appends
    /// their events, and sets `generated_at` to `now` on a change, and on every poll and full
    /// re-read, which confirm the whole view even when nothing changed.
    ///
    /// The first refresh and items seen for the first time give no events.
    pub fn apply(&mut self, snapshot: Snapshot, scope: &Scope, now: u64) {
        let Snapshot { listings, reads } = snapshot;
        let counted = listings
            .merged_prs
            .is_some_and(|count| self.merged_prs != Some(count));
        if listings.merged_prs.is_some() {
            self.merged_prs = listings.merged_prs;
        }
        let open_prs = Some(
            listings
                .pulls
                .iter()
                .filter(|pull| pull.state == PullState::Open)
                .count() as u64,
        );
        let counted = counted || self.open_prs != open_prs;
        self.open_prs = open_prs;
        let at = format_utc_seconds(now);
        let first = self.generated_at.is_none();

        let listed_pulls = listings
            .pulls
            .iter()
            .map(|pull| pull.number.0)
            .collect::<BTreeSet<_>>();
        for pull in &listings.pulls {
            if reads.reviews.contains_key(&pull.number.0) {
                self.pulls_read
                    .insert(pull.number.0, pull.updated_at.clone());
            }
        }
        self.checks.extend(reads.checks);
        let open_pulls = listings
            .pulls
            .iter()
            .filter(|pull| pull.state == PullState::Open)
            .map(|pull| pull.number.0)
            .collect::<BTreeSet<_>>();
        self.checks.retain(|number, _| open_pulls.contains(number));
        self.mergeable.extend(reads.mergeable);
        self.mergeable
            .retain(|number, _| open_pulls.contains(number));
        self.reviews.extend(reads.reviews);
        self.reviews
            .retain(|number, _| listed_pulls.contains(number));
        self.pulls_read
            .retain(|number, _| listed_pulls.contains(number));

        for (number, read) in &reads.issues {
            let parent = read.parent.map(|parent| self.node(parent));
            let blockers = read
                .blockers
                .iter()
                .map(|blocker| ItemRef::new(blocker.repository.as_str(), blocker.number.clone()))
                .collect::<Vec<_>>();
            self.graph
                .observe(self.node(*number), parent, blockers.clone());
            for (node, blocker) in blockers.into_iter().zip(&read.blockers) {
                self.graph
                    .set_state(node, ItemState::from_open(blocker.open));
            }
        }
        let listed = listings
            .issues
            .iter()
            .map(|issue| issue.number.0)
            .collect::<BTreeSet<_>>();
        let gone = self
            .items
            .keys()
            .filter(|number| !listed.contains(number))
            .copied()
            .collect::<Vec<_>>();
        for number in gone {
            self.graph.forget(&self.node(number));
        }
        for issue in &listings.issues {
            self.graph
                .set_state(self.node(issue.number.0), ItemState::from_open(issue.open));
        }
        for (number, open) in &reads.recent {
            let node = self.node(*number);
            if self.graph.is_stub(&node) {
                self.graph.set_state(node, ItemState::from_open(*open));
            }
        }

        let links = links(&listings.pulls);
        let mut items = BTreeMap::new();
        let mut events = Vec::new();
        for issue in &listings.issues {
            let number = issue.number.0;
            let previous = self.items.get(&number);
            let (state, raw_title) = match (reads.issues.get(&number), previous) {
                (Some(read), _) => (read.state.clone(), read.short_title.clone()),
                (None, Some(tracked)) => (tracked.state.clone(), tracked.short_title.clone()),
                (None, None) => (None, None),
            };
            let legs = match previous {
                None => state
                    .as_deref()
                    .is_none_or(|state| START_STATES.contains(&state))
                    .then_some(0),
                Some(tracked) if tracked.state != state && is_handoff(state.as_deref()) => {
                    tracked.legs.map(|legs| legs + 1)
                }
                Some(tracked) => tracked.legs,
            };
            let pull = links.get(&number);
            let outcomes = pull
                .and_then(|pull| self.reviews.get(&pull.number.0))
                .cloned()
                .unwrap_or_default();
            let node = self.node(number);
            let view = ItemView {
                number,
                short_title: short_title(raw_title.as_deref(), &issue.cut_title),
                state: state.clone(),
                components: self.components.of(&issue.labels),
                waiting_on_human: issue.person_assigned,
                parent: self
                    .graph
                    .parent(&node)
                    .filter(|parent| parent.repository() == self.repository)
                    .map(|parent| parent.issue().0),
                blocked_by: self
                    .graph
                    .open_blockers(&node)
                    .into_iter()
                    .filter(|blocker| blocker.repository() == self.repository)
                    .map(|blocker| blocker.issue().0)
                    .collect(),
                children: (issue.sub_issues > 0).then_some(Children {
                    total: issue.sub_issues,
                    done: issue.sub_issues_done.min(issue.sub_issues),
                }),
                pr: pull.map(|pull| PrView {
                    number: pull.number.0,
                    state: pr_state(pull),
                    review_rounds: outcomes.len() as u64,
                    merged_at: pull.merged_at.clone(),
                    checks: self
                        .checks
                        .get(&pull.number.0)
                        .filter(|(sha, _)| *sha == pull.head_sha)
                        .map(|(_, checks)| *checks),
                    conflicting: pull.state == PullState::Open
                        && self.mergeable.get(&pull.number.0) == Some(&Some(false)),
                }),
                legs,
                updated_at: issue.updated_at.clone(),
            };
            if let (false, Some(previous)) = (first, previous) {
                events.extend(derive(
                    &previous.view,
                    &view,
                    previous.open,
                    issue.open,
                    &outcomes,
                    &at,
                    &mut self.ids,
                ));
            }
            items.insert(
                number,
                Tracked {
                    open: issue.open,
                    state,
                    short_title: raw_title,
                    legs,
                    view,
                },
            );
        }

        let changed = counted
            || !events.is_empty()
            || items.len() != self.items.len()
            || items
                .iter()
                .zip(&self.items)
                .any(|((a, new), (b, old))| a != b || new.view != old.view);
        for event in events {
            self.ring.push(event);
        }
        self.items = items;
        if first || changed || scope.reads_changed() {
            self.stamp(now);
        }
    }

    /// Whether the board already shows item `number`.
    pub fn tracks(&self, number: u64) -> bool {
        self.items.contains_key(&number)
    }

    /// The `/api/board` body: the view serialised as JSON.
    pub fn publish(&self) -> Vec<u8> {
        let view = BoardView {
            version: VERSION,
            generated_at: self.generated_at.clone().unwrap_or_default(),
            poll_secs: self.poll_secs,
            merged_prs: self.merged_prs,
            open_prs: self.open_prs,
            items: self.items.values().map(|item| item.view.clone()).collect(),
            events: self.ring.to_vec(),
        };
        serde_json::to_vec(&view)
            .expect("the view holds only strings, integers, booleans and lists, which serialise")
    }

    fn node(&self, number: u64) -> ItemRef {
        ItemRef::new(self.repository.as_str(), IssueNumber(number))
    }
}

/// Whether `state` hands the item to a person.
fn is_handoff(state: Option<&str>) -> bool {
    state.is_some_and(|state| HANDOFF_STATES.contains(&state))
}

/// Each item's pull request among `pulls`, by the item its head branch names: an open one over
/// a closed one, otherwise the most recently updated.
fn links(pulls: &[PullSummary]) -> BTreeMap<u64, &PullSummary> {
    let mut links: BTreeMap<u64, &PullSummary> = BTreeMap::new();
    for pull in pulls {
        let Some(item) = item_of_branch(&pull.head.0) else {
            continue;
        };
        let rank = |pull: &PullSummary| (pull.state == PullState::Open, pull.updated_at.clone());
        match links.get(&item) {
            Some(held) if rank(held) >= rank(pull) => {}
            _ => {
                links.insert(item, pull);
            }
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::ids::PrNumber;
    use mintswarm_domain::tracker::Dependency;
    use mintswarm_domain::vcs::BranchName;
    use mintswarm_github::IssueSummary;
    use serde_json::Value;

    use super::*;
    use crate::reconcile::{ItemRead, Reads};

    const REPO: &str = "octo/board";
    const NOW: u64 = 1_800_000_000;

    fn issue(number: u64, open: bool, blocked_by: u64) -> IssueSummary {
        IssueSummary {
            number: IssueNumber(number),
            open,
            labels: vec!["mintswarm".into()],
            person_assigned: false,
            cut_title: format!("item {number}"),
            updated_at: format_utc_seconds(NOW),
            closed_at: None,
            blocked_by,
            sub_issues: 0,
            sub_issues_done: 0,
        }
    }

    fn read(state: &str) -> ItemRead {
        ItemRead {
            state: Some(state.to_owned()),
            ..ItemRead::default()
        }
    }

    fn snapshot(items: &[(u64, &str)]) -> Snapshot {
        Snapshot {
            listings: Listings {
                issues: items.iter().map(|(n, _)| issue(*n, true, 0)).collect(),
                pulls: Vec::new(),
                merged_prs: Some(7),
            },
            reads: Reads {
                issues: items.iter().map(|(n, s)| (*n, read(s))).collect(),
                ..Reads::default()
            },
        }
    }

    fn body(projection: &Projection) -> Value {
        serde_json::from_slice(&projection.publish()).unwrap()
    }

    fn legs(projection: &Projection, number: u64) -> Value {
        body(projection)["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["number"] == number)
            .unwrap()["legs"]
            .clone()
    }

    #[test]
    fn a_poll_reads_again_only_what_changed() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(snapshot(&[(1, "queued"), (2, "queued")]), &Scope::All, NOW);
        let mut listings = snapshot(&[(1, "queued"), (2, "queued"), (3, "queued")]).listings;
        listings.issues[1].updated_at = format_utc_seconds(NOW + 5);

        let poll = projection.plan(&listings, &Scope::changed());
        assert_eq!(poll.issues.keys().copied().collect::<Vec<_>>(), [2, 3]);
        let named = projection.plan(&listings, &Scope::Named([1].into()));
        assert_eq!(named.issues.keys().copied().collect::<Vec<_>>(), [1, 3]);
        let full = projection.plan(&listings, &Scope::All);
        assert_eq!(full.issues.keys().copied().collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn a_quiet_poll_confirms_the_view() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(snapshot(&[(1, "queued")]), &Scope::All, NOW);
        let mut quiet = snapshot(&[(1, "queued")]);
        quiet.reads = Reads::default();
        projection.apply(quiet.clone(), &Scope::changed(), NOW + 60);
        assert_eq!(
            body(&projection)["generated_at"],
            format_utc_seconds(NOW + 60)
        );
        projection.apply(quiet, &Scope::Named([2].into()), NOW + 90);
        assert_eq!(
            body(&projection)["generated_at"],
            format_utc_seconds(NOW + 60)
        );
    }

    #[test]
    fn adopting_a_re_read_keeps_legs_and_announces_changes() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(
            snapshot(&[(1, "queued"), (2, "planning")]),
            &Scope::All,
            NOW,
        );
        projection.apply(
            snapshot(&[(1, "awaiting approval"), (2, "planning")]),
            &Scope::All,
            NOW + 60,
        );
        let events = body(&projection)["events"].clone();
        assert_eq!(legs(&projection, 1), 1);

        let mut shadow = projection.shadow(NOW + 120);
        shadow.apply(
            snapshot(&[(1, "awaiting approval"), (2, "awaiting merge")]),
            &Scope::All,
            NOW + 120,
        );
        projection.adopt(shadow, NOW + 180);

        let view = body(&projection);
        assert_eq!(view["items"][1]["state"], "awaiting merge");
        assert_eq!(legs(&projection, 1), 1);
        let new = view["events"].as_array().unwrap();
        assert_eq!(
            new[..events.as_array().unwrap().len()],
            events.as_array().unwrap()[..]
        );
        let last = new.last().unwrap();
        assert_eq!(
            (last["kind"].as_str(), last["item"].as_u64()),
            (Some("state_changed"), Some(2))
        );
        assert_eq!(view["generated_at"], format_utc_seconds(NOW + 180));
    }

    #[test]
    fn the_merged_count_is_kept_when_a_count_fails() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(snapshot(&[(1, "queued")]), &Scope::All, NOW);
        assert_eq!(body(&projection)["merged_prs"], 7);
        assert_eq!(body(&projection)["open_prs"], 0);
        let mut failed = snapshot(&[(1, "queued")]);
        failed.listings.merged_prs = None;
        projection.apply(failed, &Scope::changed(), NOW + 60);
        assert_eq!(body(&projection)["merged_prs"], 7);
    }

    #[test]
    fn generated_at_never_moves_backwards() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(snapshot(&[(1, "queued")]), &Scope::All, NOW + 60);
        projection.apply(snapshot(&[(1, "planning")]), &Scope::All, NOW + 30);
        assert_eq!(
            body(&projection)["generated_at"],
            format_utc_seconds(NOW + 60)
        );
        assert_eq!(body(&projection)["items"][0]["state"], "planning");
    }

    #[test]
    fn a_full_re_read_keeps_unread_items() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(
            snapshot(&[(1, "queued"), (2, "planning")]),
            &Scope::All,
            NOW,
        );
        let mut partial = snapshot(&[(1, "implementing"), (2, "planning")]);
        partial.reads.issues.remove(&2);
        projection.apply(partial, &Scope::All, NOW + 60);
        let items = body(&projection)["items"].clone();
        assert_eq!(items[0]["state"], "implementing");
        assert_eq!(items[1]["state"], "planning");
    }

    #[test]
    fn legs_count_handoffs_from_queued() {
        let mut projection = Projection::new(REPO, 60, NOW);
        let mut seen = Vec::new();
        for state in [
            "queued",
            "awaiting approval",
            "implementing",
            "escalated",
            "awaiting merge",
        ] {
            projection.apply(snapshot(&[(1, state)]), &Scope::All, NOW);
            seen.push(legs(&projection, 1));
        }
        assert_eq!(seen, [0, 1, 1, 2, 3]);
    }

    #[test]
    fn legs_start_at_zero_when_blocked_none_or_unset() {
        let mut projection = Projection::new(REPO, 60, NOW);
        let mut snap = snapshot(&[(1, "blocked"), (2, "none")]);
        snap.listings.issues.push(issue(3, true, 0));
        snap.reads.issues.insert(3, ItemRead::default());
        projection.apply(snap, &Scope::All, NOW);
        assert_eq!(legs(&projection, 1), 0);
        assert_eq!(legs(&projection, 2), 0);
        assert_eq!(legs(&projection, 3), 0);
    }

    #[test]
    fn legs_stay_null_when_first_seen_past_queued() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(snapshot(&[(1, "implementing")]), &Scope::All, NOW);
        assert_eq!(legs(&projection, 1), Value::Null);
        projection.apply(snapshot(&[(1, "awaiting merge")]), &Scope::All, NOW);
        assert_eq!(legs(&projection, 1), Value::Null);
    }

    #[test]
    fn blocked_by_comes_from_the_graph_and_follows_blocker_states() {
        let mut projection = Projection::new(REPO, 60, NOW);
        let mut snap = snapshot(&[(1, "blocked")]);
        snap.listings.issues[0].blocked_by = 2;
        snap.reads.issues.get_mut(&1).unwrap().blockers = vec![
            Dependency {
                repository: "Octo/Board".into(),
                number: IssueNumber(2),
                open: true,
            },
            Dependency {
                repository: "other/repo".into(),
                number: IssueNumber(3),
                open: true,
            },
        ];
        snap.reads.issues.get_mut(&1).unwrap().parent = Some(9);
        projection.apply(snap, &Scope::All, NOW);
        let item = body(&projection)["items"][0].clone();
        assert_eq!(item["blocked_by"], serde_json::json!([2]));
        assert_eq!(item["parent"], 9);

        // A targeted refresh naming the stub 2 sets its state from the recent listing.
        let scope = Scope::Named([2].into());
        let listings = snapshot(&[(1, "blocked")]).listings;
        let plan = projection.plan(&listings, &scope);
        assert!(plan.recent);
        assert!(plan.issues.is_empty());
        let snap = Snapshot {
            listings,
            reads: Reads {
                recent: [(2, false)].into(),
                ..Reads::default()
            },
        };
        projection.apply(snap, &scope, NOW + 1);
        let view = body(&projection);
        assert_eq!(view["items"][0]["blocked_by"], serde_json::json!([]));
        assert_eq!(view["events"][0]["kind"], "unblocked");
    }

    #[test]
    fn generated_at_moves_on_full_refreshes_and_changes_only() {
        let mut projection = Projection::new(REPO, 60, NOW);
        projection.apply(snapshot(&[(1, "queued")]), &Scope::All, NOW);
        let named = Scope::Named([1].into());
        projection.apply(snapshot(&[(1, "queued")]), &named, NOW + 5);
        assert_eq!(body(&projection)["generated_at"], format_utc_seconds(NOW));
        projection.apply(snapshot(&[(1, "planning")]), &named, NOW + 6);
        assert_eq!(
            body(&projection)["generated_at"],
            format_utc_seconds(NOW + 6)
        );
        projection.apply(snapshot(&[(1, "planning")]), &Scope::All, NOW + 7);
        assert_eq!(
            body(&projection)["generated_at"],
            format_utc_seconds(NOW + 7)
        );
    }

    fn pull(number: u64, head: &str, open: bool, updated: u64) -> PullSummary {
        PullSummary {
            number: PrNumber(number),
            head: BranchName(head.into()),
            head_sha: format!("{number:040}"),
            state: if open {
                PullState::Open
            } else {
                PullState::Closed
            },
            draft: false,
            merged_at: None,
            closed_at: None,
            updated_at: format_utc_seconds(updated),
        }
    }

    #[test]
    fn the_open_pull_request_wins_then_the_latest() {
        let pulls = [
            pull(10, "feat/1-a", false, NOW + 10),
            pull(11, "mintswarm/1-b", true, NOW),
            pull(12, "fix/2-a", false, NOW),
            pull(13, "fix/2-b", false, NOW + 1),
            pull(14, "master", true, NOW),
        ];
        let links = links(&pulls);
        assert_eq!(links[&1].number.0, 11);
        assert_eq!(links[&2].number.0, 13);
        assert_eq!(links.len(), 2);
    }
}
