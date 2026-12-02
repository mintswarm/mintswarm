//! The gates verdict, one test per condition of `run-gates.py`'s `unmet_condition` and per verdict
//! case of `facts-selftest.py`, each asserting the verdict, the condition and the exit code
//! `run-gates.py --verdict` gives.
#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_domain::ctrf::{
    Condition, Freshness, GatesInput, InputFile, ReportFile, Verdict, kept_verdict, verdict,
};
use mintswarm_domain::records::GateVerdict;
use serde_json::{Value, json};

/// A report as `facts-selftest.py`'s `ctrf()` writes it: one test per (name, status), the
/// summary counting them.
fn ctrf(statuses: &[(&str, &str)]) -> Value {
    let tests: Vec<Value> = statuses
        .iter()
        .map(|(name, status)| {
            let mut test =
                json!({"name": name, "status": status, "duration": 5, "start": 1, "stop": 6});
            if *status == "failed" {
                test["message"] = json!("exit code 1");
                test["trace"] = json!("failure");
            }
            test
        })
        .collect();
    let passed = statuses.iter().filter(|(_, s)| *s == "passed").count();
    let skipped = statuses.iter().filter(|(_, s)| *s == "skipped").count();
    json!({
        "reportFormat": "CTRF",
        "specVersion": "0.3.0",
        "reportId": "00000000-0000-0000-0000-000000000000",
        "timestamp": "2026-11-22T10:00:00+00:00",
        "generatedBy": "mintswarm run-gates.py",
        "results": {
            "tool": {"name": "mintswarm-gates"},
            "summary": {
                "tests": tests.len(),
                "passed": passed,
                "failed": tests.len() - passed - skipped,
                "skipped": skipped,
                "pending": 0,
                "other": 0,
                "start": 1,
                "stop": 6,
                "duration": 5,
            },
            "tests": tests,
        },
    })
}

/// A gates input as `facts-selftest.py`'s `gates_input_text()` writes it.
fn gates_input(names: &[&str]) -> Vec<u8> {
    let gates: Vec<Value> = names
        .iter()
        .map(|n| json!({"name": n, "command": "true"}))
        .collect();
    (json!({ "gates": gates }).to_string() + "\n").into_bytes()
}

const TWO: [&str; 2] = ["whitespace", "agents-drift"];
const BOTH_PASSED: [(&str, &str); 2] = [("whitespace", "passed"), ("agents-drift", "passed")];

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
}

/// The report written 10 s after its input, as the self-test writes them.
fn fresh() -> Freshness<'static> {
    Freshness::Times {
        report: at(10),
        input: at(0),
    }
}

fn judge(report: &Value, input: &[u8]) -> Verdict {
    judge_bytes(&serde_json::to_vec(report).unwrap(), input)
}

fn judge_bytes(report: &[u8], input: &[u8]) -> Verdict {
    verdict(ReportFile::Bytes(report), InputFile::Bytes(input), fresh())
}

#[track_caller]
fn assert_failed(got: &Verdict, want: Condition) {
    match got {
        Verdict::Failed { condition, .. } => assert_eq!(*condition, want, "{got:?}"),
        other => panic!("expected failed with {want:?}, got {other:?}"),
    }
    assert_eq!(got.exit_code(), 1);
    assert_eq!(got.gate_verdict(), GateVerdict::Failed);
}

#[track_caller]
fn assert_unusable(got: &Verdict) {
    assert!(matches!(got, Verdict::Unusable { .. }), "{got:?}");
    assert_eq!(got.exit_code(), 2);
    assert_eq!(got.gate_verdict(), GateVerdict::Failed);
}

#[track_caller]
fn assert_passed(got: &Verdict) {
    assert_eq!(*got, Verdict::Passed);
    assert_eq!(got.exit_code(), 0);
    assert_eq!(got.gate_verdict(), GateVerdict::Passed);
}

fn passing() -> Value {
    ctrf(&BOTH_PASSED)
}

// --- each condition of unmet_condition, in its order ------------------------------------------

#[test]
fn unreadable_report_fails() {
    let got = verdict(
        ReportFile::Unreadable("permission denied"),
        InputFile::Bytes(&gates_input(&TWO)),
        fresh(),
    );
    assert_failed(&got, Condition::Unreadable);
    assert_failed(
        &judge_bytes(b"\xff{}", &gates_input(&TWO)),
        Condition::Unreadable,
    );
}

#[test]
fn missing_report_fails() {
    let got = verdict(
        ReportFile::Missing,
        InputFile::Bytes(&gates_input(&TWO)),
        fresh(),
    );
    assert_failed(&got, Condition::NoReport);
}

#[test]
fn report_that_does_not_parse_fails() {
    for text in [&b"{\"reportFormat\": "[..], b"", b"NaN"] {
        assert_failed(
            &judge_bytes(text, &gates_input(&TWO)),
            Condition::DoesNotParse,
        );
    }
}

#[test]
fn report_not_ctrf_fails() {
    let mut other_format = passing();
    other_format["reportFormat"] = json!("JUnit");
    let mut no_format = passing();
    no_format.as_object_mut().unwrap().remove("reportFormat");
    for report in [json!([1]), json!("CTRF"), other_format, no_format] {
        assert_failed(&judge(&report, &gates_input(&TWO)), Condition::NotCtrf);
    }
}

#[test]
fn report_without_results_fails() {
    for results in [None, Some(json!([])), Some(json!(null))] {
        let mut report = json!({"reportFormat": "CTRF"});
        if let Some(results) = results {
            report["results"] = results;
        }
        assert_failed(&judge(&report, &gates_input(&TWO)), Condition::NoResults);
    }
}

#[test]
fn results_errors_fail() {
    let mut report = passing();
    report["results"]["errors"] = json!(null);
    assert_failed(
        &judge(&report, &gates_input(&TWO)),
        Condition::ResultsErrors,
    );
}

#[test]
fn report_without_summary_or_tests_fails() {
    let mut no_summary = passing();
    no_summary["results"]
        .as_object_mut()
        .unwrap()
        .remove("summary");
    let mut tests_not_list = passing();
    tests_not_list["results"]["tests"] = json!({});
    let mut summary_not_object = passing();
    summary_not_object["results"]["summary"] = json!([2]);
    for report in [no_summary, tests_not_list, summary_not_object] {
        assert_failed(
            &judge(&report, &gates_input(&TWO)),
            Condition::NoSummaryOrTests,
        );
    }
}

#[test]
fn count_not_an_integer_fails() {
    for key in ["tests", "passed", "failed", "skipped", "other"] {
        for value in [json!(true), json!(2.0), json!("2"), json!(null)] {
            let mut report = passing();
            report["results"]["summary"][key] = value.clone();
            let got = judge(&report, &gates_input(&TWO));
            assert_failed(&got, Condition::CountNotInteger);
            let Verdict::Failed { reason, .. } = got else {
                unreachable!()
            };
            assert!(reason.contains(key), "{key} {value}: {reason}");
        }
        let mut report = passing();
        report["results"]["summary"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert_failed(
            &judge(&report, &gates_input(&TWO)),
            Condition::CountNotInteger,
        );
    }
}

/// `serde_json` reads the integer literal `-0` as a float, where Python reads the int 0: Rust is
/// stricter there, so the count is not an integer and the round fails, never a false pass.
#[test]
fn negative_zero_count_is_not_an_integer() {
    let text = serde_json::to_string(&passing()).unwrap();
    let patched = text.replace("\"failed\":0", "\"failed\":-0");
    assert_ne!(patched, text, "the summary's failed count should be 0");
    assert_failed(
        &judge_bytes(patched.as_bytes(), &gates_input(&TWO)),
        Condition::CountNotInteger,
    );
}

#[test]
fn unusable_input_is_unusable() {
    let inputs: [&[u8]; 11] = [
        b"not json",
        b"\xff",
        b"[]",
        b"{}",
        b"{\"gates\": {}}",
        b"{\"gates\": []}",
        b"{\"gates\": [\"whitespace\"]}",
        b"{\"gates\": [{\"command\": \"true\"}]}",
        b"{\"gates\": [{\"name\": \"\", \"command\": \"true\"}]}",
        b"{\"gates\": [{\"name\": \"whitespace\"}]}",
        b"{\"gates\": [{\"name\": \"whitespace\", \"command\": 0}]}",
    ];
    for input in inputs {
        assert_unusable(&judge(&passing(), input));
        assert!(GatesInput::parse(input).is_err());
    }
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&passing()).unwrap()),
        InputFile::Unreadable("no such file"),
        fresh(),
    );
    assert_unusable(&got);
}

#[test]
fn failed_stat_is_unusable() {
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&passing()).unwrap()),
        InputFile::Bytes(&gates_input(&TWO)),
        Freshness::StatFailed("no such file"),
    );
    assert_unusable(&got);
}

#[test]
fn stale_report_fails() {
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&passing()).unwrap()),
        InputFile::Bytes(&gates_input(&TWO)),
        Freshness::Times {
            report: at(0),
            input: at(10),
        },
    );
    assert_failed(&got, Condition::Stale);
    assert_ne!(got, Verdict::Passed);
}

#[test]
fn report_as_new_as_its_input_is_not_stale() {
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&passing()).unwrap()),
        InputFile::Bytes(&gates_input(&TWO)),
        Freshness::Times {
            report: at(5),
            input: at(5),
        },
    );
    assert_passed(&got);
}

#[test]
fn gate_count_differs_from_input_fails() {
    let got = judge(&ctrf(&[("whitespace", "passed")]), &gates_input(&TWO));
    assert_failed(&got, Condition::GateCount);
    let got = judge(
        &ctrf(&[
            ("whitespace", "passed"),
            ("agents-drift", "passed"),
            ("rust-test", "passed"),
        ]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::GateCount);
}

#[test]
fn test_count_differs_from_summary_fails() {
    let mut report = passing();
    report["results"]["tests"].as_array_mut().unwrap().pop();
    assert_failed(&judge(&report, &gates_input(&TWO)), Condition::TestCount);
}

#[test]
fn test_names_differ_from_input_fails() {
    let got = judge(
        &ctrf(&[("whitespace", "passed"), ("rust-test", "passed")]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::Names);
    let mut nameless = passing();
    nameless["results"]["tests"][1]
        .as_object_mut()
        .unwrap()
        .remove("name");
    assert_failed(&judge(&nameless, &gates_input(&TWO)), Condition::Names);
    let mut not_object = passing();
    not_object["results"]["tests"][1] = json!("agents-drift");
    assert_failed(&judge(&not_object, &gates_input(&TWO)), Condition::Names);
}

#[test]
fn test_names_compare_as_python_compares_them() {
    let input = br#"{"gates": [{"name": 1, "command": "true"}]}"#;
    let mut report = ctrf(&[("x", "passed")]);
    report["results"]["tests"][0]["name"] = json!(1.0);
    assert_passed(&judge(&report, input));
    report["results"]["tests"][0]["name"] = json!(true);
    assert_passed(&judge(&report, input));
    report["results"]["tests"][0]["name"] = json!("1");
    assert_failed(&judge(&report, input), Condition::Names);
}

#[test]
fn summary_passed_short_fails() {
    let got = judge(
        &ctrf(&[("whitespace", "failed"), ("agents-drift", "passed")]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::PassedCount);
}

#[test]
fn summary_failed_or_other_fails() {
    for key in ["failed", "other"] {
        let mut report = passing();
        report["results"]["summary"][key] = json!(1);
        assert_failed(
            &judge(&report, &gates_input(&TWO)),
            Condition::FailedOrOther,
        );
    }
}

#[test]
fn test_status_not_passed_fails() {
    for status in [json!("failed"), json!("pending"), json!(null), json!(true)] {
        let mut report = passing();
        report["results"]["tests"][1]["status"] = status;
        assert_failed(&judge(&report, &gates_input(&TWO)), Condition::TestStatus);
    }
    let mut no_status = passing();
    no_status["results"]["tests"][0]
        .as_object_mut()
        .unwrap()
        .remove("status");
    assert_failed(
        &judge(&no_status, &gates_input(&TWO)),
        Condition::TestStatus,
    );
}

// --- skipped gates ------------------------------------------------------------------------------

const THREE: [&str; 3] = ["whitespace", "agents-drift", "rust-test"];

#[test]
fn skipped_gates_pass_when_the_rest_passed() {
    let report = ctrf(&[
        ("whitespace", "passed"),
        ("agents-drift", "skipped"),
        ("rust-test", "passed"),
    ]);
    assert_passed(&judge(&report, &gates_input(&THREE)));
}

#[test]
fn a_failed_gate_beside_a_skipped_one_fails() {
    let got = judge(
        &ctrf(&[
            ("whitespace", "passed"),
            ("agents-drift", "skipped"),
            ("rust-test", "failed"),
        ]),
        &gates_input(&THREE),
    );
    assert_failed(&got, Condition::PassedCount);
    let Verdict::Failed { reason, .. } = got else {
        unreachable!()
    };
    assert_eq!(reason, "summary.passed is 1 and summary.skipped is 1 of 3");
}

#[test]
fn every_gate_skipped_fails() {
    let got = judge(
        &ctrf(&[("whitespace", "skipped"), ("agents-drift", "skipped")]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::NonePassed);
    let Verdict::Failed { reason, .. } = got else {
        unreachable!()
    };
    assert_eq!(reason, "summary.passed is 0: no gate ran");
}

#[test]
fn a_skipped_test_the_summary_counts_as_passed_fails() {
    let mut report = passing();
    report["results"]["tests"][1]["status"] = json!("skipped");
    let got = judge(&report, &gates_input(&TWO));
    assert_failed(&got, Condition::SkippedCount);
    let Verdict::Failed { reason, .. } = got else {
        unreachable!()
    };
    assert_eq!(
        reason,
        "results.tests holds 1 skipped tests, summary.skipped is 0"
    );
}

#[test]
fn report_meeting_every_condition_passes() {
    assert_passed(&judge(&passing(), &gates_input(&TWO)));
}

// --- the order of the conditions --------------------------------------------------------------

#[test]
fn missing_report_fails_before_input_is_read() {
    let got = verdict(
        ReportFile::Missing,
        InputFile::Unreadable("no such file"),
        Freshness::StatFailed("no such file"),
    );
    assert_failed(&got, Condition::NoReport);
}

#[test]
fn non_integer_count_fails_before_input_is_read() {
    let mut report = passing();
    report["results"]["summary"]["tests"] = json!(2.0);
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&report).unwrap()),
        InputFile::Bytes(b"not json"),
        Freshness::StatFailed("no such file"),
    );
    assert_failed(&got, Condition::CountNotInteger);
}

#[test]
fn unusable_input_wins_over_stale_report() {
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&passing()).unwrap()),
        InputFile::Bytes(b"{\"gates\": []}"),
        Freshness::Times {
            report: at(0),
            input: at(10),
        },
    );
    assert_unusable(&got);
}

#[test]
fn stale_report_fails_before_gate_count() {
    let got = verdict(
        ReportFile::Bytes(&serde_json::to_vec(&ctrf(&[("whitespace", "passed")])).unwrap()),
        InputFile::Bytes(&gates_input(&TWO)),
        Freshness::Times {
            report: at(0),
            input: at(10),
        },
    );
    assert_failed(&got, Condition::Stale);
}

// --- facts-selftest.py's verdict cases --------------------------------------------------------

/// SHORT_ROUNDS: "a report short of the input's gates", exit 1.
#[test]
fn short_rounds_report_short_of_inputs_gates_fails() {
    let got = judge(&ctrf(&[("whitespace", "passed")]), &gates_input(&TWO));
    assert_failed(&got, Condition::GateCount);
    let Verdict::Failed { reason, .. } = got else {
        unreachable!()
    };
    assert_eq!(reason, "summary.tests is 1, the input has 2 gates");
}

/// SHORT_ROUNDS: "tests named out of the input's order", exit 1.
#[test]
fn short_rounds_tests_out_of_inputs_order_fail() {
    let got = judge(
        &ctrf(&[("agents-drift", "passed"), ("whitespace", "passed")]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::Names);
}

/// SHORT_ROUNDS: "an input with no gates", exit 2.
#[test]
fn short_rounds_input_with_no_gates_is_unusable() {
    let got = judge(&ctrf(&[("whitespace", "passed")]), &gates_input(&[]));
    assert_unusable(&got);
}

/// SHORT_ROUNDS: "a report that meets every condition", exit 0.
#[test]
fn short_rounds_report_meeting_every_condition_passes() {
    assert_passed(&judge(&ctrf(&BOTH_PASSED), &gates_input(&TWO)));
}

/// GATE_ROUNDS round 1: whitespace failed, "summary.passed is 1 of 2".
#[test]
fn gate_rounds_failed_whitespace_fails() {
    let got = judge(
        &ctrf(&[("whitespace", "failed"), ("agents-drift", "passed")]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::PassedCount);
}

/// GATE_ROUNDS round 2: agents-drift failed, "summary.passed is 1 of 2".
#[test]
fn gate_rounds_failed_agents_drift_fails() {
    let got = judge(
        &ctrf(&[("whitespace", "passed"), ("agents-drift", "failed")]),
        &gates_input(&TWO),
    );
    assert_failed(&got, Condition::PassedCount);
    let Verdict::Failed { reason, .. } = got else {
        unreachable!()
    };
    assert_eq!(reason, "summary.passed is 1 of 2");
}

/// GATE_ROUNDS round 3: both passed.
#[test]
fn gate_rounds_all_passed_passes() {
    assert_passed(&judge(&ctrf(&BOTH_PASSED), &gates_input(&TWO)));
}

// --- the fixture round and the exit classes ----------------------------------------------------

#[test]
fn fixture_round_fails_on_passed_count() {
    let got = verdict(
        ReportFile::Bytes(include_bytes!("fixtures/ctrf/round.ctrf.json")),
        InputFile::Bytes(include_bytes!("fixtures/ctrf/round.gates.json")),
        fresh(),
    );
    assert_failed(&got, Condition::PassedCount);
}

#[test]
fn exit_codes_and_gate_verdict_follow_run_gates() {
    let passed = Verdict::Passed;
    let failed = Verdict::Failed {
        condition: Condition::Stale,
        reason: String::new(),
    };
    let unusable = Verdict::Unusable {
        reason: String::new(),
    };
    assert_eq!(
        [passed.exit_code(), failed.exit_code(), unusable.exit_code()],
        [0, 1, 2]
    );
    assert_eq!(
        [
            passed.gate_verdict(),
            failed.gate_verdict(),
            unusable.gate_verdict()
        ],
        [
            GateVerdict::Passed,
            GateVerdict::Failed,
            GateVerdict::Failed
        ]
    );
}

// --- a kept round's copies ---------------------------------------------------------------------

#[track_caller]
fn reason_of(got: &Verdict) -> &str {
    match got {
        Verdict::Failed { reason, .. } | Verdict::Unusable { reason } => reason,
        Verdict::Passed => panic!("expected a reason, got {got:?}"),
    }
}

#[test]
fn kept_round_passes_on_the_same_conditions() {
    let report = serde_json::to_vec(&passing()).unwrap();
    assert_passed(&kept_verdict(Some(&report), &gates_input(&TWO)));
}

#[test]
fn kept_round_names_the_kept_files() {
    let got = kept_verdict(Some(b"{"), &gates_input(&TWO));
    assert_failed(&got, Condition::DoesNotParse);
    assert!(
        reason_of(&got).starts_with("gates.ctrf.json does not parse: "),
        "{got:?}"
    );
    let got = kept_verdict(Some(b"\xff"), &gates_input(&TWO));
    assert_failed(&got, Condition::Unreadable);
    assert!(
        reason_of(&got).starts_with("cannot read gates.ctrf.json: "),
        "{got:?}"
    );
}

#[test]
fn kept_round_without_a_report_was_not_kept() {
    let got = kept_verdict(None, &gates_input(&TWO));
    assert_failed(&got, Condition::NoReport);
    assert_eq!(reason_of(&got), "no report: gates.ctrf.json was not kept");
}

#[test]
fn kept_round_with_an_unusable_input_is_unusable() {
    let report = serde_json::to_vec(&passing()).unwrap();
    let got = kept_verdict(Some(&report), &gates_input(&[]));
    assert_unusable(&got);
    assert_eq!(
        reason_of(&got),
        "unusable gates.input.json: no gates defined"
    );
}

#[test]
fn kept_round_skips_staleness() {
    // the same report and input that the live verdict calls stale
    let report = serde_json::to_vec(&passing()).unwrap();
    let input = gates_input(&TWO);
    let stale = Freshness::Times {
        report: at(0),
        input: at(10),
    };
    assert_failed(
        &verdict(ReportFile::Bytes(&report), InputFile::Bytes(&input), stale),
        Condition::Stale,
    );
    assert_passed(&kept_verdict(Some(&report), &input));
}

#[test]
fn kept_round_reports_the_first_unmet_condition_with_run_gates_wording() {
    let report = serde_json::to_vec(&ctrf(&[
        ("whitespace", "failed"),
        ("agents-drift", "passed"),
    ]))
    .unwrap();
    let got = kept_verdict(Some(&report), &gates_input(&TWO));
    assert_failed(&got, Condition::PassedCount);
    assert_eq!(reason_of(&got), "summary.passed is 1 of 2");
}
