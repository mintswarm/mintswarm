//! Runner presence on [`PgJobQueue`]: the registered runners' `runners` rows, which the instance
//! holding a runner's stream writes on `Hello` and on each `Heartbeat`, and reads back. Neither
//! write creates a row: registration ([`crate::registry`]) does. Presence is not queue state, so
//! none of these takes the queue's lock: each is one statement on its own, which stamps
//! `last_seen` with `statement_timestamp()` and notifies `msw_jobs` only when an input of
//! `fits` changed or the runner was not live before. Their SQL texts are in `sql.rs`.

use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{JobId, ProjectId, RunnerId};
use mintswarm_domain::plane::{
    HarnessInfo, Heartbeat, ProbeSummary, RunnerInfo, RunnerMode, RunnerState,
};
use mintswarm_domain::work::StepKind;
use mintswarm_proto::job::queue::Holder;
use serde_json::Value;

use super::postgres::{PgJobQueue, PgJobQueueError, pg, seconds};
use super::rows::{self, get, job_id, json_text};
use super::sql;

/// A runner's presence row as it is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredPresence {
    /// The runner.
    pub runner: RunnerId,
    /// The instance holding its stream.
    pub connected_instance: Option<String>,
    /// When it was last seen, by the plane's clock.
    pub last_seen: SystemTime,
    /// The project it registered to.
    pub project: Option<ProjectId>,
    /// Whether it takes work or only watches.
    pub mode: RunnerMode,
    /// Its latest reported state.
    pub state: RunnerState,
    /// Its free workers.
    pub workers_free: u32,
    /// Its workers in all.
    pub workers_total: u32,
    /// Its load.
    pub load: f64,
    /// The jobs whose kept worker it holds.
    pub suspended_kept: Vec<JobId>,
    /// Its throttle as stored: the instant it named, or a far future for an unreadable one.
    pub throttled_until: Option<SystemTime>,
    /// Its budget limits as its latest heartbeat gave them.
    pub budget: Value,
    /// Its harnesses with their models.
    pub harnesses: Vec<HarnessInfo>,
    /// Its probes' results.
    pub probes: Vec<ProbeSummary>,
    /// Its step kinds.
    pub step_kinds: Vec<StepKind>,
    /// Whether it is throttled at the plane's clock.
    pub throttled: bool,
    /// Whether one of its budget limits is at or above 100 % and not reset at the plane's clock.
    pub budget_exhausted: bool,
}

/// What a presence write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresenceWritten {
    /// The heartbeat's `throttled_until` did not read as an RFC 3339 time, so it was stored as
    /// throttled; always false for a `Hello`.
    pub throttle_unreadable: bool,
    /// An input of `fits` changed, or the runner was not live before, so `msw_jobs` was
    /// notified.
    pub notified: bool,
}

/// `value` as `i32`, for an `integer` column.
fn integer(value: u32, what: &str) -> Result<i32, PgJobQueueError> {
    i32::try_from(value).map_err(|_| PgJobQueueError::OutOfRange(format!("{what} {value}")))
}

impl PgJobQueue {
    /// Writes the presence of the registered runner `info` describes on its `Hello`, held by
    /// `instance`, without the lock. The row keeps its project, state and free workers, except
    /// that its first `Hello` frees every worker, and takes the rest. It keeps its throttle and
    /// budget while `info` names the account nickname the row holds; a changed nickname, an
    /// absent or empty one being none, clears both, since they belong to the previous account,
    /// and the next heartbeat fills them again. `liveness` is the window a runner must have been
    /// seen within to count as live before. Gives `None`, having written and notified nothing, for a runner that is not registered
    /// and for a revoked one.
    pub async fn hello_presence(
        &self,
        info: &RunnerInfo,
        instance: &str,
        liveness: Duration,
    ) -> Result<Option<PresenceWritten>, PgJobQueueError> {
        let runner = rows::holder_text(&Holder::Runner(info.runner.clone()))?;
        let workers = integer(info.workers, "workers")?;
        let capabilities = json_text(&rows::capabilities_json(info));
        let object = self.pool().get().await.map_err(PgJobQueueError::Pool)?;
        let statement = object
            .prepare_cached(sql::PRESENCE_HELLO)
            .await
            .map_err(pg)?;
        let row = object
            .query_opt(
                &statement,
                &[
                    &runner,
                    &instance,
                    &info.mode.as_str(),
                    &workers,
                    &capabilities,
                    &seconds(liveness),
                    &info.account,
                ],
            )
            .await
            .map_err(pg)?;
        row.map(|row| {
            Ok(PresenceWritten {
                throttle_unreadable: false,
                notified: get(&row, 0)?,
            })
        })
        .transpose()
    }

    /// Writes the presence `hb` reports, held by `instance`, without the lock, on the runner's
    /// existing row: its state, workers, load, throttle, kept workers and budget. Gives `None`,
    /// having written and notified nothing, for a runner with no row, a revoked one and a
    /// registered runner that has not said hello, so a heartbeat never makes a runner live. A
    /// `throttled_until` that does not read as an RFC 3339 time is stored as throttled until a
    /// readable one comes.
    pub async fn heartbeat_presence(
        &self,
        hb: &Heartbeat,
        instance: &str,
        liveness: Duration,
    ) -> Result<Option<PresenceWritten>, PgJobQueueError> {
        let free = integer(hb.workers_free, "workers_free")?;
        let total = integer(hb.workers_total, "workers_total")?;
        let load = json_text(&serde_json::json!(hb.load));
        let kept: Vec<i64> = hb
            .suspended_kept
            .iter()
            .filter_map(|job| job.0.parse().ok())
            .collect();
        let budget = json_text(&serde_json::json!(hb.budget));
        let object = self.pool().get().await.map_err(PgJobQueueError::Pool)?;
        let statement = object
            .prepare_cached(sql::PRESENCE_HEARTBEAT)
            .await
            .map_err(pg)?;
        let row = object
            .query_opt(
                &statement,
                &[
                    &hb.runner.0,
                    &instance,
                    &hb.state.as_str(),
                    &free,
                    &total,
                    &load,
                    &hb.throttled_until,
                    &kept,
                    &budget,
                    &seconds(liveness),
                ],
            )
            .await
            .map_err(pg)?;
        row.map(|row| {
            Ok(PresenceWritten {
                throttle_unreadable: get(&row, 0)?,
                notified: get(&row, 1)?,
            })
        })
        .transpose()
    }

    /// The presence row of `runner`, or `None` when it has none.
    pub async fn runner_presence(
        &self,
        runner: &RunnerId,
    ) -> Result<Option<StoredPresence>, PgJobQueueError> {
        let object = self.pool().get().await.map_err(PgJobQueueError::Pool)?;
        let statement = object.prepare_cached(sql::RUNNER_ROW).await.map_err(pg)?;
        let Some(row) = object
            .query_opt(&statement, &[&runner.0])
            .await
            .map_err(pg)?
        else {
            return Ok(None);
        };
        let (harnesses, probes, step_kinds) = rows::capabilities(&get::<String>(&row, 12)?);
        let count = |index: usize, what: &str| -> Result<u32, PgJobQueueError> {
            let value: i32 = get(&row, index)?;
            u32::try_from(value).map_err(|_| PgJobQueueError::OutOfRange(format!("{what} {value}")))
        };
        Ok(Some(StoredPresence {
            runner: RunnerId(get(&row, 0)?),
            connected_instance: get(&row, 1)?,
            last_seen: get(&row, 2)?,
            project: get::<Option<String>>(&row, 3)?.map(ProjectId),
            mode: rows::mode(&get::<String>(&row, 4)?)?,
            state: rows::state(&get::<String>(&row, 5)?)?,
            workers_free: count(6, "workers_free")?,
            workers_total: count(7, "workers_total")?,
            load: rows::load(&get::<String>(&row, 8)?),
            suspended_kept: get::<Vec<i64>>(&row, 9)?.into_iter().map(job_id).collect(),
            throttled_until: get(&row, 10)?,
            budget: serde_json::from_str(&get::<String>(&row, 11)?).unwrap_or(Value::Null),
            harnesses,
            probes,
            step_kinds,
            throttled: get(&row, 13)?,
            budget_exhausted: get(&row, 14)?,
        }))
    }
}
