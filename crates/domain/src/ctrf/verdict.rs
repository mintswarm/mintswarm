//! The gates verdict: whether a gates round passed, by the fixed rule of `run-gates.py --verdict`,
//! over the round's CTRF report, its `gates.json` input and the two files' modification times.
//!
//! [`verdict`] applies `unmet_condition`'s conditions in its order and returns the first unmet one
//! as [`Verdict::Failed`] with its [`Condition`], or [`Verdict::Unusable`] when the input cannot
//! be used or a file time cannot be read. [`kept_verdict`] applies the same conditions to a kept
//! round's copies, `gates.ctrf.json` and `gates.input.json`, naming them so and skipping the
//! staleness condition, which was checked when the round was kept. Reasons reuse `run-gates.py`'s texts; values in them
//! follow Python's `repr` for the values `run-gates.py` writes (strings, integers, `None` and
//! booleans). Object keys come out sorted, and float formatting and the escaping of non-printable
//! characters may differ from Python's.
//!
//! JSON is read by `serde_json`, which differs from Python's parser at three edges `run-gates.py`
//! never writes: it rejects `NaN` and `Infinity`, reads an integer beyond 64 bits as a float, and
//! reads the integer literal `-0` as the float `-0.0`, so a summary count of `-0` is not an
//! integer here. At each edge the verdict is stricter than `run-gates.py`'s, never a false pass.

use std::error::Error;
use std::fmt::{self, Write as _};
use std::time::SystemTime;

use serde_json::Value;

use super::{REPORT_FORMAT, REPORT_PATH, ReportFile};
use crate::records::GateVerdict;

/// Where a job's gates round reads its input, relative to the worktree root.
pub const INPUT_PATH: &str = ".mintswarm/job/inputs/gates.json";

/// The name a kept gates round keeps its report under.
pub const KEPT_REPORT: &str = "gates.ctrf.json";
/// The name a kept gates round keeps its input under.
pub const KEPT_INPUT: &str = "gates.input.json";

/// How the reasons name the report and its input, and what they say of a missing report.
struct Names {
    /// The report's name.
    report: &'static str,
    /// The input's name.
    input: &'static str,
    /// What follows the report's name in the reason for a missing report.
    missing: &'static str,
}

/// The live round's files, as `run-gates.py --verdict` names them.
const LIVE: Names = Names {
    report: REPORT_PATH,
    input: INPUT_PATH,
    missing: "does not exist",
};

/// A kept round's copies, as `collect-facts.py`'s `ctrf_unmet` names them.
const KEPT: Names = Names {
    report: KEPT_REPORT,
    input: KEPT_INPUT,
    missing: "was not kept",
};

/// The `gates.json` input file as the caller found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFile<'a> {
    /// The input could not be read, missing included; the reason.
    Unreadable(&'a str),
    /// The input's bytes.
    Bytes(&'a [u8]),
}

/// The modification times of the report and its input, or why they could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness<'a> {
    /// Both files' modification times.
    Times {
        /// The report's modification time.
        report: SystemTime,
        /// The input's modification time.
        input: SystemTime,
    },
    /// Either file could not be stat'ed; the reason.
    StatFailed(&'a str),
}

/// A usable `gates.json` input: a JSON object whose `gates` is a non-empty list of objects, each
/// with a truthy `name` and `command`, in Python's sense of truthy.
#[derive(Clone, Debug, PartialEq)]
pub struct GatesInput {
    names: Vec<Value>,
}

impl GatesInput {
    /// Reads a `gates.json` input, accepting exactly what `run-gates.py` accepts.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the bytes are not UTF-8 JSON of the accepted shape.
    pub fn parse(bytes: &[u8]) -> Result<Self, InputError> {
        let text = std::str::from_utf8(bytes).map_err(|e| InputError::new(e.to_string()))?;
        let spec: Value = serde_json::from_str(text).map_err(|e| InputError::new(e.to_string()))?;
        let gates = match &spec {
            Value::Object(map) => map.get("gates").ok_or_else(|| InputError::new("'gates'"))?,
            other => {
                return Err(InputError::new(format!(
                    "'{}' object is not subscriptable",
                    type_name(other)
                )));
            }
        };
        let gates = match gates.as_array() {
            Some(gates) if !gates.is_empty() => gates,
            _ => return Err(InputError::new("no gates defined")),
        };
        let mut names = Vec::with_capacity(gates.len());
        for gate in gates {
            let name = gate.get("name").filter(|v| truthy(v));
            let command = gate.get("command").filter(|v| truthy(v));
            match (gate.as_object(), name, command) {
                (Some(_), Some(name), Some(_)) => names.push(name.clone()),
                _ => {
                    return Err(InputError::new(format!(
                        "gate without name or command: {}",
                        repr(gate)
                    )));
                }
            }
        }
        Ok(Self { names })
    }

    /// The gates' names, in the input's order, as the JSON values the input gives.
    #[must_use]
    pub fn names(&self) -> &[Value] {
        &self.names
    }
}

/// The `gates.json` input cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputError {
    detail: String,
}

impl InputError {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
        }
    }
}

impl Names {
    /// The reason for an input that cannot be used, for the `detail` [`InputError`] gives.
    fn unusable(&self, detail: &str) -> String {
        format!("unusable {}: {detail}", self.input)
    }
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unusable {INPUT_PATH}: {}", self.detail)
    }
}

impl Error for InputError {}

/// The verdict condition a report did not meet, in the order the verdict checks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    /// The report exists but cannot be read as UTF-8.
    Unreadable,
    /// There is no report.
    NoReport,
    /// The report is not JSON.
    DoesNotParse,
    /// The report is not an object with `reportFormat` `CTRF`.
    NotCtrf,
    /// `results` is not an object.
    NoResults,
    /// `results.errors` is present.
    ResultsErrors,
    /// `results.summary` is not an object or `results.tests` not a list.
    NoSummaryOrTests,
    /// One of the summary's `tests`, `passed`, `failed`, `skipped` and `other` is not an integer.
    CountNotInteger,
    /// The report is older than its input.
    Stale,
    /// `summary.tests` is not the input's gate count.
    GateCount,
    /// `summary.tests` is not the length of `results.tests`.
    TestCount,
    /// `results.tests` does not name the input's gates in order.
    Names,
    /// `summary.passed` and `summary.skipped` add up to less or more than `summary.tests`.
    PassedCount,
    /// `summary.failed` or `summary.other` is not 0.
    FailedOrOther,
    /// `summary.passed` is 0: every gate was skipped.
    NonePassed,
    /// A test's status is neither `passed` nor `skipped`.
    TestStatus,
    /// The tests with status `skipped` are not as many as `summary.skipped`.
    SkippedCount,
}

/// A gates round's verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every condition is met.
    Passed,
    /// A condition is not met: the first unmet one and `run-gates.py`'s reason.
    Failed {
        /// The first unmet condition.
        condition: Condition,
        /// Why, as `run-gates.py` prints it after `gates failed: `.
        reason: String,
    },
    /// The input cannot be used, or a file time cannot be read.
    Unusable {
        /// Why.
        reason: String,
    },
}

impl Verdict {
    /// `run-gates.py --verdict`'s exit code: 0 passed, 1 failed, 2 unusable.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Passed => 0,
            Self::Failed { .. } => 1,
            Self::Unusable { .. } => 2,
        }
    }

    /// The verdict as a kept gates round records it: anything but a pass is failed.
    #[must_use]
    pub fn gate_verdict(&self) -> GateVerdict {
        match self {
            Self::Passed => GateVerdict::Passed,
            Self::Failed { .. } | Self::Unusable { .. } => GateVerdict::Failed,
        }
    }
}

/// The gates verdict of a round, by `run-gates.py --verdict`'s rule, its conditions in its order:
///
/// 1. the report exists, reads as UTF-8 and parses;
/// 2. it is an object with `reportFormat` `CTRF`, `results` is an object without `errors`, with
///    an object `summary` and a list `tests`;
/// 3. the summary's `tests`, `passed`, `failed`, `skipped` and `other` are integers (not booleans
///    or floats);
/// 4. only then is the input read: an unusable input gives [`Verdict::Unusable`];
/// 5. the report is no older than its input; a failed stat gives [`Verdict::Unusable`];
/// 6. `summary.tests` is the input's gate count and the length of `results.tests`;
/// 7. `results.tests` names the input's gates in order (a missing name, or a test that is not an
///    object, reads as `null`; names compare as Python compares them);
/// 8. every test passed or was skipped and at least one passed, in the summary (`passed` and
///    `skipped` add up to `tests`, `failed` and `other` are 0, `passed` is at least 1) and in each
///    test's `status`, `passed` or `skipped`;
/// 9. as many tests have status `skipped` as `summary.skipped` counts.
#[must_use]
pub fn verdict(report: ReportFile<'_>, input: InputFile<'_>, freshness: Freshness<'_>) -> Verdict {
    from_unmet(unmet(report, input, Some(freshness), &LIVE))
}

/// The gates verdict of a kept gates round, by the same conditions as [`verdict`] over the kept
/// `report`, `None` when the round kept none, and the kept `input`.
///
/// The reasons name the files [`KEPT_REPORT`] and [`KEPT_INPUT`], a missing report reads
/// `no report: gates.ctrf.json was not kept`, and the staleness condition is skipped: the round
/// was checked for it when it was kept. An unusable input is still [`Verdict::Unusable`], with
/// the reason `unusable gates.input.json: …`.
#[must_use]
pub fn kept_verdict(report: Option<&[u8]>, input: &[u8]) -> Verdict {
    let report = report.map_or(ReportFile::Missing, ReportFile::Bytes);
    from_unmet(unmet(report, InputFile::Bytes(input), None, &KEPT))
}

fn from_unmet(unmet: Unmet) -> Verdict {
    match unmet {
        Ok(None) => Verdict::Passed,
        Ok(Some((condition, reason))) => Verdict::Failed { condition, reason },
        Err(reason) => Verdict::Unusable { reason },
    }
}

type Unmet = Result<Option<(Condition, String)>, String>;

fn fail(condition: Condition, reason: impl Into<String>) -> Unmet {
    Ok(Some((condition, reason.into())))
}

/// Reads a report as `load_report` does: `Ok(None)` when missing, the condition and reason when
/// it cannot be read or parsed, naming the live report.
pub(super) fn load_report(report: ReportFile<'_>) -> Result<Option<Value>, (Condition, String)> {
    load_named(report, &LIVE)
}

/// [`load_report`], with the report named as `names` names it.
fn load_named(report: ReportFile<'_>, names: &Names) -> Result<Option<Value>, (Condition, String)> {
    let name = names.report;
    let bytes = match report {
        ReportFile::Missing => return Ok(None),
        ReportFile::Unreadable(reason) => {
            return Err((
                Condition::Unreadable,
                format!("cannot read {name}: {reason}"),
            ));
        }
        ReportFile::Bytes(bytes) => bytes,
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|e| (Condition::Unreadable, format!("cannot read {name}: {e}")))?;
    serde_json::from_str(text).map(Some).map_err(|e| {
        (
            Condition::DoesNotParse,
            format!("{name} does not parse: {e}"),
        )
    })
}

fn unmet(
    report: ReportFile<'_>,
    input: InputFile<'_>,
    freshness: Option<Freshness<'_>>,
    names: &Names,
) -> Unmet {
    let report = match load_named(report, names) {
        Ok(Some(report)) => report,
        Ok(None) => {
            return fail(
                Condition::NoReport,
                format!("no report: {} {}", names.report, names.missing),
            );
        }
        Err((condition, reason)) => return fail(condition, reason),
    };
    if report.get("reportFormat").and_then(Value::as_str) != Some(REPORT_FORMAT) {
        return fail(Condition::NotCtrf, "reportFormat is not CTRF");
    }
    let Some(results) = report.get("results").and_then(Value::as_object) else {
        return fail(Condition::NoResults, "the report has no results");
    };
    if results.contains_key("errors") {
        return fail(Condition::ResultsErrors, "results.errors is present");
    }
    let summary = results.get("summary").and_then(Value::as_object);
    let tests = results.get("tests").and_then(Value::as_array);
    let (Some(summary), Some(tests)) = (summary, tests) else {
        return fail(
            Condition::NoSummaryOrTests,
            "the report has no results.summary or results.tests",
        );
    };
    let mut counts = [0_i128; 5];
    for (count, key) in counts
        .iter_mut()
        .zip(["tests", "passed", "failed", "skipped", "other"])
    {
        match summary.get(key).and_then(integer) {
            Some(value) => *count = value,
            None => {
                return fail(
                    Condition::CountNotInteger,
                    format!("summary.{key} is not an integer"),
                );
            }
        }
    }
    let [count, passed, failed, skipped, other] = counts;

    let gates = match input {
        InputFile::Unreadable(reason) => return Err(names.unusable(reason)),
        InputFile::Bytes(bytes) => {
            GatesInput::parse(bytes).map_err(|e| names.unusable(&e.detail))?
        }
    };
    match freshness {
        Some(Freshness::StatFailed(reason)) => {
            return Err(format!("cannot stat {}: {reason}", names.input));
        }
        Some(Freshness::Times { report, input }) if report < input => {
            return fail(
                Condition::Stale,
                format!(
                    "stale report: {} is older than {}",
                    names.report, names.input
                ),
            );
        }
        // a kept round was checked for staleness when it was kept
        None | Some(Freshness::Times { .. }) => {}
    }

    let expected = gates.names();
    if count != expected.len() as i128 || count <= 0 {
        return fail(
            Condition::GateCount,
            format!(
                "summary.tests is {count}, the input has {} gates",
                expected.len()
            ),
        );
    }
    if count != tests.len() as i128 {
        return fail(
            Condition::TestCount,
            format!(
                "summary.tests is {count}, results.tests holds {}",
                tests.len()
            ),
        );
    }
    let names: Vec<&Value> = tests
        .iter()
        .map(|t| {
            t.as_object()
                .and_then(|t| t.get("name"))
                .unwrap_or(&Value::Null)
        })
        .collect();
    if !names.iter().zip(expected).all(|(a, b)| py_eq(a, b)) {
        let names: Vec<Value> = names.into_iter().cloned().collect();
        return fail(
            Condition::Names,
            format!(
                "results.tests names {}, the input has {}",
                repr_list(&names),
                repr_list(expected)
            ),
        );
    }
    if passed + skipped != count {
        let reason = if skipped == 0 {
            format!("summary.passed is {passed} of {count}")
        } else {
            format!("summary.passed is {passed} and summary.skipped is {skipped} of {count}")
        };
        return fail(Condition::PassedCount, reason);
    }
    if failed != 0 || other != 0 {
        return fail(
            Condition::FailedOrOther,
            format!("summary.failed is {failed}, summary.other is {other}"),
        );
    }
    if passed < 1 {
        return fail(Condition::NonePassed, "summary.passed is 0: no gate ran");
    }
    for test in tests {
        let status = test.get("status");
        if !matches!(status.and_then(Value::as_str), Some("passed" | "skipped")) {
            let name = test.get("name").map_or_else(|| repr(&Value::Null), py_str);
            let status = repr(status.unwrap_or(&Value::Null));
            return fail(
                Condition::TestStatus,
                format!("test {name} has status {status}"),
            );
        }
    }
    let marked = tests
        .iter()
        .filter(|test| test.get("status").and_then(Value::as_str) == Some("skipped"))
        .count() as i128;
    if marked != skipped {
        return fail(
            Condition::SkippedCount,
            format!("results.tests holds {marked} skipped tests, summary.skipped is {skipped}"),
        );
    }
    Ok(None)
}

/// A JSON number that Python reads as an `int`; booleans and floats are not.
fn integer(value: &Value) -> Option<i128> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        _ => None,
    }
}

/// Python's truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A numeric JSON value as Python compares it: `True` is 1, and an integer equals a float of the
/// same value.
enum Numeric {
    Int(i128),
    Float(f64),
}

fn numeric(value: &Value) -> Option<Numeric> {
    match value {
        Value::Bool(b) => Some(Numeric::Int(i128::from(*b))),
        Value::Number(n) => integer(value)
            .map(Numeric::Int)
            .or_else(|| n.as_f64().map(Numeric::Float)),
        _ => None,
    }
}

fn int_eq_float(i: i128, f: f64) -> bool {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a float equals an integer only when it is whole and converts back exactly"
    )]
    let equal = f.fract() == 0.0 && (f as i128) == i && (i as f64) == f;
    equal
}

/// Whether two JSON values are equal as Python's `==` compares them.
fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| py_eq(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => match (numeric(a), numeric(b)) {
            (Some(Numeric::Int(a)), Some(Numeric::Int(b))) => a == b,
            (Some(Numeric::Float(a)), Some(Numeric::Float(b))) => a == b,
            (Some(Numeric::Int(i)), Some(Numeric::Float(f)))
            | (Some(Numeric::Float(f)), Some(Numeric::Int(i))) => int_eq_float(i, f),
            (None, None) => a == b,
            _ => false,
        },
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// A JSON value as Python's `str` renders it: a string as itself, anything else as its `repr`.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

fn repr_list(values: &[Value]) -> String {
    let items: Vec<String> = values.iter().map(repr).collect();
    format!("[{}]", items.join(", "))
}

/// A JSON value as Python's `repr` renders it, with object keys sorted.
fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => match (integer(value), n.as_f64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(f)) => format!("{f:?}"),
            (None, None) => n.to_string(),
        },
        Value::String(s) => repr_str(s),
        Value::Array(items) => repr_list(items),
        Value::Object(map) => {
            let items: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// A string as Python's `repr` renders it: single quotes unless it holds one and no double quote.
fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let code = u32::from(c);
                if code <= 0xff {
                    let _ = write!(out, "\\x{code:02x}");
                } else {
                    let _ = write!(out, "\\u{code:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{py_eq, repr, truthy};

    #[test]
    fn values_compare_as_python_compares_them() {
        assert!(py_eq(&json!(1), &json!(1.0)));
        assert!(py_eq(&json!(true), &json!(1)));
        assert!(py_eq(&json!([1, "a"]), &json!([1.0, "a"])));
        assert!(!py_eq(&json!(null), &json!(0)));
        assert!(!py_eq(&json!("1"), &json!(1)));
        assert!(!py_eq(&json!(1.5), &json!(1)));
    }

    #[test]
    fn truthiness_follows_python() {
        for value in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!truthy(&value), "{value}");
        }
        for value in [
            json!(true),
            json!(2),
            json!(0.5),
            json!("a"),
            json!([0]),
            json!({"a": 0}),
        ] {
            assert!(truthy(&value), "{value}");
        }
    }

    #[test]
    fn repr_follows_python() {
        assert_eq!(
            repr(&json!(["a", null, true, 2, 2.5])),
            "['a', None, True, 2, 2.5]"
        );
        assert_eq!(repr(&json!("it's")), "\"it's\"");
        assert_eq!(repr(&json!({"name": "x"})), "{'name': 'x'}");
    }
}
