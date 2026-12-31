//! `mintswarm_proto::otlp::journal`: the fact journal's directory rule, its day-file reader, its
//! skip rules, its day-file name rule and the export each decoded line gives. The reader's lines are the golden
//! journal lines.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mintswarm_proto::otlp::journal::{
    DEFAULT_UNDER_HOME, NoDirectory, ReadError, SkipReason, Skipped,
};
use mintswarm_proto::otlp::{self, journal, json};
use mintswarm_proto::test_fixtures::JOURNAL_LINES;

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
    assert_eq!(days[0].clone().into_facts(), expected);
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
    assert_eq!(day.facts().count(), 1);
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
    fs::write(tmp.path().join(".lock"), "").unwrap();
    let mut days = journal::read(tmp.path()).unwrap();
    let first = days.next().unwrap().unwrap();
    assert_eq!(first.path, newer);
    // The older file is read only now, so its new content is what the reader sees.
    fs::write(&older, format!("{}\n", lines[2])).unwrap();
    let second = days.next().unwrap().unwrap();
    assert_eq!(second.path, older);
    assert_eq!(second.into_facts(), [otlp::decode_line(lines[2]).unwrap()]);
    assert!(days.next().is_none());
}

#[test]
fn read_of_a_missing_directory_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let mut days = journal::read(&tmp.path().join("absent")).unwrap();
    assert!(days.next().is_none());
}

#[test]
fn skip_reasons_print_as_before() {
    assert_eq!(SkipReason::Partial.to_string(), "a trailing partial line");
    assert_eq!(SkipReason::Undecodable(3).to_string(), "undecodable line 3");
}

#[test]
fn every_decoded_lines_export_writes_the_line_back() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("2026-11-26.jsonl"), JOURNAL_LINES).unwrap();
    let day = journal::read(tmp.path()).unwrap().next().unwrap().unwrap();
    assert!(day.skipped.is_empty(), "{:?}", day.skipped);
    let golden: Vec<&str> = JOURNAL_LINES.lines().collect();
    assert_eq!(day.lines.len(), golden.len());
    for (line, text) in day.lines.iter().zip(golden) {
        assert_eq!(json::to_json(&line.export), text);
        assert_eq!(otlp::decode(&line.export).unwrap(), line.fact);
    }
}

#[test]
fn is_day_file_accepts_only_dated_jsonl_names() {
    assert!(journal::is_day_file("2026-11-26.jsonl"));
    for name in ["notes.jsonl", ".lock", "2026-11-26.json", "2026-1-26.jsonl"] {
        assert!(!journal::is_day_file(name), "{name}");
    }
}

#[test]
fn a_read_error_names_its_path() {
    let path = PathBuf::from("/journal/2026-11-26.jsonl");
    let error = ReadError {
        action: "read",
        path: path.clone(),
        source: io::Error::other("injected"),
    };
    let text = error.to_string();
    let prefix = format!("cannot read {}: ", path.display());
    assert!(text.starts_with(&prefix), "{text}");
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
        assert_eq!(journal::directory(env, home), Err(NoDirectory));
    }
}
