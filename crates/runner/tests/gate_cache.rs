//! The gate result cache's store against a temporary directory: the entry path, writing once
//! through a temporary file and a no-replace rename, lookup misses, and 30-day eviction.

use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_domain::time::format_utc_seconds;
use mintswarm_rules::gate_select::Pass;
use mintswarm_runner::gate_cache::{Entry, Recorded, entry_path, evict, lookup, record};

const DAY: u64 = 86_400;
/// 2026-12-01T00:00:00Z.
const NOW: u64 = 1_796_083_200;

/// A key from the hex digit `digit`.
fn key(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

fn entry(key: &str, recorded_at: &str) -> Entry {
    Entry {
        key: key.to_owned(),
        gate: "rust-test".to_owned(),
        unit: Some("mintswarm-runner".to_owned()),
        head: "c".repeat(40),
        recorded_at: recorded_at.to_owned(),
        duration_ms: 1234,
    }
}

/// Every file under `dir`, relative and sorted.
fn files(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for item in fs::read_dir(dir).expect("the directory is readable") {
            let path = item.expect("an entry is readable").path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).expect("under the root");
                found.push(relative.to_string_lossy().into_owned());
            }
        }
    }
    let mut found = Vec::new();
    if dir.exists() {
        walk(dir, dir, &mut found);
    }
    found.sort();
    found
}

fn path_of(dir: &Path, key: &str) -> PathBuf {
    entry_path(dir, key).expect("a key with an entry path")
}

#[test]
fn entry_paths_take_only_sha256_keys() {
    let dir = Path::new("/cache");
    let hex = "0a".repeat(32);
    assert_eq!(
        entry_path(dir, &format!("sha256:{hex}")),
        Some(PathBuf::from(format!("/cache/v1/0a/{hex}.json")))
    );
    for bad in [
        hex.clone(),
        format!("sha1:{hex}"),
        format!("sha256:{}", "0A".repeat(32)),
        format!("sha256:{}", &hex[..63]),
        format!("sha256:{hex}0"),
        format!("sha256:{}/../x", &hex[..58]),
    ] {
        assert_eq!(entry_path(dir, &bad), None, "{bad}");
    }
}

#[test]
fn record_writes_the_entry_path_and_leaves_no_temporary() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let key = key('a');
    let written = entry(&key, "2026-12-01T10:00:00Z");
    assert_eq!(
        record(dir.path(), &written).expect("the entry is written"),
        Recorded::Written
    );
    assert_eq!(
        files(dir.path()),
        [format!("v1/aa/{}.json", "a".repeat(64))]
    );
    let read: Entry = serde_json::from_slice(
        &fs::read(path_of(dir.path(), &key)).expect("the entry is readable"),
    )
    .expect("the entry is JSON");
    assert_eq!(read, written);
    assert_eq!(
        lookup(dir.path(), &key),
        Some(Pass {
            head: "c".repeat(40),
            recorded_at: "2026-12-01T10:00:00Z".to_owned(),
        })
    );
}

#[test]
fn record_never_overwrites() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let key = key('b');
    record(dir.path(), &entry(&key, "2026-12-01T10:00:00Z")).expect("the first record");
    let before = fs::read(path_of(dir.path(), &key)).expect("the entry");
    let other = Entry {
        head: "d".repeat(40),
        duration_ms: 1,
        ..entry(&key, "2026-12-02T10:00:00Z")
    };
    assert_eq!(
        record(dir.path(), &other).expect("the second record"),
        Recorded::AlreadyRecorded
    );
    assert_eq!(
        fs::read(path_of(dir.path(), &key)).expect("the entry"),
        before
    );
    assert_eq!(files(dir.path()).len(), 1, "no temporary is left");
}

#[test]
fn record_refuses_a_key_with_no_entry_path() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let error = record(dir.path(), &entry("sha256:xyz", "2026-12-01T10:00:00Z"))
        .expect_err("the key has no entry path");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(files(dir.path()).is_empty());
}

#[test]
fn lookup_reads_misses() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let missing = dir.path().join("absent");
    assert_eq!(lookup(&missing, &key('a')), None, "a missing directory");
    assert_eq!(lookup(dir.path(), &key('a')), None, "a missing file");
    assert_eq!(lookup(dir.path(), "sha256:short"), None, "a malformed key");

    let malformed = key('b');
    let path = path_of(dir.path(), &malformed);
    fs::create_dir_all(path.parent().expect("a shard")).expect("the shard");
    fs::write(&path, b"{not json").expect("a malformed entry");
    assert_eq!(lookup(dir.path(), &malformed), None, "malformed JSON");

    let mismatched = key('c');
    let path = path_of(dir.path(), &mismatched);
    fs::create_dir_all(path.parent().expect("a shard")).expect("the shard");
    let other = serde_json::to_vec(&entry(&key('d'), "2026-12-01T10:00:00Z")).expect("JSON");
    fs::write(&path, other).expect("an entry under another key");
    assert_eq!(lookup(dir.path(), &mismatched), None, "a mismatched key");

    let unreadable = key('e');
    let path = path_of(dir.path(), &unreadable);
    fs::create_dir_all(&path).expect("a directory where the entry goes");
    assert_eq!(lookup(dir.path(), &unreadable), None, "an unreadable entry");
}

#[test]
fn evict_removes_only_entries_older_than_30_days() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let at = |days_ago: u64| format_utc_seconds(NOW - days_ago * DAY);
    let old = key('1');
    let edge = key('2');
    let young = key('3');
    let future = key('4');
    let older_by_a_second = key('7');
    record(dir.path(), &entry(&old, &at(31))).expect("an old entry");
    record(dir.path(), &entry(&edge, &at(30))).expect("an entry exactly 30 days old");
    record(dir.path(), &entry(&young, &at(29))).expect("a young entry");
    record(dir.path(), &entry(&future, &format_utc_seconds(NOW + DAY))).expect("a future entry");
    record(
        dir.path(),
        &entry(&older_by_a_second, &format_utc_seconds(NOW - 30 * DAY - 1)),
    )
    .expect("an entry 30 days and a second old");

    let missing = key('5');
    let path = path_of(dir.path(), &missing);
    fs::create_dir_all(path.parent().expect("a shard")).expect("the shard");
    let value = serde_json::json!({"key": missing, "gate": "rust-test", "head": "c"});
    fs::write(&path, value.to_string()).expect("an entry without recorded_at");
    let unparsable = key('6');
    let path = path_of(dir.path(), &unparsable);
    fs::create_dir_all(path.parent().expect("a shard")).expect("the shard");
    fs::write(
        &path,
        serde_json::to_vec(&entry(&unparsable, "a month ago")).expect("JSON"),
    )
    .expect("an entry with an unparsable recorded_at");
    let temporary = dir.path().join("v1/11/.stale.json.abc123");
    fs::write(&temporary, b"{}").expect("a temporary a killed writer left");

    let before = files(dir.path());
    assert_eq!(evict(dir.path(), NOW).expect("eviction"), 2);
    let removed: Vec<String> = [&old, &older_by_a_second]
        .iter()
        .map(|key| {
            path_of(dir.path(), key)
                .strip_prefix(dir.path())
                .expect("under the cache")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let expected: Vec<String> = before
        .into_iter()
        .filter(|file| !removed.contains(file))
        .collect();
    assert_eq!(files(dir.path()), expected);
    assert_eq!(evict(dir.path(), NOW).expect("a second eviction"), 0);
}

#[test]
fn evict_on_a_missing_directory_removes_nothing() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    assert_eq!(evict(&dir.path().join("absent"), NOW).expect("eviction"), 0);
}
