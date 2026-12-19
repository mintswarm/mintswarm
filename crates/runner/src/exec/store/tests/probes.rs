//! Tests of the probes table: the rows a record leaves, `observed_at` in milliseconds, and the
//! change flag, which ignores `observed_at`.

use std::collections::BTreeMap;

use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};

use super::super::{OutboxMode, Store};
use super::{ManualClock, fresh_runner_dir};

/// A result `id` from `source`, observed at `millis`: `version` when given, else `unknown`.
fn result(id: &str, source: &str, version: Option<&str>, millis: i64) -> ProbeResult {
    ProbeResult {
        id: id.to_owned(),
        source: source.to_owned(),
        observed_at: Some(Timestamp {
            seconds: millis / 1000,
            nanos: i32::try_from(millis % 1000).unwrap() * 1_000_000,
        }),
        result: Some(match version {
            Some(version) => probe_result::Result::Known(probe_result::Known {
                version: Some(version.to_owned()),
                facts: BTreeMap::from([(
                    "logged_in".to_owned(),
                    probe_result::Fact {
                        value: Some(probe_result::fact::Value::Flag(true)),
                    },
                )]),
            }),
            None => probe_result::Result::Unknown(probe_result::Unknown {}),
        }),
    }
}

fn store() -> (tempfile::TempDir, Store) {
    let (tmp, runner_dir) = fresh_runner_dir();
    let store = Store::open(&runner_dir, ManualClock::at(0), OutboxMode::Suppressed).unwrap();
    (tmp, store)
}

#[test]
fn probes_are_stored_with_observed_at() {
    let (_tmp, mut store) = store();
    let results = [
        result("tool.git", "builtin", Some("2.47.1"), 1_795_564_800_123),
        result("toolchain.flutter", "machine", None, 1_795_564_800_456),
    ];
    assert!(store.record_probes(&results).unwrap());
    assert_eq!(store.probes().unwrap(), results);
    let (text, millis): (String, i64) = store
        .conn
        .query_row(
            "SELECT result, observed_at FROM probes WHERE id = 'tool.git'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        text,
        r#"{"known":{"version":"2.47.1","facts":{"logged_in":true}}}"#
    );
    assert_eq!(millis, 1_795_564_800_123);
}

#[test]
fn a_second_record_with_the_same_values_is_unchanged() {
    let (_tmp, mut store) = store();
    let first = [
        result("tool.git", "builtin", Some("2.47.1"), 1_000),
        result("toolchain.flutter", "builtin", None, 1_000),
    ];
    assert!(store.record_probes(&first).unwrap());
    let later = [
        result("tool.git", "builtin", Some("2.47.1"), 9_000),
        result("toolchain.flutter", "builtin", None, 9_000),
    ];
    assert!(!store.record_probes(&later).unwrap());
    assert_eq!(store.probes().unwrap(), later);
}

#[test]
fn a_changed_value_or_a_dropped_probe_is_a_change() {
    let (_tmp, mut store) = store();
    let git = |version, source| result("tool.git", source, version, 1_000);
    let flutter = result("toolchain.flutter", "builtin", None, 1_000);
    assert!(
        store
            .record_probes(&[git(Some("2.47.1"), "builtin"), flutter.clone()])
            .unwrap()
    );
    assert!(
        store
            .record_probes(&[git(Some("2.48.0"), "builtin"), flutter.clone()])
            .unwrap(),
        "another version"
    );
    assert!(
        store
            .record_probes(&[git(Some("2.48.0"), "machine"), flutter.clone()])
            .unwrap(),
        "another source"
    );
    assert!(
        store
            .record_probes(&[git(None, "machine"), flutter.clone()])
            .unwrap(),
        "unknown now"
    );
    assert!(
        store.record_probes(&[git(None, "machine")]).unwrap(),
        "a dropped probe"
    );
    assert!(
        store
            .record_probes(&[git(None, "machine"), flutter])
            .unwrap(),
        "an added probe"
    );
    assert_eq!(store.probes().unwrap().len(), 2);
}
