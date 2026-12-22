//! The assigner loop: every plane instance runs one [`Assigner`], which calls
//! [`JobQueue::assign`] on each `NOTIFY msw_jobs` and every tick (design §8.2 of #753). The
//! pass's own lock-free probe keeps a pass with nothing to do off the lock, and a pass that
//! decides nothing rolls back, so it wakes no one. Presence writes notify only when an input of
//! `fits` changed, so a runner that appears, or whose throttle or budget clears, wakes it.
//!
//! Given [`DirectiveEvents`], the loop appends a `plane.directive_pending` event for each job a
//! committed pass raised a `capacity` job for and the offer rule accepts (design #577, §7). The
//! append runs after the pass's transaction, on a task of its own, so assignment never waits on
//! the watch store: the task waits until the watch log has opened, reads the raised jobs back
//! with [`pending_events`], and appends each event. A lost append is covered by the session's
//! own pull of its directives. So are the events of a pass whose commit got no answer: its
//! `capacity` jobs may be raised, the next pass then finds nothing to raise, and neither appends
//! their events, so the loop logs a warning.
//!
//! Dropping the [`Assigner`] aborts its tasks.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::JobId;
use mintswarm_proto::job::queue::{AssignSettings, Assigned, JobQueue, RetrySettings};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio_postgres::Config;

use crate::executor::listen;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::watch::{PlaneEvents, chain, pending_events};

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// How often the assigner runs a pass without a notification: the fallback when one is lost,
/// and what moves an assignment once its timeout or its runner's liveness runs out.
pub const ASSIGN_TICK: Duration = Duration::from_secs(10);

/// What the assigner reports.
#[derive(Debug)]
pub enum AssignerReport<'a> {
    /// A pass failed; the next notification or tick tries again.
    QueueFailed(&'a PgJobQueueError),
    /// The notification connection failed or got no answer;
    /// the tick runs the passes until it is open again.
    ListenFailed(&'a listen::ListenError),
    /// A pass changed something.
    Assigned(&'a Assigned),
    /// A pass's directive events failed: reading the raised jobs back when `delivery` is
    /// `None`, or appending the event of that delivery key. No retry follows; the session's
    /// pull finds the directive.
    DirectiveEventFailed {
        /// The failed event's delivery key; `None` when the read failed.
        delivery: Option<&'a str>,
        /// The error, with its sources.
        error: &'a str,
    },
}

/// Where the assigner's `plane.directive_pending` events go: the open of the [`PlaneEvents`]
/// they are appended through, which the events of passes before it resolves wait for, and the
/// git host the issues' web addresses name.
pub struct DirectiveEvents {
    /// Gives the appender once the watch log has opened.
    pub open: Pin<Box<dyn Future<Output = PlaneEvents> + Send>>,
    /// The git host of the issues' web addresses.
    pub git: GitHost,
}

impl std::fmt::Debug for DirectiveEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectiveEvents")
            .field("git", &self.git)
            .finish_non_exhaustive()
    }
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

type Report = Arc<dyn Fn(&AssignerReport<'_>) + Send + Sync>;

impl Assigner {
    /// Starts the loop on `queue` under `settings`: a pass at once, then one on each
    /// notification on a connection of its own to the database of `listen`, and one every
    /// `tick`. Every failure and every pass that changed something is given to `report`.
    ///
    /// With `events`, a task awaits `events.open`, and after each pass whose `capacity_raised`
    /// is not empty the loop spawns a task that waits for that appender, reads the raised jobs
    /// with [`pending_events`] under `settings.retries`, and appends each event in turn,
    /// reporting a failed read or append as [`AssignerReport::DirectiveEventFailed`] and still
    /// appending the rest. When the open's task ends without an appender, the waiting tasks end
    /// without reading. Without `events`, no event is appended.
    pub fn start(
        queue: PgJobQueue,
        listen: Config,
        settings: AssignSettings,
        tick: Duration,
        events: Option<DirectiveEvents>,
        report: impl Fn(&AssignerReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        let report: Report = Arc::new(report);
        let notify = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(
            listen,
            listen::QUEUE_CHANNEL,
            Arc::clone(&notify),
            tick,
            {
                let report = Arc::clone(&report);
                move |error: &listen::ListenError| report(&AssignerReport::ListenFailed(error))
            },
        ));
        let sink = events.map(|DirectiveEvents { open, git }| {
            let (sender, receiver) = watch::channel(None);
            tasks.spawn(async move {
                let appender = open.await;
                // The receivers outlive this task, so the value stays readable.
                let _ = sender.send(Some(appender));
            });
            (receiver, git)
        });
        tasks.spawn(async move {
            let mut appends = JoinSet::new();
            loop {
                match queue.assign(settings.clone()).await {
                    Ok(assigned) if assigned.is_empty() => {}
                    Ok(assigned) => {
                        report(&AssignerReport::Assigned(&assigned));
                        if let Some((receiver, git)) = &sink
                            && !assigned.capacity_raised.is_empty()
                        {
                            appends.spawn(append_events(
                                receiver.clone(),
                                queue.clone(),
                                git.clone(),
                                assigned.capacity_raised,
                                settings.retries.clone(),
                                Arc::clone(&report),
                            ));
                        }
                    }
                    Err(error) => {
                        if sink.is_some()
                            && let PgJobQueueError::Unanswered(missing) = &error
                            && missing.may_have_committed()
                        {
                            tracing::warn!(target: "assigner", %error,
                                "capacity jobs may be raised without their \
                                 plane.directive_pending events");
                        }
                        report(&AssignerReport::QueueFailed(&error));
                    }
                }
                while appends.try_join_next().is_some() {}
                tokio::select! {
                    () = notify.notified() => {}
                    () = tokio::time::sleep(tick) => {}
                }
            }
        });
        Self { tasks }
    }
}

/// Waits for the appender in `sink`, then appends the `plane.directive_pending` events of the
/// jobs in `raised`, as [`Assigner::start`] describes.
async fn append_events(
    mut sink: watch::Receiver<Option<PlaneEvents>>,
    queue: PgJobQueue,
    git: GitHost,
    raised: Vec<JobId>,
    retries: RetrySettings,
    report: Report,
) {
    let appender = match sink.wait_for(Option::is_some).await {
        Ok(appender) => appender.clone(),
        Err(_) => return,
    };
    let Some(appender) = appender else {
        return;
    };
    let events = match pending_events(&queue, &git, &raised, &retries).await {
        Ok(events) => events,
        Err(error) => {
            report(&AssignerReport::DirectiveEventFailed {
                delivery: None,
                error: &chain(&error),
            });
            return;
        }
    };
    for event in events {
        let delivery = event.delivery.clone();
        if let Err(error) = appender(event).await {
            report(&AssignerReport::DirectiveEventFailed {
                delivery: Some(&delivery),
                error: &error,
            });
        }
    }
}
