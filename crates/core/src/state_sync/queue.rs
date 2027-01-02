//! The `evaluate` jobs, design §6, shared by state-sync and approvals (design #548 §5): one job
//! per tracker number of a project on the Postgres job queue, under [`evaluate_key`], never one
//! per evaluator. Nothing of an evaluation is kept in memory between jobs.
//!
//! [`StateSync`] is the hand-off: it holds no tracker, so [`StateSync::on_delivery`] cannot call
//! one. It reduces the delivery with [`trigger::reduce`] to the numbers it names, with the
//! entries of state-sync and of the pick-up write that sets an issue to `queued`, and, once
//! [`StateSync::with_approvals`] switches them on, of approvals and the keeper, each number's
//! entries merged with [`Entry::merge`]. It plans each number at [`TRIGGERED_PRIORITY`]:
//!
//! - **The pair.** A number with an entry gets its `reconcile` and its `evaluate`, blocked by the
//!   `reconcile` through a `pipeline` edge, in one transaction ([`plan_pair`]), so the
//!   evaluation runs once the number's DAG row is current. `reconcile` never plans `evaluate`.
//! - **The `reconcile` alone.** A number with no entry, which state-sync does not act on, gets
//!   its `reconcile` only, as does every number of a hand-off without an evaluator
//!   ([`StateSync::reconcile_only`]), for a project without `tracker.state`.
//! - **The `evaluate` alone.** A pull request, whose entry has the PR cause only, gets its
//!   `evaluate` only.
//! - **The `reconcile_pull`.** A pull request [`trigger::reduce_pull`] names in one of the
//!   project's code repositories, which [`StateSync::with_code_repositories`] gives, gets its
//!   `reconcile_pull`, raised as a held evaluation is, with no edge to any `evaluate`.
//!
//! A delivery whose subject is an item of one of the project's source trackers, which
//! [`StateSync::with_source_repositories`] gives, plans no pick-up and no approvals cause: a
//! source tracker's items, comments and approvals never admit, approve or steer. The reconciles
//! it names and its `reconcile_pull` stay.
//!
//! The sweep plans its evaluations at the lower [`SWEEP_PRIORITY`], and [`plan_evaluate`] and
//! [`plan_pair`] raise a held job to the priority of the planner that merges into it, in the
//! coalesce's transaction, so a triggered evaluation never waits behind a sweep's backlog. A
//! number whose job is waiting absorbs the new causes, and becomes ready at once; one whose job
//! is running gets `rerun`, so it runs once more after the current attempt.
//!
//! An [`Entry`] travels as the job's payload ([`Entry::to_payload`]), with one top-level key per
//! cause, each holding the id of the hand-off that set it, so the queue's shallow merge of
//! payloads gives [`Entry::merge`]'s result, and the carry rule of a completion keeps exactly the
//! causes that arrived during the attempt. The ids of the deliveries that gave the state-sync
//! cause travel the same way, one `delivery:<id>` key each.
//!
//! [`EvaluateHandler`] runs each job: it decodes the payload ([`Entry::from_payload`]) and runs
//! the project's [`Evaluator`]. The evaluator first takes its write handle from the project's
//! handle registry ([`TrackerHandles::tracking`]): a tracker key that names a source tracker
//! refuses the job under the never-retry class ([`tracking_failure`]) before any read or write,
//! so no evaluator ever writes to a source. It then fans out, then runs state-sync, then approvals when
//! [`Evaluator::with_approvals`] switches them on. After an entry with an approvals cause it plans
//! the issue's assignment job when the issue has an open interaction that assigns someone, since
//! the approvals' release at a decision also removes that person ([`crate::executor::effect`]).
//! It plans the issues a fan-out names, fails the attempt when state-sync ended `failed` or `deferred`, or when
//! the approvals line asks for a `retry` (one of its reads or writes failed in a way that may
//! clear, and the next evaluation can finish the step), so the queue retries it, and otherwise completes. After a fresh triggered evaluation the job
//! re-opens [`SETTLE`] later for its settle repeat: its payload becomes the settle marker
//! `triggered: {repeat, due}`, with `due` on the plane's clock, `settle_fan_out` when the
//! fan-out failed, so the repeat reads the blocked issues again, and `settle_children` when the
//! entry carried the children mark, so the repeat reads a decomposed parent's children again. A run that finds the marker not
//! yet due evaluates only the other causes, and puts the marker back for the time left. A job
//! that runs out of retries is re-opened [`PENDING_RETRY`] later, since no escalation can be
//! raised for it. A pull request's cause runs the keeper's evaluation once
//! [`Evaluator::with_keeper`] switches it on, with the approved shape's chain read from the store
//! [`Evaluator::with_head_shapes`] gives, and its `retry` fails the attempt as approvals'
//! does. A merge refusal the keeper posted is appended to the watch log as a `plane.merge_refused`
//! plane event once [`Evaluator::with_plane_events`] gives the appender; a failed append is
//! reported in the keeper's line and fails nothing. A merge at the recorded head becomes the
//! merge's facts on the linked issue ([`crate::keeper::merge_facts`]) once
//! [`Evaluator::with_facts`] gives the writer, over the item's stored facts
//! [`Evaluator::with_item_facts`] reads; they join the evaluation's facts, so a completion or a
//! failure after the merge carries them. The approvals' decisions and writes become their facts
//! the same way (`crate::approvals::facts`), read over the issue's stored facts, so a record
//! posted before a failure, whoever asks for the retry, keeps them. An entry's `label` carries
//! the sender of a `plan approved` label to the approvals evaluation.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_config::PLAN_APPROVED;
use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::facts::catalogue::StateCause;
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::field::{FieldSource, LabelPattern};
use mintswarm_domain::hosting::RepoReads;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, TrackerKey};
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_domain::item_graph::ItemRef;
use mintswarm_domain::project::Tracker;
use mintswarm_domain::tracker::{
    ArtifactReads, Assignments, CodeOwners, Collaborators, CommentEdits, Comments, Direction,
    FieldHistory, Fields, IssueType, Issues, LabelHistory, Links, Login, Reactions, Statuses,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Carry, Coalesced, Job, JobScope, NewJob, NewJobScope, ServiceScope, Successors,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::otlp::{Export, Origin};
use mintswarm_proto::watch::v1::watch_event::Body;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::Served;
use super::evaluate::{Outcome, Settings, Transition, evaluate};
use super::rule::{BlockerChange, BlockerChangeKind, Cause};
use crate::approvals::evaluate as approvals_evaluate;
use crate::approvals::trigger::{self as approvals_trigger, ApprovalCause, Sender};
use crate::blob::BlobStore;
use crate::executor::reconcile::pull::reconcile_pull_job;
use crate::executor::{Done, HandlerFailure, HandlerFuture, PlaneJobHandler, tracking_failure};
use crate::facts::ItemFacts;
use crate::facts::plane::{plane_fact, plane_item};
use crate::item_dag::trigger::{self, PickUp, Target, reconcile_job};
use crate::keeper::evaluate as keeper_evaluate;
use crate::keeper::land::MergeTokens;
use crate::keeper::landing_success::{OnWait, RestoreWait};
use crate::keeper::merge::{Landed, MergeTracker};
use crate::keeper::merge_facts;
use crate::keeper::shape::HeadShapes;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::tracker::handles::{TrackerHandles, TrackingError};
use crate::tracker::{CheckRunPosts, ReadFailure};
use crate::watch::{AppendOutcome, Normalised, PlaneEvents, label_components, merge_refused};

/// How long after a fresh triggered evaluation the issue is evaluated once more.
pub const SETTLE: Duration = Duration::from_secs(60);

/// How long after an `evaluate`, `effect`, `reconcile`, `reconcile_pull`, `sweep` or `sweep_commit` job
/// runs out of retries it is re-opened.
pub const PENDING_RETRY: Duration = Duration::from_secs(300);

/// The priority of an `evaluate` job a delivery, a fan-out or a person plans: that of every
/// other plane job.
pub const TRIGGERED_PRIORITY: i32 = 0;

/// The priority of every `evaluate`, `reconcile` and `reconcile_pull` job a sweep plans, below
/// every other plane job's, so a sweep's backlog holds none of them back beyond the jobs already
/// running.
pub const SWEEP_PRIORITY: i32 = -1;

/// Where each evaluation's JSON line goes, state-sync's and approvals' alike, told apart by the
/// line's `evaluator`; by default a `tracing` event of target `state_sync` at info, which the
/// server's log does not keep, so `serve` always sets its own with [`Evaluator::with_sink`].
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// The payload key of the sweep cause.
const SWEEP: &str = "sweep";
/// The payload key of the triggered cause, or of the settle marker.
const TRIGGERED: &str = "triggered";
/// The payload key of the approvals cause [`ApprovalCause::Triggered`].
const APPROVALS_TRIGGERED: &str = "approvals_triggered";
/// The payload key of the approvals cause [`ApprovalCause::Opened`].
const APPROVALS_OPENED: &str = "approvals_opened";
/// The payload key of the `plan approved` label's sender.
const LABEL: &str = "label";
/// The payload key of the PR cause.
const PULL: &str = "pull";
/// The payload key of the fan-out mark.
const FAN_OUT: &str = "fan_out";
/// The payload key of the fan-out mark a failed fan-out keeps for the settle repeat.
const SETTLE_FAN_OUT: &str = "settle_fan_out";
/// The payload key of the children mark.
const CHILDREN: &str = "children";
/// The payload key of the children mark the settle repeat keeps.
const SETTLE_CHILDREN: &str = "settle_children";
/// The prefix of a blocker change's payload key.
const BLOCKER: &str = "blocker:";
/// The prefix of a delivery id's payload key.
const DELIVERY: &str = "delivery:";

/// The coalesce key of number `issue`'s `evaluate` job in `project`:
/// `evaluate:<project>:<number>`.
pub fn evaluate_key(project: &ProjectId, issue: &IssueNumber) -> String {
    format!("evaluate:{}:{}", project.0, issue.0)
}

/// One number's reasons to be evaluated, by each evaluator that runs on it.
///
/// An issue may carry a state-sync cause, an approvals cause or both, and a pull request carries
/// the PR cause. The handler runs state-sync first, then approvals.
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
    /// Set when the issue itself was closed or reopened: the evaluation first plans the issues
    /// it blocks, each with the issue's close or reopen as its blocker change, as the issue's
    /// state read at fan-out time gives it. It is also the one evaluation that may write to the
    /// issue when it reads closed.
    pub fan_out: bool,
    /// Set when the issue's children changed: a child closed or reopened, or a sub-issue was
    /// added or removed. State-sync then reads the children of a decomposed parent even when
    /// the parent reads closed, to reopen it or to finish its close.
    pub children: bool,
    /// Whether this is the settle repeat of a triggered evaluation, which is never repeated.
    pub repeat: bool,
    /// The ids of the webhook deliveries (their X-GitHub-Delivery GUIDs) that gave the entry its
    /// state-sync cause, with no repeats: in arrival order on an entry the hand-off builds, and
    /// in key order once decoded from a payload, as only their count is read; empty when none
    /// is known, as for a sweep, a fan-out, a children entry or a settle repeat.
    pub deliveries: Vec<String>,
}

impl Entry {
    /// A triggered entry carrying `blocker_changes`, not a repeat.
    pub fn triggered(blocker_changes: Vec<BlockerChange>) -> Self {
        Self::of(Cause::Triggered { blocker_changes })
    }

    /// An entry with the state-sync `cause`.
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

    /// The sweep's entry for a listed issue: the state-sync cause [`Cause::Sweep`] and the
    /// approvals cause [`ApprovalCause::Triggered`], which judges the issue's commands but opens
    /// no wait.
    pub fn swept() -> Self {
        Self {
            approvals: Some(ApprovalCause::Triggered),
            ..Self::of(Cause::Sweep)
        }
    }

    /// The entry of a decomposed parent whose children changed: a triggered cause with no
    /// blocker change, and the children mark.
    pub fn children() -> Self {
        Self {
            children: true,
            ..Self::triggered(Vec::new())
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
    pub fn none() -> Self {
        Self {
            cause: None,
            approvals: None,
            label: None,
            pull: false,
            fan_out: false,
            children: false,
            repeat: false,
            deliveries: Vec::new(),
        }
    }

    /// Whether the entry gives no evaluator anything to do and plans nothing.
    pub fn is_empty(&self) -> bool {
        self.cause.is_none()
            && self.approvals.is_none()
            && !self.pull
            && !self.fan_out
            && !self.children
    }

    /// Absorbs `other` into this entry.
    ///
    /// A side without a state-sync cause leaves the other's. Blocker changes are a set union by
    /// blocker, repository and change, kept in arrival order. A triggered cause absorbs a
    /// sweep. A fan-out mark and a children mark survive. The merged entry is a repeat when either side is one and
    /// neither is a triggered non-repeat, so a repeat absorbed by a sweep stays a repeat. The
    /// approvals cause is the stronger of the two, and the PR cause is kept when either side has
    /// it. The label's sender is `other`'s when it has one, else this entry's, so the later label
    /// wins whatever the causes. The delivery ids are the union of both sides', this entry's
    /// first.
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
        self.children = self.children || other.children;
        self.repeat = repeat;
        for delivery in other.deliveries {
            if !self.deliveries.contains(&delivery) {
                self.deliveries.push(delivery);
            }
        }
    }

    /// The entry as an `evaluate` job's payload, each of its causes under its own top-level key
    /// with the value `{"id": hand_off}`: `sweep` or `triggered` for the state-sync cause, plus
    /// one `blocker:<repository>#<number>:<change>` key per blocker change, the repository in
    /// ASCII lower case, whose value also holds the repository as given; `approvals_triggered`
    /// or `approvals_opened`; `label`, whose value also holds the sender; `pull`; `fan_out`;
    /// `children`; and one `delivery:<id>` key per delivery id, so the shallow merge of two
    /// hand-offs keeps the ids of both, and a redelivery of the same id adds no second key.
    ///
    /// `hand_off` is the id of the hand-off that plans the entry, fresh for each one, so the
    /// carry rule tells a cause set again from one already handled. The payload is a hand-off's,
    /// never a settle repeat's: `repeat` is not written, and the settle marker and its
    /// `settle_fan_out` and `settle_children` marks come only from [`settle_marker`].
    pub fn to_payload(&self, hand_off: &str) -> Value {
        let id = || json!({ "id": hand_off });
        let mut payload = Map::new();
        match &self.cause {
            None => {}
            Some(Cause::Sweep) => {
                payload.insert(SWEEP.to_owned(), id());
            }
            Some(Cause::Triggered { blocker_changes }) => {
                payload.insert(TRIGGERED.to_owned(), id());
                for change in blocker_changes {
                    payload.insert(
                        blocker_key(change),
                        json!({ "id": hand_off, "repository": change.repository }),
                    );
                }
            }
        }
        match self.approvals {
            None => {}
            Some(ApprovalCause::Triggered) => {
                payload.insert(APPROVALS_TRIGGERED.to_owned(), id());
            }
            Some(ApprovalCause::Opened) => {
                payload.insert(APPROVALS_OPENED.to_owned(), id());
            }
        }
        if let Some(sender) = &self.label {
            payload.insert(
                LABEL.to_owned(),
                json!({
                    "id": hand_off,
                    "login": sender.login.0,
                    "is_bot": sender.is_bot,
                    "at": sender.at,
                }),
            );
        }
        if self.pull {
            payload.insert(PULL.to_owned(), id());
        }
        if self.fan_out {
            payload.insert(FAN_OUT.to_owned(), id());
        }
        if self.children {
            payload.insert(CHILDREN.to_owned(), id());
        }
        for delivery in &self.deliveries {
            payload.insert(format!("{DELIVERY}{delivery}"), id());
        }
        Value::Object(payload)
    }

    /// Decodes an `evaluate` job's payload at `now`, the plane's clock.
    ///
    /// - The state-sync cause is triggered when `triggered` holds a hand-off's id, when a
    ///   blocker change is present, or when the settle marker is due; otherwise `sweep` gives the
    ///   sweep cause. A due marker with no blocker change gives the settle repeat.
    /// - `settle_fan_out` gives the fan-out mark when the marker is due, or when `triggered`
    ///   holds a hand-off's id, which has overwritten the marker; `settle_children` gives the
    ///   children mark the same way.
    /// - A marker not yet due is set aside with any `settle_fan_out` and `settle_children`, in
    ///   [`Decoded::aside`], so the run evaluates only the other causes.
    /// - The approvals cause is the strongest present; a key the payload lacks or cannot read
    ///   gives nothing.
    /// - Each `delivery:<id>` key gives a delivery id, in the payload's key order.
    pub fn from_payload(payload: &Value, now: SystemTime) -> Decoded {
        let empty = Map::new();
        let map = payload.as_object().unwrap_or(&empty);
        let marker = map.get(TRIGGERED).and_then(marker_due);
        let fresh = map.get(TRIGGERED).is_some() && marker.is_none();
        let settle_fan_out = map.contains_key(SETTLE_FAN_OUT);
        let settle_children = map.contains_key(SETTLE_CHILDREN);
        let mut aside = None;
        let due = match marker {
            Some(due) if due <= now => true,
            Some(due) => {
                aside = Some(Aside {
                    due,
                    marker: map.get(TRIGGERED).cloned().unwrap_or(Value::Null),
                    settle_fan_out,
                    settle_children,
                });
                false
            }
            None => false,
        };
        let mut blocker_changes = Vec::new();
        let mut deliveries = Vec::new();
        for (key, value) in map {
            if let Some(delivery) = key.strip_prefix(DELIVERY).filter(|id| !id.is_empty()) {
                deliveries.push(delivery.to_owned());
            }
            if let Some(change) = key.strip_prefix(BLOCKER).and_then(|rest| {
                parse_blocker(rest, value.get("repository").and_then(Value::as_str))
            }) {
                blocker_changes.push(change);
            }
        }
        let repeat = due && blocker_changes.is_empty();
        let cause = if fresh || due || !blocker_changes.is_empty() {
            Some(Cause::Triggered { blocker_changes })
        } else if map.contains_key(SWEEP) {
            Some(Cause::Sweep)
        } else {
            None
        };
        let approvals = if map.contains_key(APPROVALS_OPENED) {
            Some(ApprovalCause::Opened)
        } else if map.contains_key(APPROVALS_TRIGGERED) {
            Some(ApprovalCause::Triggered)
        } else {
            None
        };
        let label = map.get(LABEL).and_then(|value| {
            Some(Sender {
                login: Login(value.get("login")?.as_str()?.to_owned()),
                is_bot: value.get("is_bot")?.as_bool()?,
                at: value.get("at")?.as_str()?.to_owned(),
            })
        });
        Decoded {
            entry: Entry {
                cause,
                approvals,
                label,
                pull: map.contains_key(PULL),
                fan_out: map.contains_key(FAN_OUT) || (settle_fan_out && (due || fresh)),
                children: map.contains_key(CHILDREN) || (settle_children && (due || fresh)),
                repeat,
                deliveries,
            },
            aside,
        }
    }
}

/// An `evaluate` job's payload decoded at one time.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// What the run evaluates.
    pub entry: Entry,
    /// The settle marker that is not due yet, set aside; `None` when there is none.
    pub aside: Option<Aside>,
}

/// A settle marker not due yet, set aside by a run and put back by its completion.
#[derive(Clone, Debug, PartialEq)]
pub struct Aside {
    /// When the settle repeat is due, on the plane's clock.
    pub due: SystemTime,
    /// The marker's value, as the payload held it.
    pub marker: Value,
    /// Whether the payload held the `settle_fan_out` mark.
    pub settle_fan_out: bool,
    /// Whether the payload held the `settle_children` mark.
    pub settle_children: bool,
}

impl Aside {
    /// The payload that puts the marker and its marks back unchanged.
    pub fn payload(&self) -> Value {
        let mut payload = Map::new();
        payload.insert(TRIGGERED.to_owned(), self.marker.clone());
        if self.settle_fan_out {
            payload.insert(SETTLE_FAN_OUT.to_owned(), Value::Bool(true));
        }
        if self.settle_children {
            payload.insert(SETTLE_CHILDREN.to_owned(), Value::Bool(true));
        }
        Value::Object(payload)
    }
}

/// The payload of a settle repeat due at `due` on the plane's clock: the marker
/// `triggered: {repeat: true, due}`, with `due` in microseconds since the Unix epoch, the
/// `settle_fan_out` mark when `fan_out` is set, and the `settle_children` mark when `children`
/// is set.
pub fn settle_marker(due: SystemTime, fan_out: bool, children: bool) -> Value {
    let micros = due
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_micros()).unwrap_or(u64::MAX)
        });
    let mut payload = Map::new();
    payload.insert(
        TRIGGERED.to_owned(),
        json!({ "repeat": true, "due": micros }),
    );
    if fan_out {
        payload.insert(SETTLE_FAN_OUT.to_owned(), Value::Bool(true));
    }
    if children {
        payload.insert(SETTLE_CHILDREN.to_owned(), Value::Bool(true));
    }
    Value::Object(payload)
}

/// What a run that succeeded at `now` completes with: the carry rule's base and the delay
/// before the job re-opens, with `settle` the settle delay.
///
/// - After a fresh triggered evaluation, `need` is set: a new settle marker due `settle` from
///   `now`, with the `settle_fan_out` mark when the fan-out failed and the `settle_children`
///   mark when the entry carried the children mark, re-opening after `settle`.
/// - Otherwise, when a marker not yet due was set aside, that marker and its mark unchanged,
///   re-opening when it is due.
/// - Otherwise an empty base and no repeat: the job is deleted unless it is to run again.
pub fn completion(
    need: Option<SettleNeed>,
    aside: Option<&Aside>,
    now: SystemTime,
    settle: Duration,
) -> (Value, Option<Duration>) {
    match (need, aside) {
        (Some(need), _) => (
            settle_marker(now + settle, need.fan_out_failed, need.children),
            Some(settle),
        ),
        (None, Some(aside)) => (
            aside.payload(),
            Some(aside.due.duration_since(now).unwrap_or(Duration::ZERO)),
        ),
        (None, None) => (Value::Object(Map::new()), None),
    }
}

/// The due time of a settle marker, or `None` when `value` is not one.
fn marker_due(value: &Value) -> Option<SystemTime> {
    if value.get("repeat").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let micros = value.get("due")?.as_u64()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_micros(micros))
}

/// The payload name of a blocker change.
const fn change_name(change: BlockerChangeKind) -> &'static str {
    match change {
        BlockerChangeKind::Closed => "closed",
        BlockerChangeKind::Reopened => "reopened",
        BlockerChangeKind::Added => "added",
        BlockerChangeKind::Removed => "removed",
    }
}

/// The blocker change named `name`.
fn change_of(name: &str) -> Option<BlockerChangeKind> {
    [
        BlockerChangeKind::Closed,
        BlockerChangeKind::Reopened,
        BlockerChangeKind::Added,
        BlockerChangeKind::Removed,
    ]
    .into_iter()
    .find(|change| change_name(*change) == name)
}

/// The payload key of `change`: `blocker:<repository>#<number>:<change>`, the repository in
/// ASCII lower case, so one change has one key however its repository is spelt.
fn blocker_key(change: &BlockerChange) -> String {
    format!(
        "{BLOCKER}{}#{}:{}",
        change.repository.to_ascii_lowercase(),
        change.blocker.0,
        change_name(change.change)
    )
}

/// The blocker change of a key's `<repository>#<number>:<change>`, with the repository as
/// `spelt` when the value gives it.
fn parse_blocker(rest: &str, spelt: Option<&str>) -> Option<BlockerChange> {
    let (blocker, change) = rest.rsplit_once(':')?;
    let (repository, number) = blocker.rsplit_once('#')?;
    Some(BlockerChange {
        blocker: IssueNumber(number.parse().ok()?),
        repository: spelt.unwrap_or(repository).to_owned(),
        change: change_of(change)?,
    })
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

/// `entries` with the entries of each number merged in arrival order, each number in the order
/// it first came.
fn merged(entries: impl IntoIterator<Item = (IssueNumber, Entry)>) -> Vec<(IssueNumber, Entry)> {
    let mut out: Vec<(IssueNumber, Entry)> = Vec::new();
    for (issue, entry) in entries {
        match out.iter_mut().find(|(known, _)| *known == issue) {
            Some((_, known)) => known.merge(entry),
            None => out.push((issue, entry)),
        }
    }
    out
}

/// The `evaluate` job of number `issue` in `project` carrying `entry`, under a fresh UUID v7
/// hand-off id, at `priority`, ready at once.
pub fn evaluate_job(
    project: &ProjectId,
    issue: IssueNumber,
    entry: &Entry,
    priority: i32,
) -> NewJob {
    let hand_off = Uuid::now_v7().to_string();
    NewJob {
        coalesce_key: Some(evaluate_key(project, &issue)),
        scope: NewJobScope::Service(ServiceScope {
            project: project.clone(),
            issue: Some(issue),
        }),
        kind: Kind::Job(JobKind::Evaluate),
        executor: Executor::Plane,
        requirements: Value::Object(Map::new()),
        payload: entry.to_payload(&hand_off),
        priority,
        delay: Duration::ZERO,
    }
}

/// Coalesces `entry` into number `issue`'s `evaluate` job in `project`, ready at once, under a
/// fresh UUID v7 hand-off id, at `priority`: [`TRIGGERED_PRIORITY`] or [`SWEEP_PRIORITY`]. A
/// held job it merges into is raised to `priority` when that is higher, in the coalesce's
/// transaction, and never lowered.
pub async fn plan_evaluate(
    queue: &PgJobQueue,
    project: &ProjectId,
    issue: IssueNumber,
    entry: &Entry,
    priority: i32,
) -> Result<Coalesced, PgJobQueueError> {
    queue
        .coalesce_raising(evaluate_job(project, issue, entry, priority))
        .await
}

/// What [`plan_pair`] did to each of its jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    /// The number's `reconcile` job.
    pub reconcile: Coalesced,
    /// The number's `evaluate` job; `None` when no entry was given.
    pub evaluate: Option<Coalesced>,
}

/// Coalesces the `reconcile` job of `key` and, with `entry` given, `entry` into the `evaluate`
/// job of `key`'s project and number, under a fresh UUID v7 hand-off id, both at `priority`, in
/// one transaction. The `evaluate` is blocked by the `reconcile` through a `pipeline` edge,
/// added unless either job's holder is cancelled or refused, and never twice. A held job is
/// raised to `priority` when that is higher, and never lowered, and a leased one gets `rerun`.
pub async fn plan_pair(
    queue: &PgJobQueue,
    key: &ItemKey,
    entry: Option<&Entry>,
    priority: i32,
) -> Result<Pair, PgJobQueueError> {
    let evaluate =
        entry.map(|entry| evaluate_job(key.project(), key.issue().clone(), entry, priority));
    let (reconcile, evaluate) = queue
        .coalesce_pair(reconcile_job(key, priority), evaluate)
        .await?;
    Ok(Pair {
        reconcile,
        evaluate,
    })
}

/// Plans `entries`, merged per number, each with [`plan_evaluate`] at [`TRIGGERED_PRIORITY`];
/// every number is tried, and the first error is returned.
async fn plan_all(
    queue: &PgJobQueue,
    project: &ProjectId,
    entries: impl IntoIterator<Item = (IssueNumber, Entry)>,
) -> Result<(), PgJobQueueError> {
    let mut first = Ok(());
    for (issue, entry) in merged(entries) {
        if entry.is_empty() {
            continue;
        }
        if let Err(error) = plan_evaluate(queue, project, issue, &entry, TRIGGERED_PRIORITY).await
            && first.is_ok()
        {
            first = Err(error);
        }
    }
    first
}

/// The hand-off into one project's `reconcile` and `evaluate` jobs.
#[derive(Clone, Debug)]
pub struct StateSync {
    queue: PgJobQueue,
    project: ProjectId,
    repository: String,
    /// What the evaluations read; `None` for a hand-off without an evaluator.
    evaluating: Option<Evaluating>,
    /// Whether deliveries are also reduced for approvals and the keeper.
    approvals: bool,
    /// The project's code repositories, `owner/name`, whose pull requests plan
    /// `reconcile_pull`; empty by default.
    code_repositories: Vec<String>,
    /// The locators of the project's source trackers, `owner/name`, whose items' deliveries
    /// plan no pick-up and no approvals cause; empty by default.
    source_repositories: Vec<String>,
}

/// What a hand-off with an evaluator reads.
#[derive(Clone, Debug)]
struct Evaluating {
    /// `tracker.state`'s source, which the pick-up reads.
    source: FieldSource,
    /// The keeper's login, whose own writes plan no pick-up.
    keeper: Login,
    /// The `plan approved` label in labels mode; `None` in field mode.
    plan_approved: Option<String>,
}

impl StateSync {
    /// The hand-off of `project`, whose issues are in `repository` (`owner/name`), with the
    /// state source `source` of `tracker.state`, planning on `queue`; `keeper` is the keeper's
    /// login, whose writes to `queued` plan nothing. Approvals are off.
    pub fn new(
        queue: PgJobQueue,
        project: ProjectId,
        repository: String,
        source: &FieldSource,
        keeper: Login,
    ) -> Self {
        let plan_approved = match source {
            FieldSource::Labels { label } => {
                LabelPattern::new(label).map(|pattern| pattern.label(PLAN_APPROVED))
            }
            FieldSource::Field { .. } => None,
        };
        Self {
            queue,
            project,
            repository,
            evaluating: Some(Evaluating {
                source: source.clone(),
                keeper,
                plan_approved,
            }),
            approvals: false,
            code_repositories: Vec::new(),
            source_repositories: Vec::new(),
        }
    }

    /// The hand-off of `project`, whose issues are in `repository` (`owner/name`), without an
    /// evaluator, planning on `queue`: each delivery plans `reconcile` jobs only, for a project
    /// without `tracker.state`.
    pub fn reconcile_only(queue: PgJobQueue, project: ProjectId, repository: String) -> Self {
        Self {
            queue,
            project,
            repository,
            evaluating: None,
            approvals: false,
            code_repositories: Vec::new(),
            source_repositories: Vec::new(),
        }
    }

    /// The hand-off with approvals and the keeper switched on: deliveries are also reduced for
    /// them. A hand-off without an evaluator stays without one.
    #[must_use]
    pub fn with_approvals(mut self) -> Self {
        self.approvals = true;
        self
    }

    /// The hand-off whose deliveries also plan the `reconcile_pull` of each pull request
    /// [`trigger::reduce_pull`] names in one of `repositories` (`owner/name`), with or without
    /// an evaluator. Without them no delivery plans `reconcile_pull`.
    #[must_use]
    pub fn with_code_repositories(mut self, repositories: Vec<String>) -> Self {
        self.code_repositories = repositories;
        self
    }

    /// The hand-off whose deliveries with a subject in one of `repositories` (`owner/name`, the
    /// locators of the project's source trackers, compared ignoring ASCII case) plan no pick-up
    /// and no approvals cause. Without them every subject is reduced alike.
    #[must_use]
    pub fn with_source_repositories(mut self, repositories: Vec<String>) -> Self {
        self.source_repositories = repositories;
        self
    }

    /// Whether the delivery's subject is an item of one of the project's source trackers.
    fn subject_on_source(&self, delivery: &Normalised) -> bool {
        delivery.event.subject.as_ref().is_some_and(|subject| {
            self.source_repositories
                .iter()
                .any(|source| source.eq_ignore_ascii_case(&subject.repository))
        })
    }

    /// Whether the hand-off plans `evaluate` jobs: false for [`StateSync::reconcile_only`].
    pub fn evaluates(&self) -> bool {
        self.evaluating.is_some()
    }

    /// The targets `delivery` gives, without any tracker call: [`trigger::reduce`]'s, with the
    /// pick-up's entries, and, with approvals switched on, theirs merged into their numbers'
    /// targets in the repository, which are added when absent. Without an evaluator no target
    /// has an entry. A delivery whose subject is an item of a source tracker
    /// ([`StateSync::with_source_repositories`]) gives no pick-up and no approvals entry; its
    /// other targets stay. Every entry with a state-sync cause carries the delivery's id, when
    /// it has one; an entry with an approvals cause only carries none.
    pub fn reduce(&self, delivery: &Normalised) -> Vec<Target> {
        let mut targets = self.reduce_causes(delivery);
        let id = match &delivery.event.body {
            Some(Body::GithubWebhook(webhook)) if !webhook.delivery.is_empty() => {
                webhook.delivery.as_str()
            }
            _ => return targets,
        };
        for entry in targets
            .iter_mut()
            .filter_map(|target| target.entry.as_mut())
        {
            if entry.cause.is_some() && !entry.deliveries.iter().any(|known| known == id) {
                entry.deliveries.push(id.to_owned());
            }
        }
        targets
    }

    /// The targets of [`StateSync::reduce`], without the delivery's id.
    fn reduce_causes(&self, delivery: &Normalised) -> Vec<Target> {
        let Some(evaluating) = &self.evaluating else {
            let mut targets = trigger::reduce(delivery, &self.repository, None);
            for target in &mut targets {
                target.entry = None;
            }
            return targets;
        };
        let pick_up = PickUp {
            source: &evaluating.source,
            keeper: &evaluating.keeper,
        };
        if self.subject_on_source(delivery) {
            return trigger::reduce(delivery, &self.repository, None);
        }
        let mut targets = trigger::reduce(delivery, &self.repository, Some(pick_up));
        if self.approvals {
            for (issue, entry) in approvals_trigger::reduce(
                &delivery.event,
                &self.repository,
                evaluating.plan_approved.as_deref(),
            ) {
                let item = ItemRef::new(self.repository.as_str(), issue);
                match targets.iter_mut().find(|target| target.item == item) {
                    Some(Target {
                        entry: Some(known), ..
                    }) => known.merge(entry),
                    Some(target) => target.entry = Some(entry),
                    None => targets.push(Target {
                        item,
                        entry: Some(entry),
                    }),
                }
            }
        }
        targets
    }

    /// Reduces `delivery` with [`StateSync::reduce`] and plans each target at
    /// [`TRIGGERED_PRIORITY`]: the pair ([`plan_pair`]) for one with an entry, the `reconcile`
    /// alone for one without, and the `evaluate` alone ([`plan_evaluate`]) for a pull request,
    /// whose entry has the PR cause only. The pull request [`trigger::reduce_pull`] names in a
    /// code repository gets its `reconcile_pull` ([`reconcile_pull_job`]) at
    /// [`TRIGGERED_PRIORITY`] too, raising a held one. A delivery whose subject is an item of a
    /// source tracker plans no pick-up and no approvals cause, its reconciles still planned.
    /// Every plan is tried; the first queue error is returned.
    pub async fn on_delivery(&self, delivery: &Normalised) -> Result<(), PgJobQueueError> {
        let mut first = Ok(());
        for target in self.reduce(delivery) {
            if let Err(error) = self.plan(target).await
                && first.is_ok()
            {
                first = Err(error);
            }
        }
        if let Some((repository, number)) = trigger::reduce_pull(delivery, &self.code_repositories)
        {
            let key = PullKey::new(self.project.clone(), repository, number);
            if let Err(error) = self
                .queue
                .coalesce_raising(reconcile_pull_job(&key, TRIGGERED_PRIORITY))
                .await
                && first.is_ok()
            {
                first = Err(error);
            }
        }
        first
    }

    /// Plans one target as [`StateSync::on_delivery`] says.
    async fn plan(&self, target: Target) -> Result<(), PgJobQueueError> {
        let entry = target.entry.filter(|entry| !entry.is_empty());
        if let Some(entry) = &entry
            && entry.pull
            && entry.cause.is_none()
            && entry.approvals.is_none()
        {
            plan_evaluate(
                &self.queue,
                &self.project,
                target.item.issue().clone(),
                entry,
                TRIGGERED_PRIORITY,
            )
            .await?;
            return Ok(());
        }
        let key = ItemKey::new(
            self.project.clone(),
            target.item.repository(),
            target.item.issue().clone(),
        );
        plan_pair(&self.queue, &key, entry.as_ref(), TRIGGERED_PRIORITY).await?;
        Ok(())
    }

    /// Coalesces `issue`'s `evaluate` job with `cause`, at [`TRIGGERED_PRIORITY`].
    pub async fn enqueue(
        &self,
        issue: IssueNumber,
        cause: Cause,
    ) -> Result<Coalesced, PgJobQueueError> {
        plan_evaluate(
            &self.queue,
            &self.project,
            issue,
            &Entry::of(cause),
            TRIGGERED_PRIORITY,
        )
        .await
    }

    /// The project.
    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    /// The repository, `owner/name`, as given.
    pub fn repository(&self) -> &str {
        &self.repository
    }
}

/// What one evaluation of an entry gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Evaluated {
    /// Whether the evaluation is tried again: state-sync ended `failed` or `deferred`, or the
    /// approvals line's `retry` is `true`, a read or write having failed in a way that may clear,
    /// or the keeper's evaluation asks for it.
    pub retry: bool,
    /// The issues a fan-out names, each with its entry.
    pub fan_out: Vec<(IssueNumber, Entry)>,
    /// The settle repeat the evaluation needs; `None` when it needs none.
    pub settle: Option<SettleNeed>,
    /// The facts of the writes the evaluation made, whatever else it asks: the `state_changed`
    /// of the value state-sync wrote, the approvals' decision, wait, decomposed root and
    /// `state_changed` (`crate::approvals::facts`), and the facts of the keeper's merge, when
    /// it has a [`FactWriter`].
    pub facts: Vec<Export>,
}

/// What the evaluators write each `state_changed` with, set by [`Evaluator::with_facts`].
#[derive(Clone, Debug)]
pub struct FactWriter {
    /// The plane process that writes the facts.
    pub origin: Origin,
    /// The tracker the evaluated issues are on, which keys each fact's item.
    pub tracker: Tracker,
    /// How the issue's components are read from its labels; `None` reads none.
    pub components: Option<ComponentLabels>,
    /// The project's component names, which the labels are matched against.
    pub component_names: BTreeSet<String>,
}

/// What became of the `state_changed` of one state-sync evaluation.
enum StateFact {
    /// The evaluation wrote no new value.
    None,
    /// The evaluators have no [`FactWriter`].
    Off,
    /// The fact was built.
    Built(Export),
    /// The fact could not be built, for the reason given.
    Unrecorded(String),
}

/// The `state_changed` of an `msw-state` write to `issue` from `from` to `to` at `at`, with
/// `cause` and `delivery`, written by `writer` on the issue's item of `kind` with the components
/// its `labels` name: the one builder state-sync's writes and the approvals' writes share.
///
/// # Errors
///
/// The reason, when the issue has no mapped kind, the clock reads before the epoch, or the fact
/// cannot be made.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one part of the fact or the item it goes on"
)]
pub(crate) fn state_changed_fact(
    writer: &FactWriter,
    issue: &IssueNumber,
    kind: Option<IssueType>,
    labels: &[String],
    from: &str,
    to: &str,
    at: SystemTime,
    cause: StateCause,
    delivery: Option<String>,
) -> Result<Export, String> {
    let kind = kind.ok_or_else(|| "the issue has no mapped kind".to_owned())?;
    let time = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos()).ok())
        .ok_or_else(|| "the clock reads before the epoch".to_owned())?;
    let components = label_components(writer.components.as_ref(), &writer.component_names, labels);
    plane_item(&writer.tracker, issue.clone(), kind, components)
        .and_then(|item| {
            plane_fact(&writer.origin, item, |item, provenance| {
                Fact::StateChanged(LogFact {
                    item,
                    time,
                    concerns: None,
                    attributes: kinds::StateChanged {
                        provenance,
                        from: from.to_owned(),
                        to: to.to_owned(),
                        cause: Some(cause),
                        delivery,
                    },
                })
            })
        })
        .map_err(|error| error.to_string())
}

/// A fresh triggered evaluation's need of a settle repeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettleNeed {
    /// Whether the fan-out failed, so the repeat fans out again.
    pub fan_out_failed: bool,
    /// Whether the entry carried the children mark, so the repeat reads the children again.
    pub children: bool,
}

/// The keeper's evaluation of one pull request, set by [`Evaluator::with_keeper`]: a closure
/// over the evaluator's write handle, so that only that builder needs the merge capabilities. It
/// takes the evaluator's head shapes store, when it has one, and the sink, which gets a line for
/// each wait the evaluation starts.
type KeeperHook = Arc<
    dyn Fn(
            PrNumber,
            Option<Arc<dyn HeadShapes>>,
            Sink,
        ) -> Pin<Box<dyn Future<Output = keeper_evaluate::Evaluation> + Send>>
        + Send
        + Sync,
>;

/// The evaluators of one repository: one decoded entry at a time, from fresh tracker reads, with
/// the blob store an approval's listed artefacts are put into.
pub struct Evaluator<T, B> {
    /// The project's handle registry, which each run takes its write handle from.
    trackers: Arc<TrackerHandles<T>>,
    /// The key of the tracker the evaluators read and write, the project's decision tracker.
    tracker_key: TrackerKey,
    blobs: Arc<B>,
    settings: Settings,
    sink: Sink,
    approvals: bool,
    /// The branch whose head the root code owners of an unowned issue are read at.
    work_branch: Option<BranchName>,
    keeper: Option<KeeperHook>,
    /// Where the keeper reads the approved shape's chain of kept heads.
    head_shapes: Option<Arc<dyn HeadShapes>>,
    /// What the keeper's posted merge refusals are appended through.
    plane_events: Option<PlaneEvents>,
    /// What state-sync's transitions, the approvals' decisions and writes and the keeper's
    /// merges are written as facts with.
    facts: Option<FactWriter>,
    /// Where the approvals and the keeper's merge read the issue's stored facts.
    item_facts: Option<Arc<dyn ItemFacts>>,
}

impl<T, B> std::fmt::Debug for Evaluator<T, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Evaluator")
            .field("repository", &self.settings.repository)
            .finish()
    }
}

impl<T, B> Evaluator<T, B>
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
    B: BlobStore,
{
    /// The evaluators of `settings.repository` on the tracker `tracker_key` of `trackers`, with
    /// `blobs`, writing each line as a `tracing` event at info, with approvals off. The server's
    /// log does not keep that level, so `serve` always sets its own sink with
    /// [`with_sink`](Self::with_sink).
    ///
    /// `settings.peer_logins` must not repeat `settings.bot`.
    pub fn new(
        trackers: Arc<TrackerHandles<T>>,
        tracker_key: TrackerKey,
        blobs: Arc<B>,
        settings: Settings,
    ) -> Self {
        debug_assert!(
            !settings
                .peer_logins
                .iter()
                .any(|peer| peer.0.eq_ignore_ascii_case(&settings.bot.0)),
            "a peer login repeats the bot's"
        );
        Self {
            trackers,
            tracker_key,
            blobs,
            settings,
            sink: Arc::new(|line: &str| tracing::info!(target: "state_sync", "{line}")),
            approvals: false,
            work_branch: None,
            keeper: None,
            head_shapes: None,
            plane_events: None,
            facts: None,
            item_facts: None,
        }
    }

    /// The evaluators with approvals switched on: an entry's approvals cause is evaluated after
    /// state-sync.
    #[must_use]
    pub fn with_approvals(mut self) -> Self {
        self.approvals = true;
        self
    }

    /// The evaluators with `work_branch` as the base of the approvals evaluation: opening the
    /// wait of an unowned issue assigns its root code owners, read from CODEOWNERS at the
    /// branch's head. Without it, such an opening assigns no one.
    #[must_use]
    pub fn with_work_branch(mut self, work_branch: BranchName) -> Self {
        self.work_branch = Some(work_branch);
        self
    }

    /// The evaluators appending each merge refusal the keeper posts through `plane_events`, as
    /// a `plane.merge_refused` plane event ([`merge_refused::event`]) of the settings'
    /// repository by the settings' bot. Without it, a posted refusal is appended nowhere.
    #[must_use]
    pub fn with_plane_events(mut self, plane_events: PlaneEvents) -> Self {
        self.plane_events = Some(plane_events);
        self
    }

    /// The evaluators whose keeper reads the approved shape's chain of kept heads from
    /// `head_shapes` as `same_shape`. Without it, the keeper passes the empty list.
    #[must_use]
    pub fn with_head_shapes(mut self, head_shapes: Arc<dyn HeadShapes>) -> Self {
        self.head_shapes = Some(head_shapes);
        self
    }

    /// The evaluators turning each `msw-state` value state-sync writes into a `state_changed`
    /// fact written by `writer`, and the approvals' decisions and writes into their facts
    /// (`crate::approvals::facts`), which [`Evaluated::facts`] carries. Without it no fact is
    /// built, and the lines' `fact` and `facts` are `off`.
    #[must_use]
    pub fn with_facts(mut self, writer: FactWriter) -> Self {
        self.facts = Some(writer);
        self
    }

    /// The evaluators whose approvals and keeper merge read the issue's stored facts from
    /// `item_facts`, which an approval's or the landing decision's run, wait and confidence are
    /// found in. Without it those decisions are unrecorded.
    #[must_use]
    pub fn with_item_facts(mut self, item_facts: Arc<dyn ItemFacts>) -> Self {
        self.item_facts = Some(item_facts);
        self
    }

    /// The evaluators writing each evaluation's line to `sink` instead.
    #[must_use]
    pub fn with_sink(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }

    /// The repository, `owner/name`, as the settings give it.
    pub fn repository(&self) -> &str {
        &self.settings.repository
    }

    /// Takes the write handle from the registry, then runs each evaluator `entry` has a cause
    /// for on `issue`, in order: the fan-out, state-sync,
    /// then approvals when they are switched on; with approvals off an approvals cause runs
    /// nothing. The PR cause runs the keeper hook, when one is set ([`Evaluator::with_keeper`]),
    /// after approvals; without one it runs nothing. A refusal the keeper posted is then appended
    /// as a plane event, and the keeper's line gets `plane_event`: `appended` or `duplicate`,
    /// `failed` with `plane_event_error` when the append failed, `off` with no appender, and
    /// `null` when the keeper posted no refusal. A merge at the recorded head adds the merge's
    /// facts ([`merge_facts::build`]) to [`Evaluated::facts`], and the keeper's line gets
    /// `merge_facts`: the builder's summary, `off` without a [`FactWriter`], and `null` when
    /// nothing landed. Their reads never ask for a retry. The evaluation is tried again when
    /// state-sync, approvals or the keeper asks for it; a failed append is not tried again. The
    /// facts of the writes state-sync, the approvals and the merge made are in
    /// [`Evaluated::facts`] either way: the approvals run, and add theirs, whatever retry
    /// state-sync asked for before them.
    ///
    /// A tracker key the registry refuses, a source tracker's, or does not know gives its
    /// [`TrackingError`] before any read or write.
    pub async fn run(&self, issue: IssueNumber, entry: &Entry) -> Result<Evaluated, TrackingError> {
        let tracker = self.trackers.tracking(&self.tracker_key)?;
        let tracker = &*tracker;
        let mut evaluated = Evaluated {
            retry: false,
            fan_out: Vec::new(),
            settle: None,
            facts: Vec::new(),
        };
        if let Some(cause) = &entry.cause {
            self.sync(tracker, issue.clone(), entry, cause, &mut evaluated)
                .await;
        }
        if let Some(cause) = entry.approvals.filter(|_| self.approvals) {
            let (line, facts) = approvals_evaluate::evaluate_with_facts(
                tracker,
                &*self.blobs,
                &self.settings,
                self.work_branch.as_ref(),
                issue.clone(),
                cause,
                entry.label.as_ref(),
                self.facts.as_ref(),
                self.item_facts.as_deref(),
            )
            .await;
            evaluated.facts.extend(facts);
            (self.sink)(&line.to_string());
            if line["retry"] == true {
                evaluated.retry = true;
            }
        }
        if entry.pull
            && let Some(keeper) = &self.keeper
        {
            let mut evaluation = keeper(
                PrNumber(issue.0),
                self.head_shapes.clone(),
                Arc::clone(&self.sink),
            )
            .await;
            let (state, error) = self.append_refusal(&evaluation).await;
            evaluation.line["plane_event"] = state;
            if let Some(error) = error {
                evaluation.line["plane_event_error"] = error.into();
            }
            evaluation.line["merge_facts"] = match (&evaluation.landed, &self.facts) {
                (None, _) => Value::Null,
                (Some(_), None) => "off".into(),
                (Some(landed), Some(writer)) => {
                    let built = self.merge_facts(tracker, writer, landed).await;
                    evaluated.facts.extend(built.exports);
                    built.summary
                }
            };
            (self.sink)(&evaluation.line.to_string());
            if evaluation.retry {
                evaluated.retry = true;
            }
        }
        Ok(evaluated)
    }

    /// The facts of what the keeper's merge `landed`, written by `writer`: the linked issue's
    /// parent is read only when the merge writes its root, and its stored facts only when a
    /// reader is set, both outside any lock, before the job ends.
    async fn merge_facts(
        &self,
        tracker: &T,
        writer: &FactWriter,
        landed: &Landed,
    ) -> merge_facts::MergeFacts {
        let facts = match (&self.item_facts, merge_facts::item(writer, landed)) {
            (Some(reader), Ok(item)) => Some(reader.item_facts(item.key()).await),
            (Some(_), Err(error)) => Some(Err(error)),
            (None, _) => None,
        };
        let parent = if merge_facts::wants_root(landed) {
            tracker
                .read_parent(landed.issue.clone())
                .await
                .map(|parent| parent.map(|parent| parent.number))
                .map_err(|error| error.to_string())
        } else {
            Ok(None)
        };
        merge_facts::build(writer, landed, parent, facts)
    }

    /// Appends the refusal `evaluation` passes out, if any; its `plane_event` value and, for a
    /// failed append, the error.
    async fn append_refusal(
        &self,
        evaluation: &keeper_evaluate::Evaluation,
    ) -> (Value, Option<String>) {
        let Some(refusal) = &evaluation.refusal else {
            return (Value::Null, None);
        };
        let Some(append) = &self.plane_events else {
            return ("off".into(), None);
        };
        let event = merge_refused::event(&self.settings.repository, &self.settings.bot, refusal);
        match append(event).await {
            Ok(AppendOutcome::Appended(_)) => ("appended".into(), None),
            Ok(AppendOutcome::Duplicate) => ("duplicate".into(), None),
            Err(error) => ("failed".into(), Some(error)),
        }
    }

    /// Fans out, evaluates and logs one state-sync cause, and records whether it is tried again
    /// and whether it needs a settle repeat. When the evaluation closed or reopened the issue,
    /// or made a closed parent `done` under the children mark, it fans out again after the
    /// write, so the issues it blocks and its parent read the new state; the line's
    /// `fan_out_after` says how that went.
    ///
    /// The value it wrote, if any, becomes a `state_changed` fact in `out.facts`, and the line's
    /// `fact` says what became of it: `null` with no value written, `built`, `off` without a
    /// [`FactWriter`], or `unrecorded`, with `fact_error`, when the fact could not be built. The
    /// write is never undone for a fact not recorded.
    async fn sync(
        &self,
        tracker: &T,
        issue: IssueNumber,
        entry: &Entry,
        cause: &Cause,
        out: &mut Evaluated,
    ) {
        let fan_out = if entry.fan_out {
            Some(self.fan_out(tracker, &issue).await)
        } else {
            None
        };
        let mut evaluation = evaluate(
            tracker,
            &self.settings,
            issue.clone(),
            cause,
            entry.fan_out,
            entry.children,
        )
        .await;
        let after = if evaluation.fan_out_after {
            Some(self.fan_out(tracker, &issue).await)
        } else {
            None
        };
        for (key, fanned) in [("fan_out", &fan_out), ("fan_out_after", &after)] {
            evaluation.line[key] = match fanned {
                None => Value::Null,
                Some(Ok(_)) => "done".into(),
                Some(Err(_)) => "failed".into(),
            };
            if let Some(Err(error)) = fanned {
                evaluation.line[format!("{key}_error")] = error.as_str().into();
            }
        }
        evaluation.line["repeat"] = entry.repeat.into();
        let fact = match &evaluation.transition {
            None => StateFact::None,
            Some(transition) => self.state_changed(&issue, entry, cause, transition),
        };
        evaluation.line["fact"] = match fact {
            StateFact::None => Value::Null,
            StateFact::Off => "off".into(),
            StateFact::Built(export) => {
                out.facts.push(export);
                "built".into()
            }
            StateFact::Unrecorded(error) => {
                evaluation.line["fact_error"] = error.into();
                "unrecorded".into()
            }
        };
        (self.sink)(&evaluation.line.to_string());

        let fan_out_failed = matches!(fan_out, Some(Err(_))) || matches!(after, Some(Err(_)));
        let entries = [fan_out, after]
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .flatten();
        out.fan_out = merged(entries);
        let outcome = evaluation.outcome;
        out.retry = matches!(outcome, Outcome::Failed | Outcome::Deferred);
        if outcome != Outcome::Deferred && matches!(cause, Cause::Triggered { .. }) && !entry.repeat
        {
            out.settle = Some(SettleNeed {
                fan_out_failed,
                children: entry.children,
            });
        }
    }

    /// The `state_changed` of `transition`, state-sync's write to `issue` for `entry`'s `cause`:
    /// cause `sweep` with no delivery for [`Cause::Sweep`], and cause `delivery` for
    /// [`Cause::Triggered`], with the delivery's id when the entry carries exactly one.
    fn state_changed(
        &self,
        issue: &IssueNumber,
        entry: &Entry,
        cause: &Cause,
        transition: &Transition,
    ) -> StateFact {
        let Some(writer) = &self.facts else {
            return StateFact::Off;
        };
        let (cause, delivery) = match cause {
            Cause::Sweep => (StateCause::Sweep, None),
            Cause::Triggered { .. } => match entry.deliveries.as_slice() {
                [one] => (StateCause::Delivery, Some(one.clone())),
                _ => (StateCause::Delivery, None),
            },
        };
        match state_changed_fact(
            writer,
            issue,
            transition.kind,
            &transition.labels,
            &transition.from,
            &transition.to,
            transition.at,
            cause,
            delivery,
        ) {
            Ok(export) => StateFact::Built(export),
            Err(error) => StateFact::Unrecorded(error),
        }
    }

    /// The entries of every issue `issue` blocks in the same repository, with the close or reopen
    /// of `issue` as its cause: `Reopened` when the issue reads open now, `Closed` otherwise, so
    /// deliveries out of order give the change the facts show; and the entry of `issue`'s
    /// parent, by its number in the same repository, with the children mark
    /// ([`Entry::children`]).
    async fn fan_out(
        &self,
        tracker: &T,
        issue: &IssueNumber,
    ) -> Result<Vec<(IssueNumber, Entry)>, String> {
        let read = tracker
            .read_issue(issue.clone(), None)
            .await
            .map_err(|error| error.to_string())?;
        let change = if read.issue.state.eq_ignore_ascii_case("open") {
            BlockerChangeKind::Reopened
        } else {
            BlockerChangeKind::Closed
        };
        let blocked = tracker
            .read_dependencies(issue.clone(), Direction::Blocking)
            .await
            .map_err(|error| error.to_string())?;
        let parent = tracker
            .read_parent(issue.clone())
            .await
            .map_err(|error| error.to_string())?;
        let blocked = blocked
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
            });
        Ok(blocked
            .chain(parent.map(|parent| (parent.number, Entry::children())))
            .collect())
    }
}

impl<T, B> Evaluator<T, B>
where
    T: MergeTracker + MergeTokens<T> + CheckRunPosts + Send + Sync + 'static,
    T::Error: ReadFailure,
{
    /// The evaluators with the keeper switched on: an entry's PR cause runs the keeper's
    /// evaluation of the pull request ([`keeper_evaluate::evaluate`]) against `work_branch`,
    /// the branch factory pull requests merge into, and `required_ci`, the CI checks they must
    /// pass, after approvals, with a merge token the tracker mints for each merge call. `bees`
    /// are the bee's logins the pipeline pull request rule reads; with none, the skipped poster
    /// is off.
    ///
    /// The hook is built over the write handle the registry gives now; a tracker key it refuses
    /// sets no hook, and [`Evaluator::run`] refuses such a key before any cause.
    #[must_use]
    pub fn with_keeper(
        mut self,
        work_branch: BranchName,
        required_ci: Vec<String>,
        bees: Vec<Login>,
    ) -> Self {
        let Ok(tracker) = self.trackers.tracking(&self.tracker_key) else {
            return self;
        };
        let settings = Arc::new(self.settings.clone());
        let work_branch = Arc::new(work_branch);
        let required_ci: Arc<[String]> = required_ci.into();
        let bees: Arc<[Login]> = bees.into();
        self.keeper = Some(Arc::new(
            move |pr, head_shapes: Option<Arc<dyn HeadShapes>>, sink: Sink| {
                let tracker = Arc::clone(&tracker);
                let settings = Arc::clone(&settings);
                let work_branch = Arc::clone(&work_branch);
                let required_ci = Arc::clone(&required_ci);
                let bees = Arc::clone(&bees);
                Box::pin(async move {
                    let on_wait = |wait: &RestoreWait| sink(&wait.line().to_string());
                    keeper_evaluate::evaluate(
                        &*tracker,
                        &settings,
                        pr,
                        &work_branch,
                        &required_ci,
                        &bees,
                        head_shapes.as_deref(),
                        keeper_evaluate::RETRY_DELAY,
                        OnWait(&on_wait),
                    )
                    .await
                })
            },
        ));
        self
    }
}

/// Runs `evaluate` jobs with the [`Evaluator`] of each project it serves.
pub struct EvaluateHandler<T, B> {
    queue: PgJobQueue,
    evaluators: Served<Evaluator<T, B>>,
    settle: Duration,
}

impl<T, B> std::fmt::Debug for EvaluateHandler<T, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvaluateHandler")
            .field("projects", &self.evaluators.projects())
            .field("settle", &self.settle)
            .finish()
    }
}

impl<T, B> EvaluateHandler<T, B> {
    /// The handler of the projects of `evaluators`, each with its evaluators, built by the caller
    /// from the project's record and its repository's config, planning fan-outs on `queue`, with
    /// a settle delay of [`SETTLE`].
    pub fn new(
        queue: PgJobQueue,
        evaluators: impl IntoIterator<Item = (ProjectId, Evaluator<T, B>)>,
    ) -> Self {
        let table = Served::default();
        for (project, evaluator) in evaluators {
            table.set(&project, evaluator);
        }
        Self::shared(queue, table)
    }

    /// The handler of the projects `evaluators` holds when each job runs, a table its builder
    /// keeps setting entries in, planning fan-outs on `queue`, with a settle delay of
    /// [`SETTLE`].
    pub fn shared(queue: PgJobQueue, evaluators: Served<Evaluator<T, B>>) -> Self {
        Self {
            queue,
            evaluators,
            settle: SETTLE,
        }
    }

    /// The handler with a settle delay of `settle` instead.
    #[must_use]
    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }
}

impl<T, B> PlaneJobHandler for EvaluateHandler<T, B>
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
        + RepoReads
        + Send
        + Sync
        + 'static,
    T::Error: ReadFailure,
    B: BlobStore + 'static,
{
    /// Decodes the job's payload and runs its project's evaluators on its number, then plans the
    /// issue's assignment job after an approvals cause, whether or not the evaluation asks for a
    /// retry, and the fan-out. The attempt is refused under the never-retry class, before any
    /// planning, when the project's tracker key is a source's ([`tracking_failure`]). It fails
    /// for a job of a project the handler does not serve, on a queue
    /// error, when state-sync ended `failed` or `deferred`, and when the approvals line asks for
    /// a `retry`. A failure after the evaluation carries the facts of the writes it made
    /// ([`Evaluated::facts`]), which the queue appends in its failing's locked transaction, and
    /// a completion carries them in [`Done::facts`]. Otherwise the job completes with
    /// the carry rule over the base its settle state calls for: after a fresh triggered
    /// evaluation a new settle marker, re-opening after the settle delay; when a marker not yet
    /// due was set aside, that marker, re-opening when it is due; and otherwise nothing.
    fn run(&self, job: Job) -> HandlerFuture {
        let queue = self.queue.clone();
        let settle = self.settle;
        let scope = match &job.scope {
            JobScope::Service(ServiceScope {
                project,
                issue: Some(issue),
            }) => self
                .evaluators
                .get(project)
                .map(|evaluator| (project.clone(), issue.clone(), evaluator)),
            _ => None,
        };
        Box::pin(async move {
            let Some((project, issue, evaluator)) = scope else {
                return Err(AttemptFailure::failed().into());
            };
            let now = queue
                .plane_time()
                .await
                .map_err(|_| AttemptFailure::failed())?;
            let decoded = Entry::from_payload(&job.payload, now);
            let Evaluated {
                retry,
                fan_out,
                settle: need,
                facts,
            } = evaluator
                .run(issue.clone(), &decoded.entry)
                .await
                .map_err(|error| tracking_failure(&error))?;
            // Every failure from here on carries the facts of the writes already made, since
            // the next attempt finds them written and records nothing.
            let failed = |facts| HandlerFailure::with_facts(AttemptFailure::failed(), facts);
            if decoded.entry.approvals.is_some()
                // After the release, so an interaction stored before this read is seen, and one
                // stored later plans the job itself.
                && queue.plan_assignments(&project, &issue).await.is_err()
            {
                return Err(failed(facts));
            }
            if plan_all(&queue, &project, fan_out).await.is_err() || retry {
                return Err(failed(facts));
            }
            let (base, repeat_after) = completion(need, decoded.aside.as_ref(), now, settle);
            Ok(Done {
                usage: Value::Null,
                successors: Successors {
                    repeat_after,
                    carry: Some(Carry {
                        taken: job.payload,
                        base,
                    }),
                    ..Successors::default()
                },
                facts,
            })
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }

    /// [`evaluate_fact_issue`]: no issue for a pull request's evaluation.
    fn fact_issue(&self, job: &Job) -> Option<IssueNumber> {
        evaluate_fact_issue(job)
    }
}

/// The issue a failed `evaluate` job writes the executor's failure facts about: `None` when its
/// payload holds the PR cause, whose number is a pull request's, and otherwise the job's number
/// ([`crate::facts::plane::job_issue`]).
pub fn evaluate_fact_issue(job: &Job) -> Option<IssueNumber> {
    if job.payload.get(PULL).is_some() {
        return None;
    }
    crate::facts::plane::job_issue(job)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use mintswarm_domain::ids::{JobId, LeaseEpoch};
    use mintswarm_proto::job::v1::JobStatus;

    use super::*;

    /// An `evaluate` job of issue 7 in project `p`, with `payload`.
    fn evaluate_job(payload: Value) -> Job {
        Job {
            id: JobId("1".to_owned()),
            scope: JobScope::Service(ServiceScope {
                project: ProjectId("p".to_owned()),
                issue: Some(IssueNumber(7)),
            }),
            kind: Kind::Job(JobKind::Evaluate),
            executor: Executor::Plane,
            status: JobStatus::Leased,
            requirements: Value::Null,
            payload,
            priority: 0,
            not_before: SystemTime::UNIX_EPOCH,
            open_since: SystemTime::UNIX_EPOCH,
            created_at: SystemTime::UNIX_EPOCH,
            attempts: 0,
            gate_rounds: 0,
            coalesce_key: None,
            rerun: false,
            assigned_runner: None,
            assigned_at: None,
            last_executor: None,
            lease: None,
            lease_epoch: LeaseEpoch(1),
            refused_at: None,
        }
    }

    #[test]
    fn a_pull_requests_evaluation_names_no_issue() {
        let payload = Entry::pull().to_payload("h");
        assert_eq!(evaluate_fact_issue(&evaluate_job(payload)), None);
    }

    #[test]
    fn an_issues_evaluation_names_its_number() {
        let payload = Entry::triggered(Vec::new()).to_payload("h");
        assert_eq!(
            evaluate_fact_issue(&evaluate_job(payload)),
            Some(IssueNumber(7))
        );
    }
}
