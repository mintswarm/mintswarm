//! [`PgFieldMaps`]: the `field_maps` rows in Postgres. Every SQL text it sends is in `sql.rs`.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::Transaction;
use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::field::FieldMap;
use mintswarm_domain::ids::{IssueNumber, RevId, WorkItemId};
use mintswarm_domain::scale::Scale;
use mintswarm_rules::field::FallbackScope;
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{IsolationLevel, Row};

use super::{
    DecodeError, FIELD_MAP_DRIFT, FieldMapKey, FieldMapRow, FieldReading, MapState, Observation,
    ObservingJob, Outcome, Report, covering, drift_from_json, drift_to_json, evaluate,
    options_from_json, options_to_json, pass_check, sql,
};
use crate::job_log::{NewEvent, PgJobLog, PgJobLogError, Source};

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
    lock_wait: Duration,
}

/// The lock wait as the `lock_timeout` setting, whole milliseconds and at least 1.
fn lock_setting(lock_wait: Duration) -> String {
    format!("{}ms", lock_wait.as_nanos().div_ceil(1_000_000).max(1))
}

impl PgFieldMaps {
    /// The rows in `pool`'s database, every write waiting at most [`FIELD_MAPS_LOCK_WAIT`].
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            lock_wait: FIELD_MAPS_LOCK_WAIT,
        }
    }

    /// The rows whose writes wait at most `lock_wait`, rounded up to whole milliseconds.
    #[must_use]
    pub fn with_lock_wait(self, lock_wait: Duration) -> Self {
        Self { lock_wait, ..self }
    }

    /// The plane's clock, `statement_timestamp()`.
    pub async fn clock(&self) -> Result<SystemTime, PgFieldMapsError> {
        let client = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        let row = client.query_one(sql::CLOCK, &[]).await.map_err(pg)?;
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
        let client = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        let row = client
            .query_one(
                sql::GET,
                &[&key.project.0, &key.tracker.as_str(), &key.role, &item],
            )
            .await
            .map_err(pg)?;
        let pinned_at: Option<SystemTime> = row.try_get(11).map_err(pg)?;
        Ok((row_of(&row)?, pinned_at))
    }

    /// Begins a READ COMMITTED transaction on `client` with the lock wait set.
    async fn begin<'c>(
        &self,
        client: &'c mut deadpool_postgres::Object,
    ) -> Result<Transaction<'c>, PgFieldMapsError> {
        let tx = client
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .start()
            .await
            .map_err(pg)?;
        tx.query_one(sql::LOCK_WAIT, &[&lock_setting(self.lock_wait)])
            .await
            .map_err(pg)?;
        Ok(tx)
    }

    /// Tracks the entry with `sha256` read from `source` at `commit` at time `at`, in one upsert
    /// that checks the age again under the row's lock: inserts the row, resets it silently under
    /// a differing sha256, or moves its source, commit and time under the same one, only when `at` is no older than
    /// the row's `config_at`. Returns the new revision when it wrote.
    pub async fn track_config(
        &self,
        key: &FieldMapKey,
        sha256: &str,
        source: &str,
        commit: &RevId,
        at: SystemTime,
    ) -> Result<Option<u64>, PgFieldMapsError> {
        let mut client = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        let tx = self.begin(&mut client).await?;
        let params: [&(dyn ToSql + Sync); 7] = [
            &key.project.0,
            &key.tracker.as_str(),
            &key.role,
            &sha256,
            &commit.0,
            &at,
            &source,
        ];
        let written = tx.query_opt(sql::TRACK_CONFIG, &params).await.map_err(pg)?;
        tx.commit().await.map_err(pg)?;
        written
            .map(|row| unsigned(row.try_get(0).map_err(pg)?, "revision"))
            .transpose()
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
    /// and appends one `field_map_drift` event per new finding last. A failure records nothing
    /// and gives the reading evaluated against the unlocked row, logged.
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
            tracing::warn!(target: "field_maps", role = key.role, %error,
                "the field map observation cannot be recorded; it records nothing");
            Observed {
                recorded: Recorded::Failed,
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
        let mut client = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        let tx = self.begin(&mut client).await?;
        let params: [&(dyn ToSql + Sync); 5] = [
            &key.project.0,
            &key.tracker.as_str(),
            &key.role,
            &revision,
            &sha256,
        ];
        let matched = tx.query_opt(sql::CHECKED, &params).await.map_err(pg)?;
        tx.commit().await.map_err(pg)?;
        Ok(matched.is_some())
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
        let mut client = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        let tx = self.begin(&mut client).await?;
        let now: SystemTime = tx
            .query_one(sql::CLOCK, &[])
            .await
            .map_err(pg)?
            .try_get(0)
            .map_err(pg)?;
        let locked = tx
            .query_opt(
                sql::LOCK_ROW,
                &[&key.project.0, &key.tracker.as_str(), &key.role],
            )
            .await
            .map_err(pg)?;
        let Some(row) = locked.as_ref().map(row_of).transpose()?.flatten() else {
            return Ok(None);
        };
        if row.config_sha256 != sha256 {
            return Ok(None);
        }
        let outcome = evaluate(&row, map, observation, revision_read, now, last_good);
        if !outcome.records || !outcome.changed {
            tx.commit().await.map_err(pg)?;
            return Ok(Some(outcome));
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
        tx.execute(sql::RECORD, &params).await.map_err(pg)?;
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
        tx.commit().await.map_err(pg)?;
        Ok(Some(outcome))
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
        let mut client = self.pool.get().await.map_err(PgFieldMapsError::Pool)?;
        let tx = self.begin(&mut client).await?;
        let now: SystemTime = tx
            .query_one(sql::CLOCK, &[])
            .await
            .map_err(pg)?
            .try_get(0)
            .map_err(pg)?;
        let locked = tx
            .query_opt(
                sql::LOCK_ROW,
                &[&key.project.0, &key.tracker.as_str(), &key.role],
            )
            .await
            .map_err(pg)?;
        let Some(row) = locked.as_ref().map(row_of).transpose()?.flatten() else {
            return Ok(false);
        };
        if row.config_sha256 != sha256 {
            return Ok(false);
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
        tx.execute(sql::CHECK_PASSED, &params).await.map_err(pg)?;
        tx.commit().await.map_err(pg)?;
        Ok(true)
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
