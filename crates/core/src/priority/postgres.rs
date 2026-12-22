//! [`PgPriority`]: a project's priority columns in Postgres, read without a lock for a pass's
//! due set, and recomputed and written in one locked transaction of the job queue.
//!
//! The reads take no lock: the clock is one statement under the queue's statement limit, and the
//! jobs and the edges are read in one [`Snapshot`](crate::queue::Snapshot) of the queue, so they
//! come from one committed state. A read with no answer within the limit is
//! [`PgPriorityError::Unanswered`], and its connection is closed.

#[cfg(all(test, feature = "pg-tests"))]
mod reads_test;
#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use deadpool_postgres::PoolError;
use mintswarm_domain::field::FieldRead;
use mintswarm_domain::ids::{IssueNumber, ProjectId, WorkItemId};
use mintswarm_domain::priority::{Priority, PrioritySource};
use mintswarm_proto::job::queue::{Coalesced, NewJob};
use serde_json::{Map, Value};
use tokio_postgres::Row;

use super::{Links, Pass, PriorityChanged, StoredJob, Update, recompute, sql};
use crate::job_log::{PgJobLog, PgJobLogError};
use crate::queue::{
    LimitedClient, LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure, Unanswered, tx_error,
};

/// Why a [`PgPriority`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgPriorityError {
    /// No connection could be taken from the pool.
    #[error("no connection to the priority store's database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the priority store's database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The job queue's lock wait ran out; the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer a read or the locked transaction in time, and the connection
    /// is closed; a commit with no answer may have happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The locked transaction could not begin.
    #[error("the job queue failed")]
    Queue(#[source] PgJobQueueError),
    /// A stored value is not of its type, or a value does not fit its column.
    #[error("a priority value is out of range: {0}")]
    OutOfRange(String),
}

impl From<TxError> for PgPriorityError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
            TxError::Unanswered(error) => Self::Unanswered(error),
            error @ TxError::LogId(_) => Self::OutOfRange(error.to_string()),
        }
    }
}

impl TxFailure for PgPriorityError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) | Self::Queue(_) | Self::Unanswered(_) => false,
            Self::OutOfRange(_) => true,
        }
    }
}

/// A project's open work-item jobs and edges as read without a lock, with the issues due for a
/// read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The open work-item jobs, by issue and id.
    pub jobs: Vec<StoredJob>,
    /// The edges between rows of the project's repository.
    pub links: Links,
    /// The issues with a job never read or read longer ago than the due window.
    pub due: BTreeSet<IssueNumber>,
}

/// What one locked recompute wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The jobs whose columns changed.
    pub written: usize,
    /// The `priority_changed` events appended, in job order.
    pub events: Vec<PriorityChanged>,
}

/// The priority columns of a project's jobs in Postgres, on the job queue's database.
#[derive(Clone, Debug)]
pub struct PgPriority {
    queue: PgJobQueue,
    log: PgJobLog,
}

impl PgPriority {
    /// The store on `queue`'s database, appending its events to `log`.
    pub fn new(queue: PgJobQueue, log: PgJobLog) -> Self {
        Self { queue, log }
    }

    /// The database clock, which stamps each reading just before its request.
    pub async fn clock(&self) -> Result<SystemTime, PgPriorityError> {
        let object = self
            .queue
            .pool()
            .get()
            .await
            .map_err(PgPriorityError::Pool)?;
        let client = LimitedClient::new(object, self.queue.bounds().statement_limit());
        let statement = client.prepare_cached(sql::CLOCK).await.map_err(tx_error)?;
        let row = client.query_one(&statement, &[]).await.map_err(tx_error)?;
        row.try_get(0).map_err(PgPriorityError::Postgres)
    }

    /// The open work-item jobs of `project` and its edges in `repository`, read without a lock
    /// in one snapshot, with the issues whose jobs were never read or read more than `due` ago.
    pub async fn snapshot(
        &self,
        project: &ProjectId,
        repository: &str,
        due: Duration,
    ) -> Result<Snapshot, PgPriorityError> {
        let snapshot = self.queue.begin_snapshot().await?;
        let result = read(snapshot.client(), project, repository, due).await;
        snapshot.end(result).await
    }

    /// Recomputes the priority columns of `project`'s open work-item jobs under `pass`, in one
    /// locked transaction of the job queue: re-reads the jobs and the edges in `repository`,
    /// runs [`recompute`], and writes the jobs whose columns change. Their `priority_changed`
    /// events are appended once the transaction commits, each timed by its write. When the commit
    /// gets no answer the columns may be written with none of the events: the next pass, which
    /// then finds nothing to change, appends none either.
    ///
    /// Each event is appended in a transaction of its own. An append that fails is logged and
    /// the pass goes on to the next event, except an append that got no answer: the database
    /// has gone silent, so the pass appends no more events rather than wait once for each, and
    /// the event it stopped at may be stored.
    ///
    /// Only the priority columns and `jobs.priority` of work-item jobs are written: no status,
    /// lease or attempt, and no service job.
    pub async fn apply(
        &self,
        project: &ProjectId,
        repository: &str,
        pass: &Pass<'_>,
    ) -> Result<Applied, PgPriorityError> {
        let repository = repository.to_ascii_lowercase();
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(PgPriorityError::Queue)?;
        let result = write_in(&tx, project, &repository, pass).await;
        let written = tx.finish(result).await.inspect_err(|error| {
            if let PgPriorityError::Unanswered(unanswered) = error
                && unanswered.may_have_committed()
            {
                tracing::warn!(target: "priority", project = %project.0, %error,
                    "the priority levels may be written without their priority_changed events");
            }
        })?;
        let mut applied = Applied {
            written: written.len(),
            events: Vec::new(),
        };
        for (update, at) in written {
            let Some(changed) = update.changed else {
                continue;
            };
            let event = changed.event(project.clone(), update.issue.clone(), at);
            if let Err(error) = self.log.append(event).await {
                tracing::warn!(target: "priority", project = %project.0, job = update.job,
                    %error, "{}", append_warning(&error));
                if stops_the_pass(&error) {
                    break;
                }
                continue;
            }
            applied.events.push(changed);
        }
        Ok(applied)
    }

    /// Coalesces `job`, a project's `priority_read`, with payload `{mark: <the clock>}` in the
    /// caller's locked transaction `tx`, unless no job holds its key, or the holder is waiting
    /// with `mark` already in its payload, either of which costs no write. With no holder the
    /// project's reads are not served here: the loader plans the job of every project it
    /// serves, and the job repeats for good, so a mark never inserts one. A leased holder is
    /// coalesced all the same: its attempt may have read the issue before the change, and the
    /// new value differs from the payload it took, so its completion carries the mark into its
    /// next run. Gives whether it wrote.
    pub(crate) async fn mark_in(
        tx: &LockedTx,
        mut job: NewJob,
        mark: &str,
    ) -> Result<bool, PgJobQueueError> {
        let Some(key) = job.coalesce_key.clone() else {
            return Err(PgJobQueueError::NoCoalesceKey(job.kind));
        };
        let Some(row) = tx.query_opt(sql::MARKED, &[&key, &mark]).await? else {
            return Ok(false);
        };
        let status: String = row.try_get(0).map_err(PgJobQueueError::Postgres)?;
        let marked: bool = row.try_get(1).map_err(PgJobQueueError::Postgres)?;
        if marked && status != "JOB_STATUS_LEASED" {
            return Ok(false);
        }
        let value: i64 = tx
            .query_one(sql::MARK_VALUE, &[])
            .await?
            .try_get(0)
            .map_err(PgJobQueueError::Postgres)?;
        let mut payload = match job.payload {
            Value::Object(payload) => payload,
            _ => Map::new(),
        };
        payload.insert(mark.to_owned(), Value::from(value));
        job.payload = Value::Object(payload);
        let coalesced = PgJobQueue::coalesce_in(tx, job).await?;
        Ok(!matches!(coalesced, Coalesced::Unchanged(_)))
    }
}

/// The warning of a `priority_changed` event whose append failed with `error`.
fn append_warning(error: &PgJobLogError) -> &'static str {
    match (error.may_have_committed(), stops_the_pass(error)) {
        (true, _) => {
            "the priority_changed event may be stored in the job log; the pass appends no more events"
        }
        (false, true) => {
            "the priority_changed event cannot be appended to the job log; the pass appends no more events"
        }
        (false, false) => "the priority_changed event cannot be appended to the job log",
    }
}

/// Whether an append that failed with `error` stops the pass: the database did not answer, so
/// each further append would only wait as long again.
fn stops_the_pass(error: &PgJobLogError) -> bool {
    matches!(error, PgJobLogError::Unanswered(_))
}

/// The locked part of [`PgPriority::apply`]: each written update with the time of its write.
async fn write_in(
    tx: &LockedTx,
    project: &ProjectId,
    repository: &str,
    pass: &Pass<'_>,
) -> Result<Vec<(Update, SystemTime)>, PgPriorityError> {
    let zero = 0.0_f64;
    let jobs = tx
        .query(sql::JOBS, &[&project.0, &zero])
        .await?
        .iter()
        .map(stored_job)
        .collect::<Result<Vec<_>, _>>()?;
    let edges = links(&tx.query(sql::EDGES, &[&project.0, &repository]).await?)?;
    let updates = recompute(&jobs, &edges, pass);
    let mut written = Vec::with_capacity(updates.len());
    for update in updates {
        let value = update
            .value
            .as_ref()
            .map(|value| {
                serde_json::to_string(value)
                    .map_err(|error| PgPriorityError::OutOfRange(error.to_string()))
            })
            .transpose()?;
        let from = update
            .from
            .as_ref()
            .map(|from| to_bigint(from.0))
            .transpose()?;
        let row = tx
            .query_opt(
                sql::WRITE,
                &[
                    &update.job,
                    &update.own.as_str(),
                    &update.source.as_str(),
                    &value,
                    &from,
                    &update.read_at,
                    &update.priority,
                ],
            )
            .await?;
        if let Some(row) = row {
            let at: SystemTime = get(&row, 0)?;
            written.push((update, at));
        }
    }
    Ok(written)
}

/// Column `index` of `row`.
fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
) -> Result<T, PgPriorityError> {
    row.try_get(index).map_err(PgPriorityError::Postgres)
}

/// `value` as a `bigint`.
fn to_bigint(value: u64) -> Result<i64, PgPriorityError> {
    i64::try_from(value).map_err(|_| PgPriorityError::OutOfRange(format!("number {value}")))
}

/// A stored `bigint` as an issue number.
fn issue_of(value: i64) -> Result<IssueNumber, PgPriorityError> {
    u64::try_from(value)
        .map(IssueNumber)
        .map_err(|_| PgPriorityError::OutOfRange(format!("issue {value}")))
}

/// The statements of [`PgPriority::snapshot`] on `client`, a snapshot's: the jobs, then the
/// edges.
async fn read(
    client: &LimitedClient,
    project: &ProjectId,
    repository: &str,
    due: Duration,
) -> Result<Snapshot, PgPriorityError> {
    let repository = repository.to_ascii_lowercase();
    let window = due.as_secs_f64();
    let statement = client.prepare_cached(sql::JOBS).await.map_err(tx_error)?;
    let jobs = client
        .query(&statement, &[&project.0, &window])
        .await
        .map_err(tx_error)?;
    let statement = client.prepare_cached(sql::EDGES).await.map_err(tx_error)?;
    let edges = client
        .query(&statement, &[&project.0, &repository])
        .await
        .map_err(tx_error)?;
    let mut due = BTreeSet::new();
    let mut stored = Vec::with_capacity(jobs.len());
    for row in &jobs {
        let job = stored_job(row)?;
        if get::<bool>(row, 9)? {
            due.insert(job.issue.clone());
        }
        stored.push(job);
    }
    Ok(Snapshot {
        jobs: stored,
        links: links(&edges)?,
        due,
    })
}

/// One row of [`sql::JOBS`].
fn stored_job(row: &Row) -> Result<StoredJob, PgPriorityError> {
    let own = get::<Option<String>>(row, 4)?
        .map(|name| {
            Priority::ALL
                .iter()
                .copied()
                .find(|level| level.as_str() == name)
                .ok_or_else(|| PgPriorityError::OutOfRange(format!("level {name:?}")))
        })
        .transpose()?;
    let source = get::<Option<String>>(row, 5)?
        .map(|name| {
            PrioritySource::ALL
                .iter()
                .copied()
                .find(|source| source.as_str() == name)
                .ok_or_else(|| PgPriorityError::OutOfRange(format!("source {name:?}")))
        })
        .transpose()?;
    let job: i64 = get(row, 0)?;
    // A stored value this build cannot read counts as no value: the row is read again when
    // the mapping changes, as any other row without one.
    let value = get::<Option<String>>(row, 6)?.and_then(|text| {
        serde_json::from_str::<FieldRead>(&text)
            .inspect_err(|error| {
                tracing::warn!(target: "priority", job, %error,
                    "a stored priority value cannot be read, so it counts as none");
            })
            .ok()
    });
    Ok(StoredJob {
        job,
        item: WorkItemId(get::<i64>(row, 1)?.to_string()),
        issue: issue_of(get(row, 2)?)?,
        priority: get(row, 3)?,
        own,
        source,
        value,
        from: get::<Option<i64>>(row, 7)?.map(issue_of).transpose()?,
        read_at: get(row, 8)?,
    })
}

/// The edges of [`sql::EDGES`].
fn links(rows: &[Row]) -> Result<Links, PgPriorityError> {
    let mut links = Links::default();
    for row in rows {
        let kind: String = get(row, 0)?;
        let src = issue_of(get(row, 1)?)?;
        let dst = issue_of(get(row, 2)?)?;
        match kind.as_str() {
            "parent" => {
                links.parent.insert(src, dst);
            }
            "blocked_by" => {
                links.blocked_by.insert((src, dst));
            }
            _ => {}
        }
    }
    Ok(links)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::append_warning;
    use crate::job_log::PgJobLogError;
    use crate::queue::Unanswered;

    #[test]
    fn an_unanswered_commit_warns_that_the_event_may_be_stored() {
        let unanswered = PgJobLogError::Unanswered(Unanswered::Commit(None));
        assert_eq!(
            append_warning(&unanswered),
            "the priority_changed event may be stored in the job log; the pass appends no more events"
        );
        let silent = PgJobLogError::Unanswered(Unanswered::Statement(Duration::from_secs(25)));
        assert_eq!(
            append_warning(&silent),
            "the priority_changed event cannot be appended to the job log; the pass appends no more events"
        );
        let refused = PgJobLogError::OutOfRange("issue");
        assert_eq!(
            append_warning(&refused),
            "the priority_changed event cannot be appended to the job log"
        );
    }
}
