//! The `evaluate` jobs' model without Postgres: the trigger reduction, merged causes, the
//! payload whose shallow merge gives `Entry::merge`, its decoding with the settle marker, the
//! completion's base, and the evaluator's fan-out, settle and outcome decisions, with approvals
//! after state-sync once switched on, and the retry an approval's failed artefact read asks for;
//! and the hand-off's reduction, with the pick-up write to `queued` and approvals off by default.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mintswarm_config::{
    AWAITING_APPROVAL, AWAITING_MERGE, Action, ActionTable, ActionTrust, BLOCKED, DONE,
    IMPLEMENTING, PLANNING, People, QUEUED, REQUIRED_OPTIONS, StateOption, StateSettings,
    StatusMode, Trust,
};
use mintswarm_core::approvals::trigger::{ApprovalCause, Sender, reduce as approvals_reduce};
use mintswarm_core::blob::{BlobStore, MemoryBlobs};
use mintswarm_core::facts::plane::plane_origin;
use mintswarm_core::item_dag::trigger::{PickUp, Target, reduce};
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::StateSync;
use mintswarm_core::state_sync::queue::{
    Entry, Evaluated, Evaluator, FactWriter, SETTLE, SettleNeed, completion, evaluate_key,
    settle_marker,
};
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::testing::handles::{tracker_key, tracking_handles};
use mintswarm_core::testing::tracker::{
    FakeCall, FakeMerge, FakeTracker, FakeTrackerError, FakeWrite,
};
use mintswarm_core::tracker::ReadFailure;
use mintswarm_core::watch::{
    AppendOutcome, Filter, MERGE_REFUSED_KIND, MemoryWatchLog, Normalised, PlaneEvents, Senders,
    WEBHOOK_KIND, WatchLog, appender, normalise, untrusted,
};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::StateCause;
use mintswarm_domain::field::{FieldChange, FieldError, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::hosting::{CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, MappingName, PrNumber, ProjectId, RevId, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{
    Artifact, ArtifactReads, AssignmentReason, Assignments, ChangedFile, CheckRun, CheckSuite,
    CodeOwners, Collaborators, CombinedStatus, Comment, CommentEdits, Comments, Cursor, Dependency,
    Direction, FieldHistory, Fields, Issue, IssueRead, IssueState, IssueType, Issues, LabelHistory,
    LabelSetter, LabelSetters, Link, LinkKind, Links, Login, ParentIssue, PullDetail, Reactions,
    RepoRole, RequestedReviewers, Review, ReviewThread, SetBy, Statuses, SubIssue, SubItem,
    TrackerBase,
};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::CheckRunState;
use mintswarm_proto::job::queue::Carry;
use mintswarm_proto::otlp::{self, Export};
use mintswarm_proto::watch::v1::{
    Actor, GitHubWebhook, IssueDependency, ItemKind, ItemRef, Subject, WatchEvent, WatchFilter,
    watch_event,
};
use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
use serde_json::{Map, Value, json};

const REPO: &str = "mintswarm/mintswarm";
const OTHER: &str = "someone/else";
const BOT: &str = "bee[bot]";
const MAINTAINER: &str = "maintainer";
const PEER: &str = "bee-keeper[bot]";
/// The keeper's login, whose own writes to `queued` plan nothing.
const KEEPER: &str = "Keeper[bot]";

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn settings() -> Settings {
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: vec![Login(PEER.to_owned())],
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(MAINTAINER.to_owned())],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: field_source(),
            status: StatusMode::Off,
            // `target_of` still writes `plan approved`, which is not required.
            options: REQUIRED_OPTIONS
                .iter()
                .chain(&[mintswarm_config::PLAN_APPROVED])
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        },
        actions: owner_rows(),
        commands_since: None,
        sources: Default::default(),
    }
}

fn owner_rows() -> ActionTable {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    ActionTable::default()
        .with(Action::ApprovePlan, owner.clone())
        .with(Action::ApproveDesign, owner.clone())
        .with(Action::ApproveDecomposition, owner)
}

fn dependency(repository: &str, number: u64, open: bool) -> Dependency {
    Dependency {
        repository: repository.to_owned(),
        number: IssueNumber(number),
        open,
    }
}

/// Seeds issue `number` with `value` and its listed blockers.
fn seed(fake: &FakeTracker, number: u64, open: bool, value: &str, blockers: &[(u64, bool)]) {
    let listed: Vec<Dependency> = blockers
        .iter()
        .map(|(blocker, open)| dependency(REPO, *blocker, *open))
        .collect();
    fake.add_issue(Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: if open { "open" } else { "closed" }.to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login(MAINTAINER.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: listed.len() as u64,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.set_dependencies(&IssueNumber(number), Direction::BlockedBy, listed);
    fake.put_field(&IssueNumber(number), field_source(), value);
}

#[derive(Clone, Copy)]
struct Side {
    repository: &'static str,
    number: u64,
}

fn side(repository: &'static str, number: u64) -> Side {
    Side { repository, number }
}

fn webhook_event(
    event: &str,
    action: &str,
    kind: ItemKind,
    subject: Side,
    dependency: Option<(Side, Side)>,
) -> WatchEvent {
    let item = |side: Side| ItemRef {
        repository: side.repository.to_owned(),
        number: side.number,
    };
    WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        subject: Some(Subject {
            repository: subject.repository.to_owned(),
            item_kind: kind.into(),
            number: subject.number,
            ..Subject::default()
        }),
        body: Some(watch_event::Body::GithubWebhook(GitHubWebhook {
            event: event.to_owned(),
            action: action.to_owned(),
            dependency: dependency.map(|(blocked, blocking)| IssueDependency {
                blocked: Some(item(blocked)),
                blocking: Some(item(blocking)),
            }),
            ..GitHubWebhook::default()
        })),
        ..WatchEvent::default()
    }
}

fn issues_event(action: &str, number: u64) -> WatchEvent {
    webhook_event("issues", action, ItemKind::Issue, side(REPO, number), None)
}

/// The `blocked_by_<change>` delivery of a link of `blocked` to `blocking`.
fn link_event(change: &str, blocked: u64, blocking: u64) -> WatchEvent {
    webhook_event(
        "issue_dependencies",
        &format!("blocked_by_{change}"),
        ItemKind::Issue,
        side(REPO, blocked),
        Some((side(REPO, blocked), side(REPO, blocking))),
    )
}

fn triggered(changes: &[(u64, BlockerChangeKind)]) -> Cause {
    Cause::Triggered {
        blocker_changes: changes
            .iter()
            .map(|(blocker, change)| BlockerChange {
                blocker: IssueNumber(*blocker),
                repository: REPO.to_owned(),
                change: *change,
            })
            .collect(),
    }
}

fn entry(cause: Cause, fan_out: bool) -> Entry {
    let mut entry = Entry::of(cause);
    entry.fan_out = fan_out;
    entry
}

/// The entries of `targets`, each with its number, leaving out the targets without one.
fn entries_of(targets: Vec<Target>) -> Vec<(IssueNumber, Entry)> {
    targets
        .into_iter()
        .filter_map(|target| Some((target.item.issue().clone(), target.entry?)))
        .collect()
}

/// State-sync's entries of `event` in [`REPO`], as a delivery with an empty raw payload and no
/// pick-up.
fn reduced(event: &WatchEvent) -> Vec<(IssueNumber, Entry)> {
    let delivery = Normalised {
        event: event.clone(),
        payload: b"{}".to_vec(),
    };
    entries_of(reduce(&delivery, REPO, None))
}

/// The pick-up's entries of `delivery` in [`REPO`] under `source`, with `keeper` the keeper.
fn pick_up(
    delivery: &Normalised,
    source: &FieldSource,
    keeper: &Login,
) -> Vec<(IssueNumber, Entry)> {
    entries_of(reduce(delivery, REPO, Some(PickUp { source, keeper })))
}

#[test]
fn issue_events_reduce_to_the_issue_marked_for_fan_out() {
    // The change the fan-out gives comes from the issue's state at fan-out time, not the action.
    let marked = true;
    let cases: Vec<(WatchEvent, Vec<(IssueNumber, Entry)>)> = vec![
        (
            issues_event("closed", 3),
            vec![(IssueNumber(3), entry(triggered(&[]), marked))],
        ),
        (
            issues_event("reopened", 3),
            vec![(IssueNumber(3), entry(triggered(&[]), marked))],
        ),
        (issues_event("labeled", 3), vec![]),
        (
            webhook_event(
                "issues",
                "closed",
                ItemKind::Issue,
                side("MintSwarm/MintSwarm", 3),
                None,
            ),
            vec![(IssueNumber(3), entry(triggered(&[]), marked))],
        ),
        (
            webhook_event("issues", "closed", ItemKind::Issue, side(OTHER, 3), None),
            vec![],
        ),
        (
            webhook_event(
                "issues",
                "closed",
                ItemKind::PullRequest,
                side(REPO, 3),
                None,
            ),
            vec![],
        ),
        (
            webhook_event(
                "issue_comment",
                "created",
                ItemKind::Issue,
                side(REPO, 3),
                None,
            ),
            vec![],
        ),
        (
            WatchEvent {
                kind: "other.kind".to_owned(),
                ..issues_event("closed", 3)
            },
            vec![],
        ),
    ];
    for (event, expected) in cases {
        assert_eq!(reduced(&event), expected, "{event:?}");
    }
}

#[test]
fn dependency_events_reduce_to_the_blocked_issue() {
    let added = BlockerChangeKind::Added;
    let removed = BlockerChangeKind::Removed;
    let link = |action: &str, blocked: Side, blocking: Side| {
        webhook_event(
            "issue_dependencies",
            action,
            ItemKind::Issue,
            blocked,
            Some((blocked, blocking)),
        )
    };
    let cases = vec![
        (
            link("blocked_by_added", side(REPO, 6), side(REPO, 3)),
            Some(added),
        ),
        (
            link("blocking_added", side(REPO, 6), side(REPO, 3)),
            Some(added),
        ),
        (
            link("blocked_by_removed", side(REPO, 6), side(REPO, 3)),
            Some(removed),
        ),
        (
            link("blocking_removed", side(REPO, 6), side(REPO, 3)),
            Some(removed),
        ),
        // A blocked issue in another repository is not this plane's.
        (link("blocking_added", side(OTHER, 6), side(REPO, 3)), None),
        (link("something_else", side(REPO, 6), side(REPO, 3)), None),
    ];
    for (event, change) in cases {
        let expected: Vec<(IssueNumber, Entry)> = change
            .map(|change| (IssueNumber(6), entry(triggered(&[(3, change)]), false)))
            .into_iter()
            .collect();
        assert_eq!(reduced(&event), expected, "{event:?}");
    }

    // A blocker in another repository is a change named with its own repository, so it is
    // never taken for `#3` here.
    for (action, change) in [("blocked_by_added", added), ("blocked_by_removed", removed)] {
        let event = link(action, side(REPO, 6), side(OTHER, 3));
        let cause = Cause::Triggered {
            blocker_changes: vec![BlockerChange {
                blocker: IssueNumber(3),
                repository: OTHER.to_owned(),
                change,
            }],
        };
        let expected = vec![(IssueNumber(6), entry(cause, false))];
        assert_eq!(reduced(&event), expected, "{event:?}");
    }

    // A blocking side without a repository is in this one.
    let event = link("blocked_by_added", side(REPO, 6), side("", 3));
    let expected = vec![(IssueNumber(6), entry(triggered(&[(3, added)]), false))];
    assert_eq!(reduced(&event), expected, "{event:?}");
}

#[test]
fn a_merge_removes_duplicate_changes() {
    let mut ours = entry(triggered(&[(3, BlockerChangeKind::Added)]), false);
    ours.repeat = true;
    let theirs = entry(
        triggered(&[
            (3, BlockerChangeKind::Added),
            (4, BlockerChangeKind::Removed),
        ]),
        true,
    );
    ours.merge(theirs);
    assert_eq!(
        ours.cause,
        Some(triggered(&[
            (3, BlockerChangeKind::Added),
            (4, BlockerChangeKind::Removed)
        ]))
    );
    assert!(ours.fan_out);
    assert!(!ours.repeat);

    let mut sweep = Entry::of(Cause::Sweep);
    sweep.merge(Entry::of(Cause::Sweep));
    assert_eq!(sweep.cause, Some(Cause::Sweep));
    sweep.merge(entry(triggered(&[]), false));
    assert_eq!(sweep.cause, Some(triggered(&[])));
    assert!(!sweep.repeat);
}

fn repeat(fan_out: bool) -> Entry {
    let mut entry = entry(triggered(&[]), fan_out);
    entry.repeat = true;
    entry
}

#[test]
fn a_repeat_merged_with_a_sweep_stays_a_repeat() {
    for (mut ours, theirs) in [
        (Entry::of(Cause::Sweep), repeat(false)),
        (repeat(false), Entry::of(Cause::Sweep)),
    ] {
        ours.merge(theirs);
        assert_eq!(ours.cause, Some(triggered(&[])));
        assert!(ours.repeat);
    }

    // A fresh trigger still absorbs the repeat.
    let mut ours = repeat(false);
    ours.merge(entry(triggered(&[(3, BlockerChangeKind::Added)]), false));
    assert!(!ours.repeat);
}

/// A fixed plane time, so the tests never read the clock.
fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn sender(login: &str) -> Sender {
    Sender {
        login: Login(login.to_owned()),
        is_bot: false,
        at: "2026-12-03T10:00:00Z".to_owned(),
    }
}

/// The payload a hand-off writes for `entry`; a settle repeat's is its marker, due now.
fn payload_of(entry: &Entry, hand_off: &str) -> Value {
    if entry.repeat {
        settle_marker(now(), entry.fan_out, entry.children)
    } else {
        entry.to_payload(hand_off)
    }
}

/// `ours` with every key of `theirs` set over it: the queue's shallow `payload || new`.
fn shallow(ours: &Value, theirs: &Value) -> Value {
    let mut out = ours.as_object().cloned().unwrap_or_default();
    for (key, value) in theirs.as_object().cloned().unwrap_or_default() {
        out.insert(key, value);
    }
    Value::Object(out)
}

/// `entry` with its blocker changes as a set, each repository in ASCII lower case, for a
/// comparison that ignores their order and spelling.
fn normal(entry: &Entry) -> (Entry, BTreeSet<(u64, String, String)>) {
    let mut entry = entry.clone();
    let mut changes = BTreeSet::new();
    if let Some(Cause::Triggered { blocker_changes }) = &mut entry.cause {
        for change in blocker_changes.drain(..) {
            changes.insert((
                change.blocker.0,
                change.repository.to_ascii_lowercase(),
                format!("{:?}", change.change),
            ));
        }
    }
    (entry, changes)
}

/// The entries the deliveries and the sweep give, and settle repeats.
fn hand_offs() -> Vec<Entry> {
    let other_change = Entry::triggered(vec![BlockerChange {
        blocker: IssueNumber(4),
        repository: "Someone/Else".to_owned(),
        change: BlockerChangeKind::Added,
    }]);
    let mut close_and_comment = entry(triggered(&[]), true);
    close_and_comment.merge(Entry::approvals(ApprovalCause::Triggered));
    vec![
        Entry::of(Cause::Sweep),
        entry(triggered(&[]), true),
        entry(triggered(&[(3, BlockerChangeKind::Added)]), false),
        entry(
            triggered(&[
                (3, BlockerChangeKind::Added),
                (5, BlockerChangeKind::Removed),
            ]),
            false,
        ),
        entry(triggered(&[(3, BlockerChangeKind::Closed)]), false),
        other_change,
        Entry::approvals(ApprovalCause::Triggered),
        Entry::approvals(ApprovalCause::Opened),
        Entry::labeled(sender("first")),
        Entry::labeled(sender("second")),
        Entry::pull(),
        Entry::swept(),
        Entry::children(),
        close_and_comment,
    ]
}

#[test]
fn the_sweeps_entry_is_the_sweep_cause_and_the_approvals_cause() {
    let swept = Entry::swept();
    assert_eq!(swept.cause, Some(Cause::Sweep));
    assert_eq!(swept.approvals, Some(ApprovalCause::Triggered));
    assert!(!swept.pull && !swept.fan_out && !swept.repeat && swept.label.is_none());
    let keys: Vec<String> = swept
        .to_payload("h")
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys, ["approvals_triggered", "sweep"]);
    // A triggered state-sync cause absorbs the sweep's, and the approvals cause stays.
    let mut merged = Entry::swept();
    merged.merge(Entry::triggered(Vec::new()));
    assert_eq!(
        merged.cause,
        Some(Cause::Triggered {
            blocker_changes: Vec::new()
        })
    );
    assert_eq!(merged.approvals, Some(ApprovalCause::Triggered));
}

#[test]
fn the_shallow_merge_of_payloads_decodes_as_entry_merge() {
    let seconds = hand_offs();
    let firsts: Vec<Entry> = seconds
        .iter()
        .cloned()
        .chain([repeat(false), repeat(true)])
        .collect();
    for first in &firsts {
        for second in &seconds {
            let mut expected = first.clone();
            expected.merge(second.clone());
            let merged = shallow(&payload_of(first, "a"), &payload_of(second, "b"));
            let decoded = Entry::from_payload(&merged, now());
            assert_eq!(decoded.aside, None);
            assert_eq!(
                normal(&decoded.entry),
                normal(&expected),
                "{first:?} then {second:?}"
            );
        }
    }
}

#[test]
fn a_repeat_with_a_mark_and_a_fresh_dependency_entry_fan_out_fresh() {
    let first = repeat(true);
    let second = entry(triggered(&[(3, BlockerChangeKind::Added)]), false);
    let merged = shallow(&payload_of(&first, "a"), &payload_of(&second, "b"));
    let decoded = Entry::from_payload(&merged, now()).entry;
    assert_eq!(
        decoded,
        entry(triggered(&[(3, BlockerChangeKind::Added)]), true)
    );
    assert!(!decoded.repeat);
}

#[test]
fn a_hand_off_payload_round_trips() {
    for entry in hand_offs() {
        let payload = entry.to_payload("h");
        assert_eq!(
            normal(&Entry::from_payload(&payload, now()).entry),
            normal(&entry)
        );
        let keys = payload.as_object().unwrap();
        assert!(keys.values().all(|value| value["id"] == "h"), "{payload}");
        assert!(!keys.contains_key("settle_fan_out"));
    }
    // A blocker change keeps the repository as given, and its key the lower-case one.
    let other = Entry::triggered(vec![BlockerChange {
        blocker: IssueNumber(4),
        repository: "Someone/Else".to_owned(),
        change: BlockerChangeKind::Added,
    }]);
    let payload = other.to_payload("h");
    assert_eq!(
        payload["blocker:someone/else#4:added"]["repository"],
        "Someone/Else"
    );
    assert_eq!(Entry::from_payload(&payload, now()).entry, other);
    assert_eq!(
        Entry::from_payload(&json!(null), now()).entry,
        Entry::none()
    );
}

#[test]
fn a_due_marker_gives_the_repeat_with_its_mark() {
    let past = now() - Duration::from_secs(1);
    for fan_out in [false, true] {
        let decoded = Entry::from_payload(&settle_marker(past, fan_out, false), now());
        assert_eq!(decoded.entry, repeat(fan_out));
        assert_eq!(decoded.aside, None);
    }
    // Due exactly now counts as due.
    assert_eq!(
        Entry::from_payload(&settle_marker(now(), false, false), now()).entry,
        repeat(false)
    );
}

#[test]
fn a_marker_not_yet_due_is_set_aside_with_its_mark() {
    let due = now() + Duration::from_secs(30);
    for fan_out in [false, true] {
        let marker = settle_marker(due, fan_out, false);
        let with_comment = shallow(
            &marker,
            &Entry::approvals(ApprovalCause::Triggered).to_payload("c"),
        );
        let decoded = Entry::from_payload(&with_comment, now());
        assert_eq!(decoded.entry, Entry::approvals(ApprovalCause::Triggered));
        assert!(!decoded.entry.fan_out, "the mark gives no fan-out yet");
        let aside = decoded.aside.expect("the marker is set aside");
        assert_eq!(aside.due, due);
        assert_eq!(aside.settle_fan_out, fan_out);
        assert_eq!(aside.payload(), marker, "it comes back unchanged");
        let (base, after) = completion(None, Some(&aside), now(), SETTLE);
        assert_eq!(base, marker);
        assert_eq!(after, Some(Duration::from_secs(30)));
    }
    // A sweep beside a marker not yet due is evaluated as a sweep.
    let with_sweep = shallow(
        &settle_marker(due, true, false),
        &Entry::of(Cause::Sweep).to_payload("s"),
    );
    let decoded = Entry::from_payload(&with_sweep, now());
    assert_eq!(decoded.entry, Entry::of(Cause::Sweep));
    assert!(decoded.aside.is_some());
}

#[test]
fn completion_sets_a_new_marker_after_a_fresh_evaluation_and_nothing_otherwise() {
    for fan_out_failed in [false, true] {
        let (base, after) = completion(
            Some(SettleNeed {
                fan_out_failed,
                children: false,
            }),
            None,
            now(),
            SETTLE,
        );
        assert_eq!(base, settle_marker(now() + SETTLE, fan_out_failed, false));
        assert_eq!(after, Some(SETTLE));
    }
    assert_eq!(
        completion(None, None, now(), SETTLE),
        (Value::Object(Map::new()), None)
    );
}

#[test]
fn a_cause_arriving_during_the_attempt_survives_the_carry() {
    let taken = entry(triggered(&[(3, BlockerChangeKind::Added)]), true).to_payload("a");
    let current = shallow(
        &taken,
        &Entry::approvals(ApprovalCause::Triggered).to_payload("b"),
    );
    let (base, _) = completion(
        Some(SettleNeed {
            fan_out_failed: false,
            children: false,
        }),
        None,
        now(),
        SETTLE,
    );
    let carried = Carry { taken, base }.payload(&current);
    // Before the marker is due, the run evaluates only the comment.
    let early = Entry::from_payload(&carried, now());
    assert_eq!(early.entry, Entry::approvals(ApprovalCause::Triggered));
    assert!(early.aside.is_some());
    // Once due, the repeat, without the delivery's blocker change or fan-out.
    let late = Entry::from_payload(&carried, now() + SETTLE).entry;
    let mut expected = repeat(false);
    expected.approvals = Some(ApprovalCause::Triggered);
    assert_eq!(late, expected);

    // A blocker change delivered again during the attempt is a new hand-off, so it stays.
    let taken = entry(triggered(&[(3, BlockerChangeKind::Added)]), false).to_payload("a");
    let current = shallow(
        &taken,
        &entry(triggered(&[(3, BlockerChangeKind::Added)]), false).to_payload("b"),
    );
    let carried = Carry {
        taken,
        base: settle_marker(now() + SETTLE, false, false),
    }
    .payload(&current);
    assert_eq!(
        Entry::from_payload(&carried, now()).entry,
        entry(triggered(&[(3, BlockerChangeKind::Added)]), false)
    );
}

/// A triggered entry with no blocker change, given by the deliveries `ids`.
fn delivered_by(ids: &[&str]) -> Entry {
    let mut entry = Entry::triggered(Vec::new());
    entry.deliveries = ids.iter().map(|id| (*id).to_owned()).collect();
    entry
}

/// The delivery ids `payload` decodes to, sorted.
fn ids_of(payload: &Value) -> Vec<String> {
    let mut ids = Entry::from_payload(payload, now()).entry.deliveries;
    ids.sort();
    ids
}

#[test]
fn the_delivery_ids_round_trip_one_key_each() {
    let one = delivered_by(&["d-1"]).to_payload("h");
    assert_eq!(one["delivery:d-1"], json!({ "id": "h" }));
    assert_eq!(
        Entry::from_payload(&one, now()).entry,
        delivered_by(&["d-1"])
    );
    let two = delivered_by(&["d-1", "d-2"]).to_payload("h");
    assert!(two.get("delivery:d-1").is_some() && two.get("delivery:d-2").is_some());
    assert_eq!(ids_of(&two), ["d-1", "d-2"]);
    assert!(
        Entry::none()
            .to_payload("h")
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_merge_unions_the_delivery_ids_and_keeps_a_repeated_one_once() {
    let mut merged = delivered_by(&["d-1"]);
    merged.merge(delivered_by(&["d-2"]));
    assert_eq!(merged.deliveries, ["d-1", "d-2"]);
    merged.merge(delivered_by(&["d-1"]));
    assert_eq!(merged.deliveries, ["d-1", "d-2"]);
    let mut swept = Entry::swept();
    swept.merge(Entry::none());
    assert!(swept.deliveries.is_empty());
}

#[test]
fn the_shallow_merge_of_two_deliveries_payloads_decodes_as_two_ids() {
    let merged = shallow(
        &delivered_by(&["d-1"]).to_payload("a"),
        &delivered_by(&["d-2"]).to_payload("b"),
    );
    assert_eq!(ids_of(&merged), ["d-1", "d-2"]);
    // A redelivery of the same id adds no second key.
    let again = shallow(
        &delivered_by(&["d-1"]).to_payload("a"),
        &delivered_by(&["d-1"]).to_payload("b"),
    );
    assert_eq!(ids_of(&again), ["d-1"]);
}

#[test]
fn the_carry_drops_the_delivery_ids_the_attempt_took() {
    let taken = delivered_by(&["d-1"]).to_payload("a");
    let current = shallow(&taken, &delivered_by(&["d-2"]).to_payload("b"));
    let carried = Carry {
        taken,
        base: Value::Object(Map::new()),
    }
    .payload(&current);
    assert_eq!(ids_of(&carried), ["d-2"]);
}

/// `delivery` with its X-GitHub-Delivery id set to `id`.
fn with_id(mut delivery: Normalised, id: &str) -> Normalised {
    if let Some(watch_event::Body::GithubWebhook(webhook)) = delivery.event.body.as_mut() {
        webhook.delivery = id.to_owned();
    }
    delivery
}

#[test]
fn the_hand_off_puts_the_delivery_id_on_state_sync_entries_only() {
    let on = hand_off(&labels_source()).with_approvals();
    let closed = with_id(
        Normalised {
            event: issues_event("closed", 7),
            payload: b"{}".to_vec(),
        },
        "d-1",
    );
    let entries = entries_of(on.reduce(&closed));
    assert!(!entries.is_empty());
    for (_, entry) in &entries {
        assert_eq!(entry.deliveries, ["d-1"], "{entry:?}");
    }
    // A comment gives an approvals entry only, which carries no id.
    let comment = with_id(
        Normalised {
            event: comment_event(7),
            payload: b"{}".to_vec(),
        },
        "d-2",
    );
    let entries = entries_of(on.reduce(&comment));
    assert_eq!(entries.len(), 1);
    assert!(entries[0].1.cause.is_none());
    assert!(entries[0].1.deliveries.is_empty());
    // A delivery without an id gives no id.
    let unnamed = Normalised {
        event: issues_event("closed", 7),
        payload: b"{}".to_vec(),
    };
    assert!(
        entries_of(on.reduce(&unnamed))
            .iter()
            .all(|(_, entry)| entry.deliveries.is_empty())
    );
}

#[test]
fn the_evaluate_key_names_the_project_and_number() {
    assert_eq!(
        evaluate_key(&ProjectId("p-1".into()), &IssueNumber(42)),
        "evaluate:p-1:42"
    );
}

/// An evaluator over `fake` and an in-memory blob store, whose lines are kept.
struct Rig<T> {
    fake: Arc<T>,
    blobs: Arc<MemoryBlobs>,
    evaluator: Evaluator<T, MemoryBlobs>,
    lines: Arc<Mutex<Vec<Value>>>,
}

fn rig<T>(fake: T) -> Rig<T>
where
    T: Issues
        + Links
        + Fields
        + Statuses
        + Comments
        + Collaborators
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + CodeOwners
        + RepoReads,
    T::Error: ReadFailure,
{
    let fake = Arc::new(fake);
    let blobs = Arc::new(MemoryBlobs::new());
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink_lines = Arc::clone(&lines);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        Arc::clone(&blobs),
        settings(),
    )
    .with_approvals()
    .with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    Rig {
        fake,
        blobs,
        evaluator,
        lines,
    }
}

impl<T> Rig<T> {
    /// State-sync's lines, in order.
    fn lines(&self) -> Vec<Value> {
        self.lines_where(|line| line["evaluator"] == "state_sync")
    }

    /// Approvals' lines, in order.
    fn approvals_lines(&self) -> Vec<Value> {
        self.lines_where(|line| line["evaluator"] == "approvals")
    }

    fn lines_where(&self, keep: impl Fn(&Value) -> bool) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| keep(line))
            .cloned()
            .collect()
    }

    /// Every line, both evaluators', in order.
    fn all_lines(&self) -> Vec<Value> {
        self.lines_where(|_| true)
    }
}

fn tracker() -> FakeTracker {
    FakeTracker::new(Login(BOT.to_owned()))
}

fn posts(writes: &[FakeWrite], number: u64) -> usize {
    writes
        .iter()
        .filter(|write| matches!(write, FakeWrite::PostComment { issue, .. } if issue.0 == number))
        .count()
}

/// The entry of `number` that `events` give through both reductions, merged in order, as the
/// hand-off merges them before planning.
fn delivered(events: &[WatchEvent], number: u64) -> Entry {
    let mut out = Entry::none();
    for event in events {
        for (issue, entry) in reduced(event)
            .into_iter()
            .chain(approvals_reduce(event, REPO, None))
        {
            if issue.0 == number {
                out.merge(entry);
            }
        }
    }
    out
}

#[tokio::test]
async fn two_deliveries_for_one_issue_make_one_evaluation() {
    let fake = tracker();
    seed(&fake, 7, true, PLANNING, &[(3, true), (4, true)]);
    let rig = rig(fake);
    let entry = delivered(&[link_event("added", 7, 3), link_event("added", 7, 4)], 7);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(7), &entry)
        .await
        .expect("the tracker is tracking");
    let lines = rig.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0]["causes"],
        json!([
            { "blocker": "#3", "change": "added" },
            { "blocker": "#4", "change": "added" },
        ])
    );
    assert_eq!(posts(&rig.fake.writes(), 7), 1);
    assert_eq!(
        evaluated,
        Evaluated {
            retry: false,
            fan_out: Vec::new(),
            settle: Some(SettleNeed {
                fan_out_failed: false,
                children: false,
            }),
            facts: Vec::new(),
        }
    );
}

#[tokio::test]
async fn a_close_fans_out_to_the_blocked_issues_in_the_repository() {
    let fake = tracker();
    seed(&fake, 3, false, DONE, &[]);
    seed(&fake, 5, true, BLOCKED, &[(3, false)]);
    fake.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(REPO, 5, true), dependency(OTHER, 8, true)],
    );
    let rig = rig(fake);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(3), &delivered(&[issues_event("closed", 3)], 3))
        .await
        .expect("the tracker is tracking");
    assert_eq!(
        evaluated.fan_out,
        vec![(
            IssueNumber(5),
            entry(triggered(&[(3, BlockerChangeKind::Closed)]), false)
        )]
    );
    assert!(!evaluated.retry);
    assert_eq!(
        evaluated.settle,
        Some(SettleNeed {
            fan_out_failed: false,
            children: false,
        })
    );
    assert_eq!(rig.lines()[0]["fan_out"], "done");
    // Approvals ran on the close too, after state-sync.
    assert_eq!(rig.approvals_lines().len(), 1);
}

#[tokio::test]
async fn a_repeat_or_a_sweep_needs_no_settle_repeat() {
    let fake = tracker();
    seed(&fake, 6, true, PLANNING, &[]);
    let rig = rig(fake);
    for entry in [repeat(false), Entry::of(Cause::Sweep)] {
        let evaluated = rig
            .evaluator
            .run(IssueNumber(6), &entry)
            .await
            .expect("the tracker is tracking");
        assert_eq!(evaluated.settle, None, "{entry:?}");
        assert!(!evaluated.retry);
    }
    let lines = rig.lines();
    assert_eq!(lines[0]["repeat"], true);
    assert_eq!(lines[1]["cause"], "sweep");
    // A pull request's cause runs no evaluator yet.
    let evaluated = rig
        .evaluator
        .run(IssueNumber(6), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert_eq!(evaluated.settle, None);
    assert_eq!(rig.all_lines().len(), 2);
}

#[tokio::test]
async fn a_deferred_or_failed_evaluation_is_tried_again() {
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[]);
    // The value moves on each of the evaluation's four reads.
    let moves = [DONE, BLOCKED, DONE, BLOCKED]
        .into_iter()
        .map(|name| Some(name.to_owned()))
        .collect();
    fake.script_field_changes(&IssueNumber(5), field_source(), moves);
    seed(&fake, 9, true, QUEUED, &[]);
    fake.unreadable(&IssueNumber(9));
    let rig = rig(fake);
    let deferred = rig
        .evaluator
        .run(
            IssueNumber(5),
            &delivered(&[link_event("removed", 5, 3)], 5),
        )
        .await
        .expect("the tracker is tracking");
    assert!(deferred.retry);
    assert_eq!(deferred.settle, None, "a deferral settles nothing");
    let failed = rig
        .evaluator
        .run(IssueNumber(9), &entry(triggered(&[]), false))
        .await
        .expect("the tracker is tracking");
    assert!(failed.retry);
    let outcomes: Vec<Value> = rig
        .lines()
        .into_iter()
        .map(|line| line["outcome"].clone())
        .collect();
    assert_eq!(outcomes, vec![json!("deferred"), json!("failed")]);
    assert!(rig.fake.writes().is_empty());
}

/// A fake whose first read of the issues an issue blocks fails; every other call, later
/// `Blocking` reads included, goes to the inner fake.
struct FailFirstBlocking {
    inner: FakeTracker,
    failed: AtomicUsize,
}

impl TrackerBase for FailFirstBlocking {
    type Error = FakeTrackerError;
}

impl Issues for FailFirstBlocking {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        self.inner.fetch_ready().await
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        self.inner.read_issue(issue, since).await
    }

    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, Self::Error> {
        self.inner.create_sub_item(parent, item).await
    }

    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        self.inner.set_issue_type(issue, kind).await
    }

    async fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: IssueState,
    ) -> Result<(), Self::Error> {
        self.inner.set_issue_state(issue, state).await
    }
}

impl LabelHistory for FailFirstBlocking {
    async fn read_label_setters(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, Self::Error> {
        self.inner.read_label_setters(issue, labels).await
    }
}

impl Links for FailFirstBlocking {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, Self::Error> {
        self.inner.read_links(issue).await
    }

    async fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> Result<(), Self::Error> {
        self.inner.link_sub_item(parent, child).await
    }

    async fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> Result<(), Self::Error> {
        self.inner.link_dependency(issue, blocker).await
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, Self::Error> {
        if direction == Direction::Blocking && self.failed.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(FakeTrackerError::Unreadable { issue });
        }
        self.inner.read_dependencies(issue, direction).await
    }

    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, Self::Error> {
        self.inner.read_sub_issues(issue).await
    }
}

impl Statuses for FailFirstBlocking {
    async fn read_status(&self, issue: IssueNumber) -> Result<Option<String>, Self::Error> {
        self.inner.read_status(issue).await
    }

    async fn set_status(&self, issue: IssueNumber, status: String) -> Result<(), Self::Error> {
        self.inner.set_status(issue, status).await
    }
}

impl Comments for FailFirstBlocking {
    async fn post_comment(&self, issue: IssueNumber, body: String) -> Result<Comment, Self::Error> {
        self.inner.post_comment(issue, body).await
    }
}

impl Collaborators for FailFirstBlocking {
    async fn read_permission(&self, login: Login) -> Result<RepoRole, Self::Error> {
        self.inner.read_permission(login).await
    }

    async fn read_parent(&self, issue: IssueNumber) -> Result<Option<ParentIssue>, Self::Error> {
        self.inner.read_parent(issue).await
    }
}

impl Fields for FailFirstBlocking {
    async fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        self.inner.read_field(issue, field).await
    }

    async fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        self.inner.set_field(issue, field, option).await
    }
}

impl Assignments for FailFirstBlocking {
    async fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        reason: AssignmentReason,
    ) -> Result<(), Self::Error> {
        self.inner.assign(issue, who, reason).await
    }

    async fn release(&self, issue: IssueNumber) -> Result<(), Self::Error> {
        self.inner.release(issue).await
    }

    async fn own_assignees(&self, issue: IssueNumber) -> Result<Vec<Login>, Self::Error> {
        self.inner.own_assignees(issue).await
    }

    async fn release_named(&self, issue: IssueNumber, who: Vec<Login>) -> Result<(), Self::Error> {
        self.inner.release_named(issue, who).await
    }
}

impl Reactions for FailFirstBlocking {
    async fn react_plus_one(&self, comment_id: u64) -> Result<(), Self::Error> {
        self.inner.react_plus_one(comment_id).await
    }
}

impl CommentEdits for FailFirstBlocking {
    async fn edit_comment(&self, comment_id: u64, body: String) -> Result<Comment, Self::Error> {
        self.inner.edit_comment(comment_id, body).await
    }

    async fn update_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
        body: String,
    ) -> Result<Artifact, Self::Error> {
        self.inner.update_artifact(issue, number, body).await
    }
}

impl FieldHistory for FailFirstBlocking {
    async fn read_field_history(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<Vec<FieldChange>, Self::Error> {
        self.inner.read_field_history(issue, field).await
    }
}

impl CodeOwners for FailFirstBlocking {
    async fn read_codeowners(&self, rev: RevId) -> Result<Option<CodeOwnersFile>, Self::Error> {
        self.inner.read_codeowners(rev).await
    }

    async fn read_changed_files(&self, pr: PrNumber) -> Result<Vec<ChangedFile>, Self::Error> {
        self.inner.read_changed_files(pr).await
    }
}

impl RepoReads for FailFirstBlocking {
    async fn branch_head(&self, branch: &BranchName) -> Result<RevId, RepoReadError> {
        self.inner.branch_head(branch).await
    }

    async fn default_branch(&self) -> Result<BranchName, RepoReadError> {
        self.inner.default_branch().await
    }

    async fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        self.inner.read_file(rev, path).await
    }
}

impl ArtifactReads for FailFirstBlocking {
    async fn read_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
    ) -> Result<Artifact, Self::Error> {
        self.inner.read_artifact(issue, number).await
    }
}

#[tokio::test]
async fn a_failed_fan_out_keeps_its_mark_for_the_settle_repeat() {
    let inner = tracker();
    seed(&inner, 3, false, DONE, &[]);
    seed(&inner, 5, true, BLOCKED, &[(3, false)]);
    inner.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(REPO, 5, true)],
    );
    let rig = rig(FailFirstBlocking {
        inner,
        failed: AtomicUsize::new(0),
    });
    let evaluated = rig
        .evaluator
        .run(IssueNumber(3), &delivered(&[issues_event("closed", 3)], 3))
        .await
        .expect("the tracker is tracking");
    assert!(evaluated.fan_out.is_empty());
    assert!(!evaluated.retry);
    assert_eq!(
        evaluated.settle,
        Some(SettleNeed {
            fan_out_failed: true,
            children: false,
        })
    );
    assert_eq!(rig.lines()[0]["fan_out"], "failed");

    // The repeat decodes with the mark, and its fan-out reads the blocked issues.
    let (base, _) = completion(evaluated.settle, None, now(), SETTLE);
    let repeat_entry = Entry::from_payload(&base, now() + SETTLE).entry;
    assert_eq!(repeat_entry, repeat(true));
    let again = rig
        .evaluator
        .run(IssueNumber(3), &repeat_entry)
        .await
        .expect("the tracker is tracking");
    assert_eq!(again.fan_out.len(), 1);
    assert_eq!(again.settle, None);
    assert_eq!(rig.lines()[1]["repeat"], true);
    assert_eq!(rig.lines()[1]["fan_out"], "done");
}

// The children mark.

#[test]
fn the_children_mark_merges_as_an_or_and_is_not_empty() {
    let children = Entry::children();
    assert_eq!(children.cause, Some(triggered(&[])));
    assert!(children.children && !children.fan_out && !children.repeat);
    assert!(!children.is_empty());
    let mut alone = Entry::none();
    alone.children = true;
    assert!(!alone.is_empty(), "the mark alone plans the number");
    let mut merged = entry(triggered(&[(3, BlockerChangeKind::Closed)]), true);
    merged.merge(Entry::children());
    assert!(merged.children && merged.fan_out);
    assert_eq!(
        merged.cause,
        Some(triggered(&[(3, BlockerChangeKind::Closed)]))
    );
    let mut kept = Entry::children();
    kept.merge(Entry::of(Cause::Sweep));
    assert!(kept.children);
    assert_eq!(
        Entry::children().to_payload("h")["children"],
        json!({ "id": "h" })
    );
}

#[test]
fn the_settle_repeat_keeps_the_children_mark() {
    let (base, after) = completion(
        Some(SettleNeed {
            fan_out_failed: false,
            children: true,
        }),
        None,
        now(),
        SETTLE,
    );
    assert_eq!(base, settle_marker(now() + SETTLE, false, true));
    assert_eq!(base["settle_children"], true);
    assert_eq!(after, Some(SETTLE));
    // Due: the repeat carries the mark.
    let due = Entry::from_payload(&base, now() + SETTLE).entry;
    let mut expected = repeat(false);
    expected.children = true;
    assert_eq!(due, expected);
    // Not yet due: the mark is set aside with the marker and comes back unchanged.
    let early = Entry::from_payload(&base, now());
    assert!(!early.entry.children, "the mark gives nothing yet");
    let aside = early.aside.expect("the marker is set aside");
    assert!(aside.settle_children && !aside.settle_fan_out);
    assert_eq!(aside.payload(), base);
    // A fresh trigger that overwrote the marker keeps the mark.
    let overwritten = shallow(&base, &entry(triggered(&[]), false).to_payload("f"));
    assert!(Entry::from_payload(&overwritten, now()).entry.children);
}

/// A tracker in [`REPO`], so a close or reopen updates the dependencies [`seed`] lists.
fn parent_tracker() -> FakeTracker {
    tracker().with_repository(REPO)
}

/// Seeds the plan `number` with `value` and `children` as its sub-issues, each linked back.
fn seed_parent(fake: &FakeTracker, number: u64, open: bool, value: &str, children: &[u64]) {
    seed(fake, number, open, value, &[]);
    let read = issue_of(fake, number);
    fake.add_issue(Issue {
        issue_type: Some(IssueType::Plan),
        sub_issues: children.len() as u64,
        state_reason: (!open).then(|| "completed".to_owned()),
        ..read
    });
    fake.set_links(
        &IssueNumber(number),
        children
            .iter()
            .map(|child| Link {
                kind: LinkKind::SubItem,
                number: *child,
            })
            .collect(),
    );
    for child in children {
        fake.set_links(
            &IssueNumber(*child),
            vec![Link {
                kind: LinkKind::Parent,
                number,
            }],
        );
    }
}

/// Seeds the child `number` with `value`, closed as completed when not `open`.
fn seed_child(fake: &FakeTracker, number: u64, open: bool, value: &str) {
    seed(fake, number, open, value, &[]);
    if !open {
        let read = issue_of(fake, number);
        fake.add_issue(Issue {
            state_reason: Some("completed".to_owned()),
            ..read
        });
    }
}

/// The fake's issue `number`, read without a cursor.
fn issue_of(fake: &FakeTracker, number: u64) -> Issue {
    block_on(fake.read_issue(IssueNumber(number), None))
        .unwrap()
        .issue
}

/// Polls `future` to its end on the current thread; the fake never waits.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let mut future = std::pin::pin!(future);
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the fake never waits"),
    }
}

/// The issue-state and value writes of `number`, in order, by name.
fn parent_writes(writes: &[FakeWrite], number: u64) -> Vec<String> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::SetIssueState { issue, state } if issue.0 == number => {
                Some(format!("{state:?}"))
            }
            FakeWrite::SetField { issue, option, .. } if issue.0 == number => {
                Some(option.clone().unwrap_or_default())
            }
            _ => None,
        })
        .collect()
}

const CLOSED_COMPLETED: &str = "Closed(Completed)";

#[tokio::test]
async fn a_childs_close_plans_its_parent_which_closes() {
    let fake = parent_tracker();
    seed_child(&fake, 8, false, IMPLEMENTING);
    seed_parent(&fake, 7, true, IMPLEMENTING, &[8]);
    let rig = rig(fake);
    let child = rig
        .evaluator
        .run(IssueNumber(8), &delivered(&[issues_event("closed", 8)], 8))
        .await
        .expect("the tracker is tracking");
    assert!(!child.retry);
    assert_eq!(child.fan_out, vec![(IssueNumber(7), Entry::children())]);
    let parent = rig
        .evaluator
        .run(IssueNumber(7), &Entry::children())
        .await
        .expect("the tracker is tracking");
    assert!(!parent.retry);
    assert_eq!(
        parent_writes(&rig.fake.writes(), 7),
        [CLOSED_COMPLETED, DONE]
    );
    let line = rig.lines().pop().unwrap();
    assert_eq!(line["issue_state"], "closed");
    assert_eq!(line["children"], json!({ "open": 0, "completed": 1 }));
    assert_eq!(line["fan_out_after"], "done");
    assert_eq!(
        parent.settle,
        Some(SettleNeed {
            fan_out_failed: false,
            children: true,
        })
    );
    // The settle repeat finds the parent closed and `done`, and writes nothing more.
    let (base, _) = completion(parent.settle, None, now(), SETTLE);
    let again = Entry::from_payload(&base, now() + SETTLE).entry;
    assert!(again.children);
    let writes = rig.fake.writes().len();
    let repeated = rig
        .evaluator
        .run(IssueNumber(7), &again)
        .await
        .expect("the tracker is tracking");
    assert!(!repeated.retry);
    assert_eq!(rig.fake.writes().len(), writes);
}

#[tokio::test]
async fn closing_the_parent_releases_the_issue_it_alone_blocks() {
    let fake = parent_tracker();
    seed_child(&fake, 8, false, IMPLEMENTING);
    seed_parent(&fake, 7, true, IMPLEMENTING, &[8]);
    seed(&fake, 9, true, BLOCKED, &[(7, true)]);
    fake.set_dependencies(
        &IssueNumber(7),
        Direction::Blocking,
        vec![dependency(REPO, 9, true)],
    );
    let rig = rig(fake);
    let child = rig
        .evaluator
        .run(IssueNumber(8), &delivered(&[issues_event("closed", 8)], 8))
        .await
        .expect("the tracker is tracking");
    let (parent_number, parent_entry) = child.fan_out[0].clone();
    let parent = rig
        .evaluator
        .run(parent_number, &parent_entry)
        .await
        .expect("the tracker is tracking");
    let released = entry(triggered(&[(7, BlockerChangeKind::Closed)]), false);
    assert_eq!(parent.fan_out, vec![(IssueNumber(9), released.clone())]);
    let blocked = rig
        .evaluator
        .run(IssueNumber(9), &released)
        .await
        .expect("the tracker is tracking");
    assert!(!blocked.retry);
    assert_eq!(
        rig.fake.field(&IssueNumber(9), &field_source()).as_deref(),
        Some(QUEUED)
    );
}

#[tokio::test]
async fn a_failed_done_write_after_the_close_finishes_on_retry() {
    let fake = parent_tracker();
    seed_child(&fake, 8, false, DONE);
    seed_parent(&fake, 7, true, IMPLEMENTING, &[8]);
    seed(&fake, 9, true, BLOCKED, &[(7, true)]);
    fake.set_dependencies(
        &IssueNumber(7),
        Direction::Blocking,
        vec![dependency(REPO, 9, true)],
    );
    fake.fail_next_field_write(&IssueNumber(7), FieldError::Transport("down".to_owned()));
    let rig = rig(fake);
    let first = rig
        .evaluator
        .run(IssueNumber(7), &Entry::children())
        .await
        .expect("the tracker is tracking");
    assert!(first.retry);
    assert!(
        first.fan_out.is_empty(),
        "a failed attempt fans out nothing"
    );
    assert_eq!(parent_writes(&rig.fake.writes(), 7), [CLOSED_COMPLETED]);
    assert_eq!(rig.lines()[0]["outcome"], "failed");

    // The queue retries the same entry: the parent reads closed, and `done` is written.
    let retried = rig
        .evaluator
        .run(IssueNumber(7), &Entry::children())
        .await
        .expect("the tracker is tracking");
    assert!(!retried.retry);
    assert_eq!(
        parent_writes(&rig.fake.writes(), 7),
        [CLOSED_COMPLETED, DONE]
    );
    assert_eq!(
        retried.fan_out,
        vec![(
            IssueNumber(9),
            entry(triggered(&[(7, BlockerChangeKind::Closed)]), false)
        )]
    );
    assert_eq!(rig.lines()[1]["fan_out_after"], "done");
}

#[tokio::test]
async fn a_reopened_child_plans_its_closed_parent_which_reopens() {
    let fake = parent_tracker();
    seed_child(&fake, 8, true, DONE);
    seed_parent(&fake, 7, false, DONE, &[8]);
    let rig = rig(fake);
    let child = rig
        .evaluator
        .run(
            IssueNumber(8),
            &delivered(&[issues_event("reopened", 8)], 8),
        )
        .await
        .expect("the tracker is tracking");
    assert_eq!(child.fan_out, vec![(IssueNumber(7), Entry::children())]);
    let parent = rig
        .evaluator
        .run(IssueNumber(7), &Entry::children())
        .await
        .expect("the tracker is tracking");
    assert!(!parent.retry);
    assert_eq!(parent_writes(&rig.fake.writes(), 7), [IMPLEMENTING, "Open"]);
    assert_eq!(issue_of(&rig.fake, 7).state, "open");
    assert_eq!(rig.lines().pop().unwrap()["issue_state"], "reopened");
    // The reopen's own delivery finds an active value and leaves it.
    let writes = rig.fake.writes().len();
    rig.evaluator
        .run(
            IssueNumber(7),
            &delivered(&[issues_event("reopened", 7)], 7),
        )
        .await
        .expect("the tracker is tracking");
    assert_eq!(rig.fake.writes().len(), writes);
    assert_eq!(
        rig.fake.field(&IssueNumber(7), &field_source()).as_deref(),
        Some(IMPLEMENTING)
    );
}

/// The plan's body on every issue with a plan package.
const PLAN_BODY: &str = "# Main\n";
/// The sha256 of [`PLAN_BODY`], which every plan package binds.
const SHA: &str = "3f81d490fecff0e6614b0e887b18b80cca52a9c51b6ddbb8557d4d416fabc909";
/// The plan's artefact number on every issue.
const PLAN_ARTIFACT: u64 = 2;

/// A comment on `number`, by `login`, at `minute`.
fn comment_on(id: u64, number: u64, login: &str, minute: u32, body: &str) -> Comment {
    let time = format!("2026-11-24T10:{minute:02}:00Z");
    Comment {
        id,
        author: Login(login.to_owned()),
        author_is_bot: login.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: time.clone(),
        updated_at: time,
        url: format!("https://github.com/{REPO}/issues/{number}#issuecomment-{id}"),
    }
}

/// The plane's plan package on `number`, listing the plan and, after it, `more`.
fn listed_package(id: u64, number: u64, more: &[(ArtefactKind, &str, u64)]) -> Comment {
    let mut entries = vec![BindingEntry {
        kind: ArtefactKind::Plan,
        sha256: SHA.to_owned(),
        number: PLAN_ARTIFACT,
    }];
    entries.extend(more.iter().map(|(kind, sha256, number)| BindingEntry {
        kind: *kind,
        sha256: (*sha256).to_owned(),
        number: *number,
    }));
    let body = format!(
        "{}\n{}\n{}Please approve.",
        PackageKind::Plan.marker(),
        PackageKind::Plan.digest_line(SHA),
        binding_list(&entries)
    );
    comment_on(id, number, BOT, 0, &body)
}

/// The plane's plan package on `number`, listing the plan alone.
fn plan_package(id: u64, number: u64) -> Comment {
    listed_package(id, number, &[])
}

/// Seeds the plan artefact on `number`, which every plan package lists.
fn add_plan(fake: &FakeTracker, number: u64) {
    fake.add_artifact(
        &IssueNumber(number),
        PLAN_ARTIFACT,
        Artifact {
            name: "Plan".to_owned(),
            body: PLAN_BODY.to_owned(),
        },
    );
}

/// A person's comment delivery on issue `number`.
fn comment_event(number: u64) -> WatchEvent {
    webhook_event(
        "issue_comment",
        "created",
        ItemKind::Issue,
        side(REPO, number),
        None,
    )
}

#[tokio::test]
async fn state_sync_runs_before_approvals_for_one_number() {
    let fake = tracker();
    seed(&fake, 4, false, AWAITING_APPROVAL, &[]);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.add_comment(&IssueNumber(4), plan_package(10, 4));
    fake.add_comment(&IssueNumber(4), comment_on(11, 4, MAINTAINER, 5, "approve"));
    let rig = rig(fake);
    let entry = delivered(&[issues_event("closed", 4), comment_event(4)], 4);
    rig.evaluator
        .run(IssueNumber(4), &entry)
        .await
        .expect("the tracker is tracking");

    let lines: Vec<Value> = rig
        .all_lines()
        .into_iter()
        .filter(|line| line["issue"] == 4)
        .collect();
    let evaluators: Vec<&Value> = lines.iter().map(|line| &line["evaluator"]).collect();
    assert_eq!(evaluators, ["state_sync", "approvals"]);
    assert_eq!(lines[0]["value_after"], DONE);
    assert_eq!(lines[1]["cause"], "triggered");
    // The issue is closed, so approvals judge nothing and write nothing.
    assert_eq!(lines[1]["outcome"], "skipped");
    assert_eq!(lines[1]["detail"], "the issue is closed");
    assert_eq!(lines[1]["wrote"], json!([]));
    assert_eq!(posts(&rig.fake.writes(), 4), 0);
}

#[tokio::test]
async fn an_awaiting_issue_with_an_approve_writes_its_decision() {
    let fake = tracker();
    seed(&fake, 4, true, AWAITING_APPROVAL, &[]);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.add_comment(&IssueNumber(4), plan_package(10, 4));
    add_plan(&fake, 4);
    fake.add_comment(&IssueNumber(4), comment_on(11, 4, MAINTAINER, 5, "approve"));
    let rig = rig(fake);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(4), &delivered(&[comment_event(4)], 4))
        .await
        .expect("the tracker is tracking");
    assert_eq!(evaluated.settle, None, "approvals alone settle nothing");

    assert!(rig.lines().is_empty());
    let lines = rig.approvals_lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["state"], AWAITING_APPROVAL);
    assert_eq!(lines[0]["package"], plan_package(10, 4).url);
    assert_eq!(lines[0]["judged"][0]["verdict"], "approve");
    // Status is off, and the fake has no own logins, so nothing is released; the package has
    // no Mode line, so no shadow line or artefact is written.
    let writes = rig.fake.writes();
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert_eq!(writes[0], FakeWrite::React { comment: 11 });
    assert!(
        matches!(&writes[1], FakeWrite::PostComment { issue, body }
            if issue.0 == 4 && body.starts_with("<!-- mintswarm: plan approved -->")),
        "{writes:?}"
    );
    assert_eq!(
        writes[2],
        FakeWrite::SetField {
            issue: IssueNumber(4),
            field: field_source(),
            option: Some(mintswarm_config::PLAN_APPROVED.to_owned()),
        }
    );
    assert_eq!(lines[0]["release_called"], true);
    assert_eq!(
        lines[0]["wrote"],
        json!(["store", "react", "record", "value"])
    );
    assert_eq!(lines[0]["retry"], false);
    assert_eq!(lines[0]["outcome"], "judged");
}

#[tokio::test]
async fn a_deferred_entry_with_an_approvals_cause_is_still_judged() {
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[]);
    // State-sync's four reads see the value move twice; the approvals step's read then finds
    // it at rest at `queued`.
    let moves = [DONE, BLOCKED, DONE, QUEUED, QUEUED]
        .into_iter()
        .map(|name| Some(name.to_owned()))
        .collect();
    fake.script_field_changes(&IssueNumber(5), field_source(), moves);
    let rig = rig(fake);
    let entry = delivered(&[link_event("removed", 5, 3), comment_event(5)], 5);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(5), &entry)
        .await
        .expect("the tracker is tracking");
    assert!(evaluated.retry);

    let outcomes: Vec<Value> = rig
        .lines()
        .into_iter()
        .map(|line| line["outcome"].clone())
        .collect();
    assert_eq!(outcomes, vec![json!("deferred")]);
    let approvals = rig.approvals_lines();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0]["issue"], 5);
    assert_eq!(approvals[0]["state"], QUEUED);
    assert!(rig.fake.writes().is_empty());
}

#[tokio::test]
async fn the_owner_and_role_are_read_only_for_an_approve() {
    let fake = tracker();
    seed(&fake, 2, true, PLANNING, &[]);
    seed(&fake, 9, true, AWAITING_APPROVAL, &[]);
    // `#9` was filed by a bot, so its owner is its person-filed parent's author.
    fake.add_issue(Issue {
        number: IssueNumber(9),
        title: "Issue 9".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login("helper[bot]".to_owned()),
        author_is_bot: true,
        url: format!("https://github.com/{REPO}/issues/9"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.put_label_setter(
        &IssueNumber(9),
        "mintswarm",
        SetBy::Known(LabelSetter {
            login: Login(MAINTAINER.to_owned()),
            bot: false,
        }),
    );
    fake.set_links(
        &IssueNumber(9),
        vec![Link {
            kind: LinkKind::Parent,
            number: 2,
        }],
    );
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.add_comment(&IssueNumber(9), plan_package(10, 9));
    add_plan(&fake, 9);
    fake.add_comment(&IssueNumber(9), comment_on(11, 9, MAINTAINER, 5, "help"));
    let rig = rig(fake);
    let entry = delivered(&[comment_event(9)], 9);
    rig.evaluator
        .run(IssueNumber(9), &entry)
        .await
        .expect("the tracker is tracking");
    assert_eq!(rig.approvals_lines()[0]["judged"][0]["verdict"], "help");
    assert_eq!(rig.approvals_lines()[0]["wrote"], json!(["answer"]));
    assert_eq!(rig.fake.permission_reads(), 0);
    assert_eq!(rig.fake.parent_reads(), 0);

    rig.fake
        .add_comment(&IssueNumber(9), comment_on(12, 9, MAINTAINER, 6, "approve"));
    rig.evaluator
        .run(IssueNumber(9), &entry)
        .await
        .expect("the tracker is tracking");
    let lines = rig.approvals_lines();
    // The help is answered, so only the approve is judged again.
    assert_eq!(lines[1]["judged"].as_array().map(Vec::len), Some(1));
    assert_eq!(lines[1]["judged"][0]["verdict"], "approve");
    assert_eq!(lines[1]["outcome"], "judged");
    assert_eq!(rig.fake.permission_reads(), 1);
    assert_eq!(rig.fake.parent_reads(), 1);
}

#[test]
fn self_logins_are_the_bot_then_its_peers() {
    assert_eq!(
        settings().self_logins(),
        [Login(BOT.to_owned()), Login(PEER.to_owned())]
    );
}

#[tokio::test]
async fn a_failed_artefact_read_retries_the_evaluation() {
    let fake = tracker();
    seed(&fake, 4, true, AWAITING_APPROVAL, &[]);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.add_comment(&IssueNumber(4), plan_package(10, 4));
    add_plan(&fake, 4);
    fake.add_comment(&IssueNumber(4), comment_on(11, 4, MAINTAINER, 5, "approve"));
    fake.fail_artifact_reads(&IssueNumber(4), PLAN_ARTIFACT);
    let rig = rig(fake);
    let entry = delivered(&[comment_event(4)], 4);

    let evaluated = rig
        .evaluator
        .run(IssueNumber(4), &entry)
        .await
        .expect("the tracker is tracking");
    assert!(evaluated.retry);
    let lines = rig.approvals_lines();
    assert_eq!(lines[0]["outcome"], "failed", "{}", lines[0]);
    assert_eq!(lines[0]["retry"], true);
    assert_eq!(lines[0]["wrote"], json!([]));
    assert!(rig.fake.writes().is_empty(), "{:?}", rig.fake.writes());
    assert!(!rig.blobs.contains(SHA).await.unwrap());

    rig.fake
        .serve_artifact_reads(&IssueNumber(4), PLAN_ARTIFACT);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(4), &entry)
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry);
    let lines = rig.approvals_lines();
    assert_eq!(lines[1]["outcome"], "judged", "{}", lines[1]);
    assert_eq!(lines[1]["retry"], false);
    assert!(rig.fake.writes().iter().any(|write| matches!(write,
        FakeWrite::PostComment { body, .. } if body.starts_with("<!-- mintswarm: plan approved -->"))));
    assert!(rig.blobs.contains(SHA).await.unwrap());
}

#[tokio::test]
async fn a_failed_answer_is_posted_once_by_the_second_evaluation() {
    let fake = tracker();
    seed(&fake, 4, true, AWAITING_APPROVAL, &[]);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.add_comment(&IssueNumber(4), plan_package(10, 4));
    fake.add_comment(&IssueNumber(4), comment_on(11, 4, MAINTAINER, 5, "help"));
    fake.fail_next_call(FakeCall::PostComment);
    let rig = rig(fake);
    let entry = delivered(&[comment_event(4)], 4);
    assert!(
        rig.evaluator
            .run(IssueNumber(4), &entry)
            .await
            .expect("the tracker is tracking")
            .retry
    );
    assert_eq!(posts(&rig.fake.writes(), 4), 0);
    for _ in 0..2 {
        assert!(
            !rig.evaluator
                .run(IssueNumber(4), &entry)
                .await
                .expect("the tracker is tracking")
                .retry
        );
        assert_eq!(posts(&rig.fake.writes(), 4), 1);
    }
}

#[tokio::test]
async fn a_listed_number_with_no_artefact_is_answered() {
    let fake = tracker();
    seed(&fake, 4, true, AWAITING_APPROVAL, &[]);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    let missing = "d".repeat(64);
    fake.add_comment(
        &IssueNumber(4),
        listed_package(10, 4, &[(ArtefactKind::Analysis, &missing, 9)]),
    );
    add_plan(&fake, 4);
    fake.add_comment(&IssueNumber(4), comment_on(11, 4, MAINTAINER, 5, "approve"));
    let rig = rig(fake);

    let evaluated = rig
        .evaluator
        .run(IssueNumber(4), &delivered(&[comment_event(4)], 4))
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry);
    let lines = rig.approvals_lines();
    assert_eq!(lines[0]["retry"], false);
    assert_eq!(lines[0]["judged"][0]["verdict"], "refused");
    assert_eq!(lines[0]["judged"][0]["check"], 12);
    assert_eq!(lines[0]["wrote"], json!(["answer"]));
    let writes = rig.fake.writes();
    let [FakeWrite::PostComment { body, .. }] = &writes[..] else {
        panic!("one answer and nothing else: {writes:?}");
    };
    assert!(body.starts_with("<!-- mintswarm: answer 11 -->"), "{body}");
    assert!(
        body.contains("analysis") && body.contains("artefact 9"),
        "{body}"
    );
}

/// A delivery on issue `number` in [`REPO`] of `issues` `action`, by `actor`, with the raw
/// `payload` and the normalised `label` detail, if any.
fn normalised(
    action: &str,
    number: u64,
    actor: &str,
    payload: Value,
    label: Option<&str>,
) -> Normalised {
    let mut event = issues_event(action, number);
    event.actor = Some(Actor {
        login: actor.to_owned(),
        ..Actor::default()
    });
    if let (Some(watch_event::Body::GithubWebhook(webhook)), Some(label)) =
        (event.body.as_mut(), label)
    {
        webhook.detail.insert("label".to_owned(), untrusted(label));
    }
    Normalised {
        event,
        payload: serde_json::to_vec(&payload).unwrap(),
    }
}

/// The raw payload of a `field_added` delivery that sets the field `field` to `option`.
fn field_added(field: &str, option: &str) -> Value {
    json!({
        "action": "field_added",
        "issue_field": { "field_type": "single_select", "id": 1, "name": field },
        "issue_field_value": { "id": 2, "option": { "id": 3, "name": option }, "value_id": 3 },
    })
}

fn labels_source() -> FieldSource {
    FieldSource::Labels {
        label: "msw-state:{option}".to_owned(),
    }
}

fn picked(delivery: &Normalised, source: &FieldSource) -> Vec<(IssueNumber, Entry)> {
    pick_up(delivery, source, &Login(KEEPER.to_owned()))
}

#[test]
fn a_field_write_to_queued_by_anyone_but_the_keeper_is_picked_up() {
    let queued = field_added("msw-state", QUEUED);
    assert_eq!(
        picked(
            &normalised("field_added", 5, BOT, queued.clone(), None),
            &field_source()
        ),
        [(IssueNumber(5), Entry::triggered(Vec::new()))]
    );
    // The field's name is compared ASCII case-insensitively, as GitHub compares it.
    assert_eq!(
        picked(
            &normalised(
                "field_added",
                5,
                MAINTAINER,
                field_added("MSW-State", QUEUED),
                None
            ),
            &field_source()
        ),
        [(IssueNumber(5), Entry::triggered(Vec::new()))]
    );
    // The keeper's own write, in any case, gives nothing.
    for keeper in [KEEPER, "keeper[BOT]"] {
        assert!(
            picked(
                &normalised("field_added", 5, keeper, queued.clone(), None),
                &field_source()
            )
            .is_empty()
        );
    }
}

/// The recorded `issues` `field_added` delivery `tests/fixtures/webhooks/issues.field_added.json`:
/// `mintswarm-dev[bot]` replacing #512's `msw-state` value `implementing` with `queued`. GitHub
/// sends a replacement as `field_added` too, with the old value under `changes`.
fn recorded_field_added() -> Value {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks/issues.field_added.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("the fixture is JSON")
}

/// `payload` as an `issues` delivery through the webhook normaliser.
fn through_the_normaliser(payload: &Value) -> Normalised {
    let senders = Senders::new(&Trust::default(), vec![Login(KEEPER.to_owned())]);
    normalise(
        "00000000-0000-4000-8000-000000000001",
        "issues",
        serde_json::to_vec(payload).expect("a JSON value serialises"),
        &senders,
    )
    .expect("the delivery normalises")
}

#[test]
fn a_recorded_field_write_to_queued_is_picked_up() {
    let recorded = recorded_field_added();
    assert_eq!(recorded["action"], "field_added");
    assert_eq!(
        recorded["changes"]["issue_field_value"]["from"]["option"]["name"],
        "implementing"
    );
    let source = field_source();
    let keeper = Login(KEEPER.to_owned());
    let want = [(IssueNumber(512), Entry::triggered(Vec::new()))];
    // A replacement of the value the issue held.
    assert_eq!(
        pick_up(&through_the_normaliser(&recorded), &source, &keeper),
        want
    );
    // A first value, with no `changes`.
    let mut first = recorded.clone();
    first.as_object_mut().expect("an object").remove("changes");
    assert_eq!(
        pick_up(&through_the_normaliser(&first), &source, &keeper),
        want
    );
    // The same write to another option, or by the keeper, gives nothing.
    let mut other = recorded.clone();
    other["issue_field_value"]["option"]["name"] = json!(BLOCKED);
    assert!(pick_up(&through_the_normaliser(&other), &source, &keeper).is_empty());
    let mut own = recorded;
    own["sender"]["login"] = json!(KEEPER);
    assert!(pick_up(&through_the_normaliser(&own), &source, &keeper).is_empty());
}

#[test]
fn another_field_option_or_action_is_not_picked_up() {
    for (action, payload) in [
        ("field_added", field_added("msw-state", BLOCKED)),
        ("field_added", field_added("effort", QUEUED)),
        ("field_removed", field_added("msw-state", QUEUED)),
        ("field_added", json!({ "action": "field_added" })),
    ] {
        assert!(
            picked(
                &normalised(action, 5, BOT, payload.clone(), None),
                &field_source()
            )
            .is_empty(),
            "{action} {payload}"
        );
    }
    // Another repository gives nothing.
    let mut elsewhere = normalised(
        "field_added",
        5,
        BOT,
        field_added("msw-state", QUEUED),
        None,
    );
    if let Some(subject) = elsewhere.event.subject.as_mut() {
        subject.repository = OTHER.to_owned();
    }
    assert!(picked(&elsewhere, &field_source()).is_empty());
    // In labels mode a field write is not the state's.
    assert!(
        picked(
            &normalised(
                "field_added",
                5,
                BOT,
                field_added("msw-state", QUEUED),
                None
            ),
            &labels_source()
        )
        .is_empty()
    );
}

#[test]
fn a_queued_label_is_picked_up_in_labels_mode() {
    let labeled = |label: &str, actor: &str| {
        picked(
            &normalised("labeled", 6, actor, json!({}), Some(label)),
            &labels_source(),
        )
    };
    assert_eq!(
        labeled("msw-state:queued", BOT),
        [(IssueNumber(6), Entry::triggered(Vec::new()))]
    );
    assert_eq!(
        labeled("MSW-State:Queued", BOT),
        [(IssueNumber(6), Entry::triggered(Vec::new()))]
    );
    assert!(labeled("msw-state:blocked", BOT).is_empty());
    assert!(labeled("msw-state:queued", KEEPER).is_empty());
    assert!(
        picked(
            &normalised("unlabeled", 6, BOT, json!({}), Some("msw-state:queued")),
            &labels_source()
        )
        .is_empty()
    );
}

/// A queue whose pool never connects: [`StateSync::reduce`] makes no queue call.
fn idle_queue() -> PgJobQueue {
    let manager =
        deadpool_postgres::Manager::new(tokio_postgres::Config::new(), tokio_postgres::NoTls);
    PgJobQueue::new(deadpool_postgres::Pool::builder(manager).build().unwrap())
}

fn hand_off(source: &FieldSource) -> StateSync {
    StateSync::new(
        idle_queue(),
        ProjectId("p".to_owned()),
        REPO.to_owned(),
        source,
        Login(KEEPER.to_owned()),
    )
}

#[test]
fn approvals_are_off_until_switched_on() {
    let label = normalised(
        "labeled",
        7,
        MAINTAINER,
        json!({}),
        Some("msw-state:plan approved"),
    );
    let comment = Normalised {
        event: comment_event(7),
        payload: b"{}".to_vec(),
    };
    let off = hand_off(&labels_source());
    assert!(entries_of(off.reduce(&label)).is_empty());
    assert!(entries_of(off.reduce(&comment)).is_empty());
    let on = hand_off(&labels_source()).with_approvals();
    assert_eq!(entries_of(on.reduce(&label)).len(), 1);
    assert_eq!(entries_of(on.reduce(&comment)).len(), 1);
    // State-sync's own reductions run either way.
    let closed = Normalised {
        event: issues_event("closed", 7),
        payload: b"{}".to_vec(),
    };
    assert_eq!(entries_of(off.reduce(&closed)), reduced(&closed.event));
    let queued = normalised(
        "field_added",
        7,
        BOT,
        field_added("msw-state", QUEUED),
        None,
    );
    assert_eq!(
        entries_of(hand_off(&field_source()).reduce(&queued)),
        [(IssueNumber(7), Entry::triggered(Vec::new()))]
    );
}

/// A source tracker's locator, which the record never lets be the decision tracker's.
const SOURCE: &str = "up/widgets";

/// [`normalised`]'s delivery, its subject moved to `repository`.
fn normalised_in(
    repository: &str,
    action: &str,
    number: u64,
    actor: &str,
    payload: Value,
    label: Option<&str>,
) -> Normalised {
    let mut delivery = normalised(action, number, actor, payload, label);
    if let Some(subject) = delivery.event.subject.as_mut() {
        subject.repository = repository.to_owned();
    }
    delivery
}

/// The four deliveries on issue 7 of a repository that admit, approve or steer.
struct Deliveries {
    /// A `plan approved` label set by the maintainer.
    approved: Normalised,
    /// A `queued` label set by the bee, the labels mode's pick-up.
    queued_label: Normalised,
    /// A comment.
    comment: Normalised,
    /// A `field_added` to `queued` by the bee, the field mode's pick-up.
    queued_field: Normalised,
}

fn deliveries(repository: &'static str) -> Deliveries {
    Deliveries {
        approved: normalised_in(
            repository,
            "labeled",
            7,
            MAINTAINER,
            json!({}),
            Some("msw-state:plan approved"),
        ),
        queued_label: normalised_in(
            repository,
            "labeled",
            7,
            BOT,
            json!({}),
            Some("msw-state:queued"),
        ),
        comment: Normalised {
            event: webhook_event(
                "issue_comment",
                "created",
                ItemKind::Issue,
                side(repository, 7),
                None,
            ),
            payload: b"{}".to_vec(),
        },
        queued_field: normalised_in(
            repository,
            "field_added",
            7,
            BOT,
            field_added("msw-state", QUEUED),
            None,
        ),
    }
}

/// The hand-off of `repository` under `source`, with approvals on.
fn hand_off_in(repository: &str, source: &FieldSource) -> StateSync {
    StateSync::new(
        idle_queue(),
        ProjectId("p".to_owned()),
        repository.to_owned(),
        source,
        Login(KEEPER.to_owned()),
    )
    .with_approvals()
}

#[test]
fn a_source_items_label_comment_and_approval_give_no_pick_up_or_approvals_entry() {
    let sources = || vec![SOURCE.to_owned()];
    let labels = hand_off_in(REPO, &labels_source()).with_source_repositories(sources());
    let field = hand_off_in(REPO, &field_source()).with_source_repositories(sources());
    let source = deliveries(SOURCE);
    for delivery in [
        &source.approved,
        &source.queued_label,
        &source.comment,
        &source.queued_field,
    ] {
        assert!(entries_of(labels.reduce(delivery)).is_empty());
        assert!(entries_of(field.reduce(delivery)).is_empty());
    }

    // The tracked repository's items give what they give without a source tracker.
    let tracked = deliveries(REPO);
    assert_eq!(entries_of(labels.reduce(&tracked.approved)).len(), 1);
    assert_eq!(entries_of(labels.reduce(&tracked.comment)).len(), 1);
    assert_eq!(
        entries_of(labels.reduce(&tracked.queued_label)),
        [(IssueNumber(7), Entry::triggered(Vec::new()))]
    );
    assert_eq!(
        entries_of(field.reduce(&tracked.queued_field)),
        [(IssueNumber(7), Entry::triggered(Vec::new()))]
    );
}

#[test]
fn the_source_guard_withholds_what_the_same_hand_off_gives_without_it() {
    // A hand-off whose repository is the source's own locator, which the record refuses, so
    // that the guard is the only difference.
    let source = deliveries(SOURCE);
    let labels = hand_off_in(SOURCE, &labels_source());
    let field = hand_off_in(SOURCE, &field_source());
    assert_eq!(entries_of(labels.reduce(&source.approved)).len(), 1);
    assert_eq!(entries_of(labels.reduce(&source.comment)).len(), 1);
    assert_eq!(
        entries_of(labels.reduce(&source.queued_label)),
        [(IssueNumber(7), Entry::triggered(Vec::new()))]
    );
    assert_eq!(
        entries_of(field.reduce(&source.queued_field)),
        [(IssueNumber(7), Entry::triggered(Vec::new()))]
    );

    // The locators are compared ignoring ASCII case.
    let labels = labels.with_source_repositories(vec![SOURCE.to_ascii_uppercase()]);
    let field = field.with_source_repositories(vec![SOURCE.to_owned()]);
    for delivery in [&source.approved, &source.comment, &source.queued_label] {
        assert!(entries_of(labels.reduce(delivery)).is_empty());
    }
    assert!(entries_of(field.reduce(&source.queued_field)).is_empty());
    // The item is still reconciled.
    let items: Vec<_> = labels
        .reduce(&source.queued_label)
        .into_iter()
        .map(|target| target.item)
        .collect();
    assert_eq!(
        items,
        [mintswarm_domain::item_graph::ItemRef::new(
            SOURCE,
            IssueNumber(7)
        )]
    );
}

#[test]
fn a_source_subjects_dependency_side_in_the_tracked_repository_still_reconciles() {
    let delivery = Normalised {
        event: webhook_event(
            "issue_dependencies",
            "blocked_by_added",
            ItemKind::Issue,
            side(SOURCE, 3),
            Some((side(REPO, 7), side(SOURCE, 3))),
        ),
        payload: b"{}".to_vec(),
    };
    let plain = hand_off_in(REPO, &labels_source());
    let guarded =
        hand_off_in(REPO, &labels_source()).with_source_repositories(vec![SOURCE.to_owned()]);
    let targets = guarded.reduce(&delivery);
    let tracked = mintswarm_domain::item_graph::ItemRef::new(REPO, IssueNumber(7));
    assert!(targets.iter().any(|target| target.item == tracked));
    assert_eq!(targets, plain.reduce(&delivery));
}

#[tokio::test]
async fn an_evaluator_with_approvals_off_runs_state_sync_only() {
    let fake = Arc::new(tracker());
    seed(&fake, 4, false, AWAITING_APPROVAL, &[]);
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink_lines = Arc::clone(&lines);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        settings(),
    )
    .with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    let entry = delivered(&[issues_event("closed", 4), comment_event(4)], 4);
    assert!(entry.approvals.is_some());
    evaluator
        .run(IssueNumber(4), &entry)
        .await
        .expect("the tracker is tracking");
    let evaluators: Vec<Value> = lines
        .lock()
        .unwrap()
        .iter()
        .map(|line| line["evaluator"].clone())
        .collect();
    assert_eq!(evaluators, ["state_sync"]);
}

/// Seeds a ready factory pull request `pr` on the branch of issue `issue`, which is trusted and
/// `awaiting merge`: open, mergeable, approved at its head by the maintainer, its one code
/// owner, with every thread resolved and green checks, as the keeper's merge guard asks.
fn seed_ready_pull(fake: &FakeTracker, pr: u64, issue: u64) -> RevId {
    let head = RevId("a".repeat(40));
    let base = RevId("f".repeat(40));
    let number = PrNumber(pr);
    seed(fake, issue, true, AWAITING_MERGE, &[]);
    fake.add_issue(Issue {
        number: IssueNumber(pr),
        title: "feat(core): a change".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: Vec::new(),
        issue_type: None,
        type_name: None,
        author: Login(BOT.to_owned()),
        author_is_bot: true,
        url: format!("https://github.com/{REPO}/pull/{pr}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.add_pull(PullDetail {
        number: number.clone(),
        url: format!("https://github.com/{REPO}/pull/{pr}"),
        title: "feat(core): a change".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(format!("mintswarm/{issue}-a-change")),
        head: head.clone(),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: None,
        body: String::new(),
        created_at: "2026-11-24T09:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    });
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.put_file(&base, ".github/CODEOWNERS", &format!("* @{MAINTAINER}\n"));
    fake.set_branch_head(&BranchName("master".to_owned()), base);
    fake.set_changed_files(
        &number,
        vec![ChangedFile {
            path: "file.rs".to_owned(),
            previous_path: None,
            status: "modified".to_owned(),
        }],
    );
    fake.set_reviews(
        &number,
        vec![Review {
            id: 1,
            author: Login(MAINTAINER.to_owned()),
            state: "APPROVED".to_owned(),
            submitted_at: Some("2026-11-24T10:00:00Z".to_owned()),
            commit: Some(head.clone()),
            url: format!("https://github.com/{REPO}/pull/{pr}#pullrequestreview-1"),
            author_is_bot: false,
            body: String::new(),
        }],
    );
    fake.set_review_threads(&number, Vec::new());
    fake.set_requested_reviewers(&number, RequestedReviewers::default());
    fake.set_check_runs(
        &head,
        vec![CheckRun {
            id: 1,
            name: "gates".to_owned(),
            status: "completed".to_owned(),
            conclusion: Some("success".to_owned()),
            app: Some("github-actions".to_owned()),
            suite: Some(7),
        }],
    );
    fake.set_check_suites(
        &head,
        vec![CheckSuite {
            id: 7,
            app: Some("github-actions".to_owned()),
            status: Some("completed".to_owned()),
            conclusion: Some("success".to_owned()),
            latest_check_runs_count: 1,
        }],
    );
    fake.set_statuses(
        &head,
        CombinedStatus {
            state: "success".to_owned(),
            total_count: 0,
            statuses: Vec::new(),
        },
    );
    head
}

/// The settings with the `approve_pr` row trusting code owners and the keeper's `merge` row.
fn keeper_settings() -> Settings {
    let mut settings = settings();
    settings.actions = owner_rows()
        .with(
            Action::ApprovePr,
            ActionTrust {
                people: People::Codeowners,
                apps: Vec::new(),
                required_checks: Vec::new(),
            },
        )
        .with(
            Action::Merge,
            ActionTrust {
                people: People::None,
                apps: vec!["bee".to_owned()],
                required_checks: Vec::new(),
            },
        );
    settings
}

#[tokio::test]
async fn a_pull_entry_runs_the_keeper_to_a_merge() {
    let fake = Arc::new(tracker());
    let head = seed_ready_pull(&fake, 40, 4);
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink_lines = Arc::clone(&lines);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        keeper_settings(),
    )
    .with_approvals()
    .with_keeper(
        BranchName("master".to_owned()),
        vec!["gates".to_owned()],
        Vec::new(),
    )
    .with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    let evaluated = evaluator
        .run(IssueNumber(40), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry, "{:?}", lines.lock().unwrap());

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["evaluator"], "keeper-merge");
    assert_eq!(lines[0]["outcome"], "merged", "{lines:?}");
    let merged: Vec<RevId> = fake
        .writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::Merge { sha, .. } => Some(sha),
            _ => None,
        })
        .collect();
    assert_eq!(merged, vec![head]);
}

#[tokio::test]
async fn a_pull_entry_posts_skipped_on_a_persons_pull_request_into_the_work_branch() {
    let fake = Arc::new(tracker());
    let head = seed_ready_pull(&fake, 41, 4);
    let mut pull = fake.pull(&PrNumber(41)).unwrap();
    pull.branch = BranchName("feature/a-person".to_owned());
    pull.author = Some(Login(MAINTAINER.to_owned()));
    fake.add_pull(pull);
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink_lines = Arc::clone(&lines);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        keeper_settings(),
    )
    .with_approvals()
    .with_keeper(
        BranchName("master".to_owned()),
        vec!["gates".to_owned()],
        vec![Login("mintswarm-dev-bee[bot]".to_owned())],
    )
    .with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    let evaluated = evaluator
        .run(IssueNumber(41), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry, "{:?}", lines.lock().unwrap());
    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["evaluator"], "keeper-skipped");
    assert_eq!(lines[0]["outcome"], "posted", "{lines:?}");
    let posted = fake.posted_check_runs();
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].sha, head);
    assert_eq!(posted[0].name, "mintswarm/landing");
    assert_eq!(posted[0].state, CheckRunState::Skipped);
    assert!(
        !fake
            .writes()
            .iter()
            .any(|write| matches!(write, FakeWrite::Merge { .. })),
        "{:?}",
        fake.writes()
    );
}

#[tokio::test]
async fn without_the_keeper_a_pull_entry_runs_nothing() {
    let fake = Arc::new(tracker());
    seed_ready_pull(&fake, 40, 4);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        keeper_settings(),
    )
    .with_approvals();
    let evaluated = evaluator
        .run(IssueNumber(40), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry);
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[tokio::test]
async fn a_command_created_before_commands_since_is_left_unanswered() {
    for (since, answered) in [
        ("2026-11-24T10:06:00Z", false),
        ("2026-11-24T10:05:00Z", true),
    ] {
        let fake = Arc::new(tracker());
        seed(&fake, 4, true, AWAITING_APPROVAL, &[]);
        fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
        fake.add_comment(&IssueNumber(4), plan_package(10, 4));
        add_plan(&fake, 4);
        fake.add_comment(&IssueNumber(4), comment_on(11, 4, MAINTAINER, 5, "approve"));
        let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sink_lines = Arc::clone(&lines);
        let mut settings = settings();
        settings.commands_since = Some(since.to_owned());
        let evaluator = Evaluator::new(
            tracking_handles(Arc::clone(&fake)),
            tracker_key(),
            Arc::new(MemoryBlobs::new()),
            settings,
        )
        .with_approvals()
        .with_sink(Arc::new(move |line: &str| {
            sink_lines
                .lock()
                .unwrap()
                .push(serde_json::from_str(line).unwrap());
        }));
        evaluator
            .run(IssueNumber(4), &Entry::approvals(ApprovalCause::Triggered))
            .await
            .expect("the tracker is tracking");

        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "{since}: {lines:?}");
        // The plane's own package counts whatever its time.
        assert_eq!(lines[0]["sha256"], SHA, "{since}");
        let judged = lines[0]["judged"].as_array().unwrap();
        assert_eq!(!judged.is_empty(), answered, "{since}: {lines:?}");
        assert_eq!(fake.reacted(11), answered, "{since}");
        if !answered {
            assert!(fake.writes().is_empty(), "{since}: {:?}", fake.writes());
        }
    }
}

/// The bee's login, which a pipeline pull request's author is.
const PIPELINE_BEE: &str = "mintswarm-dev-bee[bot]";

/// A keeper evaluator over `fake` with the bee's login set, appending through `plane_events`
/// when given; its lines are kept in `lines`.
fn keeper_rig(
    fake: &Arc<FakeTracker>,
    plane_events: Option<PlaneEvents>,
    lines: &Arc<Mutex<Vec<Value>>>,
) -> Evaluator<FakeTracker, MemoryBlobs> {
    let sink_lines = Arc::clone(lines);
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(fake)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        keeper_settings(),
    )
    .with_keeper(
        BranchName("master".to_owned()),
        vec!["gates".to_owned()],
        vec![Login(PIPELINE_BEE.to_owned())],
    )
    .with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    match plane_events {
        Some(plane_events) => evaluator.with_plane_events(plane_events),
        None => evaluator,
    }
}

/// Seeds a pipeline pull request `pr` by the bee that a person approved but that has an
/// unresolved thread, so the keeper refuses it; its head.
fn seed_refused_pull(fake: &FakeTracker, pr: u64, issue: u64) -> RevId {
    let head = seed_ready_pull(fake, pr, issue);
    let mut pull = fake.pull(&PrNumber(pr)).unwrap();
    pull.author = Some(Login(PIPELINE_BEE.to_owned()));
    fake.add_pull(pull);
    fake.set_review_threads(
        &PrNumber(pr),
        vec![ReviewThread {
            id: "T1".to_owned(),
            resolved: false,
            first_author: None,
            first_body: None,
            later_authors: Vec::new(),
        }],
    );
    head
}

/// The `plane.merge_refused` events `store` holds, in order.
async fn merge_refusals(store: &MemoryWatchLog) -> Vec<WatchEvent> {
    store
        .read_after(
            None,
            &Filter::new(WatchFilter {
                kinds: vec![MERGE_REFUSED_KIND.to_owned()],
                ..WatchFilter::default()
            })
            .unwrap(),
            100,
            false,
        )
        .await
        .unwrap()
        .events
}

#[tokio::test]
async fn a_refused_pipeline_pull_request_is_appended_once_as_a_plane_event() {
    let fake = Arc::new(tracker());
    let head = seed_refused_pull(&fake, 42, 4);
    let store = Arc::new(MemoryWatchLog::new());
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let evaluator = keeper_rig(&fake, Some(appender(Arc::clone(&store))), &lines);

    let evaluated = evaluator
        .run(IssueNumber(42), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry, "{:?}", lines.lock().unwrap());
    let events = merge_refusals(&store).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    let subject = event.subject.as_ref().unwrap();
    assert_eq!(subject.repository, REPO);
    assert_eq!(subject.item_kind(), ItemKind::PullRequest);
    assert_eq!(subject.number, 42);
    assert_eq!(event.attributes["head_sha"], head.0);
    assert_eq!(event.attributes["reasons"], "UnresolvedThreads");
    assert_eq!(event.attributes["issue"], "4");
    let Some(watch_event::Body::MergeRefused(body)) = &event.body else {
        panic!("a merge refusal body: {event:?}");
    };
    assert_eq!(body.reasons, ["UnresolvedThreads"]);
    assert_eq!(body.head_sha, head.0);
    let refusal = fake
        .comments(&IssueNumber(42))
        .last()
        .map(|comment| comment.id)
        .unwrap();
    assert_eq!(body.comment_id, refusal);
    assert_eq!(lines.lock().unwrap()[0]["plane_event"], "appended");

    // The same facts again: the keeper posts nothing, so nothing is appended.
    let evaluated = evaluator
        .run(IssueNumber(42), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry);
    assert_eq!(merge_refusals(&store).await.len(), 1);
    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["plane_event"], Value::Null, "{lines:?}");
}

#[tokio::test]
async fn a_failed_append_is_reported_and_not_retried() {
    let fake = Arc::new(tracker());
    seed_refused_pull(&fake, 42, 4);
    let tries = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&tries);
    let failing: PlaneEvents = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err::<AppendOutcome, _>("the watch log is gone".to_owned()) })
    });
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let evaluator = keeper_rig(&fake, Some(failing), &lines);

    let evaluated = evaluator
        .run(IssueNumber(42), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert!(!evaluated.retry, "a failed append fails nothing");
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines[0]["plane_event"], "failed", "{lines:?}");
    assert!(lines[0]["plane_event_error"].is_string(), "{lines:?}");
}

#[tokio::test]
async fn a_refusal_without_an_appender_is_reported_off() {
    let fake = Arc::new(tracker());
    seed_refused_pull(&fake, 42, 4);
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let evaluator = keeper_rig(&fake, None, &lines);
    evaluator
        .run(IssueNumber(42), &Entry::pull())
        .await
        .expect("the tracker is tracking");
    assert_eq!(lines.lock().unwrap()[0]["plane_event"], "off");
}

#[tokio::test(start_paused = true)]
async fn a_wait_before_the_landing_check_is_set_back_is_a_line_of_its_own() {
    let fake = Arc::new(tracker());
    let head = seed_ready_pull(&fake, 40, 4);
    let mut pull = fake.pull(&PrNumber(40)).unwrap();
    pull.author = Some(Login(PIPELINE_BEE.to_owned()));
    fake.add_pull(pull);
    fake.script_merge(&PrNumber(40), FakeMerge::NotMergeable);
    // The success post lands, and the pause holds back the post that sets the check back.
    fake.script_check_posts(vec![None]);
    fake.pause_check_posts(Duration::from_secs(600));
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let evaluator = keeper_rig(&fake, None, &lines);
    evaluator
        .run(IssueNumber(40), &Entry::pull())
        .await
        .expect("the tracker is tracking");

    let lines = lines.lock().unwrap().clone();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["evaluator"], "keeper-merge");
    assert_eq!(lines[0]["event"], "landing_check_restore_waits");
    let at = lines[0]["at"].as_str().and_then(parse_utc_seconds);
    assert!(at.is_some(), "{lines:?}");
    assert_eq!(lines[0]["pr"], 40);
    assert_eq!(lines[0]["head"], head.0.as_str());
    assert_eq!(lines[0]["wait_secs"], 600);
    assert_eq!(lines[1]["landing_check"], "restored", "{lines:?}");
}

/// The fact writer of [`REPO`]'s tracker, reading `component:<name>` labels of `core` and `docs`.
fn fact_writer() -> FactWriter {
    FactWriter {
        origin: plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host"),
        tracker: Tracker {
            tracker_key: TrackerKey::new("main").unwrap(),
            kind: Host::Github,
            locator: REPO.to_owned(),
            field_account: None,
            installation_id: None,
            role: TrackerRole::Tracking,
            mapping: MappingName::new("default").unwrap(),
            target: None,
        },
        components: Some(
            ComponentLabels::from_block(Some(
                &json!({ "source": "labels", "label": "component:{name}" }),
            ))
            .unwrap(),
        ),
        component_names: ["core", "docs"].map(str::to_owned).into_iter().collect(),
    }
}

/// [`rig`] whose evaluator writes facts with [`fact_writer`].
fn fact_rig(fake: FakeTracker) -> Rig<FakeTracker> {
    let Rig {
        fake,
        blobs,
        evaluator,
        lines,
    } = rig(fake);
    Rig {
        fake,
        blobs,
        evaluator: evaluator.with_facts(fact_writer()),
        lines,
    }
}

/// The `state_changed` attributes `export` decodes to, with its item's number and components.
fn state_changed_in(
    export: &Export,
) -> (
    u64,
    Vec<String>,
    mintswarm_domain::facts::kinds::StateChanged,
) {
    match otlp::decode(export).expect("the fact decodes") {
        Fact::StateChanged(fact) => (
            fact.item.key().number(),
            fact.item.components().to_vec(),
            fact.attributes,
        ),
        other => panic!("not a state_changed: {other:?}"),
    }
}

#[tokio::test]
async fn a_sweep_write_gives_a_state_changed_of_cause_sweep() {
    let fake = tracker();
    seed(&fake, 7, true, BLOCKED, &[]);
    let mut issue = fake.read_issue(IssueNumber(7), None).await.unwrap().issue;
    issue.labels.push("component:docs".to_owned());
    issue.labels.push("component:other".to_owned());
    fake.add_issue(issue);
    let rig = fact_rig(fake);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(7), &Entry::of(Cause::Sweep))
        .await
        .unwrap();
    assert_eq!(evaluated.facts.len(), 1);
    let (number, components, state) = state_changed_in(&evaluated.facts[0]);
    assert_eq!(number, 7);
    assert_eq!(components, ["docs"]);
    assert_eq!((state.from.as_str(), state.to.as_str()), (BLOCKED, QUEUED));
    assert_eq!(state.cause, Some(StateCause::Sweep));
    assert_eq!(state.delivery, None);
    assert_eq!(rig.lines()[0]["fact"], "built");
}

#[tokio::test]
async fn one_delivery_gives_its_id_and_two_give_none() {
    for (ids, expected) in [
        (vec!["d-1"], Some("d-1".to_owned())),
        (vec!["d-1", "d-2"], None),
        (vec![], None),
    ] {
        let fake = tracker();
        seed(&fake, 7, true, BLOCKED, &[]);
        let rig = fact_rig(fake);
        let evaluated = rig
            .evaluator
            .run(IssueNumber(7), &delivered_by(&ids))
            .await
            .unwrap();
        assert_eq!(evaluated.facts.len(), 1, "{ids:?}");
        let (_, _, state) = state_changed_in(&evaluated.facts[0]);
        assert_eq!(state.cause, Some(StateCause::Delivery), "{ids:?}");
        assert_eq!(state.delivery, expected, "{ids:?}");
    }
}

#[tokio::test]
async fn no_value_written_gives_no_fact() {
    let fake = tracker();
    seed(&fake, 7, true, QUEUED, &[]);
    let rig = fact_rig(fake);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(7), &delivered_by(&["d-1"]))
        .await
        .unwrap();
    assert!(evaluated.facts.is_empty());
    assert_eq!(rig.lines()[0]["fact"], Value::Null);
}

#[tokio::test]
async fn an_issue_with_no_mapped_kind_writes_and_records_nothing() {
    let fake = tracker();
    seed(&fake, 7, true, BLOCKED, &[]);
    let mut issue = fake.read_issue(IssueNumber(7), None).await.unwrap().issue;
    issue.issue_type = None;
    fake.add_issue(issue);
    let rig = fact_rig(fake);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(7), &Entry::of(Cause::Sweep))
        .await
        .unwrap();
    assert!(evaluated.facts.is_empty());
    let line = &rig.lines()[0];
    assert_eq!(line["outcome"], "written");
    assert_eq!(line["fact"], "unrecorded");
    assert!(line["fact_error"].is_string());
}

#[tokio::test]
async fn without_a_fact_writer_the_line_says_off() {
    let fake = tracker();
    seed(&fake, 7, true, BLOCKED, &[]);
    let rig = rig(fake);
    let evaluated = rig
        .evaluator
        .run(IssueNumber(7), &Entry::of(Cause::Sweep))
        .await
        .unwrap();
    assert!(evaluated.facts.is_empty());
    assert_eq!(rig.lines()[0]["fact"], "off");
}
