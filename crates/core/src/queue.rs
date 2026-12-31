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
//! - **One answer limit.** Every pooled call waits for each answer no longer than the lock wait
//!   and [`ANSWER_MARGIN`], whatever the server does: inside a locked transaction, inside the
//!   snapshot of a lock-free read, in the transaction of `renew_unless_revoked`, which also sets
//!   the lock wait, and for each single statement, the renewals, the probes of `expire` and
//!   `assign`, the read of when the next plane job is due and the presence calls included.
//!   `prune_attempts`, whose work grows with the data, waits [`LONG_ANSWER_LIMIT`]. A missing
//!   answer is [`PgJobQueueError::Unanswered`], and the connection is closed, as it is when a
//!   call is dropped while it waits. A commit with no answer, or a single write with none, may
//!   have happened ([`Unanswered::may_have_committed`]): the caller neither takes it for rolled
//!   back nor for done. The plane's start and its dedicated connections have no such limit yet
//!   (#2204).
//! - **One clock.** The Postgres clock is the only clock for leases, retry backoff and the open
//!   list. Every stamp of `lease_granted_at`, `lease_expires_at`, `not_before`, `open_since`,
//!   `assigned_at` and `last_seen`, and every comparison with them, is computed in SQL; the store
//!   binds only durations. A locking transaction reads `statement_timestamp()` once, in the
//!   statement right after the lock, keeps it as the transaction-local setting `mintswarm.clock`,
//!   in microseconds since the Unix epoch so that it reads back exactly whatever the session's
//!   `TimeZone` and `DateStyle`, and stamps and compares with that one instant, so a wait for the
//!   lock neither shortens a lease nor back-dates a stamp, as `now()`, the transaction's start,
//!   would. The lock-free `renew`, expiry probe and read of when the next plane job is due read
//!   `statement_timestamp()`.
//!   [`PgJobQueue::plane_time`] reads `now()` in a statement on its own, the same clock, the source
//!   of `HeartbeatAck.plane_time`. Attempt ids are minted by Postgres in the grant.
//! - **One notification.** A locking transaction sends `NOTIFY msw_jobs` before it commits, so
//!   listeners wake once the change is visible, and it does so also when it changed nothing. One
//!   commit sends none: that of a take that grants nothing, so a listener that takes on each
//!   notification never wakes itself. A locking transaction that rolls back wakes no one, whether
//!   its call fails or succeeds: for example an assigner pass that decides nothing, a stale
//!   `complete` or `suspend`, a refused `answer`, a `take_offered` that grants nothing, and a
//!   Control API call that answers a replay, finds its directive already held, refuses, or only
//!   reads a draft. Nothing is sent when a `not_before` passes either: the executor asks
//!   [`PgJobQueue::next_plane_due`], and the assigner and a waiting claim have their timers.
//! - **Records of interactions.** Every interaction job but a `capacity` one has a permanent
//!   record in `mintswarm.interactions`, written with the job by the one insert, and an outcome in
//!   `mintswarm.interaction_outcomes`, written by the one deletion (`interactions.rs`), so a record
//!   has an outcome exactly when its job is gone. Both writes plan the issue's one assignment job
//!   (`assignees.rs`) in the same transaction when the interaction assigns someone. A review
//!   request's record has no work item: it names its pull request's repository and number, and
//!   `review_requests.rs` reads the live ones of a pull request. A notice's record has no work
//!   item either: it names an issue, a pull request or neither, and keeps its key and recipients;
//!   `notices.rs` raises, acknowledges and clears notices in the caller's locked transaction.
//! - **Presence without the lock.** The runner presence writes and reads (`presence.rs`) are
//!   single statements on registered runners' rows that take no lock, since presence is not
//!   queue state. They stamp
//!   `last_seen` with `statement_timestamp()`, and notify `msw_jobs` only when an input of `fits`
//!   changed or the runner was not live before.
//! - **Runner directives.** `runner_directives.rs` issues a runner directive into
//!   `mintswarm.directives` in the caller's locked transaction, which also notifies
//!   `msw_directives`. The feed's `sent_at` stamp and a receipt's settle are lock-free single-row
//!   statements, as presence is, since a directive is not queue state either. Settled directives
//!   stay: the table is outside the live-only rule.
//!
//! - **Lock-free reads.** [`JobReads`] serves the Control API's job, budget, stage-run and
//!   directive reads. Each call runs in one [`Snapshot`], a read-only snapshot that takes no
//!   lock, so it sees one committed state of the queue and the attempt log. It stamps nothing
//!   and decides nothing: the reader applies the queue's own rules, [`Job::ready`] among them, to what it read.
//!   [`JobReads::budget`] reads the project's connected runners, the limits and throttles they
//!   reported and the clock in one statement, so every comparison with the clock is made in SQL
//!   on the one time the reader serves, by the rules the assigner pass uses.
//!   [`JobReads::directives`] reads, in one snapshot, what the directive read of design #577,
//!   §5, judges: the project's open and failed work-item runner jobs and the jobs a console
//!   session leases, with their edges and claim-order columns and the project's stored stride
//!   schedule.
//!
//! [`JobQueue`]: mintswarm_proto::job::queue::JobQueue

mod assignees;
mod body_rewrite;
#[cfg(all(test, feature = "pg-tests"))]
mod facts_test;
mod interactions;
#[cfg(all(test, feature = "pg-tests"))]
mod limited_test;
mod locked;
mod notices;
#[cfg(all(test, feature = "pg-tests"))]
mod notices_test;
mod postgres;
mod presence;
mod question_sets;
#[cfg(all(test, feature = "pg-tests"))]
mod question_sets_test;
mod review_requests;
mod rows;
mod runner_directives;
#[cfg(all(test, feature = "pg-tests"))]
mod runner_directives_test;
#[cfg(all(test, feature = "pg-tests"))]
mod single_test;
mod sql;
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(
        dead_code,
        reason = "only the tests call these operations until #1086 and #1253 land"
    )
)]
mod transaction;
#[cfg(all(test, feature = "pg-tests"))]
mod transaction_test;

use std::future::Future;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{
    AskId, AttemptId, IdentityId, InteractionId, IssueNumber, JobId, PrNumber, ProjectId, RunId,
    RunnerId,
};
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::interaction::notice::NoticeHeader;
use mintswarm_domain::item_dag::pull::PullPhase;
use mintswarm_domain::ownership::Client;
use mintswarm_domain::priority::ShareState;
use mintswarm_proto::job::queue::{Holder, Job, OfferTake};
use mintswarm_proto::job::v1::{InteractionKind, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::Value;

pub use crate::limited::Unanswered;
pub(crate) use crate::limited::{LimitedClient, StatementError};
pub(crate) use assignees::{Asked, SYNC_ASSIGNMENT, action, idle_payload};
pub(crate) use body_rewrite::{
    ISSUE_BODY_LIMIT, NEUTRALISE_BODY, Rewrite, body_digest, body_rewrite_job, body_rewrite_key,
};
pub(crate) use locked::{LockBounds, LockedTx, Snapshot, TxError, TxFailure, pg as tx_error};
pub use locked::{LockReport, LockWait};
pub use notices::{Cleared, NewNotice, OpenNotice, Raised};
pub(crate) use postgres::{ChargedJob, EndedJob};
pub use postgres::{FailedAttempt, JobRefusal, PgJobQueue, PgJobQueueError};
pub use presence::{PresenceWritten, StoredPresence};
pub(crate) use question_sets::{SetAsker, SetResult, refused as question_set_refused};
pub use review_requests::OpenReviewRequest;
pub(crate) use rows::{capabilities_json, holder_text};
pub use runner_directives::{RunnerDirectiveDelivery, RunnerReceiptSettled};
pub(crate) use sql::tracker_repository;
pub(crate) use transaction::{Attempts, HeldJob, ItemJobs};

/// The transaction-level advisory lock of the job queue: `b"mswmjobq"`, distinct from the
/// leader, migration and watch-log locks.
pub const JOB_QUEUE_LOCK_KEY: i64 = 0x6d73_776d_6a6f_6271;

/// How long a locking transaction waits for [`JOB_QUEUE_LOCK_KEY`] before it fails with
/// [`PgJobQueueError::Lock`].
pub const LOCK_WAIT_DEFAULT: Duration = Duration::from_secs(10);

/// How long a transaction may sit idle between statements before the server ends its session.
pub const LOCK_IDLE_DEFAULT: Duration = Duration::from_secs(5);

/// How much longer than its lock wait a locked transaction waits for each answer of the database,
/// the statement's own work included. The server's lock error therefore always comes first, and at
/// the defaults a call fails 30 s after the server went silent, before the executor gives up a job
/// it cannot renew.
pub const ANSWER_MARGIN: Duration = Duration::from_secs(20);

/// How long the job queue waits for the database's answer to a statement whose work grows with the
/// data, such as a prune: five minutes, or the answer limit of its lock wait when that is longer.
pub const LONG_ANSWER_LIMIT: Duration = Duration::from_secs(5 * 60);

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

impl ListedJob {
    /// Whether some job still blocks it.
    pub fn blocked(&self) -> bool {
        !self.blocked_by.is_empty()
    }
}

/// The open interaction jobs a [`PgJobQueue::interaction_jobs`] call read, in one snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedInteractions {
    /// Whether the project exists.
    pub known: bool,
    /// The snapshot's Postgres clock, `statement_timestamp()`.
    pub now: SystemTime,
    /// The interactions, in no particular order.
    pub rows: Vec<ListedInteraction>,
}

/// An open interaction job with its record.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedInteraction {
    /// The job.
    pub listed: ListedJob,
    /// Its record; `None` for a `capacity` job, which has none.
    pub record: Option<InteractionRecord>,
}

/// The permanent record of an interaction job, which outlives it.
#[derive(Clone, Debug, PartialEq)]
pub struct InteractionRecord {
    /// The interaction.
    pub id: InteractionId,
    /// Its project.
    pub project: ProjectId,
    /// Its work item's number, or the issue a notice names; `None` for one on a pull request
    /// alone and for a notice that names no issue.
    pub issue: Option<IssueNumber>,
    /// The repository of its pull request; set with `pull`.
    pub repository: Option<String>,
    /// Its pull request, when it has no work item; a notice names at most one of `issue` and
    /// `pull`, or neither.
    pub pull: Option<PrNumber>,
    /// Its kind.
    pub kind: InteractionKind,
    /// Its job, which may be gone.
    pub job: JobId,
    /// The run that waits or asked, if any.
    pub run: Option<RunId>,
    /// Its call in that run.
    pub call_path: Option<String>,
    /// The request it belongs to, which the interactions of one request share.
    pub ask: Option<AskId>,
    /// The question's id in that request, for an assumption.
    pub question: Option<String>,
    /// What the person is shown, by kind.
    pub subject: Value,
    /// The tracker logins it assigns.
    pub assigned_logins: Vec<String>,
    /// When its wait ends; `None` for no deadline.
    pub deadline_at: Option<SystemTime>,
    /// When it opened.
    pub opened_at: SystemTime,
    /// When an assumption could no longer be overruled; `None` while it can, and for every other
    /// kind.
    pub closed_at: Option<SystemTime>,
    /// When and how it ended; `None` while its job is in the queue.
    pub ended: Option<(SystemTime, InteractionOutcome)>,
    /// A notice's key and recipients; `None` for every other kind.
    pub notice: Option<NoticeHeader>,
}

/// How an interaction ended.
#[derive(Clone, Debug, PartialEq)]
pub struct InteractionOutcome {
    /// The ending.
    pub ending: InteractionEnding,
    /// The kind's or the pipeline's name for what the person chose.
    pub outcome: Option<String>,
    /// The answer; JSON null for none.
    pub answer: Value,
    /// Why it ended without an answer; always set for `deadline` and `withdrawn`.
    pub reason: Option<String>,
    /// Who ended it; `None` when no person did.
    pub identity: Option<IdentityId>,
    /// Their tracker login, when linked.
    pub login: Option<String>,
    /// Where they did it.
    pub client: Option<Client>,
    /// What shows it, such as a comment's URL.
    pub source_url: Option<String>,
}

impl InteractionOutcome {
    /// The outcome with `ending` and nothing else.
    pub fn of(ending: InteractionEnding) -> Self {
        Self {
            ending,
            outcome: None,
            answer: Value::Null,
            reason: None,
            identity: None,
            login: None,
            client: None,
            source_url: None,
        }
    }
}

/// What a [`JobReads::budget`] call read, in one statement.
#[derive(Clone, Debug, PartialEq)]
pub struct ListedBudget {
    /// Whether the project exists.
    pub known: bool,
    /// The statement's Postgres clock, `statement_timestamp()`, on which the runners' liveness,
    /// the throttles and the resets were judged.
    pub now: SystemTime,
    /// The project's runners that are connected and not revoked, in no particular order.
    pub rows: Vec<BudgetRow>,
}

/// What one runner last reported of its harness account.
#[derive(Clone, Debug, PartialEq)]
pub struct BudgetRow {
    /// The runner.
    pub runner: RunnerId,
    /// The nickname of the account it uses; `None` when it names none.
    pub account: Option<String>,
    /// The ids of its harnesses, in the order it gave them.
    pub harnesses: Vec<String>,
    /// Whether it was seen within the liveness window.
    pub live: bool,
    /// When it was last seen, which is not when its figures were measured: each limit has its
    /// own `observed_at`.
    pub last_seen: SystemTime,
    /// Whether it is throttled now.
    pub throttled: bool,
    /// When its throttle ends; `None` while it is not throttled and for an open-ended throttle.
    pub throttled_until: Option<SystemTime>,
    /// The limits it reported, in its order.
    pub limits: Vec<BudgetLimit>,
}

/// One usage limit as a runner reported it.
#[derive(Clone, Debug, PartialEq)]
pub struct BudgetLimit {
    /// Its name, as the harness gives it.
    pub name: String,
    /// The share used, in percent; `None` when the report holds no number.
    pub used_percent: Option<f64>,
    /// When it resets; `None` when the report holds no readable time.
    pub resets_at: Option<SystemTime>,
    /// Whether that time has passed, so that the figure is out of date.
    pub reset: bool,
    /// When the runner measured the figure, by its own clock; `None` when the report holds no
    /// readable time.
    pub observed_at: Option<SystemTime>,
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
    /// The home runner of the active run it is bound to; `None` when it is bound to none, or the
    /// run has ended or has no home. While it is `Some`, no session is offered the job.
    pub home_runner: Option<RunnerId>,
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
/// full method name, the target and the caller's request id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionKey<'a> {
    /// The caller's identity, the holder's text.
    pub(crate) identity: &'a str,
    /// The RPC's full method name.
    pub(crate) rpc: &'a str,
    /// What the write changes: a job's id, or a project's or a ticket draft's resource name.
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

    /// What the project's runners that are connected and not revoked last reported of their
    /// harness accounts, and the clock it was judged on: a runner seen within `liveness` counts
    /// as live, as the assigner judges it.
    fn budget(
        &self,
        project: &ProjectId,
        liveness: Duration,
    ) -> impl Future<Output = Result<ListedBudget, PgJobQueueError>> + Send;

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
