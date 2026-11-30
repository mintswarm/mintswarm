//! The `prune_attempts` handler: deletes the attempt log's rows older than
//! [`ATTEMPT_LOG_RETENTION`], then plans the job again [`PRUNE_INTERVAL`] later (design §5.5 of
//! #753). The job is re-opened with the same id and key, so exactly one stays queued.

use std::time::Duration;

use mintswarm_domain::job::AttemptOutcome;
use mintswarm_domain::queue::{Job, Successors};
use serde_json::json;

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::queue::PgJobQueue;

/// How long the attempt log keeps a row after its attempt ended: 30 days.
pub const ATTEMPT_LOG_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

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
                .map_err(|_| AttemptOutcome::Failed)?;
            Ok(Done {
                usage: json!({ "deleted": deleted }),
                successors: Successors {
                    repeat_after: Some(PRUNE_INTERVAL),
                    ..Successors::default()
                },
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{ATTEMPT_LOG_RETENTION, PRUNE_INTERVAL};

    #[test]
    fn the_retention_is_thirty_days_and_the_interval_one() {
        assert_eq!(ATTEMPT_LOG_RETENTION, Duration::from_secs(30 * 86_400));
        assert_eq!(PRUNE_INTERVAL, Duration::from_secs(86_400));
    }
}
