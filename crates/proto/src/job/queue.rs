//! The job queue's model: a queued job, the pure rules that decide its readiness, leases, fences
//! and retries, and the [`JobQueue`] contract every store of the queue implements.
//!
//! The queue is a live-only DAG of jobs. A job is one unit of the pipeline model; a blocking edge
//! says that one job waits on another, for a [`BlockReason`]. A finished job is deleted with its
//! edges, so an absent job blocks nothing; a failed or cancelled job stays and blocks.
//!
//! Every rule here is a pure function of the job and plain inputs, with `now` passed in, so a
//! store can mirror it in its own query language and keep its own clock. The vocabulary (job
//! kinds, interaction kinds, executors, statuses and edge reasons) is the generated [`v1`] enums,
//! with their rules and a job's stored [`Kind`] in [`crate::job::kind`], and the retry rule,
//! [`Retries`], is in [`mintswarm_domain::queue`].
//! `docs/architecture/job-queue.md` describes the model as a whole.
//!
//! [`v1`]: crate::job::v1

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use crate::job::interaction::{Answer, Answered, EndedInteraction, RecordedJob};
use crate::job::kind::Kind;
use crate::job::v1::{BlockReason, Executor, JobKind, JobStatus, WorkItemKind};
use crate::runner::v1::AttemptOutcomeKind;
use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{
    AttemptId, ConsoleSessionId, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId,
    RunnerId, WorkItemId,
};
use mintswarm_domain::interaction::EndingRule;
use mintswarm_domain::queue::{DEFAULT_AFFINITY_GRACE, Retries, RetryClass, RetryDecision};
use serde_json::Value;

/// Who holds a job's lease, or last held it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    /// A plane instance, by its per-process instance id.
    Plane(String),
    /// A runner.
    Runner(RunnerId),
    /// A console session, the session executor a console MCP holds leases for (design #577,
    /// §6).
    Session(ConsoleSessionId),
}

impl fmt::Display for Holder {
    /// `plane:<instance>` for a plane instance, the runner id for a runner, and
    /// `session:<uuid>` for a console session.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plane(instance) => write!(f, "plane:{instance}"),
            Self::Runner(runner) => f.write_str(&runner.0),
            Self::Session(session) => write!(f, "session:{}", session.0),
        }
    }
}

/// The project and tracker number of a service job that has no work item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceScope {
    /// The project the job serves.
    pub project: ProjectId,
    /// The tracker number it serves; `None` for a whole-project job such as a `sweep` or a
    /// `sweep_commit`.
    pub issue: Option<IssueNumber>,
}

/// What a queued job belongs to: a work item, or, for a service job with none, a project and
/// number, or nothing at all for a plane-wide service job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobScope {
    /// The work item the job belongs to.
    Item(WorkItemId),
    /// An `evaluate`, `sweep`, `sweep_commit`, `reconcile`, `replan`, `reconcile_pull`,
    /// `priority_read` or `effect` service job's project and number, a review request
    /// interaction job's project and its pull request's number, or a notice interaction job's
    /// project with no number ([`Kind::may_lack_work_item`]).
    Service(ServiceScope),
    /// A plane-wide service job, such as `prune_attempts`, with neither a work item nor a
    /// project ([`Kind::plane_wide`]).
    Plane,
}

/// A job's lease: the time-limited hold of one executor on it, kept on the job's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    /// Who holds it.
    pub holder: Holder,
    /// The attempt it was granted for; with the job's epoch, the fence.
    pub attempt: AttemptId,
    /// When it lapses unless renewed.
    pub expires_at: SystemTime,
}

/// A queued job, as its row holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    /// The job's id.
    pub id: JobId,
    /// The work item it belongs to, or a service job's project and number.
    pub scope: JobScope,
    /// What the job does.
    pub kind: Kind,
    /// Who takes it.
    pub executor: Executor,
    /// The stored status; `ready`, `suspended` and `stale` are derived by [`Job::ready`],
    /// [`Job::suspended`] and [`Job::stale`].
    pub status: JobStatus,
    /// A runner job's capability filters.
    pub requirements: Value,
    /// What the executor needs: stage inputs, questions, package references and so on.
    pub payload: Value,
    /// Higher is taken first.
    pub priority: i32,
    /// The job is not ready before this time: a retry's backoff, or a settle repeat.
    pub not_before: SystemTime,
    /// When the job last joined the open list; among equal priorities, older is taken first.
    pub open_since: SystemTime,
    /// When the job was inserted.
    pub created_at: SystemTime,
    /// The failed attempts counted against the job's retry settings.
    pub attempts: u32,
    /// The failed gate rounds of an implement or address step.
    pub gate_rounds: u32,
    /// A key that keeps at most one such job, such as `evaluate:<project>:<number>`.
    pub coalesce_key: Option<String>,
    /// Set when the job must run again after the current attempt completes.
    pub rerun: bool,
    /// A runner job's assigned runner, the plane's choice.
    pub assigned_runner: Option<RunnerId>,
    /// When the runner was assigned.
    pub assigned_at: Option<SystemTime>,
    /// Who last held the job's lease; a resumed job prefers it.
    pub last_executor: Option<Holder>,
    /// The current lease, set exactly while the job is `leased`.
    pub lease: Option<Lease>,
    /// The fence's epoch, raised by every grant; it only grows.
    pub lease_epoch: LeaseEpoch,
    /// When a failure with [`RetryClass::Never`] refused the job: a refused job is never ready
    /// again and stays until a person cancels or deletes it.
    pub refused_at: Option<SystemTime>,
}

/// How an attempt failed: its outcome, when the host asked for one, how long to wait before
/// the next attempt, such as a tracker's rate-limit wait, and whether the job may run again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptFailure {
    /// The outcome the attempt is logged with.
    pub outcome: AttemptOutcomeKind,
    /// The host's wait; a retry waits at least this long.
    pub retry_after: Option<Duration>,
    /// Whether the job may be retried; [`RetryClass::Never`] refuses it.
    pub class: RetryClass,
}

impl AttemptFailure {
    /// A plain failure: [`AttemptOutcomeKind::Failed`] with no host wait, retryable.
    pub const fn failed() -> Self {
        Self {
            outcome: AttemptOutcomeKind::Failed,
            retry_after: None,
            class: RetryClass::Retryable,
        }
    }

    /// A never-retry failure logged with `outcome`: it refuses the job, whatever the retries
    /// left.
    pub const fn refused(outcome: AttemptOutcomeKind) -> Self {
        Self {
            outcome,
            retry_after: None,
            class: RetryClass::Never,
        }
    }

    /// What follows this failure as the `attempts`-th counted failure under `retries`:
    /// [`RetryDecision::Refuse`] for a [`RetryClass::Never`] failure, whatever the retries left,
    /// and otherwise [`Retries::decide_after`] with the failure's host wait.
    pub fn decide(self, retries: Retries, attempts: u32) -> RetryDecision {
        match self.class {
            RetryClass::Never => RetryDecision::Refuse,
            RetryClass::Retryable => retries.decide_after(attempts, self.retry_after),
        }
    }
}

impl From<AttemptOutcomeKind> for AttemptFailure {
    /// `outcome` with no host wait, retryable.
    fn from(outcome: AttemptOutcomeKind) -> Self {
        Self {
            outcome,
            retry_after: None,
            class: RetryClass::Retryable,
        }
    }
}

/// The retry settings of every job kind, already resolved from `pipeline.retries` and
/// `pipeline.<stage>.retries`: a shared default and the per-kind overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetrySettings {
    /// The shared default, `pipeline.retries`.
    pub default: Retries,
    /// The job kinds whose stage block overrides the default.
    pub by_kind: BTreeMap<JobKind, Retries>,
}

impl Default for RetrySettings {
    /// [`Retries::default`] for every kind, with no overrides.
    fn default() -> Self {
        Self {
            default: Retries::default(),
            by_kind: BTreeMap::new(),
        }
    }
}

impl RetrySettings {
    /// The settings `kind` runs under: its override, or else the default. An interaction kind
    /// always gets the default.
    pub fn for_kind(&self, kind: Kind) -> Retries {
        match kind {
            Kind::Job(kind) => self.by_kind.get(&kind).copied().unwrap_or(self.default),
            Kind::Interaction(_) => self.default,
        }
    }
}

/// What an expiry left the job as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    /// The job is `open` with retries left.
    Reopened,
    /// The lost attempt used up the job's retries: it is `open` but never ready until a person
    /// clears its escalation.
    Exhausted,
}

/// A job an expiry took back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expired {
    /// The job.
    pub job: JobId,
    /// What the expiry left it as.
    pub expiry: Expiry,
}

/// Why a rule refused to change a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleError {
    /// Only an `open` or `failed` job can be granted a lease.
    NotTakeable(JobStatus),
    /// Only a `leased` job can fail.
    NotLeased(JobStatus),
    /// The lease epoch is at its maximum and cannot grow.
    EpochOverflow,
    /// A time computed from `now` is out of range.
    TimeOverflow,
}

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotTakeable(status) => write!(f, "a {status} job cannot be granted a lease"),
            Self::NotLeased(status) => write!(f, "a {status} job holds no lease"),
            Self::EpochOverflow => f.write_str("the lease epoch cannot grow further"),
            Self::TimeOverflow => f.write_str("the time is out of range"),
        }
    }
}

impl std::error::Error for RuleError {}

impl Job {
    /// Whether the job can be taken now: `open` or `failed`, not refused, with retries left
    /// under `retries`, not `blocked` by any edge, its work item not `paused`, and `not_before`
    /// reached.
    ///
    /// An exhausted job is never ready, whether it failed or was re-opened by an expiry, since a
    /// lost lease counts against attempts too. It becomes ready again only once a person's answer
    /// to its escalation resets `attempts`. A refused job, one with `refused_at` set, is never
    /// ready at all.
    pub fn ready(&self, blocked: bool, paused: bool, retries: Retries, now: SystemTime) -> bool {
        matches!(self.status, JobStatus::Open | JobStatus::Failed)
            && self.refused_at.is_none()
            && !retries.exhausted(self.attempts)
            && !blocked
            && !paused
            && self.not_before <= now
    }

    /// Whether the job is suspended: `open`, blocked by an `interaction` edge among
    /// `blocked_by`, the reasons of the edges that block it, and with a last executor to resume
    /// on.
    pub fn suspended(&self, blocked_by: &[BlockReason]) -> bool {
        self.status == JobStatus::Open
            && blocked_by.contains(&BlockReason::Interaction)
            && self.last_executor.is_some()
    }

    /// Whether the job is stale: [`ready`](Job::ready), assigned to a runner, and left untaken
    /// by it for longer than `threshold`, so it may go to another runner.
    ///
    /// Staleness runs from the latest of `assigned_at`, `open_since` and `not_before`: a job
    /// that rejoins the open list, resumed or re-opened, or that comes out of a retry backoff,
    /// gives its assigned runner the whole threshold again before it can move.
    pub fn stale(
        &self,
        blocked: bool,
        paused: bool,
        retries: Retries,
        now: SystemTime,
        threshold: Duration,
    ) -> bool {
        self.ready(blocked, paused, retries, now)
            && self.assigned_at.is_some_and(|at| {
                now.duration_since(at.max(self.open_since).max(self.not_before))
                    .is_ok_and(|waiting_for| waiting_for > threshold)
            })
    }

    /// Grants the job's lease to `holder` for `attempt` until `now + ttl`, and returns the
    /// fence every write for the attempt carries.
    ///
    /// Only an `open` or `failed` job can be granted. The epoch grows by one, so no earlier
    /// fence matches again, and `holder` becomes the last executor. On an error nothing changes.
    pub fn grant(
        &mut self,
        holder: Holder,
        attempt: AttemptId,
        now: SystemTime,
        ttl: Duration,
    ) -> Result<Fence, RuleError> {
        if !matches!(self.status, JobStatus::Open | JobStatus::Failed) {
            return Err(RuleError::NotTakeable(self.status));
        }
        let epoch = self
            .lease_epoch
            .0
            .checked_add(1)
            .ok_or(RuleError::EpochOverflow)?;
        let expires_at = now.checked_add(ttl).ok_or(RuleError::TimeOverflow)?;
        self.status = JobStatus::Leased;
        self.lease_epoch = LeaseEpoch(epoch);
        self.last_executor = Some(holder.clone());
        self.lease = Some(Lease {
            holder,
            attempt: attempt.clone(),
            expires_at,
        });
        Ok(Fence {
            attempt,
            lease_epoch: LeaseEpoch(epoch),
        })
    }

    /// Whether `fence` is the job's current one: the job is `leased`, and the lease's attempt
    /// and the job's epoch equal the fence's.
    pub fn fence_matches(&self, fence: &Fence) -> bool {
        self.status == JobStatus::Leased
            && self.lease_epoch == fence.lease_epoch
            && self
                .lease
                .as_ref()
                .is_some_and(|lease| lease.attempt == fence.attempt)
    }

    /// Renews the lease until `now + ttl` when `fence` matches and the lease has not expired;
    /// returns whether it did. A `false` means the lease is revoked for the fence's holder.
    pub fn renew(
        &mut self,
        fence: &Fence,
        now: SystemTime,
        ttl: Duration,
    ) -> Result<bool, RuleError> {
        if !self.fence_matches(fence) {
            return Ok(false);
        }
        let Some(lease) = self.lease.as_mut() else {
            return Ok(false);
        };
        if lease.expires_at <= now {
            return Ok(false);
        }
        lease.expires_at = now.checked_add(ttl).ok_or(RuleError::TimeOverflow)?;
        Ok(true)
    }

    /// Takes back an expired lease; returns `None` when it did not, and otherwise whether the
    /// job is left with retries under `retries`.
    ///
    /// A `leased` job whose lease expired by `now` becomes `open`: its lease is cleared, its
    /// last executor kept, `open_since` set to `now` and its epoch left as it is. The lost attempt
    /// counts against `attempts`, as [`AttemptOutcomeKind::Lost`] does, so a job re-opened this way
    /// may be exhausted and not ready: [`Expiry::Exhausted`] tells the caller to raise its
    /// escalation, as [`RetryDecision::Escalate`] does after [`Job::fail`].
    pub fn expire(&mut self, retries: Retries, now: SystemTime) -> Option<Expiry> {
        let expired = self.status == JobStatus::Leased
            && self
                .lease
                .as_ref()
                .is_some_and(|lease| lease.expires_at <= now);
        if !expired {
            return None;
        }
        self.status = JobStatus::Open;
        self.lease = None;
        self.open_since = now;
        self.attempts = self.attempts.saturating_add(1);
        Some(if retries.exhausted(self.attempts) {
            Expiry::Exhausted
        } else {
            Expiry::Reopened
        })
    }

    /// Records a failure of the leased job and applies the retry rule under `retries`:
    /// [`Job::fail_after`] with no host wait.
    pub fn fail(&mut self, retries: Retries, now: SystemTime) -> Result<RetryDecision, RuleError> {
        self.fail_after(retries, AttemptFailure::failed(), now)
    }

    /// Records `failure` of the leased job and applies [`AttemptFailure::decide`] under
    /// `retries`, waiting at least the failure's host `retry_after` before a retry.
    ///
    /// Every failure of a job counts as an attempt, [`AttemptOutcomeKind::Throttled`] included, as
    /// design §5.4 sets ("tracker errors fail the attempt under `pipeline.retries`").
    /// [`AttemptOutcomeKind::counts_as_attempt`] is the stage table's rule, not the queue's.
    /// `attempts` grows by one, the job becomes `failed` and its lease is cleared; the job stays
    /// and keeps blocking. On [`RetryDecision::Retry`], `not_before` moves to `now` plus the
    /// larger of the backoff and `retry_after`. On [`RetryDecision::Escalate`], `not_before` is
    /// left alone and the job is not ready from then on, because [`Job::ready`] refuses an
    /// exhausted job. On [`RetryDecision::Refuse`], given by a [`RetryClass::Never`] failure
    /// even on the last attempt, `not_before` is left alone and `refused_at` set to `now`, so
    /// the job is never ready again. On an error nothing changes.
    pub fn fail_after(
        &mut self,
        retries: Retries,
        failure: AttemptFailure,
        now: SystemTime,
    ) -> Result<RetryDecision, RuleError> {
        if self.status != JobStatus::Leased {
            return Err(RuleError::NotLeased(self.status));
        }
        let attempts = self.attempts.saturating_add(1);
        let decision = failure.decide(retries, attempts);
        match decision {
            RetryDecision::Retry { delay } => {
                self.not_before = now.checked_add(delay).ok_or(RuleError::TimeOverflow)?;
            }
            RetryDecision::Refuse => self.refused_at = Some(now),
            RetryDecision::Escalate => {}
        }
        self.attempts = attempts;
        self.status = JobStatus::Failed;
        self.lease = None;
        Ok(decision)
    }
}

/// A work item a new job belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewWorkItem {
    /// The project it is in.
    pub project: ProjectId,
    /// Its tracker number; a work item is unique by project and number.
    pub issue: IssueNumber,
    /// Its kind.
    pub kind: WorkItemKind,
    /// The parent issue of a decomposed parent's child.
    pub parent: Option<IssueNumber>,
}

/// What a job to insert belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewJobScope {
    /// The work item, inserted when its project and number have none yet.
    Item(NewWorkItem),
    /// An `evaluate`, `sweep`, `sweep_commit`, `reconcile`, `replan`, `reconcile_pull`,
    /// `priority_read` or `effect` service job's project and number, a review request
    /// interaction job's project and its pull request's number, or a notice interaction job's
    /// project with no number ([`Kind::may_lack_work_item`]).
    Service(ServiceScope),
    /// A plane-wide service job, with neither a work item nor a project ([`Kind::plane_wide`]).
    Plane,
}

/// A job to insert.
#[derive(Clone, Debug, PartialEq)]
pub struct NewJob {
    /// What it belongs to.
    pub scope: NewJobScope,
    /// What the job does.
    pub kind: Kind,
    /// Who takes it.
    pub executor: Executor,
    /// A runner job's capability filters.
    pub requirements: Value,
    /// What the executor needs.
    pub payload: Value,
    /// Higher is taken first.
    pub priority: i32,
    /// How long after the store's own clock reads at insert it becomes takeable; zero for at
    /// once. A store never takes an absolute time from its caller.
    pub delay: Duration,
    /// A key that keeps at most one such job.
    pub coalesce_key: Option<String>,
}

/// One end of an edge to insert: an existing job, a job that may be gone, or one of the same
/// call's new jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EdgeEnd {
    /// A job already in the queue; an absent one refuses the call.
    Job(JobId),
    /// A job that may already be gone: when it is absent, the edge is skipped, since under the
    /// live-only rule an absent job blocks nothing.
    Live(JobId),
    /// The new job at this index of the same call's jobs.
    New(usize),
}

/// A blocking edge to insert together with new jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEdge {
    /// The job that waits.
    pub blocked: EdgeEnd,
    /// The job it waits on.
    pub blocker: EdgeEnd,
    /// Why.
    pub reason: BlockReason,
}

/// The jobs and edges a `complete` inserts in the transaction that ends the attempt: the
/// completed job's successors. An edge's [`EdgeEnd::New`] indexes `jobs`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Successors {
    /// The jobs to insert, each interaction with its record.
    pub jobs: Vec<RecordedJob>,
    /// The edges to insert.
    pub edges: Vec<NewEdge>,
    /// When set, the completed job is not deleted but re-opened, with the same id and key and
    /// its counted failures, `attempts`, reset to 0, and is not ready until this long after the
    /// store's clock: a job that plans itself again, such as `prune_attempts`. A `rerun` takes
    /// precedence and re-opens the job at once.
    pub repeat_after: Option<Duration>,
    /// When set, a job the `complete` re-opens, through `rerun` or `repeat_after`, gets
    /// [`Carry::payload`] of its payload as it stands then, instead of keeping it whole.
    pub carry: Option<Carry>,
}

/// The payload a re-opened job carries forward: what its handler chose to keep, plus whatever
/// was coalesced into it during the attempt.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Carry {
    /// The payload as the attempt took it.
    pub taken: Value,
    /// The payload the handler keeps, whatever arrived during the attempt.
    pub base: Value,
}

impl Carry {
    /// The carry rule: `base`, with every key of `current` whose value differs from the same
    /// key's in `taken`, or that `taken` lacks, set over it. With no such key, the result is
    /// `base`. A `current` or `taken` that is not an object counts as having no keys.
    pub fn payload(&self, current: &Value) -> Value {
        let mut out = match &self.base {
            Value::Object(base) => base.clone(),
            _ => serde_json::Map::new(),
        };
        if let Value::Object(current) = current {
            for (key, value) in current {
                if self.taken.get(key) != Some(value) {
                    out.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(out)
    }
}

/// What a [`JobQueue::coalesce`] did, with the id of the job that holds the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Coalesced {
    /// No job held the key: the job was inserted.
    Inserted(JobId),
    /// An `open` or `failed` job held the key: the payload was merged into it.
    Merged(JobId),
    /// A `leased` job held the key: the payload was merged into it and `rerun` set, so it runs
    /// once more when the current attempt completes.
    Rerun(JobId),
    /// A `cancelled` or refused job held the key: nothing changed, since a person decides on it.
    Unchanged(JobId),
}

impl Coalesced {
    /// The id of the job that holds the key.
    pub fn job(&self) -> &JobId {
        match self {
            Self::Inserted(job) | Self::Merged(job) | Self::Rerun(job) | Self::Unchanged(job) => {
                job
            }
        }
    }
}

/// A blocking edge between two jobs in the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    /// The job that waits.
    pub blocked: JobId,
    /// The job it waits on.
    pub blocker: JobId,
    /// Why.
    pub reason: BlockReason,
}

/// Which ready jobs a `take` selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeFilter {
    /// Only jobs of this executor.
    pub executor: Executor,
    /// For runner jobs, only those assigned to this runner.
    pub runner: Option<RunnerId>,
    /// Only jobs of these kinds; `None` for any kind. An executor names the kinds it has
    /// handlers for, so a job it cannot run is never taken and never burns an attempt.
    pub kinds: Option<Vec<Kind>>,
    /// At most this many.
    pub limit: u32,
    /// The retry settings, so the selection refuses exhausted jobs as [`Job::ready`] does.
    pub retries: RetrySettings,
}

/// A job a `take` granted, with the fence of its new lease.
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    /// The job, as it stands after the grant.
    pub job: Job,
    /// The fence every write for the attempt carries.
    pub fence: Fence,
}

/// The continued grant a [`JobQueue::complete`] makes to the console session that completes the
/// job (design #577, §11): what the session is and what its grants run under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContinueFor {
    /// The console session that holds the fenced job and receives the grants.
    pub session: ConsoleSessionId,
    /// The length of each granted lease.
    pub lease: Duration,
    /// The retry settings, so a successor is judged ready as [`Job::ready`] judges it.
    pub retries: RetrySettings,
    /// The window a runner must have been seen within to be live, as [`AssignSettings::liveness`]
    /// sets it for the assigner pass.
    pub liveness: Duration,
}

/// What a [`JobQueue::complete`] did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completed {
    /// The successors' ids, in order.
    pub successors: Vec<JobId>,
    /// The continued grants to the [`ContinueFor`] session, in claim order; empty without one.
    pub continued: Vec<Taken>,
}

/// A held lease's fence with the job it is on: what a console session renews.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFence {
    /// The job.
    pub job: JobId,
    /// The fence of its lease.
    pub fence: Fence,
}

/// Why a [`JobQueue::take_offered`] took nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferRefusal {
    /// Another holder leases the job.
    Taken,
    /// The job is in backoff, its work item paused, or it is exhausted or refused.
    NotReady,
    /// The job is gone, cancelled, not a runner job of a work item, or not offered.
    NotFound,
}

/// What a [`JobQueue::take_offered`] did.
#[derive(Clone, Debug, PartialEq)]
pub enum OfferTake {
    /// The job was granted to the holder.
    Granted(Taken),
    /// The holder already leases the job: nothing changed, and this is its lease.
    Held(Taken),
    /// Nothing changed.
    Refused(OfferRefusal),
}

/// What a [`JobQueue::renew_held`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldRenewal {
    /// One entry per fence of the call, in its order: the renewed lease's new expiry, or `None`
    /// when the lease is revoked for the holder.
    pub leases: Vec<Option<SystemTime>>,
    /// The fences of every unexpired lease the holder holds, in ascending order of job id.
    pub held: Vec<JobFence>,
    /// The store's clock when it renewed.
    pub plane_time: SystemTime,
}

/// The result of a fenced write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fenced<T> {
    /// The fence matched and the write was made.
    Accepted(T),
    /// The fence is not the job's current one, or the job is gone; nothing changed.
    Stale,
}

/// Where the work in progress of a suspended attempt is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRef {
    /// The WIP ref.
    pub wip_ref: String,
    /// The commit it points at.
    pub wip_commit: String,
}

/// What a [`JobQueue::suspend`] left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuspendedJob {
    /// The job.
    pub job: JobId,
    /// Whether an interaction blocks it. When false, its answer came first, or the caller has
    /// yet to write the interaction's edge: the job is not held back by one.
    pub waiting: bool,
}

/// How an attempt ended, as the attempt log records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoggedOutcome {
    /// One of the attempt outcomes.
    Attempt(AttemptOutcomeKind),
    /// The job was suspended and its lease released.
    Suspended,
    /// The runner assignment went stale and moved to another runner.
    Reassigned,
    /// The job was dropped, for example when its issue closed.
    Dropped,
    /// The work item was rolled back by a `reject`.
    Rejected,
    /// An interpreted comment was not read as a command.
    Unread,
}

impl LoggedOutcome {
    /// The outcome's stored name: an attempt outcome's generated `ATTEMPT_OUTCOME_KIND_*` name,
    /// or the log's own snake_case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attempt(outcome) => outcome.as_str_name(),
            Self::Suspended => "suspended",
            Self::Reassigned => "reassigned",
            Self::Dropped => "dropped",
            Self::Rejected => "rejected",
            Self::Unread => "unread",
        }
    }

    /// Reads a stored name back, as [`LoggedOutcome::as_str`] writes it: an attempt outcome's
    /// generated name, or one of the log's own names. `None` for any other text.
    pub fn from_str_name(name: &str) -> Option<Self> {
        AttemptOutcomeKind::from_str_name(name)
            .map(Self::Attempt)
            .or(match name {
                "suspended" => Some(Self::Suspended),
                "reassigned" => Some(Self::Reassigned),
                "dropped" => Some(Self::Dropped),
                "rejected" => Some(Self::Rejected),
                "unread" => Some(Self::Unread),
                _ => None,
            })
    }
}

impl fmt::Display for LoggedOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One row of the attempt log, which lives outside the queue and outlives the job.
#[derive(Clone, Debug, PartialEq)]
pub struct AttemptRecord {
    /// The job; it may be gone.
    pub job: JobId,
    /// The project; `None` for a plane-wide service job.
    pub project: Option<ProjectId>,
    /// The tracker number, when the job had a work item.
    pub issue: Option<IssueNumber>,
    /// The job's kind.
    pub kind: Kind,
    /// The attempt.
    pub attempt: AttemptId,
    /// The epoch the attempt ran under.
    pub lease_epoch: LeaseEpoch,
    /// Who ran it.
    pub executor: Holder,
    /// When the lease was granted.
    pub started_at: SystemTime,
    /// When the attempt ended.
    pub ended_at: SystemTime,
    /// How it ended.
    pub outcome: LoggedOutcome,
    /// The harness's usage report, when there is one.
    pub usage: Value,
}

/// What an assigner pass runs under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssignSettings {
    /// How long an assigned runner has to claim a job before it is stale
    /// ([`DEFAULT_ASSIGNMENT_TIMEOUT`](mintswarm_domain::queue::DEFAULT_ASSIGNMENT_TIMEOUT) unless
    /// configured).
    pub assignment_timeout: Duration,
    /// The window a runner must have been seen within to be live: the lease's length.
    pub liveness: Duration,
    /// The retry settings, so the pass skips exhausted jobs as [`Job::ready`] does.
    pub retries: RetrySettings,
    /// How long a bound job waits for its run's home runner once the pass finds it away, by
    /// project.
    pub affinity_grace: AffinityGraces,
}

/// The affinity grace of each project, `pipeline.affinity_grace`: how long a bound job waits for
/// its run's home runner, from the moment the assigner pass first finds the home away, before
/// the run may be reported as having lost it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AffinityGraces {
    /// The grace of a project not in [`projects`](Self::projects), and of a job with no project.
    pub default: Duration,
    /// The grace of each project that sets its own.
    pub projects: BTreeMap<ProjectId, Duration>,
}

impl AffinityGraces {
    /// The grace of `project`: its own, or the default.
    pub fn of(&self, project: &ProjectId) -> Duration {
        self.projects.get(project).copied().unwrap_or(self.default)
    }
}

impl Default for AffinityGraces {
    /// [`DEFAULT_AFFINITY_GRACE`] for every project.
    fn default() -> Self {
        Self {
            default: DEFAULT_AFFINITY_GRACE,
            projects: BTreeMap::new(),
        }
    }
}

/// Why an assigner pass moved an assignment to another runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MoveReason {
    /// The assigned runner did not claim the job within the assignment timeout.
    Timeout,
    /// The assigned runner was not seen within the liveness window.
    Unseen,
    /// The assigned runner is live but no longer fits the job.
    Misfit,
    /// The job is bound to a run whose home runner stands, and the assigned runner is not that
    /// home.
    Home,
}

impl MoveReason {
    /// The reason's stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Unseen => "unseen",
            Self::Misfit => "misfit",
            Self::Home => "home",
        }
    }
}

impl fmt::Display for MoveReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A job an assigner pass gave to a runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssignedJob {
    /// The job.
    pub job: JobId,
    /// The runner it is assigned to now.
    pub runner: RunnerId,
    /// The runner it moved from and why, when it was assigned before.
    pub moved: Option<(RunnerId, MoveReason)>,
}

/// What an assigner pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assigned {
    /// The jobs it assigned or moved, the moves logged as `reassigned`.
    pub assigned: Vec<AssignedJob>,
    /// The jobs no runner fits that it blocked with a new `capacity` job.
    pub capacity_raised: Vec<JobId>,
    /// The `capacity` jobs it deleted because a runner fits their job now.
    pub capacity_deleted: Vec<JobId>,
    /// The bound jobs whose home it found away and stamped.
    pub home_stamped: Vec<JobId>,
    /// The bound jobs whose stamp it cleared, their home back or their run without a standing
    /// home.
    pub home_unstamped: Vec<JobId>,
}

impl Assigned {
    /// Whether the pass changed nothing.
    pub fn is_empty(&self) -> bool {
        self.assigned.is_empty()
            && self.capacity_raised.is_empty()
            && self.capacity_deleted.is_empty()
            && self.home_stamped.is_empty()
            && self.home_unstamped.is_empty()
    }
}

/// A store of the job queue: the storage primitives, the assigner pass, `suspend` and `answer`,
/// which the plane's Postgres store implements.
///
/// **The lock rule.** Every primitive that inserts, updates or deletes work items, jobs or edges
/// runs in one transaction under the queue's one transaction-scoped lock, taken first. `renew` and
/// `renew_held` are the exceptions: they take no lock, and a grant that raises the epoch under the
/// lock makes a racing renewal match nothing. No tracker, git or runner call runs under the lock: a
/// transaction reads, decides with this module's pure rules, and writes.
///
/// **The live-only rule.** The queue holds live work only. A finished job is deleted with its
/// edges, so an absent job blocks nothing; a failed or cancelled job stays and keeps blocking.
/// History goes to the attempt log, which is never read for readiness.
///
/// The behaviour operations are added by the work that needs them: `cancel`, `resume`, `drop`
/// and `restart` for the lifecycle. `assign`, the assigner pass, and `suspend` and `answer`, for
/// interaction jobs, are the first of them.
pub trait JobQueue: Send + Sync {
    /// The store's error.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts `jobs` and `edges` in one transaction and returns the new jobs' ids, in order.
    /// An edge's [`EdgeEnd::New`] indexes `jobs`, and an edge with an [`EdgeEnd::Live`] end on
    /// a job that is absent is skipped. Refuses an edge that would close a cycle,
    /// a job with no work item whose kind is not [`Kind::may_lack_work_item`], and a job whose
    /// scope is [`NewJobScope::Plane`] exactly when its kind is not [`Kind::plane_wide`]. Each
    /// job's `not_before` is the store's clock plus its `delay`.
    ///
    /// A job whose kind [has a record](Kind::has_record) comes with one, and the two are written
    /// together. Refuses such a job without a record, and a record on any other job, before
    /// anything is written. The interactions of one request, named by their asking job and its
    /// `request_id`, share one row for it, also across calls, and the first content stays.
    fn insert(
        &self,
        jobs: Vec<impl Into<RecordedJob> + Send>,
        edges: Vec<NewEdge>,
    ) -> impl Future<Output = Result<Vec<JobId>, Self::Error>> + Send;

    /// Plans `job` under its `coalesce_key` in one transaction, so at most one job holds the
    /// key. When no job holds it, `job` is inserted as [`JobQueue::insert`] does. Otherwise the
    /// merge rule applies to the job that holds it: an `open` or `failed` job has `job`'s payload
    /// merged into its own, key by key, the new values winning; a `leased` job is merged too, and
    /// its `rerun` set, so [`JobQueue::complete`] re-opens it once instead of deleting it; a
    /// `cancelled` job, or a refused one (with `refused_at` set), is left unchanged, its
    /// attempts and payload included. An `open` holder's `not_before` becomes the earlier of
    /// its own and the store's clock plus `job.delay`, so a new hand-off never waits behind a
    /// later repeat; a `failed` holder's stays, so its retry backoff and any host `retry_after`
    /// hold. Otherwise only the payload merges: the holder's kind, scope and priority stay.
    /// Refuses a job with no key, and a key held by a job of another kind.
    ///
    /// The record rule of [`JobQueue::insert`] holds whether or not the key is held. An
    /// interaction that holds the key keeps its id and its record, and no second one is written.
    /// An `escalation` also keeps its payload, since its resume kind belongs to the cause its
    /// record holds.
    fn coalesce(
        &self,
        job: impl Into<RecordedJob> + Send,
    ) -> impl Future<Output = Result<Coalesced, Self::Error>> + Send;

    /// Adds a blocking edge; refuses one that would close a cycle.
    fn link(&self, edge: Edge) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes the edge from `blocked` to `blocker`. A job left with no blocker joins the open
    /// list again: its `open_since` becomes now.
    fn unlink(
        &self,
        blocked: JobId,
        blocker: JobId,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Selects up to `filter.limit` jobs of `filter.kinds`, when set, that [`Job::ready`]
    /// accepts under `filter.retries.for_kind(job.kind)`, by priority and then age in the open
    /// list, and grants each a lease of `lease` to `holder`. A refused job is never selected.
    fn take(
        &self,
        filter: TakeFilter,
        holder: Holder,
        lease: Duration,
    ) -> impl Future<Output = Result<Vec<Taken>, Self::Error>> + Send;

    /// Ends the fenced attempt in one transaction: inserts `successors` as [`JobQueue::insert`]
    /// does, then ends the job. When `rerun` is set the job re-opens at once, with `rerun`
    /// cleared; otherwise, when `successors.repeat_after` is set, it re-opens with the same id
    /// and key, `attempts` reset to 0 and `not_before` that long after the store's clock, so
    /// each repeat starts with all its retries. A job it re-opens either way gets
    /// `successors.carry`'s [`Carry::payload`] of its current payload when `carry` is set, and
    /// keeps its payload otherwise. A job not re-opened is deleted with its edges, its work
    /// item too when it was the item's last job, and every job it left with no blocker gets a
    /// new `open_since`. The attempt is logged with `outcome` and `usage`. Returns the
    /// successors' ids, in order, in [`Completed::successors`].
    ///
    /// The successors are written before the job is deleted, so a job they block, such as a work
    /// item's `release`, is never left with no blocker in between.
    ///
    /// The question sets and permission requests that the job itself asked and that are still
    /// open end as withdrawn, whether the job is deleted or re-opened, and so do the interactions
    /// that block a job it deletes, as [`JobQueue::delete`] says for a deletion inside a run. The
    /// job's open assumptions stay. A job that is itself an interaction with a record is refused,
    /// with nothing written: this call does not say how it ends.
    ///
    /// **`continue_for`.** With `None`, nothing more happens and [`Completed::continued`] is
    /// empty. With a [`ContinueFor`], a fenced job whose lease holder is not
    /// [`Holder::Session`] of its session is [`Fenced::Stale`], before anything is written.
    /// Otherwise, in the same transaction, after the successors are written and the job ended,
    /// the session is granted a lease of `lease` on each candidate that qualifies. The candidates
    /// are the successors and the jobs that the deletion of the completed job and of the
    /// interactions it withdrew left; a re-opened job leaves none. A candidate qualifies when it:
    ///
    /// - belongs to the completed job's work item and is a runner job, stored with the runner
    ///   executor;
    /// - has no blocker at all;
    /// - is accepted by the offer rule with the home check
    ///   ([`crate::job::offer::offered_unless_homed`]) under `retries.for_kind(job.kind)`:
    ///   ready, with no probe and no harness other than Claude Code, and not bound to an active
    ///   run whose home runner stands;
    /// - is fitted by no runner of the project live within `liveness`, as the assigner pass's
    ///   [`crate::job::assignment::fits`] judges over the runners read in the transaction.
    ///
    /// The qualifying jobs are taken as [`JobQueue::take_offered`] takes: the project's
    /// `phase2_ready_at` stamps, the claim order, the charge of an admitted phase-2 entry to its
    /// level in the stride schedule, and the grant. They are returned in
    /// [`Completed::continued`]. Every other candidate is left to the assigner pass. With no
    /// qualifying job, nothing is stamped or charged.
    fn complete(
        &self,
        fence: Fence,
        outcome: LoggedOutcome,
        usage: Value,
        successors: Successors,
        continue_for: Option<ContinueFor>,
    ) -> impl Future<Output = Result<Fenced<Completed>, Self::Error>> + Send;

    /// Fails the fenced attempt under [`Job::fail_after`] with `retries` and the failure, and
    /// logs it with the failure's outcome and `usage` in the same transaction. A bare
    /// [`AttemptOutcomeKind`] is a retryable failure with no host wait. A [`RetryClass::Never`]
    /// failure gives [`RetryDecision::Refuse`] and stores the job's `refused_at`, whatever
    /// `retries` gives.
    fn fail(
        &self,
        fence: Fence,
        outcome: impl Into<AttemptFailure> + Send,
        usage: Value,
        retries: Retries,
    ) -> impl Future<Output = Result<Fenced<RetryDecision>, Self::Error>> + Send;

    /// Suspends the fenced attempt in one transaction: its lease is released, the job is `open`
    /// with a new `open_since`, and the attempt is logged as `suspended` with `usage`. The job
    /// keeps its attempts, last executor, assigned runner, payload and `rerun`. With a
    /// `checkpoint`, the job's checkpoint becomes that one, of this attempt; without, an earlier
    /// attempt's stays, since it may be the only saved copy of the work in progress.
    ///
    /// It plans no interaction and writes no edge. Whoever opens the interaction that the job
    /// waits for writes its [`BlockReason::Interaction`] edge, before the suspension or in the same
    /// transaction. A job that nothing blocks is ready at once: a person answered before the
    /// attempt suspended, its runner drained, or the edge was forgotten.
    fn suspend(
        &self,
        fence: Fence,
        usage: Value,
        checkpoint: Option<CheckpointRef>,
    ) -> impl Future<Output = Result<Fenced<SuspendedJob>, Self::Error>> + Send;

    /// Ends `interaction` as a person's `answer`, with its outcome as `answered`, in the one
    /// transaction that deletes its job. The first answer wins.
    /// [`answerable`](mintswarm_domain::interaction::answerable) decides: an interaction that is
    /// unknown, has ended, is held or is still blocked by a job gives [`Answered::Refused`], and
    /// nothing changes. An id that is not a UUID is unknown.
    ///
    /// Every job left with no blocker gets a new `open_since`, so the job that a question set or a
    /// permission request suspended is ready. Nothing else is re-opened. The work behind an
    /// escalation, whose job has spent its attempts, or behind a `cancelled` interaction stays
    /// stopped: the caller re-opens the job, or resumes or drops the item, in the same transaction
    /// as the answer, which takes the store's own form of this call.
    fn answer(
        &self,
        interaction: InteractionId,
        answer: Answer,
    ) -> impl Future<Output = Result<Answered<EndedInteraction>, Self::Error>> + Send;

    /// Renews the leases `fences` name until now plus `lease`, without the lock, and returns the
    /// fences that are revoked.
    fn renew(
        &self,
        fences: Vec<Fence>,
        lease: Duration,
    ) -> impl Future<Output = Result<Vec<Fence>, Self::Error>> + Send;

    /// A console session's take of the offered runner job `job` for `holder`, under the lock
    /// rule, with a lease of `lease`. It checks, in this order:
    ///
    /// 1. a job that is absent, cancelled, not a runner job or without a work item is
    ///    [`OfferRefusal::NotFound`];
    /// 2. a job another holder leases is [`OfferRefusal::Taken`], and one `holder` leases
    ///    already is [`OfferTake::Held`], with nothing changed;
    /// 3. a job in backoff, of a paused work item, or exhausted or refused under
    ///    `retries.for_kind(job.kind)` is [`OfferRefusal::NotReady`];
    /// 4. a job the offer rule with the home check
    ///    ([`crate::job::offer::offered_unless_homed`]) does not accept, a job bound to an
    ///    active run whose home runner stands among them, is [`OfferRefusal::NotFound`].
    ///
    /// An offered job then has its `capacity` job deleted with its edge, and is taken as a
    /// runner's take takes in the job's project: the project's `phase2_ready_at` stamps, the
    /// claim order over every ready runner job of the project, the charge of an admitted phase-2
    /// entry to its level in the stride schedule, and the grant, all in one transaction. A
    /// refusal changes nothing.
    fn take_offered(
        &self,
        job: JobId,
        holder: Holder,
        lease: Duration,
        retries: RetrySettings,
    ) -> impl Future<Output = Result<OfferTake, Self::Error>> + Send;

    /// Renews, until now plus `lease`, the unexpired leases among `fences` that `holder` holds
    /// under the fence's job, attempt and epoch, and reads `holder`'s unexpired leases, in one
    /// statement without the lock, as [`JobQueue::renew`] is. Every other fence, a lease of
    /// another holder included, is answered revoked.
    fn renew_held(
        &self,
        holder: Holder,
        fences: Vec<JobFence>,
        lease: Duration,
    ) -> impl Future<Output = Result<HeldRenewal, Self::Error>> + Send;

    /// Takes back every expired lease under [`Job::expire`] with
    /// `retries.for_kind(job.kind)`, logs each lost attempt, and returns the jobs re-opened, each
    /// with whether the lost attempt exhausted it, so the caller raises the escalation of every
    /// [`Expiry::Exhausted`] one.
    fn expire(
        &self,
        retries: RetrySettings,
    ) -> impl Future<Output = Result<Vec<Expired>, Self::Error>> + Send;

    /// Deletes `jobs` and the interactions that block them, with their edges, and every work item
    /// left with no job. A job left with no blocker gets a new `open_since`.
    ///
    /// The interactions that block a deleted job go with it, and so do those that block these.
    /// With [`Extent::Run`], an `escalation` and a `cancelled` interaction stay, also when `jobs`
    /// names them; with [`Extent::Item`] they go too.
    ///
    /// Each deleted interaction with a record ends in the same transaction. One that `jobs` names
    /// gets the ending of `rule`, also when it blocks another of them. One that only goes along is
    /// withdrawn, whatever `rule` says, so a caller that ends a human call as `deadline` names
    /// that call alone. Both get the rule's reason. Refuses an empty reason, before anything is
    /// written. Returns the interactions it ended, in ascending order of job; a `capacity` job has
    /// no record and is not among them.
    ///
    /// [`Extent::Run`]: mintswarm_domain::interaction::Extent::Run
    /// [`Extent::Item`]: mintswarm_domain::interaction::Extent::Item
    fn delete(
        &self,
        jobs: Vec<JobId>,
        rule: EndingRule,
    ) -> impl Future<Output = Result<Vec<EndedInteraction>, Self::Error>> + Send;

    /// Appends `record` to the attempt log, for the outcomes no other operation logs, such as
    /// `dropped` and `rejected`.
    fn log_attempt(
        &self,
        record: AttemptRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// The assigner pass, under the lock rule: reads the ready runner jobs that are unassigned,
    /// blocked only by their own `capacity` job, or whose assignment may move, with the live
    /// runners' presence, decides with [`crate::job::assignment::decide`], and writes the result in
    /// one transaction. A job gets the best-scoring fitting runner; an assignment moves, logged
    /// as `reassigned`, when its runner is not live, no longer fits, or has left it unclaimed past
    /// `settings.assignment_timeout`, and another runner fits. A job no runner fits gets exactly
    /// one `capacity` job, keyed `capacity:<job>`, which the first pass that finds a fitting
    /// runner deletes. A pass that decides nothing writes nothing.
    fn assign(
        &self,
        settings: AssignSettings,
    ) -> impl Future<Output = Result<Assigned, Self::Error>> + Send;
}
