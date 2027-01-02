//! [`PgJobQueue`], the [`JobQueue`] in Postgres. Its SQL texts are all in `sql.rs`.
//!
//! Every locking primitive runs in a [`LockedTx`] (`locked.rs`), which owns its pooled
//! connection and sends `BEGIN`, `COMMIT` and `ROLLBACK` itself. An error that leaves the
//! session healthy rolls back and returns the connection to the pool; a transport error, a
//! missing answer, a failed `ROLLBACK` or a future dropped while the transaction is open takes the
//! connection out of the pool and closes it, so the server rolls back and releases the lock.
//!
//! The [`JobReads`] calls run in one [`Snapshot`] each and take no lock. Each runs the project
//! query first, except the read of one job and the budget read, which are one statement each.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_config::PrioritySettings;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{
    AttemptId, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId, WorkItemId,
};
use mintswarm_domain::interaction::{EndingRule, Extent, InteractionEnding};
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::priority::ShareState;
use mintswarm_domain::queue::{Retries, RetryDecision};
use mintswarm_proto::job::assignment::{
    self, Candidate, HomeLoss, RunnerPresence, StatsTable, Swept, capacity_key,
};
use mintswarm_proto::job::claim_order::{
    self, ClaimCandidate, PHASE_TWO_KINDS, classify, level_of,
};
use mintswarm_proto::job::interaction::{Answer, Answered, EndedInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::offer::offered_unless_homed;
use mintswarm_proto::job::planner::job_executor;
use mintswarm_proto::job::queue::{
    AssignSettings, Assigned, AttemptFailure, AttemptRecord, CheckpointRef, Coalesced, Completed,
    ContinueFor, Edge, EdgeEnd, Expired, Expiry, Fenced, HeldRenewal, Holder, Job, JobFence,
    JobQueue, JobScope, LoggedOutcome, NewEdge, NewJob, NewJobScope, OfferRefusal, OfferTake,
    RetrySettings, Successors, SuspendedJob, TakeFilter, Taken,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{BlockReason, Executor, InteractionKind, JobKind, JobStatus};
use mintswarm_proto::otlp::Export;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::Value;
use tokio_postgres::error::SqlState;

use crate::facts::{FactsAppended, PgFacts, PgFactsError};
use crate::item_dag::PgItemDag;
use crate::runs::{PgRuns, RunId};

use super::interactions::{
    Deleted, Named, RecordWriter, check_record, check_records, delete_in, refresh_open_since_in,
};
use super::locked::{LockBounds, LockReport, LockedTx, Snapshot, TxError, TxFailure};
use super::rows::{self, from_bigint, get, job_id, job_key, json_text, to_bigint};
use super::{
    ActionKey, BudgetLimit, BudgetRow, DELAY_MAX, DirectiveQuery, DirectiveRow, InteractionRecord,
    JobReads, JobSelect, ListedBudget, ListedDirectives, ListedInteraction, ListedInteractions,
    ListedJobs, ListedRuns, OfferedTake, RunQuery, sql,
};
use crate::limited::{LimitedClient, LimitedTx, StatementError, Unanswered};

/// Why an operation in a caller's locked transaction refused a job or a fence that is in the
/// wrong state for it. Each is found before the operation's own first write.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JobRefusal {
    /// The fence is not its job's current one, or the lease's holder is not the session the
    /// continued grants go to.
    #[error("the fence is stale")]
    Stale,
    /// The job is not in the queue.
    #[error("job {} is gone", .0.0)]
    Gone(JobId),
    /// The job is leased, and the operation takes only a job without a lease.
    #[error("job {} is leased", .0.0)]
    Leased(JobId),
    /// The job is cancelled, which a person decides on.
    #[error("job {} is cancelled", .0.0)]
    Cancelled(JobId),
    /// An edge still blocks the job that is to end.
    #[error("job {} is still blocked", .0.0)]
    Blocked(JobId),
    /// The job to re-open failed with the never-retry class, so its `refused_at` is set.
    #[error("job {} is never retried", .0.0)]
    NeverRetry(JobId),
    /// The job is an interaction with a record, and the call would end it without saying how.
    #[error("interaction job {} would end without an ending", .0.0)]
    NoEnding(JobId),
    /// An ending that needs a reason, `deadline` or `withdrawn`, is given none.
    #[error("the ending has no reason")]
    NoReason,
    /// The job to end as an interaction has no record.
    #[error("job {} has no interaction record", .0.0)]
    NoRecord(JobId),
    /// An answer is given an ending other than `answered` or `observed`.
    #[error("an answer cannot end as {}", .0.as_str())]
    AnswerEnding(InteractionEnding),
}

/// Why a [`PgJobQueue`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgJobQueueError {
    /// No connection could be taken from the pool.
    #[error("no connection to the job queue's database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the job queue's database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The wait for the queue's lock, or for the job log's head row, ran out (SQLSTATE `55P03`);
    /// the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer in time; a commit, or a write outside a transaction, may have
    /// happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The edge would close a cycle; nothing changed.
    #[error("job {} blocked by job {} would close a cycle", blocked.0, blocker.0)]
    Cycle {
        /// The job that would wait.
        blocked: JobId,
        /// The job it would wait on.
        blocker: JobId,
    },
    /// The id names no job in the queue.
    #[error("no job {} in the queue", .0.0)]
    UnknownJob(JobId),
    /// An edge's new end indexes past the call's new jobs.
    #[error("an edge names new job {0}, past the call's new jobs")]
    EdgeIndex(usize),
    /// A job of this kind cannot have the scope it was given: only a service job may lack a
    /// work item, and a plane-wide job has neither a work item nor a project, as no other job
    /// does.
    #[error("a {0} job cannot have that scope")]
    KindScope(Kind),
    /// A job whose kind has an interaction record was given without one; nothing is written.
    #[error("a {0} job needs an interaction record")]
    MissingRecord(Kind),
    /// A job whose kind has no interaction record was given one; nothing is written.
    #[error("a {0} job takes no interaction record")]
    UnexpectedRecord(Kind),
    /// A coalesce was asked for a job with no coalesce key.
    #[error("a {0} job with no coalesce key cannot be coalesced")]
    NoCoalesceKey(Kind),
    /// The coalesce key is held by a job of another kind.
    #[error("the coalesce key {key:?} is held by a {held} job")]
    CoalesceKind {
        /// The key.
        key: String,
        /// The kind of the job that holds it.
        held: Kind,
    },
    /// The take filter names an executor that takes no lease, or a runner job with no runner.
    #[error("a take cannot select {0}")]
    Filter(String),
    /// Another job already holds the coalesce key.
    #[error("another job holds the coalesce key {0:?}")]
    DuplicateCoalesceKey(String),
    /// A runner id that would read back as a plane instance or a console session.
    #[error("the runner id {0:?} would read back as a plane instance or a console session")]
    Holder(mintswarm_domain::ids::RunnerId),
    /// The database does not hold the queue's schema yet: the leader has not migrated it.
    #[error("the job queue's schema is not migrated yet")]
    NotMigrated,
    /// The job or the fence is in the wrong state for the operation. The transaction has to be
    /// rolled back, as after every other error.
    #[error("the job queue refused the change")]
    Refused(#[source] JobRefusal),
    /// A value is out of the store's or the domain's range.
    #[error("a job queue value is out of range: {0}")]
    OutOfRange(String),
    /// A facts append in the locked transaction failed for a reason with no queue meaning: the
    /// transaction's isolation level, a `feed_id` past the last, or an unreadable stored row.
    #[error("the facts append failed")]
    Facts(#[source] PgFactsError),
}

impl PgJobQueueError {
    /// Whether the call may succeed when retried as it is: true for [`Self::Lock`] only.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Lock(_))
    }
}

impl From<TxError> for PgJobQueueError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
            TxError::Unanswered(error) => Self::Unanswered(error),
            error @ TxError::LogId(_) => Self::OutOfRange(error.to_string()),
        }
    }
}

/// A facts append's error as the queue's: a refused statement as the module's `pg` maps it, so a
/// lock wait that ran out is [`PgJobQueueError::Lock`], a missing answer and a pool error as the
/// queue's own, and every other as [`PgJobQueueError::Facts`].
impl From<PgFactsError> for PgJobQueueError {
    fn from(error: PgFactsError) -> Self {
        match error {
            PgFactsError::Query(error) => pg(error),
            PgFactsError::Unanswered(error) => Self::Unanswered(error),
            PgFactsError::Pool(error) => Self::Pool(error),
            error => Self::Facts(error),
        }
    }
}

impl TxFailure for PgJobQueueError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            _ => true,
        }
    }
}

/// A statement's error, or a Postgres error, as a [`PgJobQueueError`]: [`PgJobQueueError::Lock`]
/// for a lock wait that ran out.
pub(super) fn pg(error: impl Into<StatementError>) -> PgJobQueueError {
    TxError::from(error.into()).into()
}

/// `duration` in seconds for `make_interval`, at most [`DELAY_MAX`].
pub(super) fn seconds(duration: Duration) -> f64 {
    duration.min(DELAY_MAX).as_secs_f64()
}

/// The per-kind overrides of `retries` as the two arrays a statement unnests, and the default.
fn overrides(retries: &RetrySettings) -> Result<(Vec<String>, Vec<i64>, i64), PgJobQueueError> {
    let mut kinds = Vec::with_capacity(retries.by_kind.len());
    let mut maxima = Vec::with_capacity(retries.by_kind.len());
    for (kind, kind_retries) in &retries.by_kind {
        kinds.push(rows::kind_name(Kind::Job(*kind))?.to_owned());
        maxima.push(i64::from(kind_retries.max_attempts));
    }
    Ok((kinds, maxima, i64::from(retries.default.max_attempts)))
}

/// A [`JobQueue`] in Postgres, taking a connection from its pool for each call. Any number of
/// plane instances can share one queue: its writes are serialised by [`JOB_QUEUE_LOCK_KEY`].
///
/// Runner takes and assigner passes serve each project's jobs in the claim order
/// ([`claim_order`]) under the project's [`PrioritySettings`], the defaults for a project the
/// queue was not given; plane takes go by priority, then age in the open list.
#[derive(Clone)]
pub struct PgJobQueue {
    pool: Pool,
    bounds: LockBounds,
    priority: Arc<BTreeMap<ProjectId, PrioritySettings>>,
}

/// The stored names of the phase-2 kinds and of the implement kind, which the claim order's
/// statements bind.
fn claim_kinds() -> Result<(Vec<String>, String), PgJobQueueError> {
    let phase_two = PHASE_TWO_KINDS
        .iter()
        .map(|kind| rows::kind_name(Kind::Job(*kind)).map(str::to_owned))
        .collect::<Result<_, _>>()?;
    Ok((
        phase_two,
        rows::kind_name(Kind::Job(JobKind::Implement))?.to_owned(),
    ))
}

/// The kept clock of the locked transaction `tx`.
async fn kept_clock(tx: &LockedTx) -> Result<SystemTime, PgJobQueueError> {
    get(&tx.query_one(sql::KEPT_CLOCK, &[]).await?, 0)
}

/// The stride schedule of `project` as stored, over the base of `settings`, observed with the
/// phase-2 entries among `candidates`: read in the locked transaction `tx`.
async fn observed_share(
    tx: &LockedTx,
    project: &ProjectId,
    settings: &PrioritySettings,
    candidates: &[ClaimCandidate],
) -> Result<ShareState, PgJobQueueError> {
    let stored = tx.query(sql::LOAD_PRIORITY_SHARE, &[&project.0]).await?;
    let mut state = rows::share_over(&settings.share_state(), &stored)?;
    claim_order::observe_entries(&mut state, candidates);
    Ok(state)
}

impl std::fmt::Debug for PgJobQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgJobQueue")
            .field("pool", &self.pool.status())
            .field("lock_wait_ms", &self.bounds.lock_wait())
            .field("idle_ms", &self.bounds.idle())
            .field("lock_report", &self.bounds.report().is_some())
            .finish()
    }
}

/// The bound values of one take in a project's claim order: a runner's take, or a console
/// session's take of one offered job.
struct Claim<'a> {
    project: &'a ProjectId,
    default: i64,
    kinds: &'a Vec<String>,
    maxima: &'a Vec<i64>,
    selected: &'a Option<Vec<String>>,
    limit: u32,
    holder: &'a String,
    lease: f64,
    /// The taking runner, which becomes the home of each homeless active run whose bound job it
    /// is granted; `None` for a session's take, which sets no home.
    home: Option<&'a str>,
}

/// A leased job as a fenced primitive reads it.
pub(super) struct FencedJob {
    pub(super) key: i64,
    kind: Kind,
    item: Option<WorkItemId>,
    rerun: bool,
    attempts: u32,
    holder: Holder,
    started_at: SystemTime,
    project: Option<String>,
    issue: Option<i64>,
    /// The jobs of the question sets and permission requests it asked that are still open.
    asked: Vec<i64>,
}

/// Why a failed attempt's open assumptions are withdrawn.
const ATTEMPT_FAILED: &str = "the attempt failed";

/// Why the open assumptions of an attempt whose lease lapsed are withdrawn.
const LEASE_LAPSED: &str = "the attempt's lease lapsed";

/// How an ended job's interactions end: withdrawn, since it no longer waits for them.
pub(super) fn job_ended() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the job has ended".to_owned(),
        extent: Extent::Run,
    }
}

/// A job that [`PgJobQueue::end_leased_in`] ended, for [`PgJobQueue::continue_in`], which takes
/// it to make the continued grants. Its session was checked against the lease's holder.
#[must_use = "the continued grants are made by `continue_in`"]
#[derive(Debug)]
pub(crate) struct EndedJob {
    item: Option<WorkItemId>,
    successors: Vec<JobId>,
    /// The jobs its deletion and that of the interactions it withdrew left; none when it was
    /// re-opened.
    left: Vec<i64>,
    /// The interactions that went with it.
    withdrawn: Vec<EndedInteraction>,
    continue_for: Option<ContinueFor>,
}

impl EndedJob {
    /// The successors' ids, in order, for the writes the caller makes before the grants.
    pub(crate) fn successors(&self) -> &[JobId] {
        &self.successors
    }

    /// The interactions that ended as withdrawn with the job: its own open question sets and
    /// permission requests and, when it was deleted, those that blocked it.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(dead_code, reason = "only the tests read it until #1253 lands")
    )]
    pub(crate) fn withdrawn(&self) -> &[EndedInteraction] {
        &self.withdrawn
    }
}

impl PgJobQueue {
    /// A queue on `pool`, whose database holds the job queue's tables, with the default lock
    /// wait and idle limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::default(),
            priority: Arc::default(),
        }
    }

    /// The queue with each project's priority settings: the scores, knee and guard its runner
    /// takes and assigner passes order that project's jobs by. A project absent from `priority`
    /// takes [`PrioritySettings::default`].
    #[must_use]
    pub fn with_priority(self, priority: BTreeMap<ProjectId, PrioritySettings>) -> Self {
        Self {
            priority: Arc::new(priority),
            ..self
        }
    }

    /// The queue's pool, for the plane's other stores that share its database.
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// The queue's lock wait and answer limits, for the stores whose transactions on its
    /// database take the same ones.
    pub(crate) fn bounds(&self) -> &LockBounds {
        &self.bounds
    }

    /// The queue with a lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to
    /// whole milliseconds, at least 1 and at most `i32::MAX`, keeping any lock report. The answer
    /// limit is that lock wait and [`ANSWER_MARGIN`](super::ANSWER_MARGIN).
    #[must_use]
    pub fn with_lock_bounds(self, lock_wait: Duration, idle: Duration) -> Self {
        Self {
            bounds: self.bounds.with_limits(lock_wait, idle),
            ..self
        }
    }

    /// The queue reporting the lock wait of each of its locked transactions to `report`, which
    /// runs under the lock and must not block.
    #[must_use]
    pub fn with_lock_report(self, report: LockReport) -> Self {
        Self {
            bounds: self.bounds.with_report(report),
            ..self
        }
    }

    /// The queue, where `silence` also ends the waits in flight for an answer when it is given.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn with_silence(self, silence: Arc<tokio::sync::Notify>) -> Self {
        Self {
            bounds: self.bounds.with_silence(silence),
            ..self
        }
    }

    /// The queue with `margin` in place of [`ANSWER_MARGIN`](super::ANSWER_MARGIN), for every
    /// limit its calls take; applied before [`PgJobQueue::with_long_answer_limit`].
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn with_answer_margin(self, margin: Duration) -> Self {
        Self {
            bounds: self.bounds.with_answer_margin(margin),
            ..self
        }
    }

    /// The queue with a longer limit of `long`, or its statement limit when that is longer.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn with_long_answer_limit(self, long: Duration) -> Self {
        Self {
            bounds: self.bounds.with_long_answer_limit(long),
            ..self
        }
    }

    /// A pooled connection for a single statement, under the statement limit.
    pub(super) async fn single(&self) -> Result<LimitedClient, PgJobQueueError> {
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        Ok(LimitedClient::new(object, self.bounds.statement_limit()))
    }

    /// A pooled connection for a single statement whose work grows with the data, under the
    /// longer limit, [`LONG_ANSWER_LIMIT`](super::LONG_ANSWER_LIMIT).
    async fn single_long(&self) -> Result<LimitedClient, PgJobQueueError> {
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        Ok(LimitedClient::new(object, self.bounds.long_limit()))
    }

    /// The work-item DAG on the queue's pool, under the queue's lock wait, idle limit and lock
    /// report.
    #[must_use]
    pub fn item_dag(&self) -> PgItemDag {
        PgItemDag::with_bounds(self.pool.clone(), self.bounds.clone())
    }

    /// The open interaction jobs of `project`, of `kind` or of every kind, each with its record,
    /// read without the lock in one snapshot: every `interactive` job of the project that is not
    /// cancelled, so a held interaction is left out, blocked ones and `capacity` jobs included. A
    /// blocked one has a non-empty [`ListedJob::blocked_by`](super::ListedJob::blocked_by). With
    /// `login`, only those whose record assigns that tracker login, compared without case, and so
    /// never a `capacity` job, which has no record. An unknown project gives no rows and
    /// `known: false`; `INTERACTION_KIND_UNSPECIFIED` is out of range.
    pub async fn interaction_jobs(
        &self,
        project: &ProjectId,
        kind: Option<InteractionKind>,
        login: Option<&str>,
    ) -> Result<ListedInteractions, PgJobQueueError> {
        let kind = kind
            .map(|kind| rows::kind_name(Kind::Interaction(kind)))
            .transpose()?;
        let snapshot = self.begin_snapshot().await?;
        let result = read_interactions(snapshot.client(), project, kind, login).await;
        snapshot.end(result).await
    }

    /// The record of the interaction `id`, with its outcome once its job has gone, read without
    /// the lock in one statement; `None` when there is none, or `id` is not a UUID.
    pub async fn interaction(
        &self,
        id: &InteractionId,
    ) -> Result<Option<InteractionRecord>, PgJobQueueError> {
        let Ok(id) = uuid::Uuid::parse_str(&id.0) else {
            return Ok(None);
        };
        let client = self.single().await?;
        let statement = client
            .prepare_cached(sql::INTERACTION_ONE)
            .await
            .map_err(pg)?;
        let row = client.query_opt(&statement, &[&id]).await.map_err(pg)?;
        row.map_or(Ok(None), |row| rows::interaction(&row, 0))
    }

    /// [`PgJobQueue::interaction_jobs`] of every kind and login, on the caller's snapshot
    /// connection `client`, so the attention reads see the interactions in the same snapshot as
    /// their other reads.
    pub(crate) async fn interactions_in(
        client: &LimitedClient,
        project: &ProjectId,
    ) -> Result<ListedInteractions, PgJobQueueError> {
        read_interactions(client, project, None, None).await
    }

    /// [`PgJobQueue::interaction`] of the interaction `id`, on the caller's connection `client`.
    pub(crate) async fn interaction_in(
        client: &LimitedClient,
        id: uuid::Uuid,
    ) -> Result<Option<InteractionRecord>, PgJobQueueError> {
        let statement = client
            .prepare_cached(sql::INTERACTION_ONE)
            .await
            .map_err(pg)?;
        let row = client.query_opt(&statement, &[&id]).await.map_err(pg)?;
        row.map_or(Ok(None), |row| rows::interaction(&row, 0))
    }

    /// The plane's clock, Postgres `now()`: the time `HeartbeatAck.plane_time` reports.
    pub async fn plane_time(&self) -> Result<SystemTime, PgJobQueueError> {
        let client = self.single().await?;
        let row = client.query_one(sql::PLANE_TIME, &[]).await.map_err(pg)?;
        get(&row, 0)
    }

    /// Whether the database answers on the queue's pool: one lock-free `SELECT 1`, under the
    /// statement limit. The text is sent with every call, never prepared once and kept, so each
    /// probe is a round trip of its own.
    pub async fn probe(&self) -> Result<(), PgJobQueueError> {
        let client = self.single().await?;
        client.query_one(sql::PROBE, &[]).await.map_err(pg)?;
        Ok(())
    }

    /// The lease grace: sets every leased job's expiry to `grace` past the plane's clock unless it
    /// expires later already, in one lock-free statement under the statement limit, and gives the
    /// count of the leases it moved. Holder, attempt and epoch stay, so every fence still
    /// matches. It commits on its own, so one whose answer was lost is [`Unanswered::Commit`];
    /// it only moves expiries later, so running it again is safe.
    pub async fn lease_grace(&self, grace: Duration) -> Result<u64, PgJobQueueError> {
        let client = self.single().await?;
        let statement = client.prepare_cached(sql::LEASE_GRACE).await.map_err(pg)?;
        client
            .autocommit(client.execute(&statement, &[&seconds(grace)]))
            .await
            .map_err(pg)
    }

    /// Succeeds once the database holds the queue's schema as the `20261203193607_plane`,
    /// `20261203193837_refused_jobs`, `20261203221632_runner_registry`, `20261203231555_pins`,
    /// `20261204014144_runner_service`, `20261204153634_field_maps`, `20261205014607_job_v1_names`,
    /// `20261205103737_attempt_outcome_names`, `20261205104047_job_kind_names` and
    /// `20261205134030_assign_reason_names` migrations create it: the plane-wide jobs' `jobs_scope`
    /// constraint, the GitHub status and job log tables, the `evaluate` and `sweep_commit` service
    /// kinds, stored by their generated `job/v1` names (`JOB_KIND_EVALUATE` and
    /// `JOB_KIND_SWEEP_COMMIT`), the `effect` service kind of
    /// `20261220143505_effect_service_kind`, the review request kind of
    /// `20261224211437_review_request_service_kind`, the notice kind and the `interactions.notice_key`
    /// column of `20261226153037_notice_kind`, the runners' `mode` column, `jobs.refused_at`, the registration
    /// tokens table, the pins' `job_config` table, `runners.revoked_at`, the records table, the
    /// `field_maps` table, the `actions` table of `20261214195034_actions`, the
    /// `job_log_follower` table of `20261216104722_job_log_follower`, the
    /// `runners.account_nickname` column of `20261216115108_runner_account_nickname`, the
    /// `ticket_drafts` table of `20261216201304_ticket_drafts`, the `run_revisions.revision_id`
    /// column of `20261216152253_run_revision_facts`, which the review log reads, the `asks`,
    /// `interactions` and `interaction_outcomes` tables of `20261219165617_interaction_records`,
    /// the `work_item_pins.policy_sha256` column of `20261220101921_pin_policy`, the
    /// `jobs.bound_run` column of `20261223122944_job_bound_run`, which the assigner, the claim
    /// and the offer rule read, the `item_permission_rules` table of
    /// `20261226113634_item_permission_rules`, the `directives` table of
    /// `20261227152515_runner_directives`, the `app_grants` and `app_grant_epoch` tables of
    /// `20261228000051_app_grants`, the `item_drafts` and `steer_messages` tables of
    /// `20261228033110_item_drafts_and_steer_messages`, the `trust_permissions` table of
    /// `20261228213343_trust_permissions`, the `item_sources` table of
    /// `20261228235511_item_sources`, the escalation on a pull request that
    /// `20261229010411_pull_escalations` admits without a work item, the `field_ids` table of
    /// `20261229022816_field_ids`, the `item_drafts.revision` column and the
    /// `item_draft_revision` table of `20261229063854_item_draft_revision`, the `facts` and
    /// `facts_head` tables of `20261229080711_facts`, the `user_actions.project`, `value` and
    /// `echo_object_id` columns of `20261229195848_user_action_echoes`, which the write path and
    /// the echo linker read, the `pre_sessions.redirect_uri` column of
    /// `20261229210114_oidc_login`, which the oidc login provider's loopback redirect reads,
    /// the `sessions.admin_window_opener` column of `20261230041118_admin_window_opener`, which
    /// the admin window reads, the `runner_telemetry` table of `20261230174646_runner_telemetry`,
    /// which the telemetry sink writes and reads, the `totals` table of `20261230183125_totals`,
    /// which the totals flush writes and reads, the `JOB_KIND_INTERACTION_DEADLINE` kind that
    /// `20270102142449_interaction_deadline_kind` admits without a work item,
    /// the jobs' statuses stored by their
    /// generated `job/v1` names, and the
    /// migrations ledger's rows of `20261205103737_attempt_outcome_names` and
    /// `20261205134030_assign_reason_names`, which change data only. Fails with
    /// [`PgJobQueueError::NotMigrated`] before that, a missing ledger included.
    pub async fn schema_ready(&self) -> Result<(), PgJobQueueError> {
        let client = self.single().await?;
        let row = client.query_one(sql::SCHEMA_READY, &[]).await.map_err(pg)?;
        if get::<bool>(&row, 0)? {
            Ok(())
        } else {
            Err(PgJobQueueError::NotMigrated)
        }
    }

    /// Deletes the attempt log's rows that ended more than `retention`, in whole seconds, before
    /// the plane's clock, and returns how many it deleted. It takes no lock: the attempt log is
    /// append-only and never read for readiness.
    pub async fn prune_attempts(&self, retention: Duration) -> Result<u64, PgJobQueueError> {
        let whole_seconds = i64::try_from(retention.min(DELAY_MAX).as_secs())
            .map_err(|_| PgJobQueueError::OutOfRange(format!("retention {retention:?}")))?;
        let client = self.single_long().await?;
        let statement = client
            .prepare_cached(sql::PRUNE_ATTEMPTS)
            .await
            .map_err(pg)?;
        let row = client
            .autocommit(client.query_one(&statement, &[&whole_seconds]))
            .await
            .map_err(pg)?;
        from_bigint(get(&row, 0)?, "pruned rows")
    }

    /// Re-opens the job holding coalesce key `key` when `retries` reads it as exhausted, whether
    /// it is `failed` by its last attempt or `open` after an expiry exhausted it: `attempts`
    /// goes back to 0 and it is not ready until `after` past the plane's clock, as a completion
    /// with `repeat_after` re-opens it. Returns its id, or `None` when no job holds the key or
    /// the holder is not exhausted, or is leased, cancelled or refused. This keeps a plane-wide
    /// service job, which no escalation can be raised for, running.
    pub async fn repeat_exhausted(
        &self,
        key: &str,
        retries: Retries,
        after: Duration,
    ) -> Result<Option<JobId>, PgJobQueueError> {
        let max_attempts = i64::from(retries.max_attempts);
        self.locked(async |tx| {
            let row = tx
                .query_opt(
                    sql::REPEAT_EXHAUSTED,
                    &[&key, &max_attempts, &seconds(after)],
                )
                .await?;
            row.map(|row| get::<i64>(&row, 0).map(job_id)).transpose()
        })
        .await
    }

    /// Re-opens every job of `kind` that `retries` reads as exhausted, as
    /// [`PgJobQueue::repeat_exhausted`] does for one key, and returns their ids. Leased,
    /// cancelled and refused jobs are left alone. This keeps a project's service jobs, which no
    /// escalation can be raised for, running.
    pub async fn repeat_exhausted_kind(
        &self,
        kind: Kind,
        retries: Retries,
        after: Duration,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        let max_attempts = i64::from(retries.max_attempts);
        self.locked(async |tx| {
            tx.query(
                sql::REPEAT_EXHAUSTED_KIND,
                &[&rows::kind_name(kind)?, &max_attempts, &seconds(after)],
            )
            .await?
            .iter()
            .map(|row| get::<i64>(row, 0).map(job_id))
            .collect()
        })
        .await
    }

    /// Begins a [`LockedTx`] with the queue's lock wait and idle limit, for a caller that writes
    /// the queue and another store under the lock in one transaction and ends it with
    /// [`LockedTx::finish`].
    pub(crate) async fn begin_locked(&self) -> Result<LockedTx, PgJobQueueError> {
        Ok(LockedTx::begin(&self.pool, &self.bounds).await?)
    }

    /// Begins a [`Snapshot`] on the queue's pool under its answer limit, for a lock-free read the
    /// caller ends with [`Snapshot::end`].
    pub(crate) async fn begin_snapshot(&self) -> Result<Snapshot, TxError> {
        Snapshot::begin(&self.pool, &self.bounds).await
    }

    /// The kept clock of the caller's locked transaction `tx`.
    pub(crate) async fn clock_in(tx: &LockedTx) -> Result<SystemTime, PgJobQueueError> {
        kept_clock(tx).await
    }

    /// The job of `key`, whatever its status, executor, holder or scope, as a directive row,
    /// read in the caller's locked transaction `tx`; `None` when there is no such job.
    pub(crate) async fn directive_in(
        tx: &LockedTx,
        key: i64,
    ) -> Result<Option<DirectiveRow>, PgJobQueueError> {
        let (phase_two, implement) = claim_kinds()?;
        let Some(row) = tx
            .query_opt(sql::DIRECTIVE_ONE, &[&key, &phase_two, &implement])
            .await?
        else {
            return Ok(None);
        };
        let tracker_repository: String = get(&row, rows::LISTED_JOB_COLUMNS + 5)?;
        rows::directive_row(&row, tracker_repository).map(Some)
    }

    /// Whether the job of `key` is in the queue, read in the caller's locked transaction `tx`.
    pub(crate) async fn job_exists_in(tx: &LockedTx, key: i64) -> Result<bool, PgJobQueueError> {
        get(&tx.query_one(sql::JOB_EXISTS, &[&key]).await?, 0)
    }

    /// The stored answer of the newest action record of `key` recorded within 24 hours of the
    /// kept clock, read in the caller's locked transaction `tx`; `None` when there is none.
    pub(crate) async fn replay_in(
        tx: &LockedTx,
        key: &ActionKey<'_>,
    ) -> Result<Option<Vec<u8>>, PgJobQueueError> {
        tx.query_opt(
            sql::ACTION_REPLAY,
            &[&key.identity, &key.rpc, &key.target, &key.request_id],
        )
        .await?
        .map(|row| get(&row, 0))
        .transpose()
    }

    /// Records the action record of `key`, with `client` and the encoded `answer`, at the kept
    /// clock, in the caller's locked transaction `tx`, whose commit writes it with the effect.
    pub(crate) async fn record_action_in(
        tx: &LockedTx,
        key: &ActionKey<'_>,
        client: Option<&str>,
        answer: &[u8],
    ) -> Result<(), PgJobQueueError> {
        tx.execute(
            sql::ACTION_INSERT,
            &[
                &key.identity,
                &client,
                &key.request_id,
                &key.rpc,
                &key.target,
                &answer,
            ],
        )
        .await?;
        Ok(())
    }

    /// [`JobQueue::take_offered`] in the caller's locked transaction `tx`, which the caller
    /// commits only on [`OfferTake::Granted`] and rolls back otherwise: a refusal after the
    /// `capacity` job's deletion leaves that deletion to the rollback. A grant and a held lease
    /// come with the job's directive row as it stands after the call, and every answer with the
    /// kept clock.
    pub(crate) async fn take_offered_in(
        &self,
        tx: &LockedTx,
        job: &JobId,
        holder: &Holder,
        lease: Duration,
        retries: &RetrySettings,
    ) -> Result<OfferedTake, PgJobQueueError> {
        let holder_text = rows::holder_text(holder)?;
        let now = kept_clock(tx).await?;
        let refused = |refusal| OfferedTake {
            take: OfferTake::Refused(refusal),
            row: None,
            now,
        };
        let Ok(key) = job_key(job) else {
            return Ok(refused(OfferRefusal::NotFound));
        };
        let Some(row) = Self::directive_in(tx, key).await? else {
            return Ok(refused(OfferRefusal::NotFound));
        };
        let listed = &row.listed;
        let found = listed.job.executor == Executor::Runner
            && job_executor(&listed.job) == Executor::Runner
            && matches!(listed.job.scope, JobScope::Item(_))
            && listed.job.status != JobStatus::Cancelled;
        if !found {
            return Ok(refused(OfferRefusal::NotFound));
        }
        if listed.job.status == JobStatus::Leased {
            let mine = listed
                .job
                .lease
                .as_ref()
                .is_some_and(|lease| lease.holder == *holder);
            if !mine {
                return Ok(refused(OfferRefusal::Taken));
            }
            return Ok(OfferedTake {
                take: OfferTake::Held(taken(listed.job.clone())?),
                row: Some(row),
                now,
            });
        }
        let kind_retries = retries.for_kind(listed.job.kind);
        if !listed.job.ready(false, listed.paused, kind_retries, now) {
            return Ok(refused(OfferRefusal::NotReady));
        }
        let capacity_only = row.capacity.is_some() && row.other_edges == 0;
        let (Some(capacity), Some(project)) = (&row.capacity, &listed.project) else {
            return Ok(refused(OfferRefusal::NotFound));
        };
        let homed = row.home_runner.is_some();
        if offered_unless_homed(
            &listed.job,
            listed.paused,
            capacity_only,
            homed,
            kind_retries,
            now,
        )
        .is_none()
        {
            return Ok(refused(OfferRefusal::NotFound));
        }
        delete_in(tx, &[job_key(capacity)?], &[], Named::ByExtent, None).await?;
        let (kinds, maxima, default) = overrides(retries)?;
        let claim = Claim {
            project,
            default,
            kinds: &kinds,
            maxima: &maxima,
            selected: &None,
            limit: 1,
            holder: &holder_text,
            lease: seconds(lease),
            home: None,
        };
        let granted = self
            .claim_in(tx, &claim, |candidate, _, _| candidate.job == *job)
            .await?;
        // The offer rule and the take's SQL readiness read the same job on the same clock.
        debug_assert!(
            !granted.is_empty(),
            "the take admitted no offered job {}",
            job.0
        );
        if granted.is_empty() {
            return Ok(refused(OfferRefusal::NotFound));
        }
        let row = Self::directive_in(tx, key)
            .await?
            .ok_or_else(|| PgJobQueueError::OutOfRange("a granted job is gone".to_owned()))?;
        Ok(OfferedTake {
            take: OfferTake::Granted(taken(row.listed.job.clone())?),
            row: Some(row),
            now,
        })
    }

    /// Ends the leased job of `fence` with `successors` in the caller's locked transaction `tx`,
    /// as [`JobQueue::complete`] does but for the continued grants, which
    /// [`PgJobQueue::continue_in`] makes from the answer once the caller has written the rest of
    /// its change. A fence that is not the job's current one, or a lease whose holder is not the
    /// session of `continue_for`, is [`JobRefusal::Stale`], before anything is written. The
    /// successors are written before the job goes, so a job that both block, such as `release`,
    /// is never left with no blocker. A job of the same work item that is not a successor is
    /// inserted before this call when the item has no other job left: the item otherwise goes
    /// with its pins and pause flag. The caller rolls back on every error.
    ///
    /// The question sets and permission requests that the job itself asked and that are still
    /// open when the call starts are withdrawn, also when the job is re-opened, and with a job it
    /// deletes the interactions that block it, as a deletion inside a run; [`EndedJob::withdrawn`]
    /// lists them. A leased job that is itself an interaction with a record is
    /// [`JobRefusal::NoEnding`], before anything is written: [`PgJobQueue::end_interaction_in`]
    /// ends it.
    pub(crate) async fn end_leased_in(
        tx: &LockedTx,
        fence: &Fence,
        outcome: LoggedOutcome,
        usage: &Value,
        successors: Successors,
        continue_for: Option<ContinueFor>,
    ) -> Result<EndedJob, PgJobQueueError> {
        let Some(job) = fenced_in(tx, fence).await? else {
            return Err(PgJobQueueError::Refused(JobRefusal::Stale));
        };
        if let Some(continue_for) = &continue_for
            && job.holder != Holder::Session(continue_for.session.clone())
        {
            return Err(PgJobQueueError::Refused(JobRefusal::Stale));
        }
        if job.kind.has_record() {
            return Err(PgJobQueueError::Refused(JobRefusal::NoEnding(job_id(
                job.key,
            ))));
        }
        let ids = insert_in(tx, uncharged(successors.jobs), successors.edges).await?;
        let reopened = match successors.repeat_after {
            _ if job.rerun => {
                tx.execute(sql::RERUN, &[&job.key]).await?;
                true
            }
            Some(delay) => {
                tx.execute(sql::REPEAT, &[&job.key, &seconds(delay)])
                    .await?;
                true
            }
            None => false,
        };
        let mut going = job.asked.clone();
        if !reopened {
            if job.kind == Kind::Job(JobKind::Release)
                && let (Some(project), Some(issue)) = (&job.project, job.issue)
            {
                let issue = u64::try_from(issue)
                    .map_err(|_| PgJobQueueError::OutOfRange(format!("issue {issue}")))?;
                Self::close_assumptions_in(tx, &ProjectId(project.clone()), &IssueNumber(issue))
                    .await?;
            }
            going.push(job.key);
        }
        let mut deleted = Deleted::default();
        if !going.is_empty() {
            deleted = delete_in(tx, &going, &[], Named::ByExtent, Some(&job_ended())).await?;
        }
        if reopened && let Some(carry) = &successors.carry {
            let base = json_text(&carry.base);
            let taken = json_text(&carry.taken);
            tx.execute(sql::CARRY, &[&job.key, &base, &taken]).await?;
        }
        log_ended_in(tx, &job, fence, outcome, usage).await?;
        Ok(EndedJob {
            item: job.item,
            successors: ids,
            left: if reopened { Vec::new() } else { deleted.left },
            withdrawn: deleted.ended,
            continue_for,
        })
    }

    /// Makes the continued grants of the job that [`PgJobQueue::end_leased_in`] `ended`, in the
    /// same locked transaction `tx`, as the caller's last write to the queue. The candidates are
    /// the job's successors, the jobs its deletion and its withdrawals left and the caller's own `inserted` ones,
    /// each judged as it stands now: the runner jobs of the ended job's work item with no blocker
    /// at all that the offer rule accepts and no live runner of the project fits are taken for
    /// the session, through [`PgJobQueue::claim_in`] as a console session's take is. With none,
    /// or when the job was ended without a [`ContinueFor`], nothing is stamped or charged.
    pub(crate) async fn continue_in(
        &self,
        tx: &LockedTx,
        ended: EndedJob,
        inserted: &[JobId],
    ) -> Result<Completed, PgJobQueueError> {
        let continued = match (&ended.item, &ended.continue_for) {
            (Some(item), Some(continue_for)) => {
                let mut candidates = ended
                    .successors()
                    .iter()
                    .chain(inserted)
                    .map(job_key)
                    .collect::<Result<Vec<_>, _>>()?;
                candidates.extend(&ended.left);
                self.grant_in(tx, item, candidates, continue_for).await?
            }
            _ => Vec::new(),
        };
        Ok(Completed {
            successors: ended.successors,
            continued,
        })
    }

    /// Takes for the session of `continue_for` those of the `candidates` that qualify for a
    /// continued grant to the work item `item`, as [`PgJobQueue::continue_in`] says.
    async fn grant_in(
        &self,
        tx: &LockedTx,
        item: &WorkItemId,
        candidates: Vec<i64>,
        continue_for: &ContinueFor,
    ) -> Result<Vec<Taken>, PgJobQueueError> {
        let scope = JobScope::Item(item.clone());
        let now = kept_clock(tx).await?;
        let mut seen = HashSet::new();
        let mut qualifying = Vec::new();
        let mut project = None;
        for key in candidates {
            if !seen.insert(key) {
                continue;
            }
            let Some(row) = Self::directive_in(tx, key).await? else {
                continue;
            };
            let listed = &row.listed;
            let unblocked = row.capacity.is_none() && row.other_edges == 0;
            if listed.job.scope != scope || listed.job.executor != Executor::Runner || !unblocked {
                continue;
            }
            let retries = continue_for.retries.for_kind(listed.job.kind);
            let homed = row.home_runner.is_some();
            let Some(requirements) =
                offered_unless_homed(&listed.job, listed.paused, true, homed, retries, now)
            else {
                continue;
            };
            project = project.or_else(|| listed.project.clone());
            qualifying.push((listed.job.id.clone(), requirements));
        }
        let Some(project) = project else {
            return Ok(Vec::new());
        };
        let runners = tx
            .query(
                sql::LIVE_RUNNERS,
                &[&seconds(continue_for.liveness), &project.0],
            )
            .await?
            .iter()
            .map(rows::presence)
            .collect::<Result<Vec<_>, _>>()?;
        let granting: HashSet<JobId> = qualifying
            .into_iter()
            .filter(|(_, requirements)| {
                !runners
                    .iter()
                    .any(|runner| assignment::fits(Some(requirements), Some(&project), runner))
            })
            .map(|(id, _)| id)
            .collect();
        if granting.is_empty() {
            return Ok(Vec::new());
        }
        let holder = rows::holder_text(&Holder::Session(continue_for.session.clone()))?;
        let (kinds, maxima, default) = overrides(&continue_for.retries)?;
        let claim = Claim {
            project: &project,
            default,
            kinds: &kinds,
            maxima: &maxima,
            selected: &None,
            limit: u32::try_from(granting.len()).unwrap_or(u32::MAX),
            holder: &holder,
            lease: seconds(continue_for.lease),
            home: None,
        };
        let granted = self
            .claim_in(tx, &claim, |candidate, _, _| {
                granting.contains(&candidate.job)
            })
            .await?;
        // The offer rule and the take's SQL readiness read the same jobs on the same clock.
        debug_assert_eq!(
            granted.len(),
            granting.len(),
            "the take admitted not every continued job"
        );
        granted.iter().map(|row| taken(rows::job(row)?)).collect()
    }

    /// [`JobQueue::fail`] in the caller's locked transaction `tx`, under the retries
    /// `retries` gives for the fenced job's kind. With `expect`, a job key and a holder, a fenced
    /// job of another key or holder is [`Fenced::Stale`] too, before anything is written.
    pub(crate) async fn fail_in(
        tx: &LockedTx,
        fence: &Fence,
        failure: AttemptFailure,
        usage: &Value,
        retries: impl FnOnce(Kind) -> Retries,
        expect: Option<(i64, &Holder)>,
    ) -> Result<Fenced<RetryDecision>, PgJobQueueError> {
        Ok(
            match Self::fail_counted_in(tx, fence, failure, usage, retries, expect).await? {
                Fenced::Accepted((decision, _)) => Fenced::Accepted(decision),
                Fenced::Stale => Fenced::Stale,
            },
        )
    }

    /// [`PgJobQueue::fail_in`], giving with the decision the failed attempt's number: the job's
    /// counted attempts before the fail, plus one, which the decision was made at.
    pub(crate) async fn fail_counted_in(
        tx: &LockedTx,
        fence: &Fence,
        failure: AttemptFailure,
        usage: &Value,
        retries: impl FnOnce(Kind) -> Retries,
        expect: Option<(i64, &Holder)>,
    ) -> Result<Fenced<(RetryDecision, u32)>, PgJobQueueError> {
        let Some(job) = fenced_in(tx, fence).await? else {
            return Ok(Fenced::Stale);
        };
        if let Some((key, holder)) = expect
            && (job.key != key || job.holder != *holder)
        {
            return Ok(Fenced::Stale);
        }
        let attempt = job.attempts.saturating_add(1);
        let decision = failure.decide(retries(job.kind), attempt);
        match decision {
            RetryDecision::Retry { delay } => {
                tx.execute(sql::FAIL_RETRY, &[&job.key, &seconds(delay)])
                    .await?;
            }
            RetryDecision::Escalate => {
                tx.execute(sql::FAIL_ESCALATE, &[&job.key]).await?;
            }
            RetryDecision::Refuse => {
                tx.execute(sql::FAIL_REFUSE, &[&job.key]).await?;
            }
        }
        log_ended_in(
            tx,
            &job,
            fence,
            LoggedOutcome::Attempt(failure.outcome),
            usage,
        )
        .await?;
        Self::withdraw_assumptions_in(tx, std::slice::from_ref(&fence.attempt.0), ATTEMPT_FAILED)
            .await?;
        Ok(Fenced::Accepted((decision, attempt)))
    }

    /// [`JobQueue::coalesce`] in the caller's locked transaction `tx`, whose end writes it: no
    /// lock or notification of its own.
    pub(crate) async fn coalesce_in(
        tx: &LockedTx,
        job: impl Into<RecordedJob>,
    ) -> Result<Coalesced, PgJobQueueError> {
        let RecordedJob { job, record } = job.into();
        let Some(key) = job.coalesce_key.clone() else {
            return Err(PgJobQueueError::NoCoalesceKey(job.kind));
        };
        check_record(job.kind, record.as_ref())?;
        if let Some(merged) = merge_held_in(tx, &key, &job).await? {
            return Ok(merged);
        }
        let ids = insert_in(tx, vec![RecordedJob { job, record }.into()], Vec::new()).await?;
        let id = ids
            .into_iter()
            .next()
            .ok_or_else(|| PgJobQueueError::OutOfRange("an insert gave no id".to_owned()))?;
        Ok(Coalesced::Inserted(id))
    }

    /// [`JobQueue::coalesce`], except that a held job it merges into, waiting or leased, also
    /// takes `job`'s priority when that is higher, in the same locked transaction, so no take
    /// falls between the merge and the raise. An inserted job has `job`'s priority already, and
    /// an unchanged holder, cancelled or refused, is left alone. The generic contract, under
    /// which the holder's priority stays, is unchanged: only the service jobs that a later,
    /// more urgent planner may merge into, such as state-sync's evaluations, call this.
    pub(crate) async fn coalesce_raising(&self, job: NewJob) -> Result<Coalesced, PgJobQueueError> {
        if job.coalesce_key.is_none() {
            return Err(PgJobQueueError::NoCoalesceKey(job.kind));
        }
        self.locked(async |tx| Self::coalesce_raising_in(tx, job).await)
            .await
    }

    /// Coalesces `blocker` and, when given, `blocked`, each as [`PgJobQueue::coalesce_raising`]
    /// does, and adds the edge "`blocked` blocked by `blocker`" with
    /// [`BlockReason::Pipeline`], all in one locked transaction. The edge is added only when
    /// neither coalesce gave [`Coalesced::Unchanged`], and an edge already there stays the one
    /// edge. Both jobs need a coalesce key.
    pub(crate) async fn coalesce_pair(
        &self,
        blocker: NewJob,
        blocked: Option<NewJob>,
    ) -> Result<(Coalesced, Option<Coalesced>), PgJobQueueError> {
        for job in std::iter::once(&blocker).chain(blocked.as_ref()) {
            if job.coalesce_key.is_none() {
                return Err(PgJobQueueError::NoCoalesceKey(job.kind));
            }
        }
        self.locked(async |tx| {
            let first = Self::coalesce_raising_in(tx, blocker).await?;
            let Some(blocked) = blocked else {
                return Ok((first, None));
            };
            let second = Self::coalesce_raising_in(tx, blocked).await?;
            let unchanged = |coalesced: &Coalesced| matches!(coalesced, Coalesced::Unchanged(_));
            if !unchanged(&first) && !unchanged(&second) {
                link_in(
                    tx,
                    job_key(second.job())?,
                    job_key(first.job())?,
                    BlockReason::Pipeline,
                )
                .await?;
            }
            Ok((first, Some(second)))
        })
        .await
    }

    /// [`PgJobQueue::coalesce_raising`] in the caller's locked transaction `tx`.
    async fn coalesce_raising_in(tx: &LockedTx, job: NewJob) -> Result<Coalesced, PgJobQueueError> {
        let priority = job.priority;
        let coalesced = Self::coalesce_in(tx, job).await?;
        raise_in(tx, &coalesced, priority).await?;
        Ok(coalesced)
    }

    /// Whether the number of `key` has a work item on the queue, read in the caller's locked
    /// transaction `tx`. A work item has a project and a number but no repository, so the
    /// answer is true only when `key`'s repository is `own`, the repository whose issues the
    /// project tracks, compared in ASCII lower case.
    pub(crate) async fn has_work_item_in(
        tx: &LockedTx,
        key: &ItemKey,
        own: &str,
    ) -> Result<bool, PgJobQueueError> {
        if !key.repository().eq_ignore_ascii_case(own) {
            return Ok(false);
        }
        let issue = to_bigint(key.issue().0, "issue")?;
        let row = tx
            .query_one(sql::HAS_WORK_ITEM, &[&key.project().0, &issue])
            .await?;
        get(&row, 0)
    }

    /// Takes as [`JobQueue::take`] does, except that a take for a runner first locks the
    /// runner's row `FOR SHARE` in the same transaction, after the queue's lock, and takes
    /// nothing, giving `None`, when the runner is revoked. A revocation therefore commits either
    /// before the take reads the row, and nothing is taken, or after the take commits.
    ///
    /// A runner's take serves its assignments in its own project's claim order. The project is
    /// the one the runner's row names, so a runner with no registration takes nothing. The take
    /// stamps `phase2_ready_at` on that project's entries, reads only that project's ready
    /// runner jobs and ranks them with [`claim_order::ranked`], with no grouping or merge by
    /// project. It admits up to the limit of those assigned to it, a bound job only when the
    /// runner is its run's home or the run has none, grants them, makes the runner the home of
    /// each homeless active run whose bound job it granted, and charges each
    /// admitted phase-2 entry to its level in the project's stride schedule, saved in the same
    /// transaction. A take that admits no entry leaves the schedule as stored. The grants come
    /// back in claim order. A plane take goes by priority, then age in the open list.
    ///
    /// A take that grants nothing, whatever the reason, commits without `NOTIFY msw_jobs`: the
    /// `phase2_ready_at` stamps it wrote stay, and it wakes no listener, its own caller included.
    pub async fn take_unless_revoked(
        &self,
        filter: TakeFilter,
        holder: Holder,
        lease: Duration,
    ) -> Result<Option<Vec<Taken>>, PgJobQueueError> {
        match (filter.executor, &filter.runner) {
            (Executor::Interactive | Executor::External, _) => {
                return Err(PgJobQueueError::Filter(format!(
                    "{} jobs, which take no lease",
                    filter.executor
                )));
            }
            (Executor::Runner, None) => {
                return Err(PgJobQueueError::Filter(
                    "runner jobs without a runner".to_owned(),
                ));
            }
            (Executor::Unspecified, _) => {
                return Err(PgJobQueueError::Filter(
                    "jobs of an unspecified executor".to_owned(),
                ));
            }
            (Executor::Plane, _) | (Executor::Runner, Some(_)) => {}
        }
        let executor = rows::executor_name(filter.executor)?;
        let holder = rows::holder_text(&holder)?;
        let runner = filter.runner.as_ref().map(|runner| runner.0.clone());
        let (kinds, maxima, default) = overrides(&filter.retries)?;
        let selected: Option<Vec<String>> = filter
            .kinds
            .as_ref()
            .map(|kinds| {
                kinds
                    .iter()
                    .map(|kind| rows::kind_name(*kind).map(str::to_owned))
                    .collect()
            })
            .transpose()?;
        let limit = i64::from(filter.limit);
        let lease = seconds(lease);
        let rows = self
            .locked_take(async |tx| {
                if let Some(runner) = &runner {
                    let registered = tx.query(sql::SHARE_RUNNER, &[runner]).await?;
                    let Some(row) = registered.first() else {
                        return Ok(Some(Vec::new()));
                    };
                    if get::<bool>(row, 0)? {
                        return Ok(None);
                    }
                    let Some(project) = get::<Option<String>>(row, 1)?.map(ProjectId) else {
                        return Ok(Some(Vec::new()));
                    };
                    let claim = Claim {
                        project: &project,
                        default,
                        kinds: &kinds,
                        maxima: &maxima,
                        selected: &selected,
                        limit: filter.limit,
                        holder: &holder,
                        lease,
                        home: Some(runner.as_str()),
                    };
                    let mine = |_: &ClaimCandidate,
                                assigned: Option<&RunnerId>,
                                home: Option<&RunnerId>| {
                        assigned.is_some_and(|assigned| assigned.0 == *runner)
                            && home.is_none_or(|home| home.0 == *runner)
                    };
                    return self.claim_in(tx, &claim, mine).await.map(Some);
                }
                tx.query(
                    sql::TAKE,
                    &[
                        &executor, &runner, &default, &kinds, &maxima, &limit, &holder, &lease,
                        &selected,
                    ],
                )
                .await
                .map(Some)
                .map_err(Into::into)
            })
            .await?;
        let Some(rows) = rows else {
            return Ok(None);
        };
        let mut taken = rows
            .iter()
            .map(|row| Ok((get::<i64>(row, 0)?, taken(rows::job(row)?)?)))
            .collect::<Result<Vec<_>, PgJobQueueError>>()?;
        if runner.is_none() {
            taken.sort_by_key(|(key, taken)| {
                (
                    std::cmp::Reverse(taken.job.priority),
                    taken.job.open_since,
                    *key,
                )
            });
        }
        Ok(Some(taken.into_iter().map(|(_, taken)| taken).collect()))
    }

    /// How long until the next job a plane take of `kinds` under `retries` could grant is due:
    /// zero when one is due already, `None` when only another change of the queue can make one
    /// ready. It is read without the lock, and both ends are the Postgres clock's. No
    /// notification is sent when a `not_before` passes, so a caller waiting for work sleeps no
    /// longer than this.
    pub async fn next_plane_due(
        &self,
        kinds: &[Kind],
        retries: &RetrySettings,
    ) -> Result<Option<Duration>, PgJobQueueError> {
        let selected = kinds
            .iter()
            .map(|kind| rows::kind_name(*kind).map(str::to_owned))
            .collect::<Result<Vec<String>, _>>()?;
        let (overridden, maxima, default) = overrides(retries)?;
        let client = self.single().await?;
        let statement = client
            .prepare_cached(sql::NEXT_PLANE_DUE)
            .await
            .map_err(pg)?;
        let row = client
            .query_one(&statement, &[&default, &overridden, &maxima, &selected])
            .await
            .map_err(pg)?;
        get::<Option<f64>>(&row, 0)?
            .map(|due| {
                Duration::try_from_secs_f64(due.max(0.0))
                    .map_err(|_| PgJobQueueError::OutOfRange(format!("a job due in {due} s")))
            })
            .transpose()
    }

    /// The settings of `project`: its own, or the defaults.
    fn settings_of(&self, project: &ProjectId) -> PrioritySettings {
        self.priority.get(project).cloned().unwrap_or_default()
    }

    /// A take in the claim order in the locked transaction `tx`, as
    /// [`PgJobQueue::take_unless_revoked`] describes a runner's: the granted rows, in claim order.
    /// It stamps, reads, ranks and charges only the ready runner jobs of `claim.project`, in one
    /// list under one stride schedule. Every ready runner job of the project is observed, whoever
    /// it is assigned to, and only those `eligible` accepts, given each with its assigned runner
    /// and the home runner of the active run it is bound to, are admitted: a runner's own
    /// assignments that no other runner's home holds, or the one job a console session takes. A
    /// runner's take then makes the runner the home of each homeless active run whose bound job
    /// it was granted ([`PgRuns::claim_home_in`]), under the same lock, so that two runners never
    /// both take a bound job of one homeless run.
    async fn claim_in(
        &self,
        tx: &LockedTx,
        claim: &Claim<'_>,
        eligible: impl Fn(&ClaimCandidate, Option<&RunnerId>, Option<&RunnerId>) -> bool,
    ) -> Result<Vec<tokio_postgres::Row>, PgJobQueueError> {
        let (phase_two, implement) = claim_kinds()?;
        let now = kept_clock(tx).await?;
        tx.execute(
            sql::STAMP_PHASE2_READY,
            &[
                &claim.default,
                claim.kinds,
                claim.maxima,
                &implement,
                &Some(claim.project.0.as_str()),
            ],
        )
        .await?;
        let rows = tx
            .query(
                sql::TAKE_CANDIDATES,
                &[
                    &claim.project.0,
                    &claim.default,
                    claim.kinds,
                    claim.maxima,
                    claim.selected,
                    &phase_two,
                    &implement,
                ],
            )
            .await?;
        let mut keys = HashMap::new();
        let mut assigned = HashMap::new();
        let mut homes = HashMap::new();
        let mut candidates = Vec::with_capacity(rows.len());
        for row in &rows {
            let (key, candidate, runner, home) = rows::take_candidate(row)?;
            keys.insert(candidate.job.clone(), key);
            assigned.insert(candidate.job.clone(), runner);
            homes.insert(candidate.job.clone(), home);
            candidates.push(candidate);
        }
        let mine = |candidate: &ClaimCandidate| {
            eligible(
                candidate,
                assigned.get(&candidate.job).and_then(Option::as_ref),
                homes.get(&candidate.job).and_then(Option::as_ref),
            )
        };
        let settings = self.settings_of(claim.project);
        let mut state = observed_share(tx, claim.project, &settings, &candidates).await?;
        let order = claim_order::ranked(&candidates, &state, settings.phase2_guard, now);
        let limit = usize::try_from(claim.limit).unwrap_or(usize::MAX);
        let admitted = claim_order::admit(&order, mine, |_| true, limit);
        if !admitted.charges.is_empty() {
            for level in &admitted.charges {
                state.charge(*level, 1);
            }
            let (names, passes, active) = rows::share_arrays(&state)?;
            tx.execute(
                sql::SAVE_PRIORITY_SHARE,
                &[&claim.project.0, &names, &passes, &active],
            )
            .await?;
        }
        let granted = admitted.jobs;
        if granted.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = granted
            .iter()
            .filter_map(|job| keys.get(job).copied())
            .collect();
        let mut rows = tx
            .query(sql::GRANT_IDS, &[&ids, claim.holder, &claim.lease])
            .await?;
        if let Some(runner) = claim.home {
            PgRuns::claim_home_in(tx, &ids, runner).await?;
        }
        let place: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, &key)| (key, i)).collect();
        let mut keyed = Vec::with_capacity(rows.len());
        for row in rows.drain(..) {
            let key: i64 = get(&row, 0)?;
            keyed.push((place.get(&key).copied().unwrap_or(usize::MAX), row));
        }
        keyed.sort_by_key(|(at, _)| *at);
        Ok(keyed.into_iter().map(|(_, row)| row).collect())
    }

    /// Renews as [`JobQueue::renew`] does the attempts `runner` holds, in one READ COMMITTED
    /// transaction that first locks the runner's row `FOR SHARE`, and renews nothing, giving
    /// `None`, when the runner is revoked. A revocation therefore commits either before the
    /// renewal reads the row, and nothing is renewed, or after the renewal commits. A runner
    /// that is not registered is renewed as `renew` does.
    pub async fn renew_unless_revoked(
        &self,
        runner: &RunnerId,
        fences: Vec<Fence>,
        lease: Duration,
    ) -> Result<Option<Vec<Fence>>, PgJobQueueError> {
        let (attempts, epochs) = fence_arrays(&fences);
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        let tx = LimitedTx::begin(object, &self.bounds.tx_limits(false))
            .await
            .map_err(pg)?;
        let renewal = async {
            let revoked = tx
                .query_opt(sql::SHARE_RUNNER, &[&runner.0])
                .await
                .map_err(pg)?
                .map(|row| get::<bool>(&row, 0))
                .transpose()?;
            if revoked == Some(true) {
                return Ok(None);
            }
            let mut renewed = HashSet::new();
            if !attempts.is_empty() {
                let rows = tx
                    .query(sql::RENEW, &[&attempts, &epochs, &seconds(lease)])
                    .await
                    .map_err(pg)?;
                renewed = renewed_fences(&rows)?;
            }
            Ok::<_, PgJobQueueError>(Some(renewed))
        }
        .await;
        match renewal {
            // Revoked: nothing to commit, so the connection goes back to the pool.
            Ok(None) => {
                tx.rollback().await.map_err(pg)?;
                Ok(None)
            }
            Ok(Some(renewed)) => {
                tx.commit().await.map_err(pg)?;
                Ok(Some(unrenewed(fences, &renewed)))
            }
            Err(error) => {
                // A failed rollback leaves the transaction open, and its drop closes it.
                if error.keeps_session() {
                    let _ = tx.rollback().await;
                }
                Err(error)
            }
        }
    }

    /// Binds the jobs `jobs` to the pipeline run `run`, in one locked transaction of its own:
    /// while the run is active and has a home runner, only the home is assigned them, claims
    /// them or is offered them, and the runner that first claims one while the run has none
    /// becomes its home. An absent job is skipped. Returns how many jobs it bound.
    pub async fn bind_run(&self, jobs: &[JobId], run: &RunId) -> Result<u64, PgJobQueueError> {
        self.locked(async |tx| Self::bind_run_in(tx, jobs, run).await)
            .await
    }

    /// [`PgJobQueue::bind_run`] in the caller's locked transaction `tx`: the call the engine
    /// writer makes for the bound jobs it inserts, and for the item's live `prepare` when the entry
    /// write admits a run.
    pub(crate) async fn bind_run_in(
        tx: &LockedTx,
        jobs: &[JobId],
        run: &RunId,
    ) -> Result<u64, PgJobQueueError> {
        if jobs.is_empty() {
            return Ok(0);
        }
        let keys = jobs.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
        Ok(tx.execute(sql::BIND_RUN, &[&keys, &run.0]).await?)
    }

    /// Runs `body` in one [`LockedTx`]: the prologue, the lock as the first statement that
    /// reads or writes, the clock reading the body stamps with, the body, the notification, and
    /// the commit, in that order.
    async fn locked<T>(
        &self,
        body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgJobQueueError>,
    ) -> Result<T, PgJobQueueError> {
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let result = body(&tx).await;
        tx.finish(result).await
    }

    /// Runs a take's `body` as [`PgJobQueue::locked`] does, except that a body that granted no
    /// row commits without the notification.
    async fn locked_take(
        &self,
        body: impl AsyncFnOnce(&LockedTx) -> Result<Option<Vec<tokio_postgres::Row>>, PgJobQueueError>,
    ) -> Result<Option<Vec<tokio_postgres::Row>>, PgJobQueueError> {
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        match body(&tx).await {
            Ok(rows) if rows.as_ref().is_none_or(Vec::is_empty) => {
                tx.commit_quiet().await?;
                Ok(rows)
            }
            result => tx.finish(result).await,
        }
    }
}

/// A granted or held job with the fence of its lease.
fn taken(job: Job) -> Result<Taken, PgJobQueueError> {
    let attempt = job
        .lease
        .as_ref()
        .map(|lease| lease.attempt.clone())
        .ok_or_else(|| PgJobQueueError::OutOfRange("a granted job has no lease".to_owned()))?;
    let fence = Fence {
        attempt,
        lease_epoch: job.lease_epoch.clone(),
    };
    Ok(Taken { job, fence })
}

/// The attempts and epochs of `fences` as `RENEW` binds them, leaving out an epoch above
/// `i64::MAX`, which no stored lease has.
fn fence_arrays(fences: &[Fence]) -> (Vec<String>, Vec<i64>) {
    let mut attempts = Vec::with_capacity(fences.len());
    let mut epochs = Vec::with_capacity(fences.len());
    for fence in fences {
        if let Ok(epoch) = i64::try_from(fence.lease_epoch.0) {
            attempts.push(fence.attempt.0.clone());
            epochs.push(epoch);
        }
    }
    (attempts, epochs)
}

/// The fences `RENEW` gave back, as attempts and epochs.
fn renewed_fences(rows: &[tokio_postgres::Row]) -> Result<HashSet<(String, i64)>, PgJobQueueError> {
    rows.iter()
        .map(|row| Ok((get::<String>(row, 0)?, get::<i64>(row, 1)?)))
        .collect()
}

/// The fences of `fences` that are not among `renewed`, in order.
fn unrenewed(fences: Vec<Fence>, renewed: &HashSet<(String, i64)>) -> Vec<Fence> {
    fences
        .into_iter()
        .filter(|fence| {
            !i64::try_from(fence.lease_epoch.0)
                .is_ok_and(|epoch| renewed.contains(&(fence.attempt.0.clone(), epoch)))
        })
        .collect()
}

/// The work item, project and number columns of a new job.
async fn scope_columns(
    tx: &LockedTx,
    job: &NewJob,
) -> Result<(Option<i64>, Option<String>, Option<i64>), PgJobQueueError> {
    let plane_wide = matches!(job.scope, NewJobScope::Plane);
    if plane_wide != job.kind.plane_wide() {
        return Err(PgJobQueueError::KindScope(job.kind));
    }
    match &job.scope {
        NewJobScope::Plane => Ok((None, None, None)),
        NewJobScope::Item(item) => {
            let issue = to_bigint(item.issue.0, "issue")?;
            let parent = item
                .parent
                .as_ref()
                .map(|parent| to_bigint(parent.0, "parent issue"))
                .transpose()?;
            let row = tx
                .query_one(
                    sql::UPSERT_WORK_ITEM,
                    &[
                        &item.project.0,
                        &issue,
                        &rows::work_item_kind_name(item.kind)?,
                        &parent,
                    ],
                )
                .await?;
            Ok((Some(get(&row, 0)?), None, None))
        }
        NewJobScope::Service(service) => {
            if !job.kind.may_lack_work_item() {
                return Err(PgJobQueueError::KindScope(job.kind));
            }
            let issue = service
                .issue
                .as_ref()
                .map(|issue| to_bigint(issue.0, "issue"))
                .transpose()?;
            Ok((None, Some(service.project.0.clone()), issue))
        }
    }
}

/// A job to insert with the failures already counted against its retries; a [`RecordedJob`], or a
/// [`NewJob`] with no record, converts into one with none.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChargedJob {
    /// The job, with the record of an interaction.
    pub(crate) job: RecordedJob,
    /// Its starting `attempts`.
    pub(crate) attempts: u32,
}

impl From<RecordedJob> for ChargedJob {
    fn from(job: RecordedJob) -> Self {
        Self { job, attempts: 0 }
    }
}

impl From<NewJob> for ChargedJob {
    fn from(job: NewJob) -> Self {
        RecordedJob::from(job).into()
    }
}

/// `jobs`, each with no counted failure.
pub(super) fn uncharged(jobs: Vec<impl Into<RecordedJob>>) -> Vec<ChargedJob> {
    jobs.into_iter().map(|job| job.into().into()).collect()
}

/// Merges `job` into the job that holds its coalesce key `key`, as [`JobQueue::coalesce`] does, in
/// the open transaction; `None`, with nothing written, when no job holds it.
pub(super) async fn merge_held_in(
    tx: &LockedTx,
    key: &str,
    job: &NewJob,
) -> Result<Option<Coalesced>, PgJobQueueError> {
    let Some(row) = tx.query_opt(sql::COALESCE_FIND, &[&key]).await? else {
        return Ok(None);
    };
    let held_key: i64 = get(&row, 0)?;
    let held = rows::kind(&get::<String>(&row, 1)?)?;
    if held != job.kind {
        let key = key.to_owned();
        return Err(PgJobQueueError::CoalesceKind { key, held });
    }
    let id = job_id(held_key);
    let status = rows::status(&get::<String>(&row, 2)?)?;
    let refused: bool = get(&row, 3)?;
    if status == JobStatus::Cancelled || refused {
        return Ok(Some(Coalesced::Unchanged(id)));
    }
    tx.execute(
        sql::COALESCE_MERGE,
        &[&held_key, &json_text(&job.payload), &seconds(job.delay)],
    )
    .await?;
    Ok(Some(if status == JobStatus::Leased {
        Coalesced::Rerun(id)
    } else {
        Coalesced::Merged(id)
    }))
}

/// Inserts the row of `job` alone, with its starting `attempts`, in the open transaction and gives
/// its key. An interaction's record is its caller's to write.
pub(super) async fn insert_job_in(
    tx: &LockedTx,
    job: &NewJob,
    attempts: u32,
) -> Result<i64, PgJobQueueError> {
    let attempts = i32::try_from(attempts)
        .map_err(|_| PgJobQueueError::OutOfRange(format!("attempts {attempts}")))?;
    let (work_item, project, issue) = scope_columns(tx, job).await?;
    let requirements = json_text(&job.requirements);
    let payload = json_text(&job.payload);
    let row = tx
        .query_one(
            sql::INSERT_JOB,
            &[
                &work_item,
                &project,
                &issue,
                &rows::kind_name(job.kind)?,
                &rows::executor_name(job.executor)?,
                &requirements,
                &payload,
                &job.priority,
                &seconds(job.delay),
                &job.coalesce_key,
                &attempts,
            ],
        )
        .await
        .map_err(|error| match (error.refusal(), &job.coalesce_key) {
            (Some((&SqlState::UNIQUE_VIOLATION, _)), Some(key)) => {
                PgJobQueueError::DuplicateCoalesceKey(key.clone())
            }
            _ => error.into(),
        })?;
    get(&row, 0)
}

/// Inserts `jobs`, each with its starting attempts and an interaction's record, and `edges` in
/// the open transaction and gives the new jobs' ids. A missing or an unexpected record is refused
/// before the first write.
pub(super) async fn insert_in(
    tx: &LockedTx,
    jobs: Vec<ChargedJob>,
    edges: Vec<NewEdge>,
) -> Result<Vec<JobId>, PgJobQueueError> {
    for edge in &edges {
        for end in [&edge.blocked, &edge.blocker] {
            if let EdgeEnd::New(index) = end
                && *index >= jobs.len()
            {
                return Err(PgJobQueueError::EdgeIndex(*index));
            }
        }
    }
    check_records(&jobs)?;
    let mut records = RecordWriter::default();
    let mut keys = Vec::with_capacity(jobs.len());
    for ChargedJob { job, attempts } in &jobs {
        let RecordedJob { job, record } = job;
        let key = insert_job_in(tx, job, *attempts).await?;
        if let Some(record) = record {
            records.write(tx, key, job.kind, &job.scope, record).await?;
        }
        keys.push(key);
    }
    for edge in &edges {
        let (Some(blocked), Some(blocker)) = (
            edge_end(tx, &keys, &edge.blocked).await?,
            edge_end(tx, &keys, &edge.blocker).await?,
        ) else {
            continue;
        };
        link_in(tx, blocked, blocker, edge.reason).await?;
    }
    Ok(keys.into_iter().map(job_id).collect())
}

/// The key of an edge's end, with `keys` the call's new jobs, or `None` for an
/// [`EdgeEnd::Live`] end whose job is absent, read in the open transaction.
async fn edge_end(
    tx: &LockedTx,
    keys: &[i64],
    end: &EdgeEnd,
) -> Result<Option<i64>, PgJobQueueError> {
    match end {
        EdgeEnd::Job(id) => job_key(id).map(Some),
        EdgeEnd::New(index) => Ok(Some(keys[*index])),
        EdgeEnd::Live(id) => {
            let key = job_key(id)?;
            let row = tx.query_one(sql::JOB_EXISTS, &[&key]).await?;
            Ok(get::<bool>(&row, 0)?.then_some(key))
        }
    }
}

/// Raises the job a coalesce merged into, waiting or leased, to `priority` when that is higher,
/// in the open transaction. An inserted job has its priority already, and an unchanged holder,
/// cancelled or refused, is left alone.
async fn raise_in(
    tx: &LockedTx,
    coalesced: &Coalesced,
    priority: i32,
) -> Result<(), PgJobQueueError> {
    if let Coalesced::Merged(id) | Coalesced::Rerun(id) = coalesced {
        tx.execute(sql::RAISE_PRIORITY, &[&job_key(id)?, &priority])
            .await?;
    }
    Ok(())
}

/// Adds the edge "`blocked` blocked by `blocker`" in the open transaction, refusing a cycle.
pub(super) async fn link_in(
    tx: &LockedTx,
    blocked: i64,
    blocker: i64,
    reason: BlockReason,
) -> Result<(), PgJobQueueError> {
    let row = tx
        .query_one(sql::CLOSES_CYCLE, &[&blocked, &blocker])
        .await?;
    if get::<bool>(&row, 0)? {
        return Err(PgJobQueueError::Cycle {
            blocked: job_id(blocked),
            blocker: job_id(blocker),
        });
    }
    let reason = rows::block_reason_name(reason)?;
    tx.execute(sql::INSERT_EDGE, &[&blocked, &blocker, &reason])
        .await
        .map_err(|error| match error.refusal() {
            Some((&SqlState::FOREIGN_KEY_VIOLATION, constraint)) => {
                let missing = if constraint.is_some_and(|name| name.contains("blocker")) {
                    blocker
                } else {
                    blocked
                };
                PgJobQueueError::UnknownJob(job_id(missing))
            }
            _ => error.into(),
        })?;
    Ok(())
}

/// The leased job `fence` names, or `None` when the fence is not its current one.
pub(super) async fn fenced_in(
    tx: &LockedTx,
    fence: &Fence,
) -> Result<Option<FencedJob>, PgJobQueueError> {
    let Ok(epoch) = i64::try_from(fence.lease_epoch.0) else {
        return Ok(None);
    };
    let Some(row) = tx
        .query_opt(sql::FENCED_JOB, &[&fence.attempt.0, &epoch])
        .await?
    else {
        return Ok(None);
    };
    let job = rows::job(&row)?;
    let lease = job
        .lease
        .ok_or_else(|| PgJobQueueError::OutOfRange("a leased job has no lease".to_owned()))?;
    let started_at = rows::granted_at(&row)?
        .ok_or_else(|| PgJobQueueError::OutOfRange("a lease has no grant time".to_owned()))?;
    let item = match job.scope {
        JobScope::Item(item) => Some(item),
        JobScope::Service(_) | JobScope::Plane => None,
    };
    Ok(Some(FencedJob {
        key: job_key(&job.id)?,
        kind: job.kind,
        item,
        rerun: job.rerun,
        attempts: job.attempts,
        holder: lease.holder,
        started_at,
        project: get(&row, rows::JOB_COLUMNS)?,
        issue: get(&row, rows::JOB_COLUMNS + 1)?,
        asked: get(&row, rows::JOB_COLUMNS + 2)?,
    }))
}

/// Logs the end of `job`'s attempt under `fence`, at the plane's clock.
pub(super) async fn log_ended_in(
    tx: &LockedTx,
    job: &FencedJob,
    fence: &Fence,
    outcome: LoggedOutcome,
    usage: &Value,
) -> Result<(), PgJobQueueError> {
    let epoch = to_bigint(fence.lease_epoch.0, "lease_epoch")?;
    let usage = json_text(usage);
    tx.execute(
        sql::LOG_ENDED_ATTEMPT,
        &[
            &job.key,
            &job.project,
            &job.issue,
            &rows::kind_name(job.kind)?,
            &fence.attempt.0,
            &epoch,
            &job.holder.to_string(),
            &job.started_at,
            &outcome.as_str(),
            &usage,
        ],
    )
    .await?;
    Ok(())
}

/// The parameters of the assigner's candidate statements: the default `max_attempts`, the
/// per-kind overrides' kinds and maxima, the liveness window, the assignment timeout, the
/// projects that set their own affinity grace with their graces and the default one, and the
/// phase-2 and implement kinds the claim order classes candidates by.
struct AssignParams {
    default: i64,
    kinds: Vec<String>,
    maxima: Vec<i64>,
    liveness: f64,
    timeout: f64,
    grace_projects: Vec<String>,
    graces: Vec<f64>,
    grace: f64,
    phase_two: Vec<String>,
    implement: String,
}

impl AssignParams {
    fn new(settings: &AssignSettings) -> Result<Self, PgJobQueueError> {
        let (kinds, maxima, default) = overrides(&settings.retries)?;
        let (phase_two, implement) = claim_kinds()?;
        let (grace_projects, graces) = settings
            .affinity_grace
            .projects
            .iter()
            .map(|(project, grace)| (project.0.clone(), seconds(*grace)))
            .unzip();
        Ok(Self {
            default,
            kinds,
            maxima,
            liveness: seconds(settings.liveness),
            timeout: seconds(settings.assignment_timeout),
            grace_projects,
            graces,
            grace: seconds(settings.affinity_grace.default),
            phase_two,
            implement,
        })
    }

    /// The parameters of [`sql::ANY_TO_ASSIGN`] and [`sql::SWEEP_TARGETS`], `$1` to `$8`.
    fn selection(&self) -> [&(dyn tokio_postgres::types::ToSql + Sync); 8] {
        [
            &self.default,
            &self.kinds,
            &self.maxima,
            &self.liveness,
            &self.timeout,
            &self.grace_projects,
            &self.graces,
            &self.grace,
        ]
    }
}

/// The candidates of an assigner pass, read in the open transaction, each with how the claim
/// order reads it.
async fn candidates_in(
    tx: &LockedTx,
    params: &AssignParams,
) -> Result<Vec<(Candidate, ClaimCandidate)>, PgJobQueueError> {
    tx.query(
        sql::ASSIGN_CANDIDATES,
        &[
            &params.default,
            &params.kinds,
            &params.maxima,
            &params.liveness,
            &params.timeout,
            &params.grace_projects,
            &params.graces,
            &params.grace,
            &params.phase_two,
            &params.implement,
        ],
    )
    .await?
    .iter()
    .map(|row| {
        let candidate = Candidate {
            job: rows::job(row)?,
            project: get::<Option<String>>(row, rows::JOB_COLUMNS)?.map(ProjectId),
            issue: get::<Option<i64>>(row, rows::JOB_COLUMNS + 1)?
                .map(|issue| from_bigint(issue, "issue").map(IssueNumber))
                .transpose()?,
            stale: get(row, rows::JOB_COLUMNS + 2)?,
            capacity: get::<Option<i64>>(row, rows::JOB_COLUMNS + 3)?.map(job_id),
            home: get::<Option<String>>(row, rows::JOB_COLUMNS + 4)?.map(RunnerId),
            run: get::<Option<String>>(row, rows::JOB_COLUMNS + 5)?
                .map(mintswarm_domain::ids::RunId),
            stamped: get(row, rows::JOB_COLUMNS + 6)?,
            past_grace: get(row, rows::JOB_COLUMNS + 7)?,
        };
        let started: bool = get(row, rows::JOB_COLUMNS + 9)?;
        let claim = ClaimCandidate {
            job: candidate.job.id.clone(),
            project: candidate.project.clone(),
            class: classify(candidate.job.kind, started),
            level: level_of(candidate.job.priority),
            open_since: candidate.job.open_since,
            phase2_ready_at: get(row, rows::JOB_COLUMNS + 8)?,
        };
        Ok((candidate, claim))
    })
    .collect()
}

/// A stamped job the sweep of an assigner pass gives, read in the open transaction: the job as
/// [`assignment::unstamp_swept`] judges it, or `None` in place of its home when its run has no
/// standing home.
struct SweepTarget {
    job: JobId,
    project: Option<ProjectId>,
    requirements: Value,
    home: Option<RunnerId>,
}

/// The sweep targets of an assigner pass, read in the open transaction ([`sql::SWEEP_TARGETS`]).
async fn sweep_targets_in(
    tx: &LockedTx,
    params: &AssignParams,
) -> Result<Vec<SweepTarget>, PgJobQueueError> {
    tx.query(sql::SWEEP_TARGETS, &params.selection())
        .await?
        .iter()
        .map(|row| {
            let homeless: bool = get(row, 4)?;
            Ok(SweepTarget {
                job: job_id(get(row, 0)?),
                project: get::<Option<String>>(row, 1)?.map(ProjectId),
                requirements: rows::json(&get::<String>(row, 2)?, "requirements")?,
                home: if homeless {
                    None
                } else {
                    get::<Option<String>>(row, 3)?.map(RunnerId)
                },
            })
        })
        .collect()
}

/// The live runners of `project`, read in the open transaction under the liveness window.
async fn live_runners_in(
    tx: &LockedTx,
    params: &AssignParams,
    project: &ProjectId,
) -> Result<Vec<RunnerPresence>, PgJobQueueError> {
    tx.query(sql::LIVE_RUNNERS, &[&params.liveness, &project.0])
        .await?
        .iter()
        .map(rows::presence)
        .collect()
}

/// One project's candidates of an assigner pass in its claim order: ranked with
/// [`claim_order::ranked`] under `settings` and the project's stored stride schedule at `now`.
/// The schedule is read and not changed.
async fn project_ranked(
    tx: &LockedTx,
    project: &ProjectId,
    read: Vec<(Candidate, ClaimCandidate)>,
    settings: &PrioritySettings,
    now: SystemTime,
) -> Result<Vec<Candidate>, PgJobQueueError> {
    let mut jobs: HashMap<JobId, Candidate> = HashMap::with_capacity(read.len());
    let mut claims = Vec::with_capacity(read.len());
    for (candidate, claim) in read {
        jobs.insert(candidate.job.id.clone(), candidate);
        claims.push(claim);
    }
    let state = observed_share(tx, project, settings, &claims).await?;
    let mut ordered = Vec::with_capacity(jobs.len());
    for claim in claim_order::ranked(&claims, &state, settings.phase2_guard, now) {
        if let Some(candidate) = jobs.remove(&claim.job) {
            ordered.push(candidate);
        }
    }
    Ok(ordered)
}

/// One assigner pass in the open transaction: the `phase2_ready_at` stamps of every project,
/// the read of the candidates and of the sweep's targets, then one decision per project. The
/// candidates and the targets are split by project at once, and each project's are ranked and
/// decided on their own, against that project's live runners and pending assignments, with
/// [`assign_project`], so no list holds two projects. A target whose run has no standing home
/// loses its stamp outright. The pass charges no stride schedule.
async fn assign_in(
    tx: &LockedTx,
    params: &AssignParams,
    priority: &BTreeMap<ProjectId, PrioritySettings>,
) -> Result<Assigned, PgJobQueueError> {
    tx.execute(
        sql::STAMP_PHASE2_READY,
        &[
            &params.default,
            &params.kinds,
            &params.maxima,
            &params.implement,
            &None::<&str>,
        ],
    )
    .await?;
    let read = candidates_in(tx, params).await?;
    let targets = sweep_targets_in(tx, params).await?;
    if read.is_empty() && targets.is_empty() {
        return Ok(Assigned::default());
    }
    let now = kept_clock(tx).await?;
    let mut by_project: BTreeMap<Option<ProjectId>, ProjectRead> = BTreeMap::new();
    for (candidate, claim) in read {
        by_project
            .entry(candidate.project.clone())
            .or_default()
            .candidates
            .push((candidate, claim));
    }
    let mut homeless = Vec::new();
    for target in targets {
        match target.home {
            None => homeless.push(target.job),
            Some(home) => by_project
                .entry(target.project.clone())
                .or_default()
                .swept
                .push(Swept {
                    job: target.job,
                    project: target.project,
                    requirements: target.requirements,
                    home,
                }),
        }
    }
    let mut assigned = Assigned::default();
    if !homeless.is_empty() {
        unstamp_in(tx, &homeless).await?;
        assigned.home_unstamped.extend(homeless);
    }
    for (project, read) in by_project {
        let decided = assign_project(tx, params, project.as_ref(), read, priority, now).await?;
        assigned.assigned.extend(decided.assigned);
        assigned.capacity_raised.extend(decided.capacity_raised);
        assigned.capacity_deleted.extend(decided.capacity_deleted);
        assigned.home_stamped.extend(decided.home_stamped);
        assigned.home_unstamped.extend(decided.home_unstamped);
    }
    Ok(assigned)
}

/// What an assigner pass read for one project: its candidates, each with how the claim order
/// reads it, and its swept stamped jobs whose home stands.
#[derive(Default)]
struct ProjectRead {
    candidates: Vec<(Candidate, ClaimCandidate)>,
    swept: Vec<Swept>,
}

/// Clears the stamps of `jobs` in the open transaction.
async fn unstamp_in(tx: &LockedTx, jobs: &[JobId]) -> Result<(), PgJobQueueError> {
    let keys = jobs.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
    tx.execute(sql::UNSTAMP_HOME_AWAY, &[&keys]).await?;
    Ok(())
}

/// The decision and the writes of an assigner pass for what it read of one `project`, in the
/// open transaction at the kept clock `now`. The candidates are ranked in the project's claim
/// order and decided against the project's live runners, their pending assignments and their
/// statistics, and the swept jobs whose home is back lose their stamp
/// ([`assignment::unstamp_swept`]). Candidates with no project are decided in the order read,
/// against no runner, since every registered runner has one.
async fn assign_project(
    tx: &LockedTx,
    params: &AssignParams,
    project: Option<&ProjectId>,
    read: ProjectRead,
    priority: &BTreeMap<ProjectId, PrioritySettings>,
    now: SystemTime,
) -> Result<Assigned, PgJobQueueError> {
    let Some(project) = project else {
        let candidates: Vec<Candidate> = read
            .candidates
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect();
        let swept = assignment::unstamp_swept(&read.swept, &[]);
        return decide_and_write(
            tx,
            &candidates,
            &[],
            &BTreeMap::new(),
            &StatsTable::default(),
            swept,
        )
        .await;
    };
    let settings = priority.get(project).cloned().unwrap_or_default();
    let candidates = if read.candidates.is_empty() {
        Vec::new()
    } else {
        project_ranked(tx, project, read.candidates, &settings, now).await?
    };
    let runners = live_runners_in(tx, params, project).await?;
    let swept = assignment::unstamp_swept(&read.swept, &runners);
    if candidates.is_empty() {
        return decide_and_write(
            tx,
            &[],
            &runners,
            &BTreeMap::new(),
            &StatsTable::default(),
            swept,
        )
        .await;
    }
    let pending = tx
        .query(
            sql::PENDING_ASSIGNMENTS,
            &[&params.default, &params.kinds, &params.maxima, &project.0],
        )
        .await?
        .iter()
        .map(|row| {
            let count = from_bigint(get(row, 1)?, "pending assignments")?;
            Ok((
                RunnerId(get(row, 0)?),
                u32::try_from(count).unwrap_or(u32::MAX),
            ))
        })
        .collect::<Result<BTreeMap<_, _>, PgJobQueueError>>()?;
    let names: Vec<String> = runners.iter().map(|r| r.runner.0.clone()).collect();
    let outcomes: Vec<&str> = specified::<AttemptOutcomeKind>()
        .map(|o| o.as_str_name())
        .collect();
    let stats: StatsTable = tx
        .query(sql::RUNNER_STATS, &[&names, &outcomes])
        .await?
        .iter()
        .map(rows::stats)
        .collect::<Result<_, _>>()?;
    decide_and_write(tx, &candidates, &runners, &pending, &stats, swept).await
}

/// Runs [`assignment::decide`] over one project's `candidates`, in claim order, with its live
/// `runners`, their `pending` assignments and their `stats`, and writes the decision in the open
/// transaction: the deleted `capacity` jobs, the assignments with their `reassigned` rows, the
/// raised `capacity` jobs, the stamps, and the cleared stamps, those of the `swept` jobs among
/// them.
async fn decide_and_write(
    tx: &LockedTx,
    candidates: &[Candidate],
    runners: &[RunnerPresence],
    pending: &BTreeMap<RunnerId, u32>,
    stats: &StatsTable,
    swept: Vec<JobId>,
) -> Result<Assigned, PgJobQueueError> {
    let decision = assignment::decide(candidates, runners, pending, stats);
    if decision.is_empty() && swept.is_empty() {
        return Ok(Assigned::default());
    }
    if !decision.stamp.is_empty() {
        let keys = decision
            .stamp
            .iter()
            .map(job_key)
            .collect::<Result<Vec<_>, _>>()?;
        tx.execute(sql::STAMP_HOME_AWAY, &[&keys]).await?;
    }
    let mut unstamped = decision.unstamp.clone();
    unstamped.extend(swept);
    if !unstamped.is_empty() {
        unstamp_in(tx, &unstamped).await?;
    }
    let candidate = |job: &JobId| candidates.iter().find(|c| &c.job.id == job);
    let deleted = decision
        .delete
        .iter()
        .map(job_key)
        .collect::<Result<Vec<_>, _>>()?;
    if !deleted.is_empty() {
        delete_in(tx, &deleted, &[], Named::ByExtent, None).await?;
    }
    for assigned in &decision.assign {
        let key = job_key(&assigned.job)?;
        if let Some((from, reason)) = &assigned.moved {
            let (project, issue) = candidate(&assigned.job)
                .map(|c| (c.project.clone(), c.issue.clone()))
                .unwrap_or_default();
            let issue = issue.map(|issue| to_bigint(issue.0, "issue")).transpose()?;
            let usage = json_text(&serde_json::json!({
                "to": assigned.runner.0,
                "reason": reason.as_str(),
            }));
            tx.execute(
                sql::LOG_REASSIGNED,
                &[&key, &project.map(|p| p.0), &issue, &from.0, &usage],
            )
            .await?;
        }
        tx.execute(sql::ASSIGN_JOB, &[&key, &assigned.runner.0])
            .await?;
    }
    let mut raised = Vec::new();
    for need in &decision.raise {
        let Some(blocked) = candidate(&need.job) else {
            continue;
        };
        // A `capacity` job belongs to its job's work item; a runner job without one has none.
        let JobScope::Item(item) = &blocked.job.scope else {
            continue;
        };
        let item: i64 = item
            .0
            .parse()
            .map_err(|_| PgJobQueueError::OutOfRange(format!("work item {:?}", item.0)))?;
        let blocked_key = job_key(&need.job)?;
        let key = capacity_key(&need.job);
        let blocker = match tx.query_opt(sql::COALESCE_FIND, &[&key]).await? {
            Some(row) => get::<i64>(&row, 0)?,
            None => {
                let kind = Kind::Interaction(InteractionKind::Capacity);
                let row = tx
                    .query_one(
                        sql::INSERT_JOB,
                        &[
                            &Some(item),
                            &None::<String>,
                            &None::<i64>,
                            &rows::kind_name(kind)?,
                            &rows::executor_name(Executor::Interactive)?,
                            &json_text(&serde_json::json!({})),
                            &json_text(&need.payload),
                            &blocked.job.priority,
                            &0.0f64,
                            &Some(key.clone()),
                            &0i32,
                        ],
                    )
                    .await?;
                get::<i64>(&row, 0)?
            }
        };
        link_in(tx, blocked_key, blocker, BlockReason::Capacity).await?;
        raised.push(need.job.clone());
    }
    Ok(Assigned {
        assigned: decision.assign,
        capacity_raised: raised,
        capacity_deleted: decision.delete,
        home_stamped: decision.stamp,
        home_unstamped: unstamped,
    })
}

impl PgJobQueue {
    /// The runs that have lost their home runner under `settings`: a read, in a locked
    /// transaction that is rolled back. It reads the assigner's candidates, keeps the bound ones
    /// whose affinity grace has passed, ranks each project's in its claim order, and gives
    /// [`assignment::lost_homes`] of them against the project's live runners: at most one entry
    /// per run, its first job in claim order, whose home is away while another live runner fits
    /// it. Each entry goes to the engine writer as its `Finish::HomeLost`. Only tests call it
    /// until #1253, which calls it from the live plane.
    pub async fn lost_homes(
        &self,
        settings: &AssignSettings,
    ) -> Result<Vec<HomeLoss>, PgJobQueueError> {
        let params = AssignParams::new(settings)?;
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let losses = self.lost_homes_in(&tx, &params).await;
        tx.rollback().await?;
        losses
    }

    /// [`PgJobQueue::lost_homes`] in the open transaction.
    async fn lost_homes_in(
        &self,
        tx: &LockedTx,
        params: &AssignParams,
    ) -> Result<Vec<HomeLoss>, PgJobQueueError> {
        let now = kept_clock(tx).await?;
        let mut by_project: BTreeMap<ProjectId, Vec<(Candidate, ClaimCandidate)>> = BTreeMap::new();
        for (candidate, claim) in candidates_in(tx, params).await? {
            if candidate.home.is_none() || !candidate.past_grace {
                continue;
            }
            if let Some(project) = candidate.project.clone() {
                by_project
                    .entry(project)
                    .or_default()
                    .push((candidate, claim));
            }
        }
        let mut losses = Vec::new();
        for (project, read) in by_project {
            let settings = self.priority.get(&project).cloned().unwrap_or_default();
            let ranked = project_ranked(tx, &project, read, &settings, now).await?;
            let runners = live_runners_in(tx, params, &project).await?;
            losses.extend(assignment::lost_homes(&ranked, &runners));
        }
        Ok(losses)
    }

    /// Clears the stamps of the bound jobs `jobs` in the open transaction, so their wait for a
    /// home starts afresh: the failover plan's `home_waits`, which the engine writer applies.
    pub(crate) async fn restart_home_waits_in(
        tx: &LockedTx,
        jobs: &[JobId],
    ) -> Result<(), PgJobQueueError> {
        unstamp_in(tx, jobs).await
    }
}

#[cfg(feature = "pg-tests")]
impl PgJobQueue {
    /// What the assigner's lock-free probe answers under `settings`, for the parity tests.
    #[doc(hidden)]
    pub async fn assign_probe(&self, settings: &AssignSettings) -> Result<bool, PgJobQueueError> {
        let params = AssignParams::new(settings)?;
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        let row = object
            .query_one(sql::ANY_TO_ASSIGN, &params.selection())
            .await
            .map_err(pg)?;
        get(&row, 0)
    }

    /// The assigner's candidates under `settings`, each with whether it is stale, read in a
    /// locked transaction that is rolled back, for the parity tests.
    #[doc(hidden)]
    pub async fn assign_candidates(
        &self,
        settings: &AssignSettings,
    ) -> Result<Vec<(JobId, bool)>, PgJobQueueError> {
        let params = AssignParams::new(settings)?;
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let candidates = candidates_in(&tx, &params).await;
        tx.rollback().await?;
        Ok(candidates?
            .into_iter()
            .map(|(candidate, _)| (candidate.job.id, candidate.stale))
            .collect())
    }

    /// The assigner's candidates under `settings` as the pass gives them to
    /// [`assignment::decide`], its home included, read in a locked transaction that is rolled
    /// back, for the parity tests.
    #[doc(hidden)]
    pub async fn assign_candidate_rows(
        &self,
        settings: &AssignSettings,
    ) -> Result<Vec<Candidate>, PgJobQueueError> {
        let params = AssignParams::new(settings)?;
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let candidates = candidates_in(&tx, &params).await;
        tx.rollback().await?;
        Ok(candidates?
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect())
    }
}

#[cfg(feature = "pg-tests")]
impl PgJobQueue {
    /// The stamped jobs the assigner's sweep gives under `settings`, each with whether its run has
    /// no standing home, read in a locked transaction that is rolled back, for the parity tests.
    #[doc(hidden)]
    pub async fn assign_sweep_targets(
        &self,
        settings: &AssignSettings,
    ) -> Result<Vec<(JobId, bool)>, PgJobQueueError> {
        let params = AssignParams::new(settings)?;
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let targets = sweep_targets_in(&tx, &params).await;
        tx.rollback().await?;
        Ok(targets?
            .into_iter()
            .map(|target| (target.job, target.home.is_none()))
            .collect())
    }
}

impl PgJobQueue {
    /// [`JobQueue::complete`], appending the records of `facts` with `PgFacts::append_in` in the
    /// same locked transaction, as the facts of the act the job took.
    ///
    /// The append is the body's last statement: after `end_leased_in` and `continue_in` and
    /// every row lock they take, and immediately before the transaction's finish, whose first
    /// call that takes the job log's head appends the interaction changes, with no other lock
    /// between them (`docs/architecture/job-log.md`, "The `append_in` contract", rule 3). A stale
    /// fence is refused inside `end_leased_in`, before the append, and the transaction rolls back
    /// with nothing stored. An empty `facts` sends no facts statement and takes no `facts_head`
    /// lock. A completion that does not commit stores none of its facts.
    pub async fn complete_with_facts(
        &self,
        fence: Fence,
        outcome: LoggedOutcome,
        usage: Value,
        successors: Successors,
        continue_for: Option<ContinueFor>,
        facts: &[Export],
    ) -> Result<Fenced<(Completed, FactsAppended)>, PgJobQueueError> {
        let completed = self
            .locked(async |tx| {
                let ended =
                    Self::end_leased_in(tx, &fence, outcome, &usage, successors, continue_for)
                        .await?;
                let completed = self.continue_in(tx, ended, &[]).await?;
                let appended = append_facts_in(tx, facts).await?;
                Ok((completed, appended))
            })
            .await;
        stale_as_value(completed)
    }

    /// [`JobQueue::fail`], appending the records that `facts` builds with `PgFacts::append_in` in
    /// the same locked transaction, as the facts of the act the failed attempt took and of the
    /// failure itself.
    ///
    /// The order is `fail_in`, with its row locks and its withdrawal of the attempt's
    /// assumptions; then a read of the transaction's kept clock, which reads a setting and takes
    /// no lock; then `facts`, given the [`FailedAttempt`], with no I/O; then the append, the
    /// body's last statement, immediately before the transaction's finish, whose first call that
    /// takes the job log's head appends the interaction changes, with no other lock between them.
    /// [`FailedAttempt::at`] is that kept clock, the reading `fail_in` stamps the retry's
    /// `not_before` and the job log's end of the attempt with. A stale fence, which `fail_in`
    /// answers as [`Fenced::Stale`], never calls `facts` and appends nothing, and an empty list
    /// sends nothing. A failure that does not commit stores none of its facts.
    pub async fn fail_with_facts(
        &self,
        fence: Fence,
        failure: AttemptFailure,
        usage: Value,
        retries: Retries,
        facts: impl FnOnce(&FailedAttempt) -> Vec<Export> + Send,
    ) -> Result<Fenced<(RetryDecision, FactsAppended)>, PgJobQueueError> {
        self.locked(async |tx| {
            match Self::fail_counted_in(tx, &fence, failure, &usage, |_| retries, None).await? {
                Fenced::Accepted((decision, attempt)) => {
                    let at = Self::clock_in(tx).await?;
                    let built = facts(&FailedAttempt {
                        decision,
                        attempt,
                        at,
                    });
                    let appended = append_facts_in(tx, &built).await?;
                    Ok(Fenced::Accepted((decision, appended)))
                }
                Fenced::Stale => Ok(Fenced::Stale),
            }
        })
        .await
    }
}

/// What [`PgJobQueue::fail_with_facts`] gives the builder of a failure's facts, read in its
/// locked transaction after the fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailedAttempt {
    /// The queue's retry decision for the failed attempt.
    pub decision: RetryDecision,
    /// The failed attempt's number, counting from 1: the job's counted attempts before the fail,
    /// plus one.
    pub attempt: u32,
    /// The failing transaction's kept plane clock, the reading taken after its lock was granted.
    pub at: SystemTime,
}

/// The first of an accepted pair, leaving out what its facts append did.
fn first<T, U>(fenced: Fenced<(T, U)>) -> Fenced<T> {
    match fenced {
        Fenced::Accepted((value, _)) => Fenced::Accepted(value),
        Fenced::Stale => Fenced::Stale,
    }
}

/// Appends `facts` in the locked transaction `tx`, with nothing sent for an empty list.
async fn append_facts_in(
    tx: &LockedTx,
    facts: &[Export],
) -> Result<FactsAppended, PgJobQueueError> {
    if facts.is_empty() {
        return Ok(FactsAppended::default());
    }
    Ok(PgFacts::append_in(tx.client(), facts).await?)
}

/// `result`, of a fenced write that has been rolled back if it failed, with the refusal of a stale
/// fence as a value.
fn stale_as_value<T>(result: Result<T, PgJobQueueError>) -> Result<Fenced<T>, PgJobQueueError> {
    match result {
        Ok(done) => Ok(Fenced::Accepted(done)),
        Err(PgJobQueueError::Refused(JobRefusal::Stale)) => Ok(Fenced::Stale),
        Err(error) => Err(error),
    }
}

impl JobQueue for PgJobQueue {
    type Error = PgJobQueueError;

    async fn insert(
        &self,
        jobs: Vec<impl Into<RecordedJob> + Send>,
        edges: Vec<NewEdge>,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        let jobs = uncharged(jobs);
        self.locked(async |tx| insert_in(tx, jobs, edges).await)
            .await
    }

    async fn coalesce(
        &self,
        job: impl Into<RecordedJob> + Send,
    ) -> Result<Coalesced, PgJobQueueError> {
        let job: RecordedJob = job.into();
        if job.job.coalesce_key.is_none() {
            return Err(PgJobQueueError::NoCoalesceKey(job.job.kind));
        }
        self.locked(async |tx| Self::coalesce_in(tx, job).await)
            .await
    }

    async fn link(&self, edge: Edge) -> Result<(), PgJobQueueError> {
        let blocked = job_key(&edge.blocked)?;
        let blocker = job_key(&edge.blocker)?;
        self.locked(async |tx| link_in(tx, blocked, blocker, edge.reason).await)
            .await
    }

    async fn unlink(&self, blocked: JobId, blocker: JobId) -> Result<(), PgJobQueueError> {
        let blocked = job_key(&blocked)?;
        let blocker = job_key(&blocker)?;
        self.locked(async |tx| {
            let removed = tx.execute(sql::DELETE_EDGE, &[&blocked, &blocker]).await?;
            let freed = refresh_open_since_in(tx, &[blocked]).await?;
            // An edge that was not there held nothing back.
            if removed > 0 {
                tx.interactions_freed(freed);
            }
            Ok(())
        })
        .await
    }

    /// Takes as the trait says. A take for a runner first locks the runner's row `FOR SHARE`,
    /// after the queue's lock, and takes nothing, giving an empty list, for a revoked runner, as
    /// [`PgJobQueue::take_unless_revoked`] does.
    async fn take(
        &self,
        filter: TakeFilter,
        holder: Holder,
        lease: Duration,
    ) -> Result<Vec<Taken>, PgJobQueueError> {
        Ok(self
            .take_unless_revoked(filter, holder, lease)
            .await?
            .unwrap_or_default())
    }

    async fn complete(
        &self,
        fence: Fence,
        outcome: LoggedOutcome,
        usage: Value,
        successors: Successors,
        continue_for: Option<ContinueFor>,
    ) -> Result<Fenced<Completed>, PgJobQueueError> {
        let completed = self
            .complete_with_facts(fence, outcome, usage, successors, continue_for, &[])
            .await?;
        Ok(first(completed))
    }

    async fn fail(
        &self,
        fence: Fence,
        outcome: impl Into<AttemptFailure> + Send,
        usage: Value,
        retries: Retries,
    ) -> Result<Fenced<RetryDecision>, PgJobQueueError> {
        let failed = self
            .fail_with_facts(fence, outcome.into(), usage, retries, |_| Vec::new())
            .await?;
        Ok(first(failed))
    }

    async fn suspend(
        &self,
        fence: Fence,
        usage: Value,
        checkpoint: Option<CheckpointRef>,
    ) -> Result<Fenced<SuspendedJob>, PgJobQueueError> {
        let suspended = self
            .locked(async |tx| {
                let suspended = Self::suspend_in(tx, &fence, &usage).await?;
                if let Some(checkpoint) = &checkpoint {
                    Self::save_checkpoint_in(tx, &suspended.job, &fence.attempt, checkpoint)
                        .await?;
                }
                Ok(suspended)
            })
            .await;
        stale_as_value(suspended)
    }

    async fn answer(
        &self,
        interaction: InteractionId,
        answer: Answer,
    ) -> Result<Answered<EndedInteraction>, PgJobQueueError> {
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let answered = Self::answer_in(
            &tx,
            &interaction,
            answer,
            InteractionEnding::Answered,
            Vec::new(),
            Vec::new(),
        );
        match answered.await {
            Ok(Answered::Accepted(wait)) => tx.finish(Ok(Answered::Accepted(wait.ended))).await,
            // Nothing written: rolled back, so a refused answer wakes no one.
            Ok(Answered::Refused(refusal)) => {
                tx.rollback().await?;
                Ok(Answered::Refused(refusal))
            }
            Err(error) => tx.finish(Err(error)).await,
        }
    }

    async fn renew(
        &self,
        fences: Vec<Fence>,
        lease: Duration,
    ) -> Result<Vec<Fence>, PgJobQueueError> {
        let (attempts, epochs) = fence_arrays(&fences);
        let mut renewed = HashSet::new();
        if !attempts.is_empty() {
            let client = self.single().await?;
            let statement = client.prepare_cached(sql::RENEW).await.map_err(pg)?;
            let rows = client
                .autocommit(client.query(&statement, &[&attempts, &epochs, &seconds(lease)]))
                .await
                .map_err(pg)?;
            renewed = renewed_fences(&rows)?;
        }
        Ok(unrenewed(fences, &renewed))
    }

    async fn take_offered(
        &self,
        job: JobId,
        holder: Holder,
        lease: Duration,
        retries: RetrySettings,
    ) -> Result<OfferTake, PgJobQueueError> {
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        match self
            .take_offered_in(&tx, &job, &holder, lease, &retries)
            .await
        {
            Ok(taken) if matches!(taken.take, OfferTake::Granted(_)) => {
                tx.finish(Ok(taken.take)).await
            }
            // Nothing granted: rolled back, so a deleted `capacity` job comes back.
            Ok(taken) => {
                tx.rollback().await?;
                Ok(taken.take)
            }
            Err(error) => tx.finish(Err(error)).await,
        }
    }

    async fn renew_held(
        &self,
        holder: Holder,
        fences: Vec<JobFence>,
        lease: Duration,
    ) -> Result<HeldRenewal, PgJobQueueError> {
        let holder = rows::holder_text(&holder)?;
        let keyed: Vec<Option<(i64, String, i64)>> = fences
            .iter()
            .map(|fenced| {
                let key = job_key(&fenced.job).ok()?;
                let epoch = i64::try_from(fenced.fence.lease_epoch.0).ok()?;
                Some((key, fenced.fence.attempt.0.clone(), epoch))
            })
            .collect();
        let mut jobs = Vec::new();
        let mut attempts = Vec::new();
        let mut epochs = Vec::new();
        for (key, attempt, epoch) in keyed.iter().flatten() {
            jobs.push(*key);
            attempts.push(attempt.clone());
            epochs.push(*epoch);
        }
        let client = self.single().await?;
        let statement = client.prepare_cached(sql::RENEW_HELD).await.map_err(pg)?;
        let rows = client
            .autocommit(client.query(
                &statement,
                &[&jobs, &attempts, &epochs, &seconds(lease), &holder],
            ))
            .await
            .map_err(pg)?;
        let mut renewed = HashMap::new();
        let mut held = Vec::new();
        let mut plane_time = None;
        for row in &rows {
            let what: String = get(row, 0)?;
            let expires: SystemTime = get(row, 4)?;
            if what == "clock" {
                plane_time = Some(expires);
                continue;
            }
            let key: i64 = get(row, 1)?;
            let attempt: String = get(row, 2)?;
            let epoch: i64 = get(row, 3)?;
            if what == "renewed" {
                renewed.insert((key, attempt, epoch), expires);
            } else {
                held.push((
                    key,
                    JobFence {
                        job: job_id(key),
                        fence: Fence {
                            attempt: AttemptId(attempt),
                            lease_epoch: LeaseEpoch(from_bigint(epoch, "lease_epoch")?),
                        },
                    },
                ));
            }
        }
        held.sort_by_key(|(key, _)| *key);
        Ok(HeldRenewal {
            leases: keyed
                .iter()
                .map(|fence| fence.as_ref().and_then(|fence| renewed.get(fence).copied()))
                .collect(),
            held: held.into_iter().map(|(_, fence)| fence).collect(),
            plane_time: plane_time
                .ok_or_else(|| PgJobQueueError::OutOfRange("a renewal read no clock".to_owned()))?,
        })
    }

    async fn expire(&self, retries: RetrySettings) -> Result<Vec<Expired>, PgJobQueueError> {
        {
            let client = self.single().await?;
            let row = client.query_one(sql::ANY_EXPIRED, &[]).await.map_err(pg)?;
            if !get::<bool>(&row, 0)? {
                return Ok(Vec::new());
            }
        }
        let (kinds, maxima, default) = overrides(&retries)?;
        let rows = self
            .locked(async |tx| {
                let rows = tx.query(sql::EXPIRE, &[&kinds, &maxima, &default]).await?;
                let lapsed = rows
                    .iter()
                    .map(|row| get::<String>(row, 2))
                    .collect::<Result<Vec<_>, _>>()?;
                Self::withdraw_assumptions_in(tx, &lapsed, LEASE_LAPSED).await?;
                Ok(rows)
            })
            .await?;
        rows.iter()
            .map(|row| {
                let exhausted: bool = get(row, 1)?;
                Ok(Expired {
                    job: job_id(get(row, 0)?),
                    expiry: if exhausted {
                        Expiry::Exhausted
                    } else {
                        Expiry::Reopened
                    },
                })
            })
            .collect()
    }

    async fn delete(
        &self,
        jobs: Vec<JobId>,
        rule: EndingRule,
    ) -> Result<Vec<EndedInteraction>, PgJobQueueError> {
        let keys = jobs.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
        self.locked(async |tx| {
            let deleted = delete_in(tx, &keys, &[], Named::ByExtent, Some(&rule)).await?;
            Ok(deleted.ended)
        })
        .await
    }

    async fn log_attempt(&self, record: AttemptRecord) -> Result<(), PgJobQueueError> {
        let job = job_key(&record.job)?;
        let issue = record
            .issue
            .as_ref()
            .map(|issue| to_bigint(issue.0, "issue"))
            .transpose()?;
        let epoch = to_bigint(record.lease_epoch.0, "lease_epoch")?;
        let executor = rows::holder_text(&record.executor)?;
        let usage = json_text(&record.usage);
        self.locked(async |tx| {
            tx.execute(
                sql::LOG_RECORD,
                &[
                    &job,
                    &record.project.as_ref().map(|project| project.0.clone()),
                    &issue,
                    &rows::kind_name(record.kind)?,
                    &record.attempt.0,
                    &epoch,
                    &executor,
                    &record.started_at,
                    &record.ended_at,
                    &record.outcome.as_str(),
                    &usage,
                ],
            )
            .await?;
            Ok(())
        })
        .await
    }

    async fn assign(&self, settings: AssignSettings) -> Result<Assigned, PgJobQueueError> {
        let params = AssignParams::new(&settings)?;
        {
            let client = self.single().await?;
            let statement = client
                .prepare_cached(sql::ANY_TO_ASSIGN)
                .await
                .map_err(pg)?;
            let row = client
                .query_one(&statement, &params.selection())
                .await
                .map_err(pg)?;
            if !get::<bool>(&row, 0)? {
                return Ok(Assigned::default());
            }
        }
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        match assign_in(&tx, &params, &self.priority).await {
            // Nothing decided: rolled back, so the pass sends no notification and wakes no one.
            Ok(assigned) if assigned.is_empty() => {
                tx.rollback().await?;
                Ok(assigned)
            }
            result => tx.finish(result).await,
        }
    }
}

/// The reads of `select` on the snapshot's connection `client`.
async fn read_jobs(
    client: &LimitedClient,
    select: &JobSelect,
) -> Result<ListedJobs, PgJobQueueError> {
    match select {
        JobSelect::Project(project) => {
            let head = client
                .query_one(
                    &client.prepare_cached(sql::JOBS_PROJECT).await.map_err(pg)?,
                    &[&project.0],
                )
                .await
                .map_err(pg)?;
            let now: SystemTime = get(&head, 0)?;
            let known: bool = get(&head, 1)?;
            let tracker_repository: String = get(&head, 2)?;
            if !known {
                return Ok(ListedJobs {
                    known,
                    now,
                    rows: Vec::new(),
                });
            }
            let statement = client
                .prepare_cached(sql::JOBS_OF_PROJECT)
                .await
                .map_err(pg)?;
            let rows = client
                .query(&statement, &[&project.0])
                .await
                .map_err(pg)?
                .iter()
                .map(|row| rows::listed_job(row, tracker_repository.clone()))
                .collect::<Result<_, _>>()?;
            Ok(ListedJobs { known, now, rows })
        }
        JobSelect::One(id) => {
            let statement = client.prepare_cached(sql::JOB_ONE).await.map_err(pg)?;
            let row = client.query_opt(&statement, &[id]).await.map_err(pg)?;
            let Some(row) = row else {
                return Ok(ListedJobs {
                    known: true,
                    now: SystemTime::UNIX_EPOCH,
                    rows: Vec::new(),
                });
            };
            let tracker_repository: String = get(&row, rows::LISTED_JOB_COLUMNS)?;
            let now: SystemTime = get(&row, rows::LISTED_JOB_COLUMNS + 1)?;
            Ok(ListedJobs {
                known: true,
                now,
                rows: vec![rows::listed_job(&row, tracker_repository)?],
            })
        }
    }
}

/// The open interaction jobs of `project`, of the stored kind name `kind` or of every kind, that
/// assign `login` or whomever they assign, on the snapshot's connection `client`.
async fn read_interactions(
    client: &LimitedClient,
    project: &ProjectId,
    kind: Option<&str>,
    login: Option<&str>,
) -> Result<ListedInteractions, PgJobQueueError> {
    let head = client
        .query_one(
            &client.prepare_cached(sql::JOBS_PROJECT).await.map_err(pg)?,
            &[&project.0],
        )
        .await
        .map_err(pg)?;
    let now: SystemTime = get(&head, 0)?;
    let known: bool = get(&head, 1)?;
    let tracker_repository: String = get(&head, 2)?;
    if !known {
        return Ok(ListedInteractions {
            known,
            now,
            rows: Vec::new(),
        });
    }
    let statement = client
        .prepare_cached(sql::INTERACTIONS_OF_PROJECT)
        .await
        .map_err(pg)?;
    let rows = client
        .query(&statement, &[&project.0, &kind, &login])
        .await
        .map_err(pg)?
        .iter()
        .map(|row| {
            Ok(ListedInteraction {
                listed: rows::listed_job(row, tracker_repository.clone())?,
                record: rows::interaction(row, rows::LISTED_JOB_COLUMNS)?,
            })
        })
        .collect::<Result<_, PgJobQueueError>>()?;
    Ok(ListedInteractions { known, now, rows })
}

/// What the runners of `project` last reported of their accounts, on the snapshot's connection
/// `client`, each runner live within `liveness`.
async fn read_budget(
    client: &LimitedClient,
    project: &ProjectId,
    liveness: Duration,
) -> Result<ListedBudget, PgJobQueueError> {
    let statement = client
        .prepare_cached(sql::BUDGET_OF_PROJECT)
        .await
        .map_err(pg)?;
    let found = client
        .query(&statement, &[&project.0, &seconds(liveness)])
        .await
        .map_err(pg)?;
    let head = found
        .first()
        .ok_or_else(|| PgJobQueueError::OutOfRange("a budget read with no row".to_owned()))?;
    let mut listed = ListedBudget {
        known: get(head, 1)?,
        now: get(head, 0)?,
        rows: Vec::new(),
    };
    // A runner's rows are adjacent, one per limit, or one with no limit name.
    for row in &found {
        let Some(runner) = get::<Option<String>>(row, 2)?.map(RunnerId) else {
            continue;
        };
        if listed.rows.last().is_none_or(|last| last.runner != runner) {
            let (harnesses, _, _) = rows::capabilities(&get::<String>(row, 4)?);
            listed.rows.push(BudgetRow {
                runner,
                account: get(row, 3)?,
                harnesses: harnesses.into_iter().map(|harness| harness.id).collect(),
                live: get(row, 5)?,
                last_seen: get(row, 6)?,
                throttled: get(row, 7)?,
                throttled_until: get(row, 8)?,
                limits: Vec::new(),
            });
        }
        if let (Some(last), Some(name)) = (listed.rows.last_mut(), get(row, 9)?) {
            last.limits.push(BudgetLimit {
                name,
                used_percent: get(row, 10)?,
                resets_at: get(row, 11)?,
                reset: get(row, 12)?,
                observed_at: get(row, 13)?,
            });
        }
    }
    Ok(listed)
}

/// The stage runs `query` names on the snapshot's connection `client`.
async fn read_stage_runs(
    client: &LimitedClient,
    query: &RunQuery,
) -> Result<ListedRuns, PgJobQueueError> {
    let head = client
        .query_one(
            &client.prepare_cached(sql::JOBS_PROJECT).await.map_err(pg)?,
            &[&query.project.0],
        )
        .await
        .map_err(pg)?;
    let known: bool = get(&head, 1)?;
    if !known {
        return Ok(ListedRuns {
            known,
            rows: Vec::new(),
            more: false,
        });
    }
    let kinds = query
        .kinds
        .iter()
        .map(|kind| rows::kind_name(Kind::Job(*kind)).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?;
    let item = query
        .item
        .as_ref()
        .map(|item| to_bigint(item.0, "item"))
        .transpose()?;
    let ended_after = query.ended_after.map(crate::item_dag::micros);
    let (after_started, after_attempt) = match &query.after {
        Some(cursor) => (Some(cursor.started_at), Some(cursor.attempt.clone())),
        None => (None, None),
    };
    let limit = i64::try_from(query.limit.saturating_add(1)).unwrap_or(i64::MAX);
    let statement = client.prepare_cached(sql::STAGE_RUNS).await.map_err(pg)?;
    let found = client
        .query(
            &statement,
            &[
                &query.project.0,
                &kinds,
                &item,
                &query.running,
                &ended_after,
                &after_started,
                &after_attempt,
                &limit,
            ],
        )
        .await
        .map_err(pg)?;
    let mut rows = found
        .iter()
        .map(rows::run_row)
        .collect::<Result<Vec<_>, _>>()?;
    let more = rows.len() > query.limit;
    rows.truncate(query.limit);
    Ok(ListedRuns { known, rows, more })
}

/// The directive read of `query` on the snapshot's connection `client`, the stride schedule
/// laid over the base of `settings`.
async fn read_directives(
    client: &LimitedClient,
    query: &DirectiveQuery,
    settings: &PrioritySettings,
) -> Result<ListedDirectives, PgJobQueueError> {
    let project = &query.project;
    let head = client
        .query_one(
            &client.prepare_cached(sql::JOBS_PROJECT).await.map_err(pg)?,
            &[&project.0],
        )
        .await
        .map_err(pg)?;
    let now: SystemTime = get(&head, 0)?;
    let known: bool = get(&head, 1)?;
    let tracker_repository: String = get(&head, 2)?;
    if !known {
        return Ok(ListedDirectives {
            known,
            now,
            rows: Vec::new(),
            share: settings.share_state(),
            guard: settings.phase2_guard,
        });
    }
    let holder = query.holder.as_ref().map(rows::holder_text).transpose()?;
    let (phase_two, implement) = claim_kinds()?;
    let statement = client
        .prepare_cached(sql::DIRECTIVES_OF_PROJECT)
        .await
        .map_err(pg)?;
    let rows = client
        .query(&statement, &[&project.0, &holder, &phase_two, &implement])
        .await
        .map_err(pg)?
        .iter()
        .map(|row| rows::directive_row(row, tracker_repository.clone()))
        .collect::<Result<Vec<_>, _>>()?;
    let stored = client
        .query(
            &client
                .prepare_cached(sql::LOAD_PRIORITY_SHARE)
                .await
                .map_err(pg)?,
            &[&project.0],
        )
        .await
        .map_err(pg)?;
    Ok(ListedDirectives {
        known,
        now,
        rows,
        share: rows::share_over(&settings.share_state(), &stored)?,
        guard: settings.phase2_guard,
    })
}

impl JobReads for PgJobQueue {
    async fn jobs(&self, select: &JobSelect) -> Result<ListedJobs, PgJobQueueError> {
        let snapshot = self.begin_snapshot().await?;
        let result = read_jobs(snapshot.client(), select).await;
        snapshot.end(result).await
    }

    async fn budget(
        &self,
        project: &ProjectId,
        liveness: Duration,
    ) -> Result<ListedBudget, PgJobQueueError> {
        let snapshot = self.begin_snapshot().await?;
        let result = read_budget(snapshot.client(), project, liveness).await;
        snapshot.end(result).await
    }

    async fn stage_runs(&self, query: &RunQuery) -> Result<ListedRuns, PgJobQueueError> {
        let snapshot = self.begin_snapshot().await?;
        let result = read_stage_runs(snapshot.client(), query).await;
        snapshot.end(result).await
    }

    async fn directives(
        &self,
        query: &DirectiveQuery,
    ) -> Result<ListedDirectives, PgJobQueueError> {
        let settings = self.settings_of(&query.project);
        let snapshot = self.begin_snapshot().await?;
        let result = read_directives(snapshot.client(), query, &settings).await;
        snapshot.end(result).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mintswarm_domain::ids::JobId;

    use super::{DELAY_MAX, JobRefusal, PgJobQueueError, TxFailure, seconds};

    #[test]
    fn delays_are_clamped() {
        assert_eq!(seconds(Duration::from_millis(50)), 0.05);
        assert_eq!(seconds(Duration::MAX), DELAY_MAX.as_secs_f64());
    }

    #[test]
    fn a_refusal_keeps_the_session_and_is_not_retried() {
        let error = PgJobQueueError::Refused(JobRefusal::Gone(JobId("7".to_owned())));
        assert!(error.keeps_session());
        assert!(!error.is_retryable());
    }
}
