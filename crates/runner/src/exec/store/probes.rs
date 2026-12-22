//! The capability probes' latest results, design §12: one row per probe id, with its source, its
//! result in the JSON form of the generated `ProbeResult`'s result ([`value_json`]) and
//! `observed_at` in unix milliseconds.
//!
//! A record replaces every row, and tells whether anything but `observed_at` changed: an id
//! added or dropped, or another source or result.

use std::collections::BTreeMap;

use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};
use rusqlite::{Connection, params};

use super::{StoreError, sql};
use crate::probe::{result_of, value_json};

/// Replaces the rows with `results`; true when an id, a source or a result differs from the rows
/// replaced.
pub(super) fn record(conn: &Connection, results: &[ProbeResult]) -> Result<bool, StoreError> {
    let before = values(conn)?;
    let after: BTreeMap<String, (String, String)> = results
        .iter()
        .map(|result| {
            (
                result.id.clone(),
                (result.source.clone(), value_json(result)),
            )
        })
        .collect();
    conn.execute("DELETE FROM probes", [])
        .map_err(sql("cannot replace the probe results"))?;
    for result in results {
        conn.execute(
            "INSERT OR REPLACE INTO probes (id, result, source, observed_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![
                result.id,
                value_json(result),
                result.source,
                result.observed_at.as_ref().map(millis)
            ],
        )
        .map_err(sql("cannot record a probe result"))?;
    }
    Ok(before != after)
}

/// Every row, sorted by id.
pub(super) fn list(conn: &Connection) -> Result<Vec<ProbeResult>, StoreError> {
    let mut statement = conn
        .prepare("SELECT id, result, source, observed_at FROM probes ORDER BY id")
        .map_err(sql("cannot read the probe results"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(sql("cannot read the probe results"))?;
    let mut results = Vec::new();
    for row in rows {
        let (id, result, source, observed_at) =
            row.map_err(sql("cannot read the probe results"))?;
        let value = match result {
            None => probe_result::Result::Unknown(probe_result::Unknown {}),
            Some(text) => result_of(&text).map_err(|_| StoreError::Value {
                column: "probes.result",
                value: text,
            })?,
        };
        results.push(ProbeResult {
            id,
            source: source.unwrap_or_default(),
            observed_at: observed_at.map(timestamp),
            result: Some(value),
        });
    }
    Ok(results)
}

/// The id, source and result JSON of every row.
fn values(conn: &Connection) -> Result<BTreeMap<String, (String, String)>, StoreError> {
    let mut statement = conn
        .prepare("SELECT id, source, result FROM probes")
        .map_err(sql("cannot read the probe results"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ),
            ))
        })
        .map_err(sql("cannot read the probe results"))?;
    rows.collect::<Result<_, _>>()
        .map_err(sql("cannot read the probe results"))
}

/// `time` in unix milliseconds, saturating.
fn millis(time: &Timestamp) -> i64 {
    time.seconds
        .saturating_mul(1000)
        .saturating_add(i64::from(time.nanos) / 1_000_000)
}

/// The timestamp of `millis` unix milliseconds.
fn timestamp(millis: i64) -> Timestamp {
    Timestamp {
        seconds: millis.div_euclid(1000),
        // Below 1000 ms, so the nanoseconds fit.
        nanos: i32::try_from(millis.rem_euclid(1000) * 1_000_000).unwrap_or(0),
    }
}
