//! `mintswarm_runner::journal`: the directory, the UTC day files and the append protocol of the
//! fact journal. The reader's tests are in `crates/proto/tests/journal.rs`; the day-file names
//! and the metrics fixture lines are checked here against that reader.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_proto::otlp;
use mintswarm_runner::journal::{self, DEFAULT_UNDER_HOME, JournalError, LOCK_FILE};
use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;

/// 2026-11-26, the day 20 783 after the epoch.
const DAY: u64 = 20_783;

fn at(secs: u64, nanos: u32) -> SystemTime {
    UNIX_EPOCH + Duration::new(secs, nanos)
}

fn lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .expect("the day file reads")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Whether a second, non-blocking exclusive lock on the journal's lock file would block.
fn lock_held(dir: &Path) -> bool {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(LOCK_FILE))
        .expect("the lock file opens");
    match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => false,
        Err(errno) => {
            assert_eq!(errno, Errno::WOULDBLOCK);
            true
        }
    }
}

#[test]
fn day_file_is_the_utc_day_of_the_write() {
    let dir = Path::new("/journal");
    assert_eq!(
        journal::day_file(dir, 0),
        Path::new("/journal/1970-01-01.jsonl")
    );
    assert_eq!(
        journal::day_file(dir, DAY * 86_400),
        Path::new("/journal/2026-11-26.jsonl")
    );
    assert_eq!(
        journal::day_file(dir, DAY * 86_400 + 86_399),
        Path::new("/journal/2026-11-26.jsonl")
    );
    let tmp = tempfile::tempdir().unwrap();
    let path = journal::append(tmp.path(), "{}", || at(DAY * 86_400 + 3_600, 0)).unwrap();
    assert_eq!(path, tmp.path().join("2026-11-26.jsonl"));
}

#[test]
fn day_is_read_under_the_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let mut read = false;
    journal::append(tmp.path(), "{}", || {
        assert!(lock_held(tmp.path()), "the clock is read without the lock");
        read = true;
        at(DAY * 86_400, 0)
    })
    .unwrap();
    assert!(read);
}

#[test]
fn writes_around_midnight_go_whole_to_their_days() {
    let tmp = tempfile::tempdir().unwrap();
    let before = journal::append(tmp.path(), "{\"before\":1}", || {
        at(DAY * 86_400 + 86_399, 999_999_999)
    })
    .unwrap();
    let after = journal::append(tmp.path(), "{\"after\":1}", || at((DAY + 1) * 86_400, 0)).unwrap();
    assert_eq!(before, tmp.path().join("2026-11-26.jsonl"));
    assert_eq!(after, tmp.path().join("2026-11-27.jsonl"));
    assert_eq!(fs::read_to_string(&before).unwrap(), "{\"before\":1}\n");
    assert_eq!(fs::read_to_string(&after).unwrap(), "{\"after\":1}\n");
}

#[test]
fn line_and_newline_appended_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let clock = || at(DAY * 86_400, 0);
    let path = journal::append(tmp.path(), "{\"n\":1}", clock).unwrap();
    journal::append(tmp.path(), "{\"n\":2}", clock).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"n\":1}\n{\"n\":2}\n");
}

#[test]
fn concurrent_appends_keep_every_line_whole() {
    const THREADS: usize = 8;
    const PER_THREAD: usize = 50;
    const SIZE: usize = 8 * 1024;
    let tmp = Arc::new(tempfile::tempdir().unwrap());
    let line = |thread: usize, n: usize| {
        let head = format!("{{\"thread\":{thread},\"n\":{n},\"pad\":\"");
        let pad = "x".repeat(SIZE - head.len() - 2);
        format!("{head}{pad}\"}}")
    };
    let handles: Vec<_> = (0..THREADS)
        .map(|thread| {
            let tmp = Arc::clone(&tmp);
            std::thread::spawn(move || {
                for n in 0..PER_THREAD {
                    journal::append(tmp.path(), &line(thread, n), || at(DAY * 86_400, 0)).unwrap();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let written = lines(&tmp.path().join("2026-11-26.jsonl"));
    assert_eq!(written.len(), THREADS * PER_THREAD);
    let expected: BTreeSet<String> = (0..THREADS)
        .flat_map(|thread| (0..PER_THREAD).map(move |n| line(thread, n)))
        .collect();
    let actual: BTreeSet<String> = written.into_iter().collect();
    assert_eq!(actual, expected);
}

#[test]
fn lock_released_after_append() {
    let tmp = tempfile::tempdir().unwrap();
    journal::append(tmp.path(), "{}", || at(DAY * 86_400, 0)).unwrap();
    assert!(!lock_held(tmp.path()));
}

#[test]
fn line_with_newline_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("journal");
    let error = journal::append(&dir, "{}\n{}", || at(DAY * 86_400, 0)).unwrap_err();
    assert!(matches!(error, JournalError::Newline), "{error:?}");
    assert!(!dir.exists());
}

#[test]
fn directory_prefers_the_env_over_home() {
    let env = OsStr::new("/data/journal");
    let home = OsStr::new("/home/bee");
    assert_eq!(
        journal::directory(Some(env), Some(home)).unwrap(),
        Path::new("/data/journal")
    );
    assert_eq!(
        journal::directory(None, Some(home)).unwrap(),
        Path::new("/home/bee").join(DEFAULT_UNDER_HOME)
    );
    assert_eq!(
        journal::directory(Some(OsStr::new("")), Some(home)).unwrap(),
        Path::new("/home/bee/mintswarm-data/journal")
    );
}

#[test]
fn directory_without_env_or_home_refused() {
    for (env, home) in [
        (None, None),
        (Some(OsStr::new("")), None),
        (None, Some(OsStr::new(""))),
    ] {
        let error = journal::directory(env, home).unwrap_err();
        assert!(matches!(error, JournalError::NoDirectory), "{error:?}");
    }
}

#[test]
fn directory_created_when_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a/b/journal");
    let path = journal::append(&dir, "{}", || at(DAY * 86_400, 0)).unwrap();
    assert_eq!(path, dir.join("2026-11-26.jsonl"));
    assert!(dir.join(LOCK_FILE).is_file());
    assert_eq!(fs::read_to_string(path).unwrap(), "{}\n");
}

#[test]
fn day_file_names_pass_the_readers_check() {
    let dir = Path::new("/journal");
    // 4 102 444 800 is 2100-01-01T00:00:00Z.
    for secs in [
        0,
        DAY * 86_400,
        DAY * 86_400 + 86_399,
        4_102_444_800 + 86_400 * 40,
    ] {
        let path = journal::day_file(dir, secs);
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(otlp::journal::is_day_file(name), "{name}");
    }
}

#[test]
fn metrics_fixture_lines_write_back_byte_for_byte() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/metrics/journal");
    let mut count = 0;
    for day in otlp::journal::read(&dir).unwrap() {
        let day = day.unwrap();
        assert!(day.skipped.is_empty(), "{:?}", day.skipped);
        let text = fs::read_to_string(&day.path).unwrap();
        let expected: Vec<&str> = text.lines().collect();
        let written: Vec<String> = day
            .lines
            .iter()
            .map(|line| otlp::json::to_json(&line.export))
            .collect();
        assert_eq!(written, expected, "{}", day.path.display());
        count += written.len();
    }
    assert!(count > 0, "the fixture journal is empty");
}
