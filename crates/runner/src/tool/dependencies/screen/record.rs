//! The version 1 `screen.json` record both screen modes write: the envelope, the advisory merge,
//! the disqualifiers in their order, the unscreened rule and the write.
//!
//! Package records are JSON objects. A record is screened until something makes it
//! [`unscreened`], with a reason; [`add_advisories`] asks the advisory source once about every
//! screened record and [`disqualify`] lists the disqualifiers its problems raise.

use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::tool::dependencies::advisories::{
    Advisory, AdvisorySource, Ecosystem, Package, TEXT_CAP,
};
use crate::tool::dependencies::prefetch::write_json;

/// The record's `tool`.
pub(super) const TOOL: &str = "dependency-screen";
/// The record's `version`.
pub(super) const RECORD_VERSION: u64 = 1;
/// The disqualifiers, in the order a record lists them.
pub(super) const DISQUALIFIERS: [&str; 4] = ["advisory", "yanked", "deprecated", "typosquat"];
/// The value of a signal the registry metadata does not give.
pub(super) const UNAVAILABLE: &str = "unavailable";
/// A package record.
pub(super) type Record = Map<String, Value>;

/// The record of `advisory`: `{id, summary, source, aliases}`.
fn advisory(advisory: &Advisory) -> Value {
    json!({
        "id": advisory.id,
        "summary": advisory.summary,
        "source": advisory.source,
        "aliases": advisory.aliases,
    })
}

/// Marks `record` unscreened for `reason`, cut to [`TEXT_CAP`] characters, or for `cannot be
/// screened` when `reason` is empty.
pub(super) fn unscreened(record: &mut Record, reason: &str) {
    let reason: String = reason.chars().take(TEXT_CAP).collect();
    let reason = if reason.is_empty() {
        "cannot be screened".to_owned()
    } else {
        reason
    };
    record.insert("status".to_owned(), Value::from("unscreened"));
    record.insert("reason".to_owned(), Value::from(reason));
}

/// Whether `record` is still screened.
fn screened(record: &Record) -> bool {
    record.get("status").and_then(Value::as_str) == Some("screened")
}

/// The package `record` names, when its ecosystem is one the advisory source knows.
fn package(record: &Record) -> Option<Package> {
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let ecosystem = match text("ecosystem")? {
        "crates.io" => Ecosystem::Crates,
        "npm" => Ecosystem::Npm,
        _ => return None,
    };
    Some(Package {
        ecosystem,
        name: text("name")?.to_owned(),
        version: text("version")?.to_owned(),
    })
}

/// Fills each screened record's `problems.advisories` from `source`, asked once about the
/// screened packages without duplicates. A query that fails as a whole makes every screened
/// record unscreened; a package the answer lacks, or holds an error for, makes its records
/// unscreened alone.
pub(super) fn add_advisories(records: &mut [Record], source: &dyn AdvisorySource) {
    let mut keys: Vec<Option<Package>> = Vec::with_capacity(records.len());
    let mut packages: Vec<Package> = Vec::new();
    for record in records.iter_mut() {
        if !screened(record) {
            keys.push(None);
            continue;
        }
        let Some(found) = package(record) else {
            unscreened(
                record,
                "advisory query failed: no advisory ecosystem for this package",
            );
            keys.push(None);
            continue;
        };
        if !packages.contains(&found) {
            packages.push(found.clone());
        }
        keys.push(Some(found));
    }
    if packages.is_empty() {
        return;
    }
    let answer = match source.query(&packages) {
        Ok(answer) => answer,
        Err(error) => {
            for (record, key) in records.iter_mut().zip(&keys) {
                if key.is_some() {
                    unscreened(record, &format!("advisory query failed: {error}"));
                }
            }
            return;
        }
    };
    for (record, key) in records.iter_mut().zip(&keys) {
        let Some(key) = key else {
            continue;
        };
        match answer.get(key) {
            Some(Ok(found)) => {
                if let Some(Value::Object(problems)) = record.get_mut("problems") {
                    let list: Vec<Value> = found.iter().map(advisory).collect();
                    problems.insert("advisories".to_owned(), Value::Array(list));
                }
            }
            Some(Err(error)) => unscreened(record, &format!("advisory query failed: {error}")),
            None => unscreened(record, "advisory query failed: no answer for this package"),
        }
    }
}

/// Whether `value` is true as Python's `bool` reads it.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Sets `record`'s `disqualifiers` from its problems, in the order of [`DISQUALIFIERS`].
pub(super) fn disqualify(record: &mut Record) {
    let empty = Map::new();
    let problems = record
        .get("problems")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let hit = |name: &str| match name {
        "advisory" => truthy(problems.get("advisories")),
        "yanked" => problems.get("yanked") == Some(&Value::Bool(true)),
        "deprecated" => truthy(problems.get("deprecated")),
        _ => problems.get("typosquat_of").is_some_and(|of| !of.is_null()),
    };
    let found: Vec<Value> = DISQUALIFIERS
        .iter()
        .filter(|name| hit(name))
        .map(|name| Value::from(*name))
        .collect();
    record.insert("disqualifiers".to_owned(), Value::Array(found));
}

/// The record of a run in `mode` on `date` (`YYYY-MM-DD`), with `source_name` as the advisory
/// source, over `records`.
pub(super) fn envelope(mode: &str, date: &str, source_name: &str, records: Vec<Record>) -> Value {
    let packages: Vec<Value> = records.into_iter().map(Value::Object).collect();
    json!({
        "tool": TOOL,
        "version": RECORD_VERSION,
        "mode": mode,
        "date": date,
        "advisory_source": source_name,
        "packages": packages,
    })
}

/// Writes `envelope` to `path` atomically, at mode 0644, laid out as Python's
/// `json.dumps(indent=2, sort_keys=True)` lays it out, with a final newline.
pub(super) fn write(path: &Path, envelope: &Value) -> io::Result<()> {
    write_json(path, envelope, true)
}
