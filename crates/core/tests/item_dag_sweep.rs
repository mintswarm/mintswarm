//! The sweep's listings with and without a checkpoint, under each trust, its keys and payloads,
//! and the comparison of its batch with the DAG's rows: what each rule plans and must not. The sweep and its commit as jobs are in `item_dag_sweep_pg.rs` and
//! `state_sync_jobs_pg.rs`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use mintswarm_config::{
    REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode, Trust, TrustPermission,
};
use mintswarm_core::item_dag::sweep::compare::{
    Batch, Choice, Comparison, Jobs, ListedIssue, Rule, UNREAD_LIMIT, compare,
};
use mintswarm_core::item_dag::sweep::{
    SWEEP_INTERVAL, commit_payload, commit_since, filters, last_commit, last_listing, queries,
    sweep_key,
};
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::permissions::FakePermissions;
use mintswarm_core::testing::project::record;
use mintswarm_core::trust_permissions::{Roles, TrackerRoles};
use mintswarm_core::watch::{AdmissionSettings, ProjectActions, ProjectSenders, Senders};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RevId};
use mintswarm_domain::item_dag::{
    Blocker, Depth, ItemKey, ItemProvenance, ItemState, NodeKind, Observed, ObservedIssue,
    RowWrite, Surface, TrackedItem, TrackerFields, diff,
};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{
    Dependency, Issue, IssueType, Kinds, LabelSetter, LabelSetters, Login, RepoRole, SetBy,
};
use mintswarm_github::{IssueBlockers, IssueDetails, IssueFilter, IssueQuery, IssueState};
use serde_json::json;

const MAINTAINER: &str = "maintainer";
const LABEL: &str = "mintswarm";
const OLD: &str = "2026-11-20T08:00:00Z";

fn trust() -> Trust {
    Trust {
        labels: vec![LABEL.to_owned()],
        authors: vec![Login(MAINTAINER.to_owned())],
        ..Trust::default()
    }
}

fn query(state: IssueState, since: Option<&str>, label: &str) -> IssueQuery {
    IssueQuery {
        state,
        since: since.map(str::to_owned),
        labels: vec![label.to_owned()],
        creator: None,
    }
}

/// [`trust`] with a second trusted label.
fn two_labels() -> Trust {
    let mut trust = trust();
    trust.labels.push("also-trusted".to_owned());
    trust
}

#[test]
fn a_sweep_without_a_checkpoint_lists_all_with_no_since_once_a_label() {
    assert_eq!(
        queries(&two_labels(), None),
        vec![
            query(IssueState::All, None, LABEL),
            query(IssueState::All, None, "also-trusted"),
        ]
    );
}

#[test]
fn a_sweep_with_a_checkpoint_lists_open_then_all_since_it() {
    assert_eq!(
        queries(&two_labels(), Some(OLD)),
        vec![
            query(IssueState::Open, None, LABEL),
            query(IssueState::Open, None, "also-trusted"),
            query(IssueState::All, Some(OLD), LABEL),
            query(IssueState::All, Some(OLD), "also-trusted"),
        ]
    );
}

#[test]
fn a_trust_with_no_label_lists_nothing() {
    assert!(queries(&Trust::default(), Some(OLD)).is_empty());
    let authors_only = Trust {
        labels: Vec::new(),
        ..trust()
    };
    assert!(queries(&authors_only, None).is_empty());
    assert!(filters(&authors_only).is_empty());
}

#[test]
fn the_sweep_key_and_payloads() {
    assert_eq!(sweep_key(&ProjectId("p-1".into())), "sweep:p-1");
    assert_eq!(SWEEP_INTERVAL, Duration::from_secs(3600));
    let payload = commit_payload(OLD);
    assert_eq!(payload, json!({ "since": OLD }));
    assert_eq!(commit_since(&payload), Some(OLD));
    assert_eq!(commit_since(&json!({})), None);
    assert_eq!(
        last_commit(&json!({ "commit": "17" })),
        Some(JobId("17".into()))
    );
    assert_eq!(last_commit(&json!({})), None);
    assert_eq!(last_listing(&json!({ "listed": OLD })), Some(OLD));
    assert_eq!(last_listing(&json!({ "commit": "17" })), None);
}

#[test]
fn the_blockers_are_queried_by_the_listings_filters() {
    assert_eq!(
        filters(&two_labels()),
        [LABEL, "also-trusted"].map(|label| IssueFilter::Label(label.to_owned()))
    );
}

// ---------------------------------------------------------------------------------------------
// The comparison.

const PROJECT: &str = "p";
const REPO: &str = "o/r";
const OTHER_REPO: &str = "x/y";
const BEE: &str = "bee[bot]";
const STATE: &str = "msw-state";
/// When every seeded issue was last updated.
const UPDATED: &str = "2026-12-10T08:00:00Z";
/// The time the updated rule starts at, later than [`UPDATED`].
const SINCE: &str = "2026-12-10T09:00:00Z";
const LATER: &str = "2026-12-10T09:30:00Z";

fn key(number: u64) -> ItemKey {
    ItemKey::new(ProjectId(PROJECT.to_owned()), REPO, IssueNumber(number))
}

/// `tracker.state` in field mode, each value's status named after it but `none`'s.
fn state(status: StatusMode) -> StateSettings {
    StateSettings {
        source: FieldSource::Field {
            name: STATE.to_owned(),
        },
        status,
        options: REQUIRED_OPTIONS
            .iter()
            .chain(&["plan approved"])
            .map(|name| StateOption {
                name: (*name).to_owned(),
                status: (*name != "none").then(|| format!("S {name}")),
            })
            .collect(),
    }
}

/// An open, trusted Implementation in `value`, with the status the value sets.
fn listed(number: u64, value: &str) -> ListedIssue {
    ListedIssue {
        issue: Issue {
            number: IssueNumber(number),
            title: format!("Issue {number}"),
            body: String::new(),
            state: "open".to_owned(),
            labels: vec![LABEL.to_owned(), "a".to_owned()],
            issue_type: Some(IssueType::Implementation),
            type_name: Some("Task".to_owned()),
            author: Login("alice".to_owned()),
            author_is_bot: false,
            url: String::new(),
            state_reason: None,
            sub_issues: 0,
            blocked_by: 0,
            assignees: Vec::new(),
            updated_at: Some(UPDATED.to_owned()),
            closed_at: None,
        },
        details: IssueDetails {
            status: Some(format!("S {value}")),
            fields: [(STATE.to_owned(), value.to_owned())].into(),
            ..IssueDetails::default()
        },
    }
}

fn dependency(repository: &str, number: u64, open: bool) -> Dependency {
    Dependency {
        repository: repository.to_owned(),
        number: IssueNumber(number),
        open,
    }
}

fn at(text: &str) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(parse_utc_seconds(text).unwrap())
}

/// A change to a sweep's facts.
type Change = fn(&mut Sweep);
/// A change to what a sweep knows of one issue.
type ChangeOf = fn(&mut Sweep, u64);

/// One sweep's batch, and the rows it is compared with.
struct Sweep {
    settings: AdmissionSettings,
    listed: BTreeMap<IssueNumber, ListedIssue>,
    blockers: IssueBlockers,
    /// Who set the trusted label of each open issue, as far as the batch shows it.
    setters: BTreeMap<IssueNumber, LabelSetters>,
    rows: BTreeMap<IssueNumber, TrackedItem>,
    /// The roles of the setters, read before the batch.
    roles: Roles,
    complete: bool,
    evaluates: bool,
    since: Option<&'static str>,
}

impl Sweep {
    fn new() -> Self {
        Self {
            settings: AdmissionSettings {
                trust: trust(),
                permission: TrustPermission::Off,
                kinds: Kinds::issue_types([]),
                item_kinds: Default::default(),
                grace: Duration::from_secs(600),
                state: Some(state(StatusMode::IssueStatus)),
                actions: ProjectActions::default(),
                settings_commit: RevId("c".repeat(40)),
                definitions_commit: RevId("c".repeat(40)),
                short_title: None,
                components: None,
                component_names: BTreeSet::new(),
            },
            listed: BTreeMap::new(),
            blockers: IssueBlockers::new(),
            setters: BTreeMap::new(),
            rows: BTreeMap::new(),
            roles: Roles::default(),
            complete: true,
            evaluates: true,
            since: Some(SINCE),
        }
    }

    /// Lists `issue`, its entry counting `blockers`, which the query gives, with the trusted
    /// label of an open one set by the maintainer.
    fn list(&mut self, mut issue: ListedIssue, blockers: &[Dependency]) {
        issue.issue.blocked_by = blockers.len() as u64;
        let number = issue.issue.number.clone();
        self.blockers.insert(number.clone(), blockers.to_vec());
        if issue.issue.state == "open" {
            self.set_by(number.0, LABEL, Some(MAINTAINER));
        }
        self.listed.insert(number, issue);
    }

    /// Has the batch show `login` as who set `label` on issue `number`; `None` for an unknown
    /// setter.
    fn set_by(&mut self, number: u64, label: &str, login: Option<&str>) {
        let set_by = login.map_or(SetBy::Unknown, |login| {
            SetBy::Known(LabelSetter {
                login: Login(login.to_owned()),
                bot: false,
            })
        });
        let setters = self.setters.entry(IssueNumber(number)).or_default();
        let mut changed = LabelSetters::default();
        changed.insert(label, set_by);
        changed.merge(std::mem::take(setters));
        *setters = changed;
    }

    /// Lists `issue` with its row stored from the same facts.
    fn same(&mut self, issue: ListedIssue, blockers: &[Dependency]) {
        self.store(&issue, blockers, 0);
        self.list(issue, blockers);
    }

    /// Stores the row a `reconcile` of `issue` writes when it reads `blockers` and `unread`
    /// more it cannot list.
    fn store(&mut self, issue: &ListedIssue, blockers: &[Dependency], unread: u64) {
        let ListedIssue { issue, details } = issue;
        let observed = Observed::Issue(ObservedIssue {
            key: key(issue.number.0),
            state: ItemState::from_open(issue.state == "open"),
            issue_type: issue.type_name.clone(),
            kind: issue.issue_type.map(NodeKind::from),
            labels: issue.labels.clone(),
            provenance: ItemProvenance {
                author: issue.author.clone(),
                author_is_bot: issue.author_is_bot,
                surface: if issue.author.0 == BEE {
                    Surface::Plane
                } else {
                    Surface::Tracker
                },
                owner: (!issue.author_is_bot).then(|| issue.author.clone()),
            },
            trusted: true,
            blockers: blockers.to_vec(),
            unread_blockers: unread,
            parent: details.parent.as_ref().map(|parent| key(parent.0)),
            tracker: TrackerFields {
                title: issue.title.clone(),
                short_title: None,
                msw_state: details.fields.get(STATE).cloned(),
                assignees: issue.assignees.clone(),
                updated_at: issue.updated_at.as_deref().map(at),
                closed_at: issue.closed_at.as_deref().map(at),
            },
        });
        let RowWrite::Insert(row) = diff(None, &observed, false).row else {
            panic!("a trusted issue is inserted");
        };
        let item = TrackedItem {
            row,
            parent: details.parent.as_ref().map(|parent| key(parent.0)),
            blockers: blockers
                .iter()
                .map(|blocker| Blocker {
                    key: ItemKey::new(
                        ProjectId(PROJECT.to_owned()),
                        blocker.repository.clone(),
                        blocker.number.clone(),
                    ),
                    state: ItemState::from_open(blocker.open),
                    depth: Depth::Stub,
                })
                .collect(),
            children: BTreeSet::new(),
            blocking: BTreeSet::new(),
        };
        self.rows.insert(issue.number.clone(), item);
    }

    fn entry(&mut self, number: u64) -> &mut ListedIssue {
        self.listed.get_mut(&IssueNumber(number)).unwrap()
    }

    fn row(&mut self, number: u64) -> &mut TrackedItem {
        self.rows.get_mut(&IssueNumber(number)).unwrap()
    }

    fn compare(&self) -> Comparison {
        let senders = ProjectSenders::new(
            Senders::new(&Trust::default(), vec![Login(BEE.to_owned())]),
            ProjectRoutes::default(),
        );
        let rule = self.settings.rule(None);
        compare(&Batch {
            project: &ProjectId(PROJECT.to_owned()),
            repository: REPO,
            settings: &self.settings,
            senders: &senders,
            rule: &rule,
            roles: &self.roles,
            evaluates: self.evaluates,
            listed: &self.listed,
            complete: self.complete,
            blockers: &self.blockers,
            setters: &self.setters,
            rows: &self.rows,
            updated_since: self.since,
        })
    }

    /// The choices as `(issue, rule, jobs)`.
    fn choices(&self) -> Vec<(u64, Rule, Jobs)> {
        self.compare()
            .choices
            .into_iter()
            .map(|Choice { issue, rule, jobs }| (issue.0, rule, jobs))
            .collect()
    }
}

/// A sweep over `issue` alone, whose row holds the same facts.
fn unchanged(issue: ListedIssue, blockers: &[Dependency]) -> Sweep {
    let mut sweep = Sweep::new();
    sweep.same(issue, blockers);
    sweep
}

#[test]
fn rows_stored_from_the_same_facts_plan_nothing() {
    let mut sweep = Sweep::new();
    sweep.same(listed(1, "queued"), &[]);
    sweep.same(
        listed(2, "blocked"),
        &[dependency(REPO, 1, true), dependency(OTHER_REPO, 9, true)],
    );
    let mut child = listed(3, "implementing");
    child.details.parent = Some(IssueNumber(1));
    sweep.same(child, &[]);
    assert_eq!(sweep.compare(), Comparison::default());
}

#[test]
fn an_issue_with_no_row_or_a_changed_one_gets_the_pair() {
    let mut sweep = Sweep::new();
    sweep.list(listed(1, "queued"), &[]);
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);

    let changes: [(&str, Change); 5] = [
        ("title", |s| s.entry(1).issue.title = "Retitled".into()),
        ("label", |s| s.entry(1).issue.labels.push("b".into())),
        ("value", |s| {
            s.entry(1)
                .details
                .fields
                .insert(STATE.into(), "reviewing".into());
        }),
        ("parent", |s| {
            s.entry(1).details.parent = Some(IssueNumber(7));
        }),
        ("blocker swapped", |s| {
            let swapped = vec![dependency(REPO, 6, true)];
            s.blockers.insert(IssueNumber(1), swapped);
        }),
    ];
    for (what, change) in changes {
        let mut sweep = unchanged(listed(1, "implementing"), &[dependency(REPO, 5, true)]);
        assert_eq!(sweep.choices(), [], "{what}");
        change(&mut sweep);
        assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)], "{what}");
    }
}

#[test]
fn a_blocker_total_that_is_not_the_rows_is_a_change_though_the_blockers_are_unread() {
    let mut sweep = unchanged(listed(1, "implementing"), &[dependency(REPO, 5, true)]);
    sweep.blockers.clear();
    assert_eq!(sweep.choices(), [(1, Rule::Unread, Jobs::Pair)]);
    // The row stores one blocker and none unread; the entry now counts two.
    sweep.entry(1).issue.blocked_by = 2;
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);
    // The row's stored and unread blockers add up to the total again.
    sweep.row(1).row.unread_blockers = 1;
    assert_eq!(sweep.choices(), [(1, Rule::Unread, Jobs::Pair)]);
}

#[test]
fn an_untrusted_issue_gets_its_jobs_only_when_it_has_a_row() {
    let untrusted = |value: &str| {
        let mut issue = listed(1, value);
        issue.issue.labels = vec!["a".to_owned()];
        issue
    };
    let mut sweep = Sweep::new();
    sweep.list(untrusted("queued"), &[]);
    assert_eq!(sweep.choices(), []);
    // Its row was stored while it was trusted: the `reconcile` demotes it.
    sweep.store(&listed(1, "queued"), &[], 0);
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);

    // An admitted row stays full though its issue lost trust, and no other rule judges it,
    // though its value is stale, its status wrong, and it was just updated.
    let mut sweep = unchanged(untrusted("blocked"), &[]);
    sweep.row(1).row.admitted = true;
    sweep.row(1).row.admissible = false;
    sweep.entry(1).details.status = None;
    sweep.since = None;
    assert_eq!(sweep.choices(), []);
}

#[test]
fn a_closed_issue_gets_its_reconcile_alone_unless_its_row_closed_at_the_same_update() {
    let closed = || {
        let mut issue = listed(1, "blocked");
        issue.issue.state = "closed".to_owned();
        issue.issue.closed_at = Some(UPDATED.to_owned());
        issue
    };
    let mut sweep = Sweep::new();
    sweep.store(&listed(1, "blocked"), &[], 0);
    sweep.list(closed(), &[]);
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Reconcile)]);

    let mut sweep = unchanged(closed(), &[]);
    sweep.since = None;
    assert_eq!(sweep.choices(), [], "an unchanged closed issue");
    sweep.entry(1).issue.updated_at = Some(LATER.to_owned());
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Reconcile)]);
    sweep.rows.clear();
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Reconcile)]);
}

#[test]
fn a_foreign_blockers_new_state_gives_the_pair_and_an_own_ones_does_not() {
    for (repository, rule) in [(OTHER_REPO, Some(Rule::BlockerState)), (REPO, None)] {
        let mut sweep = unchanged(
            listed(1, "blocked"),
            &[dependency(repository, 5, true), dependency(REPO, 6, true)],
        );
        let moved = vec![dependency(repository, 5, false), dependency(REPO, 6, true)];
        sweep.blockers.insert(IssueNumber(1), moved);
        let expected: Vec<_> = rule.map(|rule| (1, rule, Jobs::Pair)).into_iter().collect();
        assert_eq!(sweep.choices(), expected, "{repository}");
    }
}

#[test]
fn a_value_state_sync_would_write_over_gives_the_pair() {
    let open = [dependency(REPO, 5, true)];
    let closed = [dependency(REPO, 5, false)];
    for (value, blockers, expected) in [
        ("blocked", &closed[..], true),
        ("blocked", &open[..], false),
        ("queued", &open[..], true),
        ("queued", &closed[..], false),
        // Reopened while the plane was down.
        ("done", &[][..], true),
        ("implementing", &open[..], false),
        ("none", &open[..], false),
    ] {
        let mut sweep = unchanged(listed(1, value), blockers);
        let chosen = sweep.choices() == [(1, Rule::Decides, Jobs::Pair)];
        assert_eq!(chosen, expected, "{value} with {blockers:?}");
        assert_eq!(sweep.choices().is_empty(), !expected, "{value}");
        sweep.evaluates = false;
        assert_eq!(sweep.choices(), [], "{value}, not evaluated");
    }
}

#[test]
fn a_wrong_status_gives_the_pair_only_on_a_repaired_value() {
    for (value, expected) in [("queued", true), ("blocked", true), ("implementing", false)] {
        let blockers = [dependency(REPO, 5, value == "blocked")];
        for status in [None, Some("S other".to_owned())] {
            let mut sweep = unchanged(listed(1, value), &blockers);
            sweep.entry(1).details.status = status;
            let chosen = sweep.choices() == [(1, Rule::Status, Jobs::Pair)];
            assert_eq!(chosen, expected, "{value}");
            assert_eq!(sweep.choices().is_empty(), !expected, "{value}");
            sweep.settings.state = Some(state(StatusMode::Off));
            assert_eq!(sweep.choices(), [], "{value} under `status: off`");
        }
    }
}

#[test]
fn a_plan_whose_sub_issues_are_all_completed_gives_the_pair() {
    let parent = |kind: IssueType, completed: u64| {
        let mut issue = listed(1, "implementing");
        issue.issue.issue_type = Some(kind);
        issue.issue.sub_issues = 2;
        issue.details.sub_issues_completed = completed;
        unchanged(issue, &[])
    };
    let done = [(1, Rule::ChildrenDone, Jobs::Pair)];
    assert_eq!(parent(IssueType::Plan, 2).choices(), done);
    assert_eq!(parent(IssueType::Plan, 1).choices(), []);
    assert_eq!(parent(IssueType::Design, 2).choices(), []);

    // Closed as the DAG's rows have them, though the entry counts none completed.
    let mut sweep = parent(IssueType::Plan, 0);
    for number in [2, 3] {
        let mut child = listed(number, "done");
        child.issue.state = "closed".to_owned();
        child.details.parent = Some(IssueNumber(1));
        sweep.same(child, &[]);
        assert_eq!(sweep.choices(), [], "before #{number} is the parent's");
        sweep.row(1).children.insert(key(number));
    }
    assert_eq!(sweep.choices(), done);
    // With no sub-issues nothing is complete.
    let mut none = listed(1, "implementing");
    none.issue.issue_type = Some(IssueType::Plan);
    assert_eq!(unchanged(none, &[]).choices(), []);
}

#[test]
fn a_value_waiting_for_an_approval_gives_the_pair() {
    for value in ["awaiting approval", "plan approved"] {
        let sweep = unchanged(listed(1, value), &[]);
        assert_eq!(
            sweep.choices(),
            [(1, Rule::Approval, Jobs::Pair)],
            "{value}"
        );
    }
}

#[test]
fn in_labels_mode_only_the_approval_pair_of_a_conflict_asks_for_anything() {
    let with_labels = |values: &[&str]| {
        let mut issue = listed(1, "implementing");
        issue.details.fields.clear();
        issue
            .issue
            .labels
            .extend(values.iter().map(|value| format!("state:{value}")));
        let mut sweep = unchanged(issue, &[]);
        let mut labels = state(StatusMode::Off);
        labels.source = FieldSource::Labels {
            label: "state:{option}".to_owned(),
        };
        sweep.settings.state = Some(labels);
        // `reconcile` stores a single label's value, and none for a conflict.
        if let ([value], Some(fields)) = (values, &mut sweep.row(1).row.tracker) {
            fields.msw_state = Some((*value).to_owned());
        }
        sweep.since = None;
        sweep.choices()
    };
    assert_eq!(
        with_labels(&["plan approved", "awaiting approval"]),
        [(1, Rule::Approval, Jobs::Pair)]
    );
    assert_eq!(with_labels(&["queued", "blocked"]), []);
    assert_eq!(with_labels(&["no such value"]), []);
    assert_eq!(
        with_labels(&["implementing"]),
        [(1, Rule::Updated, Jobs::Evaluate)]
    );
}

/// `count` unchanged issues in `implementing`, each with one blocker, read as `unread` leaves
/// them.
fn with_unread(count: u64, unread: fn(&mut Sweep, u64)) -> Sweep {
    let mut sweep = Sweep::new();
    for number in 1..=count {
        sweep.same(
            listed(number, "implementing"),
            &[dependency(REPO, 900, true), dependency(REPO, 901, false)],
        );
        unread(&mut sweep, number);
    }
    sweep
}

#[test]
fn ten_issues_with_unread_blockers_get_pairs_and_eleven_get_none() {
    let ways: [(&str, ChangeOf); 3] = [
        ("the issue is missing", |s, n| {
            s.blockers.remove(&IssueNumber(n));
        }),
        ("a blocker is missing", |s, n| {
            s.blockers.entry(IssueNumber(n)).or_default().pop();
        }),
        ("every blocker is missing", |s, n| {
            s.blockers.entry(IssueNumber(n)).or_default().clear();
        }),
    ];
    for (way, unread) in ways {
        let ten = with_unread(10, unread).compare();
        assert_eq!(ten.choices.len(), UNREAD_LIMIT, "{way}");
        assert!(
            ten.choices
                .iter()
                .all(|choice| choice.rule == Rule::Unread && choice.jobs == Jobs::Pair),
            "{way}"
        );
        assert_eq!((ten.unread, ten.over_limit), (10, false), "{way}");
        let eleven = with_unread(11, unread).compare();
        assert_eq!(eleven.choices, [], "{way}");
        assert_eq!((eleven.unread, eleven.over_limit), (11, true), "{way}");
    }
}

#[test]
fn an_unread_issue_another_rule_chose_is_outside_the_bound() {
    let mut sweep = with_unread(11, |s, n| {
        s.blockers.remove(&IssueNumber(n));
    });
    sweep.entry(3).issue.title = "Retitled".to_owned();
    let found = sweep.compare();
    assert_eq!((found.unread, found.over_limit), (11, false));
    assert_eq!(found.choices.len(), 11);
    assert_eq!(found.choices[2].rule, Rule::Changed);

    // Past the bound, an issue updated since still has its commands judged.
    let mut sweep = with_unread(12, |s, n| {
        s.blockers.remove(&IssueNumber(n));
    });
    let mut updated = listed(3, "implementing");
    updated.issue.updated_at = Some(LATER.to_owned());
    sweep.store(
        &updated,
        &[dependency(REPO, 900, true), dependency(REPO, 901, false)],
        0,
    );
    sweep.entry(3).issue.updated_at = Some(LATER.to_owned());
    let found = sweep.compare();
    assert!(found.over_limit);
    assert_eq!(sweep.choices(), [(3, Rule::Updated, Jobs::Evaluate)]);
}

#[test]
fn unread_blockers_are_judged_by_no_blocker_rule() {
    // The query gives one closed foreign blocker of two: neither the moved state nor the
    // unblocked value may be read from it.
    let mut sweep = unchanged(
        listed(1, "blocked"),
        &[dependency(OTHER_REPO, 5, true), dependency(REPO, 6, true)],
    );
    sweep
        .blockers
        .insert(IssueNumber(1), vec![dependency(OTHER_REPO, 5, false)]);
    assert_eq!(sweep.choices(), [(1, Rule::Unread, Jobs::Pair)]);
}

#[test]
fn a_shortfall_the_row_already_stores_is_judged_as_usual() {
    let mut sweep = Sweep::new();
    let shown = [dependency(REPO, 5, true)];
    sweep.store(&listed(1, "blocked"), &shown, 2);
    sweep.list(listed(1, "blocked"), &shown);
    sweep.entry(1).issue.blocked_by = 3;
    assert_eq!(sweep.compare(), Comparison::default());
    // The unlisted ones count as open, so a closed listed one unblocks nothing.
    sweep
        .blockers
        .insert(IssueNumber(1), vec![dependency(REPO, 5, false)]);
    assert_eq!(sweep.choices(), []);
}

#[test]
fn an_open_row_no_complete_listing_gives_gets_its_reconcile() {
    let mut sweep = Sweep::new();
    sweep.store(&listed(1, "implementing"), &[], 0);
    let mut closed = listed(2, "done");
    closed.issue.state = "closed".to_owned();
    sweep.store(&closed, &[], 0);
    assert_eq!(sweep.choices(), [(1, Rule::Unlisted, Jobs::Reconcile)]);
    sweep.complete = false;
    assert_eq!(sweep.choices(), [], "a listing failed");
}

#[test]
fn an_issue_updated_since_the_last_listing_gets_its_evaluate() {
    let updated = |time: &str| {
        let mut issue = listed(1, "implementing");
        issue.issue.updated_at = Some(time.to_owned());
        unchanged(issue, &[])
    };
    let evaluate = [(1, Rule::Updated, Jobs::Evaluate)];
    assert_eq!(updated(UPDATED).choices(), [], "before the time");
    assert_eq!(updated(SINCE).choices(), evaluate, "at the time");
    assert_eq!(updated(LATER).choices(), evaluate);
    let mut all = updated(UPDATED);
    all.since = None;
    assert_eq!(all.choices(), evaluate, "with no time");
    all.evaluates = false;
    assert_eq!(all.choices(), [], "a project that does not evaluate");
}

#[test]
fn a_project_without_a_state_gets_reconciles_alone() {
    let mut sweep = Sweep::new();
    sweep.settings.state = None;
    sweep.since = None;
    sweep.list(listed(1, "queued"), &[]);
    let foreign = [dependency(OTHER_REPO, 5, true)];
    sweep.same(listed(2, "implementing"), &foreign);
    sweep.same(listed(3, "implementing"), &foreign);
    sweep.same(listed(4, "awaiting approval"), &[]);
    // Rows of a project without the role hold no value.
    for number in [2, 3, 4] {
        if let Some(fields) = &mut sweep.row(number).row.tracker {
            fields.msw_state = None;
        }
    }
    sweep
        .blockers
        .insert(IssueNumber(2), vec![dependency(OTHER_REPO, 5, false)]);
    sweep.blockers.remove(&IssueNumber(3));
    assert_eq!(
        sweep.choices(),
        [
            (1, Rule::Changed, Jobs::Reconcile),
            (2, Rule::BlockerState, Jobs::Reconcile),
            (3, Rule::Unread, Jobs::Reconcile),
        ]
    );
}

#[test]
fn an_issue_the_plane_filed_takes_its_owner_from_its_parent() {
    let filed = || {
        let mut issue = listed(1, "implementing");
        issue.issue.author = Login(BEE.to_owned());
        issue.issue.author_is_bot = true;
        issue.details.parent = Some(IssueNumber(2));
        issue
    };
    let owned_by = |sweep: &mut Sweep, owner: &str| {
        if let Some(provenance) = &mut sweep.row(1).row.provenance {
            provenance.owner = Some(Login(owner.to_owned()));
        }
    };
    // Only the parent's number is known: the stored owner stands.
    let mut sweep = unchanged(filed(), &[]);
    owned_by(&mut sweep, "carol");
    assert_eq!(sweep.choices(), [], "a kept owner");
    // The parent's own entry names its author.
    let mut parent = listed(2, "implementing");
    parent.issue.labels.clear();
    sweep.list(parent.clone(), &[]);
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);
    owned_by(&mut sweep, "alice");
    assert_eq!(sweep.choices(), []);
    // A full parent row's owner goes before it.
    sweep.same(listed(2, "implementing"), &[]);
    if let Some(provenance) = &mut sweep.row(2).row.provenance {
        provenance.owner = Some(Login("dave".to_owned()));
    }
    let chosen: Vec<u64> = sweep.choices().iter().map(|choice| choice.0).collect();
    assert_eq!(chosen, [1, 2], "#2's own row differs too");
    owned_by(&mut sweep, "dave");
    let chosen: Vec<u64> = sweep.choices().iter().map(|choice| choice.0).collect();
    assert_eq!(chosen, [2]);

    // With no row, or with another parent, nothing tells the owner: the issue is planned.
    let mut sweep = unchanged(filed(), &[]);
    sweep.entry(1).details.parent = Some(IssueNumber(3));
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);
    sweep.rows.clear();
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);
}

// ---------------------------------------------------------------------------------------------
// The trusted label's setter.

/// What a sweep knows of who set the trusted label of one issue.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Setter {
    Trusted,
    Outsider,
    Unknown,
    /// The batch does not show it.
    Unread,
}

impl Setter {
    const UNTRUSTED: [Setter; 2] = [Setter::Outsider, Setter::Unknown];

    fn of(self, sweep: &mut Sweep, number: u64, label: &str) {
        match self {
            Setter::Trusted => sweep.set_by(number, label, Some(MAINTAINER)),
            Setter::Outsider => sweep.set_by(number, label, Some("mallory")),
            Setter::Unknown => sweep.set_by(number, label, None),
            Setter::Unread => {}
        }
    }
}

/// A sweep over `issue` alone with no row, its trusted label set as `setter` says.
fn unstored(issue: ListedIssue, setter: Setter) -> Sweep {
    let number = issue.issue.number.0;
    let mut sweep = Sweep::new();
    sweep.list(issue, &[]);
    sweep.setters.clear();
    setter.of(&mut sweep, number, LABEL);
    sweep
}

#[test]
fn the_labels_setter_decides_an_issue_with_no_row_and_its_author_does_not() {
    for author in [MAINTAINER, "mallory"] {
        for (setter, chosen, unread) in [
            (Setter::Trusted, true, 0),
            (Setter::Outsider, false, 0),
            (Setter::Unknown, false, 0),
            (Setter::Unread, false, 1),
        ] {
            let mut issue = listed(1, "implementing");
            issue.issue.author = Login(author.to_owned());
            let compared = unstored(issue, setter).compare();
            assert_eq!(
                compared.choices.len(),
                usize::from(chosen),
                "{author} {setter:?}"
            );
            assert_eq!(compared.unread_setters, unread, "{author} {setter:?}");
        }
    }
}

#[tokio::test]
async fn with_no_authors_the_setters_permission_decides_an_issue_with_no_row() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("stranger", None);
    for (setter, chosen) in [("writer", true), ("stranger", false)] {
        let mut sweep = Sweep::new();
        sweep.list(listed(1, "implementing"), &[]);
        sweep.setters.clear();
        sweep.set_by(1, LABEL, Some(setter));
        sweep.settings.trust.authors.clear();
        sweep.settings.permission = TrustPermission::Write;
        let rule = sweep.settings.rule(Some(TrackerRoles {
            source: source.shared(),
            project: ProjectId(PROJECT.to_owned()),
            tracker: record(PROJECT, &[(REPO, "main")], REPO).trackers()[0].clone(),
        }));
        assert!(rule.looks_up());
        sweep.roles = rule.roles_of(&[Login(setter.to_owned())]).await;
        let choices = sweep.choices();
        assert_eq!(
            choices.iter().any(|(issue, _, jobs)| *issue == 1
                && matches!(jobs, Jobs::Pair | Jobs::Reconcile)),
            chosen,
            "{setter}: {choices:?}"
        );
    }
}

#[test]
fn an_unread_setter_keeps_the_rows_answer() {
    let mut sweep = unchanged(listed(1, "implementing"), &[]);
    sweep.setters.clear();
    assert_eq!(sweep.compare(), Comparison::default(), "an admissible row");
    // Another change is still seen.
    sweep.entry(1).issue.title = "Renamed".to_owned();
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Pair)]);

    // An admitted row whose issue lost trust stays untrusted.
    let mut sweep = unchanged(listed(1, "implementing"), &[]);
    sweep.row(1).row.admitted = true;
    sweep.row(1).row.admissible = false;
    sweep.setters.clear();
    assert_eq!(
        sweep.compare(),
        Comparison::default(),
        "an inadmissible row"
    );

    // A row of a kind that is not work is never admissible, so it counts as trusted.
    let mut goal = listed(1, "none");
    goal.issue.issue_type = None;
    goal.issue.type_name = Some("Bug".to_owned());
    let mut sweep = unchanged(goal, &[]);
    assert!(!sweep.row(1).row.admissible);
    sweep.setters.clear();
    assert_eq!(sweep.compare(), Comparison::default(), "no work kind");
}

#[test]
fn a_known_untrusted_setter_changes_an_admissible_row() {
    for setter in Setter::UNTRUSTED {
        let mut sweep = unchanged(listed(1, "implementing"), &[]);
        sweep.setters.clear();
        setter.of(&mut sweep, 1, LABEL);
        assert_eq!(
            sweep.choices(),
            [(1, Rule::Changed, Jobs::Pair)],
            "{setter:?}"
        );
    }
}

#[test]
fn of_two_trusted_labels_one_trusted_setter_is_enough() {
    const SECOND: &str = "also-trusted";
    for (first, second, choices, unread) in [
        (Setter::Trusted, Setter::Unread, 1, 0),
        (Setter::Unread, Setter::Trusted, 1, 0),
        (Setter::Outsider, Setter::Trusted, 1, 0),
        (Setter::Unread, Setter::Outsider, 0, 1),
        (Setter::Outsider, Setter::Unread, 0, 1),
        (Setter::Outsider, Setter::Unknown, 0, 0),
    ] {
        let mut issue = listed(1, "implementing");
        issue.issue.labels.push(SECOND.to_owned());
        let mut sweep = unstored(issue, first);
        sweep.settings.trust.labels.push(SECOND.to_owned());
        second.of(&mut sweep, 1, SECOND);
        let compared = sweep.compare();
        assert_eq!(compared.choices.len(), choices, "{first:?} {second:?}");
        assert_eq!(compared.unread_setters, unread, "{first:?} {second:?}");
    }
}

#[test]
fn a_closed_issue_with_no_row_gets_its_reconcile_whatever_the_setter() {
    let mut issue = listed(1, "implementing");
    issue.issue.state = "closed".to_owned();
    issue.issue.closed_at = Some(UPDATED.to_owned());
    let sweep = unstored(issue, Setter::Unread);
    assert_eq!(sweep.choices(), [(1, Rule::Changed, Jobs::Reconcile)]);
    assert_eq!(sweep.compare().unread_setters, 0);
}

#[test]
fn a_plane_filed_child_of_an_unknown_parent_gets_the_pair_only_when_trusted() {
    for (setter, expected) in [
        (Setter::Trusted, vec![(1, Rule::Changed, Jobs::Pair)]),
        (Setter::Outsider, Vec::new()),
        (Setter::Unread, Vec::new()),
    ] {
        let mut child = listed(1, "implementing");
        child.issue.author = Login(BEE.to_owned());
        child.issue.author_is_bot = true;
        child.details.parent = Some(IssueNumber(9));
        assert_eq!(unstored(child, setter).choices(), expected, "{setter:?}");
    }
}
