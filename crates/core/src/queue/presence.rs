//! Runner presence on [`PgJobQueue`]: the registered runners' `runners` rows, which the instance
//! holding a runner's stream writes on `Hello` and on each `Heartbeat`, and reads back. Neither
//! write creates a row: registration ([`crate::registry`]) does. Presence is not queue state, so
//! none of these takes the queue's lock: each is one statement on its own, which stamps
//! `last_seen` with `statement_timestamp()` and notifies `msw_jobs` only when an input of
//! `fits` changed or the runner was not live before. Their SQL texts are in `sql.rs`.

use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{JobId, ProjectId, RunnerId};
use mintswarm_proto::job::assignment::ProbeSummary;
use mintswarm_proto::job::queue::Holder;
use mintswarm_proto::runner::v1::{
    Harness, Heartbeat, Hello, RunnerMode, RunnerState, StepKind, usage,
};
use serde_json::{Value, json};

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
    pub harnesses: Vec<Harness>,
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
    /// The heartbeat's `throttled_until` lay outside 0001-01-01T00:00:00Z to
    /// 9999-12-31T23:59:59Z, so it was stored as throttled; always false for a `Hello`.
    pub throttle_unreadable: bool,
    /// An input of `fits` changed, or the runner was not live before, so `msw_jobs` was
    /// notified.
    pub notified: bool,
}

/// The stored form of a heartbeat's budget limit: its `name` and `used_percent` as serde naming
/// writes them, a NaN as `null`, and each of `resets_at` and `observed_at` as RFC 3339 text, or
/// `null` when unset or outside the years 1 to 9999, so one bad time unsets only its own part.
fn stored_limit(limit: &usage::Limit) -> Value {
    let time = |time: Option<&mintswarm_proto::prost_types::Timestamp>| {
        time.and_then(rows::rfc3339_within_range)
            .map_or(Value::Null, Value::String)
    };
    let used_percent =
        serde_json::Number::from_f64(limit.used_percent).map_or(Value::Null, Value::Number);
    json!({
        "name": limit.name,
        "used_percent": used_percent,
        "resets_at": time(limit.resets_at.as_ref()),
        "observed_at": time(limit.observed_at.as_ref()),
    })
}

/// `value` as `i32`, for an `integer` column.
fn integer(value: u32, what: &str) -> Result<i32, PgJobQueueError> {
    i32::try_from(value).map_err(|_| PgJobQueueError::OutOfRange(format!("{what} {value}")))
}

impl PgJobQueue {
    /// Writes the presence of the registered `runner` on its `hello`, held by `instance`,
    /// without the lock. The row keeps its project, state and free workers, except that its
    /// first `Hello` frees every worker, and takes the rest. It keeps its throttle and budget
    /// while `hello` names the account nickname the row holds; a changed nickname, an
    /// absent or empty one being none, clears both, since they belong to the previous account,
    /// and the next heartbeat fills them again. `liveness` is the window a runner must have been
    /// seen within to count as live before. Gives `None`, having written and notified nothing, for a runner that is not registered
    /// and for a revoked one.
    pub async fn hello_presence(
        &self,
        runner: &RunnerId,
        hello: &Hello,
        instance: &str,
        liveness: Duration,
    ) -> Result<Option<PresenceWritten>, PgJobQueueError> {
        let runner = rows::holder_text(&Holder::Runner(runner.clone()))?;
        let workers = integer(hello.workers_total, "workers")?;
        let capabilities = json_text(&rows::capabilities_json(hello));
        let mode = rows::mode_name(hello.mode());
        let account = Some(hello.account.as_str()).filter(|account| !account.is_empty());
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
                    &mode,
                    &workers,
                    &capabilities,
                    &seconds(liveness),
                    &account,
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

    /// Writes the presence `hb` of `runner` reports, held by `instance`, without the lock, on
    /// the runner's existing row: its state, workers, its one-minute load average as its load,
    /// its throttle, kept workers and budget. Gives `None`, having written and notified nothing,
    /// for a runner with no row, a revoked one and a registered runner that has not said hello,
    /// so a heartbeat never makes a runner live. Each time is written on its own as RFC 3339
    /// text: a `throttled_until` outside 0001-01-01T00:00:00Z to 9999-12-31T23:59:59Z is stored
    /// as throttled until a heartbeat with one inside that range comes, and a limit time outside
    /// it is stored as `null`.
    pub async fn heartbeat_presence(
        &self,
        runner: &RunnerId,
        hb: &Heartbeat,
        instance: &str,
        liveness: Duration,
    ) -> Result<Option<PresenceWritten>, PgJobQueueError> {
        let free = integer(hb.workers_free, "workers_free")?;
        let total = integer(hb.workers_total, "workers_total")?;
        let state = rows::state_name(hb.state());
        let load = json_text(&json!(hb.load.as_ref().map_or(0.0, |load| load.load_1m)));
        let kept: Vec<i64> = hb
            .suspended_kept
            .iter()
            .filter_map(|job| job.parse().ok())
            .collect();
        let budget = json_text(&Value::Array(hb.budget.iter().map(stored_limit).collect()));
        // The SQL refuses this text as RFC 3339 and stores the throttle as unreadable.
        let throttled_until = hb.throttled_until.as_ref().map(|time| {
            rows::rfc3339_within_range(time).unwrap_or_else(|| "unreadable".to_owned())
        });
        let object = self.pool().get().await.map_err(PgJobQueueError::Pool)?;
        let statement = object
            .prepare_cached(sql::PRESENCE_HEARTBEAT)
            .await
            .map_err(pg)?;
        let row = object
            .query_opt(
                &statement,
                &[
                    &runner.0,
                    &instance,
                    &state,
                    &free,
                    &total,
                    &load,
                    &throttled_until,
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
