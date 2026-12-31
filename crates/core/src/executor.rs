//! The plane's job executor: one [`PlaneExecutor`] per plane instance takes the `plane` jobs it
//! has handlers for from the [`PgJobQueue`], runs each outside the queue's lock, renews their
//! leases, and completes or fails them (design §8.1 and §8.4 of #753).
//!
//! - **Take loop.** Each pass takes up to the free slots of [`Timings::max_running`], of the
//!   kinds the executor has handlers for, so a job it cannot run is never taken. A pass runs on
//!   a `NOTIFY msw_jobs` (`listen.rs`), on a finished job, when the next job is due, or every
//!   [`Timings::poll`] as the fallback when notifications are lost. A take that grants nothing
//!   sends no notification, so an idle loop never wakes itself; and nothing announces a
//!   `not_before` that passes, so after such a take the loop asks the queue when its next job
//!   is due ([`PgJobQueue::next_plane_due`]) and waits no longer than that.
//! - **Handlers.** Each taken job runs in its own task under its kind's [`PlaneJobHandler`].
//!   [`Done`] completes the job with its successors; a [`HandlerFailure`] or a panic fails it
//!   under the kind's [`Retries`], waiting at least the failure's host wait before a retry; a
//!   [`Fenced::Stale`] answer means another holder owns the job, and is reported and dropped.
//!   A job's facts, the facts of the act it took, go with its completion or failure:
//!   [`PgJobQueue::complete_with_facts`] and [`PgJobQueue::fail_with_facts`] append them in the
//!   queue's locked transaction, so they are stored exactly when that end commits. The records
//!   the append refuses are reported as [`ExecutorReport::FactsRefused`], and the end commits
//!   all the same.
//! - **Failure facts.** An executor started with [`PlaneExecutor::start_with_facts`] adds its own
//!   facts to the failure of a job whose handler names an issue
//!   ([`PlaneJobHandler::fact_issue`]): an `error`, a `retry` when the queue retries it, and a
//!   `rate_limited` for a throttled failure with the host's wait ([`facts`]). It names the
//!   issue's item once, before the handler runs, outside the lock; a look-up that fails names
//!   none and never fails the job. It builds the facts in the failing's locked transaction from
//!   the queue's decision, the failed attempt's number and the transaction's plane clock. A
//!   plane-wide job, one with no number, a pull request's job and an issue whose item is not
//!   found write none.
//! - **Item-less counts.** Such an executor counts instead each job it names no item for and
//!   that is not scoped to a work item, under its kind ([`totals::OperationalSource`]), in
//!   [`totals::OPERATIONAL`]: a `dispatch` before its handler runs, and, when the queue accepts
//!   its failing, an `error` under the outcome's class and a `retry` too when the queue retries
//!   it. A stale or failed failing counts nothing. The handler runs inside the item-less scope
//!   ([`totals::itemless`]), so a rate-limited request it makes is counted as well. A job whose
//!   item is named, or that is scoped to a work item, is never counted: each failure is a fact or
//!   a count, never both.
//! - **Renewer.** Every [`Timings::renew`] it renews every running lease without the lock. A
//!   revoked fence aborts its handler at once. A renewal that has not answered within
//!   [`Timings::renew`] is given up and counts as failed, so a hanging call never holds up the
//!   next one.
//! - **Overdue watch.** On a timer of its own, independent of the renewals, it aborts each job
//!   that has gone `lease − renew` without a successful renewal, at that deadline, before
//!   another instance can take it over once its lease lapses. Two instances never run one job
//!   at once, even when the renewals hang.
//! - **Expiry tick.** Every [`Timings::expiry_tick`], the first tick at once, it probes the
//!   database with a `SELECT 1` of its own on the queue's pool ([`PgJobQueue::probe`]). It starts
//!   with a lease grace owed, and owes one again whenever a probe fails, or an expiry pass fails
//!   because the database could not be reached or did not answer, or over a failed or
//!   server-ended connection. While one is owed, a
//!   tick with a good probe tries the grace ([`PgJobQueue::lease_grace`]), which moves every
//!   leased job's expiry to at least [`Timings::grace`] past the plane's clock, and runs no
//!   expiry pass; a grace that fails stays owed and is tried on the next tick. Only a tick with a
//!   good probe and no grace owed runs the expiry pass, so the first pass comes a tick after the
//!   start: it takes back every expired lease, whoever held it, and reports each job the lost
//!   attempt exhausted. Runners that kept working through a plane restart or a database outage
//!   therefore keep their attempts.
//! - **Repeating plane-wide jobs.** At start it plans each of its [`RepeatingJob`]s once, each
//!   under its own coalesce key: a duplicate key means another instance has already planned
//!   that one. They are the attempt-log prune, `prune_attempts` ([`prune`], every
//!   [`PRUNE_INTERVAL`]), the job-log fold, `prune_job_log` ([`prune`], every
//!   [`PRUNE_INTERVAL`]), the offline-runner cleanup, `prune_runners` ([`prune`], every
//!   [`PRUNE_INTERVAL`]), and the GitHub status poll, `github_status_poll` ([`github_status`],
//!   every configured interval). No escalation can be raised for a plane-wide job, so when one's
//!   retries run out the executor re-opens it for its next run instead, its own interval later,
//!   whether the last attempt failed or lost its lease: when it fails the job for the last
//!   time, when an expiry reports an exhausted job, and, at once, at start. It does so too when
//!   it cannot tell whether the job was exhausted: after a failing that the queue did not answer
//!   with a retry or a refusal, one aborted half-way included, and after an expiry whose commit got
//!   no answer. A task of its own makes the re-opening, trying again every [`Timings::poll`] until
//!   the queue answers.
//! - **Re-opened kinds.** A handler whose [`PlaneJobHandler::reopen_exhausted`] gives `Some(after)`
//!   runs project service jobs, such as `evaluate` or `effect` ([`effect`]), or the item kind `pin` ([`pin`]), for which no
//!   escalation is raised either. The same task re-opens every exhausted job of each such kind
//!   `after` from the plane's clock, with [`PgJobQueue::repeat_exhausted_kind`], at the same
//!   moments: when the executor fails such a job for the last time or cannot tell, when an expiry
//!   reports an exhausted job or its commit got no answer, and, at once, at start.
//!
//! Dropping the [`PlaneExecutor`] aborts every task, handlers included; an aborted job's lease
//! lapses and the expiry pass of any instance takes it back as `ATTEMPT_OUTCOME_KIND_LOST`.

pub mod effect;
#[cfg(all(test, feature = "pg-tests"))]
mod effect_test;
pub mod facts;
#[cfg(test)]
mod facts_test;
pub mod github_status;
#[cfg(all(test, feature = "pg-tests"))]
mod grace_test;
pub mod listen;
pub mod pin;
pub mod priority_read;
pub mod prune;
pub mod reconcile;
pub mod replan;
#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{IssueNumber, JobId};
use mintswarm_domain::queue::{Retries, RetryDecision};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Expiry, Fenced, Holder, Job, JobQueue, JobScope, LoggedOutcome, NewJob,
    NewJobScope, RetrySettings, Successors, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::otlp::Export;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_postgres::Config;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::facts::{FactsAppended, Refusal};
use crate::queue::{FailedAttempt, PgJobQueue, PgJobQueueError};
use crate::totals::{self, OperationalClass, OperationalSource};
use crate::tracker::handles::TrackingError;

use self::facts::{FailureFacts, failure_facts};
use self::prune::PRUNE_INTERVAL;

/// The coalesce key of the one `prune_attempts` job.
pub const PRUNE_ATTEMPTS_KEY: &str = "prune_attempts";

/// The coalesce key of the one `prune_job_log` job.
pub const PRUNE_JOB_LOG_KEY: &str = "prune_job_log";

/// The coalesce key of the one `prune_runners` job.
pub const PRUNE_RUNNERS_KEY: &str = "prune_runners";

/// The coalesce key of the one `github_status_poll` job.
pub const GITHUB_STATUS_POLL_KEY: &str = "github_status_poll";

/// A plane-wide job that plans itself again: planned once at start under its coalesce key, and
/// re-opened `interval` later when its retries run out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepeatingJob {
    /// The job's kind, a plane-wide one.
    pub kind: JobKind,
    /// The coalesce key that keeps the job to one.
    pub key: &'static str,
    /// How long after the job's retries run out it is re-opened.
    pub interval: Duration,
}

impl RepeatingJob {
    /// The attempt-log prune, under [`PRUNE_ATTEMPTS_KEY`], every [`PRUNE_INTERVAL`].
    pub const fn prune_attempts() -> Self {
        Self {
            kind: JobKind::PruneAttempts,
            key: PRUNE_ATTEMPTS_KEY,
            interval: PRUNE_INTERVAL,
        }
    }

    /// The job-log fold, under [`PRUNE_JOB_LOG_KEY`], every [`PRUNE_INTERVAL`].
    pub const fn prune_job_log() -> Self {
        Self {
            kind: JobKind::PruneJobLog,
            key: PRUNE_JOB_LOG_KEY,
            interval: PRUNE_INTERVAL,
        }
    }

    /// The offline-runner cleanup, under [`PRUNE_RUNNERS_KEY`], every [`PRUNE_INTERVAL`].
    pub const fn prune_runners() -> Self {
        Self {
            kind: JobKind::PruneRunners,
            key: PRUNE_RUNNERS_KEY,
            interval: PRUNE_INTERVAL,
        }
    }

    /// The GitHub status poll, under [`GITHUB_STATUS_POLL_KEY`], every `interval`.
    pub const fn github_status_poll(interval: Duration) -> Self {
        Self {
            kind: JobKind::GithubStatusPoll,
            key: GITHUB_STATUS_POLL_KEY,
            interval,
        }
    }

    /// The job to plan: plane-wide, under the entry's key, due at once.
    pub fn new_job(&self) -> NewJob {
        NewJob {
            scope: NewJobScope::Plane,
            kind: Kind::Job(self.kind),
            executor: Executor::Plane,
            requirements: Value::Object(serde_json::Map::new()),
            payload: Value::Object(serde_json::Map::new()),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: Some(self.key.to_owned()),
        }
    }
}

/// How a handled job ended well: the usage to log, what [`JobQueue::complete`] writes, and the
/// facts of the act the job took.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Done {
    /// The usage report the attempt log keeps.
    pub usage: Value,
    /// The successors, and the delay before the job runs again, if it plans itself again.
    pub successors: Successors,
    /// The facts of the job's act, appended in its completion's locked transaction; none sends
    /// no facts statement.
    pub facts: Vec<Export>,
}

/// How a handled job failed: its [`AttemptFailure`], and the facts of what the attempt did,
/// appended in its failing's locked transaction. A handler's `?` makes one from an
/// [`AttemptFailure`], with no facts.
#[derive(Clone, Debug, PartialEq)]
pub struct HandlerFailure {
    /// The outcome and, when the host asked for one, the wait before the next attempt.
    pub failure: AttemptFailure,
    /// The facts of the failed attempt's act.
    pub facts: Vec<Export>,
}

impl HandlerFailure {
    /// The failure `failure` with the facts `facts`.
    pub fn with_facts(failure: AttemptFailure, facts: Vec<Export>) -> Self {
        Self { failure, facts }
    }
}

impl From<AttemptFailure> for HandlerFailure {
    fn from(failure: AttemptFailure) -> Self {
        Self {
            failure,
            facts: Vec::new(),
        }
    }
}

/// The future a [`PlaneJobHandler`] returns: [`Done`], or how the job fails, as a
/// [`HandlerFailure`].
pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<Done, HandlerFailure>> + Send>>;

/// How an attempt whose handler could not resolve its write handle fails: a
/// [`TrackingError::Refused`] source write is refused under the never-retry class, logged once
/// with the tracker's key; a [`TrackingError::Unknown`] key, a loading gap a reload can fix,
/// fails as retryable.
pub fn tracking_failure(error: &TrackingError) -> AttemptFailure {
    match error {
        TrackingError::Refused(refused) => {
            tracing::warn!(tracker_key = %refused.key(), "{refused}; the job is refused");
            AttemptFailure::refused(AttemptOutcomeKind::Failed)
        }
        TrackingError::Unknown(_) => AttemptFailure::failed(),
    }
}

/// Runs plane jobs of one kind.
pub trait PlaneJobHandler: Send + Sync {
    /// Runs `job`, outside the queue's lock. The future is dropped, never polled again, when the
    /// job's lease is revoked, so it must leave nothing half-written that a retry cannot redo.
    fn run(&self, job: Job) -> HandlerFuture;

    /// How long after a job of this kind runs out of retries the executor re-opens it, or `None`
    /// to leave it exhausted for its escalation. `None` by default.
    fn reopen_exhausted(&self) -> Option<Duration> {
        None
    }

    /// The issue a failed `job` of this kind writes the executor's failure facts about, or
    /// `None` for none: the number of a service job of one issue by default
    /// ([`crate::facts::plane::job_issue`]). A handler whose number is a pull request's gives
    /// `None`.
    fn fact_issue(&self, job: &Job) -> Option<IssueNumber> {
        crate::facts::plane::job_issue(job)
    }
}

/// The handlers of an executor, by the kind each runs.
pub type Handlers = BTreeMap<Kind, Arc<dyn PlaneJobHandler>>;

/// The executor's timings and its bound on concurrent jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timings {
    /// The lease a take grants and a renewal extends.
    pub lease: Duration,
    /// How often the running leases are renewed; well under `lease`.
    pub renew: Duration,
    /// How often expired leases are taken back.
    pub expiry_tick: Duration,
    /// The length of the lease grace: how far past the plane's clock every lease is moved at
    /// least, at the start and after a failed database probe, before another expiry pass.
    pub grace: Duration,
    /// The longest wait between take passes, the fallback when a notification is lost, and the
    /// wait before the notification connection is opened again. After a take that grants nothing
    /// the next pass comes sooner when a job is due sooner.
    pub poll: Duration,
    /// The most jobs that run at once.
    pub max_running: u32,
}

impl Default for Timings {
    /// A lease of 60 s, renewed every 10 s, an expiry tick of 10 s, a lease grace of 120 s, a
    /// poll of 5 s and four running jobs.
    fn default() -> Self {
        Self {
            lease: Duration::from_secs(60),
            renew: Duration::from_secs(10),
            expiry_tick: Duration::from_secs(10),
            grace: Duration::from_secs(120),
            poll: Duration::from_secs(5),
            max_running: 4,
        }
    }
}

impl Timings {
    /// How long a job may go without a successful renewal before its handler is aborted:
    /// `lease − renew`.
    fn renew_deadline(&self) -> Duration {
        self.lease.saturating_sub(self.renew)
    }
}

/// Which of the executor's steps failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Planning or re-opening a repeating plane-wide job.
    Plan,
    /// A take pass.
    Take,
    /// A renewal.
    Renew,
    /// Completing a job.
    Complete,
    /// Failing a job.
    Fail,
    /// An expiry pass.
    Expire,
    /// The notification connection.
    Listen,
    /// The expiry tick's database probe.
    Probe,
    /// A lease grace.
    Grace,
}

impl Step {
    /// The step's stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Take => "take",
            Self::Renew => "renew",
            Self::Complete => "complete",
            Self::Fail => "fail",
            Self::Expire => "expire",
            Self::Listen => "listen",
            Self::Probe => "probe",
            Self::Grace => "grace",
        }
    }
}

/// What the executor reports.
#[derive(Debug)]
pub enum ExecutorReport<'a> {
    /// A queue call failed; the step is tried again on its next pass.
    QueueFailed {
        /// The step.
        step: Step,
        /// The error.
        error: &'a PgJobQueueError,
    },
    /// The notification connection failed or got no answer;
    /// the take loop polls until it is open again.
    ListenFailed(&'a listen::ListenError),
    /// A queue call did not answer in time and was given up; the step is tried again on its
    /// next pass.
    TimedOut(Step),
    /// A job's lease was revoked, or not renewed in time, and its handler aborted.
    Aborted {
        /// The job.
        job: &'a JobId,
        /// True when the lease was revoked, false when renewals failed for too long.
        revoked: bool,
    },
    /// A handler panicked; the job failed.
    Panicked(&'a JobId),
    /// A job's fence was stale when it ended: another holder owns it now.
    Stale(&'a JobId),
    /// A job failed, and the retry rule decided this.
    Failed {
        /// The job.
        job: &'a JobId,
        /// The outcome it failed with.
        outcome: AttemptOutcomeKind,
        /// What follows.
        decision: RetryDecision,
    },
    /// An expiry took back a job whose lost attempt exhausted its retries; it waits for its
    /// escalation.
    Exhausted(&'a JobId),
    /// A lease grace succeeded, and moved the expiries of this many leases.
    Graced(u64),
    /// A job's completion or failure committed, and its facts append refused these records,
    /// whose facts did not decode.
    FactsRefused {
        /// The job.
        job: &'a JobId,
        /// The records refused.
        refused: &'a [Refusal],
    },
}

/// How the executor reports.
pub type Report = Arc<dyn Fn(&ExecutorReport<'_>) + Send + Sync>;

/// A job being run: its fence, its task and when its lease was last known to be held.
struct Running {
    job: JobId,
    fence: Fence,
    task: AbortHandle,
    held_since: Instant,
}

/// The running jobs, by attempt id.
type RunningJobs = Arc<Mutex<HashMap<String, Running>>>;

fn lock(running: &RunningJobs) -> std::sync::MutexGuard<'_, HashMap<String, Running>> {
    running.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What every task of one executor shares.
struct Shared {
    queue: PgJobQueue,
    handlers: Handlers,
    retries: RetrySettings,
    timings: Timings,
    holder: Holder,
    report: Report,
    running: RunningJobs,
    /// The repeating plane-wide jobs.
    repeating: Vec<RepeatingJob>,
    /// The handler kinds whose exhausted jobs are re-opened, each with its delay.
    reopened: Vec<(Kind, Duration)>,
    /// Asks the re-open task to re-open the exhausted repeating jobs and the exhausted jobs of
    /// the re-opened kinds. A request made while the task is busy is kept, so none is lost.
    reopen_repeating: Notify,
    /// What the executor writes its failure facts with; `None` writes none.
    facts: Option<FailureFacts>,
}

/// A running executor. Dropping it aborts every task it started, handlers included.
pub struct PlaneExecutor {
    holder: Holder,
    tasks: JoinSet<()>,
}

impl std::fmt::Debug for PlaneExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaneExecutor")
            .field("holder", &self.holder)
            .field("tasks", &self.tasks.len())
            .finish()
    }
}

impl PlaneExecutor {
    /// Starts an executor on `queue` under a fresh holder `plane:<uuid>`. It plans each of the
    /// `repeating` jobs once, then takes the jobs of the kinds of `handlers`, runs each under its
    /// handler and ends it under `retries`, with the timings of `timings`. It listens for
    /// `NOTIFY msw_jobs` on a connection of its own to the database of `listen`. Every failure is
    /// given to `report`, and the step tried again.
    pub fn start(
        queue: PgJobQueue,
        listen: Config,
        handlers: Handlers,
        repeating: Vec<RepeatingJob>,
        retries: RetrySettings,
        timings: Timings,
        report: impl Fn(&ExecutorReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        Self::launch(
            queue, listen, handlers, repeating, retries, timings, report, None,
        )
    }

    /// [`PlaneExecutor::start`], writing the executor's own failure facts with `facts` on each
    /// failed attempt of a job whose handler names an issue ([`facts`](self::facts)).
    #[expect(
        clippy::too_many_arguments,
        reason = "start's arguments and the failure facts' writer, each given"
    )]
    pub fn start_with_facts(
        queue: PgJobQueue,
        listen: Config,
        handlers: Handlers,
        repeating: Vec<RepeatingJob>,
        retries: RetrySettings,
        timings: Timings,
        report: impl Fn(&ExecutorReport<'_>) + Send + Sync + 'static,
        facts: FailureFacts,
    ) -> Self {
        Self::launch(
            queue,
            listen,
            handlers,
            repeating,
            retries,
            timings,
            report,
            Some(facts),
        )
    }

    /// Starts the executor of [`PlaneExecutor::start`], with failure facts when `facts` is set.
    #[expect(
        clippy::too_many_arguments,
        reason = "start's arguments and the optional failure facts' writer, each given"
    )]
    fn launch(
        queue: PgJobQueue,
        listen: Config,
        handlers: Handlers,
        repeating: Vec<RepeatingJob>,
        retries: RetrySettings,
        timings: Timings,
        report: impl Fn(&ExecutorReport<'_>) + Send + Sync + 'static,
        facts: Option<FailureFacts>,
    ) -> Self {
        let holder = Holder::Plane(Uuid::now_v7().to_string());
        let reopened = handlers
            .iter()
            .filter_map(|(kind, handler)| handler.reopen_exhausted().map(|after| (*kind, after)))
            .collect();
        let shared = Arc::new(Shared {
            queue,
            handlers,
            retries,
            timings,
            holder: holder.clone(),
            report: Arc::new(report),
            running: Arc::default(),
            repeating,
            reopened,
            reopen_repeating: Notify::new(),
            facts,
        });
        let notify = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(
            listen,
            listen::QUEUE_CHANNEL,
            Arc::clone(&notify),
            timings.poll,
            {
                let report = Arc::clone(&shared.report);
                move |error: &listen::ListenError| report(&ExecutorReport::ListenFailed(error))
            },
        ));
        tasks.spawn(take_loop(Arc::clone(&shared), Arc::clone(&notify)));
        tasks.spawn(renew_loop(Arc::clone(&shared)));
        tasks.spawn(overdue_loop(Arc::clone(&shared)));
        tasks.spawn(reopen_repeating(Arc::clone(&shared)));
        tasks.spawn(expiry_loop(shared));
        Self { holder, tasks }
    }

    /// The holder this executor takes leases as.
    pub fn holder(&self) -> &Holder {
        &self.holder
    }
}

/// Plans each repeating job unless a job already holds its key, and re-opens one at once when
/// it holds it exhausted, each entry on its own, so one already planned never keeps another
/// from being planned. Tries each entry again every `poll` until the queue answers.
async fn plan_repeating(shared: &Shared) {
    for entry in &shared.repeating {
        loop {
            match shared.queue.insert(vec![entry.new_job()], Vec::new()).await {
                Ok(_) => break,
                Err(PgJobQueueError::DuplicateCoalesceKey(_)) => {
                    if repeat_exhausted(shared, entry, Duration::ZERO).await {
                        break;
                    }
                }
                Err(error) => {
                    (shared.report)(&ExecutorReport::QueueFailed {
                        step: Step::Plan,
                        error: &error,
                    });
                }
            }
            tokio::time::sleep(shared.timings.poll).await;
        }
    }
}

/// Re-opens the repeating job `entry`, `after` from the plane's clock, when its retries have run
/// out, as no escalation can be raised for it; a job that is not exhausted is left alone.
/// Returns false, after reporting, when the queue failed.
async fn repeat_exhausted(shared: &Shared, entry: &RepeatingJob, after: Duration) -> bool {
    let retries = shared.retries.for_kind(Kind::Job(entry.kind));
    match shared
        .queue
        .repeat_exhausted(entry.key, retries, after)
        .await
    {
        Ok(_) => true,
        Err(error) => {
            (shared.report)(&ExecutorReport::QueueFailed {
                step: Step::Plan,
                error: &error,
            });
            false
        }
    }
}

/// Re-opens every exhausted job of `kind`, `after` from the plane's clock. Returns false, after
/// reporting, when the queue failed.
async fn repeat_exhausted_kind(shared: &Shared, kind: Kind, after: Duration) -> bool {
    let retries = shared.retries.for_kind(kind);
    match shared
        .queue
        .repeat_exhausted_kind(kind, retries, after)
        .await
    {
        Ok(_) => true,
        Err(error) => {
            (shared.report)(&ExecutorReport::QueueFailed {
                step: Step::Plan,
                error: &error,
            });
            false
        }
    }
}

/// Re-opens the exhausted jobs of every re-opened kind, each `after` from the plane's clock,
/// or at once when `at_once`, trying each kind again every `timings.poll` until the queue
/// answers.
async fn reopen_kinds(shared: &Shared, at_once: bool) {
    for (kind, after) in &shared.reopened {
        let after = if at_once { Duration::ZERO } else { *after };
        while !repeat_exhausted_kind(shared, *kind, after).await {
            tokio::time::sleep(shared.timings.poll).await;
        }
    }
}

/// On each request, re-opens every exhausted repeating job its own interval from the plane's
/// clock, and every exhausted job of a re-opened kind its kind's delay from it, trying each
/// again every `timings.poll` until the queue answers, so a failed call never stops such a job.
/// A task of its own, so neither a handler nor the expiry tick waits on it.
async fn reopen_repeating(shared: Arc<Shared>) {
    loop {
        shared.reopen_repeating.notified().await;
        for entry in &shared.repeating {
            while !repeat_exhausted(&shared, entry, entry.interval).await {
                tokio::time::sleep(shared.timings.poll).await;
            }
        }
        reopen_kinds(&shared, false).await;
    }
}

/// Plans the repeating jobs and re-opens the exhausted jobs of the re-opened kinds at once, then
/// takes and runs jobs until aborted. The handler tasks live in
/// this task's set, so aborting it aborts them too.
async fn take_loop(shared: Arc<Shared>, notify: Arc<Notify>) {
    plan_repeating(&shared).await;
    reopen_kinds(&shared, true).await;
    let kinds: Vec<Kind> = shared.handlers.keys().copied().collect();
    let mut jobs: JoinSet<()> = JoinSet::new();
    loop {
        while jobs.try_join_next().is_some() {}
        let busy = u32::try_from(lock(&shared.running).len()).unwrap_or(u32::MAX);
        let free = shared.timings.max_running.saturating_sub(busy);
        let wait = if free > 0 && !kinds.is_empty() {
            take_pass(&shared, &kinds, free, &mut jobs).await
        } else {
            shared.timings.poll
        };
        tokio::select! {
            () = notify.notified() => {}
            () = tokio::time::sleep(wait) => {}
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
        }
    }
}

/// One take of up to `free` jobs of `kinds`, each started in `jobs`. Returns how long to wait
/// for the next pass when nothing else asks for one: after a take that granted nothing, until
/// the next job of `kinds` is due, at most a poll; after any other, a poll, since a take that
/// granted something notifies and so brings the next pass itself.
async fn take_pass(
    shared: &Arc<Shared>,
    kinds: &[Kind],
    free: u32,
    jobs: &mut JoinSet<()>,
) -> Duration {
    let poll = shared.timings.poll;
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(kinds.to_vec()),
        limit: free,
        retries: shared.retries.clone(),
    };
    let held_since = Instant::now();
    let taken = match shared
        .queue
        .take(filter, shared.holder.clone(), shared.timings.lease)
        .await
    {
        Ok(taken) => taken,
        Err(error) => {
            (shared.report)(&ExecutorReport::QueueFailed {
                step: Step::Take,
                error: &error,
            });
            return poll;
        }
    };
    if taken.is_empty() {
        return match shared.queue.next_plane_due(kinds, &shared.retries).await {
            Ok(due) => due.map_or(poll, |due| due.min(poll)),
            Err(error) => {
                (shared.report)(&ExecutorReport::QueueFailed {
                    step: Step::Take,
                    error: &error,
                });
                poll
            }
        };
    }
    for taken in taken {
        let Some(handler) = shared.handlers.get(&taken.job.kind).cloned() else {
            continue;
        };
        let attempt = taken.fence.attempt.0.clone();
        let job = taken.job.id.clone();
        let fence = taken.fence.clone();
        // Registered before the task can end, so its own removal always finds it.
        let mut running = lock(&shared.running);
        let task = jobs.spawn(run_job(Arc::clone(shared), handler, taken.job, taken.fence));
        running.insert(
            attempt,
            Running {
                job,
                fence,
                task,
                held_since,
            },
        );
    }
    poll
}

/// Aborts the handler task it holds when dropped, so aborting the job's task aborts its handler.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Takes a running job out of the running set when its task ends, however it ends.
struct Unregister {
    running: RunningJobs,
    attempt: String,
}

impl Drop for Unregister {
    fn drop(&mut self) {
        lock(&self.running).remove(&self.attempt);
    }
}

/// Asks the re-open task to look again when dropped, unless the failure it was made for is known
/// to leave the job with nothing to re-open. A failure may exhaust the job with the executor none
/// the wiser: its commit got no answer, or its task was aborted while it waited for one. The
/// re-opening waits for the queue's lock, so for the end of that transaction, and leaves a job
/// that is not exhausted alone, so asking once too often does no harm.
struct ReopenUnlessSettled<'a> {
    reopen: &'a Notify,
    settled: bool,
}

impl Drop for ReopenUnlessSettled<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.reopen.notify_one();
        }
    }
}

/// Runs one job under `handler` and ends it: complete on [`Done`], fail on an error or a panic.
async fn run_job(shared: Arc<Shared>, handler: Arc<dyn PlaneJobHandler>, job: Job, fence: Fence) {
    let _unregister = Unregister {
        running: Arc::clone(&shared.running),
        attempt: fence.attempt.0.clone(),
    };
    let id = job.id.clone();
    let kind = job.kind;
    // The item is named once, before the run and outside the queue's lock; a look-up that
    // fails names none. The same answer decides the failure facts and the item-less counts.
    let named = match (&shared.facts, handler.fact_issue(&job)) {
        (Some(writer), Some(issue)) => writer
            .items
            .item(&job, issue)
            .await
            .map(|item| (&writer.origin, item)),
        _ => None,
    };
    // A job not scoped to a work item whose item is not named is counted instead.
    let itemless = match &shared.facts {
        Some(writer) if named.is_none() && !matches!(job.scope, JobScope::Item(_)) => {
            OperationalSource::of_kind(kind).map(|source| (&writer.counts, source))
        }
        _ => None,
    };
    if let Some((counts, source)) = itemless {
        counts.dispatch(source);
    }
    let run = handler.run(job);
    let source = itemless.map(|(_, source)| source);
    let mut handle = AbortOnDrop(tokio::spawn(async move {
        match source {
            Some(source) => totals::itemless(source, run).await,
            None => run.await,
        }
    }));
    let result = match (&mut handle.0).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => {
            (shared.report)(&ExecutorReport::Panicked(&id));
            Err(HandlerFailure::from(AttemptFailure::failed()))
        }
        // Aborted from outside: the lease is no longer ours to end.
        Err(_) => return,
    };
    match result {
        Ok(done) => {
            match shared
                .queue
                .complete_with_facts(
                    fence,
                    LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                    done.usage,
                    done.successors,
                    None,
                    &done.facts,
                )
                .await
            {
                Ok(Fenced::Accepted((_, appended))) => report_refused(&shared, &id, &appended),
                Ok(Fenced::Stale) => (shared.report)(&ExecutorReport::Stale(&id)),
                Err(error) => (shared.report)(&ExecutorReport::QueueFailed {
                    step: Step::Complete,
                    error: &error,
                }),
            }
        }
        Err(HandlerFailure { failure, facts }) => {
            let retries: Retries = shared.retries.for_kind(kind);
            let outcome = failure.outcome;
            // Only a repeating job or one of a re-opened kind is ever re-opened by the task.
            let repeats = shared
                .repeating
                .iter()
                .any(|entry| kind == Kind::Job(entry.kind))
                || shared
                    .reopened
                    .iter()
                    .any(|(reopened, _)| *reopened == kind);
            let mut reopening = ReopenUnlessSettled {
                reopen: &shared.reopen_repeating,
                settled: !repeats,
            };
            let build = move |attempt: &FailedAttempt| {
                let mut built = facts;
                if let Some((origin, item)) = &named {
                    built.extend(failure_facts(origin, item, &failure, attempt));
                }
                built
            };
            match shared
                .queue
                .fail_with_facts(fence, failure, Value::Null, retries, build)
                .await
            {
                Ok(Fenced::Accepted((decision, appended))) => {
                    if let Some((counts, source)) = itemless {
                        let class = OperationalClass::of_outcome(outcome);
                        counts.error(source, class);
                        if let RetryDecision::Retry { .. } = decision {
                            counts.retry(source, class);
                        }
                    }
                    (shared.report)(&ExecutorReport::Failed {
                        job: &id,
                        outcome,
                        decision,
                    });
                    report_refused(&shared, &id, &appended);
                    if decision != RetryDecision::Escalate {
                        reopening.settled = true;
                    }
                }
                Ok(Fenced::Stale) => (shared.report)(&ExecutorReport::Stale(&id)),
                Err(error) => (shared.report)(&ExecutorReport::QueueFailed {
                    step: Step::Fail,
                    error: &error,
                }),
            }
        }
    }
}

/// Reports the records the facts append of job `id`'s committed end refused, if any.
fn report_refused(shared: &Shared, id: &JobId, appended: &FactsAppended) {
    if !appended.refused.is_empty() {
        (shared.report)(&ExecutorReport::FactsRefused {
            job: id,
            refused: &appended.refused,
        });
    }
}

/// Renews every running lease each `timings.renew`, aborting each job whose fence is revoked.
async fn renew_loop(shared: Arc<Shared>) {
    let mut ticks = tokio::time::interval(shared.timings.renew);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticks.tick().await;
    loop {
        ticks.tick().await;
        renew_pass(&shared).await;
    }
}

/// One renewal of every running lease, given up after `timings.renew`.
async fn renew_pass(shared: &Shared) {
    let fences: Vec<Fence> = lock(&shared.running)
        .values()
        .map(|running| running.fence.clone())
        .collect();
    if fences.is_empty() {
        return;
    }
    let sent = Instant::now();
    let renewal = tokio::time::timeout(
        shared.timings.renew,
        shared.queue.renew(fences.clone(), shared.timings.lease),
    );
    match renewal.await {
        Ok(Ok(revoked)) => {
            let revoked: Vec<String> = revoked.into_iter().map(|fence| fence.attempt.0).collect();
            let mut running = lock(&shared.running);
            for fence in &fences {
                if revoked.contains(&fence.attempt.0) {
                    continue;
                }
                if let Some(job) = running.get_mut(&fence.attempt.0) {
                    job.held_since = job.held_since.max(sent);
                }
            }
            for attempt in revoked {
                if let Some(job) = running.remove(&attempt) {
                    job.task.abort();
                    (shared.report)(&ExecutorReport::Aborted {
                        job: &job.job,
                        revoked: true,
                    });
                }
            }
        }
        Ok(Err(error)) => (shared.report)(&ExecutorReport::QueueFailed {
            step: Step::Renew,
            error: &error,
        }),
        Err(_) => (shared.report)(&ExecutorReport::TimedOut(Step::Renew)),
    }
}

/// Aborts each running job at its deadline, `lease − renew` after its last successful
/// renewal, on a timer of its own, so a renewal that hangs never delays an abort. It wakes at
/// the earliest deadline, and at least every `timings.renew` to see jobs taken since.
async fn overdue_loop(shared: Arc<Shared>) {
    let deadline = shared.timings.renew_deadline();
    loop {
        let latest = Instant::now() + shared.timings.renew;
        let next = lock(&shared.running)
            .values()
            .map(|job| job.held_since + deadline)
            .min()
            .map_or(latest, |earliest| earliest.min(latest));
        tokio::time::sleep_until(next).await;
        abort_overdue(&shared);
    }
}

/// Aborts every job whose lease has gone `lease − renew` without a successful renewal.
fn abort_overdue(shared: &Shared) {
    let deadline = shared.timings.renew_deadline();
    let mut running = lock(&shared.running);
    let overdue: Vec<String> = running
        .iter()
        .filter(|(_, job)| job.held_since.elapsed() >= deadline)
        .map(|(attempt, _)| attempt.clone())
        .collect();
    for attempt in overdue {
        if let Some(job) = running.remove(&attempt) {
            job.task.abort();
            (shared.report)(&ExecutorReport::Aborted {
                job: &job.job,
                revoked: false,
            });
        }
    }
}

/// Probes the database each `timings.expiry_tick`, the first tick at once, and either applies
/// an owed lease grace or takes back every expired lease. A grace is owed at the start, after
/// every failed probe and after every expiry pass that met an outage, and stays owed until one
/// succeeds; no expiry pass runs while it is owed, so the first pass is a tick after the start.
async fn expiry_loop(shared: Arc<Shared>) {
    let mut ticks = tokio::time::interval(shared.timings.expiry_tick);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut owed = true;
    loop {
        ticks.tick().await;
        if let Err(error) = shared.queue.probe().await {
            (shared.report)(&ExecutorReport::QueueFailed {
                step: Step::Probe,
                error: &error,
            });
            owed = true;
            continue;
        }
        if owed {
            match shared.queue.lease_grace(shared.timings.grace).await {
                Ok(moved) => {
                    owed = false;
                    (shared.report)(&ExecutorReport::Graced(moved));
                }
                Err(error) => (shared.report)(&ExecutorReport::QueueFailed {
                    step: Step::Grace,
                    error: &error,
                }),
            }
            continue;
        }
        owed = expiry_pass(&shared).await;
    }
}

/// Whether `error` says the database could not be reached or did not answer, so that leases may
/// have lapsed while their holders could not renew them: no connection from the pool, a missing
/// answer, or a failed or server-ended connection. A lock wait that ran out or a refused
/// statement is an answer, and says nothing of an outage.
fn is_outage(error: &PgJobQueueError) -> bool {
    match error {
        PgJobQueueError::Pool(_) | PgJobQueueError::Unanswered(_) => true,
        PgJobQueueError::Postgres(error) => is_connection_lost(error.code()),
        _ => false,
    }
}

/// Whether a Postgres error of SQLSTATE `code` says the connection failed or the server ended
/// it: no code, as for a broken socket, a connection exception (class `08`), or the server's
/// shutdown, crash or start-up refusal (`57P01`, `57P02`, `57P03`).
fn is_connection_lost(code: Option<&SqlState>) -> bool {
    code.is_none_or(|code| {
        code.code().starts_with("08")
            || [
                SqlState::ADMIN_SHUTDOWN,
                SqlState::CRASH_SHUTDOWN,
                SqlState::CANNOT_CONNECT_NOW,
            ]
            .contains(code)
    })
}

/// One expiry pass: takes back every expired lease, reporting each exhausted job. A pass whose
/// commit got no answer may have exhausted a job too. Returns whether the pass met an outage,
/// which owes a grace before the next pass.
async fn expiry_pass(shared: &Shared) -> bool {
    match shared.queue.expire(shared.retries.clone()).await {
        Ok(expired) => {
            let mut exhausted = false;
            for expired in expired
                .iter()
                .filter(|expired| expired.expiry == Expiry::Exhausted)
            {
                (shared.report)(&ExecutorReport::Exhausted(&expired.job));
                exhausted = true;
            }
            // The exhausted job may be a repeating one, or of a re-opened kind, which no
            // escalation can restart.
            if exhausted {
                shared.reopen_repeating.notify_one();
            }
            false
        }
        Err(error) => {
            (shared.report)(&ExecutorReport::QueueFailed {
                step: Step::Expire,
                error: &error,
            });
            // No later pass reports the jobs this one exhausted if it was committed.
            if let PgJobQueueError::Unanswered(missing) = &error
                && missing.may_have_committed()
            {
                shared.reopen_repeating.notify_one();
            }
            is_outage(&error)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio_postgres::error::SqlState;

    use super::{Step, Timings, is_connection_lost};

    #[test]
    fn the_default_timings_are_the_documented_ones() {
        let timings = Timings::default();
        assert_eq!(timings.lease, Duration::from_secs(60));
        assert_eq!(timings.renew, Duration::from_secs(10));
        assert_eq!(timings.expiry_tick, Duration::from_secs(10));
        assert_eq!(timings.grace, Duration::from_secs(120));
        assert_eq!(timings.poll, Duration::from_secs(5));
        assert_eq!(timings.max_running, 4);
        assert_eq!(timings.renew_deadline(), Duration::from_secs(50));
        assert_eq!(Step::Probe.as_str(), "probe");
        assert_eq!(Step::Grace.as_str(), "grace");
    }

    /// The expiry loop owes its grace to its own probe, never to the leader lock or the
    /// readiness signal, so the grace holds whatever order serve starts things in.
    #[test]
    fn the_expiry_loop_reads_neither_readiness_nor_leader() {
        let source = include_str!("executor.rs");
        let code = source
            .split_once("#[cfg(test)]\nmod tests {")
            .expect("the file has its tests module")
            .0;
        let words: Vec<&str> = code
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .collect();
        for word in ["Readiness", "Leader"] {
            assert!(!words.contains(&word), "executor.rs names {word}");
        }
        assert!(
            !code.contains("crate::plane"),
            "executor.rs imports crate::plane"
        );
    }

    /// A lost or server-ended connection is an outage; any other answer of the server is not.
    #[test]
    fn a_lost_or_server_ended_connection_is_an_outage() {
        for code in [
            None,
            Some(&SqlState::CONNECTION_EXCEPTION),
            Some(&SqlState::CONNECTION_FAILURE),
            Some(&SqlState::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION),
            Some(&SqlState::ADMIN_SHUTDOWN),
            Some(&SqlState::CRASH_SHUTDOWN),
            Some(&SqlState::CANNOT_CONNECT_NOW),
        ] {
            assert!(is_connection_lost(code), "{code:?}");
        }
        for code in [
            &SqlState::LOCK_NOT_AVAILABLE,
            &SqlState::QUERY_CANCELED,
            &SqlState::UNIQUE_VIOLATION,
            &SqlState::T_R_SERIALIZATION_FAILURE,
        ] {
            assert!(!is_connection_lost(Some(code)), "{code:?}");
        }
    }

    #[test]
    fn the_renew_deadline_never_underflows() {
        let timings = Timings {
            lease: Duration::from_secs(1),
            renew: Duration::from_secs(2),
            ..Timings::default()
        };
        assert_eq!(timings.renew_deadline(), Duration::ZERO);
        assert_eq!(Step::Expire.as_str(), "expire");
    }
}
