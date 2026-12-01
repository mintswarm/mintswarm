//! The plane's job executor: one [`PlaneExecutor`] per plane instance takes the `plane` jobs it
//! has handlers for from the [`PgJobQueue`], runs each outside the queue's lock, renews their
//! leases, and completes or fails them (design §8.1 and §8.4 of #753).
//!
//! - **Take loop.** Each pass takes up to the free slots of [`Timings::max_running`], of the
//!   kinds the executor has handlers for, so a job it cannot run is never taken. A pass runs on
//!   a `NOTIFY msw_jobs` (`listen.rs`), on a finished job, or every [`Timings::poll`] as the
//!   fallback when notifications are lost.
//! - **Handlers.** Each taken job runs in its own task under its kind's [`PlaneJobHandler`].
//!   [`Done`] completes the job with its successors; an error or a panic fails it under the
//!   kind's [`Retries`]; a [`Fenced::Stale`] answer means another holder owns the job, and is
//!   reported and dropped.
//! - **Renewer.** Every [`Timings::renew`] it renews every running lease without the lock. A
//!   revoked fence aborts its handler at once. A renewal that has not answered within
//!   [`Timings::renew`] is given up and counts as failed, so a hanging call never holds up the
//!   next one.
//! - **Overdue watch.** On a timer of its own, independent of the renewals, it aborts each job
//!   that has gone `lease − renew` without a successful renewal, at that deadline, before
//!   another instance can take it over once its lease lapses. Two instances never run one job
//!   at once, even when the renewals hang.
//! - **Expiry tick.** Every [`Timings::expiry_tick`] it takes back every expired lease, whoever
//!   held it, and reports each job the lost attempt exhausted.
//! - **Attempt-log pruning.** At start it plans the plane-wide `prune_attempts` job once: a
//!   duplicate coalesce key means another instance has already planned it. Its handler is in
//!   [`prune`]. No escalation can be raised for a plane-wide job, so when its retries run out
//!   the executor re-opens it for its next run instead, [`PRUNE_INTERVAL`] later, whether the
//!   last attempt failed or lost its lease: when it fails the job for the last time, when an
//!   expiry reports an exhausted job, and, at once, at start. A task of its own makes the
//!   re-opening, trying again every [`Timings::poll`] until the queue answers.
//!
//! Dropping the [`PlaneExecutor`] aborts every task, handlers included; an aborted job's lease
//! lapses and the expiry pass of any instance takes it back as `lost`.

pub mod listen;
pub mod prune;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_domain::ids::JobId;
use mintswarm_domain::job::{AttemptOutcome, Executor, JobKind};
use mintswarm_domain::plane::Fence;
use mintswarm_domain::queue::{
    Expiry, Fenced, Holder, Job, JobQueue, Kind, LoggedOutcome, NewJob, NewJobScope, Retries,
    RetryDecision, RetrySettings, Successors, TakeFilter,
};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_postgres::Config;
use uuid::Uuid;

use crate::queue::{PgJobQueue, PgJobQueueError};

use self::prune::PRUNE_INTERVAL;

/// The coalesce key of the one `prune_attempts` job.
pub const PRUNE_ATTEMPTS_KEY: &str = "prune_attempts";

/// How a handled job ended well: the usage to log and what [`JobQueue::complete`] writes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Done {
    /// The usage report the attempt log keeps.
    pub usage: Value,
    /// The successors, and the delay before the job runs again, if it plans itself again.
    pub successors: Successors,
}

/// The future a [`PlaneJobHandler`] returns: [`Done`], or the outcome the job fails with.
pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<Done, AttemptOutcome>> + Send>>;

/// Runs plane jobs of one kind.
pub trait PlaneJobHandler: Send + Sync {
    /// Runs `job`, outside the queue's lock. The future is dropped, never polled again, when the
    /// job's lease is revoked, so it must leave nothing half-written that a retry cannot redo.
    fn run(&self, job: Job) -> HandlerFuture;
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
    /// The longest wait between take passes, the fallback when a notification is lost, and the
    /// wait before the notification connection is opened again.
    pub poll: Duration,
    /// The most jobs that run at once.
    pub max_running: u32,
}

impl Default for Timings {
    /// A lease of 60 s, renewed every 10 s, an expiry tick of 10 s, a poll of 5 s and four
    /// running jobs.
    fn default() -> Self {
        Self {
            lease: Duration::from_secs(60),
            renew: Duration::from_secs(10),
            expiry_tick: Duration::from_secs(10),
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
    /// Planning the `prune_attempts` job at start.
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
    /// The notification connection failed; the take loop polls until it is open again.
    ListenFailed(&'a tokio_postgres::Error),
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
        outcome: AttemptOutcome,
        /// What follows.
        decision: RetryDecision,
    },
    /// An expiry took back a job whose lost attempt exhausted its retries; it waits for its
    /// escalation.
    Exhausted(&'a JobId),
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
    /// Asks the re-open task to re-open an exhausted `prune_attempts` job. A request made while
    /// the task is busy is kept, so none is lost.
    reopen_prune: Notify,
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
    /// Starts an executor on `queue` under a fresh holder `plane:<uuid>`. It plans the
    /// `prune_attempts` job once, then takes the jobs of the kinds of `handlers`, runs each under
    /// its handler and ends it under `retries`, with the timings of `timings`. It listens for
    /// `NOTIFY msw_jobs` on a connection of its own to the database of `listen`. Every failure is
    /// given to `report`, and the step tried again.
    pub fn start(
        queue: PgJobQueue,
        listen: Config,
        handlers: Handlers,
        retries: RetrySettings,
        timings: Timings,
        report: impl Fn(&ExecutorReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        let holder = Holder::Plane(Uuid::now_v7().to_string());
        let shared = Arc::new(Shared {
            queue,
            handlers,
            retries,
            timings,
            holder: holder.clone(),
            report: Arc::new(report),
            running: Arc::default(),
            reopen_prune: Notify::new(),
        });
        let notify = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(listen, Arc::clone(&notify), timings.poll, {
            let report = Arc::clone(&shared.report);
            move |error: &tokio_postgres::Error| report(&ExecutorReport::ListenFailed(error))
        }));
        tasks.spawn(take_loop(Arc::clone(&shared), Arc::clone(&notify)));
        tasks.spawn(renew_loop(Arc::clone(&shared)));
        tasks.spawn(overdue_loop(Arc::clone(&shared)));
        tasks.spawn(reopen_loop(Arc::clone(&shared)));
        tasks.spawn(expiry_loop(shared));
        Self { holder, tasks }
    }

    /// The holder this executor takes leases as.
    pub fn holder(&self) -> &Holder {
        &self.holder
    }
}

/// The `prune_attempts` job, plane-wide, under [`PRUNE_ATTEMPTS_KEY`].
pub fn prune_attempts_job() -> NewJob {
    NewJob {
        scope: NewJobScope::Plane,
        kind: Kind::Job(JobKind::PruneAttempts),
        executor: Executor::Plane,
        requirements: Value::Object(serde_json::Map::new()),
        payload: Value::Object(serde_json::Map::new()),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(PRUNE_ATTEMPTS_KEY.to_owned()),
    }
}

/// Plans the `prune_attempts` job unless a job already holds its key, and re-opens it at once
/// when it holds it exhausted, trying again every `poll` until the queue answers.
async fn plan_prune(shared: &Shared) {
    loop {
        match shared
            .queue
            .insert(vec![prune_attempts_job()], Vec::new())
            .await
        {
            Ok(_) => return,
            Err(PgJobQueueError::DuplicateCoalesceKey(_)) => {
                if repeat_exhausted_prune(shared, Duration::ZERO).await {
                    return;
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

/// Re-opens the `prune_attempts` job, `after` from the plane's clock, when its retries have run
/// out, as no escalation can be raised for it. Returns false, after reporting, when the queue
/// failed.
async fn repeat_exhausted_prune(shared: &Shared, after: Duration) -> bool {
    let retries = shared.retries.for_kind(Kind::Job(JobKind::PruneAttempts));
    match shared
        .queue
        .repeat_exhausted(PRUNE_ATTEMPTS_KEY, retries, after)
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

/// On each request, re-opens an exhausted `prune_attempts` job [`PRUNE_INTERVAL`] from the
/// plane's clock, trying again every `timings.poll` until the queue answers, so a failed call
/// never stops the pruning. A task of its own, so neither a handler nor the expiry tick waits on
/// it.
async fn reopen_loop(shared: Arc<Shared>) {
    loop {
        shared.reopen_prune.notified().await;
        while !repeat_exhausted_prune(&shared, PRUNE_INTERVAL).await {
            tokio::time::sleep(shared.timings.poll).await;
        }
    }
}

/// Plans `prune_attempts`, then takes and runs jobs until aborted. The handler tasks live in
/// this task's set, so aborting it aborts them too.
async fn take_loop(shared: Arc<Shared>, notify: Arc<Notify>) {
    plan_prune(&shared).await;
    let kinds: Vec<Kind> = shared.handlers.keys().copied().collect();
    let mut jobs: JoinSet<()> = JoinSet::new();
    loop {
        while jobs.try_join_next().is_some() {}
        let busy = u32::try_from(lock(&shared.running).len()).unwrap_or(u32::MAX);
        let free = shared.timings.max_running.saturating_sub(busy);
        if free > 0 && !kinds.is_empty() {
            take_pass(&shared, &kinds, free, &mut jobs).await;
        }
        tokio::select! {
            () = notify.notified() => {}
            () = tokio::time::sleep(shared.timings.poll) => {}
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
        }
    }
}

/// One take of up to `free` jobs of `kinds`, each started in `jobs`.
async fn take_pass(shared: &Arc<Shared>, kinds: &[Kind], free: u32, jobs: &mut JoinSet<()>) {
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
            return;
        }
    };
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

/// Runs one job under `handler` and ends it: complete on [`Done`], fail on an error or a panic.
async fn run_job(shared: Arc<Shared>, handler: Arc<dyn PlaneJobHandler>, job: Job, fence: Fence) {
    let _unregister = Unregister {
        running: Arc::clone(&shared.running),
        attempt: fence.attempt.0.clone(),
    };
    let id = job.id.clone();
    let kind = job.kind;
    let mut handle = AbortOnDrop(tokio::spawn(handler.run(job)));
    let result = match (&mut handle.0).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => {
            (shared.report)(&ExecutorReport::Panicked(&id));
            Err(AttemptOutcome::Failed)
        }
        // Aborted from outside: the lease is no longer ours to end.
        Err(_) => return,
    };
    match result {
        Ok(done) => {
            match shared
                .queue
                .complete(
                    fence,
                    LoggedOutcome::Attempt(AttemptOutcome::Succeeded),
                    done.usage,
                    done.successors,
                )
                .await
            {
                Ok(Fenced::Accepted(_)) => {}
                Ok(Fenced::Stale) => (shared.report)(&ExecutorReport::Stale(&id)),
                Err(error) => (shared.report)(&ExecutorReport::QueueFailed {
                    step: Step::Complete,
                    error: &error,
                }),
            }
        }
        Err(outcome) => {
            let retries: Retries = shared.retries.for_kind(kind);
            match shared
                .queue
                .fail(fence, outcome, Value::Null, retries)
                .await
            {
                Ok(Fenced::Accepted(decision)) => {
                    (shared.report)(&ExecutorReport::Failed {
                        job: &id,
                        outcome,
                        decision,
                    });
                    if decision == RetryDecision::Escalate
                        && kind == Kind::Job(JobKind::PruneAttempts)
                    {
                        shared.reopen_prune.notify_one();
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

/// Takes back every expired lease each `timings.expiry_tick`, the first a tick after the start,
/// reporting each exhausted job.
async fn expiry_loop(shared: Arc<Shared>) {
    let mut ticks = tokio::time::interval(shared.timings.expiry_tick);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first pass is one tick after the start, as every later one is a tick after the last.
    ticks.tick().await;
    loop {
        ticks.tick().await;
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
                // The exhausted job may be `prune_attempts`, which no escalation can restart.
                if exhausted {
                    shared.reopen_prune.notify_one();
                }
            }
            Err(error) => (shared.report)(&ExecutorReport::QueueFailed {
                step: Step::Expire,
                error: &error,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Step, Timings};

    #[test]
    fn the_default_timings_are_the_documented_ones() {
        let timings = Timings::default();
        assert_eq!(timings.lease, Duration::from_secs(60));
        assert_eq!(timings.renew, Duration::from_secs(10));
        assert_eq!(timings.expiry_tick, Duration::from_secs(10));
        assert_eq!(timings.poll, Duration::from_secs(5));
        assert_eq!(timings.max_running, 4);
        assert_eq!(timings.renew_deadline(), Duration::from_secs(50));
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
