//! The job-log follower: every plane instance runs one [`JobLogFollower`], which appends a
//! `plane.job_changed` event to the watch log for each job-log row that names a plane job, on
//! each `NOTIFY msw_job_log` and every tick.
//!
//! - **The pass.** [`PgWatchLog::follow_job_log`] is one READ COMMITTED transaction. It locks
//!   the one-row checkpoint, `mintswarm.job_log_follower`, in a statement of its own, reads the
//!   next rows after it, appends their events through `append_locked`, moves the checkpoint to
//!   the last row read and commits. The events commit with the checkpoint, so a crash repeats a
//!   whole batch or none of it, and a second instance waits on the row and then reads on from
//!   there: each row gives its event exactly once, whatever the watch log has pruned. The
//!   delivery key is the second guard.
//! - **No row is skipped.** `item_seq` order is the job log's commit order, so no row below one
//!   already read commits later. Rows that name no plane job are read too, so the checkpoint
//!   passes them, and give no event.
//! - **Locks.** The checkpoint row, then the watch log's lock; never the job queue's lock or the
//!   job log's head.
//! - **What a row says of its job.** An interaction's record, which outlives its job, gives its
//!   kind and its issue or pull request, whether or not the job is live, and the item also when
//!   this plane does not know the kind's name. Of any other job, a live one gives its kind and,
//!   through its work item, its item. One already gone gives those of its newest attempt, an item
//!   only for a kind that always has one and for an `effect`, which has an issue with a work item
//!   or without. A kind name this plane does not know gives no kind: a
//!   live job still gives its item, and a job already gone gives none. A job found in none of the
//!   three gives no kind and no item. So no row's content makes a pass fail.
//!
//! Dropping the [`JobLogFollower`] aborts its tasks.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, JobId, PrNumber};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::JobKind;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_postgres::{Config, Row};
use uuid::Uuid;

use super::job_changed::{Change, ItemNumber, event};
use super::merge_refused::PlaneEvent;
use super::postgres::{PgWatchLog, PgWatchLogError, Tx, append_locked, get};
use crate::executor::listen;
use crate::job_log::CHANNEL;
use crate::queue::tracker_repository;

/// How many job-log rows one pass reads at most.
///
/// A batch of `n` events holds the watch log's lock for about `3n + 1` round trips to the
/// database. A `reconcile` or `reconcile_pull` that waits for that lock holds the job queue's
/// lock meanwhile, and waits for one batch. Another queue transaction can wait for one batch per
/// event-appending reconcile ahead of it, so the batch is small.
pub const JOB_LOG_BATCH: u32 = 4;

/// How often the follower runs a pass without a notification: the fallback when one is lost, and
/// what tries a failed pass again.
pub const JOB_LOG_TICK: Duration = Duration::from_secs(10);

/// Locks the checkpoint row and reads the `item_seq` of the last row passed.
const LOCK_CHECKPOINT: &str = "SELECT item_seq FROM mintswarm.job_log_follower FOR UPDATE";

/// Moves the checkpoint to `$1`.
const MOVE_CHECKPOINT: &str = "UPDATE mintswarm.job_log_follower SET item_seq = $1::uuid";

/// The next `$2` job-log rows after `$1`, in order, each with whether its job is live, the job's
/// kind and its issue's or pull request's number, from the interaction's record, or else from the
/// live job and its work item, or else from the job's newest attempt, the repository of that
/// number, the record's own in lower case for a pull request and the project's tracker repository,
/// empty when there is none, for an issue, whether there is a record, and whether the number is a
/// pull request's.
const ROWS_AFTER: &str = concat!(
    "SELECT l.item_seq, l.job_id, l.kind, j.id IS NOT NULL, coalesce(i.kind, j.kind, a.kind), \
     coalesce(i.issue, i.pull, w.issue, a.issue), coalesce(lower(i.repository), ",
    tracker_repository!(),
    "), i.job_id IS NOT NULL, i.pull IS NOT NULL \
     FROM (SELECT item_seq, job_id, kind FROM mintswarm.job_log \
     WHERE item_seq > $1::uuid ORDER BY item_seq LIMIT $2::bigint) l \
     LEFT JOIN mintswarm.interactions i ON i.job_id = l.job_id \
     LEFT JOIN mintswarm.jobs j ON j.id = l.job_id \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     LEFT JOIN LATERAL (SELECT t.kind, t.project_id, t.issue FROM mintswarm.job_attempts t \
     WHERE j.id IS NULL AND t.job_id = l.job_id ORDER BY t.id DESC LIMIT 1) a ON true \
     LEFT JOIN mintswarm.projects p \
     ON p.project_id = coalesce(i.project_id, w.project_id, a.project_id) \
     ORDER BY l.item_seq"
);

/// Whether the number of the newest attempt of a job of `kind` is its item's, once the job has gone.
/// A `reconcile`'s may be of another repository and a `reconcile_pull`'s is a pull request's, while
/// an `effect` always runs for an issue of the tracker.
fn attempt_names_item(kind: Kind) -> bool {
    kind == Kind::Job(JobKind::Effect) || !kind.may_lack_work_item()
}

/// The change a row of [`ROWS_AFTER`] tells of, or `None` when it names no plane job.
fn change(row: &Row) -> Result<Option<Change>, PgWatchLogError> {
    let Some(job) = get::<Option<i64>>(row, 1)? else {
        return Ok(None);
    };
    let live: bool = get(row, 3)?;
    let job_kind = get::<Option<&str>>(row, 4)?.and_then(Kind::from_str_name);
    let repository: String = get(row, 6)?;
    let recorded: bool = get(row, 7)?;
    let is_pull: bool = get(row, 8)?;
    let item = get::<Option<i64>>(row, 5)?
        .and_then(|number| u64::try_from(number).ok())
        .filter(|_| recorded || live || job_kind.is_some_and(attempt_names_item))
        .map(|number| {
            let number = if is_pull {
                ItemNumber::PullRequest(PrNumber(number))
            } else {
                ItemNumber::Issue(IssueNumber(number))
            };
            (repository, number)
        });
    Ok(Some(Change {
        job: JobId(job.to_string()),
        item_seq: get(row, 0)?,
        row_kind: get(row, 2)?,
        job_kind,
        item,
    }))
}

impl PgWatchLog {
    /// One pass of the job-log follower, as the module doc describes: appends the
    /// `plane.job_changed` events of the next job-log rows after the checkpoint, at most `limit`
    /// of them, with the items' web addresses on `git`, moves the checkpoint past them, and
    /// returns how many rows it read. An event's `at` is the time of its append, never the
    /// row's, because retention prunes by `at` a prefix of the log.
    pub async fn follow_job_log(
        &self,
        git: &GitHost,
        limit: u32,
    ) -> Result<usize, PgWatchLogError> {
        let tx = Tx::new(&self.pool, self.limit()).await?;
        let result = self.follow_in(&tx, git, limit).await;
        tx.finish(result).await
    }

    async fn follow_in(
        &self,
        tx: &Tx,
        git: &GitHost,
        limit: u32,
    ) -> Result<usize, PgWatchLogError> {
        tx.batch(&self.lock_prologue()).await?;
        let checkpoint = tx.query_one(LOCK_CHECKPOINT, &[]).await?;
        // Nil sorts below every `item_seq`.
        let after = get::<Option<Uuid>>(&checkpoint, 0)?.unwrap_or_else(Uuid::nil);
        let rows = tx.query(ROWS_AFTER, &[&after, &i64::from(limit)]).await?;
        let Some(last) = rows.last() else {
            return Ok(0);
        };
        let last: Uuid = get(last, 0)?;
        let mut events = Vec::new();
        for row in &rows {
            events.extend(change(row)?.map(|change| event(git, &change)));
        }
        for PlaneEvent { event, delivery } in events {
            append_locked(
                tx.client(),
                event,
                Vec::new(),
                Some(delivery),
                SystemTime::now(),
            )
            .await?;
        }
        tx.execute(MOVE_CHECKPOINT, &[&last]).await?;
        Ok(rows.len())
    }
}

/// What the job-log follower reports.
#[derive(Debug)]
pub enum JobLogReport<'a> {
    /// A pass failed; the next notification or tick tries the same rows again.
    PassFailed(&'a PgWatchLogError),
    /// The notification connection failed or got no answer;
    /// the tick runs the passes until it is open again.
    ListenFailed(&'a listen::ListenError),
}

/// A running job-log follower. Dropping it aborts its tasks.
pub struct JobLogFollower {
    tasks: JoinSet<()>,
}

impl std::fmt::Debug for JobLogFollower {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobLogFollower")
            .field("tasks", &self.tasks.len())
            .finish()
    }
}

impl JobLogFollower {
    /// Starts the loop on the watch log `log` opens: once it has opened, passes of
    /// [`JOB_LOG_BATCH`] rows at once, until one reads fewer, then again on each notification on
    /// a connection of its own to the database of `listen`, and every `tick`. The items' web
    /// addresses are on `git`. Every failure is given to `report`.
    pub fn start(
        log: impl Future<Output = PgWatchLog> + Send + 'static,
        listen: Config,
        git: GitHost,
        tick: Duration,
        report: impl Fn(&JobLogReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        let report = Arc::new(report);
        let notify = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(
            listen,
            CHANNEL,
            Arc::clone(&notify),
            tick,
            {
                let report = Arc::clone(&report);
                move |error: &listen::ListenError| report(&JobLogReport::ListenFailed(error))
            },
        ));
        tasks.spawn(async move {
            let log = log.await;
            loop {
                match log.follow_job_log(&git, JOB_LOG_BATCH).await {
                    Ok(read) if read >= JOB_LOG_BATCH as usize => continue,
                    Ok(_) => {}
                    Err(error) => report(&JobLogReport::PassFailed(&error)),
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
