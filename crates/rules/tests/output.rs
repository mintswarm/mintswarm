//! Stage reply capture: a valid reply's document and record, each refusal by its rule name, the
//! stage-aware checks and transcript edge cases.

#![cfg(test)]

use mintswarm_domain::ArtefactKind;
use mintswarm_proto::check::QuestionViolation;
use mintswarm_proto::runner::v1::{
    ArtefactKind as WireKind, QuestionKind, StageOutput, StageResult, StageStatus,
};
use mintswarm_rules::binding::digest;
use mintswarm_rules::output::{
    CONTENT_RULE, EXPECTED, EXPECTED_RULE, QUESTIONS, RULES, canonical, capture,
    capture_transcript, check_expected, read_record,
};

const PATH: &str = ".mintswarm/job/outputs/review.md";

/// A review document with an empty-questions frontmatter and no findings, and a nested fence in
/// its body.
const DOCUMENT: &str = "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n\
findings: []\n---\n# Review round 1: An issue\n\nPass, no findings.\n\n## Checks\n\n```text\n\
ls crates\n```\n";

/// `document` in a four-backtick document block.
fn reply_of(document: &str) -> String {
    format!("````markdown\n{document}````\n")
}

/// The reply holding DOCUMENT.
fn reply() -> String {
    reply_of(DOCUMENT)
}

/// The rule name of the fault `capture` gives for `reply`.
fn refused(reply: &str) -> &'static str {
    match capture(reply, 1, PATH) {
        Ok(_) => panic!("saved: {reply}"),
        Err(fault) => {
            let quoted = RULES.iter().find(|(name, _)| *name == fault.rule);
            match quoted {
                Some((_, text)) => assert_eq!(fault.quote, *text, "{reply}"),
                None => assert_eq!(fault.quote, CONTENT_RULE, "{reply}"),
            }
            fault.rule
        }
    }
}

fn outcome(status: StageStatus, artefact: WireKind, outputs: &[&str], reason: &str) -> StageResult {
    StageResult {
        status: status.into(),
        artefact: artefact.into(),
        round: 1,
        outputs: outputs
            .iter()
            .map(|path| StageOutput {
                kind: artefact.into(),
                path: path.to_string(),
                sha256: "ab".repeat(32),
            })
            .collect(),
        questions: Vec::new(),
        reason: reason.into(),
        commit: None,
        pr_title: None,
    }
}

/// The violations a fault lists, without their `- `.
fn listed(fault: &str) -> Vec<&str> {
    fault
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .collect()
}

#[test]
fn a_valid_reply_gives_its_document_and_record() {
    let captured = capture(&reply(), 1, PATH).expect("the reply is saved");
    assert_eq!(captured.document, DOCUMENT);
    assert_eq!(captured.characters, DOCUMENT.chars().count());
    let expected = StageResult {
        status: StageStatus::Complete.into(),
        artefact: WireKind::Review.into(),
        round: 1,
        outputs: vec![StageOutput {
            kind: WireKind::Review.into(),
            path: PATH.into(),
            sha256: digest(DOCUMENT.as_bytes()),
        }],
        questions: Vec::new(),
        reason: String::new(),
        commit: None,
        pr_title: None,
    };
    assert_eq!(captured.outcome, expected);
    let record = read_record(&captured.record).expect("the record reads");
    assert_eq!(record, expected);
}

#[test]
fn the_record_takes_every_header_key_from_the_frontmatter() {
    let document = "---\nstatus: needs_input\nartefact: handoff\nquestions:\n  - id: q1\n    \
kind: recommended\n    question: Which parser?\n    why: It decides the component.\n    \
shape: one\n    options:\n      - {id: a, label: domain, consequence: Types and parser together., \
recommended: 80, selected: true}\n      - {id: b, label: runner, consequence: Only the runner parses., \
recommended: 20}\n    recommendation: {reason: The types live in domain.}\nreason: \"\"\ncommit: \"feat(domain): add the parser\"\n\
pr_title: \"feat(domain): a parser\"\nverification: []\n---\n# Handoff: a parser\n\nDone.\n";
    let captured = capture(&reply_of(document), 3, "out/handoff.md").expect("saved");
    let outcome = &captured.outcome;
    assert_eq!(outcome.status(), StageStatus::NeedsInput);
    assert_eq!(outcome.artefact(), WireKind::Handoff);
    assert_eq!(outcome.round, 3);
    assert_eq!(outcome.questions.len(), 1);
    assert_eq!(outcome.questions[0].id, "q1");
    assert_eq!(outcome.questions[0].kind(), QuestionKind::Recommended);
    assert_eq!(
        outcome.commit.as_deref(),
        Some("feat(domain): add the parser")
    );
    assert_eq!(outcome.pr_title.as_deref(), Some("feat(domain): a parser"));
    assert_eq!(
        outcome.outputs,
        [StageOutput {
            kind: WireKind::Handoff.into(),
            path: "out/handoff.md".into(),
            sha256: digest(captured.document.as_bytes()),
        }]
    );
    let record: serde_json::Value = serde_json::from_str(&captured.record).unwrap();
    assert_eq!(record["round"], 3);
    assert_eq!(record["questions"][0]["kind"], "recommended");
}

/// The kinds a stage may return, the kinds that are not data-only, as the savers list them.
fn stage_kinds() -> String {
    ArtefactKind::ALL
        .into_iter()
        .filter(|kind| !kind.is_data_only())
        .map(ArtefactKind::as_str)
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn a_data_only_artefact_is_refused_listing_the_kinds_a_stage_returns() {
    let reply = reply_of(&DOCUMENT.replace("artefact: review", "artefact: result"));
    let fault = capture(&reply, 1, PATH).expect_err("a result is refused");
    assert_eq!(fault.rule, "rule 5");
    assert!(fault.fault.contains("a result document"), "{}", fault.fault);
    let kinds = stage_kinds();
    assert!(
        fault.fault.ends_with(&format!("one of {kinds}")),
        "{}",
        fault.fault
    );
    let listed = EXPECTED_RULE
        .lines()
        .find_map(|line| line.split_once("closed ArtefactKind set: "))
        .map(|(_, list)| list)
        .expect("the artefact line lists the kinds");
    assert_eq!(listed, kinds);
}

#[test]
fn each_refusal_names_its_rule() {
    let doc = DOCUMENT;
    let body = doc.split_once("---\n# ").map(|(_, rest)| rest).unwrap();
    let cases: Vec<(&str, String)> = vec![
        ("rule 1", "No document here.\n".into()),
        ("rule 1", "".into()),
        ("rule 2", format!("````markdown\n{doc}")),
        ("rule 3", reply_of(&format!("{doc}````text\nx\n````\n"))),
        ("rule 4", reply_of(&format!("# {body}"))),
        ("rule 4", reply_of("---\nstatus: complete\n# Title\n")),
        (
            "rule 5",
            reply_of(&doc.replace("artefact: review", "artefact: summary")),
        ),
        (
            "rule 5",
            reply_of(&doc.replace("reason: \"\"", "reason: \"\"\nextra: 1")),
        ),
        (
            "rule 5",
            reply_of(&doc.replace("questions: []", "questions: [}")),
        ),
        (
            "rule 5",
            reply_of(&doc.replace("artefact: review", "artefact: decision")),
        ),
        (
            "rule 5",
            reply_of(&doc.replace("artefact: review", "artefact: result")),
        ),
        ("rule 5", reply_of(&doc.replace("artefact: review\n", ""))),
        (
            "rule 6",
            format!(
                "{}\n```yaml\nmsw-result:\n  status: complete\n```\n",
                reply()
            ),
        ),
        (
            "rule 6",
            format!("{}\n```msw-result\nstatus: complete\n```\n", reply()),
        ),
        ("rule 6", format!("{}\n{}", reply(), reply())),
        ("rule 7", format!("```text\n{}```\n", reply())),
        ("rule 7", format!("`````\n{}`````\n", reply())),
        ("rule 8", reply_of(&format!("{doc}\n```json\n{{}}\n"))),
        (
            "rule 9",
            reply_of(&format!("{doc}\n```msw-result\nx\n```\n")),
        ),
        ("rule 9", reply_of(&format!("{doc}\n```plan\nx\n```\n"))),
        (
            "rule 9",
            reply_of(&format!("{doc}\n  ```review extra\nx\n  ```\n")),
        ),
        (
            QUESTIONS,
            reply_of(&doc.replace("status: complete", "status: needs_input")),
        ),
    ];
    for (rule, reply) in cases {
        assert_eq!(refused(&reply), rule, "{reply}");
    }
}

#[test]
fn needs_input_without_a_blocking_question_lists_the_status_rule() {
    let reply = reply_of(&DOCUMENT.replace("status: complete", "status: needs_input"));
    let fault = capture(&reply, 1, PATH).expect_err("needs_input with no question");
    assert_eq!(fault.rule, QUESTIONS);
    assert_eq!(fault.quote, CONTENT_RULE);
    assert_eq!(
        listed(&fault.fault),
        [QuestionViolation::NeedsInputWithoutBlocking.to_string()]
    );
}

#[test]
fn fences_that_follow_the_rules_are_saved() {
    let quoted = format!("{DOCUMENT}\n````text\n```json\n{{}}\n```\n````\n");
    let five = format!("`````markdown\n{quoted}`````\n");
    let with_text = format!(
        "Here it is.\n\n```bash\nls\n```\n\n{}\nText after the document is ignored.\n```\n",
        reply()
    );
    let indented = reply_of(&format!(
        "{DOCUMENT}\n1. A step:\n   ```rust\n   fn f() {{}}\n   ```\n"
    ));
    for reply in [five, with_text, indented] {
        assert!(capture(&reply, 1, PATH).is_ok(), "{reply}");
    }
}

#[test]
fn a_crlf_reply_is_saved_in_the_canonical_form() {
    let reply = reply()
        .replace('\n', "\r\n")
        .replacen("````\r\n", "\n\n````\r\n", 1);
    let captured = capture(&reply, 1, PATH).expect("the reply is saved");
    assert_eq!(captured.document, DOCUMENT);
    assert_eq!(
        captured.outcome.outputs[0].sha256,
        digest(DOCUMENT.as_bytes())
    );
}

#[test]
fn check_expected_accepts_the_stage_outcome() {
    let outputs = [".mintswarm/job/outputs/plan.md"];
    assert!(
        check_expected(
            &outcome(StageStatus::Complete, WireKind::Plan, &outputs, ""),
            ArtefactKind::Plan
        )
        .is_ok()
    );
    let failed = outcome(
        StageStatus::Failed,
        WireKind::Plan,
        &outputs,
        "the gates never pass",
    );
    assert!(check_expected(&failed, ArtefactKind::Plan).is_ok());
}

#[test]
fn check_expected_names_each_field() {
    let outputs = [".mintswarm/job/outputs/plan.md"];
    let cases = [
        (
            outcome(StageStatus::Complete, WireKind::Analysis, &outputs, ""),
            "artefact:",
        ),
        (
            outcome(
                StageStatus::Complete,
                WireKind::Plan,
                &[".mintswarm/job/outputs/analysis.md"],
                "",
            ),
            "outputs:",
        ),
        (
            outcome(
                StageStatus::Complete,
                WireKind::Plan,
                &[".mintswarm/job/outputs/plan.md", "extra.md"],
                "",
            ),
            "outputs:",
        ),
        (
            outcome(StageStatus::Complete, WireKind::Plan, &[], ""),
            "outputs:",
        ),
        (
            outcome(StageStatus::Failed, WireKind::Plan, &outputs, ""),
            "reason:",
        ),
        (
            outcome(StageStatus::Failed, WireKind::Plan, &outputs, " \t\u{3000}"),
            "reason:",
        ),
    ];
    for (outcome, field) in cases {
        let fault = check_expected(&outcome, ArtefactKind::Plan).expect_err(field);
        assert_eq!(fault.rule, EXPECTED);
        assert_eq!(fault.quote, EXPECTED_RULE);
        let found = listed(&fault.fault);
        assert_eq!(found.len(), 1, "{}", fault.fault);
        assert!(found[0].starts_with(field), "{}", fault.fault);
    }
    let all = outcome(StageStatus::Failed, WireKind::Review, &["x.md"], "");
    let fault = check_expected(&all, ArtefactKind::Plan).expect_err("three mismatches");
    let fields: Vec<&str> = listed(&fault.fault)
        .iter()
        .map(|line| line.split(':').next().unwrap())
        .collect();
    assert_eq!(fields, ["artefact", "outputs", "reason"]);
    assert!(
        fault
            .fault
            .starts_with("the frontmatter has 3 violations:\n")
    );
}

#[test]
fn transcript_edge_records_select_as_python_does() {
    let reply_json = serde_json::to_string(&reply()).unwrap();
    let assistant = |id: &str, text: &str| {
        format!(
            r#"{{"type": "assistant", "message": {{"id": "{id}", "role": "assistant", "content": [{{"type": "text", "text": {text}}}]}}}}"#
        )
    };
    let transcript = [
        // a lone CR ends a line, as Python's universal newlines read it
        format!("{}\r{}", assistant("msg_1", &reply_json), assistant("msg_2", "\"Saved.\"")),
        // NaN is a number to Python's json.loads, so the record counts
        r#"{"type": "assistant", "cost": NaN, "message": {"id": "msg_3", "role": "assistant", "content": [{"type": "text", "text": "Costed."}]}}"#.into(),
        // a repeated key keeps its last value, so this record counts too
        r#"{"type": "user", "type": "assistant", "message": {"id": "msg_4", "role": "assistant", "content": "A plain string."}}"#.into(),
        // and this one does not
        r#"{"type": "assistant", "type": "user", "message": {"id": "msg_5", "role": "assistant", "content": "Not counted."}}"#.into(),
        "not json".into(),
    ]
    .join("\n");
    let found = capture_transcript(&transcript, 1, PATH);
    let message = found.message.expect("a message is selected");
    assert_eq!(message.describe(), "assistant message 1 of 4 (msg_1)");
    assert_eq!(found.result.expect("the reply is saved").document, DOCUMENT);

    let none = capture_transcript("{\"type\": \"user\"}\n", 1, PATH);
    assert_eq!(none.message, None);
    let fault = none.result.expect_err("no assistant text");
    assert_eq!(fault.fault, "no assistant text in the transcript");
    assert_eq!(fault.rule, "rule 1");
}

#[test]
fn an_unfenced_final_message_is_refused_under_rule_1() {
    for text in [DOCUMENT, "# Review\n\nNo frontmatter.\n"] {
        let earlier = serde_json::to_string(&reply()).unwrap();
        let last = serde_json::to_string(text).unwrap();
        let transcript = format!(
            "{{\"type\": \"assistant\", \"message\": {{\"id\": \"m1\", \"role\": \"assistant\", \"content\": [{{\"type\": \"text\", \"text\": {earlier}}}]}}}}\n\
             {{\"type\": \"assistant\", \"message\": {{\"id\": \"m2\", \"role\": \"assistant\", \"content\": [{{\"type\": \"text\", \"text\": {last}}}]}}}}\n"
        );
        let found = capture_transcript(&transcript, 1, PATH);
        assert_eq!(found.message.expect("selected").index, 1, "{text}");
        assert_eq!(found.result.expect_err("unfenced").rule, "rule 1", "{text}");
    }
}

#[test]
fn canonical_maps_line_endings_and_final_newlines() {
    let form = "# Title\n\nBody.\n";
    for text in [
        "# Title\r\n\r\nBody.\r\n",
        "# Title\n\nBody.",
        "# Title\n\nBody.\n\n\n",
        form,
    ] {
        assert_eq!(canonical(text), form, "{text:?}");
    }
    // a lone CR, a byte order mark and trailing spaces stay
    assert_eq!(canonical("\u{feff}# T\r \n"), "\u{feff}# T\r \n");
    // every CR ending a line goes, so the form is a fixed point
    for (text, expected) in [
        ("a\r\r\n", "a\n"),
        ("x\r\r\ny\r\r\r\n", "x\ny\n"),
        ("a\r", "a\n"),
        ("a\r\n\r\r", "a\n"),
        ("a\rb\r\r\n", "a\rb\n"),
        ("\r", "\n"),
    ] {
        assert_eq!(canonical(text), expected, "{text:?}");
    }
    for text in [
        "a\r\r\n",
        "x\r\r\ny\r\r\r\n",
        "a\r",
        "a\r\n\r\r",
        "a\rb\r\r\n",
        "\r",
        "\u{feff}# T\r \n",
        "# Title\r\n\r\nBody.\r\n",
        "",
    ] {
        let once = canonical(text);
        assert_eq!(canonical(&once), once, "{text:?}");
    }
}

/// A `complete` analysis with no questions.
const COMPLETE_ANALYSIS: &str = "---\nstatus: complete\nartefact: analysis\nquestions: []\n\
reason: \"\"\nsplit: { proposed: false, reason: none, finding: '' }\n\
size: { value: M, reasons: [One reason.] }\nshort_title: Floor rules\n\
glossary: { terms: [], remove: [] }\n---\n# Analysis: floor rules\n\nDone.\n";

/// A `needs_input` analysis whose questions have options with and without `trade_off`, a
/// recommendation with and without `answer`, and references of every kind.
const NEEDS_INPUT_ANALYSIS: &str = concat!(
    "---\n",
    "status: needs_input\n",
    "artefact: analysis\n",
    "questions:\n",
    "  - id: q1\n",
    "    kind: recommended\n",
    "    question: Which parser?\n",
    "    why: It decides the component.\n",
    "    shape: one\n",
    "    options:\n",
    "      - {id: a, label: domain, consequence: Types and parser together., trade_off: A wider crate., recommended: 80, selected: true}\n",
    "      - {id: b, label: runner, consequence: Only the runner parses., recommended: 20}\n",
    "    recommendation: {reason: The types live in domain.}\n",
    "    references:\n",
    "      - {kind: file, target: crates/domain/src/lib.rs, lines: 1-20}\n",
    "      - {kind: artefact, target: analysis}\n",
    "      - {kind: ticket, target: \"#2147\"}\n",
    "      - {kind: design, target: \"§4.2\"}\n",
    "      - {kind: answer, target: s1/q2}\n",
    "      - {kind: url, target: \"https://example.com/a\"}\n",
    "  - id: q2\n",
    "    kind: must_decide\n",
    "    question: What should the reader be called?\n",
    "    why: The docs name it.\n",
    "    shape: open\n",
    "    recommendation: {answer: The frontmatter reader, confidence: 60, reason: It reads the frontmatter.}\n",
    "  - id: q3\n",
    "    kind: assumption\n",
    "    question: Does the record keep its keys?\n",
    "    why: Old rounds still read.\n",
    "    shape: yes_no\n",
    "    options:\n",
    "      - {id: \"yes\", label: Kept, consequence: Old rounds read., recommended: 90, selected: true}\n",
    "      - {id: \"no\", label: Renamed, consequence: Old rounds break., recommended: 10}\n",
    "    recommendation: {reason: Nothing else changes.}\n",
    "  - id: q4\n",
    "    kind: must_decide\n",
    "    question: Who owns the reader?\n",
    "    why: Its crate follows.\n",
    "    shape: open\n",
    "reason: \"\"\n",
    "split: { proposed: false, reason: none, finding: '' }\n",
    "size: { value: M, reasons: [One reason.] }\n",
    "short_title: Floor rules\n",
    "glossary: { terms: [], remove: [] }\n",
    "---\n",
    "# Analysis: floor rules\n\nFour questions.\n",
);

/// A `failed` plan with a reason, a commit and a PR title.
const FAILED_PLAN: &str = "---\nstatus: failed\nartefact: plan\nquestions: []\n\
reason: \"The gates never pass.\"\ncommit: \"feat(rules): pin the record\"\n\
pr_title: \"feat(rules): pin the saver record\"\n---\n# Plan: the record\n\nFailed.\n";

/// The record the base saver wrote for the `complete` analysis, at stage round 2, byte for byte.
const COMPLETE_RECORD: &str = r##"{
  "status": "complete",
  "artefact": "analysis",
  "round": 2,
  "outputs": [
    {
      "kind": "analysis",
      "path": ".mintswarm/job/outputs/analysis.md",
      "sha256": "d493a1f3221448a0b0f1189b966550428b0b16312f911ef6feb384a40c7e0a23"
    }
  ],
  "questions": [],
  "reason": "",
  "commit": null,
  "pr_title": null
}
"##;

/// The record the base saver wrote for the `needs_input` analysis, at stage round 2, byte for byte.
const NEEDS_INPUT_RECORD: &str = r##"{
  "status": "needs_input",
  "artefact": "analysis",
  "round": 2,
  "outputs": [
    {
      "kind": "analysis",
      "path": ".mintswarm/job/outputs/analysis.md",
      "sha256": "7aaeba0a874d52e985ace506bf75fd7d5a917c96bdf62d59ad5814786627f198"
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
          "recommended": 20,
          "selected": null
        }
      ],
      "recommendation": {
        "answer": null,
        "reason": "The types live in domain.",
        "confidence": null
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
        "reason": "It reads the frontmatter.",
        "confidence": 60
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
          "recommended": 10,
          "selected": null
        }
      ],
      "recommendation": {
        "answer": null,
        "reason": "Nothing else changes.",
        "confidence": null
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

/// The record the base saver wrote for the `failed` plan, at stage round 2, byte for byte.
const FAILED_RECORD: &str = r##"{
  "status": "failed",
  "artefact": "plan",
  "round": 2,
  "outputs": [
    {
      "kind": "plan",
      "path": ".mintswarm/job/outputs/plan.md",
      "sha256": "e4b9552957902a28812c94ee321197706cbd599d78a41e968c814b3c6dc244f0"
    }
  ],
  "questions": [],
  "reason": "The gates never pass.",
  "commit": "feat(rules): pin the record",
  "pr_title": "feat(rules): pin the saver record"
}
"##;

#[test]
fn the_record_is_the_base_saver_record() {
    for (document, path, record) in [
        (
            COMPLETE_ANALYSIS,
            ".mintswarm/job/outputs/analysis.md",
            COMPLETE_RECORD,
        ),
        (
            NEEDS_INPUT_ANALYSIS,
            ".mintswarm/job/outputs/analysis.md",
            NEEDS_INPUT_RECORD,
        ),
        (FAILED_PLAN, ".mintswarm/job/outputs/plan.md", FAILED_RECORD),
    ] {
        let captured = capture(&reply_of(document), 2, path).expect("saved");
        assert_eq!(captured.record, record, "{document}");
    }
}

#[test]
fn read_record_ignores_an_unknown_key_and_refuses_a_record_without_status_or_artefact() {
    let mut extra: serde_json::Value = serde_json::from_str(NEEDS_INPUT_RECORD).unwrap();
    extra["later"] = serde_json::json!({ "key": 1 });
    let read = read_record(&extra.to_string()).expect("an unknown key is ignored");
    assert_eq!(
        read,
        read_record(NEEDS_INPUT_RECORD).expect("the record reads")
    );
    for key in ["status", "artefact"] {
        let mut value: serde_json::Value = serde_json::from_str(FAILED_RECORD).unwrap();
        value.as_object_mut().unwrap().remove(key);
        assert!(read_record(&value.to_string()).is_err(), "{key} absent");
        value[key] = serde_json::Value::Null;
        assert!(read_record(&value.to_string()).is_err(), "{key} null");
    }
    assert!(read_record("{}").is_err());
    assert!(read_record("not json").is_err());
}
