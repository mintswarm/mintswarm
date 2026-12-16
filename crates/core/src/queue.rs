//! The plane's job queue in Postgres: [`PgJobQueue`], the [`JobQueue`] store of the live-only
//! job DAG in `mintswarm.work_items`, `mintswarm.jobs` and `mintswarm.job_blocks`, with the
//! attempt log in `mintswarm.job_attempts` beside it (design §5 and §6 of #753).
//!
//! - **One lock.** Every primitive that writes work items, jobs or edges runs as one READ
//!   COMMITTED transaction. After its prologue (`BEGIN` and the local lock wait and idle limit),
//!   its first statement that reads or writes takes `pg_advisory_xact_lock` on
//!   [`JOB_QUEUE_LOCK_KEY`], and commit or rollback releases it. `log_attempt` takes it too.
//!   `renew` is the one exception: a single statement without the lock, fenced by attempt,
//!   epoch and an unexpired lease, which a grant under the lock makes match nothing.
//! - **One clock.** The Postgres clock is the only clock for leases, retry backoff and the open
//!   list. Every stamp of `lease_granted_at`, `lease_expires_at`, `not_before`, `open_since`,
//!   `assigned_at` and `last_seen`, and every comparison with them, is computed in SQL; the store
//!   binds only durations. A locking transaction reads `statement_timestamp()` once, in the
//!   statement right after the lock, keeps it as the transaction-local setting `mintswarm.clock`,
//!   in microseconds since the Unix epoch so that it reads back exactly whatever the session's
//!   `TimeZone` and `DateStyle`, and stamps and compares with that one instant, so a wait for the
//!   lock neither shortens a lease nor back-dates a stamp, as `now()`, the transaction's start,
//!   would. The lock-free `renew` and expiry probe read `statement_timestamp()`.
//!   [`PgJobQueue::plane_time`] reads `now()` in a statement on its own, the same clock, the source
//!   of `HeartbeatAck.plane_time`. Attempt ids are minted by Postgres in the grant.
//! - **One notification.** Every locking transaction sends `NOTIFY msw_jobs` before it commits,
//!   so listeners wake once the change is visible. An assigner pass that decides nothing rolls
//!   back instead, so it wakes no one.
//! - **Presence without the lock.** The runner presence writes and reads (`presence.rs`) are
//!   single statements on registered runners' rows that take no lock, since presence is not
//!   queue state. They stamp
//!   `last_seen` with `statement_timestamp()`, and notify `msw_jobs` only when an input of `fits`
//!   changed or the runner was not live before.
//!
//! - **Lock-free reads.** [`JobReads`] serves the Control API's job and stage-run reads. Each
//!   call runs in one [`Snapshot`], a read-only snapshot that takes no lock, so it sees one
//!   committed state of the queue and the attempt log. It stamps nothing and decides nothing:
//!   the reader applies the queue's own rules, [`Job::ready`] among them, to what it read.
//!   [`JobReads::directives`] reads, in one snapshot, what the directive read of design #577,
//!   §5, judges: the project's open and failed work-item runner jobs and the jobs a console
//!   session leases, with their edges and claim-order columns and the project's stored stride
//!   schedule.
//!
//! [`JobQueue`]: mintswarm_proto::job::queue::JobQueue

mod locked;
mod postgres;
mod presence;
mod rows;
mod sql;

use std::future::Future;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::item_dag::pull::PullPhase;
use mintswarm_domain::priority::ShareState;
use mintswarm_proto::job::queue::{Holder, Job, OfferTake};
use mintswarm_proto::job::v1::JobKind;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

pub(crate) use locked::{LockBounds, LockedTx, Snapshot, TxError, TxFailure};
pub use postgres::{PgJobQueue, PgJobQueueError};
pub use presence::{PresenceWritten, StoredPresence};
pub(crate) use rows::{capabilities_json, holder_text};
pub(crate) use sql::tracker_repository;

/// The transaction-level advisory lock of the job queue: `b"mswmjobq"`, distinct from the
/// leader, migration and watch-log locks.
pub const JOB_QUEUE_LOCK_KEY: i64 = 0x6d73_776d_6a6f_6271;

/// How long a locking transaction waits for [`JOB_QUEUE_LOCK_KEY`] before it fails with
/// [`PgJobQueueError::Lock`].
pub const LOCK_WAIT_DEFAULT: Duration = Duration::from_secs(10);

/// How long a transaction may sit idle between statements before the server ends its session.
pub const LOCK_IDLE_DEFAULT: Duration = Duration::from_secs(5);

/// The longest delay the store writes: a longer retry backoff or start delay is written as this,
/// about 31,700 years, within the range of a Postgres timestamp.
pub const DELAY_MAX: Duration = Duration::from_secs(1_000_000_000_000);

/// Which live jobs a [`JobReads::jobs`] call reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobSelect {
    /// Every live job of the project, whether through its work item or its own scope; a
    /// plane-wide job has no project and is never among them.
    Project(ProjectId),
    /// The job of this `jobs.id`, of any project or plane-wide.
    One(i64),
}

/// The live jobs a [`JobReads::jobs`] call read, in one snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedJobs {
    /// Whether the project of a [`JobSelect::Project`] read exists; always true for a
    /// [`JobSelect::One`] read.
    pub known: bool,
    /// The snapshot's Postgres clock, `statement_timestamp()`, which readiness is judged on;
    /// the Unix epoch for a [`JobSelect::One`] read that found no job, which nothing is judged
    /// on.
    pub now: SystemTime,
    /// The jobs, in no particular order.
    pub rows: Vec<ListedJob>,
}

/// A live job with what the Control API serves beside its row.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedJob {
    /// The job, as its row holds it.
    pub job: Job,
    /// Its project: its work item's, or its own; `None` for a plane-wide job.
    pub project: Option<ProjectId>,
    /// Its number: its work item's issue, or its own `jobs.issue` (a pull request's number for
    /// a `reconcile_pull` job); `None` when it has none.
    pub issue: Option<IssueNumber>,
    /// Whether its work item is paused; false for a job with none.
    pub paused: bool,
    /// The jobs that block it, in ascending order of id.
    pub blocked_by: Vec<JobId>,
    /// Its project's tracker repository, the decision tracker's locator in ASCII lower case;
    /// empty when there is none.
    pub tracker_repository: String,
    /// For a `reconcile_pull` job, the phase of the pull row its payload's repository and its
    /// number name, `None` while there is no such row; `None` for every other kind.
    pub pull_phase: Option<PullPhase>,
}

/// Where a page of stage runs starts: after the run with this start, in microseconds since the
/// Unix epoch, and attempt id, in the order newest start first, then attempt id in byte order
/// descending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCursor {
    /// The run's start, `lease_granted_at`, in microseconds since the Unix epoch.
    pub started_at: i64,
    /// The run's attempt id.
    pub attempt: String,
}

/// A page of a project's stage runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunQuery {
    /// The project.
    pub project: ProjectId,
    /// Only runs of this issue number.
    pub item: Option<IssueNumber>,
    /// Only runs of these stage kinds; never empty.
    pub kinds: Vec<JobKind>,
    /// `Some(true)` for running attempts only, `Some(false)` for ended ones only.
    pub running: Option<bool>,
    /// Only attempts that ended after this time; a running attempt has not ended, so it is
    /// left out.
    pub ended_after: Option<SystemTime>,
    /// The last run of the previous page; `None` for the first page.
    pub after: Option<RunCursor>,
    /// The most runs the page holds.
    pub limit: usize,
}

/// A page of stage runs a [`JobReads::stage_runs`] call read, in one snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedRuns {
    /// Whether the project exists.
    pub known: bool,
    /// The runs, newest start first.
    pub rows: Vec<RunRow>,
    /// Whether more runs follow the page.
    pub more: bool,
}

/// One attempt of a stage job: a leased stage job's current attempt, or an attempt-log row
/// with an attempt outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRow {
    /// The attempt.
    pub attempt: AttemptId,
    /// The attempt's job; it may be gone.
    pub job: JobId,
    /// The project.
    pub project: ProjectId,
    /// The work item's issue number, when the row records one.
    pub item: Option<IssueNumber>,
    /// The stage kind.
    pub kind: JobKind,
    /// Who held the lease.
    pub holder: Holder,
    /// When the lease was granted.
    pub started_at: SystemTime,
    /// When and how the attempt ended; `None` while it runs.
    pub ended: Option<(SystemTime, AttemptOutcomeKind)>,
}

/// Which jobs a [`JobReads::directives`] call reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectiveQuery {
    /// The project.
    pub project: ProjectId,
    /// The holder whose leased runner jobs are read beside the open and failed ones; `None`
    /// for none.
    pub holder: Option<Holder>,
}

/// A runner job a [`JobReads::directives`] call read, with what the offer rule and the claim
/// order read beside its listed columns.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectiveRow {
    /// The job with its listed columns.
    pub listed: ListedJob,
    /// Its `capacity` blocker, the lowest id when it has several; `None` when it has none.
    pub capacity: Option<JobId>,
    /// How many of its edges have another reason than `capacity`.
    pub other_edges: u64,
    /// When it became ready to enter phase 2, as stored; `None` until a pass stamped it.
    pub phase2_ready_at: Option<SystemTime>,
    /// Whether its work item has started its phase 2.
    pub item_started: bool,
    /// When its lease was granted; `None` while it is not leased.
    pub granted_at: Option<SystemTime>,
}

/// What a [`JobReads::directives`] call read, in one snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedDirectives {
    /// Whether the project exists.
    pub known: bool,
    /// The snapshot's Postgres clock, `statement_timestamp()`, which readiness is judged on.
    pub now: SystemTime,
    /// The project's work-item runner jobs that are open or failed, and those leased by the
    /// query's holder, in no particular order.
    pub rows: Vec<DirectiveRow>,
    /// The project's stride schedule: its stored passes over the base of its priority settings,
    /// not yet observed with the read's entries.
    pub share: ShareState,
    /// The project's phase-2 guard.
    pub guard: Duration,
}

/// What [`PgJobQueue::take_offered_in`] did, with the job's directive row after a grant or for a
/// lease the holder already held, and the transaction's kept clock.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OfferedTake {
    /// What the take did.
    pub(crate) take: OfferTake,
    /// The job after a grant, or as the holder holds it; `None` for a refusal.
    pub(crate) row: Option<DirectiveRow>,
    /// The kept clock of the transaction.
    pub(crate) now: SystemTime,
}

/// The key a Control API write's action record is replayed by: the caller's identity, the RPC's
/// full method name, the target job's id and the caller's request id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionKey<'a> {
    /// The caller's identity, the holder's text.
    pub(crate) identity: &'a str,
    /// The RPC's full method name.
    pub(crate) rpc: &'a str,
    /// The target job's id.
    pub(crate) target: &'a str,
    /// The caller's request id.
    pub(crate) request_id: &'a str,
}

/// The job queue's lock-free reads for the Control API: each call runs in one snapshot and
/// takes no lock.
pub trait JobReads: Send + Sync {
    /// The live jobs `select` names, with their blockers, pause flag, tracker repository and
    /// pull phase, and the snapshot's clock.
    fn jobs(
        &self,
        select: &JobSelect,
    ) -> impl Future<Output = Result<ListedJobs, PgJobQueueError>> + Send;

    /// A page of the project's stage runs under `query`, newest start first.
    fn stage_runs(
        &self,
        query: &RunQuery,
    ) -> impl Future<Output = Result<ListedRuns, PgJobQueueError>> + Send;

    /// The project's work-item runner jobs that are open or failed and those `query.holder`
    /// leases, with their edges and claim-order columns, and the project's stride schedule and
    /// phase-2 guard.
    fn directives(
        &self,
        query: &DirectiveQuery,
    ) -> impl Future<Output = Result<ListedDirectives, PgJobQueueError>> + Send;
}
