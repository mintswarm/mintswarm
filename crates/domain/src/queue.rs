//! The job queue's model: a queued job, the pure rules that decide its readiness, leases, fences
//! and retries, and the [`JobQueue`] contract every store of the queue implements.
//!
//! The queue is a live-only DAG of jobs. A job is one unit of the pipeline model; a blocking edge
//! says that one job waits on another, for a [`BlockReason`]. A finished job is deleted with its
//! edges, so an absent job blocks nothing; a failed or cancelled job stays and blocks.
//!
//! Every rule here is a pure function of the job and plain inputs, with `now` passed in, so a
//! store can mirror it in its own query language and keep its own clock. The vocabulary (job
//! kinds, interaction kinds, executors, statuses and edge reasons) is in [`crate::job`].
//! `docs/architecture/job-queue.md` describes the model as a whole.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::ids::{AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId, WorkItemId};
use crate::job::{
    ATTEMPT_CAP, AttemptOutcome, BlockReason, Executor, InteractionKind, JobKind, JobStatus,
    WorkItemKind,
};
use crate::plane::Fence;

/// A job's kind as its one stored `kind` column holds it: a [`JobKind`] or, for an interaction
/// job, an [`InteractionKind`]. The two name sets are disjoint, so the name alone says which.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A job the plane, a runner or an observed fact carries out.
    Job(JobKind),
    /// A job that waits for a person.
    Interaction(InteractionKind),
}

impl Kind {
    /// The kind's stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Job(kind) => kind.as_str(),
            Self::Interaction(kind) => kind.as_str(),
        }
    }

    /// Whether a job of this kind may have no work item: true for the service jobs only, the
    /// `evaluate`, `sweep`, `sweep_commit`, `reconcile` and `replan` jobs, whose [`JobScope`] is
    /// a [`ServiceScope`] instead, and the plane-wide ones ([`Kind::plane_wide`]), whose scope is
    /// [`JobScope::Plane`].
    pub const fn may_lack_work_item(self) -> bool {
        matches!(
            self,
            Self::Job(
                JobKind::Evaluate
                    | JobKind::Sweep
                    | JobKind::SweepCommit
                    | JobKind::Reconcile
                    | JobKind::Replan
                    | JobKind::PruneAttempts
                    | JobKind::GithubStatusPoll
                    | JobKind::PruneJobLog
                    | JobKind::PruneRunners
            )
        )
    }

    /// Whether a job of this kind is a plane-wide service job, with neither a work item nor a
    /// project: true for `prune_attempts`, `github_status_poll`, `prune_job_log` and
    /// `prune_runners` alone. Its scope is always [`JobScope::Plane`].
    pub const fn plane_wide(self) -> bool {
        matches!(
            self,
            Self::Job(
                JobKind::PruneAttempts
                    | JobKind::GithubStatusPoll
                    | JobKind::PruneJobLog
                    | JobKind::PruneRunners
            )
        )
    }

    /// The kind named `name`, or `None` when no job or interaction kind has that name.
    pub fn from_name(name: &str) -> Option<Self> {
        JobKind::ALL
            .iter()
            .find(|kind| kind.as_str() == name)
            .map(|kind| Self::Job(*kind))
            .or_else(|| {
                InteractionKind::ALL
                    .iter()
                    .find(|kind| kind.as_str() == name)
                    .map(|kind| Self::Interaction(*kind))
            })
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who holds a job's lease, or last held it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    /// A plane instance, by its per-process instance id.
    Plane(String),
    /// A runner.
    Runner(RunnerId),
}

impl fmt::Display for Holder {
    /// `plane:<instance>` for a plane instance, the runner id for a runner.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plane(instance) => write!(f, "plane:{instance}"),
            Self::Runner(runner) => f.write_str(&runner.0),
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
    /// An `evaluate`, `sweep`, `sweep_commit`, `reconcile` or `replan` service job's project and
    /// number ([`Kind::may_lack_work_item`]).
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

/// The `backoff_seconds` of [`Retries::default`], the backoff `pipeline.retries` falls back to.
pub const DEFAULT_BACKOFF_SECONDS: u64 = 30;

/// The resolved retry settings of one job kind: the `pipeline.retries` pair, after the per-stage
/// override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retries {
    /// The counted failures after which the job escalates instead of running again.
    pub max_attempts: u32,
    /// The backoff after the first failure; it doubles with each further one.
    pub backoff_seconds: u64,
}

impl Default for Retries {
    /// The pair `pipeline.retries` falls back to: [`ATTEMPT_CAP`] attempts and a backoff of
    /// [`DEFAULT_BACKOFF_SECONDS`].
    fn default() -> Self {
        Self {
            max_attempts: ATTEMPT_CAP,
            backoff_seconds: DEFAULT_BACKOFF_SECONDS,
        }
    }
}

impl Retries {
    /// Whether a job with `attempts` counted failures has run out of retries.
    pub const fn exhausted(self, attempts: u32) -> bool {
        attempts >= self.max_attempts
    }

    /// The retry rule: what follows the `attempts`-th counted failure. Exhausted, the job
    /// escalates; otherwise it waits `backoff_seconds * 2^(attempts - 1)`, saturating, with
    /// `attempts` 0 read as 1.
    pub fn decide(self, attempts: u32) -> RetryDecision {
        if self.exhausted(attempts) {
            return RetryDecision::Escalate;
        }
        let doublings = attempts.max(1) - 1;
        let factor = 2u64.checked_pow(doublings).unwrap_or(u64::MAX);
        RetryDecision::Retry {
            delay: Duration::from_secs(self.backoff_seconds.saturating_mul(factor)),
        }
    }

    /// [`Retries::decide`] with the host's wait: a retry waits the larger of the backoff and
    /// `retry_after`, and an exhausted job escalates as it does without one.
    pub fn decide_after(self, attempts: u32, retry_after: Option<Duration>) -> RetryDecision {
        match self.decide(attempts) {
            RetryDecision::Retry { delay } => RetryDecision::Retry {
                delay: retry_after.map_or(delay, |wait| delay.max(wait)),
            },
            RetryDecision::Escalate => RetryDecision::Escalate,
            RetryDecision::Refuse => RetryDecision::Refuse,
        }
    }

    /// What follows `failure` as the `attempts`-th counted failure: [`RetryDecision::Refuse`]
    /// for a [`RetryClass::Never`] failure, whatever the retries left, and otherwise
    /// [`Retries::decide_after`] with the failure's host wait.
    pub fn decide_failure(self, attempts: u32, failure: AttemptFailure) -> RetryDecision {
        match failure.class {
            RetryClass::Never => RetryDecision::Refuse,
            RetryClass::Retryable => self.decide_after(attempts, failure.retry_after),
        }
    }
}

/// Whether a failed attempt may be retried at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetryClass {
    /// The retry rule applies: the job runs again until its retries run out.
    #[default]
    Retryable,
    /// The job must never run again: the failure refuses it, whatever the retries left.
    Never,
}

/// How an attempt failed: its outcome, when the host asked for one, how long to wait before
/// the next attempt, such as a tracker's rate-limit wait, and whether the job may run again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptFailure {
    /// The outcome the attempt is logged with.
    pub outcome: AttemptOutcome,
    /// The host's wait; a retry waits at least this long.
    pub retry_after: Option<Duration>,
    /// Whether the job may be retried; [`RetryClass::Never`] refuses it.
    pub class: RetryClass,
}

impl AttemptFailure {
    /// A plain failure: [`AttemptOutcome::Failed`] with no host wait, retryable.
    pub const fn failed() -> Self {
        Self {
            outcome: AttemptOutcome::Failed,
            retry_after: None,
            class: RetryClass::Retryable,
        }
    }

    /// A never-retry failure logged with `outcome`: it refuses the job, whatever the retries
    /// left.
    pub const fn refused(outcome: AttemptOutcome) -> Self {
        Self {
            outcome,
            retry_after: None,
            class: RetryClass::Never,
        }
    }
}

impl From<AttemptOutcome> for AttemptFailure {
    /// `outcome` with no host wait, retryable.
    fn from(outcome: AttemptOutcome) -> Self {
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

/// What the retry rule decides after a counted failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDecision {
    /// Run again once `delay` has passed.
    Retry {
        /// The backoff.
        delay: Duration,
    },
    /// The retries ran out: a person must clear the job's escalation first.
    Escalate,
    /// The failure carried [`RetryClass::Never`]: the job is refused and never runs again,
    /// whatever the retries left.
    Refuse,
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
    /// counts against `attempts`, as [`AttemptOutcome::Lost`] does, so a job re-opened this way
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

    /// Records `failure` of the leased job and applies [`Retries::decide_failure`] under
    /// `retries`, waiting at least the failure's host `retry_after` before a retry.
    ///
    /// Every failure of a job counts as an attempt, [`AttemptOutcome::Throttled`] included, as
    /// design §5.4 sets ("tracker errors fail the attempt under `pipeline.retries`").
    /// [`AttemptOutcome::counts_as_attempt`] is the stage table's rule, not the queue's.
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
        let decision = retries.decide_failure(attempts, failure);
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
    /// An `evaluate`, `sweep`, `sweep_commit`, `reconcile` or `replan` service job's project and
    /// number ([`Kind::may_lack_work_item`]).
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
    /// The jobs to insert.
    pub jobs: Vec<NewJob>,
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

/// The result of a fenced write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fenced<T> {
    /// The fence matched and the write was made.
    Accepted(T),
    /// The fence is not the job's current one, or the job is gone; nothing changed.
    Stale,
}

/// How an attempt ended, as the attempt log records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoggedOutcome {
    /// One of the attempt outcomes.
    Attempt(AttemptOutcome),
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
    /// The outcome's stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attempt(outcome) => outcome.as_str(),
            Self::Suspended => "suspended",
            Self::Reassigned => "reassigned",
            Self::Dropped => "dropped",
            Self::Rejected => "rejected",
            Self::Unread => "unread",
        }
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

/// `queue.assignment_timeout` when absent: how long an assigned runner has to claim a job
/// before the assigner pass may move it to another runner.
pub const DEFAULT_ASSIGNMENT_TIMEOUT: Duration = Duration::from_secs(120);

/// What an assigner pass runs under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssignSettings {
    /// How long an assigned runner has to claim a job before it is stale
    /// ([`DEFAULT_ASSIGNMENT_TIMEOUT`] unless configured).
    pub assignment_timeout: Duration,
    /// The window a runner must have been seen within to be live: the lease's length.
    pub liveness: Duration,
    /// The retry settings, so the pass skips exhausted jobs as [`Job::ready`] does.
    pub retries: RetrySettings,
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
}

impl MoveReason {
    /// The reason's stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Unseen => "unseen",
            Self::Misfit => "misfit",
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
}

impl Assigned {
    /// Whether the pass changed nothing.
    pub fn is_empty(&self) -> bool {
        self.assigned.is_empty()
            && self.capacity_raised.is_empty()
            && self.capacity_deleted.is_empty()
    }
}

/// A store of the job queue: the storage primitives that both the plane's Postgres store and
/// the standalone runner's store implement.
///
/// **The lock rule.** Every primitive that inserts, updates or deletes work items, jobs or edges
/// runs in one transaction under the queue's one transaction-scoped lock, taken first. `renew` is
/// the one exception: it takes no lock, and a grant that raises the epoch under the lock makes a
/// racing renewal match nothing. No tracker, git or runner call runs under the lock: a
/// transaction reads, decides with this module's pure rules, and writes.
///
/// **The live-only rule.** The queue holds live work only. A finished job is deleted with its
/// edges, so an absent job blocks nothing; a failed or cancelled job stays and keeps blocking.
/// History goes to the attempt log, which is never read for readiness.
///
/// The behaviour operations are added by the work that needs them: `cancel`, `resume`, `drop`
/// and `restart` for the lifecycle, and `suspend` and `answer` for interaction jobs. `assign`,
/// the assigner pass, is the first of them.
pub trait JobQueue: Send + Sync {
    /// The store's error.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts `jobs` and `edges` in one transaction and returns the new jobs' ids, in order.
    /// An edge's [`EdgeEnd::New`] indexes `jobs`, and an edge with an [`EdgeEnd::Live`] end on
    /// a job that is absent is skipped. Refuses an edge that would close a cycle,
    /// a job with no work item whose kind is not [`Kind::may_lack_work_item`], and a job whose
    /// scope is [`NewJobScope::Plane`] exactly when its kind is not [`Kind::plane_wide`]. Each
    /// job's `not_before` is the store's clock plus its `delay`.
    fn insert(
        &self,
        jobs: Vec<NewJob>,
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
    fn coalesce(&self, job: NewJob) -> impl Future<Output = Result<Coalesced, Self::Error>> + Send;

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
    /// successors' ids, in order.
    ///
    /// The successors are written before the job is deleted, so a job they block, such as a work
    /// item's `release`, is never left with no blocker in between.
    fn complete(
        &self,
        fence: Fence,
        outcome: LoggedOutcome,
        usage: Value,
        successors: Successors,
    ) -> impl Future<Output = Result<Fenced<Vec<JobId>>, Self::Error>> + Send;

    /// Fails the fenced attempt under [`Job::fail_after`] with `retries` and the failure, and
    /// logs it with the failure's outcome and `usage` in the same transaction. A bare
    /// [`AttemptOutcome`] is a retryable failure with no host wait. A [`RetryClass::Never`]
    /// failure gives [`RetryDecision::Refuse`] and stores the job's `refused_at`, whatever
    /// `retries` gives.
    fn fail(
        &self,
        fence: Fence,
        outcome: impl Into<AttemptFailure> + Send,
        usage: Value,
        retries: Retries,
    ) -> impl Future<Output = Result<Fenced<RetryDecision>, Self::Error>> + Send;

    /// Renews the leases `fences` name until now plus `lease`, without the lock, and returns the
    /// fences that are revoked.
    fn renew(
        &self,
        fences: Vec<Fence>,
        lease: Duration,
    ) -> impl Future<Output = Result<Vec<Fence>, Self::Error>> + Send;

    /// Takes back every expired lease under [`Job::expire`] with
    /// `retries.for_kind(job.kind)`, logs each lost attempt, and returns the jobs re-opened, each
    /// with whether the lost attempt exhausted it, so the caller raises the escalation of every
    /// [`Expiry::Exhausted`] one.
    fn expire(
        &self,
        retries: RetrySettings,
    ) -> impl Future<Output = Result<Vec<Expired>, Self::Error>> + Send;

    /// Deletes `jobs` with their edges, and every work item left with no job. A job left with
    /// no blocker gets a new `open_since`.
    fn delete(&self, jobs: Vec<JobId>) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Appends `record` to the attempt log, for the outcomes no other primitive logs, such as
    /// `suspended`, `reassigned` and `dropped`.
    fn log_attempt(
        &self,
        record: AttemptRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// The assigner pass, under the lock rule: reads the ready runner jobs that are unassigned,
    /// blocked only by their own `capacity` job, or whose assignment may move, with the live
    /// runners' presence, decides with [`crate::assignment::decide`], and writes the result in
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Retries, RetryDecision};

    const RETRIES: Retries = Retries {
        max_attempts: 3,
        backoff_seconds: 30,
    };

    fn retry(seconds: u64) -> RetryDecision {
        RetryDecision::Retry {
            delay: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn decide_after_with_no_wait_is_decide() {
        assert_eq!(RETRIES.decide_after(1, None), retry(30));
        assert_eq!(RETRIES.decide_after(2, None), RETRIES.decide(2));
    }

    #[test]
    fn a_shorter_wait_keeps_the_backoff() {
        assert_eq!(
            RETRIES.decide_after(2, Some(Duration::from_secs(10))),
            retry(60)
        );
    }

    #[test]
    fn a_longer_wait_replaces_the_backoff() {
        assert_eq!(
            RETRIES.decide_after(1, Some(Duration::from_secs(3600))),
            retry(3600)
        );
    }

    #[test]
    fn an_exhausted_job_escalates_whatever_the_wait() {
        assert_eq!(
            RETRIES.decide_after(3, Some(Duration::from_secs(3600))),
            RetryDecision::Escalate
        );
    }
}
