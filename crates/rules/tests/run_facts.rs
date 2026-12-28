//! `mintswarm_rules::run_facts` over `output::harvest`: the spans of one stage run, built from the
//! fixture transcripts under `tests/fixtures/run-facts/`.

#![cfg(test)]

use mintswarm_config::load_activity_rules;
use mintswarm_domain::facts::catalogue::{
    ActivitySource, Harness, OutcomeStatus, ProvenanceKind, ProvenanceSource, Run, RunOutcome,
    Stage, Tokens, Trigger,
};
use mintswarm_domain::facts::ids::{self, SpanKind};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanFact, SpanRef, kinds};
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::runner::v1::StageResult;
use mintswarm_rules::activity::Rules;
use mintswarm_rules::output::harvest::{Harvest, harvest};
use mintswarm_rules::output::read_record;
use mintswarm_rules::run_facts::{self, BuildError, RunInputs};
use serde_json::{Value, json};

const MULTI_BLOCK: &str = include_str!("fixtures/run-facts/multi-block.jsonl");
const PHASES: &str = include_str!("fixtures/run-facts/phases.jsonl");

const RUN_ID: &str = "a1b2c3d4e5f60718";

/// 2026-12-01T10:00:00Z in Unix nanoseconds.
const T0: u64 = 1_796_119_200_000_000_000;
const SECOND: u64 = 1_000_000_000;

fn rules() -> Rules {
    let defaults = load_activity_rules(
        "rules:\n  - { tool: Read, activity: reading }\n  - { command: cargo, args: [test], activity: testing }\n",
    )
    .unwrap();
    Rules::new(&defaults, &[])
}

fn item() -> Item {
    Item::new(
        "github.com/mintswarm/mintswarm#534".parse().unwrap(),
        IssueType::Implementation,
        vec!["runner".into()],
    )
}

fn outcome(status: &str, artefact: &str, kinds: &[&str]) -> StageResult {
    let questions: Vec<Value> = kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            json!({
                "id": format!("q{}", i + 1),
                "kind": kind,
                "question": "Which?",
                "why": "Because.",
                "shape": "open",
            })
        })
        .collect();
    let record = json!({
        "status": status,
        "artefact": artefact,
        "round": 2,
        "outputs": [],
        "questions": questions,
        "reason": if status == "failed" { "broke" } else { "" },
        "commit": null,
        "pr_title": null,
    });
    read_record(&record.to_string()).unwrap()
}

fn started(
    stage: Stage,
    round: u32,
    trigger: Trigger,
    time: u64,
) -> LogFact<kinds::StageRunStarted> {
    LogFact {
        item: item(),
        time,
        concerns: Some(SpanRef {
            span: SpanKind::StageRun,
            local: vec![RUN_ID.into()],
        }),
        attributes: kinds::StageRunStarted {
            provenance: mintswarm_domain::facts::catalogue::Provenance {
                kind: ProvenanceKind::Live,
                source: ProvenanceSource::Session,
                gaps: None,
            },
            run: Run {
                stage,
                harness: Harness::Claude,
                effort: Some("high".into()),
                round,
                id: RUN_ID.into(),
                trigger,
            },
        },
    }
}

fn inputs(rules: &Rules) -> RunInputs<'_> {
    RunInputs {
        run_id: RUN_ID.into(),
        started: None,
        fallback_item: Some(item()),
        agent_type: Some("msw-implement".into()),
        meta_model: Some("claude-opus-5-5".into()),
        outcome: Some(outcome("complete", "handoff", &[])),
        reconstructed: false,
        label: None,
        rules,
    }
}

fn build(transcript: &str, inputs: &RunInputs<'_>) -> Vec<Fact> {
    run_facts::build(&harvest(transcript), inputs).unwrap()
}

fn run_ref() -> SpanRef {
    SpanRef {
        span: SpanKind::StageRun,
        local: vec![RUN_ID.into()],
    }
}

fn run_hex() -> String {
    run_ref().span_id(item().key()).to_string()
}

fn stage_run(facts: &[Fact]) -> &SpanFact<kinds::StageRun> {
    let runs: Vec<_> = facts
        .iter()
        .filter_map(|f| match f {
            Fact::StageRun(run) => Some(run),
            _ => None,
        })
        .collect();
    assert_eq!(runs.len(), 1);
    runs[0]
}

fn turns(facts: &[Fact]) -> Vec<&SpanFact<kinds::Turn>> {
    facts
        .iter()
        .filter_map(|f| match f {
            Fact::Turn(turn) => Some(turn),
            _ => None,
        })
        .collect()
}

fn tool_calls(facts: &[Fact]) -> Vec<&SpanFact<kinds::ToolCall>> {
    facts
        .iter()
        .filter_map(|f| match f {
            Fact::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect()
}

fn phases(facts: &[Fact]) -> Vec<&SpanFact<kinds::Phase>> {
    facts
        .iter()
        .filter_map(|f| match f {
            Fact::Phase(phase) => Some(phase),
            _ => None,
        })
        .collect()
}

fn tokens(input: u64, output: u64, cache_read: u64, cache_creation: u64) -> Tokens {
    Tokens {
        input,
        output,
        cache_read,
        cache_creation,
    }
}

#[test]
fn span_counts_and_ids() {
    let rules = rules();
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let key = item().key().clone();
    assert!(matches!(facts[0], Fact::StageRun(_)));
    assert_eq!(
        facts[0].span_id(),
        ids::span_id(&key, SpanKind::StageRun, &[RUN_ID])
    );
    let hex = run_hex();
    let turn_ids: Vec<&str> = turns(&facts)
        .iter()
        .map(|t| t.attributes.response_id.as_str())
        .collect();
    assert_eq!(turn_ids, ["msg_m1", "msg_m2", "msg_m3", "msg_m4", "msg_m5"]);
    for (fact, id) in facts
        .iter()
        .filter(|f| matches!(f, Fact::Turn(_)))
        .zip(&turn_ids)
    {
        assert_eq!(
            fact.span_id(),
            ids::span_id(&key, SpanKind::Turn, &[hex.as_str(), id])
        );
    }
    let call_ids: Vec<&str> = tool_calls(&facts)
        .iter()
        .map(|c| c.attributes.call_id.as_str())
        .collect();
    assert_eq!(call_ids, ["toolu_t1", "toolu_t2", "toolu_t3", "toolu_t4"]);
    for (fact, id) in facts
        .iter()
        .filter(|f| matches!(f, Fact::ToolCall(_)))
        .zip(&call_ids)
    {
        assert_eq!(
            fact.span_id(),
            ids::span_id(&key, SpanKind::ToolCall, &[hex.as_str(), id])
        );
    }
    assert_eq!(facts.len(), 1 + 5 + 4);
}

#[test]
fn tokens_each_message_once() {
    let rules = rules();
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let by_turn: Vec<Tokens> = turns(&facts).iter().map(|t| t.attributes.tokens).collect();
    assert_eq!(
        by_turn,
        [
            // msg_m1: its third record's usage only.
            tokens(152, 30, 100, 50),
            // msg_m2: <synthetic>, no usage.
            tokens(0, 0, 0, 0),
            tokens(203, 7, 200, 0),
            tokens(311, 4, 300, 10),
            tokens(301, 2, 300, 0),
        ]
    );
    let sum = by_turn.iter().fold(Tokens::default(), |acc, t| Tokens {
        input: acc.input + t.input,
        output: acc.output + t.output,
        cache_read: acc.cache_read + t.cache_read,
        cache_creation: acc.cache_creation + t.cache_creation,
    });
    // The id-less record's 1000s and the synthetic 500s are counted nowhere.
    assert_eq!(sum, tokens(967, 43, 900, 60));
    assert_eq!(stage_run(&facts).attributes.tokens, sum);
}

#[test]
fn token_classes_separate() {
    let rules = rules();
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let mut usage_keys = [
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.output_tokens",
        "gen_ai.usage.cache_read.input_tokens",
        "gen_ai.usage.cache_creation.input_tokens",
    ];
    for fact in facts
        .iter()
        .filter(|f| matches!(f, Fact::Turn(_) | Fact::StageRun(_)))
    {
        let value = serde_json::to_value(fact).unwrap();
        let attributes = value["attributes"].as_object().unwrap();
        let mut token_keys: Vec<&str> = attributes
            .keys()
            .map(String::as_str)
            .filter(|k| k.contains("token"))
            .collect();
        token_keys.sort_unstable();
        usage_keys.sort_unstable();
        assert_eq!(token_keys, usage_keys, "{value}");
    }
    let first = turns(&facts)[0].attributes.tokens;
    assert_eq!(first.input, 2 + first.cache_read + first.cache_creation);
}

#[test]
fn phases_parent_their_spans() {
    let rules = rules();
    let facts = build(PHASES, &inputs(&rules));
    let hex = run_hex();
    let found = phases(&facts);
    let locals: Vec<Vec<String>> = found.iter().map(|p| p.concerns.local.clone()).collect();
    let local = |name: &str, ordinal: &str| vec![hex.clone(), name.to_owned(), ordinal.to_owned()];
    assert_eq!(
        locals,
        [
            local("build", "1"),
            local("review", "1"),
            local("build", "2"),
            local("verify", "1"),
        ]
    );
    for phase in &found {
        assert_eq!(phase.concerns.parent, Some(run_ref()));
    }
    let names: Vec<&str> = found.iter().map(|p| p.attributes.name.as_str()).collect();
    assert_eq!(names, ["build", "review", "build", "verify"]);
    assert_eq!(
        (found[0].start, found[0].end),
        (T0 + SECOND, T0 + 4 * SECOND)
    );
    assert_eq!(found[2].end, T0 + 12 * SECOND);
    assert_eq!(found[3].end, T0 + 14 * SECOND);
    let phase_ref = |n: usize| SpanRef {
        span: SpanKind::Phase,
        local: locals[n].clone(),
    };
    let turn_parents: Vec<_> = turns(&facts)
        .iter()
        .map(|t| t.concerns.parent.clone().unwrap())
        .collect();
    assert_eq!(
        turn_parents,
        [
            phase_ref(0),
            phase_ref(1),
            phase_ref(2),
            phase_ref(2),
            phase_ref(3)
        ]
    );
    let call_parents: Vec<_> = tool_calls(&facts)
        .iter()
        .map(|c| c.concerns.parent.clone().unwrap())
        .collect();
    assert_eq!(
        call_parents,
        [phase_ref(0), phase_ref(1), phase_ref(2), phase_ref(3)]
    );
}

#[test]
fn phase_declared_after_thinking_parents_its_turn() {
    let rules = rules();
    let facts = build(PHASES, &inputs(&rules));
    let verify = phases(&facts)
        .into_iter()
        .find(|p| p.attributes.name == "verify")
        .expect("the verify phase");
    let verify_ref = SpanRef {
        span: SpanKind::Phase,
        local: verify.concerns.local.clone(),
    };
    // msg_p5 opens with a thinking record; its marker is in the second record.
    assert_eq!(verify.start, T0 + 12 * SECOND);
    let turn = turns(&facts)
        .into_iter()
        .find(|t| t.attributes.response_id == "msg_p5")
        .expect("the msg_p5 turn");
    assert_eq!(turn.concerns.parent, Some(verify_ref.clone()));
    let call = tool_calls(&facts)
        .into_iter()
        .find(|c| c.attributes.call_id == "toolu_u4")
        .expect("the toolu_u4 call");
    assert_eq!(call.concerns.parent, Some(verify_ref));
}

#[test]
fn no_phase_parents_run() {
    let rules = rules();
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    assert!(phases(&facts).is_empty());
    for turn in turns(&facts) {
        assert_eq!(turn.concerns.parent, Some(run_ref()));
    }
    for call in tool_calls(&facts) {
        assert_eq!(call.concerns.parent, Some(run_ref()));
    }
    assert_eq!(stage_run(&facts).concerns.parent, None);
}

#[test]
fn outcome_and_status() {
    let rules = rules();
    for (status, expected) in [
        ("complete", OutcomeStatus::Complete),
        ("needs_input", OutcomeStatus::NeedsInput),
        ("failed", OutcomeStatus::Failed),
    ] {
        let mut inputs = inputs(&rules);
        inputs.outcome = Some(outcome(
            status,
            "handoff",
            &["must_decide", "assumption", "assumption", "recommended"],
        ));
        let facts = build(MULTI_BLOCK, &inputs);
        let run = &stage_run(&facts).attributes;
        assert_eq!(run.outcome, RunOutcome::Known(expected));
        assert_eq!(run.result.questions, Some(4));
        assert_eq!(run.result.must_decide, Some(1));
        assert_eq!(run.result.assumptions, Some(2));
        assert_eq!(run.result.findings_blocker, None);
        assert_eq!(run.result.gate_verdict, None);
    }
}

#[test]
fn run_attributes_from_started_record_or_fallback() {
    let rules = rules();
    let mut with = inputs(&rules);
    with.started = Some(started(Stage::Review, 3, Trigger::Human, T0 - 30 * SECOND));
    with.fallback_item = None;
    let facts = build(MULTI_BLOCK, &with);
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Review);
    assert_eq!(run.attributes.run.round, 3);
    assert_eq!(run.attributes.run.trigger, Trigger::Human);
    assert_eq!(run.attributes.run.effort.as_deref(), Some("high"));
    assert_eq!(run.attributes.queued_at, Some(T0 - 30 * SECOND));
    assert_eq!(run.start, T0 - 30 * SECOND);
    assert_eq!(run.end, T0 + 12 * SECOND);
    assert_eq!(run.attributes.provenance.gaps, None);
    assert_eq!(run.attributes.provenance.source, ProvenanceSource::Tool);

    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Implement);
    assert_eq!(run.attributes.run.round, 2);
    assert_eq!(run.attributes.run.trigger, Trigger::Pipeline);
    assert_eq!(run.attributes.queued_at, None);
    assert_eq!(run.start, T0);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(vec!["start_unrecorded".into(), "trigger_unknown".into()])
    );
    assert_eq!(run.attributes.provenance.kind, ProvenanceKind::Live);

    let mut no_item = inputs(&rules);
    no_item.fallback_item = None;
    assert_eq!(
        run_facts::build(&harvest(MULTI_BLOCK), &no_item),
        Err(BuildError::NoItem)
    );
    let mut no_stage = inputs(&rules);
    no_stage.agent_type = Some("general-purpose".into());
    assert_eq!(
        run_facts::build(&harvest(MULTI_BLOCK), &no_stage),
        Err(BuildError::NoStage)
    );
    assert_eq!(
        run_facts::build(&Harvest::default(), &inputs(&rules)),
        Err(BuildError::NoTimes)
    );
}

#[test]
fn activity_and_no_argument_in_any_attribute() {
    let rules = rules();
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let calls = tool_calls(&facts);
    let summary: Vec<(&str, ActivitySource, Option<&str>, Option<&str>)> = calls
        .iter()
        .map(|c| {
            (
                c.attributes.activity.as_str(),
                c.attributes.activity_source,
                c.attributes.program.as_deref(),
                c.attributes.mcp_server.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("testing", ActivitySource::Default, Some("cargo"), None),
            ("reading", ActivitySource::Default, None, None),
            ("other", ActivitySource::None, None, Some("github")),
            ("other", ActivitySource::None, Some("git"), None),
        ]
    );
    for fact in &facts {
        let value = serde_json::to_value(fact).unwrap();
        assert!(
            !value["attributes"].to_string().contains("secret"),
            "{value}"
        );
    }
}

#[test]
fn span_value_rules() {
    let rules = rules();
    // The turn's request model is the run's, its response model the message's.
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let run = stage_run(&facts);
    assert_eq!(run.attributes.model.request_model, "claude-opus-5-5");
    assert_eq!(run.attributes.model.provider, "anthropic");
    assert_eq!(run.attributes.run.harness, Harness::Claude);
    assert_eq!(run.attributes.agent, "msw-implement");
    let all = turns(&facts);
    assert_eq!(all[0].attributes.model.request_model, "claude-opus-5-5");
    assert_eq!(
        all[0].attributes.response_model.as_deref(),
        Some("claude-sonnet-5-5")
    );
    // An all-<synthetic> message is a zero-token turn.
    assert_eq!(
        all[1].attributes.response_model.as_deref(),
        Some("<synthetic>")
    );
    assert_eq!(all[1].attributes.tokens, Tokens::default());

    // An alias in meta.json gives way to the transcript's model.
    let mut alias = inputs(&rules);
    alias.meta_model = Some("sonnet".into());
    let facts = build(MULTI_BLOCK, &alias);
    assert_eq!(
        stage_run(&facts).attributes.model.request_model,
        "claude-sonnet-5-5"
    );
    let mut none = inputs(&rules);
    none.meta_model = None;
    let leading_synthetic = format!(
        "{}\n{MULTI_BLOCK}",
        r#"{"type":"assistant","timestamp":"2026-12-01T10:00:00.500Z","message":{"role":"assistant","id":"msg_s","model":"<synthetic>","content":[{"type":"text","text":"x"}]}}"#
    );
    let facts = build(&leading_synthetic, &none);
    assert_eq!(
        stage_run(&facts).attributes.model.request_model,
        "claude-sonnet-5-5"
    );

    // An address run is msw-implement's, without meta.json too.
    let mut address = inputs(&rules);
    address.outcome = Some(outcome("complete", "address", &[]));
    let facts = build(MULTI_BLOCK, &address);
    assert_eq!(stage_run(&facts).attributes.run.stage, Stage::Address);
    assert_eq!(stage_run(&facts).attributes.agent, "msw-implement");
    address.agent_type = None;
    let facts = build(MULTI_BLOCK, &address);
    assert_eq!(stage_run(&facts).attributes.agent, "msw-implement");

    // A tool use without a result ends at the run's end.
    let facts = build(MULTI_BLOCK, &inputs(&rules));
    let calls = tool_calls(&facts);
    assert_eq!(calls[3].start, T0 + 11 * SECOND);
    assert_eq!(calls[3].end, stage_run(&facts).end);
    assert_eq!(
        (calls[0].start, calls[0].end),
        (T0 + 3 * SECOND, T0 + 4 * SECOND)
    );
    assert_eq!((all[0].start, all[0].end), (T0 + SECOND, T0 + 3 * SECOND));
}

/// A record for a `needs_input` analysis with four questions, one an assumption and two
/// `must_decide`, as an older saver wrote it, without the recommendation's `confidence` and
/// without `selected` on the options it leaves out; it still reads.
const BASE_NEEDS_INPUT_RECORD: &str = r##"{
  "status": "needs_input",
  "artefact": "analysis",
  "round": 2,
  "outputs": [
    {
      "kind": "analysis",
      "path": ".mintswarm/job/outputs/analysis.md",
      "sha256": "1d07c981cb76f93c68fdc07bdd920972b331b2a047a64dbbbd718b8e24f750ce"
    }
  ],
  "questions": [
    {
      "id": "q1",
      "kind": "recommended",
      "question": "Which parser?",
      "why": "It decides the component.",
      "shape": "one",
      "options": [
        {
          "id": "a",
          "label": "domain",
          "consequence": "Types and parser together.",
          "trade_off": "A wider crate.",
          "recommended": 80,
          "selected": true
        },
        {
          "id": "b",
          "label": "runner",
          "consequence": "Only the runner parses.",
          "trade_off": null,
          "recommended": 20
        }
      ],
      "recommendation": {
        "answer": null,
        "reason": "The types live in domain."
      },
      "references": [
        {
          "kind": "file",
          "target": "crates/domain/src/lib.rs",
          "lines": "1-20"
        },
        {
          "kind": "artefact",
          "target": "analysis",
          "lines": null
        },
        {
          "kind": "ticket",
          "target": "#2147",
          "lines": null
        },
        {
          "kind": "design",
          "target": "§4.2",
          "lines": null
        },
        {
          "kind": "answer",
          "target": "s1/q2",
          "lines": null
        },
        {
          "kind": "url",
          "target": "https://example.com/a",
          "lines": null
        }
      ]
    },
    {
      "id": "q2",
      "kind": "must_decide",
      "question": "What should the reader be called?",
      "why": "The docs name it.",
      "shape": "open",
      "options": [],
      "recommendation": {
        "answer": "The frontmatter reader",
        "reason": "It reads the frontmatter."
      },
      "references": []
    },
    {
      "id": "q3",
      "kind": "assumption",
      "question": "Does the record keep its keys?",
      "why": "Old rounds still read.",
      "shape": "yes_no",
      "options": [
        {
          "id": "yes",
          "label": "Kept",
          "consequence": "Old rounds read.",
          "trade_off": null,
          "recommended": 90,
          "selected": true
        },
        {
          "id": "no",
          "label": "Renamed",
          "consequence": "Old rounds break.",
          "trade_off": null,
          "recommended": 10
        }
      ],
      "recommendation": {
        "answer": null,
        "reason": "Nothing else changes."
      },
      "references": []
    },
    {
      "id": "q4",
      "kind": "must_decide",
      "question": "Who owns the reader?",
      "why": "Its crate follows.",
      "shape": "open",
      "options": [],
      "recommendation": null,
      "references": []
    }
  ],
  "reason": "",
  "commit": null,
  "pr_title": null
}
"##;

#[test]
fn a_base_saver_record_reads_and_builds_the_run() {
    let rules = rules();
    let mut inputs = inputs(&rules);
    let record = read_record(BASE_NEEDS_INPUT_RECORD).expect("the base record reads");
    assert_eq!(record.round, 2);
    inputs.outcome = Some(record);
    let facts = build(MULTI_BLOCK, &inputs);
    let run = &stage_run(&facts).attributes;
    assert_eq!(run.outcome, RunOutcome::Known(OutcomeStatus::NeedsInput));
    assert_eq!(run.result.questions, Some(4));
    assert_eq!(run.result.must_decide, Some(2));
    assert_eq!(run.result.assumptions, Some(1));
}

/// Every span's provenance kind and source.
fn provenances(facts: &[Fact]) -> Vec<(ProvenanceKind, ProvenanceSource)> {
    facts
        .iter()
        .map(|fact| {
            let provenance = fact.provenance();
            (provenance.kind, provenance.source)
        })
        .collect()
}

#[test]
fn reconstructed_runs_are_reconstructed_from_the_transcript_on_every_span() {
    let rules = rules();
    let mut inputs = inputs(&rules);
    inputs.reconstructed = true;
    let facts = build(PHASES, &inputs);
    assert!(facts.len() > 3, "{facts:?}");
    assert!(
        provenances(&facts)
            .iter()
            .all(|p| *p == (ProvenanceKind::Reconstructed, ProvenanceSource::Transcript)),
        "{facts:?}"
    );
    inputs.reconstructed = false;
    let facts = build(PHASES, &inputs);
    assert!(
        provenances(&facts)
            .iter()
            .all(|p| *p == (ProvenanceKind::Live, ProvenanceSource::Tool))
    );
}

#[test]
fn a_started_run_without_an_outcome_is_unknown() {
    let rules = rules();
    let mut inputs = inputs(&rules);
    inputs.started = Some(started(Stage::Review, 3, Trigger::Human, T0 - 30 * SECOND));
    inputs.fallback_item = None;
    inputs.outcome = None;
    inputs.reconstructed = true;
    let facts = build(MULTI_BLOCK, &inputs);
    let run = stage_run(&facts);
    assert_eq!(run.attributes.outcome, RunOutcome::Unknown);
    assert_eq!(run.attributes.result.questions, None);
    assert_eq!(run.attributes.result.must_decide, None);
    assert_eq!(run.attributes.result.assumptions, None);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(vec![run_facts::OUTCOME_UNKNOWN.to_owned()])
    );
    assert_eq!(run.attributes.run.stage, Stage::Review);
    assert_eq!(run.attributes.run.round, 3);
    assert_eq!(run.start, T0 - 30 * SECOND);
    assert_eq!(
        run.attributes.provenance.kind,
        ProvenanceKind::Reconstructed
    );
}

#[test]
fn a_label_names_the_stage_of_a_run_without_a_started_record() {
    let rules = rules();
    let mut inputs = inputs(&rules);
    inputs.outcome = None;
    inputs.reconstructed = true;
    inputs.agent_type = Some("general-purpose".into());
    inputs.label = Some(run_facts::Label {
        stage: Stage::Plan,
        inferred: false,
    });
    let facts = build(MULTI_BLOCK, &inputs);
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Plan);
    assert_eq!(run.attributes.run.round, 0);
    assert_eq!(run.attributes.run.trigger, Trigger::Pipeline);
    assert_eq!(run.attributes.outcome, RunOutcome::Unknown);
    assert_eq!((run.start, run.end), (T0, T0 + 12 * SECOND));
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(vec![
            "start_unrecorded".into(),
            "trigger_unknown".into(),
            "round_unknown".into(),
            "outcome_unknown".into(),
        ])
    );

    inputs.label = Some(run_facts::Label {
        stage: Stage::Review,
        inferred: true,
    });
    let facts = build(MULTI_BLOCK, &inputs);
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Review);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(vec![
            "start_unrecorded".into(),
            "trigger_unknown".into(),
            "round_unknown".into(),
            "label_inferred".into(),
            "outcome_unknown".into(),
        ])
    );

    // With an outcome the round is the outcome's, and an address outcome wins over the label.
    inputs.outcome = Some(outcome("complete", "address", &[]));
    let facts = build(MULTI_BLOCK, &inputs);
    let run = stage_run(&facts);
    assert_eq!(run.attributes.run.stage, Stage::Address);
    assert_eq!(run.attributes.run.round, 2);
    assert_eq!(
        run.attributes.provenance.gaps,
        Some(vec![
            "start_unrecorded".into(),
            "trigger_unknown".into(),
            "label_inferred".into(),
        ])
    );
}

#[test]
fn per_job_agent_types_name_their_stage() {
    assert_eq!(
        run_facts::stage_of(Some("msw-job-536-fact-sweep--plan")),
        Some(Stage::Plan)
    );
    assert_eq!(run_facts::stage_of(Some("msw-review")), Some(Stage::Review));
    assert_eq!(
        run_facts::agent_stage_name("msw-job-j--design-review"),
        Some("design-review")
    );
    assert_eq!(run_facts::stage_of(Some("msw-job-j--design-review")), None);
    for none in ["msw-job-j", "msw-", "Explore", "general-purpose"] {
        assert_eq!(run_facts::agent_stage_name(none), None, "{none}");
    }

    let rules = rules();
    let mut inputs = inputs(&rules);
    inputs.agent_type = Some("msw-job-536-fact-sweep--review".into());
    let facts = build(MULTI_BLOCK, &inputs);
    assert_eq!(stage_run(&facts).attributes.run.stage, Stage::Review);
}

#[test]
fn a_run_built_live_and_reconstructed_has_one_set_of_ids() {
    let rules = rules();
    let live = inputs(&rules);
    let mut rebuilt = inputs(&rules);
    rebuilt.reconstructed = true;
    rebuilt.outcome = None;
    rebuilt.label = Some(run_facts::Label {
        stage: Stage::Implement,
        inferred: true,
    });
    let ids = |facts: Vec<Fact>| -> Vec<_> {
        facts
            .iter()
            .map(|fact| (fact.kind(), fact.trace_id(), fact.span_id()))
            .collect()
    };
    let live_ids = ids(build(PHASES, &live));
    assert!(live_ids.len() > 3);
    assert_eq!(live_ids, ids(build(PHASES, &rebuilt)));
    assert_eq!(
        live_ids[0].2,
        ids::span_id(item().key(), SpanKind::StageRun, &[RUN_ID])
    );
}

/// An assistant record with `content` and `stop_reason`.
fn reply_record(content: Value, stop_reason: Value) -> String {
    json!({
        "type": "assistant",
        "timestamp": "2026-12-01T10:00:01.000Z",
        "message": {
            "role": "assistant",
            "id": "msg_end",
            "model": "claude-opus-5-5",
            "content": content,
            "stop_reason": stop_reason,
        },
    })
    .to_string()
}

#[test]
fn a_final_reply_is_a_text_only_end_turn_record_last() {
    let prompt = json!({
        "type": "user",
        "timestamp": "2026-12-01T10:00:00.000Z",
        "message": { "role": "user", "content": "Go." },
    })
    .to_string();
    let text = json!([{ "type": "text", "text": "Done." }]);
    let tool = json!([{ "type": "tool_use", "id": "toolu_x", "name": "Read", "input": {} }]);
    let result = json!({
        "type": "user",
        "timestamp": "2026-12-01T10:00:02.000Z",
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": "toolu_x", "content": "ok" }],
        },
    })
    .to_string();
    let progress =
        json!({ "type": "progress", "timestamp": "2026-12-01T10:00:03.000Z" }).to_string();

    let ended = [
        prompt.clone(),
        reply_record(text.clone(), json!("end_turn")),
    ]
    .join("\n");
    assert!(harvest(&ended).final_reply);
    // A record of another type after it does not count.
    assert!(harvest(&[ended.clone(), progress].join("\n")).final_reply);

    let tool_use = [
        prompt.clone(),
        reply_record(tool.clone(), json!("end_turn")),
    ]
    .join("\n");
    assert!(!harvest(&tool_use).final_reply);
    let tool_result = [
        prompt.clone(),
        reply_record(tool, json!("tool_use")),
        result,
    ]
    .join("\n");
    assert!(!harvest(&tool_result).final_reply);
    let mid_message = [prompt.clone(), reply_record(text.clone(), Value::Null)].join("\n");
    assert!(!harvest(&mid_message).final_reply);
    let other_reason = [prompt.clone(), reply_record(text, json!("max_tokens"))].join("\n");
    assert!(!harvest(&other_reason).final_reply);
    assert!(!harvest(&prompt).final_reply);
    assert!(!harvest(MULTI_BLOCK).final_reply);
}
