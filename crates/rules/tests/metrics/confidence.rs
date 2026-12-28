//! `metrics::confidence`: bands per judge, the threshold edge, hard triggers split by name and
//! calibration pairs split by band and outcome.

use mintswarm_rules::metrics::By;
use mintswarm_rules::metrics::figure::NEVER_RECORDED;
use serde_json::json;

use super::support::{
    decided_by, decision, fact_id, pr_reverted, report_of, row, rows, scored, stage_run,
};

/// A plan score on run `run` of item `number`, `value` in `band` against 0.8, with `triggers`.
fn plan(number: u64, run: &str, value: f64, band: &str, triggers: &[&str]) -> serde_json::Value {
    scored(
        number,
        run,
        "plan",
        (value, band, 0.8),
        triggers,
        "2026-12-02T10:00:00Z",
    )
}

#[test]
fn band_shares_per_judge_sum_to_one() {
    let report = report_of(
        vec![
            plan(1, "a", 0.95, "safe", &[]),
            plan(1, "b", 0.9, "safe", &[]),
            plan(1, "c", 0.4, "uncertain", &[]),
        ],
        By::Stage,
    );
    let bands = [
        "safe",
        "likely_safe",
        "needs_review",
        "uncertain",
        "blocked",
    ];
    let shares: Vec<f64> = bands
        .iter()
        .map(|band| {
            row(&report, "all", &format!("confidence_band_plan_{band}"))
                .value
                .value
                .unwrap()
        })
        .collect();
    assert_eq!(shares, [2.0 / 3.0, 0.0, 0.0, 1.0 / 3.0, 0.0]);
    assert_eq!(shares.iter().sum::<f64>(), 1.0);
    let landing = &row(&report, "all", "confidence_band_landing_safe").value;
    assert_eq!(landing.value, None, "a judge without scores has no share");

    let none = report_of(
        vec![stage_run(1, "plan", "a", "2026-12-02T10:00:00Z")],
        By::Stage,
    );
    let band = &row(&none, "all", "confidence_band_plan_safe").value;
    assert_eq!(band.coverage.gaps[NEVER_RECORDED], 1);
}

#[test]
fn a_value_at_the_threshold_is_over_it() {
    let report = report_of(
        vec![
            plan(1, "a", 0.8, "likely-safe", &[]),
            plan(1, "b", 0.79, "needs-review", &[]),
        ],
        By::Stage,
    );
    let over = &row(&report, "all", "confidence_over_threshold_plan").value;
    assert_eq!((over.numerator, over.denominator), (Some(1.0), Some(2.0)));
}

#[test]
fn hard_triggers_give_one_row_per_name_the_judge_fired() {
    let report = report_of(
        vec![
            plan(1, "a", 0.9, "safe", &["credentials"]),
            plan(1, "b", 0.9, "safe", &["credentials", "migrations"]),
            plan(1, "c", 0.9, "safe", &[]),
            scored(
                1,
                "d",
                "landing",
                (0.9, "safe", 0.8),
                &[],
                "2026-12-02T10:00:00Z",
            ),
        ],
        By::Stage,
    );
    let credentials = &row(&report, "all", "hard_triggers_plan_credentials").value;
    assert_eq!(
        (credentials.numerator, credentials.denominator),
        (Some(2.0), Some(3.0))
    );
    let migrations = &row(&report, "all", "hard_triggers_plan_migrations").value;
    assert_eq!(migrations.value, Some(1.0 / 3.0));
    let names: Vec<&str> = report
        .rows
        .iter()
        .map(|r| r.figure.as_str())
        .filter(|f| f.starts_with("hard_triggers_"))
        .collect();
    assert_eq!(
        names,
        [
            "hard_triggers_plan_credentials",
            "hard_triggers_plan_migrations"
        ],
        "in name order, and none for a judge that fired nothing"
    );
    assert!(report.rows.iter().all(|r| r.figure != "hard_triggers_plan"));
}

#[test]
fn calibration_pairs_follow_the_link_then_the_next_decision_then_a_revert() {
    let linked = plan(1, "a", 0.9, "safe", &[]);
    let unlinked = scored(
        2,
        "b",
        "plan",
        (0.6, "needs-review", 0.8),
        &[],
        "2026-12-03T10:00:00Z",
    );
    let report = report_of(
        vec![
            linked.clone(),
            decided_by(
                decision(1, "a", "plan_approval", "approved", "2026-12-02T11:00:00Z"),
                "human",
                true,
                json!({ "mintswarm.decision.confidence_fact": fact_id(&linked) }),
            ),
            pr_reverted(1, "2026-12-05T10:00:00Z"),
            decision(2, "x", "plan_approval", "approved", "2026-12-03T09:00:00Z"),
            unlinked,
            decision(
                2,
                "y",
                "plan_approval",
                "changes_requested",
                "2026-12-03T12:00:00Z",
            ),
            decision(2, "z", "plan_approval", "approved", "2026-12-04T12:00:00Z"),
            scored(
                3,
                "c",
                "landing",
                (0.9, "safe", 0.8),
                &[],
                "2026-12-03T10:00:00Z",
            ),
        ],
        By::Stage,
    );
    for figure in [
        "calibration_pairs_plan_safe_approved",
        "calibration_pairs_plan_safe_reverted",
        "calibration_pairs_plan_needs_review_changes_requested",
    ] {
        assert_eq!(
            row(&report, "all", figure).value.value,
            Some(1.0),
            "{figure}"
        );
    }
    let pairs: Vec<&str> = report
        .rows
        .iter()
        .map(|r| r.figure.as_str())
        .filter(|f| f.starts_with("calibration_pairs_"))
        .collect();
    assert_eq!(
        pairs.len(),
        3,
        "the unpaired landing score gives no row: {pairs:?}"
    );
    assert!(rows(&report, "calibration_pairs_plan_needs_review_approved").is_empty());
}
