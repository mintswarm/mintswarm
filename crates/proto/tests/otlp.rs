//! `proto::otlp`: the golden journal lines, one per fact kind, the OTLP/JSON rules, the request
//! shape, the per-kind encoding, exact decoding and the refusals.
//!
//! The inputs are the example facts of the domain crate's id fixture, read through
//! `mintswarm_domain::test_fixtures::FACT_IDS`. Line *i* of `tests/fixtures/otlp/journal.jsonl`
//! is the line of the first example of `FactKind::ALL[i]`. With `MSW_OTLP_BLESS=1` the golden
//! test writes the file instead of comparing it.

use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_domain::facts::catalogue::{OutcomeStatus, RunOutcome};
use mintswarm_domain::facts::{
    CATALOGUE_VERSION, Fact, FactKind, SCHEMA_URL, SCOPE_NAME, Signal, envelope, ids,
};
use mintswarm_proto::otlp::{self, Error, Origin, json};
use mintswarm_proto::test_fixtures::{JOURNAL_V1_LINES, JOURNAL_V2_LINES};
use serde::Deserialize;
use serde_json::{Value, json};

fn manifest_dir() -> &'static Path {
    // gate-inputs: none
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn golden_path() -> PathBuf {
    manifest_dir().join("tests/fixtures/otlp/journal.jsonl")
}

fn origin() -> Origin {
    Origin {
        service_name: "mintswarm-session".into(),
        service_version: "0.1.0".into(),
        instance_id: "00000000-0000-4000-8000-000000000001".into(),
        host_name: "host.example".into(),
    }
}

/// Every example fact of the id fixture, in its order.
fn fixture_facts() -> Vec<Fact> {
    let fixture: Value = serde_json::from_str(mintswarm_domain::test_fixtures::FACT_IDS)
        .expect("the id fixture is JSON");
    fixture["facts"]
        .as_array()
        .expect("the fixture lists facts")
        .iter()
        .map(|entry| serde_json::from_value(entry["fact"].clone()).expect("a fixture fact"))
        .collect()
}

/// The first example of each kind, in `FactKind::ALL` order.
fn golden_facts() -> Vec<Fact> {
    let facts = fixture_facts();
    FactKind::ALL
        .iter()
        .map(|kind| {
            facts
                .iter()
                .find(|fact| fact.kind() == *kind)
                .cloned()
                .unwrap_or_else(|| panic!("no example of {kind:?}"))
        })
        .collect()
}

fn golden_lines() -> Vec<String> {
    fs::read_to_string(golden_path())
        .expect("the golden lines read")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn line_of(fact: &Fact) -> String {
    otlp::encode_line(fact, &origin()).expect("a fixture fact encodes")
}

fn tree(line: &str) -> Value {
    serde_json::from_str(line).expect("a line is JSON")
}

/// The one record of a line's tree, and whether it is a span.
fn record(tree: &Value) -> (&Value, bool) {
    if let Some(spans) = tree.pointer("/resourceSpans/0/scopeSpans/0/spans/0") {
        (spans, true)
    } else {
        (
            tree.pointer("/resourceLogs/0/scopeLogs/0/logRecords/0")
                .expect("a line holds a span or a log record"),
            false,
        )
    }
}

fn attribute_keys(record: &Value) -> Vec<String> {
    record["attributes"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|kv| kv["key"].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn attribute<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    record["attributes"]
        .as_array()?
        .iter()
        .find(|kv| kv["key"] == key)
        .map(|kv| &kv["value"])
}

#[test]
fn golden_lines_are_the_codec_output() {
    let lines: Vec<String> = golden_facts().iter().map(line_of).collect();
    if std::env::var_os("MSW_OTLP_BLESS").is_some_and(|v| v == "1") {
        fs::write(golden_path(), lines.join("\n") + "\n").unwrap();
    }
    let golden = golden_lines();
    assert_eq!(golden.len(), FactKind::ALL.len());
    for (i, (actual, expected)) in lines.iter().zip(&golden).enumerate() {
        assert_eq!(actual, expected, "line {} ({:?})", i + 1, FactKind::ALL[i]);
    }
}

#[test]
fn version_1_lines_decode_at_the_raised_version() {
    const { assert!(CATALOGUE_VERSION > 1) };
    let lines: Vec<&str> = JOURNAL_V1_LINES.lines().collect();
    assert_eq!(lines.len(), 19);
    let golden = golden_facts();
    for (i, line) in lines.into_iter().enumerate() {
        let tree = tree(line);
        let version = tree
            .pointer("/resourceSpans/0/scopeSpans/0/scope/version")
            .or_else(|| tree.pointer("/resourceLogs/0/scopeLogs/0/scope/version"));
        assert_eq!(version, Some(&json!("1")), "line {}", i + 1);
        assert_eq!(
            otlp::decode_line(line),
            Ok(golden[i].clone()),
            "line {}",
            i + 1
        );
        let request = json::from_json(line).expect("a version-1 line reads");
        assert_eq!(json::to_json(&request), line, "line {}", i + 1);
    }
}

#[test]
fn version_2_lines_decode_at_the_raised_version() {
    const { assert!(CATALOGUE_VERSION > 2) };
    let lines: Vec<&str> = JOURNAL_V2_LINES.lines().collect();
    assert_eq!(lines.len(), 23);
    let golden = golden_facts();
    for (i, line) in lines.into_iter().enumerate() {
        let tree = tree(line);
        let version = tree
            .pointer("/resourceSpans/0/scopeSpans/0/scope/version")
            .or_else(|| tree.pointer("/resourceLogs/0/scopeLogs/0/scope/version"));
        assert_eq!(version, Some(&json!("2")), "line {}", i + 1);
        assert_eq!(
            otlp::decode_line(line),
            Ok(golden[i].clone()),
            "line {}",
            i + 1
        );
        let request = json::from_json(line).expect("a version-2 line reads");
        assert_eq!(json::to_json(&request), line, "line {}", i + 1);
    }
}

#[test]
fn golden_lines_carry_every_envelope_key() {
    let text = golden_lines().join("\n");
    for key in envelope::KEYS {
        assert!(text.contains(&format!("\"key\":\"{key}\"")), "{key}");
    }
}

#[test]
fn every_golden_line_round_trips_byte_for_byte() {
    for line in golden_lines() {
        let export = json::from_json(&line).unwrap();
        assert_eq!(json::to_json(&export), line);
    }
}

/// Checks the OTLP/JSON rules at every level of `value`.
fn check_rules(value: &Value, key: &str) {
    let hex = |text: &str, width: usize| {
        text.len() == width && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    match value {
        Value::Object(object) => {
            for (child, inner) in object {
                assert!(!child.contains('_'), "key `{child}`");
                check_rules(inner, child);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| check_rules(item, key)),
        Value::String(text) => match key {
            "traceId" => assert!(hex(text, 32), "{key}: {text}"),
            "spanId" | "parentSpanId" => assert!(hex(text, 16), "{key}: {text}"),
            _ => {}
        },
        Value::Number(_) => {
            assert!(
                matches!(key, "kind" | "code" | "doubleValue"),
                "`{key}` is a number"
            );
        }
        _ => {}
    }
    if key.ends_with("UnixNano") || key == "intValue" {
        assert!(value.is_string(), "`{key}` is not a string");
    }
    if key == "kind" || key == "code" {
        assert!(value.is_u64(), "`{key}` is not an integer");
    }
}

#[test]
fn lines_follow_the_otlp_json_rules() {
    for line in golden_lines() {
        let tree = tree(&line);
        check_rules(&tree, "");
        let (record, is_span) = record(&tree);
        assert!(record["traceId"].is_string());
        assert!(record["spanId"].is_string());
        if is_span {
            assert_eq!(record["kind"], json!(1));
            assert!(record["startTimeUnixNano"].is_string());
        } else {
            assert!(record["timeUnixNano"].is_string());
        }
    }
}

/// A fact's serde form, keeping the order of its attributes.
#[derive(Deserialize)]
struct Form {
    attributes: Ordered,
}

/// A JSON object's keys, in order.
struct Ordered(Vec<String>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> serde::de::Visitor<'de> for Keys {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Ordered, A::Error> {
                let mut keys = Vec::new();
                while let Some((key, _)) = map.next_entry::<String, serde::de::IgnoredAny>()? {
                    keys.push(key);
                }
                Ok(Ordered(keys))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

/// The fact's attribute keys in the catalogue's field order.
fn kind_keys(fact: &Fact) -> Vec<String> {
    let text = serde_json::to_string(fact).expect("the test data is well formed");
    let form: Form = serde_json::from_str(&text).expect("the test data is well formed");
    form.attributes.0
}

const ITEM_KEYS: [&str; 5] = [
    "mintswarm.item.tracker",
    "mintswarm.item.repository",
    "mintswarm.item.number",
    "mintswarm.item.kind",
    "mintswarm.item.components",
];

#[test]
fn requests_have_one_resource_scope_and_record_in_order() {
    for fact in golden_facts() {
        let tree = tree(&line_of(&fact));
        let (signal, scopes, records) = match fact.kind().otlp().signal {
            Signal::Span => ("resourceSpans", "scopeSpans", "spans"),
            Signal::Log => ("resourceLogs", "scopeLogs", "logRecords"),
        };
        let resources = tree[signal].as_array().unwrap();
        assert_eq!(resources.len(), 1);
        let resource = &resources[0];
        assert_eq!(
            attribute_keys(&resource["resource"]),
            [
                "service.name",
                "service.version",
                "service.instance.id",
                "host.name"
            ]
        );
        let scope_list = resource[scopes].as_array().unwrap();
        assert_eq!(scope_list.len(), 1);
        let scope = &scope_list[0];
        assert_eq!(scope["scope"]["name"], json!(SCOPE_NAME));
        assert_eq!(
            scope["scope"]["version"],
            json!(CATALOGUE_VERSION.to_string())
        );
        assert_eq!(scope["schemaUrl"], json!(SCHEMA_URL));
        assert_eq!(scope[records].as_array().unwrap().len(), 1);

        let (record, is_span) = record(&tree);
        let keys = attribute_keys(record);
        assert_eq!(keys[..5], ITEM_KEYS);
        let mut at = 5;
        let envelope_keys: Vec<&str> = keys[at..]
            .iter()
            .map(String::as_str)
            .take_while(|k| envelope::KEYS.contains(k))
            .collect();
        let mut sorted = envelope_keys.clone();
        sorted.sort_by_key(|k| envelope::KEYS.iter().position(|e| e == k));
        assert_eq!(envelope_keys, sorted, "{:?}", fact.kind());
        at += envelope_keys.len();
        if !is_span {
            assert_eq!(keys[at], envelope::FACT_ID);
            at += 1;
        }
        assert_eq!(keys[at..], kind_keys(&fact)[..], "{:?}", fact.kind());
    }
}

/// The parent span id hex of a span fact's line, as the envelope derives it.
fn expected_parent(fact: &Fact) -> Option<String> {
    let value = serde_json::to_value(fact).expect("the test data is well formed");
    if fact.kind() == FactKind::ItemRoot {
        return None;
    }
    let key = fact.item().key();
    Some(match value.pointer("/concerns/parent") {
        Some(parent) => serde_json::from_value::<mintswarm_domain::facts::SpanRef>(parent.clone())
            .expect("the test data is well formed")
            .span_id(key)
            .to_string(),
        None => ids::root_span_id(key).to_string(),
    })
}

/// The `(trace id, span id)` hex a fact's links point to.
fn expected_links(fact: &Fact) -> Vec<(String, String)> {
    let value = serde_json::to_value(fact).expect("the test data is well formed");
    let Some(links) = value["links"].as_array() else {
        return Vec::new();
    };
    links
        .iter()
        .map(|link| {
            let target: mintswarm_domain::facts::LinkTarget =
                serde_json::from_value(link["target"].clone())
                    .expect("the test data is well formed");
            let span = target.concerns.as_ref().map_or_else(
                || ids::root_span_id(&target.item),
                |span| span.span_id(&target.item),
            );
            (ids::trace_id(&target.item).to_string(), span.to_string())
        })
        .collect()
}

fn expected_status(fact: &Fact) -> Value {
    match fact {
        Fact::StageRun(run) => match run.attributes.outcome {
            RunOutcome::Known(OutcomeStatus::Complete | OutcomeStatus::NeedsInput) => {
                json!({ "code": 1 })
            }
            RunOutcome::Known(OutcomeStatus::Failed) => json!({ "code": 2 }),
            RunOutcome::Unknown => Value::Null,
        },
        _ => Value::Null,
    }
}

/// Checks the record of `fact`'s line against design §4.3.
fn check_kind(fact: &Fact) {
    let line = line_of(fact);
    let tree = tree(&line);
    let (record, is_span) = record(&tree);
    let otlp = fact.kind().otlp();
    assert_eq!(record["traceId"], json!(fact.trace_id().to_string()));
    assert_eq!(record["spanId"], json!(fact.span_id().to_string()));
    match otlp.signal {
        Signal::Log => {
            assert!(!is_span);
            assert_eq!(record["eventName"], json!(otlp.name));
            let fact_id = fact
                .fact_id()
                .expect("the test data is well formed")
                .to_string();
            assert_eq!(
                attribute(record, envelope::FACT_ID),
                Some(&json!({ "stringValue": fact_id }))
            );
        }
        Signal::Span => {
            assert!(is_span);
            assert!(attribute(record, envelope::FACT_ID).is_none());
            match expected_parent(fact) {
                Some(parent) => assert_eq!(record["parentSpanId"], json!(parent)),
                None => assert!(record.get("parentSpanId").is_none()),
            }
            let links: Vec<(String, String)> = record["links"]
                .as_array()
                .map(|links| {
                    links
                        .iter()
                        .map(|l| {
                            (
                                l["traceId"]
                                    .as_str()
                                    .expect("the test data is well formed")
                                    .to_owned(),
                                l["spanId"]
                                    .as_str()
                                    .expect("the test data is well formed")
                                    .to_owned(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(links, expected_links(fact));
            assert_eq!(
                record.get("status").cloned().unwrap_or(Value::Null),
                expected_status(fact)
            );
        }
    }
    assert_eq!(
        otlp::decode_line(&line).expect("the test data is well formed"),
        *fact
    );
}

macro_rules! per_kind {
    ($($test:ident: $kind:ident;)*) => {
        $(
            #[test]
            fn $test() {
                let fact = golden_facts()
                    .into_iter()
                    .find(|fact| fact.kind() == FactKind::$kind)
                    .expect("the test data is well formed");
                check_kind(&fact);
            }
        )*

        #[test]
        fn per_kind_tests_cover_every_kind() {
            assert_eq!([$(FactKind::$kind),*].as_slice(), FactKind::ALL);
        }
    };
}

per_kind! {
    kind_item_root: ItemRoot;
    kind_stage_run_started: StageRunStarted;
    kind_stage_run: StageRun;
    kind_turn: Turn;
    kind_tool_call: ToolCall;
    kind_phase: Phase;
    kind_wait_started: WaitStarted;
    kind_wait: Wait;
    kind_confidence_scored: ConfidenceScored;
    kind_decision_requested: DecisionRequested;
    kind_decision_taken: DecisionTaken;
    kind_intervention: Intervention;
    kind_picked_up: PickedUp;
    kind_state_changed: StateChanged;
    kind_link_changed: LinkChanged;
    kind_pr_opened: PrOpened;
    kind_pr_merged: PrMerged;
    kind_pr_reverted: PrReverted;
    kind_regression_linked: RegressionLinked;
    kind_dispatch: Dispatch;
    kind_error: Error;
    kind_retry: Retry;
    kind_rate_limited: RateLimited;
}

fn with_attribute(kind: FactKind, key: &str, value: Value) -> Fact {
    let fact = golden_facts()
        .into_iter()
        .find(|fact| fact.kind() == kind)
        .expect("the test data is well formed");
    let mut form = serde_json::to_value(&fact).expect("the test data is well formed");
    form["attributes"][key] = value;
    serde_json::from_value(form).expect("the test data is well formed")
}

#[test]
fn stage_run_status_follows_every_outcome() {
    let codes = [
        ("complete", Some(1)),
        ("needs_input", Some(1)),
        ("failed", Some(2)),
        ("unknown", None),
    ];
    assert_eq!(codes.len(), RunOutcome::ALL.len());
    for (outcome, code) in codes {
        let fact = with_attribute(
            FactKind::StageRun,
            "mintswarm.outcome.status",
            json!(outcome),
        );
        check_kind(&fact);
        let tree = tree(&line_of(&fact));
        let (record, _) = record(&tree);
        assert_eq!(record["status"]["code"].as_u64(), code, "{outcome}");
    }
}

#[test]
fn a_17_digit_double_round_trips() {
    let fact = with_attribute(
        FactKind::ConfidenceScored,
        "mintswarm.confidence.value",
        json!(0.300_000_000_000_000_04_f64),
    );
    let line = line_of(&fact);
    assert!(line.contains("\"doubleValue\":0.30000000000000004"));
    let back = otlp::decode_line(&line).unwrap();
    assert_eq!(back, fact);
    assert_eq!(line_of(&back), line);
}

#[test]
fn golden_lines_decode_to_their_facts() {
    for (line, fact) in golden_lines().iter().zip(golden_facts()) {
        assert_eq!(otlp::decode_line(line).unwrap(), fact);
    }
    let second = fixture_facts()
        .into_iter()
        .filter(|fact| fact.kind() == FactKind::Intervention)
        .nth(1)
        .unwrap();
    assert!(
        serde_json::to_value(&second)
            .unwrap()
            .get("concerns")
            .is_some()
    );
    assert_eq!(otlp::decode_line(&line_of(&second)).unwrap(), second);
}

#[test]
fn a_state_change_with_a_cause_and_a_delivery_round_trips() {
    let fact = fixture_facts()
        .into_iter()
        .filter(|fact| fact.kind() == FactKind::StateChanged)
        .nth(1)
        .expect("the fixture has a second state_changed example");
    let line = line_of(&fact);
    assert!(
        line.contains(
            "{\"key\":\"mintswarm.state.cause\",\"value\":{\"stringValue\":\"delivery\"}}"
        )
    );
    assert!(line.contains("\"key\":\"mintswarm.state.delivery\""));
    let back = otlp::decode_line(&line).unwrap();
    assert_eq!(back, fact);
    assert_eq!(line_of(&back), line);
    for cause in ["delivery", "sweep", "approval", "session"] {
        let fact = with_attribute(
            FactKind::StateChanged,
            "mintswarm.state.cause",
            json!(cause),
        );
        check_kind(&fact);
    }
}

#[test]
fn a_cause_outside_the_four_is_refused() {
    let line = edited(FactKind::StateChanged, |v| {
        v["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["attributes"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "key": "mintswarm.state.cause",
                "value": { "stringValue": "rollback" },
            }));
    });
    assert!(matches!(otlp::decode_line(&line), Err(Error::Fact(_))));
    let fact = golden_facts()
        .into_iter()
        .find(|fact| fact.kind() == FactKind::StateChanged)
        .expect("the test data is well formed");
    let mut form = serde_json::to_value(&fact).expect("the test data is well formed");
    form["attributes"]["mintswarm.state.cause"] = json!("rollback");
    assert!(serde_json::from_value::<Fact>(form).is_err());
}

fn line_for(kind: FactKind) -> String {
    let i = FactKind::ALL
        .iter()
        .position(|k| *k == kind)
        .expect("the test data is well formed");
    golden_lines()[i].clone()
}

fn edited(kind: FactKind, edit: impl FnOnce(&mut Value)) -> String {
    let mut value = tree(&line_for(kind));
    edit(&mut value);
    serde_json::to_string(&value).expect("the test data is well formed")
}

#[test]
fn changed_ids_are_refused() {
    let span = edited(FactKind::Turn, |v| {
        v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["spanId"] = json!("0000000000000001");
    });
    assert!(matches!(otlp::decode_line(&span), Err(Error::Ids(_))));
    let log = edited(FactKind::PrMerged, |v| {
        v["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["spanId"] = json!("0000000000000001");
    });
    assert!(matches!(otlp::decode_line(&log), Err(Error::Ids(_))));
    let fact_id = edited(FactKind::PrMerged, |v| {
        let attributes = v["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["attributes"]
            .as_array_mut()
            .unwrap();
        for kv in attributes {
            if kv["key"] == envelope::FACT_ID {
                kv["value"] = json!({ "stringValue": "00000000000000000000000000000001" });
            }
        }
    });
    assert!(matches!(otlp::decode_line(&fact_id), Err(Error::Ids(_))));
}

#[test]
fn other_counts_are_refused() {
    let paths = [
        "/resourceLogs",
        "/resourceLogs/0/scopeLogs",
        "/resourceLogs/0/scopeLogs/0/logRecords",
    ];
    for path in paths {
        for count in [0, 2] {
            let line = edited(FactKind::PrMerged, |v| {
                let list = v.pointer_mut(path).unwrap().as_array_mut().unwrap();
                let first = list[0].clone();
                list.clear();
                list.extend(std::iter::repeat_n(first, count));
            });
            assert!(
                matches!(otlp::decode_line(&line), Err(Error::Shape(_))),
                "{path} × {count}"
            );
        }
    }
    let spans = edited(FactKind::Turn, |v| {
        let list = v["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array_mut()
            .unwrap();
        let first = list[0].clone();
        list.push(first);
    });
    assert!(matches!(otlp::decode_line(&spans), Err(Error::Shape(_))));
}

#[test]
fn other_scopes_and_an_empty_status_are_refused() {
    let name = edited(FactKind::PrMerged, |v| {
        v["resourceLogs"][0]["scopeLogs"][0]["scope"]["name"] = json!("other");
    });
    assert!(matches!(otlp::decode_line(&name), Err(Error::Shape(_))));
    let version = edited(FactKind::PrMerged, |v| {
        v["resourceLogs"][0]["scopeLogs"][0]["scope"]["version"] =
            json!((CATALOGUE_VERSION + 1).to_string());
    });
    assert!(matches!(otlp::decode_line(&version), Err(Error::Shape(_))));
    let status = edited(FactKind::StageRun, |v| {
        v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["status"] = json!({});
    });
    assert!(matches!(otlp::decode_line(&status), Err(Error::Shape(_))));
}

/// A request joining the records of `lines`, all log lines, into the first line's scope.
fn joined_logs(lines: &[String]) -> otlp::Export {
    let mut request = tree(&lines[0]);
    let records = request["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array_mut()
        .expect("the test data is well formed");
    records.clear();
    for line in lines {
        records.push(tree(line)["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone());
    }
    json::from_json(&request.to_string()).expect("the test data is well formed")
}

fn three_log_lines() -> Vec<String> {
    [
        FactKind::PrMerged,
        FactKind::PickedUp,
        FactKind::StateChanged,
    ]
    .into_iter()
    .map(line_for)
    .collect()
}

#[test]
fn a_trace_request_splits_per_span_across_resources() {
    let lines = [
        line_for(FactKind::Turn),
        edited(FactKind::StageRun, |v| {
            let attributes = v["resourceSpans"][0]["resource"]["attributes"]
                .as_array_mut()
                .unwrap();
            for kv in attributes {
                if kv["key"] == "service.instance.id" {
                    kv["value"] = json!({ "stringValue": "00000000-0000-4000-8000-000000000002" });
                }
            }
        }),
    ];
    let mut request = tree(&lines[0]);
    request["resourceSpans"]
        .as_array_mut()
        .unwrap()
        .push(tree(&lines[1])["resourceSpans"][0].clone());
    let records = otlp::split(&json::from_json(&request.to_string()).unwrap());
    assert_eq!(records.len(), 2);
    for (i, (record, line)) in records.iter().zip(&lines).enumerate() {
        assert_eq!(record.index, i);
        assert_eq!(json::to_json(&record.export), *line);
        assert_eq!(record.fact, otlp::decode_line(line));
        assert!(record.fact.is_ok());
    }
}

#[test]
fn a_logs_request_splits_per_record() {
    let lines = three_log_lines();
    let records = otlp::split(&joined_logs(&lines));
    assert_eq!(records.len(), 3);
    for (i, (record, line)) in records.iter().zip(&lines).enumerate() {
        assert_eq!(record.index, i);
        assert_eq!(json::to_json(&record.export), *line);
        assert_eq!(record.fact, otlp::decode_line(line));
        assert!(record.fact.is_ok());
    }
}

#[test]
fn a_malformed_record_keeps_its_place_in_the_split() {
    let mut lines = three_log_lines();
    let mut middle = tree(&lines[1]);
    middle["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["eventName"] =
        json!("mintswarm.no.such.event");
    lines[1] = json::to_json(&json::from_json(&middle.to_string()).unwrap());
    let records = otlp::split(&joined_logs(&lines));
    assert_eq!(records.len(), 3);
    for (i, (record, line)) in records.iter().zip(&lines).enumerate() {
        assert_eq!(record.index, i);
        assert_eq!(json::to_json(&record.export), *line);
    }
    assert!(matches!(records[1].fact, Err(Error::Fact(_))));
    for i in [0, 2] {
        assert_eq!(records[i].fact, otlp::decode_line(&lines[i]));
        assert!(records[i].fact.is_ok());
    }
}

#[test]
fn an_empty_request_splits_to_nothing() {
    let request = json::from_json(r#"{"resourceLogs":[]}"#).unwrap();
    assert!(otlp::split(&request).is_empty());
    let request = json::from_json(r#"{"resourceSpans":[]}"#).unwrap();
    assert!(otlp::split(&request).is_empty());
}

#[test]
fn a_changed_record_is_refused() {
    let kind = edited(FactKind::Turn, |v| {
        v["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["kind"] = json!(3);
    });
    assert!(matches!(otlp::decode_line(&kind), Err(Error::Differs)));
    assert!(matches!(otlp::decode_line("{}"), Err(Error::Json(_))));
    assert!(matches!(otlp::decode_line("not json"), Err(Error::Json(_))));
}

#[test]
fn an_integer_above_i64_max_is_refused_at_encode() {
    let fact = with_attribute(FactKind::PrMerged, "mintswarm.pr.number", json!(u64::MAX));
    assert!(matches!(
        otlp::encode_line(&fact, &origin()),
        Err(Error::Value(_))
    ));
}

/// `fact` with its provenance flipped: `reconstructed` for a live fact, `live` for a
/// reconstructed one.
fn flipped(fact: &Fact) -> Fact {
    let mut form = serde_json::to_value(fact).expect("the test data is well formed");
    let provenance = &mut form["attributes"]["mintswarm.provenance"];
    *provenance = if *provenance == "live" {
        json!("reconstructed")
    } else {
        json!("live")
    };
    serde_json::from_value(form).expect("the test data is well formed")
}

#[test]
fn every_golden_line_round_trips_through_its_bytes() {
    for line in golden_lines() {
        let export = json::from_json(&line).unwrap();
        let bytes = otlp::to_bytes(&export);
        let back = otlp::from_bytes(export.signal(), &bytes).unwrap();
        assert_eq!(back, export, "{line}");
        assert_eq!(otlp::to_bytes(&back), bytes, "{line}");
        assert_eq!(
            otlp::decode_bytes(export.signal(), &bytes),
            otlp::decode_line(&line),
            "{line}"
        );
        assert!(otlp::decode_bytes(export.signal(), &bytes).is_ok());
    }
}

#[test]
fn a_read_line_and_a_rebuilt_request_give_the_same_bytes() {
    for (fact, line) in golden_facts().iter().zip(golden_lines()) {
        let read = otlp::to_bytes(&json::from_json(&line).unwrap());
        let rebuilt = otlp::to_bytes(&otlp::encode(fact, &origin()).unwrap());
        assert_eq!(read, rebuilt, "{line}");
        assert_eq!(otlp::sha256(&read), otlp::sha256(&rebuilt));
    }
}

#[test]
fn another_origin_or_provenance_gives_other_bytes() {
    let other = Origin {
        instance_id: "00000000-0000-4000-8000-000000000002".into(),
        ..origin()
    };
    for fact in golden_facts() {
        let bytes = otlp::to_bytes(&otlp::encode(&fact, &origin()).unwrap());
        let elsewhere = otlp::to_bytes(&otlp::encode(&fact, &other).unwrap());
        let rebuilt = otlp::to_bytes(&otlp::encode(&flipped(&fact), &origin()).unwrap());
        for copy in [&elsewhere, &rebuilt] {
            assert_ne!(*copy, bytes, "{:?}", fact.kind());
            assert_ne!(otlp::sha256(copy), otlp::sha256(&bytes));
        }
    }
}

#[test]
fn the_hash_of_nothing_is_the_empty_digest() {
    let hex: String = otlp::sha256(b"")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        hex,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn bytes_that_are_no_request_are_refused() {
    for signal in [Signal::Span, Signal::Log] {
        assert!(matches!(
            otlp::from_bytes(signal, &[0xff, 0xff, 0xff]),
            Err(Error::Protobuf(_))
        ));
        assert!(matches!(
            otlp::decode_bytes(signal, &[0x0a, 0x05]),
            Err(Error::Protobuf(_))
        ));
    }
}

#[test]
fn a_request_has_the_signal_of_its_records() {
    let span = json::from_json(&line_for(FactKind::Turn)).unwrap();
    assert!(matches!(span, otlp::Export::Traces(_)));
    assert_eq!(span.signal(), Signal::Span);
    let log = json::from_json(&line_for(FactKind::PrMerged)).unwrap();
    assert!(matches!(log, otlp::Export::Logs(_)));
    assert_eq!(log.signal(), Signal::Log);
}
