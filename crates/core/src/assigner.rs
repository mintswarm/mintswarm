//! The assigner loop: every plane instance runs one [`Assigner`], which calls
//! [`JobQueue::assign`] on each `NOTIFY msw_jobs` and every tick (design §8.2 of #753). The
//! pass's own lock-free probe keeps a pass with nothing to do off the lock, and a pass that
//! decides nothing rolls back, so it wakes no one. Presence writes notify only when an input of
//! `fits` changed, so a runner that appears, or whose throttle or budget clears, wakes it.
//!
//! **Failure handling**: every pass failure and successful assignment is reported via the
//! `report` callback with context about the error type and timing, allowing supervisors
//! to distinguish transient failures from persistent ones and trigger appropriate recovery.
//!
//! Dropping the [`Assigner`] aborts its tasks.

use std::sync::Arc;
use std::time::Duration;

use mintswarm_proto::job::queue::{AssignSettings, Assigned, JobQueue};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_postgres::Config;

use crate::executor::listen;
use crate::queue::{PgJobQueue, PgJobQueueError};

/// How often the assigner runs a pass without a notification: the fallback when one is lost,
/// and what moves an assignment once its timeout or its runner's liveness runs out.
pub const ASSIGN_TICK: Duration = Duration::from_secs(10);

/// What the assigner reports.
#[derive(Debug)]
pub enum AssignerReport<'a> {
    /// A pass failed; the next notification or tick tries again.
    QueueFailed(&'a PgJobQueueError),
    /// The notification connection failed; the tick runs the passes until it is open again.
    ListenFailed(&'a tokio_postgres::Error),
    /// A pass changed something.
    Assigned(&'a Assigned),
}

/// A running assigner loop. Dropping it aborts its tasks.
pub struct Assigner {
    tasks: JoinSet<()>,
}

impl std::fmt::Debug for Assigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Assigner")
            .field("tasks", &self.tasks.len())
            .finish()
    }
}

impl Assigner {
    /// Starts the loop on `queue` under `settings`: a pass at once, then one on each
    /// notification on a connection of its own to the database of `listen`, and one every
    /// `tick`. Every failure and every pass that changed something is given to `report`.
    pub fn start(
        queue: PgJobQueue,
        listen: Config,
        settings: AssignSettings,
        tick: Duration,
        report: impl Fn(&AssignerReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        let report: Arc<dyn Fn(&AssignerReport<'_>) + Send + Sync> = Arc::new(report);
        let notify = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(listen, Arc::clone(&notify), tick, {
            let report = Arc::clone(&report);
            move |error: &tokio_postgres::Error| report(&AssignerReport::ListenFailed(error))
        }));
        tasks.spawn(async move {
            loop {
                match queue.assign(settings.clone()).await {
                    Ok(assigned) if assigned.is_empty() => {}
                    Ok(assigned) => report(&AssignerReport::Assigned(&assigned)),
                    Err(error) => report(&AssignerReport::QueueFailed(&error)),
                }
                tokio::select! {
                    () = notify.notified() => {}
                    () = tokio::time::sleep(tick) => {}
                }
            }
        });
        Self { tasks }
    }
}
