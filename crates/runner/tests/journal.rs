//! `mintswarm_runner::journal`: the directory, the UTC day files, the append protocol and the
//! reader of the fact journal. The reader's lines are the proto crate's golden journal lines.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_proto::otlp;
use mintswarm_proto::test_fixtures::JOURNAL_LINES;
use mintswarm_runner::journal::{
    self, DEFAULT_UNDER_HOME, JournalError, LOCK_FILE, SkipReason, Skipped,
};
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

/// The first `n` golden journal lines.
fn golden(n: usize) -> Vec<&'static str> {
    let lines: Vec<&str> = JOURNAL_LINES.lines().take(n).collect();
    assert_eq!(lines.len(), n);
    lines
}

#[test]
fn read_skips_trailing_partial_line() {
    let tmp = tempfile::tempdir().unwrap();
    let lines = golden(2);
    let path = tmp.path().join("2026-11-26.jsonl");
    let half = &lines[1][..lines[1].len() / 2];
    fs::write(&path, format!("{}\n{}\n{half}", lines[0], lines[1])).unwrap();
    let days: Vec<_> = journal::read(tmp.path())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(days.len(), 1);
    let expected: Vec<_> = lines
        .iter()
        .map(|line| otlp::decode_line(line).unwrap())
        .collect();
    assert_eq!(days[0].facts, expected);
    assert_eq!(
        days[0].skipped,
        [Skipped {
            path: path.clone(),
            reason: SkipReason::Partial,
        }]
    );
}

#[test]
fn read_skips_undecodable_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let lines = golden(1);
    let path = tmp.path().join("2026-11-26.jsonl");
    fs::write(&path, format!("{{}}\n{}\n\n", lines[0])).unwrap();
    let day = journal::read(tmp.path()).unwrap().next().unwrap().unwrap();
    assert_eq!(day.facts.len(), 1);
    let reasons: Vec<SkipReason> = day.skipped.iter().map(|s| s.reason).collect();
    assert_eq!(
        reasons,
        [SkipReason::Undecodable(1), SkipReason::Undecodable(3)]
    );
}

#[test]
fn read_is_newest_first_and_lazy() {
    let tmp = tempfile::tempdir().unwrap();
    let lines = golden(3);
    let older = tmp.path().join("2026-11-25.jsonl");
    let newer = tmp.path().join("2026-11-26.jsonl");
    fs::write(&older, format!("{}\n", lines[0])).unwrap();
    fs::write(&newer, format!("{}\n", lines[1])).unwrap();
    fs::write(tmp.path().join("notes.jsonl"), "x").unwrap();
    fs::write(tmp.path().join(LOCK_FILE), "").unwrap();
    let mut days = journal::read(tmp.path()).unwrap();
    let first = days.next().unwrap().unwrap();
    assert_eq!(first.path, newer);
    // The older file is read only now, so its new content is what the reader sees.
    fs::write(&older, format!("{}\n", lines[2])).unwrap();
    let second = days.next().unwrap().unwrap();
    assert_eq!(second.path, older);
    assert_eq!(second.facts, [otlp::decode_line(lines[2]).unwrap()]);
    assert!(days.next().is_none());
}

#[test]
fn read_of_a_missing_directory_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let mut days = journal::read(&tmp.path().join("absent")).unwrap();
    assert!(days.next().is_none());
}
