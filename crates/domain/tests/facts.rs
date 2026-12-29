//! The fact ids against the shared fixture, whose expected ids were computed independently of
//! this crate, the fixture's example facts through the `Fact` serde form, and the paths
//! `facts::refusal` names for facts that do not deserialise.

#![cfg(test)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use mintswarm_domain::facts::ids::{self, ItemKey, SpanKind};
use mintswarm_domain::facts::{Fact, FactKind, refusal};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    items: Vec<FixtureItem>,
    facts: Vec<FixtureFact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureItem {
    key: String,
    rendered: String,
    trace_id: String,
    root_span_id: String,
    spans: Vec<FixtureSpan>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureSpan {
    kind: SpanKind,
    local: Vec<String>,
    span_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureFact {
    fact: serde_json::Value,
    span_id: String,
    fact_id: Option<String>,
}

fn fixture() -> Fixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fact-ids.json");
    let text = std::fs::read_to_string(&path).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn fixture_item_ids() {
    let fixture = fixture();
    assert!(fixture.items.len() >= 3);
    assert!(fixture.items.iter().any(|i| i.key != i.rendered));
    for item in &fixture.items {
        let key: ItemKey = item.key.parse().unwrap();
        assert_eq!(key.to_string(), item.rendered);
        assert_eq!(
            ids::trace_id(&key).to_string(),
            item.trace_id,
            "{}",
            item.key
        );
        assert_eq!(
            ids::root_span_id(&key).to_string(),
            item.root_span_id,
            "{}",
            item.key
        );
        let kinds: Vec<SpanKind> = item.spans.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, SpanKind::ALL, "{}", item.key);
        for span in &item.spans {
            assert_eq!(
                ids::span_id(&key, span.kind, &span.local).to_string(),
                span.span_id,
                "{} {:?}",
                item.key,
                span.kind
            );
        }
    }
}

#[test]
fn fixture_fact_ids() {
    let fixture = fixture();
    let mut seen = BTreeSet::new();
    for example in &fixture.facts {
        let fact: Fact = serde_json::from_value(example.fact.clone()).unwrap();
        let tag = fact.kind().tag();
        assert_eq!(example.fact["kind"], tag);
        assert_eq!(fact.span_id().to_string(), example.span_id, "{tag}");
        assert_eq!(
            fact.fact_id().map(|id| id.to_string()),
            example.fact_id,
            "{tag}"
        );
        let key: ItemKey = fact.item().key().clone();
        assert_eq!(fact.trace_id(), ids::trace_id(&key));
        seen.insert(tag);
    }
    let all: BTreeSet<&str> = FactKind::ALL.iter().map(|k| k.tag()).collect();
    assert_eq!(seen, all, "one example per kind");
}

#[test]
fn fixture_facts_round_trip() {
    for example in fixture().facts {
        let fact: Fact = serde_json::from_value(example.fact.clone()).unwrap();
        let again: Fact = serde_json::from_value(serde_json::to_value(&fact).unwrap()).unwrap();
        assert_eq!(again, fact);
        assert_eq!(again.kind(), fact.kind());
    }
}

/// The first fixture fact of the kind tagged `tag`, as JSON.
fn example(tag: &str) -> Value {
    fixture()
        .facts
        .into_iter()
        .map(|example| example.fact)
        .find(|fact| fact["kind"] == tag)
        .unwrap_or_else(|| panic!("no example of {tag}"))
}

/// The path `refusal` names for `fact`, which must not deserialise.
fn refused_at(fact: &Value) -> String {
    assert!(
        serde_json::from_value::<Fact>(fact.clone()).is_err(),
        "{fact}"
    );
    let refusal = refusal(fact).unwrap_or_else(|| panic!("no refusal for {fact}"));
    assert!(!refusal.detail.is_empty());
    refusal.path
}

#[test]
fn refusal_is_none_for_every_fixture_fact() {
    for example in fixture().facts {
        assert_eq!(refusal(&example.fact), None, "{}", example.fact["kind"]);
    }
}

#[test]
fn refusal_names_each_member() {
    assert_eq!(refused_at(&json!([1, 2])), "$");
    assert_eq!(refused_at(&json!("stage_run")), "$");

    let log = example("stage_run_started");
    let mut no_kind = log.clone();
    no_kind.as_object_mut().unwrap().remove("kind");
    assert_eq!(refused_at(&no_kind), "kind");
    let mut number_kind = log.clone();
    number_kind["kind"] = json!(7);
    assert_eq!(refused_at(&number_kind), "kind");
    let mut unknown_kind = log.clone();
    unknown_kind["kind"] = json!("deploy");
    assert_eq!(refused_at(&unknown_kind), "kind");

    let mut item = log.clone();
    item["item"]["mintswarm.item.number"] = json!("412");
    assert_eq!(refused_at(&item), "item");
    let mut time = log.clone();
    time["time"] = json!("yesterday");
    assert_eq!(refused_at(&time), "time");
    let mut attributes = log.clone();
    attributes["attributes"]["mintswarm.stage"] = json!("deploy");
    assert_eq!(refused_at(&attributes), "attributes");
    let mut extra = log.clone();
    extra["extra"] = json!(1);
    assert_eq!(refused_at(&extra), "extra");
    let mut no_item = log;
    no_item.as_object_mut().unwrap().remove("item");
    assert_eq!(refused_at(&no_item), "item");

    let mut span = example("stage_run");
    let good = span["links"][0].clone();
    let mut bad = good.clone();
    bad["mintswarm.link.kind"] = json!("sideways");
    span["links"] = json!([good, bad]);
    assert_eq!(refused_at(&span), "links[1]");
    span["links"] = json!({});
    assert_eq!(refused_at(&span), "links");

    let mut root = example("item_root");
    root["start"] = json!(-1);
    assert_eq!(refused_at(&root), "start");
}

#[test]
fn refusal_names_concerns_for_a_span_the_kind_cannot_attach_to() {
    let mut started = example("stage_run_started");
    started["concerns"] = json!({ "span": "turn", "local": ["a2d27391a4fc291f", "msg_01ABC"] });
    assert_eq!(refused_at(&started), "concerns");

    let mut picked_up = example("picked_up");
    picked_up["concerns"] = json!({ "span": "stage_run", "local": ["agent-a1b2"] });
    assert_eq!(refused_at(&picked_up), "concerns");
}

#[test]
fn refusal_names_concerns_absent_for_a_span_only_kind() {
    let kind = FactKind::ALL
        .iter()
        .find(|kind| {
            kind.otlp().signal == mintswarm_domain::facts::Signal::Log
                && !kind
                    .otlp()
                    .attaches_to
                    .contains(&mintswarm_domain::facts::Attachment::Root)
        })
        .unwrap();
    let mut fact = example(kind.tag());
    fact.as_object_mut().unwrap().remove("concerns");
    assert_eq!(refused_at(&fact), "concerns");
}

#[test]
fn refusal_names_item_for_an_operational_fact_without_one() {
    for tag in ["dispatch", "error", "retry", "rate_limited"] {
        let mut fact = example(tag);
        fact.as_object_mut().unwrap().remove("item");
        assert_eq!(refused_at(&fact), "item", "{tag}");
    }
}
