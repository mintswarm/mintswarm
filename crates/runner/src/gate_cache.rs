//! The gate result cache: the local record of gate passes, one entry per gate key, under the
//! directory a caller passes as `--cache DIR`.
//!
//! - **Entries.** A pass of the unit with key `sha256:<hex>` is `v1/<xx>/<hex>.json`, an
//!   [`Entry`], where `<xx>` is the first two hex digits. Only keys of `sha256:` and 64 lowercase
//!   hex digits have an entry path.
//! - **Lookup.** [`lookup`] reads a missing directory or file, an unreadable file, malformed JSON
//!   and an entry whose `key` differs from the one looked up as a miss: a miss only costs a run.
//! - **Record.** [`record`] writes an entry through a temporary file beside it and a no-replace
//!   rename, so an entry is never updated: an existing one, a concurrent writer's included,
//!   reads as [`Recorded::AlreadyRecorded`]. There is no failure entry; failures are never
//!   stored.
//! - **Eviction.** [`evict`] removes the entries whose `recorded_at` is more than 30 days before
//!   the given time. An entry whose `recorded_at` is missing, does not parse or lies in the future
//!   is kept, and so are the dot-prefixed temporaries a killed writer leaves behind.
//!
//! `tool gate-select` and `tool run-gates` look passes up; `tool run-gates`, the gate runner,
//! records the passes of a round and then evicts.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_rules::gate_select::Pass;
use serde::{Deserialize, Serialize};

use crate::tool::atomic_write;

/// The layout version, the first directory under the cache directory.
pub const LAYOUT: &str = "v1";

/// How old an entry may get before [`evict`] removes it, in seconds: 30 days.
pub const MAX_AGE_SECS: u64 = 30 * 86_400;

/// One recorded pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The unit's gate key, `sha256:` and 64 lowercase hex digits.
    pub key: String,
    /// The gate's name.
    pub gate: String,
    /// The unit's crate, or `None` for the whole gate.
    pub unit: Option<String>,
    /// The head commit the pass was recorded at.
    pub head: String,
    /// When it was recorded, `YYYY-MM-DDTHH:MM:SSZ`.
    pub recorded_at: String,
    /// How long the run took, in milliseconds.
    pub duration_ms: u64,
}

/// What [`record`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The entry was written.
    Written,
    /// An entry for the key was already there, and was left as it was.
    AlreadyRecorded,
}

/// The hex digits of `key` when it is `sha256:` and 64 lowercase hex digits.
fn hex_of(key: &str) -> Option<&str> {
    key.strip_prefix("sha256:").filter(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// The entry path of `key` under `dir`, `v1/<xx>/<hex>.json`; `None` for a key that is not
/// `sha256:` and 64 lowercase hex digits.
pub fn entry_path(dir: &Path, key: &str) -> Option<PathBuf> {
    let hex = hex_of(key)?;
    Some(dir.join(LAYOUT).join(&hex[..2]).join(format!("{hex}.json")))
}

/// The recorded pass of `key` under `dir`, or `None` on a miss, as the module describes.
pub fn lookup(dir: &Path, key: &str) -> Option<Pass> {
    let bytes = fs::read(entry_path(dir, key)?).ok()?;
    let entry: Entry = serde_json::from_slice(&bytes).ok()?;
    (entry.key == key).then_some(Pass {
        head: entry.head,
        recorded_at: entry.recorded_at,
    })
}

/// Records `entry` under `dir` once, through [`atomic_write::stage`] and
/// [`atomic_write::Staged::persist_noclobber`]. A key with no entry path is
/// [`ErrorKind::InvalidInput`].
pub fn record(dir: &Path, entry: &Entry) -> io::Result<Recorded> {
    let path = entry_path(dir, &entry.key).ok_or(ErrorKind::InvalidInput)?;
    if path.exists() {
        return Ok(Recorded::AlreadyRecorded);
    }
    let mut bytes = serde_json::to_vec(entry).map_err(io::Error::other)?;
    bytes.push(b'\n');
    match atomic_write::stage(&path, &bytes)?.persist_noclobber() {
        Ok(()) => Ok(Recorded::Written),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(Recorded::AlreadyRecorded),
        Err(error) => Err(error),
    }
}

/// Removes every `v1/*/*.json` entry under `dir` whose `recorded_at` parses and lies more than
/// [`MAX_AGE_SECS`] before `now_secs`, seconds after the Unix epoch; the number removed. A
/// missing directory removes nothing; entries another process removes first are not counted.
pub fn evict(dir: &Path, now_secs: u64) -> io::Result<u64> {
    let mut removed = 0;
    for shard in entries(&dir.join(LAYOUT))? {
        if !shard.is_dir() {
            continue;
        }
        for path in entries(&shard)? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !name.ends_with(".json") || !path.is_file() {
                continue;
            }
            let Some(recorded) = recorded_at(&path) else {
                continue;
            };
            if now_secs.saturating_sub(recorded) <= MAX_AGE_SECS {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(removed)
}

/// The paths in `dir`; none when it does not exist.
fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(read) => read.map(|entry| entry.map(|entry| entry.path())).collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The `recorded_at` of the entry at `path`, when it reads and parses.
fn recorded_at(path: &Path) -> Option<u64> {
    let bytes = fs::read(path).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    parse_utc_seconds(value.get("recorded_at")?.as_str()?)
}
