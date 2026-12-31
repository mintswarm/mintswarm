//! The plane's running totals (#2601): the cumulative counters and fixed-bucket histograms each
//! plane instance keeps in memory, flushed to the shared `totals` table the embedded migration
//! tree creates, and read back as every live instance's series.
//!
//! - **Identity.** Each [`Totals`] draws a UUIDv7 as its instance's `service.instance.id` when it
//!   is made. Its [`Instance`] pairs that id with the start time [`PgTotals::start`] reads, plane
//!   time, Postgres `now()`, so instances on hosts whose clocks differ still compare.
//! - **The accumulator.** A [`Totals`] holds its series as plain values under one mutex, each
//!   keyed by its metric's name and its [`Labels`]. Label keys and values are `&'static str`, so
//!   the counting code's fixed label enums are the only values and the number of series stays
//!   bounded. A [`Counter`] adds up and saturates; a [`Histogram`] counts each value in one of
//!   its buckets, whose bounds are fixed in code, and keeps the sum.
//! - **The store.** [`PgTotals`] keeps one row per series of each instance, keyed by the
//!   instance's id, the metric's name and its labels as a `jsonb` object, with the instance's
//!   start time, the counter's value or the histogram's count, bucket counts and sum, and the
//!   time of the row's last flush. The bucket bounds are not stored.
//! - **The flush.** [`PgTotals::flush`] writes every series of its instance as absolute values,
//!   in one statement, which also deletes other instances' series whose last flush is older than
//!   the expiry. A repeated or retried flush therefore never counts anything twice.
//!   [`flush_periodically`] flushes every [`FLUSH_INTERVAL`] and once more on graceful stop. The
//!   statement runs on its own and takes no other plane lock.
//! - **The expiry.** A series not flushed for [`EXPIRY`] is left out of [`PgTotals::read`], and
//!   the next flush of any other instance deletes it. An instance's own flush never deletes its
//!   own rows: it rewrites them.
//! - **The read.** [`PgTotals::read`] gives every live instance's series, grouped by instance,
//!   each with its own start time and the time of its last flush. A histogram is paired with the bounds in code by its name; a
//!   row the code cannot pair, because its name is unknown or its bucket count differs, is left
//!   out of the series and listed as [`Unpaired`]. [`HISTOGRAMS`] lists the histograms in code
//!   a read is given.
//! - **Loss.** What was counted since the last flush is lost when the process dies, or when its
//!   stop flush fails: up to one [`FLUSH_INTERVAL`] of counts.
//! - **The routine counters.** [`POLLS`] counts the plane's polls by [`PollSource`] and
//!   [`PollResult`], through a [`Polls`] recorder, and [`REQUEST_DURATION`] times each GitHub
//!   request attempt by operation class and outcome, through the [`TotalsObserver`] `serve`
//!   installs as the process's request observer.
//! - **The item-less counts.** [`OPERATIONAL`] counts the dispatches, errors, retries and rate
//!   limits that have no item to write a fact about, by [`OperationalKind`], [`OperationalClass`]
//!   and [`OperationalSource`], through an [`Operational`] recorder. The plane executor counts
//!   its item-less jobs, the probe and trust loops their transient retries, and the
//!   [`TotalsObserver`] the rate limits met inside the item-less scope ([`itemless`]).

#[cfg(test)]
mod accumulator_test;
mod operational;
#[cfg(test)]
mod operational_test;
mod routine;
#[cfg(test)]
mod routine_test;
mod store;

pub use operational::{
    OPERATIONAL, Operational, OperationalClass, OperationalKind, OperationalSource, itemless,
    itemless_source,
};
pub use routine::{
    HISTOGRAMS, POLLS, PollResult, PollSource, Polls, REQUEST_DURATION, TotalsObserver,
};
pub use store::{Flushed, PgTotals, PgTotalsError, flush_periodically};

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use uuid::Uuid;

/// How often [`flush_periodically`] flushes: every 30 seconds.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(30);

/// How long a series stays readable after its last flush: 10 minutes.
pub const EXPIRY: Duration = Duration::from_secs(10 * 60);

/// A cumulative counter, by its metric name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counter {
    /// The metric's name.
    pub name: &'static str,
}

/// A histogram with fixed explicit bucket bounds, by its metric name.
///
/// The bounds are ascending, and give `bounds.len() + 1` buckets: bucket `i` counts the values
/// in `(bounds[i - 1], bounds[i]]`, the first from minus infinity and the last up to plus
/// infinity, as OTLP's explicit buckets do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Histogram {
    /// The metric's name.
    pub name: &'static str,
    /// The ascending explicit bounds.
    pub bounds: &'static [f64],
}

impl Histogram {
    /// The bucket `value` falls in: the first whose bound is at or above it, or the overflow
    /// bucket past the last bound.
    pub fn bucket(&self, value: f64) -> usize {
        self.bounds.partition_point(|bound| *bound < value)
    }
}

/// A series' label set, keyed and ordered by label key. Two sets built from the same pairs in
/// any order are equal.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Labels(BTreeMap<&'static str, &'static str>);

impl Labels {
    /// The labels of `pairs`, `(key, value)`; a later pair with the same key wins.
    pub fn new(pairs: impl IntoIterator<Item = (&'static str, &'static str)>) -> Self {
        Self(pairs.into_iter().collect())
    }

    /// The pairs, by key.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        self.0.iter().map(|(key, value)| (*key, *value))
    }

    /// The labels as owned strings, as a read gives them.
    pub fn to_owned_map(&self) -> BTreeMap<String, String> {
        self.iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    }
}

/// A series' value: a counter's cumulative value, or a histogram's bucket counts and sum.
#[derive(Clone, Debug, PartialEq)]
pub enum SeriesValue {
    /// The counter's value.
    Counter(u64),
    /// The histogram's buckets.
    Histogram {
        /// The bounds in code the counts pair with.
        bounds: &'static [f64],
        /// One count per bucket, `bounds.len() + 1` of them.
        counts: Vec<u64>,
        /// The sum of every value observed.
        sum: f64,
    },
}

/// One series of an instance's [`Totals`], as [`Totals::points`] copies it out.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    /// The metric's name.
    pub name: &'static str,
    /// Its labels.
    pub labels: Labels,
    /// Its value since the instance started.
    pub value: SeriesValue,
}

/// One plane instance's accumulator: its `service.instance.id` and its series in memory.
#[derive(Debug)]
pub struct Totals {
    id: Uuid,
    series: Mutex<BTreeMap<(&'static str, Labels), SeriesValue>>,
}

impl Default for Totals {
    fn default() -> Self {
        Self::new()
    }
}

impl Totals {
    /// An empty accumulator, with a newly drawn UUIDv7 as its instance's id.
    pub fn new() -> Self {
        Self {
            id: Uuid::now_v7(),
            series: Mutex::new(BTreeMap::new()),
        }
    }

    /// The instance's `service.instance.id`.
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// Adds `by` to `counter`'s series under `labels`, saturating at `u64::MAX`. A series of that
    /// name and labels that is a histogram is left as it is.
    pub fn add(&self, counter: &Counter, labels: Labels, by: u64) {
        let mut series = self.series.lock().unwrap_or_else(PoisonError::into_inner);
        let value = series
            .entry((counter.name, labels))
            .or_insert(SeriesValue::Counter(0));
        if let SeriesValue::Counter(total) = value {
            *total = total.saturating_add(by);
        }
    }

    /// Counts `value` in its bucket of `histogram`'s series under `labels`, and adds it to the
    /// sum. A value that is not finite is dropped, and so is one whose series of that name and
    /// labels is a counter or has other bounds.
    pub fn observe(&self, histogram: &Histogram, labels: Labels, value: f64) {
        if !value.is_finite() {
            return;
        }
        let mut series = self.series.lock().unwrap_or_else(PoisonError::into_inner);
        let entry =
            series
                .entry((histogram.name, labels))
                .or_insert_with(|| SeriesValue::Histogram {
                    bounds: histogram.bounds,
                    counts: vec![0; histogram.bounds.len() + 1],
                    sum: 0.0,
                });
        if let SeriesValue::Histogram {
            bounds,
            counts,
            sum,
        } = entry
            && *bounds == histogram.bounds
        {
            let bucket = histogram.bucket(value);
            counts[bucket] = counts[bucket].saturating_add(1);
            *sum += value;
        }
    }

    /// A copy of every series, by name and labels, taken under the lock; the accumulator is left
    /// as it was.
    pub fn points(&self) -> Vec<Point> {
        let series = self.series.lock().unwrap_or_else(PoisonError::into_inner);
        series
            .iter()
            .map(|((name, labels), value)| Point {
                name,
                labels: labels.clone(),
                value: value.clone(),
            })
            .collect()
    }
}

/// A plane instance: its `service.instance.id` and its start time, plane time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instance {
    /// The instance's `service.instance.id`.
    pub id: Uuid,
    /// When it started, as [`PgTotals::start`] read it.
    pub started: SystemTime,
}

impl Instance {
    /// The instance `id`, started at `started`.
    pub fn new(id: Uuid, started: SystemTime) -> Self {
        Self { id, started }
    }
}

/// A series as [`PgTotals::read`] gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    /// The metric's name.
    pub name: String,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// Its value at its instance's last flush.
    pub value: SeriesValue,
}

/// One live instance's series, by name and labels.
#[derive(Clone, Debug, PartialEq)]
pub struct InstanceTotals {
    /// The instance and its start time.
    pub instance: Instance,
    /// The time of its last flush, plane time: the greatest last flush of its rows read.
    pub flushed: SystemTime,
    /// Its series.
    pub series: Vec<Series>,
}

/// Why a stored histogram was left out of a read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnpairedWhy {
    /// The code names no histogram of its name.
    Unknown,
    /// Its bucket counts are not one more than the code's bounds.
    Buckets {
        /// The stored counts.
        stored: usize,
        /// The buckets the code's bounds give.
        expected: usize,
    },
}

/// A stored histogram the read could not pair with bounds in code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unpaired {
    /// Its instance.
    pub instance: Uuid,
    /// The metric's name.
    pub name: String,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// Why it was left out.
    pub why: UnpairedWhy,
}

/// What [`PgTotals::read`] gives: every live instance's series, by instance id, and the stored
/// histograms it left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TotalsRead {
    /// The live instances, by id.
    pub instances: Vec<InstanceTotals>,
    /// The histograms left out, by instance, name and labels.
    pub unpaired: Vec<Unpaired>,
}
