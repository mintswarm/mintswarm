//! [`PgFieldMaps`]: the `field_maps` rows in Postgres. Every SQL text it sends is in `sql.rs`.
//!
//! Every write runs in a READ COMMITTED `LimitedTx` under the store's lock wait, and every
//! answer, a read's included, is waited for no longer than that lock wait and the queue's answer
//! margin. A missing answer is [`PgFieldMapsError::Unanswered`] and closes the connection; a
//! commit that got none may have happened ([`PgFieldMapsError::may_have_committed`]). A
//! transaction that writes nothing to keep rolls back and returns its connection to the pool.

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::field::FieldMap;
use mintswarm_domain::ids::{IssueNumber, RevId, WorkItemId};
use mintswarm_domain::scale::Scale;
use mintswarm_rules::field::FallbackScope;
use serde_json::{Value, json};
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;

use super::{
    DecodeError, FIELD_MAP_DRIFT, FieldMapKey, FieldMapRow, FieldReading, MapState, Observation,
    ObservingJob, OperatorFinding, Outcome, Report, covering, drift_from_json, drift_to_json,
    evaluate, fail_check, options_from_json, options_to_json, pass_check, sql,
};
use crate::job_log::{NewEvent, PgJobLog, PgJobLogError, Source};
use crate::limited::{Ending, LimitedClient, LimitedTx, SessionFailure};
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds, StatementError, Unanswered};

/// How long every `field_maps` write waits for its locks by default: one second.
pub const FIELD_MAPS_LOCK_WAIT: Duration = Duration::from_secs(1);

/// Why a [`PgFieldMaps`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgFieldMapsError {
    /// No connection could be taken from the pool.
    #[error("no connection to the field maps' database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the field maps' database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The lock wait ran out.
    #[error("the field map row's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit may have
    /// happened all the same ([`PgFieldMapsError::may_have_committed`]).
    #[error("the field maps' database did not answer")]
    Unanswered(#[source] Unanswered),
    /// The job log refused the event.
    #[error("the field_map_drift event cannot be appended")]
    Log(#[source] PgJobLogError),
    /// A value does not fit its column.
    #[error("a field map value is out of range: {0}")]
    OutOfRange(String),
    /// A stored value cannot be read back.
    #[error(transparent)]
    Decode(#[from] DecodeError),
}

impl PgFieldMapsError {
    /// Whether what the call sent may have been committed all the same: a commit that got no
    /// answer.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Unanswered(error) => error.may_have_committed(),
            Self::Log(error) => error.may_have_committed(),
            _ => false,
        }
    }
}

impl From<StatementError> for PgFieldMapsError {
    /// The database's error as [`pg`] reads it, and a missing answer as
    /// [`PgFieldMapsError::Unanswered`].
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => pg(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl SessionFailure for PgFieldMapsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Log(error) => error.keeps_session(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            Self::OutOfRange(_) | Self::Decode(_) => true,
        }
    }
}

/// `error` as a [`PgFieldMapsError`]: a lock wait that ran out is [`PgFieldMapsError::Lock`].
fn pg(error: tokio_postgres::Error) -> PgFieldMapsError {
    if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
        PgFieldMapsError::Lock(error)
    } else {
        PgFieldMapsError::Postgres(error)
    }
}

/// `value` as a `bigint`.
fn bigint(value: u64, what: &str) -> Result<i64, PgFieldMapsError> {
    i64::try_from(value).map_err(|_| PgFieldMapsError::OutOfRange(format!("{what} {value}")))
}

/// A stored `bigint` as unsigned.
fn unsigned(value: i64, what: &str) -> Result<u64, PgFieldMapsError> {
    u64::try_from(value).map_err(|_| PgFieldMapsError::OutOfRange(format!("{what} {value}")))
}

/// A row from the columns `sql::row_columns!` reads, `None` when they are null.
fn row_of(row: &Row) -> Result<Option<FieldMapRow>, PgFieldMapsError> {
    let Some(config_sha256) = row.try_get::<_, Option<String>>(0).map_err(pg)? else {
        return Ok(None);
    };
    let options: String = row.try_get(5).map_err(pg)?;
    let drift: String = row.try_get(6).map_err(pg)?;
    let state: String = row.try_get(7).map_err(pg)?;
    let parse = |text: &str, what: &str| {
        serde_json::from_str::<Value>(text)
            .map_err(|_| DecodeError(format!("{what} is not JSON: {text}")))
    };
    Ok(Some(FieldMapRow {
        config_sha256,
        config_commit: RevId(row.try_get(1).map_err(pg)?),
        config_at: row.try_get(2).map_err(pg)?,
        revision: unsigned(row.try_get(3).map_err(pg)?, "revision")?,
        checked_revision: row
            .try_get::<_, Option<i64>>(4)
            .map_err(pg)?
            .map(|revision| unsigned(revision, "checked_revision"))
            .transpose()?,
        options: options_from_json(&parse(&options, "options")?)?,
        drift: drift_from_json(&parse(&drift, "drift")?)?,
        state: MapState::parse(&state).ok_or_else(|| DecodeError(format!("state {state:?}")))?,
        checked_at: row.try_get(8).map_err(pg)?,
        full_checked_at: row.try_get(9).map_err(pg)?,
        config_source: row.try_get(10).map_err(pg)?,
    }))
}

/// What recording an observation did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// Nothing: a transport error, an observation older than the last operator check, a row
    /// under another sha256 or gone, or a clean observation whose row moved since it was read.
    Nothing,
    /// Only `checked_at`, by the conditional update.
    Checked,
    /// The locked path changed the row.
    Written,
    /// Recording failed; nothing was recorded.
    Failed,
    /// The observation's commit got no answer, so what it wrote may be recorded, or not: on the
    /// locked path the row's change and its `field_map_drift` events, on the clean path its
    /// `checked_at` stamp. No finding is reported and no operator warning raised.
    Unconfirmed,
}

/// What [`PgFieldMaps::observe`] gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed<S: Scale> {
    /// The reading the consumer uses.
    pub reading: FieldReading<S>,
    /// The findings reported, each with one `field_map_drift` event committed.
    pub reported: Vec<Report>,
    /// What recording did.
    pub recorded: Recorded,
}

/// The `field_maps` rows in Postgres.
#[derive(Clone, Debug)]
pub struct PgFieldMaps {
    pool: Pool,
    /// The lock wait of every write, and every answer limit.
    bounds: LockBounds,
}

impl PgFieldMaps {
    /// The rows in `pool`'s database, every write waiting at most [`FIELD_MAPS_LOCK_WAIT`] for
    /// its locks, and every answer that lock wait and the queue's answer margin.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::new(FIELD_MAPS_LOCK_WAIT, LOCK_IDLE_DEFAULT),
        }
    }

    /// The rows whose writes wait at most `lock_wait`, rounded up to whole milliseconds, with
    /// the answer limit that follows.
    #[must_use]
    pub fn with_lock_wait(self, lock_wait: Duration) -> Self {
        Self {
            bounds: self.bounds.with_limits(lock_wait, LOCK_IDLE_DEFAULT),
            ..self
        }
    }

    /// The rows under `bounds`, for the tests that shorten the limits or end the waits early.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn with_bounds(self, bounds: LockBounds) -> Self {
        Self { bounds, ..self }
    }

    /// A pooled connection that waits for each answer no longer than the answer limit.
    async fn client(&self) -> Result<LimitedClient, PgFieldMapsError> {
        let object = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        Ok(LimitedClient::new(object, self.bounds.statement_limit()))
    }

    /// The plane's clock, `statement_timestamp()`.
    pub async fn clock(&self) -> Result<SystemTime, PgFieldMapsError> {
        let client = self.client().await?;
        let row = client.query_one(sql::CLOCK, &[]).await?;
        row.try_get(0).map_err(pg)
    }

    /// The row of `key`, if any, and the `pinned_at` of work item `item`, if given and pinned,
    /// read in one statement without a lock.
    pub async fn get(
        &self,
        key: &FieldMapKey,
        item: Option<&WorkItemId>,
    ) -> Result<(Option<FieldMapRow>, Option<SystemTime>), PgFieldMapsError> {
        let item = item
            .map(|item| {
                item.0
                    .parse::<i64>()
                    .map_err(|_| PgFieldMapsError::OutOfRange(format!("work item {:?}", item.0)))
            })
            .transpose()?;
        let client = self.client().await?;
        let row = client
            .query_one(
                sql::GET,
                &[&key.project.0, &key.tracker.as_str(), &key.role, &item],
            )
            .await?;
        let pinned_at: Option<SystemTime> = row.try_get(11).map_err(pg)?;
        Ok((row_of(&row)?, pinned_at))
    }

    /// Begins a READ COMMITTED transaction with the lock wait set.
    async fn begin(&self) -> Result<LimitedTx, PgFieldMapsError> {
        let object = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        Ok(LimitedTx::begin(object, &self.bounds.tx_limits(false)).await?)
    }

    /// Tracks the entry with `sha256` read from `source` at `commit` at time `at`, in one upsert
    /// that checks the age again under the row's lock: inserts the row, resets it silently under
    /// a differing sha256, or moves its source, commit and time under the same one, only when `at` is no older than
    /// the row's `config_at`. Returns the new revision when it wrote; one that wrote nothing
    /// rolls back.
    pub async fn track_config(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        source: &str,
        commit: &RevId,
        at: SystemTime,
    ) -> Result<Option<u64>, PgFieldMapsError> {
        let params: [&(dyn ToSql + Sync); 7] = [
            &key.project.0,
            &key.tracker.as_str(),
            &key.role,
            &sha256,
            &commit.0,
            &at,
            &source,
        ];
        let tx = self.begin().await?;
        let tracked = async {
            let Some(row) = tx.query_opt(sql::TRACK_CONFIG, &params).await? else {
                return Ok(Ending::Rollback(None));
            };
            let revision = unsigned(row.try_get(0).map_err(pg)?, "revision")?;
            Ok(Ending::Commit(Some(revision)))
        }
        .await;
        tx.end(tracked).await
    }

    /// Records `observation` by `job`, evaluated against `map` under the entry `sha256`, with
    /// `revision_read` the row's revision read before the tracker call, and gives the reading,
    /// `last_good` given back after a transport error.
    ///
    /// The row is read again without a lock and the observation evaluated against it. Nothing is
    /// recorded when the row is gone or under another sha256, nor for an observation that
    /// records nothing. A clean one takes one conditional update of `checked_at` that matches
    /// only while `revision` and `config_sha256` are still those read. Any other takes the
    /// locked path: one READ COMMITTED transaction that sets the lock wait, reads the clock,
    /// locks the row, records nothing under another sha256 or for a revision read below
    /// `checked_revision`, evaluates against the locked row, updates it when anything changed,
    /// and appends one `field_map_drift` event per new finding last. A transaction that changes
    /// nothing rolls back.
    ///
    /// A failure records nothing and gives [`Recorded::Failed`] with the reading evaluated
    /// against the unlocked row, logged. The exception is a commit that got no answer, which may
    /// have recorded the observation: the locked path's row change and its events, or the clean
    /// path's `checked_at` stamp. It gives [`Recorded::Unconfirmed`], with that reading and no
    /// finding reported, logged too.
    #[allow(clippy::too_many_arguments)]
    pub async fn observe<S: Scale>(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        revision_read: u64,
        job: &ObservingJob,
        observation: &Observation,
        map: &FieldMap<S>,
        last_good: Option<S>,
    ) -> Observed<S> {
        let nothing = |reading| Observed {
            reading,
            reported: Vec::new(),
            recorded: Recorded::Nothing,
        };
        let alone = |row: &FieldMapRow| {
            // Evaluated for the reading only; its stamps are never stored.
            evaluate(row, map, observation, revision_read, UNIX_EPOCH, last_good).reading
        };
        let fresh = FieldMapRow::fresh(
            sha256.to_owned(),
            String::new(),
            RevId(String::new()),
            UNIX_EPOCH,
        );
        let row = match self.get(key, None).await {
            Ok((Some(row), _)) if row.config_sha256 == sha256 => row,
            Ok(_) => return nothing(alone(&fresh)),
            Err(error) => {
                tracing::warn!(target: "field_maps", role = key.role, %error,
                    "the field map row cannot be read; the observation records nothing");
                return Observed {
                    recorded: Recorded::Failed,
                    ..nothing(alone(&fresh))
                };
            }
        };
        let unlocked = evaluate(&row, map, observation, revision_read, UNIX_EPOCH, last_good);
        if !unlocked.records {
            return nothing(unlocked.reading);
        }
        let result = if unlocked.is_clean() {
            self.checked(key, sha256, revision_read)
                .await
                .map(|matched| Observed {
                    reading: unlocked.reading.clone(),
                    reported: Vec::new(),
                    recorded: if matched {
                        Recorded::Checked
                    } else {
                        Recorded::Nothing
                    },
                })
        } else {
            self.locked(key, sha256, revision_read, job, observation, map, last_good)
                .await
                .map(|outcome| match outcome {
                    Some(outcome) => Observed {
                        recorded: if outcome.records && outcome.changed {
                            Recorded::Written
                        } else {
                            Recorded::Nothing
                        },
                        reading: outcome.reading,
                        reported: outcome.reported,
                    },
                    None => nothing(unlocked.reading.clone()),
                })
        };
        result.unwrap_or_else(|error| {
            let recorded = if error.may_have_committed() {
                tracing::warn!(target: "field_maps", role = key.role, %error,
                    "the field map observation's commit got no answer; it may be recorded");
                Recorded::Unconfirmed
            } else {
                tracing::warn!(target: "field_maps", role = key.role, %error,
                    "the field map observation cannot be recorded; it records nothing");
                Recorded::Failed
            };
            Observed {
                recorded,
                ..nothing(unlocked.reading)
            }
        })
    }

    /// The conditional `checked_at` update; whether it matched.
    async fn checked(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        revision_read: u64,
    ) -> Result<bool, PgFieldMapsError> {
        let revision = bigint(revision_read, "revision")?;
        let params: [&(dyn ToSql + Sync); 5] = [
            &key.project.0,
            &key.tracker.as_str(),
            &key.role,
            &revision,
            &sha256,
        ];
        let tx = self.begin().await?;
        let matched = async {
            Ok(match tx.query_opt(sql::CHECKED, &params).await? {
                Some(_) => Ending::Commit(true),
                None => Ending::Rollback(false),
            })
        }
        .await;
        tx.end(matched).await
    }

    /// The locked path; `None` when the locked row is gone or under another sha256.
    #[allow(clippy::too_many_arguments)]
    async fn locked<S: Scale>(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        revision_read: u64,
        job: &ObservingJob,
        observation: &Observation,
        map: &FieldMap<S>,
        last_good: Option<S>,
    ) -> Result<Option<Outcome<S>>, PgFieldMapsError> {
        let job_id = job
            .id
            .0
            .parse::<i64>()
            .map_err(|_| PgFieldMapsError::OutOfRange(format!("job {:?}", job.id.0)))?;
        let tx = self.begin().await?;
        let recorded = async {
            let now: SystemTime = tx
                .query_one(sql::CLOCK, &[])
                .await?
                .try_get(0)
                .map_err(pg)?;
            let locked = tx
                .query_opt(
                    sql::LOCK_ROW,
                    &[&key.project.0, &key.tracker.as_str(), &key.role],
                )
                .await?;
            let Some(row) = locked.as_ref().map(row_of).transpose()?.flatten() else {
                return Ok(Ending::Rollback(None));
            };
            if row.config_sha256 != sha256 {
                return Ok(Ending::Rollback(None));
            }
            let outcome = evaluate(&row, map, observation, revision_read, now, last_good);
            if !outcome.records || !outcome.changed {
                return Ok(Ending::Rollback(Some(outcome)));
            }
            let options = options_to_json(&outcome.row.options).to_string();
            let drift = drift_to_json(&outcome.row.drift).to_string();
            let params: [&(dyn ToSql + Sync); 7] = [
                &key.project.0,
                &key.tracker.as_str(),
                &key.role,
                &options,
                &drift,
                &outcome.row.state.as_str(),
                &now,
            ];
            tx.execute(sql::RECORD, &params).await?;
            for report in &outcome.reported {
                let body = json!({
                    "tracker": key.tracker.as_str(),
                    "role": key.role,
                    "finding": report.finding.as_str(),
                    "option": report.option,
                    "issue": report.issue.0,
                    "config_sha256": sha256,
                });
                let event = NewEvent {
                    job_id: Some(job_id),
                    project_id: Some(job.project.clone()),
                    issue: Some(job.issue.clone()),
                    attempt: None,
                    lease_epoch: None,
                    source: Source::Plane { runner: None },
                    at: Some(now),
                    kind: FIELD_MAP_DRIFT.to_owned(),
                    body: body.to_string().into_bytes(),
                    runner_job: None,
                };
                PgJobLog::append_in(&tx, event)
                    .await
                    .map_err(PgFieldMapsError::Log)?;
            }
            Ok(Ending::Commit(Some(outcome)))
        }
        .await;
        tx.end(recorded).await
    }

    /// Records a passing operator check of the entry `sha256` that listed `options`: `ok`,
    /// `full_checked_at`, the options, the mapping findings cleared, `revision` raised and
    /// `checked_revision` set to it, in one locked transaction. Returns whether it wrote: false
    /// when the row is gone or under another sha256.
    pub async fn check_passed(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        options: BTreeMap<String, u64>,
    ) -> Result<bool, PgFieldMapsError> {
        let tx = self.begin().await?;
        let passed = async {
            let now: SystemTime = tx
                .query_one(sql::CLOCK, &[])
                .await?
                .try_get(0)
                .map_err(pg)?;
            let locked = tx
                .query_opt(
                    sql::LOCK_ROW,
                    &[&key.project.0, &key.tracker.as_str(), &key.role],
                )
                .await?;
            let Some(row) = locked.as_ref().map(row_of).transpose()?.flatten() else {
                return Ok(Ending::Rollback(false));
            };
            if row.config_sha256 != sha256 {
                return Ok(Ending::Rollback(false));
            }
            let next = pass_check(&row, options, now);
            let options = options_to_json(&next.options).to_string();
            let drift = drift_to_json(&next.drift).to_string();
            let params: [&(dyn ToSql + Sync); 6] = [
                &key.project.0,
                &key.tracker.as_str(),
                &key.role,
                &options,
                &drift,
                &now,
            ];
            tx.execute(sql::CHECK_PASSED, &params).await?;
            Ok(Ending::Commit(true))
        }
        .await;
        tx.end(passed).await
    }

    /// Records a failing operator check of the entry `sha256` that listed `options` and found
    /// `findings`, as [`fail_check`] gives the row: `drifted`, the findings added, kept or
    /// revived, every other mapping finding cleared, the options, `revision` raised and
    /// `checked_revision` set to it, in one locked transaction. It appends no event: the check's
    /// findings go to the operator's command. Returns whether it wrote: false when the row is gone
    /// or under another sha256.
    pub async fn check_failed(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        options: BTreeMap<String, u64>,
        findings: &[OperatorFinding],
    ) -> Result<bool, PgFieldMapsError> {
        let tx = self.begin().await?;
        let failed = async {
            let now: SystemTime = tx
                .query_one(sql::CLOCK, &[])
                .await?
                .try_get(0)
                .map_err(pg)?;
            let locked = tx
                .query_opt(
                    sql::LOCK_ROW,
                    &[&key.project.0, &key.tracker.as_str(), &key.role],
                )
                .await?;
            let Some(row) = locked.as_ref().map(row_of).transpose()?.flatten() else {
                return Ok(Ending::Rollback(false));
            };
            if row.config_sha256 != sha256 {
                return Ok(Ending::Rollback(false));
            }
            let next = fail_check(&row, findings, options, now);
            let options = options_to_json(&next.options).to_string();
            let drift = drift_to_json(&next.drift).to_string();
            let params: [&(dyn ToSql + Sync); 7] = [
                &key.project.0,
                &key.tracker.as_str(),
                &key.role,
                &options,
                &drift,
                &next.state.as_str(),
                &now,
            ];
            tx.execute(sql::CHECK_FAILED, &params).await?;
            Ok(Ending::Commit(true))
        }
        .await;
        tx.end(failed).await
    }

    /// The fallback scope that covers a read of `option` on `issue`, with its finding, read
    /// without a lock: the whole role, the option or the issue; `None` when nothing covers it or
    /// there is no row.
    pub async fn scope(
        &self,
        key: &FieldMapKey,
        issue: &IssueNumber,
        option: Option<&str>,
    ) -> Result<Option<(mintswarm_domain::field::FieldFinding, FallbackScope)>, PgFieldMapsError>
    {
        let (row, _) = self.get(key, None).await?;
        Ok(row.and_then(|row| covering(&row.drift, issue, option, false)))
    }
}
