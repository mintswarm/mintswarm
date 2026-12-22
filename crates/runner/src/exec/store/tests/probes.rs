//! Tests of the probes table: the rows a record leaves, `observed_at` in milliseconds, the
//! change flag, which ignores `observed_at`, and the rows an earlier runner stored.

use std::collections::BTreeMap;

use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};

use super::super::{OutboxMode, Store, StoreError};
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

/// Inserts the row `id` with the stored `result` text, as an earlier runner left it.
fn insert(store: &Store, id: &str, result: Option<&str>) {
    store
        .conn
        .execute(
            "INSERT INTO probes (id, result, source, observed_at) VALUES (?1, ?2, 'builtin', 1000)",
            rusqlite::params![id, result],
        )
        .unwrap();
}

/// A result `id` from `builtin` at 1000 ms with `result`.
fn stored(id: &str, result: probe_result::Result) -> ProbeResult {
    ProbeResult {
        id: id.to_owned(),
        source: "builtin".to_owned(),
        observed_at: Some(Timestamp {
            seconds: 1,
            nanos: 0,
        }),
        result: Some(result),
    }
}

#[test]
fn rows_stored_by_an_earlier_runner_read_back_and_record_unchanged() {
    let (_tmp, mut store) = store();
    let texts = [
        ("tool.a", r#""unknown""#),
        ("tool.b", r#"{"known":{}}"#),
        ("tool.c", r#"{"known":{"version":"2.47.1"}}"#),
        (
            "tool.d",
            r#"{"known":{"version":"2.1.3","facts":{"accounts":2,"credential_mode":"subscription","logged_in":true}}}"#,
        ),
    ];
    for (id, text) in texts {
        insert(&store, id, Some(text));
    }
    let fact = |value| probe_result::Fact { value: Some(value) };
    let known = |version: Option<&str>, facts| {
        probe_result::Result::Known(probe_result::Known {
            version: version.map(str::to_owned),
            facts,
        })
    };
    let expected = vec![
        stored(
            "tool.a",
            probe_result::Result::Unknown(probe_result::Unknown {}),
        ),
        stored("tool.b", known(None, BTreeMap::new())),
        stored("tool.c", known(Some("2.47.1"), BTreeMap::new())),
        stored(
            "tool.d",
            known(
                Some("2.1.3"),
                BTreeMap::from([
                    (
                        "accounts".to_owned(),
                        fact(probe_result::fact::Value::Integer(2)),
                    ),
                    (
                        "credential_mode".to_owned(),
                        fact(probe_result::fact::Value::Text("subscription".to_owned())),
                    ),
                    (
                        "logged_in".to_owned(),
                        fact(probe_result::fact::Value::Flag(true)),
                    ),
                ]),
            ),
        ),
    ];
    let read = store.probes().unwrap();
    assert_eq!(read, expected);
    assert!(!store.record_probes(&read).unwrap(), "no change");
    for (id, text) in texts {
        let written: String = store
            .conn
            .query_row("SELECT result FROM probes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(written, text, "{id}");
    }
}

#[test]
fn a_null_row_reads_as_unknown() {
    let (_tmp, store) = store();
    insert(&store, "tool.git", None);
    assert_eq!(
        store.probes().unwrap(),
        [stored(
            "tool.git",
            probe_result::Result::Unknown(probe_result::Unknown {})
        )]
    );
}

#[test]
fn a_row_not_in_the_form_is_a_value_error() {
    let (_tmp, store) = store();
    insert(&store, "tool.git", Some(r#"{"known":{"versoin":"1"}}"#));
    let error = store.probes().expect_err("a misspelt key");
    assert!(
        matches!(
            error,
            StoreError::Value {
                column: "probes.result",
                ..
            }
        ),
        "{error:?}"
    );
}
