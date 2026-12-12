//! `metrics::rounds`: each round and quality figure, known and unknown with its gap.

use mintswarm_rules::metrics::By;
use mintswarm_rules::metrics::figure::{MISSING_KEY, NEVER_RECORDED};
use serde_json::json;

use super::support::{
    decision, key, pr_reverted, regression, report_of, review, root, row, stage_run,
};

#[test]
fn review_rounds_and_findings_by_severity() {
    let report = report_of(
        vec![
            review(1, "a", "2026-12-02T10:00:00Z", [1, 2, 0, 3]),
            review(1, "b", "2026-12-03T10:00:00Z", [0, 1, 1, 0]),
        ],
        By::Item,
    );
    let item = key(1);
    assert_eq!(row(&report, &item, "review_rounds").value.value, Some(2.0));
    for (figure, expected) in [
        ("review_findings_blocker", 1.0),
        ("review_findings_major", 3.0),
        ("review_findings_minor", 1.0),
        ("review_findings_nit", 3.0),
    ] {
        assert_eq!(
            row(&report, &item, figure).value.value,
            Some(expected),
            "{figure}"
        );
    }

    let partial = report_of(
        vec![
            review(1, "a", "2026-12-02T10:00:00Z", [1, 2, 0, 3]),
            stage_run(1, "review", "b", "2026-12-03T10:00:00Z"),
        ],
        By::Item,
    );
    let blocker = &row(&partial, &item, "review_findings_blocker").value;
    assert_eq!(blocker.value, None);
    assert_eq!(blocker.coverage.gaps[MISSING_KEY], 1);

    let none = report_of(
        vec![stage_run(1, "plan", "a", "2026-12-02T10:00:00Z")],
        By::Item,
    );
    let rounds = &row(&none, &item, "review_rounds").value;
    assert_eq!(rounds.value, None);
    assert_eq!(rounds.coverage.gaps[NEVER_RECORDED], 1);
}

#[test]
fn address_rounds_by_trigger() {
    let mut human = stage_run(1, "address", "b", "2026-12-03T10:00:00Z");
    human["attributes"]["mintswarm.trigger"] = json!("human");
    let mut factory = stage_run(1, "address", "c", "2026-12-04T10:00:00Z");
    factory["attributes"]["mintswarm.trigger"] = json!("factory");
    let mut again = factory.clone();
    again["concerns"]["local"] = json!(["d"]);
    again["attributes"]["mintswarm.run.id"] = json!("d");
    let report = report_of(vec![human, factory, again], By::Stage);
    for (figure, expected) in [
        ("address_rounds_pipeline", 0.0),
        ("address_rounds_human", 1.0),
        ("address_rounds_factory", 2.0),
        ("address_rounds_retry", 0.0),
    ] {
        assert_eq!(
            row(&report, "all", figure).value.value,
            Some(expected),
            "{figure}"
        );
    }
    let none = report_of(
        vec![stage_run(1, "plan", "a", "2026-12-02T10:00:00Z")],
        By::Stage,
    );
    let human = &row(&none, "all", "address_rounds_human").value;
    assert_eq!(human.value, None);
    assert_eq!(human.coverage.gaps[NEVER_RECORDED], 1);
}

#[test]
fn gate_rounds_with_their_verdicts() {
    let mut passed = stage_run(1, "gates", "a", "2026-12-02T10:00:00Z");
    passed["attributes"]["mintswarm.result.gate_verdict"] = json!("passed");
    let mut failed = stage_run(1, "gates", "b", "2026-12-03T10:00:00Z");
    failed["attributes"]["mintswarm.result.gate_verdict"] = json!("failed");
    let report = report_of(vec![passed.clone(), failed], By::Stage);
    assert_eq!(row(&report, "all", "gate_rounds").value.value, Some(2.0));
    assert_eq!(
        row(&report, "all", "gate_rounds_passed").value.value,
        Some(1.0)
    );
    assert_eq!(
        row(&report, "all", "gate_rounds_failed").value.value,
        Some(1.0)
    );

    let unmarked = stage_run(1, "gates", "c", "2026-12-04T10:00:00Z");
    let partial = report_of(vec![passed, unmarked], By::Stage);
    assert_eq!(row(&partial, "all", "gate_rounds").value.value, Some(2.0));
    let verdicts = &row(&partial, "all", "gate_rounds_passed").value;
    assert_eq!(verdicts.value, None);
    assert_eq!(verdicts.coverage.gaps[MISSING_KEY], 1);

    let none = report_of(
        vec![stage_run(1, "review", "a", "2026-12-02T10:00:00Z")],
        By::Stage,
    );
    for figure in ["gate_rounds", "gate_rounds_passed", "gate_rounds_failed"] {
        let gates = &row(&none, "all", figure).value;
        assert_eq!(gates.value, None, "{figure}");
        assert_eq!(gates.coverage.gaps[NEVER_RECORDED], 1, "{figure}");
    }
}

#[test]
fn rounds_to_clean_counts_up_to_the_first_clean_review() {
    let report = report_of(
        vec![
            review(1, "a", "2026-12-02T10:00:00Z", [1, 0, 0, 0]),
            review(1, "b", "2026-12-03T10:00:00Z", [0, 0, 1, 0]),
            review(1, "c", "2026-12-04T10:00:00Z", [0, 0, 0, 0]),
            review(1, "d", "2026-12-05T10:00:00Z", [0, 0, 0, 0]),
            review(2, "e", "2026-12-02T10:00:00Z", [0, 0, 0, 0]),
            review(3, "f", "2026-12-02T10:00:00Z", [0, 2, 0, 0]),
        ],
        By::Stage,
    );
    let clean = &row(&report, "all", "rounds_to_clean").value;
    assert_eq!(clean.numerator, Some(4.0), "3 for #1 and 1 for #2");
    assert_eq!(clean.denominator, Some(2.0), "#3 is not clean yet");
    assert_eq!(clean.value, Some(2.0));

    let unknown = report_of(
        vec![
            stage_run(1, "review", "a", "2026-12-02T10:00:00Z"),
            review(1, "b", "2026-12-03T10:00:00Z", [0, 0, 0, 0]),
        ],
        By::Stage,
    );
    let clean = &row(&unknown, "all", "rounds_to_clean").value;
    assert_eq!(clean.value, None);
    assert_eq!(clean.coverage.gaps[MISSING_KEY], 1);

    let none = report_of(
        vec![stage_run(1, "plan", "a", "2026-12-02T10:00:00Z")],
        By::Stage,
    );
    let clean = &row(&none, "all", "rounds_to_clean").value;
    assert_eq!(clean.value, None);
    assert_eq!(clean.coverage.gaps[NEVER_RECORDED], 1);
}

#[test]
fn round_cap_stops_by_answer() {
    let report = report_of(
        vec![
            decision(1, "a", "round_cap", "continue", "2026-12-02T10:00:00Z"),
            decision(1, "b", "round_cap", "accept", "2026-12-03T10:00:00Z"),
            decision(1, "c", "round_cap", "continue", "2026-12-04T10:00:00Z"),
            decision(1, "d", "plan_approval", "approved", "2026-12-04T10:00:00Z"),
        ],
        By::Stage,
    );
    assert_eq!(
        row(&report, "all", "round_cap_stops_continue").value.value,
        Some(2.0)
    );
    assert_eq!(
        row(&report, "all", "round_cap_stops_accept").value.value,
        Some(1.0)
    );
    let none = report_of(
        vec![
            decision(1, "d", "plan_approval", "approved", "2026-12-04T10:00:00Z"),
            stage_run(1, "plan", "d", "2026-12-04T09:00:00Z"),
        ],
        By::Stage,
    );
    let stops = &row(&none, "all", "round_cap_stops_accept").value;
    assert_eq!(stops.value, None);
    assert_eq!(stops.coverage.gaps[NEVER_RECORDED], 1);
}

#[test]
fn reverts_and_regressions_are_shares_of_landed_items() {
    let report = report_of(
        vec![
            root(1, "merged", "2026-12-02T10:00:00Z", None),
            root(2, "merged", "2026-12-03T10:00:00Z", None),
            root(3, "closed", "2026-12-03T10:00:00Z", None),
            root(5, "merged", "2026-12-04T10:00:00Z", Some(4)),
            pr_reverted(1, "2026-12-05T10:00:00Z"),
            pr_reverted(3, "2026-12-05T10:00:00Z"),
            regression(6, 2, "2026-12-06T10:00:00Z"),
        ],
        By::Stage,
    );
    let reverts = &row(&report, "all", "reverts").value;
    assert_eq!(reverts.numerator, Some(1.0));
    assert_eq!(reverts.denominator, Some(2.0), "#3 closed and #5 in flight");
    assert_eq!(reverts.value, Some(0.5));
    assert_eq!(reverts.coverage.facts, 3, "two roots and one revert");
    let regressions = &row(&report, "all", "regressions").value;
    assert_eq!(regressions.value, Some(0.5));

    let none = report_of(
        vec![root(1, "merged", "2026-12-02T10:00:00Z", None)],
        By::Stage,
    );
    for figure in ["reverts", "regressions"] {
        let share = &row(&none, "all", figure).value;
        assert_eq!(share.value, None, "{figure}");
        assert_eq!(share.coverage.gaps[NEVER_RECORDED], 1, "{figure}");
    }
}
