//! `metrics::tokens`: the four classes apart per item and stage, and total context.

use std::collections::BTreeSet;

use mintswarm_domain::facts::catalogue::Stage;
use mintswarm_rules::metrics::tokens::NEGATIVE_UNCACHED;
use mintswarm_rules::metrics::{By, DEFINITIONS};
use serde_json::json;

use super::support::{key, report_of, rows, stage_run};

#[test]
fn the_classes_are_reported_apart_per_item_and_stage() {
    let mut large = stage_run(2, "implement", "c", "2026-12-03T10:00:00Z");
    large["attributes"]["gen_ai.usage.input_tokens"] = json!(1000);
    large["attributes"]["gen_ai.usage.cache_read.input_tokens"] = json!(700);
    large["attributes"]["gen_ai.usage.cache_creation.input_tokens"] = json!(200);
    large["attributes"]["gen_ai.usage.output_tokens"] = json!(50);
    let report = report_of(
        vec![
            stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"),
            stage_run(1, "plan", "b", "2026-12-02T11:00:00Z"),
            stage_run(1, "implement", "d", "2026-12-02T12:00:00Z"),
            large,
        ],
        By::Item,
    );
    let value = |figure: &str, item: u64, stage: Stage| {
        rows(&report, figure)
            .into_iter()
            .find(|r| r.group.to_string() == key(item) && r.stage == Some(stage))
            .and_then(|r| r.value.value)
    };
    assert_eq!(
        value("tokens_uncached_input", 1, Stage::Plan),
        Some(100.0),
        "2 × (100 − 40 − 10)"
    );
    assert_eq!(value("tokens_cache_write", 1, Stage::Plan), Some(20.0));
    assert_eq!(value("tokens_cache_read", 1, Stage::Plan), Some(80.0));
    assert_eq!(value("tokens_output", 1, Stage::Plan), Some(10.0));
    assert_eq!(value("tokens_total_context", 1, Stage::Plan), Some(200.0));
    assert_eq!(value("tokens_output", 1, Stage::Implement), Some(5.0));
    assert_eq!(
        value("tokens_uncached_input", 2, Stage::Implement),
        Some(100.0)
    );
    assert_eq!(value("tokens_cache_read", 2, Stage::Implement), Some(700.0));
    assert_eq!(
        value("tokens_total_context", 2, Stage::Implement),
        Some(1000.0)
    );
    assert_eq!(value("tokens_output", 2, Stage::Implement), Some(50.0));
    assert_eq!(value("tokens_output", 2, Stage::Plan), None, "no plan run");

    let by_stage = report_of(
        vec![
            stage_run(1, "plan", "a", "2026-12-02T10:00:00Z"),
            stage_run(2, "plan", "b", "2026-12-02T11:00:00Z"),
        ],
        By::Stage,
    );
    let output = rows(&by_stage, "tokens_output");
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].stage, Some(Stage::Plan));
    assert_eq!(output[0].value.value, Some(10.0));
    assert_eq!(output[0].value.denominator, Some(2.0));
}

#[test]
fn the_token_figures_are_the_classes_and_total_context_only() {
    let names: BTreeSet<String> = DEFINITIONS
        .iter()
        .map(|d| d.name())
        .filter(|n| n.starts_with("tokens_"))
        .collect();
    let expected: BTreeSet<String> = [
        "tokens_uncached_input",
        "tokens_cache_write",
        "tokens_cache_read",
        "tokens_output",
        "tokens_total_context",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(names, expected);
}

#[test]
fn negative_uncached_input_is_unknown() {
    let mut odd = stage_run(1, "plan", "a", "2026-12-02T10:00:00Z");
    odd["attributes"]["gen_ai.usage.input_tokens"] = json!(30);
    let report = report_of(vec![odd], By::Item);
    let uncached = &rows(&report, "tokens_uncached_input")[0].value;
    assert_eq!(uncached.value, None);
    assert_eq!(uncached.coverage.gaps[NEGATIVE_UNCACHED], 1);
    assert_eq!(
        rows(&report, "tokens_cache_read")[0].value.value,
        Some(40.0)
    );
}
