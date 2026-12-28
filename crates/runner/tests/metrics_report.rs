//! `mintswarm-runner tool metrics report` over the fixture journal under
//! `tests/fixtures/metrics/journal/`, against the committed outputs under
//! `tests/fixtures/metrics/expected/`, at the fixed report time 2026-12-10T00:00:00Z.
//!
//! The journal's facts are built here and encoded with the OTLP codec, so the day files are the
//! codec's lines. With `MSW_METRICS_BLESS=1` the test writes the day files and the expected
//! outputs; without it, it compares both byte for byte.
//!
//! The journal holds a landed item with runs of several stages, a live and a reconstructed copy
//! of one review run and of one PR merge, a duplicate written in a later day file, a rootless
//! item, a child whose parent has no root, tool calls of every activity source, a round-cap
//! decision, a regression link, a reconstructed revert and a run that ended before the window.
//!
//! For the autonomy, confidence and time figures it also holds:
//! - decisions by a judge, a rule (discretionary), a delegated actor and a human;
//! - a question round with answer counts, and runs with questions and assumptions, one with
//!   assumptions only;
//! - plan and landing approvals with assumption counts, linked by `confidence_fact` to scores
//!   with hard triggers, and a decomposition approval linked to a decomposition score with
//!   one, so each judge has a trigger row and a pair row;
//! - an unlinked score paired by the item's next decision, and a revert after a paired one;
//! - a steer `intervention`;
//! - `picked_up` facts, `blocked_by` and `sub_issue` links, one link later removed;
//! - `human` and `blocked` waits, and runs with and without `queued_at`;
//! - a design item with a `decomposed` root, its sub-issues merged, one blocked by the other,
//!   and one of their PRs authored by a human.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::Fact;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_proto::otlp::{Origin, encode_line};
use mintswarm_runner::journal::JournalError;
use mintswarm_runner::tool::metrics;
use serde_json::{Value, json};
use tempfile::TempDir;

/// The window every run reports.
const WINDOW: &str = "2026-11-30..2026-12-10";

/// The fixture directory.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/metrics")
}

/// Whether this run writes the fixtures instead of comparing them.
fn blessing() -> bool {
    std::env::var_os("MSW_METRICS_BLESS").is_some_and(|v| v == "1")
}

/// The Unix nanoseconds of `YYYY-MM-DDTHH:MM:SSZ`.
fn at(text: &str) -> u64 {
    parse_utc_seconds(text).unwrap() * 1_000_000_000
}

/// The design item; every other item is an implementation item.
const DESIGN: u64 = 110;

/// The kind of item `number`.
fn item_kind(number: u64) -> &'static str {
    if number == DESIGN {
        "design"
    } else {
        "implementation"
    }
}

/// The item attributes of item `number` of `kind`.
fn item(number: u64, kind: &str) -> Value {
    json!({
        "mintswarm.item.tracker": "github.com",
        "mintswarm.item.repository": "mintswarm/mintswarm",
        "mintswarm.item.number": number,
        "mintswarm.item.kind": kind,
        "mintswarm.item.components": ["runner"],
    })
}

/// `attributes` with live provenance, or reconstructed from transcripts with `gaps`.
fn attributes(live: bool, gaps: &[&str], own: Value) -> Value {
    let mut all = if live {
        json!({ "mintswarm.provenance": "live", "mintswarm.provenance.source": "session" })
    } else {
        json!({ "mintswarm.provenance": "reconstructed", "mintswarm.provenance.source": "transcript" })
    };
    if !gaps.is_empty() {
        all["mintswarm.provenance.gaps"] = json!(gaps);
    }
    for (k, v) in own.as_object().unwrap() {
        all[k] = v.clone();
    }
    all
}

/// A live stage run of `stage` on item `number`, id `id`, ending at `end`, with `output`
/// output tokens and `extra` attributes.
fn run(number: u64, stage: &str, id: &str, end: &str, output: u64, extra: Value) -> Value {
    let end = at(end);
    let mut own = json!({
        "mintswarm.stage": stage,
        "mintswarm.harness": "claude",
        "mintswarm.round": 1,
        "mintswarm.run.id": id,
        "mintswarm.trigger": "pipeline",
        "gen_ai.provider.name": "anthropic",
        "gen_ai.request.model": "claude-opus-4",
        "gen_ai.usage.input_tokens": 1200,
        "gen_ai.usage.output_tokens": output,
        "gen_ai.usage.cache_read.input_tokens": 900,
        "gen_ai.usage.cache_creation.input_tokens": 250,
        "gen_ai.operation.name": "invoke_agent",
        "gen_ai.agent.name": format!("msw-{stage}"),
        "mintswarm.outcome.status": "complete",
    });
    for (k, v) in extra.as_object().unwrap() {
        own[k] = v.clone();
    }
    json!({
        "kind": "stage_run",
        "item": item(number, item_kind(number)),
        "start": end - 600_000_000_000,
        "end": end,
        "concerns": { "local": [id] },
        "attributes": attributes(true, &[], own),
    })
}

/// A copy of `fact` with reconstructed provenance and `gaps`.
fn reconstructed(mut fact: Value, gaps: &[&str]) -> Value {
    let mut own = fact["attributes"].clone();
    for key in ["mintswarm.provenance", "mintswarm.provenance.source"] {
        own.as_object_mut().unwrap().remove(key);
    }
    fact["attributes"] = attributes(false, gaps, own);
    fact
}

fn findings(counts: [u32; 4]) -> Value {
    json!({
        "mintswarm.result.findings.blocker": counts[0],
        "mintswarm.result.findings.major": counts[1],
        "mintswarm.result.findings.minor": counts[2],
        "mintswarm.result.findings.nit": counts[3],
    })
}

fn tool_call(number: u64, run: &str, call: &str, end: &str, source: &str) -> Value {
    let end = at(end);
    json!({
        "kind": "tool_call",
        "item": item(number, item_kind(number)),
        "start": end - 2_000_000_000,
        "end": end,
        "concerns": { "local": [run, call], "parent": { "span": "stage_run", "local": [run] } },
        "attributes": attributes(true, &[], json!({
            "gen_ai.operation.name": "execute_tool",
            "gen_ai.tool.name": "Bash",
            "gen_ai.tool.call.id": call,
            "mintswarm.activity": "reading",
            "mintswarm.activity.source": source,
        })),
    })
}

fn root(number: u64, outcome: &str, end: &str, parent: Option<u64>) -> Value {
    let end = at(end);
    let mut root = json!({
        "kind": "item_root",
        "item": item(number, item_kind(number)),
        "start": end - 3 * 86_400_000_000_000,
        "end": end,
        "attributes": attributes(true, &[], json!({ "mintswarm.item.outcome": outcome })),
    });
    if let Some(parent) = parent {
        root["links"] = json!([{
            "mintswarm.link.kind": "parent",
            "target": { "item": key(parent) },
        }]);
    }
    root
}

fn log(kind: &str, number: u64, time: &str, concerns: Option<&str>, own: Value) -> Value {
    let mut log = json!({
        "kind": kind,
        "item": item(number, item_kind(number)),
        "time": at(time),
        "attributes": attributes(true, &[], own),
    });
    if let Some(run) = concerns {
        log["concerns"] = json!({ "span": "stage_run", "local": [run] });
    }
    log
}

fn pr(number: u64) -> Value {
    json!({ "mintswarm.pr.number": number, "mintswarm.pr.authored_by": "factory" })
}

/// The key of item `number`.
fn key(number: u64) -> String {
    format!("github.com/mintswarm/mintswarm#{number}")
}

/// A live `decision_taken` of `kind` and `verdict` on run `run` of item `number` at `time`, by
/// an actor of `actor`, `required` or not, with `extra` attributes.
fn decided(
    number: u64,
    run: &str,
    (kind, verdict): (&str, &str),
    time: &str,
    (actor, required): (&str, bool),
    extra: Value,
) -> Value {
    let mut own = json!({
        "mintswarm.actor.kind": actor,
        "mintswarm.decision.kind": kind,
        "mintswarm.decision.required": required,
        "mintswarm.decision.where": "session",
        "mintswarm.decision.verdict": verdict,
    });
    if actor == "human" {
        own["mintswarm.actor.id"] = json!("zmij");
    }
    for (k, v) in extra.as_object().unwrap() {
        own[k] = v.clone();
    }
    log("decision_taken", number, time, Some(run), own)
}

/// A live `confidence_scored` of `judge` on run `run` of item `number` at `time`, with
/// `value` in `band` against 0.8 and the hard `triggers`.
fn scored(
    number: u64,
    run: &str,
    judge: &str,
    (value, band): (f64, &str),
    triggers: &[&str],
    time: &str,
) -> Value {
    let mut own = json!({
        "mintswarm.judge": judge,
        "mintswarm.confidence.value": value,
        "mintswarm.confidence.band": band,
        "mintswarm.confidence.threshold": 0.8,
    });
    if !triggers.is_empty() {
        own["mintswarm.confidence.hard_triggers"] = json!(triggers);
    }
    log("confidence_scored", number, time, Some(run), own)
}

/// The fact id of the log `value`.
fn fact_id(value: &Value) -> String {
    let fact: Fact = serde_json::from_value(value.clone()).unwrap();
    fact.fact_id().unwrap().to_string()
}

/// A live `link_changed` from item `number` of `kind` to item `target`, `op` added or removed.
fn link(number: u64, kind: &str, target: u64, op: &str, time: &str) -> Value {
    log(
        "link_changed",
        number,
        time,
        None,
        json!({
            "mintswarm.link.kind": kind,
            "mintswarm.link.target": key(target),
            "mintswarm.link.op": op,
        }),
    )
}

/// A live `picked_up` of item `number` at `time`.
fn picked_up(number: u64, time: &str) -> Value {
    log("picked_up", number, time, None, json!({}))
}

/// A live `wait` span of `kind` on item `number`, id `id`, from `start` to `end`.
fn wait(number: u64, id: &str, wait_kind: &str, start: &str, end: &str) -> Value {
    json!({
        "kind": "wait",
        "item": item(number, item_kind(number)),
        "start": at(start),
        "end": at(end),
        "concerns": { "local": [id] },
        "attributes": attributes(true, &[], json!({ "mintswarm.wait.kind": wait_kind })),
    })
}

/// The stage result's `questions`, `must_decide` and `assumptions` counts.
fn asked(questions: u32, must_decide: u32, assumptions: u32) -> Value {
    json!({
        "mintswarm.result.questions": questions,
        "mintswarm.result.must_decide": must_decide,
        "mintswarm.result.assumptions": assumptions,
    })
}

/// `a` with the members of `b` added.
fn and(mut a: Value, b: Value) -> Value {
    for (k, v) in b.as_object().unwrap() {
        a[k] = v.clone();
    }
    a
}

/// A run's `queued_at`.
fn queued(time: &str) -> Value {
    json!({ "mintswarm.run.queued_at": at(time) })
}

/// The journal: each day file's facts, in write order.
fn journal() -> Vec<(&'static str, Vec<Value>)> {
    let review = run(
        101,
        "review",
        "r1",
        "2026-11-30T16:00:00Z",
        40,
        findings([0, 1, 0, 2]),
    );
    let mut rebuilt_review = reconstructed(review.clone(), &["start_unrecorded"]);
    rebuilt_review["attributes"]["gen_ai.usage.output_tokens"] = json!(70);
    let merged = log("pr_merged", 101, "2026-12-01T12:30:00Z", None, pr(501));
    let rootless = run(102, "plan", "p2", "2026-12-01T15:00:00Z", 30, json!({}));
    let mut rootless_again = rootless.clone();
    rootless_again["attributes"]["gen_ai.usage.output_tokens"] = json!(35);
    let mut address = run(101, "address", "a1", "2026-12-01T09:00:00Z", 60, json!({}));
    address["attributes"]["mintswarm.trigger"] = json!("factory");
    let mut revert = log("pr_reverted", 101, "2026-12-08T09:00:00Z", None, pr(501));
    revert["attributes"]["mintswarm.revert.pr"] = json!(530);
    let plan_score = scored(
        101,
        "p1",
        "plan",
        (0.85, "likely-safe"),
        &[],
        "2026-11-30T10:05:00Z",
    );
    let landing_score = scored(
        101,
        "r2",
        "landing",
        (0.9, "safe"),
        &["weakens_safeguard"],
        "2026-12-01T12:05:00Z",
    );
    let decomposition_score = scored(
        DESIGN,
        "d10",
        "decomposition",
        (0.7, "needs-review"),
        &["wide_footprint"],
        "2026-12-02T10:05:00Z",
    );
    let human_merge = {
        let mut merge = log("pr_merged", 112, "2026-12-04T12:00:00Z", None, pr(512));
        merge["attributes"]["mintswarm.pr.authored_by"] = json!("human");
        merge
    };
    let steer = log(
        "intervention",
        108,
        "2026-12-05T10:30:00Z",
        Some("i8"),
        json!({
            "mintswarm.actor.kind": "human",
            "mintswarm.actor.id": "zmij",
            "mintswarm.intervention.kind": "steer",
            "mintswarm.steer.kind": "pr-comment",
            "mintswarm.steer.via": "marker",
        }),
    );
    vec![
        (
            "2026-11-30",
            vec![
                run(106, "plan", "p6", "2026-11-29T23:00:00Z", 10, json!({})),
                run(
                    101,
                    "plan",
                    "p1",
                    "2026-11-30T10:00:00Z",
                    20,
                    asked(3, 1, 1),
                ),
                run(
                    101,
                    "implement",
                    "i1",
                    "2026-11-30T14:00:00Z",
                    80,
                    json!({}),
                ),
                tool_call(101, "i1", "c1", "2026-11-30T13:00:00Z", "default"),
                tool_call(101, "i1", "c2", "2026-11-30T13:10:00Z", "project"),
                tool_call(101, "i1", "c3", "2026-11-30T13:20:00Z", "none"),
                tool_call(101, "i1", "c4", "2026-11-30T13:30:00Z", "unparsed"),
                rebuilt_review,
                reconstructed(merged.clone(), &[]),
                link(101, "blocked_by", 106, "added", "2026-11-28T14:00:00Z"),
                link(101, "blocked_by", 106, "removed", "2026-11-29T01:00:00Z"),
                wait(
                    101,
                    "w1",
                    "blocked",
                    "2026-11-28T13:00:00Z",
                    "2026-11-30T00:00:00Z",
                ),
                picked_up(101, "2026-11-30T09:00:00Z"),
                decided(
                    101,
                    "p1",
                    ("plan_approval", "approved"),
                    "2026-11-30T10:30:00Z",
                    ("human", true),
                    json!({
                        "mintswarm.decision.confidence_fact": fact_id(&plan_score),
                        "mintswarm.decision.assumptions.confirmed": 2,
                        "mintswarm.decision.assumptions.overruled": 1,
                        "mintswarm.decision.assumptions.silent": 0,
                    }),
                ),
                plan_score,
                wait(
                    101,
                    "w2",
                    "human",
                    "2026-11-30T14:00:00Z",
                    "2026-11-30T15:00:00Z",
                ),
                decided(
                    101,
                    "i1",
                    ("question_round", "answered"),
                    "2026-11-30T14:30:00Z",
                    ("human", true),
                    json!({
                        "mintswarm.decision.answers.recommended": 2,
                        "mintswarm.decision.answers.other_option": 1,
                        "mintswarm.decision.answers.free_text": 0,
                        "mintswarm.decision.must_decide": 1,
                    }),
                ),
            ],
        ),
        (
            "2026-12-01",
            vec![
                review,
                address,
                run(
                    101,
                    "review",
                    "r2",
                    "2026-12-01T12:00:00Z",
                    25,
                    findings([0, 0, 0, 0]),
                ),
                merged,
                root(101, "merged", "2026-12-01T13:00:00Z", None),
                rootless,
                run(
                    103,
                    "decompose",
                    "d3",
                    "2026-12-01T16:00:00Z",
                    15,
                    json!({}),
                ),
                run(
                    104,
                    "implement",
                    "i4",
                    "2026-12-01T17:00:00Z",
                    50,
                    json!({}),
                ),
                root(104, "merged", "2026-12-01T19:00:00Z", Some(103)),
                log(
                    "decision_taken",
                    104,
                    "2026-12-01T18:00:00Z",
                    Some("i4"),
                    json!({
                        "mintswarm.actor.kind": "human",
                        "mintswarm.actor.id": "zmij",
                        "mintswarm.decision.kind": "round_cap",
                        "mintswarm.decision.required": true,
                        "mintswarm.decision.where": "session",
                        "mintswarm.decision.verdict": "continue",
                    }),
                ),
                decided(
                    101,
                    "r2",
                    ("landing_approval", "approved"),
                    "2026-12-01T12:20:00Z",
                    ("human", true),
                    json!({
                        "mintswarm.decision.confidence_fact": fact_id(&landing_score),
                        "mintswarm.decision.assumptions.confirmed": 1,
                        "mintswarm.decision.assumptions.overruled": 0,
                        "mintswarm.decision.assumptions.silent": 1,
                    }),
                ),
                landing_score,
                picked_up(DESIGN, "2026-12-02T08:00:00Z"),
                run(
                    DESIGN,
                    "decompose",
                    "d10",
                    "2026-12-02T10:00:00Z",
                    45,
                    and(asked(1, 1, 0), queued("2026-12-02T09:00:00Z")),
                ),
                decided(
                    DESIGN,
                    "d10",
                    ("decomposition_approval", "approved"),
                    "2026-12-02T11:00:00Z",
                    ("human", true),
                    json!({
                        "mintswarm.decision.confidence_fact": fact_id(&decomposition_score),
                    }),
                ),
                decomposition_score,
                root(DESIGN, "decomposed", "2026-12-02T11:00:00Z", None),
                link(DESIGN, "sub_issue", 111, "added", "2026-12-02T11:00:00Z"),
                link(DESIGN, "sub_issue", 112, "added", "2026-12-02T11:00:00Z"),
                link(DESIGN, "sub_issue", 113, "added", "2026-12-02T11:00:00Z"),
                link(DESIGN, "sub_issue", 113, "removed", "2026-12-02T12:00:00Z"),
                link(112, "blocked_by", 111, "added", "2026-12-02T12:00:00Z"),
                run(
                    107,
                    "plan",
                    "p7",
                    "2026-12-02T15:00:00Z",
                    25,
                    and(asked(2, 0, 2), queued("2026-12-02T14:30:00Z")),
                ),
                scored(
                    107,
                    "p7",
                    "plan",
                    (0.95, "safe"),
                    &["new_dependency"],
                    "2026-12-02T15:05:00Z",
                ),
                decided(
                    107,
                    "p7",
                    ("plan_approval", "approved"),
                    "2026-12-02T16:00:00Z",
                    ("judge", true),
                    json!({}),
                ),
                picked_up(111, "2026-12-02T12:00:00Z"),
                run(
                    111,
                    "implement",
                    "i11",
                    "2026-12-03T10:00:00Z",
                    55,
                    queued("2026-12-03T09:00:00Z"),
                ),
                log("pr_merged", 111, "2026-12-03T12:00:00Z", None, pr(511)),
                root(111, "merged", "2026-12-03T12:00:00Z", Some(DESIGN)),
                picked_up(112, "2026-12-03T13:00:00Z"),
                run(
                    112,
                    "implement",
                    "i12",
                    "2026-12-04T10:00:00Z",
                    65,
                    queued("2026-12-04T08:00:00Z"),
                ),
                human_merge,
                root(112, "merged", "2026-12-04T12:00:00Z", Some(DESIGN)),
                picked_up(108, "2026-12-05T08:00:00Z"),
                run(
                    108,
                    "implement",
                    "i8",
                    "2026-12-05T10:00:00Z",
                    35,
                    queued("2026-12-05T09:00:00Z"),
                ),
                steer,
                decided(
                    108,
                    "i8",
                    ("landing_approval", "approved"),
                    "2026-12-05T11:00:00Z",
                    ("delegated", true),
                    json!({}),
                ),
                decided(
                    108,
                    "i8",
                    ("landing_approval", "approved"),
                    "2026-12-05T11:05:00Z",
                    ("rule", false),
                    json!({ "mintswarm.decision.url": "https://github.com/mintswarm/mintswarm/pull/508" }),
                ),
                log("pr_merged", 108, "2026-12-05T12:00:00Z", None, pr(508)),
                root(108, "merged", "2026-12-05T12:00:00Z", None),
            ],
        ),
        (
            "2026-12-08",
            vec![
                rootless_again,
                run(
                    102,
                    "implement",
                    "i2",
                    "2026-12-08T10:00:00Z",
                    90,
                    json!({}),
                ),
                log(
                    "regression_linked",
                    105,
                    "2026-12-08T11:00:00Z",
                    None,
                    json!({ "mintswarm.regression.of": "github.com/mintswarm/mintswarm#101" }),
                ),
                reconstructed(revert, &["revert_commit_only"]),
            ],
        ),
    ]
}

/// The origin every fixture line is written by.
fn origin() -> Origin {
    Origin {
        service_name: "mintswarm-session".to_owned(),
        service_version: "0.1.0".to_owned(),
        instance_id: "00000000-0000-4000-8000-000000000001".to_owned(),
        host_name: "host.example".to_owned(),
    }
}

/// Writes `text` to `path` when blessing, else checks they are equal.
fn check(path: &Path, text: &str) {
    if blessing() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    } else {
        let committed = fs::read_to_string(path).unwrap();
        assert!(committed == text, "{} differs:\n{text}", path.display());
    }
}

/// Every file of `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<OsString, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

/// The fixed report time.
fn clock() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(parse_utc_seconds("2026-12-10T00:00:00Z").unwrap())
}

/// The tool's stdout, stderr and exit code for `args` after `tool metrics`, in `cwd`, with the
/// default journal `default`.
fn report(
    cwd: &Path,
    args: &[&str],
    default: Result<PathBuf, JournalError>,
) -> (String, String, u8) {
    let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let outcome = metrics::run(&argv, cwd, default, clock, &mut out, &mut err);
    (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
        mintswarm_rules::exit::code(&outcome),
    )
}

/// The (group, stage, figure) of each row of a csv, jsonl or md report.
fn keys(format: &str, text: &str) -> BTreeSet<(String, String, String)> {
    let cells: Vec<Vec<String>> = match format {
        "csv" => text
            .lines()
            .skip(1)
            .map(|l| l.split(',').map(str::to_owned).collect())
            .collect(),
        "jsonl" => text
            .lines()
            .map(|l| {
                let row: Value = serde_json::from_str(l).unwrap();
                ["group", "status", "stage", "figure"]
                    .map(|k| row[k].as_str().unwrap().to_owned())
                    .to_vec()
            })
            .collect(),
        _ => text
            .lines()
            .filter(|l| l.starts_with("| github.com"))
            .map(|l| {
                l.trim_matches('|')
                    .split('|')
                    .map(|c| c.trim().to_owned())
                    .collect()
            })
            .collect(),
    };
    cells
        .into_iter()
        .map(|c| (c[0].clone(), c[2].clone(), c[3].clone()))
        .collect()
}

#[test]
fn the_fixture_journal_reports_as_committed() {
    let dir = fixtures().join("journal");
    for (day, values) in journal() {
        let lines: String = values
            .into_iter()
            .map(|value| {
                let fact: Fact = serde_json::from_value(value).unwrap();
                encode_line(&fact, &origin()).unwrap() + "\n"
            })
            .collect();
        check(&dir.join(format!("{day}.jsonl")), &lines);
    }
    let before = snapshot(&dir);
    // gate-inputs: crates/runner/tests/fixtures/metrics/**
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let journal = "tests/fixtures/metrics/journal";
    let mut items = Vec::new();
    for (by, format) in [
        ("item", "md"),
        ("item", "jsonl"),
        ("item", "csv"),
        ("stage", "md"),
        ("week", "md"),
    ] {
        let args = [
            "report",
            "--window",
            WINDOW,
            "--by",
            by,
            "--format",
            format,
            "--journal",
            journal,
        ];
        let (out, err, code) = report(cwd, &args, Err(JournalError::NoDirectory));
        assert_eq!((code, err.as_str()), (0, ""), "{by} {format}");
        check(&fixtures().join(format!("expected/{by}.{format}")), &out);
        if by == "item" {
            items.push(keys(format, &out));
        }
    }
    assert!(!items[0].is_empty());
    assert_eq!(items[0], items[1], "md and jsonl");
    assert_eq!(items[0], items[2], "md and csv");
    assert_eq!(snapshot(&dir), before, "the journal is unchanged");
}

#[test]
fn every_figure_has_a_row_in_every_format() {
    // gate-inputs: crates/runner/tests/fixtures/metrics/**
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    for format in ["md", "jsonl", "csv"] {
        let args = [
            "report",
            "--window",
            WINDOW,
            "--by",
            "item",
            "--format",
            format,
            "--journal",
            "tests/fixtures/metrics/journal",
        ];
        let (out, err, code) = report(cwd, &args, Err(JournalError::NoDirectory));
        assert_eq!((code, err.as_str()), (0, ""), "{format}");
        let figures: BTreeSet<String> = keys(format, &out).into_iter().map(|k| k.2).collect();
        for definition in mintswarm_rules::metrics::DEFINITIONS {
            let name = definition.name();
            let found = if definition.per_name() {
                let prefix = format!("{name}_");
                figures.iter().any(|figure| figure.starts_with(&prefix))
            } else {
                figures.contains(&name)
            };
            assert!(found, "{name} has no row in {format}");
        }
    }
}

#[test]
fn the_default_journal_is_read_and_skipped_lines_are_reported() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join("journal");
    fs::create_dir_all(&dir).unwrap();
    let good = fs::read_to_string(fixtures().join("journal/2026-12-08.jsonl")).unwrap();
    fs::write(
        dir.join("2026-12-08.jsonl"),
        format!("not a fact\n{good}torn"),
    )
    .unwrap();
    let args = [
        "report", "--window", WINDOW, "--by", "stage", "--format", "csv",
    ];
    let (out, err, code) = report(home.path(), &args, Ok(dir.clone()));
    assert_eq!(code, 0);
    assert!(out.starts_with("group,status,stage,figure,"));
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 2, "{err}");
    assert!(
        lines
            .iter()
            .all(|l| l.starts_with("metrics report: skipped "))
    );
}

#[test]
fn unusable_arguments_exit_2_with_nothing_on_stdout() {
    let cwd = TempDir::new().unwrap();
    let missing = cwd.path().join("missing");
    for args in [
        &[][..],
        &["summary"],
        &["report", "--by", "item", "--format", "md"],
        &[
            "report", "--window", WINDOW, "--by", "month", "--format", "md",
        ],
        &[
            "report",
            "--window",
            "2026-12-10..2026-11-30",
            "--by",
            "item",
            "--format",
            "md",
        ],
        &[
            "report", "--window", WINDOW, "--by", "item", "--format", "xml",
        ],
        &[
            "report", "--window", WINDOW, "--by", "item", "--by", "week", "--format", "md",
        ],
        &[
            "report", "--window", WINDOW, "--by", "item", "--format", "md", "--sweep", "x",
        ],
        &["report", "--window", WINDOW, "--by", "--format", "md"],
        &[
            "report",
            "--window",
            "2026-01-01..2600-01-01",
            "--by",
            "stage",
            "--format",
            "md",
        ],
    ] {
        let (out, err, code) = report(cwd.path(), args, Ok(missing.clone()));
        assert_eq!(code, 2, "{args:?}");
        assert!(out.is_empty(), "{args:?}");
        assert_eq!(err.lines().count(), 1, "{args:?}: {err}");
        assert!(err.starts_with("metrics report: "), "{args:?}: {err}");
    }
    let args = [
        "report", "--window", WINDOW, "--by", "item", "--format", "md",
    ];
    let (out, _, code) = report(cwd.path(), &args, Err(JournalError::NoDirectory));
    assert_eq!((code, out.as_str()), (2, ""));
    let (out, _, code) = report(cwd.path(), &args, Ok(missing));
    assert_eq!(code, 0, "a missing journal reads as empty");
    assert!(out.starts_with("# Metrics report\n"));
}

#[test]
fn the_binary_refuses_a_worktree_and_prints_the_report() {
    let binary = env!("CARGO_BIN_EXE_mintswarm-runner");
    let cwd = TempDir::new().unwrap();
    let refused = Command::new(binary)
        .current_dir(cwd.path())
        .args(["tool", "metrics", "--worktree", ".", "report"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert!(refused.stdout.is_empty());
    let printed = Command::new(binary)
        .current_dir(cwd.path())
        .env("MINTSWARM_JOURNAL", fixtures().join("journal"))
        .args([
            "tool", "metrics", "report", "--window", WINDOW, "--by", "stage", "--format", "jsonl",
        ])
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(0), "{printed:?}");
    let text = String::from_utf8(printed.stdout).unwrap();
    assert!(
        text.lines()
            .all(|l| serde_json::from_str::<Value>(l).is_ok())
    );
    assert!(text.contains("\"figure\":\"tool_calls_unparsed\""));
}
