//! The state-sync evaluator against the in-memory tracker: duplicate and paired deliveries, out
//! of order closes and reopens, its own writes, unreadable blockers, decomposed parents, active
//! issues, values moving between reads, status repair and the outcome of each evaluation. The
//! deliveries go through the triggers and the `evaluate` payloads in memory, as the queue merges
//! them, and each job through the `Evaluator`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mintswarm_config::{
    ActionTable, BLOCKED, DONE, IMPLEMENTING, NONE, PLANNING, QUEUED, REQUIRED_OPTIONS,
    StateOption, StateSettings, StatusMode, Trust,
};
use mintswarm_core::approvals::trigger::reduce as approvals_reduce;
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::item_dag::trigger::{Target, reduce};
use mintswarm_core::state_sync::evaluate::{CLOSED, evaluate};
use mintswarm_core::state_sync::queue::{Entry, Evaluator};
use mintswarm_core::state_sync::report;
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::state_sync::{Outcome, Settings};
use mintswarm_core::testing::handles::{tracker_key, tracking_handles};
use mintswarm_core::testing::tracker::{FakeCall, FakeTracker, FakeTrackerError, FakeWrite};
use mintswarm_core::watch::{Normalised, WEBHOOK_KIND};
use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldRead, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{
    CloseReason, Comment, Comments, Cursor, Dependency, Direction, Fields, Issue, IssueRead,
    IssueState, IssueType, Issues, LabelHistory, LabelSetter, LabelSetters, Link, LinkKind, Links,
    Login, SetBy, Statuses, SubIssue, SubItem, TrackerBase,
};
use mintswarm_proto::watch::v1::{
    GitHubWebhook, IssueDependency, ItemKind, ItemRef, Subject, WatchEvent, watch_event,
};
use serde_json::Value;

const REPO: &str = "mintswarm/mintswarm";
const BOT: &str = "bee[bot]";
const MAINTAINER: &str = "maintainer";

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

/// The status each value maps to; `none` maps to none.
fn status_of(name: &str) -> Option<String> {
    match name {
        n if n == QUEUED => Some("Todo".to_owned()),
        n if n == BLOCKED => Some("Blocked".to_owned()),
        n if n == DONE => Some("Done".to_owned()),
        n if n == NONE => None,
        _ => Some("In progress".to_owned()),
    }
}

fn settings(status: StatusMode) -> Settings {
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(MAINTAINER.to_owned())],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: field_source(),
            status,
            options: REQUIRED_OPTIONS
                .iter()
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: status_of(name),
                })
                .collect(),
        },
        actions: ActionTable::default(),
        commands_since: None,
        sources: Default::default(),
    }
}

fn tracker() -> FakeTracker {
    FakeTracker::new(Login(BOT.to_owned()))
}

fn issue(number: u64, open: bool, blocked_by: u64, sub_issues: u64) -> Issue {
    Issue {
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
        sub_issues,
        blocked_by,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn dependency(number: u64, open: bool) -> Dependency {
    Dependency {
        repository: REPO.to_owned(),
        number: IssueNumber(number),
        open,
    }
}

/// Seeds issue `number` with `value` and its listed blockers, its blocker total the listed count
/// plus `unlisted`.
fn seed(
    fake: &FakeTracker,
    number: u64,
    open: bool,
    value: &str,
    blockers: &[(u64, bool)],
    unlisted: u64,
) {
    let listed: Vec<Dependency> = blockers
        .iter()
        .map(|(blocker, open)| dependency(*blocker, *open))
        .collect();
    let total = listed.len() as u64 + unlisted;
    fake.add_issue(issue(number, open, total, 0));
    fake.set_dependencies(&IssueNumber(number), Direction::BlockedBy, listed);
    fake.put_field(&IssueNumber(number), field_source(), value);
}

fn event(event: &str, action: &str, subject: u64, dependency: Option<(u64, u64)>) -> WatchEvent {
    WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        subject: Some(Subject {
            repository: REPO.to_owned(),
            item_kind: ItemKind::Issue.into(),
            number: subject,
            ..Subject::default()
        }),
        body: Some(watch_event::Body::GithubWebhook(GitHubWebhook {
            event: event.to_owned(),
            action: action.to_owned(),
            dependency: dependency.map(|(blocked, blocking)| IssueDependency {
                blocked: Some(ItemRef {
                    repository: REPO.to_owned(),
                    number: blocked,
                }),
                blocking: Some(ItemRef {
                    repository: REPO.to_owned(),
                    number: blocking,
                }),
            }),
            ..GitHubWebhook::default()
        })),
        ..WatchEvent::default()
    }
}

fn closed(number: u64) -> WatchEvent {
    event("issues", "closed", number, None)
}

fn reopened(number: u64) -> WatchEvent {
    event("issues", "reopened", number, None)
}

/// The delivery for `side` (`blocked_by` for the blocked issue, `blocking` for the blocker) of a
/// link of `blocked` to `blocking`.
fn linked(side: &str, blocked: u64, blocking: u64) -> WatchEvent {
    let subject = if side == "blocked_by" {
        blocked
    } else {
        blocking
    };
    event(
        "issue_dependencies",
        &format!("{side}_added"),
        subject,
        Some((blocked, blocking)),
    )
}

/// The attempts an evaluation gets, as `pipeline.retries` gives them by default.
const ATTEMPTS: u32 = 3;

/// The deliveries' `evaluate` jobs in memory over `fake`: each number's payload merged as the
/// queue merges them, run in arrival order through the `Evaluator`, with its fan-out planned and
/// a failed or deferred evaluation tried again until its attempts run out. A settle repeat is not
/// due within a drain, so a completed job is gone. The lines are kept.
struct Plane {
    fake: Arc<FakeTracker>,
    evaluator: Evaluator<FakeTracker, MemoryBlobs>,
    jobs: Vec<(IssueNumber, Value, u32)>,
    hand_offs: u64,
    lines: Arc<Mutex<Vec<Value>>>,
}

fn plane(fake: FakeTracker, status: StatusMode) -> Plane {
    let fake = Arc::new(fake);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink_lines = Arc::clone(&lines);
    let blobs = Arc::new(MemoryBlobs::new());
    let evaluator = Evaluator::new(
        tracking_handles(Arc::clone(&fake)),
        tracker_key(),
        blobs,
        settings(status),
    )
    .with_approvals()
    .with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    Plane {
        fake,
        evaluator,
        jobs: Vec::new(),
        hand_offs: 0,
        lines,
    }
}

/// `ours` with every key of `theirs` set over it: the queue's shallow merge.
fn shallow(ours: &Value, theirs: &Value) -> Value {
    let mut out = ours.as_object().cloned().unwrap_or_default();
    for (key, value) in theirs.as_object().cloned().unwrap_or_default() {
        out.insert(key, value);
    }
    Value::Object(out)
}

/// State-sync's entries of `event` in [`REPO`], as a delivery with an empty raw payload and no
/// pick-up, each with its number.
fn state_sync_entries(event: &WatchEvent) -> Vec<(IssueNumber, Entry)> {
    let delivery = Normalised {
        event: event.clone(),
        payload: b"{}".to_vec(),
    };
    reduce(&delivery, REPO, None)
        .into_iter()
        .filter_map(|target: Target| Some((target.item.issue().clone(), target.entry?)))
        .collect()
}

impl Plane {
    /// Plans what `event` gives for state-sync and approvals, merged per number.
    fn on_delivery(&mut self, event: &WatchEvent) {
        let mut merged: Vec<(IssueNumber, Entry)> = Vec::new();
        for (issue, entry) in state_sync_entries(event)
            .into_iter()
            .chain(approvals_reduce(event, REPO, None))
        {
            match merged.iter_mut().find(|(known, _)| *known == issue) {
                Some((_, known)) => known.merge(entry),
                None => merged.push((issue, entry)),
            }
        }
        for (issue, entry) in merged {
            self.plan(issue, &entry);
        }
    }

    fn enqueue(&mut self, issue: IssueNumber, cause: Cause) {
        self.plan(issue, &Entry::of(cause));
    }

    /// Coalesces `entry` into `issue`'s job under a fresh hand-off id.
    fn plan(&mut self, issue: IssueNumber, entry: &Entry) {
        self.hand_offs += 1;
        let payload = entry.to_payload(&self.hand_offs.to_string());
        self.merge(issue, payload, 0);
    }

    fn merge(&mut self, issue: IssueNumber, payload: Value, attempts: u32) {
        match self.jobs.iter_mut().find(|(known, _, _)| *known == issue) {
            Some((_, held, _)) => *held = shallow(held, &payload),
            None => self.jobs.push((issue, payload, attempts)),
        }
    }

    /// Runs the jobs until none is left.
    async fn drain(&mut self) {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        while !self.jobs.is_empty() {
            let (issue, payload, attempts) = self.jobs.remove(0);
            let decoded = Entry::from_payload(&payload, now);
            let evaluated = self
                .evaluator
                .run(issue.clone(), &decoded.entry)
                .await
                .expect("the tracker is tracking");
            for (blocked, entry) in evaluated.fan_out {
                self.plan(blocked, &entry);
            }
            if evaluated.retry && attempts + 1 < ATTEMPTS {
                self.merge(issue, payload, attempts + 1);
            }
        }
    }

    /// How many jobs are left.
    fn queued(&self) -> usize {
        self.jobs.len()
    }

    /// State-sync's lines, in order.
    fn lines(&self) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line["evaluator"] == "state_sync")
            .cloned()
            .collect()
    }
}

fn set_fields(writes: &[FakeWrite], number: u64) -> Vec<Option<String>> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::SetField { issue, option, .. } if issue.0 == number => Some(option.clone()),
            _ => None,
        })
        .collect()
}

fn set_statuses(writes: &[FakeWrite], number: u64) -> Vec<String> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::SetStatus { issue, status } if issue.0 == number => Some(status.clone()),
            _ => None,
        })
        .collect()
}

fn posts(writes: &[FakeWrite], number: u64) -> Vec<String> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { issue, body } if issue.0 == number => Some(body.clone()),
            _ => None,
        })
        .collect()
}

fn touched(writes: &[FakeWrite], number: u64) -> bool {
    !set_fields(writes, number).is_empty()
        || !set_statuses(writes, number).is_empty()
        || !posts(writes, number).is_empty()
}

fn change(blocker: u64, change: BlockerChangeKind) -> Cause {
    Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(blocker),
            repository: REPO.to_owned(),
            change,
        }],
    }
}

fn no_change() -> Cause {
    Cause::Triggered {
        blocker_changes: Vec::new(),
    }
}

/// `#3` closed and `done`, blocking `#5` (`blocked`, no other blocker) and `#6` (active).
fn closed_blocker() -> FakeTracker {
    let fake = tracker();
    seed(&fake, 3, false, DONE, &[], 0);
    seed(&fake, 5, true, BLOCKED, &[(3, false)], 0);
    seed(&fake, 6, true, PLANNING, &[(3, false)], 0);
    fake.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(5, true), dependency(6, true)],
    );
    fake
}

#[tokio::test]
async fn a_duplicate_delivery_writes_and_reports_once() {
    for split in [false, true] {
        let mut plane = plane(closed_blocker(), StatusMode::Off);
        plane.on_delivery(&closed(3));
        if split {
            plane.drain().await;
        }
        plane.on_delivery(&closed(3));
        plane.drain().await;

        let writes = plane.fake.writes();
        assert_eq!(
            set_fields(&writes, 5),
            vec![Some(QUEUED.to_owned())],
            "split {split}"
        );
        assert_eq!(posts(&writes, 6).len(), 1, "split {split}");
        assert!(set_fields(&writes, 6).is_empty(), "split {split}");
        assert!(!touched(&writes, 3), "split {split}");
    }
}

#[tokio::test]
async fn the_two_deliveries_of_one_link_report_once() {
    for split in [false, true] {
        let fake = tracker();
        seed(&fake, 3, true, PLANNING, &[], 0);
        seed(&fake, 6, true, PLANNING, &[(3, true)], 0);
        let mut plane = plane(fake, StatusMode::Off);
        plane.on_delivery(&linked("blocked_by", 6, 3));
        if split {
            plane.drain().await;
        }
        plane.on_delivery(&linked("blocking", 6, 3));
        plane.drain().await;

        let writes = plane.fake.writes();
        assert_eq!(posts(&writes, 6).len(), 1, "split {split}");
        assert!(set_fields(&writes, 6).is_empty(), "split {split}");
        assert!(!touched(&writes, 3), "split {split}");
    }
}

#[tokio::test]
async fn close_then_reopen_out_of_order_follows_the_facts() {
    for split in [false, true] {
        let fake = tracker();
        // The issue was closed and reopened; the reopen arrives first. It blocks active `#6`.
        seed(&fake, 8, true, DONE, &[], 0);
        seed(&fake, 6, true, PLANNING, &[(8, true)], 0);
        fake.set_dependencies(
            &IssueNumber(8),
            Direction::Blocking,
            vec![dependency(6, true)],
        );
        let mut plane = plane(fake, StatusMode::Off);
        plane.on_delivery(&reopened(8));
        if split {
            plane.drain().await;
        }
        plane.on_delivery(&closed(8));
        plane.drain().await;

        let writes = plane.fake.writes();
        assert_eq!(
            set_fields(&writes, 8),
            vec![Some(QUEUED.to_owned())],
            "split {split}"
        );
        assert_eq!(
            plane
                .fake
                .field(&IssueNumber(8), &field_source())
                .as_deref(),
            Some(QUEUED)
        );

        // The note on `#6` gives the change the facts show: `#8` is open, so it was reopened.
        let notes = posts(&writes, 6);
        assert_eq!(notes.len(), 1, "split {split}");
        assert!(
            notes[0].contains("Blockers changed: #8 reopened."),
            "split {split}: {}",
            notes[0]
        );
        assert!(notes[0].contains("open=#8 "), "split {split}: {}", notes[0]);
    }
}

#[tokio::test]
async fn a_cross_repository_blocker_change_is_reported() {
    let fake = tracker();
    seed(&fake, 6, true, PLANNING, &[(3, true)], 0);
    let other = Dependency {
        repository: "other/repo".to_owned(),
        number: IssueNumber(4),
        open: true,
    };
    fake.set_dependencies(
        &IssueNumber(6),
        Direction::BlockedBy,
        vec![dependency(3, true), other],
    );
    fake.add_issue(issue(6, true, 2, 0));
    let mut plane = plane(fake, StatusMode::Off);
    let mut link = linked("blocked_by", 6, 4);
    if let Some(watch_event::Body::GithubWebhook(webhook)) = &mut link.body
        && let Some(dependency) = &mut webhook.dependency
        && let Some(blocking) = &mut dependency.blocking
    {
        blocking.repository = "other/repo".to_owned();
    }
    plane.on_delivery(&link);
    plane.drain().await;

    // The change names the blocker with its repository, in the line and in the note.
    let lines = plane.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0]["causes"],
        serde_json::json!([{ "blocker": "other/repo#4", "change": "added" }])
    );
    assert_eq!(lines[0]["outcome"], "written");
    let writes = plane.fake.writes();
    assert!(set_fields(&writes, 6).is_empty());
    let notes = posts(&writes, 6);
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains("Blockers changed: other/repo#4 added."),
        "{}",
        notes[0]
    );
    assert!(notes[0].contains("open=#3,other/repo#4 "), "{}", notes[0]);
}

#[tokio::test]
async fn re_evaluating_after_its_own_write_writes_nothing() {
    let fake = closed_blocker();
    let settings = settings(StatusMode::IssueStatus);
    let first = evaluate(&fake, &settings, IssueNumber(5), &no_change(), false, false).await;
    assert_eq!(first.outcome, Outcome::Written);
    let before = fake.writes();
    assert_eq!(set_fields(&before, 5), vec![Some(QUEUED.to_owned())]);
    assert_eq!(set_statuses(&before, 5), vec!["Todo".to_owned()]);

    let second = evaluate(&fake, &settings, IssueNumber(5), &no_change(), false, false).await;
    assert_eq!(second.outcome, Outcome::Unchanged);
    assert_eq!(fake.writes(), before);
}

#[tokio::test]
async fn an_unreadable_blocker_counts_as_open() {
    let fake = tracker();
    // Two blockers each, of which the listing returns only one, closed.
    seed(&fake, 5, true, QUEUED, &[(3, false)], 1);
    seed(&fake, 6, true, PLANNING, &[(3, false)], 1);
    let settings = settings(StatusMode::Off);

    let queued = evaluate(&fake, &settings, IssueNumber(5), &no_change(), false, false).await;
    assert_eq!(queued.outcome, Outcome::Written);
    assert_eq!(
        set_fields(&fake.writes(), 5),
        vec![Some(BLOCKED.to_owned())]
    );

    let active = evaluate(
        &fake,
        &settings,
        IssueNumber(6),
        &change(3, BlockerChangeKind::Closed),
        false,
        false,
    )
    .await;
    assert_eq!(active.outcome, Outcome::Written);
    let posted = posts(&fake.writes(), 6);
    assert_eq!(posted.len(), 1);
    assert!(
        posted[0].contains(&report::key(&[], 1, REPO, &Default::default())),
        "{}",
        posted[0]
    );
    assert!(posted[0].contains("unreadable=1"));
}

#[tokio::test]
async fn a_blocked_parent_with_sub_issues_and_no_open_blocker_is_released() {
    let fake = tracker();
    fake.add_issue(issue(9, true, 0, 2));
    fake.put_field(&IssueNumber(9), field_source(), BLOCKED);
    let settings = settings(StatusMode::Off);
    let evaluation = evaluate(
        &fake,
        &settings,
        IssueNumber(9),
        &Cause::Sweep,
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    assert_eq!(set_fields(&fake.writes(), 9), vec![Some(QUEUED.to_owned())]);
}

#[tokio::test]
async fn a_reopen_gives_blocked_or_queued() {
    for (blockers, expected) in [(vec![(4, true)], BLOCKED), (vec![(4, false)], QUEUED)] {
        let fake = tracker();
        seed(&fake, 8, true, DONE, &blockers, 0);
        let mut plane = plane(fake, StatusMode::Off);
        plane.on_delivery(&reopened(8));
        plane.drain().await;
        assert_eq!(
            set_fields(&plane.fake.writes(), 8),
            vec![Some(expected.to_owned())]
        );
    }
}

#[tokio::test]
async fn an_active_issue_is_reported_not_written() {
    let fake = tracker();
    seed(&fake, 6, true, PLANNING, &[(3, true), (4, false)], 0);
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::IssueStatus),
        IssueNumber(6),
        &change(4, BlockerChangeKind::Closed),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    assert_eq!(evaluation.line["reported"], true);
    let writes = fake.writes();
    assert!(set_fields(&writes, 6).is_empty());
    assert!(set_statuses(&writes, 6).is_empty());
    let posted = posts(&writes, 6);
    assert_eq!(posted.len(), 1);
    assert!(posted[0].contains("<!-- mintswarm: blockers open=#3 unreadable=0 -->"));
    assert!(posted[0].contains(PLANNING));
}

#[tokio::test]
async fn a_value_changed_between_read_and_write_is_kept() {
    // The session moves the value after the first read: the restart sees it and writes nothing.
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[], 0);
    fake.script_field_changes(
        &IssueNumber(5),
        field_source(),
        vec![Some(PLANNING.to_owned())],
    );
    let settings = settings(StatusMode::Off);
    let evaluation = evaluate(&fake, &settings, IssueNumber(5), &no_change(), false, false).await;
    assert_eq!(evaluation.outcome, Outcome::Unchanged);
    assert!(fake.writes().is_empty());
    assert_eq!(
        fake.field(&IssueNumber(5), &field_source()).as_deref(),
        Some(PLANNING)
    );

    // The value moves on every read, through every retry too: deferred each time, never written.
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[], 0);
    // Each evaluation reads the value four times, and each read moves it.
    let moves = [DONE, BLOCKED]
        .repeat(6)
        .into_iter()
        .map(|name| Some(name.to_owned()))
        .collect();
    fake.script_field_changes(&IssueNumber(5), field_source(), moves);
    let mut plane = plane(fake, StatusMode::Off);
    plane.enqueue(IssueNumber(5), no_change());
    plane.drain().await;
    let lines = plane.lines();
    let outcomes: Vec<&Value> = lines.iter().map(|line| &line["outcome"]).collect();
    assert_eq!(outcomes, vec!["deferred"; 3]);
    assert!(plane.fake.writes().is_empty());
    assert_eq!(plane.queued(), 0);
}

#[tokio::test]
async fn a_failed_issue_read_ends_failed_and_writes_nothing() {
    let fake = closed_blocker();
    fake.unreadable(&IssueNumber(5));
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::IssueStatus),
        IssueNumber(5),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Failed);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn status_off_writes_no_status() {
    let fake = tracker();
    // A write case and a wrong-status case.
    seed(&fake, 5, true, DONE, &[], 0);
    seed(&fake, 7, true, QUEUED, &[], 0);
    fake.put_status(&IssueNumber(7), "Done");
    let settings = settings(StatusMode::Off);
    for number in [5, 7] {
        evaluate(
            &fake,
            &settings,
            IssueNumber(number),
            &no_change(),
            false,
            false,
        )
        .await;
    }
    let writes = fake.writes();
    assert_eq!(set_fields(&writes, 5), vec![Some(QUEUED.to_owned())]);
    assert!(set_statuses(&writes, 5).is_empty());
    assert!(set_statuses(&writes, 7).is_empty());
}

/// Whether the issue is open, its value, its listed blockers and the status the value maps to.
type Case<'a> = (bool, &'a str, &'a [(u64, bool)], &'a str);

#[tokio::test]
async fn a_wrong_status_is_repaired() {
    let settings = settings(StatusMode::IssueStatus);
    let cases: [Case<'_>; 3] = [
        (true, QUEUED, &[], "Todo"),
        (true, BLOCKED, &[(4, true)], "Blocked"),
        (false, DONE, &[], "Done"),
    ];
    for (open, value, blockers, status) in cases {
        let fake = tracker();
        seed(&fake, 5, open, value, blockers, 0);
        fake.put_status(&IssueNumber(5), "In progress");
        // A closed issue is written only on its own close.
        let own_close = !open;
        let evaluation = evaluate(
            &fake,
            &settings,
            IssueNumber(5),
            &Cause::Sweep,
            own_close,
            false,
        )
        .await;
        assert_eq!(evaluation.outcome, Outcome::Written, "{value}");
        let writes = fake.writes();
        assert_eq!(set_statuses(&writes, 5), vec![status.to_owned()], "{value}");
        assert!(set_fields(&writes, 5).is_empty(), "{value}");

        // A right status is left alone.
        let again = evaluate(
            &fake,
            &settings,
            IssueNumber(5),
            &Cause::Sweep,
            own_close,
            false,
        )
        .await;
        assert_eq!(again.outcome, Outcome::Unchanged, "{value}");
        assert_eq!(fake.writes(), writes, "{value}");
    }
}

/// A tracker whose field reads as a labels conflict of two configured values, passing every
/// other call to an inner fake, which does not model labels.
struct ConflictingField(FakeTracker);

impl TrackerBase for ConflictingField {
    type Error = FakeTrackerError;
}

impl Issues for ConflictingField {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        self.0.fetch_ready().await
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        self.0.read_issue(issue, since).await
    }

    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, Self::Error> {
        self.0.create_sub_item(parent, item).await
    }

    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        self.0.set_issue_type(issue, kind).await
    }

    async fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: IssueState,
    ) -> Result<(), Self::Error> {
        self.0.set_issue_state(issue, state).await
    }
}

impl LabelHistory for ConflictingField {
    async fn read_label_setters(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, FakeTrackerError> {
        self.0.read_label_setters(issue, labels).await
    }
}

impl Links for ConflictingField {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, Self::Error> {
        self.0.read_links(issue).await
    }

    async fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> Result<(), Self::Error> {
        self.0.link_sub_item(parent, child).await
    }

    async fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> Result<(), Self::Error> {
        self.0.link_dependency(issue, blocker).await
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, Self::Error> {
        self.0.read_dependencies(issue, direction).await
    }

    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, Self::Error> {
        self.0.read_sub_issues(issue).await
    }
}

impl Statuses for ConflictingField {
    async fn read_status(&self, issue: IssueNumber) -> Result<Option<String>, Self::Error> {
        self.0.read_status(issue).await
    }

    async fn set_status(&self, issue: IssueNumber, status: String) -> Result<(), Self::Error> {
        self.0.set_status(issue, status).await
    }
}

impl Comments for ConflictingField {
    async fn post_comment(&self, issue: IssueNumber, body: String) -> Result<Comment, Self::Error> {
        self.0.post_comment(issue, body).await
    }
}

impl Fields for ConflictingField {
    async fn read_field(
        &self,
        _issue: IssueNumber,
        _field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        let value = |name: &str| FieldValue {
            field_id: None,
            option_id: None,
            name: name.to_owned(),
        };
        Ok(FieldRead::Conflict(vec![value(QUEUED), value(DONE)]))
    }

    async fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        self.0.set_field(issue, field, option).await
    }
}

/// Has `login` set the trusted label of issue `number`; `None` when who set it is unknown.
fn label_set_by(fake: &FakeTracker, number: u64, login: Option<&str>) {
    fake.put_label_setter(
        &IssueNumber(number),
        "mintswarm",
        login.map_or(SetBy::Unknown, |login| {
            SetBy::Known(LabelSetter {
                login: Login(login.to_owned()),
                bot: login.ends_with("[bot]"),
            })
        }),
    );
}

#[tokio::test]
async fn who_set_the_label_decides_and_the_issues_author_does_not() {
    let settings = settings(StatusMode::Off);
    for (author, setter, trusted) in [
        ("stranger", Some(MAINTAINER), true),
        (MAINTAINER, Some("stranger"), false),
        (MAINTAINER, None, false),
    ] {
        let fake = tracker();
        seed(&fake, 5, true, DONE, &[], 0);
        let mut seeded = issue(5, true, 0, 0);
        seeded.author = Login(author.to_owned());
        fake.add_issue(seeded);
        label_set_by(&fake, 5, setter);
        let evaluation =
            evaluate(&fake, &settings, IssueNumber(5), &no_change(), false, false).await;
        assert_eq!(
            !fake.writes().is_empty(),
            trusted,
            "by {author}, labelled by {setter:?}: {evaluation:?}"
        );
        assert_eq!(evaluation.outcome != Outcome::Skipped, trusted);
    }
}

#[tokio::test]
async fn a_failed_read_of_who_set_the_label_fails_the_evaluation() {
    let fake = tracker();
    seed(&fake, 5, true, DONE, &[], 0);
    fake.fail_next_call(FakeCall::ReadLabelSetters);
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::Off),
        IssueNumber(5),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Failed);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn the_outcome_mapping() {
    let settings = settings(StatusMode::IssueStatus);
    let five = IssueNumber(5);

    // An untrusted issue.
    let fake = tracker();
    seed(&fake, 5, true, DONE, &[], 0);
    let mut unlabelled = issue(5, true, 0, 0);
    unlabelled.labels.clear();
    fake.add_issue(unlabelled);
    let evaluation = evaluate(&fake, &settings, five.clone(), &no_change(), false, false).await;
    assert_eq!(evaluation.outcome, Outcome::Skipped);
    assert!(fake.writes().is_empty());

    // An unconfigured value.
    let fake = tracker();
    seed(&fake, 5, true, "a value nobody configured", &[], 0);
    let evaluation = evaluate(&fake, &settings, five.clone(), &no_change(), false, false).await;
    assert_eq!(evaluation.outcome, Outcome::Skipped);
    assert!(fake.writes().is_empty());

    // A labels conflict.
    let conflict = ConflictingField(tracker());
    seed(&conflict.0, 5, true, DONE, &[], 0);
    let evaluation = evaluate(
        &conflict,
        &settings,
        five.clone(),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Failed);
    assert!(conflict.0.writes().is_empty());

    // A field transport error and a missing option.
    for error in [
        FieldError::Transport("connection reset".to_owned()),
        FieldError::Field(FieldFinding::OptionMissing),
    ] {
        let fake = tracker();
        seed(&fake, 5, true, DONE, &[], 0);
        fake.fail_fields(&five, error.clone());
        let evaluation = evaluate(&fake, &settings, five.clone(), &no_change(), false, false).await;
        assert_eq!(evaluation.outcome, Outcome::Failed, "{error}");
        assert!(fake.writes().is_empty(), "{error}");
    }

    // A value write followed by a status write the tracker refuses.
    let fake = tracker().with_statuses(["Blocked", "Done"]);
    seed(&fake, 5, true, DONE, &[], 0);
    let evaluation = evaluate(&fake, &settings, five.clone(), &no_change(), false, false).await;
    assert_eq!(evaluation.outcome, Outcome::Failed);
    let writes = fake.writes();
    assert_eq!(set_fields(&writes, 5), vec![Some(QUEUED.to_owned())]);
    assert!(set_statuses(&writes, 5).is_empty());
    assert_eq!(evaluation.line["wrote"], serde_json::json!(["value"]));
}

/// Seeds closed issue `number` with the close reason `reason`, the value `value` and the status
/// `status`.
fn seed_closed(fake: &FakeTracker, number: u64, reason: &str, value: &str, status: &str) {
    seed(fake, number, false, value, &[], 0);
    let mut closed = issue(number, false, 0, 0);
    closed.state_reason = Some(reason.to_owned());
    fake.add_issue(closed);
    fake.put_status(&IssueNumber(number), status);
}

#[tokio::test]
async fn a_completed_close_writes_done_once_and_nothing_after() {
    let fake = tracker();
    seed_closed(&fake, 5, "completed", NONE, "In progress");
    let mut plane = plane(fake, StatusMode::IssueStatus);
    plane.on_delivery(&closed(5));
    plane.drain().await;
    let writes = plane.fake.writes();
    assert_eq!(set_fields(&writes, 5), vec![Some(DONE.to_owned())]);
    assert_eq!(set_statuses(&writes, 5), vec!["Done".to_owned()]);

    // A later sweep, and any other cause, of the closed issue writes nothing, even with a wrong
    // status.
    plane.fake.put_status(&IssueNumber(5), "In progress");
    plane.enqueue(IssueNumber(5), Cause::Sweep);
    plane.enqueue(IssueNumber(5), change(3, BlockerChangeKind::Added));
    plane.drain().await;
    assert_eq!(plane.fake.writes(), writes);
    let lines = plane.lines();
    let last = lines.last().unwrap();
    assert_eq!(last["outcome"], "skipped", "{last}");
    assert_eq!(last["detail"], "the issue is closed", "{last}");
}

#[tokio::test]
async fn a_close_as_not_planned_or_a_duplicate_writes_nothing() {
    for (reason, value) in [NONE, QUEUED, DONE]
        .into_iter()
        .flat_map(|value| [("not_planned", value), ("duplicate", value)])
    {
        let fake = tracker();
        seed_closed(&fake, 5, reason, value, "Not planned");
        let mut plane = plane(fake, StatusMode::IssueStatus);
        plane.on_delivery(&closed(5));
        plane.drain().await;
        plane.enqueue(IssueNumber(5), Cause::Sweep);
        plane.drain().await;
        assert!(plane.fake.writes().is_empty(), "{reason} {value}");
        for line in plane.lines() {
            assert_eq!(line["outcome"], "skipped", "{reason} {value}: {line}");
        }
    }
}

// Decomposed parents.

/// A child of `parent`: open, or closed for `reason`.
#[derive(Clone, Copy)]
enum Child {
    Open,
    Closed(&'static str),
}

/// Seeds the issue `number` of `kind`, open or closed as completed, with `value` and `children`
/// as its listed sub-issues, numbered from `number * 10 + 1`, out of a total of `total`.
fn seed_parent(
    fake: &FakeTracker,
    number: u64,
    kind: IssueType,
    open: bool,
    value: &str,
    children: &[Child],
    total: u64,
) {
    let mut parent = issue(number, open, 0, total);
    parent.issue_type = Some(kind);
    if !open {
        parent.state_reason = Some("completed".to_owned());
    }
    fake.add_issue(parent);
    fake.put_field(&IssueNumber(number), field_source(), value);
    let mut links = Vec::new();
    for (index, child) in children.iter().enumerate() {
        let child_number = number * 10 + 1 + index as u64;
        let mut read = issue(child_number, matches!(child, Child::Open), 0, 0);
        if let Child::Closed(reason) = child {
            read.state_reason = Some((*reason).to_owned());
        }
        fake.add_issue(read);
        links.push(Link {
            kind: LinkKind::SubItem,
            number: child_number,
        });
    }
    fake.set_links(&IssueNumber(number), links);
}

/// The issue-state writes of `number`, in order.
fn issue_states(writes: &[FakeWrite], number: u64) -> Vec<IssueState> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::SetIssueState { issue, state } if issue.0 == number => Some(*state),
            _ => None,
        })
        .collect()
}

/// `number`'s value and issue-state writes, in order, by name.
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

const COMPLETED: IssueState = IssueState::Closed(CloseReason::Completed);

#[tokio::test]
async fn the_last_child_done_closes_the_parent_and_writes_done() {
    let fake = tracker();
    let done = Child::Closed("completed");
    seed_parent(
        &fake,
        7,
        IssueType::Plan,
        true,
        IMPLEMENTING,
        &[done, done],
        2,
    );
    let settings = settings(StatusMode::IssueStatus);
    let first = evaluate(
        &fake,
        &settings,
        IssueNumber(7),
        &Cause::Sweep,
        false,
        false,
    )
    .await;
    assert_eq!(first.outcome, Outcome::Written);
    assert_eq!(first.issue_state, Some(COMPLETED));
    assert!(first.fan_out_after);
    assert_eq!(
        parent_writes(&fake.writes(), 7),
        [format!("{COMPLETED:?}"), DONE.to_owned()]
    );
    assert_eq!(set_statuses(&fake.writes(), 7), ["Done"]);
    assert_eq!(first.line["issue_state"], "closed");
    assert_eq!(
        first.line["children"],
        serde_json::json!({ "open": 0, "completed": 2 })
    );
    assert_eq!(
        first.line["wrote"],
        serde_json::json!(["issue_state", "value", "status"])
    );
    // A second run, on the keeper's own close, writes nothing.
    let writes = fake.writes().len();
    let second = evaluate(&fake, &settings, IssueNumber(7), &no_change(), true, true).await;
    assert_eq!(second.outcome, Outcome::Unchanged);
    assert!(!second.fan_out_after);
    assert_eq!(fake.writes().len(), writes);
}

#[tokio::test]
async fn a_parent_with_an_open_child_stays_open_and_implementing() {
    let settings = settings(StatusMode::Off);
    let done = Child::Closed("completed");
    let cases: [(&str, &[Child], u64); 3] = [
        ("a listed open child", &[done, Child::Open], 2),
        ("an unlisted child", &[done], 2),
        (
            "children all dropped",
            &[Child::Closed("not_planned"), Child::Closed("duplicate")],
            2,
        ),
    ];
    for (case, children, total) in cases {
        let fake = tracker();
        seed_parent(
            &fake,
            7,
            IssueType::Plan,
            true,
            IMPLEMENTING,
            children,
            total,
        );
        let evaluation = evaluate(
            &fake,
            &settings,
            IssueNumber(7),
            &Cause::Sweep,
            false,
            false,
        )
        .await;
        assert_eq!(evaluation.outcome, Outcome::Unchanged, "{case}");
        assert!(fake.writes().is_empty(), "{case}");
        assert!(!evaluation.line["children"].is_null(), "{case}");
    }
}

#[tokio::test]
async fn only_an_open_plan_in_implementing_is_closed() {
    let settings = settings(StatusMode::Off);
    let done = Child::Closed("completed");
    for (case, kind, value) in [
        (
            "an implementation issue",
            IssueType::Implementation,
            IMPLEMENTING,
        ),
        ("a plan still in planning", IssueType::Plan, PLANNING),
    ] {
        let fake = tracker();
        seed_parent(&fake, 7, kind, true, value, &[done], 1);
        let evaluation = evaluate(
            &fake,
            &settings,
            IssueNumber(7),
            &Cause::Sweep,
            false,
            false,
        )
        .await;
        assert_eq!(evaluation.outcome, Outcome::Unchanged, "{case}");
        assert!(fake.writes().is_empty(), "{case}");
        assert!(
            evaluation.line["children"].is_null(),
            "{case}: no children read"
        );
    }
}

#[tokio::test]
async fn under_the_children_mark_only_a_closed_plan_completed_is_written() {
    let settings = settings(StatusMode::Off);
    // A closed implementation issue with an open child.
    let fake = tracker();
    seed_parent(
        &fake,
        7,
        IssueType::Implementation,
        false,
        DONE,
        &[Child::Open],
        1,
    );
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), false, true).await;
    assert_eq!(evaluation.outcome, Outcome::Skipped);
    assert_eq!(evaluation.line["detail"], CLOSED);
    assert!(fake.writes().is_empty());
    // A plan closed as not planned, with an open child.
    let fake = tracker();
    seed_parent(&fake, 7, IssueType::Plan, false, DONE, &[Child::Open], 1);
    let mut dropped = issue(7, false, 0, 1);
    dropped.issue_type = Some(IssueType::Plan);
    dropped.state_reason = Some("not_planned".to_owned());
    fake.add_issue(dropped);
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), false, true).await;
    assert_eq!(evaluation.outcome, Outcome::Skipped);
    assert!(fake.writes().is_empty());
    // A closed plan in `done` with no open child: nothing to reopen or finish.
    let fake = tracker();
    seed_parent(
        &fake,
        7,
        IssueType::Plan,
        false,
        DONE,
        &[Child::Closed("completed")],
        1,
    );
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), false, true).await;
    assert_eq!(evaluation.outcome, Outcome::Skipped);
    assert_eq!(evaluation.line["detail"], CLOSED);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn an_open_child_added_to_a_closed_parent_reopens_it_as_implementing() {
    let fake = tracker();
    seed_parent(
        &fake,
        7,
        IssueType::Plan,
        false,
        DONE,
        &[Child::Closed("completed"), Child::Open],
        2,
    );
    let settings = settings(StatusMode::Off);
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), false, true).await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    assert_eq!(evaluation.issue_state, Some(IssueState::Open));
    assert!(evaluation.fan_out_after);
    assert_eq!(
        parent_writes(&fake.writes(), 7),
        [IMPLEMENTING.to_owned(), "Open".to_owned()]
    );
    assert_eq!(evaluation.line["issue_state"], "reopened");
    // The reopen's own evaluation finds an active value: the parent is not made `queued`.
    let writes = fake.writes().len();
    let own = evaluate(&fake, &settings, IssueNumber(7), &no_change(), true, false).await;
    assert_eq!(own.outcome, Outcome::Unchanged);
    assert_eq!(fake.writes().len(), writes);
}

#[tokio::test]
async fn a_parent_closed_by_hand_with_an_open_child_is_reopened_by_its_own_close() {
    let settings = settings(StatusMode::Off);
    let fake = tracker();
    seed_parent(
        &fake,
        7,
        IssueType::Plan,
        false,
        IMPLEMENTING,
        &[Child::Open],
        1,
    );
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), true, false).await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    assert!(set_fields(&fake.writes(), 7).is_empty(), "the value stays");
    assert_eq!(issue_states(&fake.writes(), 7), [IssueState::Open]);
    // Closed as not planned, it stays closed.
    let fake = tracker();
    seed_parent(
        &fake,
        7,
        IssueType::Plan,
        false,
        IMPLEMENTING,
        &[Child::Open],
        1,
    );
    let mut dropped = issue(7, false, 0, 1);
    dropped.issue_type = Some(IssueType::Plan);
    dropped.state_reason = Some("not_planned".to_owned());
    fake.add_issue(dropped);
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), true, false).await;
    assert_eq!(evaluation.outcome, Outcome::Skipped);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn a_parent_closed_in_another_value_with_an_open_child_is_reopened_in_one_evaluation() {
    let settings = settings(StatusMode::Off);
    let fake = tracker();
    seed_parent(&fake, 7, IssueType::Plan, false, BLOCKED, &[Child::Open], 1);
    let evaluation = evaluate(&fake, &settings, IssueNumber(7), &no_change(), true, false).await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    assert_eq!(evaluation.issue_state, Some(IssueState::Open));
    // `implementing` is written before the reopen, and `done` never is.
    assert_eq!(
        parent_writes(&fake.writes(), 7),
        [IMPLEMENTING.to_owned(), "Open".to_owned()]
    );
    // The reopen's own evaluation finds the parent open and `implementing`, and leaves it.
    let writes = fake.writes().len();
    let own = evaluate(&fake, &settings, IssueNumber(7), &no_change(), true, false).await;
    assert_eq!(own.outcome, Outcome::Unchanged);
    assert_eq!(fake.writes().len(), writes);
}

#[tokio::test]
async fn a_written_value_gives_its_transition() {
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[], 0);
    let before = SystemTime::now();
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::Off),
        IssueNumber(5),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    let transition = evaluation.transition.expect("a value was written");
    assert_eq!(transition.from, BLOCKED);
    assert_eq!(transition.to, QUEUED);
    assert!(transition.at >= before);
    assert_eq!(transition.kind, Some(IssueType::Implementation));
    assert_eq!(transition.labels, ["mintswarm"]);
}

#[tokio::test]
async fn an_unchanged_value_gives_no_transition() {
    let fake = tracker();
    seed(&fake, 5, true, QUEUED, &[], 0);
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::Off),
        IssueNumber(5),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Unchanged);
    assert_eq!(evaluation.transition, None);
}

#[tokio::test]
async fn a_failure_after_the_value_write_keeps_the_transition() {
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[], 0);
    fake.fail_next_call(FakeCall::SetStatus);
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::IssueStatus),
        IssueNumber(5),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Failed);
    assert_eq!(set_fields(&fake.writes(), 5), vec![Some(QUEUED.to_owned())]);
    let transition = evaluation.transition.expect("the value write is kept");
    assert_eq!(
        (transition.from.as_str(), transition.to.as_str()),
        (BLOCKED, QUEUED)
    );
}

#[tokio::test]
async fn a_restarted_evaluation_gives_the_transition_of_its_second_pass() {
    // The value moves from `blocked` to `done` after the first read, so the evaluation starts
    // again once and writes from `done`.
    let fake = tracker();
    seed(&fake, 5, true, BLOCKED, &[], 0);
    fake.script_field_changes(&IssueNumber(5), field_source(), vec![Some(DONE.to_owned())]);
    let evaluation = evaluate(
        &fake,
        &settings(StatusMode::Off),
        IssueNumber(5),
        &no_change(),
        false,
        false,
    )
    .await;
    assert_eq!(evaluation.outcome, Outcome::Written);
    let transition = evaluation.transition.expect("the second pass wrote");
    assert_eq!(
        (transition.from.as_str(), transition.to.as_str()),
        (DONE, QUEUED)
    );
}
