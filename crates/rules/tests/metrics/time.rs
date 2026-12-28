//! `metrics::time`: blocked and waiting to start from links, roots and pickups, the disjoint
//! parts of pipeline time, landing per item kind, and the tree roll-up.

use mintswarm_rules::metrics::By;
use mintswarm_rules::metrics::figure::{MISSING_KEY, NEVER_RECORDED, NO_PICKUP};

use super::support::{
    at, created, key, link, of_kind, picked_up, report_of, root, row, spanning, stage_run, wait,
};

const HOUR: f64 = 3600.0;

/// A merged root of item `number`, created at 2026-12-01T00:00:00Z and landed at `end`.
fn landed(number: u64, end: &str) -> serde_json::Value {
    created(root(number, "merged", end, None), "2026-12-01T00:00:00Z")
}

#[test]
fn blocked_runs_to_the_blockers_end_or_the_links_removal() {
    let report = report_of(
        vec![
            landed(1, "2026-12-05T00:00:00Z"),
            link(1, "blocked_by", 2, "added", "2026-12-01T01:00:00Z"),
            root(2, "closed", "2026-12-02T00:00:00Z", None),
            wait(
                1,
                "w",
                "blocked",
                "2026-12-01T00:00:00Z",
                "2026-12-04T00:00:00Z",
            ),
            landed(3, "2026-12-05T00:00:00Z"),
            link(3, "blocked_by", 4, "added", "2026-12-01T01:00:00Z"),
            link(3, "blocked_by", 4, "removed", "2026-12-01T06:00:00Z"),
            root(4, "merged", "2026-12-03T00:00:00Z", None),
            landed(5, "2026-12-05T00:00:00Z"),
            link(5, "blocked_by", 6, "added", "2026-12-01T01:00:00Z"),
            landed(7, "2026-12-05T00:00:00Z"),
            link(7, "blocked_by", 8, "added", "2026-12-01T01:00:00Z"),
            link(7, "blocked_by", 8, "removed", "2026-12-01T02:00:00Z"),
            landed(9, "2026-12-05T00:00:00Z"),
        ],
        By::Item,
    );
    let blocked = |number| row(&report, &key(number), "blocked").value.value;
    assert_eq!(
        blocked(1),
        Some(24.0 * HOUR),
        "to the blocker's close; the blocked wait changes nothing"
    );
    assert_eq!(blocked(3), Some(6.0 * HOUR), "to the earlier removal");
    assert_eq!(blocked(7), Some(2.0 * HOUR), "a removed rootless blocker");
    assert_eq!(blocked(9), Some(0.0), "no blockers");
    assert_eq!(
        blocked(5),
        Some(4.0 * 24.0 * HOUR),
        "a rootless blocker still linked blocks until the landing"
    );
}

#[test]
fn a_blocker_closing_after_the_landing_blocks_only_until_the_landing() {
    let report = report_of(
        vec![
            landed(1, "2026-12-02T00:00:00Z"),
            link(1, "blocked_by", 2, "added", "2026-12-01T01:00:00Z"),
            root(2, "closed", "2026-12-10T00:00:00Z", None),
            picked_up(1, "2026-12-01T06:00:00Z"),
        ],
        By::Item,
    );
    let figure = |name| row(&report, &key(1), name).value.value;
    assert_eq!(figure("blocked"), Some(24.0 * HOUR), "creation to landing");
    assert_eq!(figure("waiting_to_start"), Some(0.0));
}

#[test]
fn without_their_source_facts_the_time_figures_are_never_recorded() {
    let report = report_of(
        vec![
            landed(1, "2026-12-05T00:00:00Z"),
            stage_run(1, "plan", "a", "2026-12-02T00:00:00Z"),
            wait(
                1,
                "w",
                "blocked",
                "2026-12-01T00:00:00Z",
                "2026-12-04T00:00:00Z",
            ),
        ],
        By::Item,
    );
    for figure in [
        "blocked",
        "waiting_to_start",
        "pipeline_time",
        "pipeline_time_running",
        "pipeline_time_human_wait",
        "pipeline_time_runner_wait",
        "pipeline_time_other",
        "tree_time",
    ] {
        let value = &row(&report, &key(1), figure).value;
        assert_eq!(value.value, None, "{figure}");
        assert_eq!(value.coverage.gaps[NEVER_RECORDED], 1, "{figure}");
    }
}

#[test]
fn waiting_to_start_runs_from_unblocking_to_the_pickup() {
    let report = report_of(
        vec![
            landed(1, "2026-12-05T00:00:00Z"),
            link(1, "blocked_by", 2, "added", "2026-12-01T01:00:00Z"),
            root(2, "merged", "2026-12-02T00:00:00Z", None),
            picked_up(1, "2026-12-02T06:00:00Z"),
            landed(3, "2026-12-05T00:00:00Z"),
            picked_up(3, "2026-12-01T03:00:00Z"),
            landed(4, "2026-12-05T00:00:00Z"),
        ],
        By::Item,
    );
    let waiting = |number| row(&report, &key(number), "waiting_to_start").value.value;
    assert_eq!(waiting(1), Some(6.0 * HOUR));
    assert_eq!(
        waiting(3),
        Some(3.0 * HOUR),
        "from creation, with no blocker"
    );
    let none = &row(&report, &key(4), "waiting_to_start").value;
    assert_eq!(none.value, None);
    assert_eq!(none.coverage.gaps[NO_PICKUP], 1);
}

#[test]
fn the_parts_of_pipeline_time_are_disjoint_and_sum_to_the_whole() {
    let day = "2026-12-02T";
    let t = |time: &str| format!("{day}{time}:00Z");
    let report = report_of(
        vec![
            picked_up(1, &t("00:00")),
            spanning(
                stage_run(1, "plan", "r1", &t("04:00")),
                &t("02:00"),
                &t("04:00"),
                Some(&t("01:00")),
            ),
            spanning(
                stage_run(1, "implement", "r2", &t("05:00")),
                &t("03:00"),
                &t("05:00"),
                Some(&t("00:30")),
            ),
            wait(1, "w1", "human", &t("04:30"), &t("08:00")),
            wait(1, "w2", "runner", &t("10:00"), &t("12:00")),
            landed(1, "2026-12-03T00:00:00Z"),
        ],
        By::Item,
    );
    let part = |figure| row(&report, &key(1), figure).value.value.unwrap();
    let whole = part("pipeline_time");
    assert_eq!(whole, 24.0 * HOUR);
    assert_eq!(part("pipeline_time_running"), 3.0 * HOUR, "02:00 to 05:00");
    assert_eq!(
        part("pipeline_time_human_wait"),
        3.0 * HOUR,
        "05:00 to 08:00, outside the run"
    );
    assert_eq!(
        part("pipeline_time_runner_wait"),
        1.5 * HOUR,
        "00:30 to 02:00, outside the runs"
    );
    assert_eq!(part("pipeline_time_other"), 16.5 * HOUR);
    let sum: f64 = [
        "pipeline_time_running",
        "pipeline_time_human_wait",
        "pipeline_time_runner_wait",
        "pipeline_time_other",
    ]
    .map(part)
    .iter()
    .sum();
    assert_eq!(sum, whole);
}

#[test]
fn a_run_without_queued_at_leaves_only_the_runner_wait_and_other_unknown() {
    let report = report_of(
        vec![
            picked_up(1, "2026-12-02T00:00:00Z"),
            spanning(
                stage_run(1, "plan", "r1", "2026-12-02T04:00:00Z"),
                "2026-12-02T02:00:00Z",
                "2026-12-02T04:00:00Z",
                None,
            ),
            landed(1, "2026-12-03T00:00:00Z"),
        ],
        By::Item,
    );
    let figure = |name| &row(&report, &key(1), name).value;
    assert_eq!(figure("pipeline_time").value, Some(24.0 * HOUR));
    assert_eq!(figure("pipeline_time_running").value, Some(2.0 * HOUR));
    assert_eq!(figure("pipeline_time_human_wait").value, Some(0.0));
    for name in ["pipeline_time_runner_wait", "pipeline_time_other"] {
        assert_eq!(figure(name).value, None, "{name}");
        assert_eq!(figure(name).coverage.gaps[MISSING_KEY], 1, "{name}");
    }
}

#[test]
fn a_design_lands_at_its_decomposition_and_an_implementation_at_its_merge() {
    let report = report_of(
        vec![
            of_kind(picked_up(1, "2026-12-02T00:00:00Z"), "design"),
            of_kind(
                root(1, "decomposed", "2026-12-02T05:00:00Z", None),
                "design",
            ),
            picked_up(2, "2026-12-02T00:00:00Z"),
            root(2, "merged", "2026-12-02T07:00:00Z", None),
            of_kind(picked_up(3, "2026-12-02T00:00:00Z"), "plan"),
            of_kind(root(3, "closed", "2026-12-02T09:00:00Z", None), "plan"),
        ],
        By::Stage,
    );
    let total = &row(&report, "all", "pipeline_time").value;
    assert_eq!(
        (total.numerator, total.denominator),
        (Some(12.0 * HOUR), Some(2.0)),
        "5h and 7h; a closed item has not landed"
    );
}

#[test]
fn a_tree_counts_once_every_item_in_it_has_landed() {
    let tree = |landed_33: bool| {
        let mut facts = vec![
            of_kind(picked_up(30, "2026-11-30T00:00:00Z"), "design"),
            of_kind(
                root(30, "decomposed", "2026-11-30T12:00:00Z", None),
                "design",
            ),
            of_kind(
                link(30, "sub_issue", 31, "added", "2026-11-30T12:00:00Z"),
                "design",
            ),
            of_kind(
                link(30, "sub_issue", 32, "added", "2026-11-30T12:00:00Z"),
                "design",
            ),
            of_kind(
                link(30, "sub_issue", 34, "added", "2026-11-30T12:00:00Z"),
                "design",
            ),
            of_kind(
                link(30, "sub_issue", 34, "removed", "2026-11-30T13:00:00Z"),
                "design",
            ),
            link(31, "blocked_by", 33, "added", "2026-12-01T00:00:00Z"),
            root(31, "merged", "2026-12-04T00:00:00Z", None),
            root(32, "merged", "2026-12-03T00:00:00Z", None),
            stage_run(34, "plan", "p34", "2026-12-02T00:00:00Z"),
        ];
        if landed_33 {
            facts.push(root(33, "merged", "2026-12-05T00:00:00Z", None));
        }
        facts
    };
    let flight = report_of(tree(false), By::Stage);
    let unknown = &row(&flight, "all", "tree_time").value;
    assert_eq!((unknown.value, unknown.denominator), (None, Some(0.0)));

    let report = report_of(tree(true), By::Item);
    let rows: Vec<_> = report
        .rows
        .iter()
        .filter(|r| r.figure == "tree_time" && r.value.denominator == Some(1.0))
        .collect();
    assert_eq!(rows.len(), 1, "once, under the tree root");
    assert_eq!(rows[0].group.to_string(), key(30));
    assert_eq!(
        rows[0].value.value,
        Some(5.0 * 24.0 * HOUR),
        "from 30's pickup to 33's landing; removed 34 is left out"
    );
    assert_eq!(rows[0].value.newest, Some(at("2026-12-05T00:00:00Z")));
}
