//! The plane's side of a runner's stream: [`RunnerLink`] answers `Hello`, `Claim` and
//! `Heartbeat` from the job queue and the runner presence table (design §8.2 and §8.3 of #753).
//! A stream service calls it; it holds no stream itself.
//!
//! - **Hello** writes the runner's presence for its project, without the lock.
//! - **Claim** is refused for an observer, a draining, paused or throttled runner, and one whose
//!   budget is used up. Otherwise it takes up to `slots` of the jobs assigned to the runner, each
//!   under a lease, and long-polls outside the lock, up to its claim wait, when there are none. A
//!   notification on `msw_jobs`, which an assigner pass that assigns sends, wakes every waiting
//!   claim; the poll is the fallback when one is lost.
//! - **Heartbeat** renews every held attempt with [`JobQueue::renew`], then writes presence. No
//!   presence field can stop the renewal: an unreadable `throttled_until` is stored as throttled
//!   and listed, and a failed presence write is reported in the answer.
//!
//! Dropping the [`RunnerLink`] aborts its listener.

use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::assignment::work_from_payload;
use mintswarm_domain::ids::{JobId, ProjectId, RunnerId};
use mintswarm_domain::job::{AttemptOutcome, Executor};
use mintswarm_domain::plane::{
    Assignment, Fence, Heartbeat, Lease, RunnerInfo, RunnerMode, RunnerState,
};
use mintswarm_domain::queue::{Fenced, Holder, JobQueue, RetrySettings, TakeFilter};
use mintswarm_domain::time::format_utc_seconds;
use serde_json::json;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_postgres::Config;

use crate::executor::listen;
use crate::queue::{PgJobQueue, PgJobQueueError, PresenceWritten};

/// A runner link's timings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSettings {
    /// The lease a claim grants and a heartbeat renews; also the window a runner must have
    /// been seen within to be live.
    pub lease: Duration,
    /// How long a claim with nothing to take waits before it answers `NoWork`.
    pub claim_wait: Duration,
    /// The longest wait between two takes of a waiting claim, the fallback when a notification
    /// is lost, and the wait before the notification connection is opened again.
    pub poll: Duration,
}

/// Why a claim was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimRefusal {
    /// The runner only watches.
    Observer,
    /// The runner is draining.
    Draining,
    /// The runner is paused.
    Paused,
    /// The runner's harness account is throttled.
    Throttled,
    /// One of the runner's budget limits is at or above 100 % and has not reset.
    BudgetExhausted,
}

/// The answer to a claim.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaimAnswer {
    /// The jobs taken, each with its lease.
    Assignments(Vec<Assignment>),
    /// Nothing was assigned within the claim wait.
    NoWork,
    /// The runner may not claim now.
    Refused(ClaimRefusal),
}

/// One held attempt's lease after a heartbeat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseState {
    /// Renewed until this RFC 3339 time, in plane time, never later than the stored expiry.
    Renewed {
        /// The expiry.
        expires_at: String,
    },
    /// The fence is not current: the runner aborts the attempt.
    Revoked,
}

/// The answer to a heartbeat.
#[derive(Debug)]
pub struct HeartbeatAnswer {
    /// One state per held attempt, in the heartbeat's order.
    pub leases: Vec<(Fence, LeaseState)>,
    /// The plane's clock, read before the renewal.
    pub plane_time: SystemTime,
    /// The presence fields that did not read and were stored failing closed, by name.
    pub unreadable: Vec<&'static str>,
    /// The presence write's failure, when it failed; the leases were renewed all the same.
    pub presence_failed: Option<PgJobQueueError>,
}

/// Why a runner link call failed.
#[derive(Debug, thiserror::Error)]
pub enum RunnerLinkError {
    /// The job queue failed.
    #[error("the job queue failed")]
    Queue(#[from] PgJobQueueError),
    /// A claim asked for no slots.
    #[error("a claim must ask for at least one slot")]
    NoSlots,
    /// The runner has no presence row: it has not said hello.
    #[error("runner {} has not said hello", .0.0)]
    UnknownRunner(RunnerId),
}

/// What a runner link reports.
#[derive(Debug)]
pub enum LinkReport<'a> {
    /// The notification connection failed; waiting claims poll until it is open again.
    ListenFailed(&'a tokio_postgres::Error),
    /// A claimed job's payload gave no work, so its attempt failed.
    Undecodable {
        /// The job.
        job: &'a JobId,
        /// Why.
        error: String,
    },
    /// Failing an undecodable job's attempt failed.
    FailFailed {
        /// The job.
        job: &'a JobId,
        /// The error.
        error: &'a PgJobQueueError,
    },
}

/// The plane's side of runner streams, on one plane instance.
pub struct RunnerLink {
    queue: PgJobQueue,
    instance: String,
    settings: LinkSettings,
    retries: RetrySettings,
    wake: Arc<Notify>,
    report: Arc<dyn Fn(&LinkReport<'_>) + Send + Sync>,
    _tasks: JoinSet<()>,
}

impl std::fmt::Debug for RunnerLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerLink")
            .field("instance", &self.instance)
            .field("settings", &self.settings)
            .finish()
    }
}

impl RunnerLink {
    /// Starts a link on `queue` for the plane instance `instance`, with `settings`, failing an
    /// undecodable claimed job under `retries`. It listens for `NOTIFY msw_jobs` on a connection
    /// of its own to the database of `listen`, and wakes every waiting claim on each. Every
    /// failure it does not return is given to `report`.
    pub fn start(
        queue: PgJobQueue,
        listen: Config,
        instance: impl Into<String>,
        settings: LinkSettings,
        retries: RetrySettings,
        report: impl Fn(&LinkReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        let report: Arc<dyn Fn(&LinkReport<'_>) + Send + Sync> = Arc::new(report);
        let wake = Arc::new(Notify::new());
        let heard = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(listen, Arc::clone(&heard), settings.poll, {
            let report = Arc::clone(&report);
            move |error: &tokio_postgres::Error| report(&LinkReport::ListenFailed(error))
        }));
        tasks.spawn({
            let wake = Arc::clone(&wake);
            async move {
                loop {
                    heard.notified().await;
                    wake.notify_waiters();
                }
            }
        });
        Self {
            queue,
            instance: instance.into(),
            settings,
            retries,
            wake,
            report,
            _tasks: tasks,
        }
    }

    /// Writes the presence of the runner `info` describes, registered to `project`.
    pub async fn hello(
        &self,
        project: &ProjectId,
        info: &RunnerInfo,
    ) -> Result<PresenceWritten, RunnerLinkError> {
        Ok(self
            .queue
            .hello_presence(project, info, &self.instance, self.settings.lease)
            .await?)
    }

    /// Renews every attempt `hb` holds, then writes its presence, and answers one lease state
    /// per held attempt with the plane's clock.
    pub async fn heartbeat(&self, hb: &Heartbeat) -> Result<HeartbeatAnswer, RunnerLinkError> {
        let plane_time = self.queue.plane_time().await?;
        let fences: Vec<Fence> = hb
            .held
            .iter()
            .map(|held| Fence {
                attempt: held.attempt.clone(),
                lease_epoch: held.lease_epoch.clone(),
            })
            .collect();
        let revoked = self
            .queue
            .renew(fences.clone(), self.settings.lease)
            .await?;
        let expires_at = rfc3339(plane_time + self.settings.lease);
        let leases = fences
            .into_iter()
            .map(|fence| {
                let state = if revoked.contains(&fence) {
                    LeaseState::Revoked
                } else {
                    LeaseState::Renewed {
                        expires_at: expires_at.clone(),
                    }
                };
                (fence, state)
            })
            .collect();
        let (unreadable, presence_failed) = match self
            .queue
            .heartbeat_presence(hb, &self.instance, self.settings.lease)
            .await
        {
            Ok(Some(written)) if written.throttle_unreadable => (vec!["throttled_until"], None),
            Ok(_) => (Vec::new(), None),
            Err(error) => (Vec::new(), Some(error)),
        };
        Ok(HeartbeatAnswer {
            leases,
            plane_time,
            unreadable,
            presence_failed,
        })
    }

    /// Takes up to `slots` of the jobs assigned to `runner`, each under a lease, waiting up to
    /// the claim wait outside the lock when there are none.
    pub async fn claim(
        &self,
        runner: &RunnerId,
        slots: u32,
    ) -> Result<ClaimAnswer, RunnerLinkError> {
        if slots == 0 {
            return Err(RunnerLinkError::NoSlots);
        }
        let presence = self
            .queue
            .runner_presence(runner)
            .await?
            .ok_or_else(|| RunnerLinkError::UnknownRunner(runner.clone()))?;
        let refusal = match (presence.mode, presence.state) {
            (RunnerMode::Observer, _) => Some(ClaimRefusal::Observer),
            (_, RunnerState::Draining) => Some(ClaimRefusal::Draining),
            (_, RunnerState::Paused) => Some(ClaimRefusal::Paused),
            _ if presence.throttled => Some(ClaimRefusal::Throttled),
            _ if presence.budget_exhausted => Some(ClaimRefusal::BudgetExhausted),
            _ => None,
        };
        if let Some(refusal) = refusal {
            return Ok(ClaimAnswer::Refused(refusal));
        }
        let deadline = Instant::now() + self.settings.claim_wait;
        loop {
            let mut woken = pin!(self.wake.notified());
            woken.as_mut().enable();
            let assignments = self.take(runner, slots).await?;
            if !assignments.is_empty() {
                return Ok(ClaimAnswer::Assignments(assignments));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(ClaimAnswer::NoWork);
            }
            let wait = self.settings.poll.min(deadline - now);
            tokio::select! {
                () = woken => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// One take of up to `slots` of `runner`'s assigned jobs, mapped to assignments; a job whose
    /// payload gives no work fails its attempt and is left out.
    async fn take(
        &self,
        runner: &RunnerId,
        slots: u32,
    ) -> Result<Vec<Assignment>, RunnerLinkError> {
        let filter = TakeFilter {
            executor: Executor::Runner,
            runner: Some(runner.clone()),
            kinds: None,
            limit: slots,
            retries: self.retries.clone(),
        };
        let taken = self
            .queue
            .take(filter, Holder::Runner(runner.clone()), self.settings.lease)
            .await?;
        let mut assignments = Vec::with_capacity(taken.len());
        for taken in taken {
            match work_from_payload(&taken.job, &taken.fence) {
                Ok(work) => {
                    let expires_at = taken
                        .job
                        .lease
                        .as_ref()
                        .map(|lease| rfc3339(lease.expires_at))
                        .unwrap_or_default();
                    assignments.push(Assignment {
                        work,
                        lease: Lease {
                            epoch: taken.fence.lease_epoch.clone(),
                            expires_at,
                        },
                        checkpoint: None,
                    });
                }
                Err(error) => {
                    (self.report)(&LinkReport::Undecodable {
                        job: &taken.job.id,
                        error: error.to_string(),
                    });
                    let retries = self.retries.for_kind(taken.job.kind);
                    let usage = json!({ "error": error.to_string() });
                    match self
                        .queue
                        .fail(taken.fence, AttemptOutcome::Failed, usage, retries)
                        .await
                    {
                        Ok(Fenced::Accepted(_) | Fenced::Stale) => {}
                        Err(error) => (self.report)(&LinkReport::FailFailed {
                            job: &taken.job.id,
                            error: &error,
                        }),
                    }
                }
            }
        }
        Ok(assignments)
    }
}

/// `time` as RFC 3339 in whole seconds, rounded down, so it is never later than `time`.
fn rfc3339(time: SystemTime) -> String {
    let secs = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    format_utc_seconds(secs)
}
