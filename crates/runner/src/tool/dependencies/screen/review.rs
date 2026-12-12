//! The review mode: every package of `packages.json`, at its locked version, screened from the
//! registry metadata prefetch left and one advisory query, with its flags.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use mintswarm_domain::time::{civil_from_days, days_from_civil};
use mintswarm_rules::exit::Unusable;
use serde_json::{Map, Value, json};

use super::record::{Record, UNAVAILABLE, add_advisories, disqualify, envelope, unscreened, write};
use crate::tool::dependencies::advisories::{AdvisorySource, OsvSource};
use crate::tool::dependencies::prefetch::{Ecosystem, Entry, Shown, load, remove};
use crate::tool::dependencies::transport::Transport;
use crate::tool::dependencies::typosquat::PopularNames;

/// The input file's name under `--dir`.
const PACKAGES: &str = "packages.json";
/// Prefetch's record under `--dir`.
const PREFETCH: &str = "prefetch.json";
/// The record file's name under `--dir`.
const SCREEN: &str = "screen.json";
/// A package younger than this many days is a new package.
const NEW_PACKAGE_DAYS: i64 = 90;
/// A version published fewer than this many days ago is a new version.
const NEW_VERSION_DAYS: i64 = 14;
/// A crate with fewer downloads than this has low downloads.
const LOW_DOWNLOADS: i64 = 10_000;
/// The evidence flags, in the order a record lists them after its disqualifiers.
const EVIDENCE_FLAGS: [&str; 6] = [
    "new_package",
    "new_version",
    "publisher_changed",
    "low_downloads",
    "no_repository",
    "unscreened",
];
/// The signals of a record, each `"unavailable"` until the metadata gives it.
const SIGNALS: [&str; 7] = [
    "age_days",
    "version_age_days",
    "publisher",
    "previous_publisher",
    "publisher_changed",
    "downloads",
    "repository",
];

/// What a review run came to.
pub(super) enum Reviewed {
    /// There is no `packages.json`.
    NoPackages,
    /// The record was written, with its counts.
    Written {
        /// Packages screened.
        screened: usize,
        /// Packages unscreened.
        unscreened: usize,
        /// Packages flagged.
        flagged: usize,
    },
}

/// A package's `prefetch.json` record.
struct Fetched {
    status: String,
    reason: String,
    dir: Option<String>,
}

/// Reviews the packages under `out`, shown as `shown`, asking OSV through `transport`, with
/// `names` as the typosquat list and `today` as days since the epoch, and writes `screen.json`.
pub(super) fn review(
    out: &Path,
    shown: &Shown,
    transport: &dyn Transport,
    names: &PopularNames,
    today: u64,
) -> Result<Reviewed, Unusable> {
    let target = out.join(SCREEN);
    remove(&target).map_err(|error| {
        Unusable::new(format!(
            "cannot remove the stale {}: {error}",
            shown.file(SCREEN)
        ))
    })?;
    let packages = out.join(PACKAGES);
    if !fs::metadata(&packages).is_ok_and(|meta| meta.is_file()) {
        return Ok(Reviewed::NoPackages);
    }
    let entries = load(&packages, &shown.file(PACKAGES))?;
    let fetched = prefetched(out, shown, &entries)?;
    let mut records: Vec<Record> = entries
        .iter()
        .zip(&fetched)
        .map(|(entry, done)| review_package(entry, done, out, names, today))
        .collect();
    let source = OsvSource::new(transport);
    add_advisories(&mut records, &source);
    for record in &mut records {
        disqualify(record);
        flag(record);
    }
    let tally = |test: &dyn Fn(&Record) -> bool| records.iter().filter(|r| test(r)).count();
    let unscreened = tally(&|record| record.get("status") == Some(&json!("unscreened")));
    let flagged = tally(&|record| record.get("flagged") == Some(&Value::Bool(true)));
    let screened = records.len() - unscreened;
    let (year, month, day) = civil_from_days(today);
    let date = format!("{year:04}-{month:02}-{day:02}");
    let written = envelope("review", &date, source.name(), records);
    write(&target, &written)
        .map_err(|error| Unusable::new(format!("cannot write {}: {error}", shown.file(SCREEN))))?;
    Ok(Reviewed::Written {
        screened,
        unscreened,
        flagged,
    })
}

/// The `prefetch.json` record of each entry, in order, checked to match it.
fn prefetched(out: &Path, shown: &Shown, entries: &[Entry]) -> Result<Vec<Fetched>, Unusable> {
    let path = shown.file(PREFETCH);
    let data: Value = fs::read_to_string(out.join(PREFETCH))
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
        .map_err(|error| Unusable::new(format!("cannot read {path}: {error}")))?;
    let records = data
        .get("packages")
        .and_then(Value::as_array)
        .filter(|records| records.len() == entries.len())
        .ok_or_else(|| {
            Unusable::new(format!(
                "{path} does not list the packages of packages.json"
            ))
        })?;
    records
        .iter()
        .zip(entries)
        .enumerate()
        .map(|(index, (record, entry))| {
            matching(record, entry).ok_or_else(|| {
                Unusable::new(format!(
                    "{path}: package {} does not match packages.json",
                    index + 1
                ))
            })
        })
        .collect()
}

/// `record` as a [`Fetched`], when it names `entry` and has the shape prefetch writes.
fn matching(record: &Value, entry: &Entry) -> Option<Fetched> {
    let object = record.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str);
    let same = text("ecosystem") == Some(entry.ecosystem.name())
        && text("lockfile") == Some(entry.lockfile.as_str())
        && text("name") == Some(entry.name.as_str())
        && text("version") == Some(entry.version.as_str());
    if !same {
        return None;
    }
    let dir = match object.get("dir")? {
        Value::Null => None,
        Value::String(dir) => Some(dir.clone()),
        _ => return None,
    };
    Some(Fetched {
        status: text("status")?.to_owned(),
        reason: text("reason")?.to_owned(),
        dir,
    })
}

/// Whether `path` is not a plain relative path: empty, absolute, with a backslash, or with an
/// empty, `.` or `..` part.
fn unsafe_path(path: &str) -> bool {
    path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

/// The record of one locked package, before advisories.
fn review_package(
    entry: &Entry,
    fetched: &Fetched,
    out: &Path,
    names: &PopularNames,
    today: u64,
) -> Record {
    let (ecosystem, advisory_ecosystem) = match entry.ecosystem {
        Ecosystem::Cargo => (
            "crates.io",
            crate::tool::dependencies::advisories::Ecosystem::Crates,
        ),
        Ecosystem::Npm => ("npm", crate::tool::dependencies::advisories::Ecosystem::Npm),
    };
    let signals: Map<String, Value> = SIGNALS
        .iter()
        .map(|key| ((*key).to_owned(), Value::from(UNAVAILABLE)))
        .collect();
    let typosquat_of = names
        .for_ecosystem(advisory_ecosystem)
        .typosquat_of(&entry.name);
    let mut record = Record::new();
    for (key, value) in [
        ("name", json!(entry.name)),
        ("ecosystem", json!(ecosystem)),
        ("lockfile", json!(entry.lockfile)),
        ("version", json!(entry.version)),
        ("direct", json!(entry.direct)),
        ("status", json!("screened")),
        ("reason", json!("")),
        ("signals", Value::Object(signals)),
        (
            "problems",
            json!({
                "advisories": null,
                "yanked": null,
                "deprecated": null,
                "typosquat_of": typosquat_of,
            }),
        ),
        ("disqualifiers", json!([])),
    ] {
        record.insert(key.to_owned(), value);
    }
    if fetched.status != "fetched" {
        unscreened(
            &mut record,
            &format!("prefetch {}: {}", fetched.status, fetched.reason),
        );
        return record;
    }
    let expected = format!(
        "{}/{}@{}",
        entry.ecosystem.name(),
        entry.name,
        entry.version
    );
    if fetched.dir.as_deref() != Some(expected.as_str()) || unsafe_path(&expected) {
        unscreened(
            &mut record,
            &format!("prefetch.json gives no usable directory for {expected}"),
        );
        return record;
    }
    let registry = match read_registry(&out.join(&expected).join("metadata.json")) {
        Ok(registry) => registry,
        Err(why) => {
            unscreened(
                &mut record,
                &format!("cannot read {expected}/metadata.json: {why}"),
            );
            return record;
        }
    };
    record.insert(
        "signals".to_owned(),
        Value::Object(signals_of(ecosystem, &registry, today)),
    );
    if let Some(Value::Object(problems)) = record.get_mut("problems") {
        if ecosystem == "crates.io" {
            let yanked = mapping(registry.get("version")).get("yanked") == Some(&Value::Bool(true));
            problems.insert("yanked".to_owned(), Value::Bool(yanked));
        } else if let Some(deprecated) = registry.get("deprecated").filter(|d| truthy(d)) {
            let text = match deprecated {
                Value::String(text) => text.clone(),
                _ => "deprecated".to_owned(),
            };
            problems.insert("deprecated".to_owned(), Value::from(text));
        }
    }
    record
}

/// Whether `value` is true as Python's `bool` reads it.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The `registry` object of the `metadata.json` at `path`; why it cannot be read otherwise. A
/// symlink is refused, never followed.
fn read_registry(path: &Path) -> Result<Map<String, Value>, String> {
    let meta = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if meta.file_type().is_symlink() {
        return Err("a symlink".to_owned());
    }
    let text = fs::read_to_string(path).map_err(|error: io::Error| error.to_string())?;
    let data: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    match data.get("registry") {
        Some(Value::Object(registry)) => Ok(registry.clone()),
        _ => Err("no registry metadata".to_owned()),
    }
}

/// `value` when it is an object, else an empty one.
pub(super) fn mapping(value: Option<&Value>) -> &Map<String, Value> {
    static EMPTY: LazyLock<Map<String, Value>> = LazyLock::new(Map::new);
    value.and_then(Value::as_object).unwrap_or(&EMPTY)
}

/// `value` when it is a non-empty string, else `"unavailable"`.
fn text_or_unavailable(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Value::from(text.clone()),
        _ => Value::from(UNAVAILABLE),
    }
}

/// `value` when it is a non-negative integer, else `"unavailable"`.
pub(super) fn count(value: Option<&Value>) -> Value {
    value
        .and_then(Value::as_u64)
        .map_or_else(|| Value::from(UNAVAILABLE), Value::from)
}

/// The repository link under `key` in `holder`: null when `holder` says there is none,
/// `"unavailable"` when it cannot tell.
fn repository_link(holder: &Map<String, Value>, key: &str) -> Value {
    match holder.get(key) {
        None => Value::from(UNAVAILABLE),
        Some(Value::Null) => Value::Null,
        Some(Value::String(link)) if link.is_empty() => Value::Null,
        Some(Value::String(link)) => Value::from(link.clone()),
        Some(_) => Value::from(UNAVAILABLE),
    }
}

/// The day of the ISO timestamp `value`, from its first ten characters, as days since the epoch.
pub(super) fn day(value: Option<&Value>) -> Option<u64> {
    let text: String = value?.as_str()?.chars().take(10).collect();
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<u64> {
        let part = bytes.get(range)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    days_from_civil(digits(0..4)?, digits(5..7)?, digits(8..10)?)
}

/// Whole days from the ISO timestamp `value` to `today`, negative for a later day, or
/// `"unavailable"`.
pub(super) fn days_since(value: Option<&Value>, today: u64) -> Value {
    match day(value) {
        Some(when) => {
            let to = i64::try_from(today).unwrap_or(i64::MAX);
            let from = i64::try_from(when).unwrap_or(i64::MAX);
            Value::from(to - from)
        }
        None => Value::from(UNAVAILABLE),
    }
}

/// The evidence for the locked version, from the prefetched registry metadata only.
fn signals_of(ecosystem: &str, registry: &Map<String, Value>, today: u64) -> Map<String, Value> {
    let unavailable = Value::from(UNAVAILABLE);
    let (created, published, publisher, downloads, repository, previous_key, known_history) =
        if ecosystem == "crates.io" {
            let info = mapping(registry.get("crate"));
            let release = mapping(registry.get("version"));
            let downloads = if info.contains_key("downloads") {
                count(info.get("downloads"))
            } else {
                unavailable.clone()
            };
            let repository = if registry.contains_key("crate") {
                repository_link(info, "repository")
            } else {
                unavailable.clone()
            };
            (
                info.get("created_at"),
                release.get("created_at"),
                release.get("published_by"),
                downloads,
                repository,
                "published_by",
                true,
            )
        } else {
            (
                registry.get("created"),
                registry.get("time"),
                registry.get("publisher"),
                unavailable.clone(),
                repository_link(registry, "repository"),
                "publisher",
                registry.get("source").and_then(Value::as_str) == Some("packument"),
            )
        };
    let publisher = text_or_unavailable(publisher);
    let previous_publisher = match registry.get("previous") {
        _ if !known_history => unavailable.clone(),
        Some(Value::Null) => Value::Null,
        Some(Value::Object(previous)) => text_or_unavailable(previous.get(previous_key)),
        _ => unavailable.clone(),
    };
    let changed = if previous_publisher.is_null() {
        Value::Null
    } else if publisher != unavailable && previous_publisher != unavailable {
        Value::Bool(publisher != previous_publisher)
    } else {
        unavailable
    };
    let mut signals = Map::new();
    signals.insert("age_days".to_owned(), days_since(created, today));
    signals.insert("version_age_days".to_owned(), days_since(published, today));
    signals.insert("publisher".to_owned(), publisher);
    signals.insert("previous_publisher".to_owned(), previous_publisher);
    signals.insert("publisher_changed".to_owned(), changed);
    signals.insert("downloads".to_owned(), downloads);
    signals.insert("repository".to_owned(), repository);
    signals
}

/// Sets `record`'s `flags` and `flagged` from its disqualifiers, its signals and its status.
/// Only an integer under a threshold, a literal `true` or a literal null raises a flag, so an
/// `"unavailable"` value never does.
fn flag(record: &mut Record) {
    let empty = Map::new();
    let signals = record
        .get("signals")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let under = |key: &str, limit: i64| {
        signals
            .get(key)
            .and_then(Value::as_i64)
            .is_some_and(|value| value < limit)
    };
    let crates = record.get("ecosystem").and_then(Value::as_str) == Some("crates.io");
    let hit = |name: &str| match name {
        "new_package" => under("age_days", NEW_PACKAGE_DAYS),
        "new_version" => under("version_age_days", NEW_VERSION_DAYS),
        "publisher_changed" => signals.get("publisher_changed") == Some(&Value::Bool(true)),
        "low_downloads" => crates && under("downloads", LOW_DOWNLOADS),
        "no_repository" => signals.get("repository").is_some_and(Value::is_null),
        _ => record.get("status").and_then(Value::as_str) == Some("unscreened"),
    };
    let mut flags: Vec<Value> = record
        .get("disqualifiers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    flags.extend(
        EVIDENCE_FLAGS
            .iter()
            .filter(|name| hit(name))
            .map(|name| Value::from(*name)),
    );
    let flagged = !flags.is_empty();
    record.insert("flags".to_owned(), Value::Array(flags));
    record.insert("flagged".to_owned(), Value::Bool(flagged));
}
