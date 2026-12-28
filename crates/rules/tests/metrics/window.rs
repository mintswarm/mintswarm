//! `metrics::window`: the half-open window, the groupings and one test per attribution rule.

use mintswarm_rules::metrics::window::iso_week;
use mintswarm_rules::metrics::{Attribution, By, Window};

use super::support::{
    at, december, decision, fact, intervention, pr_merged, pr_reverted, report_of, root, row, rows,
    scored, stage_run,
};

#[test]
fn the_window_holds_from_and_leaves_out_to() {
    let window: Window = "2026-12-01..2026-12-08".parse().unwrap();
    assert_eq!(window.to_string(), "2026-12-01..2026-12-08");
    assert!(window.contains(at("2026-12-01T00:00:00Z")));
    assert!(window.contains(at("2026-12-07T23:59:59Z")));
    assert!(!window.contains(at("2026-11-30T23:59:59Z")));
    assert!(!window.contains(at("2026-12-08T00:00:00Z")));
    for bad in [
        "2026-12-08..2026-12-01",
        "2026-12-01..2026-12-01",
        "2026-12-01",
        "2026-12-01..2026-13-01",
        "2026-12-1..2026-12-08",
        "2026-12-01T00:00:00Z..2026-12-08",
    ] {
        assert!(bad.parse::<Window>().is_err(), "{bad}");
    }
    assert!("month".parse::<By>().is_err());
    assert_eq!("week".parse::<By>().unwrap(), By::Week);
}

#[test]
fn a_window_past_the_last_nanosecond_day_is_refused() {
    let last: Window = "2026-01-01..2554-07-21".parse().unwrap();
    assert!(last.contains(at("2554-07-20T23:59:59Z")));
    assert!(!last.contains(u64::MAX - 1), "the last day is TO, so out");
    for far in ["2026-01-01..2554-07-22", "2026-01-01..2600-01-01"] {
        assert!(far.parse::<Window>().is_err(), "{far}");
    }
}

#[test]
fn weeks_follow_iso_8601_across_the_year_boundary() {
    assert_eq!(iso_week(at("2027-01-01T12:00:00Z")), (2026, 53));
    assert_eq!(iso_week(at("2026-12-28T00:00:00Z")), (2026, 53));
    assert_eq!(iso_week(at("2027-01-03T23:59:59Z")), (2026, 53));
    assert_eq!(iso_week(at("2027-01-04T00:00:00Z")), (2027, 1));
    assert_eq!(iso_week(at("2026-01-01T00:00:00Z")), (2026, 1));
    assert_eq!(iso_week(at("2025-12-29T00:00:00Z")), (2026, 1));
    let report = report_of(
        vec![stage_run(1, "plan", "a", "2026-12-31T10:00:00Z")],
        By::Week,
    );
    assert_eq!(report.rows[0].group.to_string(), "2026-W53");
}

#[test]
fn landed_items_count_in_the_window_of_their_landing() {
    let report = report_of(
        vec![
            root(1, "merged", "2026-12-31T23:59:59Z", None),
            root(2, "merged", "2027-01-01T00:00:00Z", None),
            root(3, "merged", "2026-11-30T23:59:59Z", None),
            pr_reverted(1, "2027-01-05T00:00:00Z"),
        ],
        By::Stage,
    );
    let reverts = row(&report, "all", "reverts");
    assert_eq!(reverts.value.denominator, Some(1.0));
    assert_eq!(reverts.value.value, Some(1.0));
    let root_fact = fact(root(1, "merged", "2026-12-31T23:59:59Z", None));
    assert_eq!(
        Attribution::Landing.instant(&root_fact),
        Some(at("2026-12-31T23:59:59Z"))
    );
}

#[test]
fn decisions_count_in_the_window_they_were_taken() {
    let report = report_of(
        vec![
            decision(1, "a", "round_cap", "continue", "2026-12-01T00:00:00Z"),
            decision(1, "b", "round_cap", "continue", "2026-11-30T23:59:59Z"),
            decision(1, "c", "round_cap", "continue", "2027-01-01T00:00:00Z"),
        ],
        By::Stage,
    );
    assert_eq!(
        row(&report, "all", "round_cap_stops_continue").value.value,
        Some(1.0)
    );
}

#[test]
fn interventions_count_in_the_window_they_were_taken() {
    let window = december();
    let inside = fact(intervention(1, "2026-12-31T23:59:59Z"));
    let outside = fact(intervention(1, "2027-01-01T00:00:00Z"));
    let placed = |f| {
        Attribution::Taken
            .instant(f)
            .is_some_and(|t| window.contains(t))
    };
    assert!(placed(&inside));
    assert!(!placed(&outside));
    let run = fact(stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"));
    assert_eq!(Attribution::Taken.instant(&run), None);
}

#[test]
fn runs_count_in_the_window_they_ended() {
    let mut straddling = stage_run(1, "review", "a", "2026-12-01T00:00:30Z");
    straddling["start"] = serde_json::json!(at("2026-11-30T23:00:00Z"));
    let report = report_of(
        vec![
            straddling,
            stage_run(1, "review", "b", "2026-11-30T23:59:59Z"),
            stage_run(1, "review", "c", "2027-01-01T00:00:00Z"),
        ],
        By::Item,
    );
    let review = rows(&report, "review_rounds");
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].value.value, Some(1.0));
    let tokens = rows(&report, "tokens_output");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].value.value, Some(5.0));
}

#[test]
fn each_new_attribution_reads_only_its_own_kind() {
    let merge = fact(pr_merged(1, 501, "2026-12-03T10:00:00Z"));
    let score = fact(scored(
        1,
        "a",
        "landing",
        (0.9, "safe", 0.8),
        &[],
        "2026-12-04T10:00:00Z",
    ));
    let landed = fact(root(1, "merged", "2026-12-05T10:00:00Z", None));
    let run = fact(stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"));
    let taken = fact(decision(
        1,
        "a",
        "plan_approval",
        "approved",
        "2026-12-02T11:00:00Z",
    ));
    let all = [&merge, &score, &landed, &run, &taken];
    for (attribution, own, at_time) in [
        (Attribution::Merge, &merge, "2026-12-03T10:00:00Z"),
        (Attribution::Scored, &score, "2026-12-04T10:00:00Z"),
        (Attribution::TreeLanding, &landed, "2026-12-05T10:00:00Z"),
    ] {
        for fact in all {
            let expected = std::ptr::eq(fact, own).then(|| at(at_time));
            assert_eq!(attribution.instant(fact), expected, "{attribution:?}");
        }
    }
}
