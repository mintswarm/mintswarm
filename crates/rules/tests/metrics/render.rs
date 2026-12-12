//! `metrics::render`: the same rows in md, jsonl and csv, each with its age at a fixed report
//! time, and unknown never written as 0.

use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_rules::metrics::render::{Format, csv, jsonl, markdown, render};
use mintswarm_rules::metrics::{By, Figure, Report, Row};
use serde_json::Value;

use super::support::{december, key, report_of, stage_run};

/// The report time of every test here: 2026-12-10T00:00:00Z.
fn at() -> u64 {
    parse_utc_seconds("2026-12-10T00:00:00Z").unwrap()
}

/// Item 1's plan run ends 26 hours before the report time; it has no review run, so the
/// review figures are unknown.
fn sample() -> Report {
    report_of(
        vec![
            stage_run(1, "plan", "a", "2026-12-08T22:00:00Z"),
            stage_run(2, "plan", "b", "2026-12-09T23:59:30Z"),
            stage_run(3, "plan", "c", "2026-12-09T23:15:00Z"),
            stage_run(4, "plan", "d", "2026-12-09T21:00:00Z"),
        ],
        By::Item,
    )
}

/// The Markdown table row of `figure` in group `group`, split into its cells.
fn md_cells(text: &str, group: &str, figure: &str) -> Vec<String> {
    let line = text
        .lines()
        .find(|l| l.starts_with(&format!("| {group} |")) && l.contains(&format!("| {figure} |")))
        .unwrap();
    line.trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_owned())
        .collect()
}

#[test]
fn markdown_shows_each_age_compactly_and_unknown_as_unknown() {
    let text = markdown(&sample(), at());
    assert!(text.starts_with("# Metrics report\n"));
    assert!(text.contains("- Window: 2026-12-01..2027-01-01\n"));
    assert!(text.contains("- By: item\n"));
    assert!(text.contains("- At: 2026-12-10T00:00:00Z\n"));
    let known = md_cells(&text, &key(1), "tokens_output");
    assert_eq!(
        known,
        [
            key(1).as_str(),
            "in_flight",
            "plan",
            "tokens_output",
            "5",
            "5",
            "1",
            "0",
            "none",
            "2026-12-08T22:00:00Z",
            "1d 2h"
        ]
    );
    for (item, age) in [(2, "<1m"), (3, "45m"), (4, "3h")] {
        assert_eq!(md_cells(&text, &key(item), "tokens_output")[10], age);
    }
    let unknown = md_cells(&text, &key(1), "review_rounds");
    assert_eq!(
        &unknown[4..],
        [
            "unknown",
            "unknown",
            "unknown",
            "unknown",
            "never_recorded=1",
            "unknown",
            "unknown"
        ]
    );
}

#[test]
fn jsonl_gives_age_seconds_and_unknown_as_the_string() {
    let text = jsonl(&sample(), at());
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), sample().rows.len());
    let find = |figure: &str| {
        lines
            .iter()
            .find(|l| l["group"] == key(1).as_str() && l["figure"] == figure)
            .unwrap()
    };
    let known = find("tokens_output");
    assert_eq!(known["value"], 5);
    assert_eq!(known["age_seconds"], 93_600);
    assert_eq!(known["newest"], "2026-12-08T22:00:00Z");
    assert_eq!(known["gaps"], serde_json::json!({}));
    assert_eq!(known["status"], "in_flight");
    let unknown = find("review_rounds");
    for column in [
        "value",
        "numerator",
        "denominator",
        "reconstructed",
        "age_seconds",
    ] {
        assert_eq!(unknown[column], "unknown", "{column}");
    }
    assert_eq!(unknown["gaps"]["never_recorded"], 1);
    let keys: Vec<&String> = known.as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 11);
}

#[test]
fn csv_gives_age_seconds_and_unknown_as_unknown() {
    let text = csv(&sample(), at());
    let mut lines = text.lines();
    assert!(!text.contains('\r'));
    assert_eq!(
        lines.next().unwrap(),
        "group,status,stage,figure,value,numerator,denominator,reconstructed,gaps,newest,age_seconds"
    );
    let records: Vec<Vec<&str>> = lines
        .filter(|l| !l.is_empty())
        .map(|l| l.split(',').collect())
        .collect();
    assert_eq!(records.len(), sample().rows.len());
    let find = |figure: &str| {
        records
            .iter()
            .find(|r| r[0] == key(1) && r[3] == figure)
            .unwrap()
    };
    assert_eq!(find("tokens_output")[10], "93600");
    assert_eq!(find("tokens_output")[4], "5");
    assert_eq!(&find("review_rounds")[4..7], ["unknown"; 3]);
    assert_eq!(find("review_rounds")[10], "unknown");
}

#[test]
fn csv_quotes_fields_with_commas_and_quotes() {
    let report = Report {
        window: december(),
        by: By::Stage,
        rows: vec![Row {
            group: mintswarm_rules::metrics::Group::All,
            status: None,
            stage: None,
            figure: "a,\"b\"".to_owned(),
            value: Figure {
                value: Some(1.0 / 3.0),
                ..Figure::default()
            },
        }],
    };
    let text = csv(&report, at());
    assert_eq!(
        text.lines().nth(1).unwrap(),
        "all,-,-,\"a,\"\"b\"\"\",0.3333,unknown,unknown,unknown,none,unknown,unknown"
    );
}

#[test]
fn every_format_renders_the_same_rows() {
    let report = sample();
    let md = render(&report, Format::Markdown, at());
    let jl = render(&report, Format::Jsonl, at());
    let cs = render(&report, Format::Csv, at());
    assert_eq!(
        md.lines().filter(|l| l.starts_with("| github.com")).count(),
        report.rows.len()
    );
    assert_eq!(jl.lines().count(), report.rows.len());
    assert_eq!(cs.lines().count(), report.rows.len() + 1);
    assert_eq!("md".parse::<Format>().unwrap(), Format::Markdown);
    assert!("xml".parse::<Format>().is_err());
}
