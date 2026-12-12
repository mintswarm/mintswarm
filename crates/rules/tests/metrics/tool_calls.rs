//! `metrics::tool_calls`: the share of tool calls with activity source `unparsed`.

use mintswarm_rules::metrics::By;
use mintswarm_rules::metrics::figure::NEVER_RECORDED;

use super::support::{key, report_of, row, stage_run, tool_call};

#[test]
fn the_unparsed_share_counts_every_activity_source() {
    let report = report_of(
        vec![
            tool_call(1, "a", "c1", "2026-12-02T10:00:00Z", "default"),
            tool_call(1, "a", "c2", "2026-12-02T10:00:01Z", "project"),
            tool_call(1, "a", "c3", "2026-12-02T10:00:02Z", "none"),
            tool_call(1, "a", "c4", "2026-12-02T10:00:03Z", "unparsed"),
            tool_call(1, "a", "c5", "2026-11-30T10:00:00Z", "unparsed"),
        ],
        By::Item,
    );
    let share = &row(&report, &key(1), "tool_calls_unparsed").value;
    assert_eq!(share.numerator, Some(1.0));
    assert_eq!(
        share.denominator,
        Some(4.0),
        "the call before the window is out"
    );
    assert_eq!(share.value, Some(0.25));
}

#[test]
fn the_unparsed_share_is_unknown_without_tool_calls() {
    let report = report_of(
        vec![stage_run(1, "plan", "a", "2026-12-02T10:00:00Z")],
        By::Item,
    );
    let share = &row(&report, &key(1), "tool_calls_unparsed").value;
    assert_eq!(share.value, None);
    assert_eq!(share.coverage.gaps[NEVER_RECORDED], 1);

    let elsewhere = report_of(
        vec![
            stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"),
            tool_call(2, "b", "c1", "2026-12-02T10:00:00Z", "default"),
        ],
        By::Item,
    );
    let share = &row(&elsewhere, &key(1), "tool_calls_unparsed").value;
    assert_eq!(share.value, None, "no calls of #1 in the window");
    assert_eq!(share.denominator, Some(0.0));
}
