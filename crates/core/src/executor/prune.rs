//! The `prune_attempts` handler: deletes the attempt log's rows older than
//! [`ATTEMPT_LOG_RETENTION`], then plans the job again [`PRUNE_INTERVAL`] later (design §5.5 of
//! #753). The `prune_job_log` handler: folds each attempt whose job-log events are all older than
//! [`JOB_LOG_RETENTION`] into one summary row, then plans the job again [`PRUNE_INTERVAL`] later
//! (design §5.3 of #155). The `prune_runners` handler: deletes the runners offline for more than
//! [`RUNNER_OFFLINE_RETENTION`], then plans the job again [`PRUNE_INTERVAL`] later (#234). Each
//! job is re-opened with the same id and key, so exactly one of each stays queued.

use std::time::Duration;

use mintswarm_proto::job::queue::{AttemptFailure, Job, Successors};
use serde_json::json;

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::job_log::PgJobLog;
use crate::queue::PgJobQueue;
use crate::registry::PgRegistry;

/// How long the attempt log keeps a row after its attempt ended: 30 days.
pub const ATTEMPT_LOG_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long the job log keeps an attempt's events after its newest one: 90 days.
pub const JOB_LOG_RETENTION: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// How long a runner may go unseen before the cleanup removes it: 14 days.
pub const RUNNER_OFFLINE_RETENTION: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// How long after one prune the next runs: one day.
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The handler of `prune_attempts` on one queue.
#[derive(Clone, Debug)]
pub struct PruneAttempts {
    queue: PgJobQueue,
}

impl PruneAttempts {
    /// The handler that prunes the attempt log of `queue`.
    pub fn new(queue: PgJobQueue) -> Self {
        Self { queue }
    }
}

impl PlaneJobHandler for PruneAttempts {
    fn run(&self, _job: Job) -> HandlerFuture {
        let queue = self.queue.clone();
        Box::pin(async move {
            let deleted = queue
                .prune_attempts(ATTEMPT_LOG_RETENTION)
                .await
                .map_err(|_| AttemptFailure::failed())?;
            Ok(Done {
                usage: json!({ "deleted": deleted }),
                successors: Successors {
                    repeat_after: Some(PRUNE_INTERVAL),
                    ..Successors::default()
                },
                facts: Vec::new(),
            })
        })
    }
}

/// The handler of `prune_job_log`: the plane's clock from `queue`, the fold on `log`.
#[derive(Clone, Debug)]
pub struct PruneJobLog {
    queue: PgJobQueue,
    log: PgJobLog,
}

impl PruneJobLog {
    /// The handler that folds `log`'s old attempts, cut by `queue`'s clock.
    pub fn new(queue: PgJobQueue, log: PgJobLog) -> Self {
        Self { queue, log }
    }
}

impl PlaneJobHandler for PruneJobLog {
    fn run(&self, _job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move {
            let now = handler
                .queue
                .plane_time()
                .await
                .map_err(|_| AttemptFailure::failed())?;
            let pruned = handler
                .log
                .prune(now, JOB_LOG_RETENTION)
                .await
                .map_err(|_| AttemptFailure::failed())?;
            Ok(Done {
                usage: json!({ "deleted": pruned.deleted, "summaries": pruned.summaries }),
                successors: Successors {
                    repeat_after: Some(PRUNE_INTERVAL),
                    ..Successors::default()
                },
                facts: Vec::new(),
            })
        })
    }
}

/// The handler of `prune_runners` on one registry.
#[derive(Clone, Debug)]
pub struct PruneRunners {
    registry: PgRegistry,
}

impl PruneRunners {
    /// The handler that removes `registry`'s offline runners.
    pub fn new(registry: PgRegistry) -> Self {
        Self { registry }
    }
}

impl PlaneJobHandler for PruneRunners {
    fn run(&self, _job: Job) -> HandlerFuture {
        let registry = self.registry.clone();
        Box::pin(async move {
            let deleted = registry
                .prune_offline(RUNNER_OFFLINE_RETENTION)
                .await
                .map_err(|_| AttemptFailure::failed())?;
            Ok(Done {
                usage: json!({ "deleted": deleted }),
                successors: Successors {
                    repeat_after: Some(PRUNE_INTERVAL),
                    ..Successors::default()
                },
                facts: Vec::new(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        ATTEMPT_LOG_RETENTION, JOB_LOG_RETENTION, PRUNE_INTERVAL, RUNNER_OFFLINE_RETENTION,
    };

    #[test]
    fn a_runner_is_kept_fourteen_days_offline() {
        assert_eq!(RUNNER_OFFLINE_RETENTION, Duration::from_secs(14 * 86_400));
    }

    #[test]
    fn the_job_log_keeps_ninety_days() {
        assert_eq!(JOB_LOG_RETENTION, Duration::from_secs(90 * 86_400));
    }

    #[test]
    fn the_retention_is_thirty_days_and_the_interval_one() {
        assert_eq!(ATTEMPT_LOG_RETENTION, Duration::from_secs(30 * 86_400));
        assert_eq!(PRUNE_INTERVAL, Duration::from_secs(86_400));
    }
}
