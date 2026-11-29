//! The per-repository queue and its one worker, design §6, shared by state-sync and approvals
//! (design #548 §5): one queue per repository, never one per evaluator.
//!
//! [`StateSync`] is the hand-off: it holds no tracker, so [`StateSync::on_delivery`] cannot call
//! one. It reduces the event for state-sync and for approvals and the keeper, merges the
//! entries into a set of issue and pull request numbers kept in arrival order, and wakes the
//! worker. A number already queued absorbs the new causes and keeps its place.
//!
//! [`Worker`] owns the tracker and takes one number at a time, oldest first, running each
//! evaluator the entry has a cause for: state-sync first, then approvals. Before state-sync
//! evaluates an issue marked for fan-out, it queues the issues that one blocks. Each triggered
//! state-sync evaluation is queued again once after [`SETTLE`], without its cause, from one
//! FIFO of deadlines: the delay is constant, so the deadlines are already in order. The settle
//! repeat and the requeue of a deferred evaluation carry the state-sync cause only. A pull
//! request's cause is queued, but no evaluator runs on it yet. An entry's `label` carries the
//! sender of a `plan approved` label to the approvals evaluation.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use mintswarm_config::PLAN_APPROVED;
use mintswarm_domain::field::{FieldSource, LabelPattern};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{
    ArtifactReads, Assignments, Collaborators, CommentEdits, Comments, Direction, Fields, Issues,
    Links, Reactions, Statuses,
};
use mintswarm_proto::watch::v1::WatchEvent;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::evaluate::{Outcome, Settings, evaluate};
use super::rule::{BlockerChange, BlockerChangeKind, Cause};
use super::trigger;
use crate::approvals::evaluate as approvals_evaluate;
use crate::approvals::trigger::{self as approvals_trigger, ApprovalCause, Sender};

/// How long after a triggered evaluation the issue is evaluated once more.
pub const SETTLE: Duration = Duration::from_secs(60);

/// Where each evaluation's JSON line goes, state-sync's and approvals' alike, told apart by the
/// line's `evaluator`; by default a `tracing` event of target `state_sync`.
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// One queued number's reasons to be evaluated, by each evaluator that runs on it.
///
/// The queue is shared: an issue may carry a state-sync cause, an approvals cause or both, and
/// a pull request carries the PR cause. The worker runs state-sync first, then approvals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Why state-sync evaluates the issue; `None` when it does not.
    pub cause: Option<Cause>,
    /// Why approvals evaluate the issue; `None` when they do not.
    pub approvals: Option<ApprovalCause>,
    /// Who added the `plan approved` label, from a `labeled` delivery; `None` otherwise.
    pub label: Option<Sender>,
    /// Whether the number is a pull request the keeper evaluates.
    pub pull: bool,
    /// Set when the issue itself was closed or reopened: the worker first queues the issues it
    /// blocks, each with the issue's close or reopen as its blocker change, as the issue's
    /// state read at fan-out time gives it.
    pub fan_out: bool,
    /// Whether this is the settle repeat of a triggered evaluation, which is never repeated.
    pub repeat: bool,
    /// Whether the entry was already queued again after a value that kept moving.
    pub requeued: bool,
}

impl Entry {
    /// A triggered entry carrying `blocker_changes`, not a repeat.
    pub fn triggered(blocker_changes: Vec<BlockerChange>) -> Self {
        Self::of(Cause::Triggered { blocker_changes })
    }

    /// An entry with the state-sync `cause`, unmarked.
    pub fn of(cause: Cause) -> Self {
        Self {
            cause: Some(cause),
            ..Self::none()
        }
    }

    /// An entry with the approvals `cause` only.
    pub fn approvals(cause: ApprovalCause) -> Self {
        Self {
            approvals: Some(cause),
            ..Self::none()
        }
    }

    /// An entry with the approvals cause [`ApprovalCause::Triggered`] carrying the `sender` of
    /// a `plan approved` label.
    pub fn labeled(sender: Sender) -> Self {
        Self {
            approvals: Some(ApprovalCause::Triggered),
            label: Some(sender),
            ..Self::none()
        }
    }

    /// An entry with the PR cause only.
    pub fn pull() -> Self {
        Self {
            pull: true,
            ..Self::none()
        }
    }

    /// An entry with no cause.
    fn none() -> Self {
        Self {
            cause: None,
            approvals: None,
            label: None,
            pull: false,
            fan_out: false,
            repeat: false,
            requeued: false,
        }
    }

    /// Absorbs `other` into this entry.
    ///
    /// A side without a state-sync cause leaves the other's. Blocker changes are a set union by
    /// blocker, repository and change, kept in arrival order. A triggered cause absorbs a
    /// sweep. A fan-out mark survives. The merged entry is a repeat when either side is one and
    /// neither is a triggered non-repeat, so a repeat absorbed by a sweep stays a repeat, and
    /// `requeued` is set when either is. The approvals cause is the stronger of the two, and
    /// the PR cause is kept when either side has it. The label's sender is `other`'s when it
    /// has one, else this entry's, so the later label wins whatever the causes.
    pub fn merge(&mut self, other: Entry) {
        let fresh =
            |entry: &Entry| matches!(entry.cause, Some(Cause::Triggered { .. })) && !entry.repeat;
        let repeat = (self.repeat || other.repeat) && !fresh(self) && !fresh(&other);
        self.cause = match (self.cause.take(), other.cause) {
            (None, cause) | (cause, None) => cause,
            (Some(ours), Some(theirs)) => Some(merge_causes(ours, theirs)),
        };
        self.approvals = self.approvals.max(other.approvals);
        self.label = other.label.or_else(|| self.label.take());
        self.pull = self.pull || other.pull;
        self.fan_out = self.fan_out || other.fan_out;
        self.repeat = repeat;
        self.requeued = self.requeued || other.requeued;
    }
}

/// Two state-sync causes as one.
fn merge_causes(ours: Cause, theirs: Cause) -> Cause {
    match (ours, theirs) {
        (Cause::Sweep, Cause::Sweep) => Cause::Sweep,
        (Cause::Sweep, triggered @ Cause::Triggered { .. })
        | (triggered @ Cause::Triggered { .. }, Cause::Sweep) => triggered,
        (
            Cause::Triggered {
                blocker_changes: mut ours,
            },
            Cause::Triggered {
                blocker_changes: theirs,
            },
        ) => {
            for change in theirs {
                let known = ours.iter().any(|known| {
                    known.blocker == change.blocker
                        && known.change == change.change
                        && known.repository.eq_ignore_ascii_case(&change.repository)
                });
                if !known {
                    ours.push(change);
                }
            }
            Cause::Triggered {
                blocker_changes: ours,
            }
        }
    }
}

/// The queued issues, in arrival order.
#[derive(Debug, Default)]
struct Queue {
    entries: HashMap<IssueNumber, Entry>,
    order: VecDeque<IssueNumber>,
}

impl Queue {
    fn push(&mut self, issue: IssueNumber, entry: Entry) {
        match self.entries.get_mut(&issue) {
            Some(queued) => queued.merge(entry),
            None => {
                self.order.push_back(issue.clone());
                self.entries.insert(issue, entry);
            }
        }
    }

    fn pop(&mut self) -> Option<(IssueNumber, Entry)> {
        while let Some(issue) = self.order.pop_front() {
            if let Some(entry) = self.entries.remove(&issue) {
                return Some((issue, entry));
            }
        }
        None
    }
}

/// What the hand-off and the worker share.
#[derive(Debug, Default)]
struct Shared {
    queue: Mutex<Queue>,
    notify: Notify,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        // The queue is consistent after every statement, so a panic elsewhere leaves it usable.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, entries: impl IntoIterator<Item = (IssueNumber, Entry)>) {
        let mut pushed = false;
        {
            let mut queue = self.queue();
            for (issue, entry) in entries {
                queue.push(issue, entry);
                pushed = true;
            }
        }
        if pushed {
            // Keeps a permit when the worker is not waiting, so no wake-up is lost.
            self.notify.notify_one();
        }
    }
}

/// The hand-off into one repository's queue.
#[derive(Clone, Debug)]
pub struct StateSync {
    repository: String,
    /// The `plan approved` label in labels mode; `None` in field mode.
    plan_approved: Option<String>,
    shared: Arc<Shared>,
}

impl StateSync {
    /// The hand-off for `settings.repository` and the worker that drains it with `tracker`.
    ///
    /// `settings.peer_logins` must not repeat `settings.bot`.
    pub fn new<T>(tracker: Arc<T>, settings: Settings) -> (Self, Worker<T>) {
        debug_assert!(
            !settings
                .peer_logins
                .iter()
                .any(|peer| peer.0.eq_ignore_ascii_case(&settings.bot.0)),
            "a peer login repeats the bot's"
        );
        let shared = Arc::new(Shared::default());
        let plan_approved = match &settings.state.source {
            FieldSource::Labels { label } => {
                LabelPattern::new(label).map(|pattern| pattern.label(PLAN_APPROVED))
            }
            FieldSource::Field { .. } => None,
        };
        let handle = Self {
            repository: settings.repository.clone(),
            plan_approved,
            shared: Arc::clone(&shared),
        };
        let worker = Worker {
            tracker,
            settings,
            shared,
            settle: VecDeque::new(),
            sink: Arc::new(|line: &str| tracing::info!(target: "state_sync", "{line}")),
        };
        (handle, worker)
    }

    /// Reduces `event` for state-sync and for approvals and the keeper, and queues the
    /// entries, without waiting and without any tracker call.
    pub fn on_delivery(&self, event: &WatchEvent) {
        let state_sync = trigger::reduce(event, &self.repository);
        let approvals =
            approvals_trigger::reduce(event, &self.repository, self.plan_approved.as_deref());
        self.shared.push(state_sync.into_iter().chain(approvals));
    }

    /// Queues `issue` with `cause`, merged into its entry when it is already queued.
    pub fn enqueue(&self, issue: IssueNumber, cause: Cause) {
        self.shared.push([(issue, Entry::of(cause))]);
    }

    /// How many issues are queued.
    pub fn queued(&self) -> usize {
        self.shared.queue().entries.len()
    }
}

/// The one worker of a repository's queue.
pub struct Worker<T> {
    tracker: Arc<T>,
    settings: Settings,
    shared: Arc<Shared>,
    /// The settle repeats, by deadline, each with the fan-out mark it keeps.
    settle: VecDeque<(Instant, IssueNumber, bool)>,
    sink: Sink,
}

impl<T> Worker<T>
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
        + ArtifactReads,
{
    /// The worker writing each evaluation's line to `sink` instead of the default `tracing` event.
    #[must_use]
    pub fn with_sink(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }

    /// Evaluates until nothing is queued and no settle repeat is due at the current time,
    /// then returns.
    pub async fn drain(&mut self) {
        loop {
            self.release_due(Instant::now());
            let next = self.shared.queue().pop();
            let Some((issue, entry)) = next else {
                return;
            };
            self.process(issue, entry).await;
        }
    }

    /// Drains, then waits for a hand-off or the next settle deadline, for ever.
    pub async fn run(mut self) {
        let shared = Arc::clone(&self.shared);
        loop {
            self.drain().await;
            match self.settle.front() {
                Some((deadline, _, _)) => {
                    let deadline = *deadline;
                    tokio::select! {
                        () = shared.notify.notified() => {}
                        () = tokio::time::sleep_until(deadline) => {}
                    }
                }
                None => shared.notify.notified().await,
            }
        }
    }

    /// Queues every settle repeat due at `now` as a repeat without a cause.
    fn release_due(&mut self, now: Instant) {
        let mut due = Vec::new();
        while self
            .settle
            .front()
            .is_some_and(|(deadline, _, _)| *deadline <= now)
        {
            if let Some((_, issue, fan_out)) = self.settle.pop_front() {
                let mut entry = Entry::triggered(Vec::new());
                entry.fan_out = fan_out;
                entry.repeat = true;
                due.push((issue, entry));
            }
        }
        if !due.is_empty() {
            let mut queue = self.shared.queue();
            for (issue, entry) in due {
                queue.push(issue, entry);
            }
        }
    }

    /// Runs each evaluator one entry has a cause for, in order: state-sync, then approvals.
    /// A PR cause is queued but not evaluated yet.
    async fn process(&mut self, issue: IssueNumber, entry: Entry) {
        if let Some(cause) = entry.cause.clone() {
            self.sync(issue.clone(), &entry, cause).await;
        }
        if let Some(cause) = entry.approvals {
            let line = approvals_evaluate::evaluate(
                &*self.tracker,
                &self.settings,
                issue,
                cause,
                entry.label.as_ref(),
            )
            .await;
            (self.sink)(&line.to_string());
        }
    }

    /// Fans out, evaluates and logs one state-sync cause, then queues its requeue or settle
    /// repeat, each with the state-sync cause only.
    async fn sync(&mut self, issue: IssueNumber, entry: &Entry, cause: Cause) {
        let fan_out = if entry.fan_out {
            Some(self.fan_out(&issue).await)
        } else {
            None
        };
        let mut evaluation = evaluate(&*self.tracker, &self.settings, issue.clone(), &cause).await;
        evaluation.line["fan_out"] = match &fan_out {
            None => serde_json::Value::Null,
            Some(Ok(())) => "done".into(),
            Some(Err(_)) => "failed".into(),
        };
        if let Some(Err(error)) = &fan_out {
            evaluation.line["fan_out_error"] = error.as_str().into();
        }
        evaluation.line["repeat"] = entry.repeat.into();
        (self.sink)(&evaluation.line.to_string());

        // A failed fan-out keeps its mark, so the repeat reads the blocked issues again.
        let keep_mark = matches!(fan_out, Some(Err(_)));
        if evaluation.outcome == Outcome::Deferred {
            if !entry.requeued {
                let mut again = Entry::of(cause);
                again.fan_out = keep_mark;
                again.repeat = entry.repeat;
                again.requeued = true;
                self.shared.push([(issue, again)]);
            }
            return;
        }
        if matches!(cause, Cause::Triggered { .. }) && !entry.repeat {
            self.settle
                .push_back((Instant::now() + SETTLE, issue, keep_mark));
        }
    }

    /// Queues every issue `issue` blocks in the same repository, with the close or reopen of
    /// `issue` as its cause: `Reopened` when the issue reads open now, `Closed` otherwise, so
    /// deliveries out of order give the change the facts show.
    async fn fan_out(&self, issue: &IssueNumber) -> Result<(), String> {
        let read = self
            .tracker
            .read_issue(issue.clone(), None)
            .await
            .map_err(|error| error.to_string())?;
        let change = if read.issue.state.eq_ignore_ascii_case("open") {
            BlockerChangeKind::Reopened
        } else {
            BlockerChangeKind::Closed
        };
        let blocked = self
            .tracker
            .read_dependencies(issue.clone(), Direction::Blocking)
            .await
            .map_err(|error| error.to_string())?;
        let entries: Vec<(IssueNumber, Entry)> = blocked
            .into_iter()
            .filter(|dependency| {
                dependency
                    .repository
                    .eq_ignore_ascii_case(&self.settings.repository)
            })
            .map(|dependency| {
                let cause = vec![BlockerChange {
                    blocker: issue.clone(),
                    repository: self.settings.repository.clone(),
                    change,
                }];
                (dependency.number, Entry::triggered(cause))
            })
            .collect();
        self.shared.push(entries);
        Ok(())
    }
}
