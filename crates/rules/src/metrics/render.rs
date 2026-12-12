//! The forms of a [`Report`]: Markdown for people, JSON Lines and CSV for export, each holding
//! the same rows with the same columns.
//!
//! The columns are the group, the item's status (`-` unless the report is by item), the stage
//! (`-` for a figure not split by stage), the figure, its value, numerator and denominator, the
//! share of its facts that were reconstructed, its gaps, its newest fact's time as RFC 3339
//! seconds, and its age at the report's time.
//!
//! - Unknown is written `unknown` in all three forms, never 0: in JSON Lines as the string.
//! - An amount is an integer when it is whole, otherwise rounded to four decimals.
//! - The age is `age_seconds` in JSON Lines and CSV, and in Markdown days and hours, hours,
//!   minutes, or `<1m`.
//! - Gaps are `name=count` joined by `;`, or `none`; in JSON Lines an object of counts.
//! - CSV quotes a field holding a comma, a quote or a line break, doubling its quotes, as
//!   RFC 4180 does, and ends each record with LF, so a committed report holds no trailing
//!   carriage return.

use std::fmt::Write;
use std::str::FromStr;

use mintswarm_domain::time::format_utc_seconds;
use serde_json::Value;

use super::window::ParseError;
use super::{Report, Row, spelling};

/// How a report is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Markdown,
    Jsonl,
    Csv,
}

impl FromStr for Format {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "md" => Ok(Format::Markdown),
            "jsonl" => Ok(Format::Jsonl),
            "csv" => Ok(Format::Csv),
            _ => Err(ParseError {
                expected: "format md, jsonl or csv",
                text: text.to_owned(),
            }),
        }
    }
}

/// The word for an unknown value.
pub const UNKNOWN: &str = "unknown";

/// The column names, in order.
const COLUMNS: [&str; 11] = [
    "group",
    "status",
    "stage",
    "figure",
    "value",
    "numerator",
    "denominator",
    "reconstructed",
    "gaps",
    "newest",
    "age_seconds",
];

/// One cell of a row.
enum Cell {
    Text(String),
    Number(String),
    Unknown,
    Gaps(Vec<(String, u64)>),
}

impl Cell {
    fn amount(value: Option<f64>) -> Self {
        value.map_or(Cell::Unknown, |v| Cell::Number(amount(v)))
    }

    /// The cell as Markdown and CSV write it.
    fn text(&self) -> String {
        match self {
            Cell::Text(text) | Cell::Number(text) => text.clone(),
            Cell::Unknown => UNKNOWN.to_owned(),
            Cell::Gaps(gaps) if gaps.is_empty() => "none".to_owned(),
            Cell::Gaps(gaps) => gaps
                .iter()
                .map(|(name, count)| format!("{name}={count}"))
                .collect::<Vec<_>>()
                .join(";"),
        }
    }

    /// The cell as a JSON value.
    fn json(&self) -> Value {
        match self {
            Cell::Text(text) => Value::from(text.as_str()),
            Cell::Number(text) => serde_json::from_str(text).unwrap_or(Value::Null),
            Cell::Unknown => Value::from(UNKNOWN),
            Cell::Gaps(gaps) => gaps
                .iter()
                .map(|(name, count)| (name.clone(), Value::from(*count)))
                .collect(),
        }
    }
}

/// An amount: an integer when whole, else rounded to four decimals without trailing zeros.
fn amount(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The age of the newest fact at `at`, in seconds.
fn age(row: &Row, at: u64) -> Option<u64> {
    row.value
        .newest
        .map(|nanos| at.saturating_sub(nanos / 1_000_000_000))
}

/// A row's cells, in [`COLUMNS`] order, at the report time `at` in Unix seconds.
fn cells(row: &Row, at: u64) -> [Cell; 11] {
    let figure = &row.value;
    [
        Cell::Text(row.group.to_string()),
        Cell::Text(row.status.map_or("-", |s| s.as_str()).to_owned()),
        Cell::Text(row.stage.map_or_else(|| "-".to_owned(), |s| spelling(&s))),
        Cell::Text(row.figure.clone()),
        Cell::amount(figure.value),
        Cell::amount(figure.numerator),
        Cell::amount(figure.denominator),
        Cell::amount(figure.coverage.reconstructed_share()),
        Cell::Gaps(
            figure
                .coverage
                .gaps
                .iter()
                .map(|(name, count)| (name.clone(), *count))
                .collect(),
        ),
        figure.newest.map_or(Cell::Unknown, |nanos| {
            Cell::Text(format_utc_seconds(nanos / 1_000_000_000))
        }),
        age(row, at).map_or(Cell::Unknown, |secs| Cell::Number(secs.to_string())),
    ]
}

/// An age in seconds as Markdown shows it.
fn compact(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "<1m".to_owned(),
        (0, 0, m) => format!("{m}m"),
        (0, h, _) => format!("{h}h"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

/// `report` in `format`, at the report time `at` in Unix seconds.
pub fn render(report: &Report, format: Format, at: u64) -> String {
    match format {
        Format::Markdown => markdown(report, at),
        Format::Jsonl => jsonl(report, at),
        Format::Csv => csv(report, at),
    }
}

/// `report` as a Markdown document with one table.
pub fn markdown(report: &Report, at: u64) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Metrics report\n");
    let _ = writeln!(out, "- Window: {}", report.window);
    let _ = writeln!(out, "- By: {}", report.by.as_str());
    let _ = writeln!(out, "- At: {}\n", format_utc_seconds(at));
    let mut header = COLUMNS;
    header[10] = "age";
    let _ = writeln!(out, "| {} |", header.join(" | "));
    let _ = writeln!(out, "|{}", " --- |".repeat(COLUMNS.len()));
    for row in &report.rows {
        let mut texts = cells(row, at).map(|cell| cell.text());
        if let Some(secs) = age(row, at) {
            texts[10] = compact(secs);
        }
        let _ = writeln!(out, "| {} |", texts.join(" | "));
    }
    out
}

/// `report` as JSON Lines: one object per row, its members in column order.
pub fn jsonl(report: &Report, at: u64) -> String {
    let mut out = String::new();
    for row in &report.rows {
        let members: Vec<String> = COLUMNS
            .iter()
            .zip(cells(row, at))
            .map(|(name, cell)| format!("{}:{}", Value::from(*name), cell.json()))
            .collect();
        let _ = writeln!(out, "{{{}}}", members.join(","));
    }
    out
}

/// `report` as CSV with a header record.
pub fn csv(report: &Report, at: u64) -> String {
    let mut out = String::new();
    let mut record = |fields: Vec<String>| {
        let quoted: Vec<String> = fields.iter().map(|field| quote(field)).collect();
        let _ = writeln!(out, "{}", quoted.join(","));
    };
    record(COLUMNS.iter().map(|name| (*name).to_owned()).collect());
    for row in &report.rows {
        record(cells(row, at).iter().map(Cell::text).collect());
    }
    out
}

/// A CSV field, quoted when it holds a comma, a quote or a line break.
fn quote(field: &str) -> String {
    if field.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}
