//! Facts for the metrics tests, built from JSON through serde.

use mintswarm_domain::facts::Fact;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_rules::metrics::{By, Ledger, Report, Row, Window, fold, report};
use serde_json::{Value, json};

/// The key of item `number`.
pub fn key(number: u64) -> String {
    format!("github.com/mintswarm/mintswarm#{number}")
}

/// The Unix nanoseconds of `YYYY-MM-DDTHH:MM:SSZ`.
pub fn at(text: &str) -> u64 {
    parse_utc_seconds(text).unwrap() * 1_000_000_000
}

/// The item attributes of item `number`.
pub fn item(number: u64) -> Value {
    json!({
        "mintswarm.item.tracker": "github.com",
        "mintswarm.item.repository": "mintswarm/mintswarm",
        "mintswarm.item.number": number,
        "mintswarm.item.kind": "implementation",
        "mintswarm.item.components": ["domain"],
    })
}

/// `value` with its item made of `kind`: `design`, `plan` or `implementation`.
pub fn of_kind(mut value: Value, kind: &str) -> Value {
    value["item"]["mintswarm.item.kind"] = json!(kind);
    value
}

/// Provenance attributes of `kind`, live or reconstructed.
pub fn provenance(kind: &str) -> Value {
    let source = if kind == "live" {
        "session"
    } else {
        "transcript"
    };
    json!({ "mintswarm.provenance": kind, "mintswarm.provenance.source": source })
}

/// `attributes` with the provenance of `kind` merged in.
fn with(kind: &str, attributes: Value) -> Value {
    let mut all = provenance(kind);
    for (k, v) in attributes.as_object().unwrap() {
        all[k] = v.clone();
    }
    all
}

/// A fact from its JSON.
pub fn fact(value: Value) -> Fact {
    serde_json::from_value(value).unwrap()
}

/// A live stage run of `stage` on item `number`, id `id`, ending at `end`, with 100 input, 40
/// cache read, 10 cache write and 5 output tokens.
pub fn stage_run(number: u64, stage: &str, id: &str, end: &str) -> Value {
    let end = at(end);
    json!({
        "kind": "stage_run",
        "item": item(number),
        "start": end - 60_000_000_000,
        "end": end,
        "concerns": { "local": [id] },
        "attributes": with("live", json!({
            "mintswarm.stage": stage,
            "mintswarm.harness": "claude",
            "mintswarm.round": 1,
            "mintswarm.run.id": id,
            "mintswarm.trigger": "pipeline",
            "gen_ai.provider.name": "anthropic",
            "gen_ai.request.model": "claude-opus-4",
            "gen_ai.usage.input_tokens": 100,
            "gen_ai.usage.output_tokens": 5,
            "gen_ai.usage.cache_read.input_tokens": 40,
            "gen_ai.usage.cache_creation.input_tokens": 10,
            "gen_ai.operation.name": "invoke_agent",
            "gen_ai.agent.name": format!("msw-{stage}"),
            "mintswarm.outcome.status": "complete",
        })),
    })
}

/// A review run with the four findings counts given.
pub fn review(number: u64, id: &str, end: &str, findings: [u32; 4]) -> Value {
    let mut run = stage_run(number, "review", id, end);
    for (severity, count) in ["blocker", "major", "minor", "nit"].iter().zip(findings) {
        run["attributes"][format!("mintswarm.result.findings.{severity}")] = json!(count);
    }
    run
}

/// A live tool call on item `number` of run `run`, ending at `end`, with activity source
/// `source`.
pub fn tool_call(number: u64, run: &str, call: &str, end: &str, source: &str) -> Value {
    let end = at(end);
    json!({
        "kind": "tool_call",
        "item": item(number),
        "start": end - 1_000_000_000,
        "end": end,
        "concerns": {
            "local": [run, call],
            "parent": { "span": "stage_run", "local": [run] },
        },
        "attributes": with("live", json!({
            "gen_ai.operation.name": "execute_tool",
            "gen_ai.tool.name": "Bash",
            "gen_ai.tool.call.id": call,
            "mintswarm.activity": "reading",
            "mintswarm.activity.source": source,
        })),
    })
}

/// A live root of item `number` with `outcome`, created a day before `end`, ending at `end`,
/// and a parent link when given.
pub fn root(number: u64, outcome: &str, end: &str, parent: Option<u64>) -> Value {
    let end = at(end);
    let mut root = json!({
        "kind": "item_root",
        "item": item(number),
        "start": end - 86_400_000_000_000,
        "end": end,
        "attributes": with("live", json!({ "mintswarm.item.outcome": outcome })),
    });
    if let Some(parent) = parent {
        root["links"] = json!([{
            "mintswarm.link.kind": "parent",
            "target": { "item": key(parent) },
        }]);
    }
    root
}

/// A live `decision_taken` of `kind` and `verdict` on run `run` of item `number`, at `time`.
pub fn decision(number: u64, run: &str, kind: &str, verdict: &str, time: &str) -> Value {
    json!({
        "kind": "decision_taken",
        "item": item(number),
        "time": at(time),
        "concerns": { "span": "stage_run", "local": [run] },
        "attributes": with("live", json!({
            "mintswarm.actor.kind": "human",
            "mintswarm.actor.id": "zmij",
            "mintswarm.decision.kind": kind,
            "mintswarm.decision.required": true,
            "mintswarm.decision.where": "session",
            "mintswarm.decision.verdict": verdict,
        })),
    })
}

/// `decision`, a `decision_taken`, by an actor of `actor`, `required` or not, with the
/// `extra` attributes merged in.
pub fn decided_by(mut value: Value, actor: &str, required: bool, extra: Value) -> Value {
    value["attributes"]["mintswarm.actor.kind"] = json!(actor);
    value["attributes"]["mintswarm.decision.required"] = json!(required);
    for (k, v) in extra.as_object().unwrap() {
        value["attributes"][k] = v.clone();
    }
    value
}

/// `run` with the stage result's `questions`, `must_decide` and `assumptions` counts.
pub fn asking(mut run: Value, questions: u32, must_decide: u32, assumptions: u32) -> Value {
    run["attributes"]["mintswarm.result.questions"] = json!(questions);
    run["attributes"]["mintswarm.result.must_decide"] = json!(must_decide);
    run["attributes"]["mintswarm.result.assumptions"] = json!(assumptions);
    run
}

/// `run` spanning `start` to `end`, queued at `queued` when given.
pub fn spanning(mut run: Value, start: &str, end: &str, queued: Option<&str>) -> Value {
    run["start"] = json!(at(start));
    run["end"] = json!(at(end));
    if let Some(queued) = queued {
        run["attributes"]["mintswarm.run.queued_at"] = json!(at(queued));
    }
    run
}

/// A live `picked_up` of item `number` at `time`.
pub fn picked_up(number: u64, time: &str) -> Value {
    json!({
        "kind": "picked_up",
        "item": item(number),
        "time": at(time),
        "attributes": provenance("live"),
    })
}

/// A live `link_changed` from item `number` of `kind` to item `target`, `op` added or removed,
/// at `time`.
pub fn link(number: u64, kind: &str, target: u64, op: &str, time: &str) -> Value {
    json!({
        "kind": "link_changed",
        "item": item(number),
        "time": at(time),
        "attributes": with("live", json!({
            "mintswarm.link.kind": kind,
            "mintswarm.link.target": key(target),
            "mintswarm.link.op": op,
        })),
    })
}

/// A live `wait` span of `kind` on item `number`, id `id`, from `start` to `end`.
pub fn wait(number: u64, id: &str, kind: &str, start: &str, end: &str) -> Value {
    json!({
        "kind": "wait",
        "item": item(number),
        "start": at(start),
        "end": at(end),
        "concerns": { "local": [id] },
        "attributes": with("live", json!({ "mintswarm.wait.kind": kind })),
    })
}

/// A live `confidence_scored` of `judge` on run `run` of item `number` at `time`, with `value`
/// in `band` against `threshold` and the hard `triggers`.
pub fn scored(
    number: u64,
    run: &str,
    judge: &str,
    (value, band, threshold): (f64, &str, f64),
    triggers: &[&str],
    time: &str,
) -> Value {
    let mut fact = json!({
        "kind": "confidence_scored",
        "item": item(number),
        "time": at(time),
        "concerns": { "span": "stage_run", "local": [run] },
        "attributes": with("live", json!({
            "mintswarm.judge": judge,
            "mintswarm.confidence.value": value,
            "mintswarm.confidence.band": band,
            "mintswarm.confidence.threshold": threshold,
        })),
    });
    if !triggers.is_empty() {
        fact["attributes"]["mintswarm.confidence.hard_triggers"] = json!(triggers);
    }
    fact
}

/// The fact id of `value`, a log, as a decision's `confidence_fact` names it.
pub fn fact_id(value: &Value) -> String {
    fact(value.clone()).fact_id().unwrap().to_string()
}

/// A live steer on item `number`'s root at `time`.
pub fn intervention(number: u64, time: &str) -> Value {
    json!({
        "kind": "intervention",
        "item": item(number),
        "time": at(time),
        "attributes": with("live", json!({
            "mintswarm.actor.kind": "human",
            "mintswarm.intervention.kind": "steer",
        })),
    })
}

/// A live `pr_merged` of PR `pr` on item `number` at `time`.
pub fn pr_merged(number: u64, pr: u64, time: &str) -> Value {
    json!({
        "kind": "pr_merged",
        "item": item(number),
        "time": at(time),
        "attributes": with("live", json!({
            "mintswarm.pr.number": pr,
            "mintswarm.pr.authored_by": "factory",
        })),
    })
}

/// A live `pr_merged` like [`pr_merged`], authored by `author`, `factory` or `human`.
pub fn pr_merged_by(number: u64, pr: u64, time: &str, author: &str) -> Value {
    let mut value = pr_merged(number, pr, time);
    value["attributes"]["mintswarm.pr.authored_by"] = json!(author);
    value
}

/// A live `pr_reverted` of item `number`'s PR at `time`.
pub fn pr_reverted(number: u64, time: &str) -> Value {
    json!({
        "kind": "pr_reverted",
        "item": item(number),
        "time": at(time),
        "attributes": with("live", json!({
            "mintswarm.pr.number": number + 1000,
            "mintswarm.pr.authored_by": "factory",
            "mintswarm.revert.pr": number + 2000,
        })),
    })
}

/// A live `regression_linked` on item `number`, naming item `of`, at `time`.
pub fn regression(number: u64, of: u64, time: &str) -> Value {
    json!({
        "kind": "regression_linked",
        "item": item(number),
        "time": at(time),
        "attributes": with("live", json!({ "mintswarm.regression.of": key(of) })),
    })
}

/// `value` with its provenance made `kind`, from `source`, with `gaps` when given.
pub fn as_provenance(mut value: Value, kind: &str, gaps: &[&str]) -> Value {
    for (k, v) in provenance(kind).as_object().unwrap() {
        value["attributes"][k] = v.clone();
    }
    if !gaps.is_empty() {
        value["attributes"]["mintswarm.provenance.gaps"] = json!(gaps);
    }
    value
}

/// The ledger of `values`, in write order.
pub fn ledger(values: Vec<Value>) -> Ledger {
    fold(values.into_iter().map(fact))
}

/// The window December 2026.
pub fn december() -> Window {
    "2026-12-01..2027-01-01".parse().unwrap()
}

/// The report of `values` over December 2026, by `by`.
pub fn report_of(values: Vec<Value>, by: By) -> Report {
    report(&ledger(values), &december(), by)
}

/// The rows of `report` named `figure`.
pub fn rows<'a>(report: &'a Report, figure: &str) -> Vec<&'a Row> {
    report.rows.iter().filter(|r| r.figure == figure).collect()
}

/// `root` created at `start` instead.
pub fn created(mut root: Value, start: &str) -> Value {
    root["start"] = json!(at(start));
    root
}

/// The one row of `report` named `figure` in group `group`.
pub fn row<'a>(report: &'a Report, group: &str, figure: &str) -> &'a Row {
    let found: Vec<_> = rows(report, figure)
        .into_iter()
        .filter(|r| r.group.to_string() == group)
        .collect();
    assert_eq!(found.len(), 1, "{group} {figure}");
    found[0]
}
