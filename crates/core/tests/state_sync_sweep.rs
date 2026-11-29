//! The reconcile sweep: its listings with and without a checkpoint, the checkpoint stored only
//! after a clean sweep, one follow-up for any number of triggers during a sweep, and the
//! pending set retried on a timer and at the next sweep.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_config::{
    Action, ActionTable, ActionTrust, BLOCKED, DONE, People, QUEUED, REQUIRED_OPTIONS, StateOption,
    StateSettings, StatusMode, Trust, TrustMatch,
};
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::state_sync::rule::Cause;
use mintswarm_core::state_sync::store::{CheckpointStore, MemoryCheckpoints};
use mintswarm_core::state_sync::sweep::{Listing, SweepOutcome};
use mintswarm_core::state_sync::{Settings, StateSync, Sweeper, Worker};
use mintswarm_core::testing::tracker::{FakeTracker, FakeTrackerError};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Issue, IssueType, Login};
use mintswarm_github::{IssueList, IssueQuery, IssueState};
use serde_json::Value;

const REPO: &str = "mintswarm/mintswarm";
const BOT: &str = "bee[bot]";
const MAINTAINER: &str = "maintainer";
const LABEL: &str = "mintswarm";
const OLD: &str = "2026-11-20T08:00:00Z";
const FIRST: &str = "2026-11-29T10:00:00Z";
const SECOND: &str = "2026-11-29T11:00:00Z";

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn trust() -> Trust {
    Trust {
        labels: vec![LABEL.to_owned()],
        authors: vec![Login(MAINTAINER.to_owned())],
        r#match: TrustMatch::Any,
    }
}

fn settings() -> Settings {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
    };
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: trust(),
        state: StateSettings {
            source: field_source(),
            status: StatusMode::Off,
            options: REQUIRED_OPTIONS
                .iter()
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        },
        actions: ActionTable::default()
            .with(Action::ApprovePlan, owner.clone())
            .with(Action::ApproveDesign, owner.clone())
            .with(Action::ApproveDecomposition, owner),
    }
}

/// An open issue `number` holding `value`, with `labels`, opened by `author`.
fn issue(number: u64, labels: &[&str], author: &str) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        issue_type: Some(IssueType::Implementation),
        author: Login(author.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        sub_issues: 0,
        blocked_by: 0,
    }
}

/// Seeds an open, labelled issue by the maintainer holding `value`, with no blockers.
fn seed(fake: &FakeTracker, number: u64, value: &str) {
    fake.add_issue(issue(number, &[LABEL], MAINTAINER));
    fake.put_field(&IssueNumber(number), field_source(), value);
}

/// The hand-off, its worker, the fake and the checkpoints, with the worker's lines kept.
struct Rig {
    fake: Arc<FakeTracker>,
    store: Arc<MemoryCheckpoints>,
    sync: StateSync,
    worker: Worker<FakeTracker>,
    lines: Arc<Mutex<Vec<Value>>>,
}

fn rig(fake: FakeTracker) -> Rig {
    let fake = Arc::new(fake);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink_lines = Arc::clone(&lines);
    let (sync, worker) = StateSync::new(Arc::clone(&fake), settings());
    let worker = worker.with_sink(Arc::new(move |line: &str| {
        sink_lines
            .lock()
            .unwrap()
            .push(serde_json::from_str(line).unwrap());
    }));
    Rig {
        fake,
        store: Arc::new(MemoryCheckpoints::new()),
        sync,
        worker,
        lines,
    }
}

fn tracker() -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.to_owned()));
    fake.set_now(FIRST);
    fake
}

impl Rig {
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

    fn lines_of(&self, number: u64) -> Vec<Value> {
        self.lines()
            .into_iter()
            .filter(|line| line["issue"] == number)
            .collect()
    }

    async fn checkpoint(&self) -> Option<String> {
        self.store.load(REPO).await.unwrap()
    }

    /// Runs one sweep under `trust` listing through `listing`, as its own task, while this
    /// task drives the worker, and returns what it did.
    async fn sweep_with<L: Listing + 'static>(
        &mut self,
        listing: Arc<L>,
        trust: Trust,
    ) -> SweepOutcome {
        let (_, sweeper) = Sweeper::new(self.sync.clone(), listing, Arc::clone(&self.store), trust);
        let task = tokio::spawn(async move { sweeper.sweep_once().await });
        for _ in 0..1000 {
            tokio::task::yield_now().await;
            self.worker.drain().await;
            if task.is_finished() {
                return task.await.unwrap();
            }
        }
        panic!("the sweep did not finish");
    }

    async fn sweep(&mut self) -> SweepOutcome {
        self.sweep_with(Arc::clone(&self.fake), trust()).await
    }
}

fn query(state: IssueState, since: Option<&str>, by: By) -> IssueQuery {
    let (labels, creator) = match by {
        By::Label => (vec![LABEL.to_owned()], None),
        By::Author => (Vec::new(), Some(Login(MAINTAINER.to_owned()))),
    };
    IssueQuery {
        state,
        since: since.map(str::to_owned),
        labels,
        creator,
    }
}

#[derive(Clone, Copy)]
enum By {
    Label,
    Author,
}

#[tokio::test(start_paused = true)]
async fn a_sweep_without_a_checkpoint_lists_all_with_no_since() {
    let fake = tracker();
    seed(&fake, 7, QUEUED);
    let mut rig = rig(fake);
    rig.sweep().await;
    assert_eq!(
        rig.fake.listings(),
        vec![
            query(IssueState::All, None, By::Label),
            query(IssueState::All, None, By::Author),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_sweep_with_a_checkpoint_lists_since_the_stored_value() {
    let fake = tracker();
    seed(&fake, 7, QUEUED);
    let mut rig = rig(fake);
    rig.store.advance(REPO, OLD).await.unwrap();
    rig.sweep().await;
    assert_eq!(
        rig.fake.listings(),
        vec![
            query(IssueState::Open, None, By::Label),
            query(IssueState::Open, None, By::Author),
            query(IssueState::All, Some(OLD), By::Label),
            query(IssueState::All, Some(OLD), By::Author),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_clean_sweep_stores_the_first_listings_date() {
    let fake = tracker();
    seed(&fake, 7, QUEUED);
    seed(&fake, 8, BLOCKED);
    let mut rig = rig(fake);
    let outcome = rig.sweep().await;
    assert_eq!(
        outcome,
        SweepOutcome {
            listed: 2,
            clean: true,
            stored: Some(FIRST.to_owned()),
        }
    );
    assert_eq!(rig.checkpoint().await.as_deref(), Some(FIRST));
    assert_eq!(rig.lines_of(7).len(), 1);
    assert_eq!(rig.lines_of(8)[0]["value_after"], QUEUED);
    assert_eq!(rig.lines_of(8)[0]["cause"], "sweep");

    rig.fake.set_now(SECOND);
    let outcome = rig.sweep().await;
    assert_eq!(outcome.stored.as_deref(), Some(SECOND));
    assert_eq!(rig.checkpoint().await.as_deref(), Some(SECOND));
}

#[tokio::test(start_paused = true)]
async fn a_failed_evaluation_keeps_the_old_checkpoint() {
    let fake = tracker();
    seed(&fake, 7, QUEUED);
    seed(&fake, 8, QUEUED);
    fake.unreadable(&IssueNumber(8));
    let mut rig = rig(fake);
    rig.store.advance(REPO, OLD).await.unwrap();
    let outcome = rig.sweep().await;
    assert!(!outcome.clean);
    assert_eq!(outcome.stored, None);
    assert_eq!(rig.lines_of(8)[0]["outcome"], "failed");
    assert_eq!(rig.checkpoint().await.as_deref(), Some(OLD));
}

/// The scripted value changes `names`, one applied after each read of the value.
fn moves(names: &[&str]) -> Vec<Option<String>> {
    names.iter().map(|name| Some((*name).to_owned())).collect()
}

#[tokio::test(start_paused = true)]
async fn a_deferred_evaluation_keeps_the_old_checkpoint() {
    let fake = tracker();
    seed(&fake, 5, BLOCKED);
    // Both evaluations see the value move twice; it then rests at `queued`.
    fake.script_field_changes(
        &IssueNumber(5),
        field_source(),
        moves(&[DONE, BLOCKED, DONE, BLOCKED, DONE, BLOCKED, DONE, QUEUED]),
    );
    let mut rig = rig(fake);
    rig.store.advance(REPO, OLD).await.unwrap();
    let outcome = rig.sweep().await;
    assert!(!outcome.clean);
    assert_eq!(outcome.stored, None);
    let outcomes: Vec<Value> = rig
        .lines_of(5)
        .into_iter()
        .map(|line| line["outcome"].clone())
        .collect();
    assert_eq!(outcomes, vec!["deferred", "deferred"]);
    assert_eq!(rig.checkpoint().await.as_deref(), Some(OLD));
}

#[tokio::test(start_paused = true)]
async fn a_sweep_member_deferred_once_then_unchanged_completes_clean() {
    let fake = tracker();
    seed(&fake, 5, BLOCKED);
    // Only the first evaluation sees the value move, twice; it then rests at `queued`.
    fake.script_field_changes(
        &IssueNumber(5),
        field_source(),
        moves(&[DONE, BLOCKED, DONE, QUEUED]),
    );
    let mut rig = rig(fake);
    rig.store.advance(REPO, OLD).await.unwrap();
    let outcome = rig.sweep().await;
    let outcomes: Vec<Value> = rig
        .lines_of(5)
        .into_iter()
        .map(|line| line["outcome"].clone())
        .collect();
    assert_eq!(outcomes, vec!["deferred", "unchanged"]);
    assert!(outcome.clean);
    assert_eq!(outcome.stored.as_deref(), Some(FIRST));
    assert_eq!(rig.checkpoint().await.as_deref(), Some(FIRST));
}

/// Yields until `done` holds, at most a thousand times.
async fn yield_until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never: {what}");
}

#[tokio::test(start_paused = true)]
async fn gaps_during_a_sweep_give_exactly_one_follow_up() {
    let fake = tracker();
    seed(&fake, 7, QUEUED);
    let mut rig = rig(fake);
    let (trigger, sweeper) = Sweeper::new(
        rig.sync.clone(),
        Arc::clone(&rig.fake),
        Arc::clone(&rig.store),
        trust(),
    );
    let running = tokio::spawn(sweeper.run());
    trigger.trigger();
    let fake = Arc::clone(&rig.fake);
    yield_until("the first sweep lists", || fake.listings().len() == 2).await;
    let sync = rig.sync.clone();
    yield_until("the first sweep queues", || sync.queued() == 1).await;

    // The first sweep waits on the worker while three gaps arrive.
    for _ in 0..3 {
        trigger.trigger();
    }
    rig.worker.drain().await;
    // The first sweep stored a checkpoint, so the follow-up lists four times.
    yield_until("the follow-up lists", || fake.listings().len() == 6).await;
    yield_until("the follow-up queues", || sync.queued() == 1).await;
    rig.worker.drain().await;

    tokio::time::advance(Duration::from_secs(1)).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        rig.worker.drain().await;
    }
    assert_eq!(rig.fake.listings().len(), 6, "exactly two sweeps listed");
    assert_eq!(rig.checkpoint().await.as_deref(), Some(FIRST));
    assert_eq!(rig.lines_of(7).len(), 2);
    running.abort();
}

#[tokio::test(start_paused = true)]
async fn the_pending_set_is_retried_every_five_minutes_and_at_the_next_sweep() {
    let fake = tracker();
    seed(&fake, 8, QUEUED);
    fake.unreadable(&IssueNumber(8));
    let mut rig = rig(fake);
    let outcome = rig.sweep().await;
    assert!(!outcome.clean);
    assert_eq!(rig.lines_of(8).len(), 1);

    tokio::time::advance(PENDING_RETRY - Duration::from_secs(1)).await;
    rig.worker.drain().await;
    assert_eq!(rig.lines_of(8).len(), 1, "not yet due");

    tokio::time::advance(Duration::from_secs(1)).await;
    rig.worker.drain().await;
    let lines = rig.lines_of(8);
    assert_eq!(lines.len(), 2, "the first timed retry");
    assert_eq!(lines[1]["outcome"], "failed");

    tokio::time::advance(PENDING_RETRY).await;
    rig.worker.drain().await;
    let lines = rig.lines_of(8);
    assert_eq!(lines.len(), 3, "the second timed retry");
    assert_eq!(lines[2]["outcome"], "failed");

    // No listing returns the issue any more; the fake keeps it unreadable.
    rig.fake.add_issue(issue(8, &[], "someone"));
    let outcome = rig.sweep().await;
    assert_eq!(outcome.listed, 0);
    assert!(!outcome.clean);
    let lines = rig.lines_of(8);
    assert_eq!(lines.len(), 4, "the retry at the sweep");
    assert_eq!(lines[3]["cause"], "sweep");
}

/// A listing over the fake that makes every listing after the first fail.
struct FailAfterFirst {
    fake: Arc<FakeTracker>,
}

impl Listing for FailAfterFirst {
    type Error = FakeTrackerError;

    async fn list_issues(&self, query: &IssueQuery) -> Result<IssueList, Self::Error> {
        let list = self.fake.list_issues(query).await;
        self.fake.fail_listings();
        list
    }
}

#[tokio::test(start_paused = true)]
async fn a_listing_error_queues_what_was_listed_and_keeps_the_checkpoint() {
    let fake = tracker();
    seed(&fake, 7, BLOCKED);
    // Only the author listings return issue 9, and they fail.
    fake.add_issue(issue(9, &[], MAINTAINER));
    fake.put_field(&IssueNumber(9), field_source(), BLOCKED);
    let mut rig = rig(fake);
    rig.store.advance(REPO, OLD).await.unwrap();
    let listing = Arc::new(FailAfterFirst {
        fake: Arc::clone(&rig.fake),
    });
    let outcome = rig.sweep_with(listing, trust()).await;
    assert_eq!(rig.fake.listings().len(), 4);
    assert_eq!(outcome.listed, 1);
    assert!(!outcome.clean);
    assert_eq!(outcome.stored, None);
    assert_eq!(rig.lines_of(7)[0]["value_after"], QUEUED);
    assert!(rig.lines_of(9).is_empty());
    assert_eq!(rig.checkpoint().await.as_deref(), Some(OLD));
}

#[tokio::test(start_paused = true)]
async fn an_empty_trust_lists_nothing_and_stores_nothing() {
    let fake = tracker();
    seed(&fake, 7, QUEUED);
    seed(&fake, 8, QUEUED);
    fake.unreadable(&IssueNumber(8));
    let mut rig = rig(fake);
    rig.store.advance(REPO, OLD).await.unwrap();
    // A failed evaluation fills the pending set.
    rig.sync.enqueue(IssueNumber(8), Cause::Sweep);
    rig.worker.drain().await;
    assert_eq!(rig.lines_of(8).len(), 1);

    let empty = Trust {
        labels: Vec::new(),
        authors: Vec::new(),
        r#match: TrustMatch::Any,
    };
    let outcome = rig.sweep_with(Arc::clone(&rig.fake), empty).await;
    assert!(rig.fake.listings().is_empty());
    assert_eq!(outcome.listed, 0);
    assert_eq!(outcome.stored, None);
    assert_eq!(rig.lines_of(8).len(), 2, "the pending entry is retried");
    assert!(rig.lines_of(7).is_empty());
    assert_eq!(rig.checkpoint().await.as_deref(), Some(OLD));

    // Under `match: all`, authors alone list nothing either.
    let authors_only = Trust {
        labels: Vec::new(),
        authors: vec![Login(MAINTAINER.to_owned())],
        r#match: TrustMatch::All,
    };
    let outcome = rig.sweep_with(Arc::clone(&rig.fake), authors_only).await;
    assert!(rig.fake.listings().is_empty());
    assert_eq!(outcome.stored, None);
    assert_eq!(rig.checkpoint().await.as_deref(), Some(OLD));
}
