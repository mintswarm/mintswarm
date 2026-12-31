//! The `totals` table: [`PgTotals`] stamps an instance's start, flushes its series in one
//! statement and reads every live instance's series back; [`flush_periodically`] runs the flush
//! on a timer and once on stop.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Pool, PoolError};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use super::{
    EXPIRY, Histogram, Instance, InstanceTotals, Point, Series, SeriesValue, Totals, TotalsRead,
    Unpaired, UnpairedWhy,
};
use crate::limited::{LimitedClient, SessionFailure};
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds, StatementError, Unanswered};

/// How long each statement of the store waits for its answer, before the queue's answer margin.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// The plane's time now, an instance's start.
const START: &str = "SELECT now()";

/// In one statement: deletes the rows of instances other than `$1` whose last flush is older
/// than `$3` milliseconds, and writes one row of instance `$1`, started at `$2`, per entry of the
/// names `$4`, the labels' JSON texts `$5`, the kinds `$6`, the values `$7`, the bucket counts'
/// array texts `$8` and the sums `$9` at the same places, replacing the row's value, counts, sum
/// and last flush when it is there; gives the rows written and the rows deleted.
const FLUSH: &str = "WITH expired AS (\
         DELETE FROM mintswarm.totals \
         WHERE instance_id <> $1::uuid \
         AND last_flush < now() - $3::bigint * interval '1 millisecond' \
         RETURNING 1), \
     rows AS (\
         SELECT * FROM unnest($4::text[], $5::text[], $6::text[], $7::bigint[], $8::text[], \
         $9::float8[]) AS r(name, labels, kind, value, counts, sum)), \
     written AS (\
         INSERT INTO mintswarm.totals \
         (instance_id, started_at, name, labels, kind, value, counts, sum, last_flush) \
         SELECT $1::uuid, $2::timestamptz, r.name, r.labels::jsonb, r.kind, r.value, \
         r.counts::bigint[], r.sum, now() FROM rows r \
         ON CONFLICT (instance_id, name, labels) DO UPDATE SET kind = excluded.kind, \
         value = excluded.value, counts = excluded.counts, sum = excluded.sum, \
         last_flush = excluded.last_flush \
         RETURNING 1) \
     SELECT (SELECT count(*) FROM written), (SELECT count(*) FROM expired)";

/// Every row whose last flush is no older than `$1` milliseconds, with that last flush, by
/// instance, name and labels.
const READ: &str = "SELECT instance_id, started_at, name, labels::text AS labels, kind, value, \
     counts, sum, last_flush FROM mintswarm.totals \
     WHERE last_flush >= now() - $1::bigint * interval '1 millisecond' \
     ORDER BY instance_id, name, labels";

/// Why a [`PgTotals`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgTotalsError {
    /// No connection could be taken from the pool.
    #[error("no connection to the totals database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the totals database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. The flush may have
    /// been committed all the same.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The flush was given the [`Instance`] of another accumulator; nothing was written.
    #[error("the instance {given} is not the accumulator's {own}")]
    Instance {
        /// The instance given.
        given: Uuid,
        /// The accumulator's own id.
        own: Uuid,
    },
    /// A value does not fit a `bigint`; nothing was written.
    #[error("the series `{name}` holds a value above the largest bigint")]
    Value {
        /// The metric's name.
        name: &'static str,
    },
    /// A stored row the store cannot read.
    #[error("a stored series cannot be read: {0}")]
    Stored(String),
}

impl PgTotalsError {
    /// Whether what the call sent may have been committed all the same: true only for a commit
    /// that got no answer.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl SessionFailure for PgTotalsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Query(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            _ => true,
        }
    }
}

impl From<StatementError> for PgTotalsError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// What one flush did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flushed {
    /// This instance's rows written.
    pub written: u64,
    /// Other instances' expired rows deleted.
    pub expired: u64,
}

/// The flush's arrays, one entry per series.
#[derive(Default)]
struct Rows {
    names: Vec<&'static str>,
    labels: Vec<String>,
    kinds: Vec<&'static str>,
    values: Vec<i64>,
    counts: Vec<Option<String>>,
    sums: Vec<Option<f64>>,
}

/// `value` as a `bigint`, or [`PgTotalsError::Value`] for `name`.
fn bigint(name: &'static str, value: u64) -> Result<i64, PgTotalsError> {
    i64::try_from(value).map_err(|_| PgTotalsError::Value { name })
}

/// The arrays of `points`, before any statement runs.
fn rows(points: Vec<Point>) -> Result<Rows, PgTotalsError> {
    let mut rows = Rows::default();
    for point in points {
        let labels = serde_json::Value::Object(
            point
                .labels
                .iter()
                .map(|(key, value)| (key.to_owned(), serde_json::Value::from(value)))
                .collect(),
        );
        rows.names.push(point.name);
        rows.labels.push(labels.to_string());
        match point.value {
            SeriesValue::Counter(value) => {
                rows.kinds.push("counter");
                rows.values.push(bigint(point.name, value)?);
                rows.counts.push(None);
                rows.sums.push(None);
            }
            SeriesValue::Histogram { counts, sum, .. } => {
                let total = counts
                    .iter()
                    .try_fold(0u64, |total, count| total.checked_add(*count))
                    .ok_or(PgTotalsError::Value { name: point.name })?;
                let mut text = Vec::with_capacity(counts.len());
                for count in counts {
                    text.push(bigint(point.name, count)?.to_string());
                }
                rows.kinds.push("histogram");
                rows.values.push(bigint(point.name, total)?);
                rows.counts.push(Some(format!("{{{}}}", text.join(","))));
                rows.sums.push(Some(sum));
            }
        }
    }
    Ok(rows)
}

/// `duration` in whole milliseconds, as a `bigint`.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// A count read back as a `u64`, or [`PgTotalsError::Stored`].
fn count(value: i64) -> Result<u64, PgTotalsError> {
    u64::try_from(value).map_err(|_| PgTotalsError::Stored(format!("a negative count {value}")))
}

/// The `totals` table over one database.
#[derive(Clone, Debug)]
pub struct PgTotals {
    pool: Pool,
    expiry: Duration,
    /// Every answer limit of the store.
    bounds: LockBounds,
}

impl PgTotals {
    /// The store over `pool`'s database, whose series expire after [`EXPIRY`].
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            expiry: EXPIRY,
            bounds: LockBounds::new(ANSWER_WAIT, LOCK_IDLE_DEFAULT),
        }
    }

    /// The store whose series expire after `expiry`, rounded down to whole milliseconds.
    #[must_use]
    pub fn with_expiry(self, expiry: Duration) -> Self {
        Self { expiry, ..self }
    }

    async fn client(&self) -> Result<LimitedClient, PgTotalsError> {
        let object = self.pool.get().await.map_err(PgTotalsError::Pool)?;
        Ok(LimitedClient::new(object, self.bounds.statement_limit()))
    }

    /// The instance of `totals`, started now, plane time.
    pub async fn start(&self, totals: &Totals) -> Result<Instance, PgTotalsError> {
        let client = self.client().await?;
        let started: SystemTime = client.query_one(START, &[]).await?.get(0);
        Ok(Instance::new(totals.id(), started))
    }

    /// Writes every series of `totals` under `instance`, as absolute values, and deletes other
    /// instances' series whose last flush is older than the expiry, in one statement, which runs
    /// even with no series.
    ///
    /// An `instance` whose id is not `totals`' own fails with [`PgTotalsError::Instance`], and a
    /// value above the largest `bigint` with [`PgTotalsError::Value`], before any statement
    /// runs.
    pub async fn flush(
        &self,
        instance: &Instance,
        totals: &Totals,
    ) -> Result<Flushed, PgTotalsError> {
        if instance.id != totals.id() {
            return Err(PgTotalsError::Instance {
                given: instance.id,
                own: totals.id(),
            });
        }
        let rows = rows(totals.points())?;
        let client = self.client().await?;
        let row = client
            .query_one(
                FLUSH,
                &[
                    &instance.id,
                    &instance.started,
                    &millis(self.expiry),
                    &rows.names,
                    &rows.labels,
                    &rows.kinds,
                    &rows.values,
                    &rows.counts,
                    &rows.sums,
                ],
            )
            .await?;
        let written: i64 = row.get(0);
        let expired: i64 = row.get(1);
        Ok(Flushed {
            written: u64::try_from(written).unwrap_or_default(),
            expired: u64::try_from(expired).unwrap_or_default(),
        })
    }

    /// Every live instance's series, by instance id, each with its own start time and the time
    /// of its last flush, the greatest `last_flush` of its rows read, the histograms paired with the bounds of the one of `histograms` that has their name. A
    /// stored histogram whose name none of them has, or whose counts are not one more than its
    /// bounds, is left out and listed as [`Unpaired`].
    pub async fn read(
        &self,
        histograms: &[&'static Histogram],
    ) -> Result<TotalsRead, PgTotalsError> {
        let client = self.client().await?;
        let stored = client.query(READ, &[&millis(self.expiry)]).await?;
        let mut read = TotalsRead::default();
        for row in stored {
            let id: Uuid = row.try_get("instance_id").map_err(PgTotalsError::Query)?;
            let started: SystemTime = row.try_get("started_at").map_err(PgTotalsError::Query)?;
            let flushed: SystemTime = row.try_get("last_flush").map_err(PgTotalsError::Query)?;
            let name: String = row.try_get("name").map_err(PgTotalsError::Query)?;
            let text: String = row.try_get("labels").map_err(PgTotalsError::Query)?;
            let labels: BTreeMap<String, String> = serde_json::from_str(&text)
                .map_err(|error| PgTotalsError::Stored(format!("labels {text}: {error}")))?;
            let kind: String = row.try_get("kind").map_err(PgTotalsError::Query)?;
            let value: i64 = row.try_get("value").map_err(PgTotalsError::Query)?;
            let value = match kind.as_str() {
                "counter" => SeriesValue::Counter(count(value)?),
                "histogram" => {
                    let stored: Vec<i64> = row.try_get("counts").map_err(PgTotalsError::Query)?;
                    let sum: f64 = row.try_get("sum").map_err(PgTotalsError::Query)?;
                    match pair(histograms, &name, stored, sum)? {
                        Ok(value) => value,
                        Err(why) => {
                            read.unpaired.push(Unpaired {
                                instance: id,
                                name,
                                labels,
                                why,
                            });
                            continue;
                        }
                    }
                }
                other => return Err(PgTotalsError::Stored(format!("the kind `{other}`"))),
            };
            push(
                &mut read,
                Instance::new(id, started),
                flushed,
                Series {
                    name,
                    labels,
                    value,
                },
            );
        }
        Ok(read)
    }
}

/// The stored histogram `name`'s counts `stored` and `sum`, paired with the bounds of the one of
/// `histograms` with its name, or why they cannot be.
fn pair(
    histograms: &[&'static Histogram],
    name: &str,
    stored: Vec<i64>,
    sum: f64,
) -> Result<Result<SeriesValue, UnpairedWhy>, PgTotalsError> {
    let Some(histogram) = histograms.iter().find(|one| one.name == name) else {
        return Ok(Err(UnpairedWhy::Unknown));
    };
    let expected = histogram.bounds.len() + 1;
    if stored.len() != expected {
        return Ok(Err(UnpairedWhy::Buckets {
            stored: stored.len(),
            expected,
        }));
    }
    let counts = stored
        .into_iter()
        .map(count)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Ok(SeriesValue::Histogram {
        bounds: histogram.bounds,
        counts,
        sum,
    }))
}

/// Adds `series`, of a row last flushed at `flushed`, to its `instance`'s entry of `read`, the
/// last one when the rows come in instance order, opening the entry when it is new. The entry
/// keeps the greatest `flushed` of its rows.
fn push(read: &mut TotalsRead, instance: Instance, flushed: SystemTime, series: Series) {
    match read.instances.last_mut() {
        Some(last) if last.instance.id == instance.id => {
            last.flushed = last.flushed.max(flushed);
            last.series.push(series);
        }
        _ => read.instances.push(InstanceTotals {
            instance,
            flushed,
            series: vec![series],
        }),
    }
}

/// One tick's work: stamps the instance when none is yet, then flushes under it. Each failure
/// goes to `report`, and the next call tries again.
async fn tick(
    store: &PgTotals,
    totals: &Totals,
    instance: &mut Option<Instance>,
    report: &impl Fn(PgTotalsError),
) {
    let stamped = match instance {
        Some(stamped) => *stamped,
        None => match store.start(totals).await {
            Ok(stamped) => *instance.insert(stamped),
            Err(error) => return report(error),
        },
    };
    if let Err(error) = store.flush(&stamped, totals).await {
        report(error);
    }
}

/// Flushes `totals` to `store` every `interval`, the first at once, until `stop` turns true or
/// its sender is dropped, and then once more.
///
/// The first tick stamps the instance with [`PgTotals::start`], and every later flush, the last
/// included, runs under that same [`Instance`]; while the stamp fails, each tick, and the last
/// flush, tries it again. Each failure goes to `report`, and the next tick tries again. A tick
/// that falls behind delays the next ones.
pub async fn flush_periodically(
    store: PgTotals,
    totals: Arc<Totals>,
    interval: Duration,
    mut stop: watch::Receiver<bool>,
    report: impl Fn(PgTotalsError),
) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut instance = None;
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => break,
            _ = ticks.tick() => {}
        }
        tick(&store, &totals, &mut instance, &report).await;
    }
    tick(&store, &totals, &mut instance, &report).await;
}

#[cfg(test)]
mod tests {
    use super::{FLUSH, READ, START};

    const ALL: &[&str] = &[START, FLUSH, READ];

    #[test]
    fn every_table_is_named_in_full() {
        for text in ALL {
            for keyword in ["FROM ", "INTO ", "UPDATE ", "JOIN ", "USING "] {
                for (at, _) in text.match_indices(keyword) {
                    let rest = &text[at + keyword.len()..];
                    assert!(!rest.starts_with("totals"), "{keyword}in {text}");
                }
            }
            if text.contains("totals") {
                assert!(text.contains("mintswarm.totals"), "{text}");
            }
        }
        assert!(FLUSH.contains("DELETE FROM mintswarm.totals "));
        assert!(FLUSH.contains("INSERT INTO mintswarm.totals "));
        assert!(READ.contains("FROM mintswarm.totals "));
    }

    /// The flush deletes only other instances' rows, and rewrites its own with absolute values.
    #[test]
    fn the_flush_deletes_only_other_instances_and_writes_absolute_values() {
        assert!(FLUSH.contains("WHERE instance_id <> $1::uuid "));
        assert!(FLUSH.contains("value = excluded.value"));
        assert!(!FLUSH.contains("totals.value +"));
    }
}
