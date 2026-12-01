//! The CTRF report types against a round kept by hand in `fixtures/ctrf/`, and the failures
//! selection. The fixtures are edited against the Rust types: `round.ctrf.json` must stay the
//! exact `to_string_pretty` output of the report it holds, which the round-trip tests check.
#![cfg(test)]

use mintswarm_domain::ctrf::{Failure, Report, ReportFile, Status, failures};
use serde_json::{Value, json};

const FIXTURE: &str = include_str!("fixtures/ctrf/round.ctrf.json");

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

#[test]
fn fixture_report_round_trips_to_the_same_value() {
    let value: Value = serde_json::from_str(FIXTURE).unwrap();
    let report: Report = serde_json::from_str(FIXTURE).unwrap();
    assert_eq!(serde_json::to_value(&report).unwrap(), value);
}

/// The fixture is the bytes the gate runner writes for its report.
#[test]
fn fixture_report_serialises_to_the_same_bytes() {
    let report: Report = serde_json::from_str(FIXTURE).unwrap();
    assert_eq!(
        serde_json::to_string_pretty(&report).unwrap() + "\n",
        FIXTURE
    );
}

#[test]
fn fixture_holds_every_test_shape() {
    let report: Report = serde_json::from_str(FIXTURE).unwrap();
    let tests = &report.results.tests;
    let timed_out = tests.iter().find(|t| t.extra.gate.timed_out).unwrap();
    assert_eq!(timed_out.extra.gate.exit_code, None);
    assert_eq!(timed_out.raw_status.as_deref(), Some("timeout"));
    assert!(timed_out.extra.gate.timeout_seconds.is_f64());
    assert!(
        tests
            .iter()
            .any(|t| t.stdout.is_none() && t.status == Status::Passed)
    );
    assert!(
        tests
            .iter()
            .any(|t| t.stdout.is_none() && t.status == Status::Failed)
    );
    assert!(
        tests
            .iter()
            .any(|t| t.trace.is_some() && !t.extra.gate.timed_out)
    );
    assert!(tests.iter().any(|t| t.extra.gate.timeout_seconds.is_u64()));
    assert!(tests.iter().all(|t| t.extra.gate.selected));
    assert!(tests.iter().any(|t| !t.extra.gate.units.is_empty()));
}

fn failure(name: &str, message: &str, trace: Option<&str>) -> Failure {
    Failure {
        name: Some(name.to_owned()),
        message: message.to_owned(),
        trace: trace.map(str::to_owned),
    }
}

#[test]
fn failures_of_fixture_round() {
    let got = failures(ReportFile::Bytes(FIXTURE.as_bytes())).unwrap();
    assert_eq!(
        got,
        [
            failure("fail-output", "exit code 3", Some("something broke")),
            failure("fail-silent", "exit code 1", None),
            failure("time-out", "timed out after 0.5 s", Some("waiting")),
        ]
    );
}

fn report_with(tests: Value) -> Value {
    json!({"reportFormat": "CTRF", "results": {"tests": tests}})
}

#[test]
fn failures_select_failed_and_other_only() {
    let report = report_with(json!([
        {"name": "a", "status": "passed"},
        {"name": "b", "status": "failed", "message": "exit code 1", "trace": "boom"},
        {"name": "c", "status": "skipped"},
        {"name": "d", "status": "other", "message": "odd"},
        {"name": "e", "status": "pending"},
    ]));
    let got = failures(ReportFile::Bytes(&bytes(&report))).unwrap();
    assert_eq!(
        got,
        [
            failure("b", "exit code 1", Some("boom")),
            failure("d", "odd", None)
        ]
    );
}

#[test]
fn failures_message_falls_back_to_status() {
    let report = report_with(json!([
        {"name": "a", "status": "failed", "trace": ""},
        {"name": "b", "status": "other", "message": null},
        {"status": "failed", "message": "exit code 2"},
    ]));
    let got = failures(ReportFile::Bytes(&bytes(&report))).unwrap();
    assert_eq!(
        got,
        [
            failure("a", "failed", None),
            failure("b", "other", None),
            Failure {
                name: None,
                message: "exit code 2".to_owned(),
                trace: None
            },
        ]
    );
}

#[test]
fn failures_of_missing_report_are_unreadable() {
    assert!(failures(ReportFile::Missing).is_err());
    assert!(failures(ReportFile::Unreadable("permission denied")).is_err());
    assert!(failures(ReportFile::Bytes(b"{not json")).is_err());
    assert!(failures(ReportFile::Bytes(b"\xff\xfe")).is_err());
}

#[test]
fn failures_of_report_without_tests_are_unreadable() {
    for report in [
        json!([]),
        json!({"reportFormat": "CTRF"}),
        json!({"results": []}),
        json!({"results": {}}),
        json!({"results": {"tests": {}}}),
        report_with(json!([{"name": "a", "status": "passed"}, "not a test"])),
    ] {
        assert!(
            failures(ReportFile::Bytes(&bytes(&report))).is_err(),
            "{report}"
        );
    }
}

#[test]
fn failures_of_passing_report_are_empty() {
    let report = report_with(json!([
        {"name": "a", "status": "passed"},
        {"name": "b", "status": "passed"},
    ]));
    assert_eq!(failures(ReportFile::Bytes(&bytes(&report))).unwrap(), []);
}
