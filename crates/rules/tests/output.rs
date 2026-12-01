//! Stage output capture: the quoted rules, the stage-aware checks, the result-block fixtures and
//! transcript edge cases beyond `save-output-selftest.py`.

#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::question::QuestionViolation;
use mintswarm_domain::work::{OutcomeStatus, ResultBlock, StageOutcome, StageOutput};
use mintswarm_rules::binding::digest;
use mintswarm_rules::output::{
    CONTENT_RULE, EXPECTED_RULE, RULES, canonical, capture, capture_transcript, check_expected,
};

const DOCUMENT: &str = "# Review round 1: An issue\n\nPass, no findings.\n\n## Findings\n\n```yaml\nfindings: []\n```\n";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A reply holding DOCUMENT and a result block made of `lines`, as the self-test's `result_reply`.
fn result_reply(lines: &[&str]) -> String {
    format!(
        "````markdown\n{DOCUMENT}````\n\n```yaml\n{}\n```\n",
        lines.join("\n")
    )
}

/// A reply holding DOCUMENT and a valid result block with `artefact` and `outputs` as given.
fn reply_with(artefact: &str, outputs: &str) -> String {
    let artefact = format!("  artefact: {artefact}");
    let outputs = format!("  outputs: {outputs}");
    result_reply(&[
        "msw-result:",
        "  status: complete",
        &artefact,
        &outputs,
        "  questions: []",
        "  reason: \"\"",
    ])
}

fn outcome(
    status: OutcomeStatus,
    artefact: ArtefactKind,
    outputs: &[&str],
    reason: &str,
) -> StageOutcome {
    StageOutcome {
        status,
        artefact,
        round: 1,
        outputs: outputs
            .iter()
            .map(|path| StageOutput {
                kind: artefact,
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
fn every_quoted_rule_is_verbatim_in_stages_md() {
    let stages = fs::read_to_string(root().join(".mintswarm/stages.md")).unwrap();
    for (name, text) in RULES {
        assert!(stages.contains(text), "{name} is not verbatim in stages.md");
    }
    assert!(stages.contains(CONTENT_RULE));
    assert!(stages.contains(EXPECTED_RULE));
}

#[test]
fn check_expected_accepts_the_stage_outcome() {
    let outputs = [".mintswarm/job/outputs/plan.md"];
    assert!(
        check_expected(
            &outcome(OutcomeStatus::Complete, ArtefactKind::Plan, &outputs, ""),
            ArtefactKind::Plan
        )
        .is_ok()
    );
    let failed = outcome(
        OutcomeStatus::Failed,
        ArtefactKind::Plan,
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
            outcome(
                OutcomeStatus::Complete,
                ArtefactKind::Analysis,
                &outputs,
                "",
            ),
            "artefact:",
        ),
        (
            outcome(
                OutcomeStatus::Complete,
                ArtefactKind::Plan,
                &[".mintswarm/job/outputs/analysis.md"],
                "",
            ),
            "outputs:",
        ),
        (
            outcome(
                OutcomeStatus::Complete,
                ArtefactKind::Plan,
                &[".mintswarm/job/outputs/plan.md", "extra.md"],
                "",
            ),
            "outputs:",
        ),
        (
            outcome(OutcomeStatus::Complete, ArtefactKind::Plan, &[], ""),
            "outputs:",
        ),
        (
            outcome(OutcomeStatus::Failed, ArtefactKind::Plan, &outputs, ""),
            "reason:",
        ),
        (
            outcome(
                OutcomeStatus::Failed,
                ArtefactKind::Plan,
                &outputs,
                " \t\u{3000}",
            ),
            "reason:",
        ),
    ];
    for (outcome, field) in cases {
        let fault = check_expected(&outcome, ArtefactKind::Plan).expect_err(field);
        assert_eq!(fault.rule, "Result block");
        assert_eq!(fault.quote, EXPECTED_RULE);
        let found = listed(&fault.fault);
        assert_eq!(found.len(), 1, "{}", fault.fault);
        assert!(found[0].starts_with(field), "{}", fault.fault);
    }
    let all = outcome(OutcomeStatus::Failed, ArtefactKind::Review, &["x.md"], "");
    let fault = check_expected(&all, ArtefactKind::Plan).expect_err("three mismatches");
    let fields: Vec<&str> = listed(&fault.fault)
        .iter()
        .map(|line| line.split(':').next().unwrap())
        .collect();
    assert_eq!(fields, ["artefact", "outputs", "reason"]);
    assert!(
        fault
            .fault
            .starts_with("the result block has 3 violations:\n")
    );
}

/// `questions` empty under `needs_input` is rejected by `capture`, before `check_expected` runs,
/// under the `needs_input` status rule. Its message, which the domain's `StageOutcome::check`
/// gives, names the field through that rule rather than starting with `questions:`.
#[test]
fn needs_input_without_a_blocking_question_is_rejected() {
    let reply = result_reply(&[
        "msw-result:",
        "  status: needs_input",
        "  artefact: review",
        "  outputs: [.mintswarm/job/outputs/review.md]",
        "  questions: []",
        "  reason: \"\"",
    ]);
    let fault = capture(&reply, 1).expect_err("needs_input with no question");
    assert_eq!(fault.rule, "Result block");
    assert_eq!(fault.quote, CONTENT_RULE);
    assert_eq!(
        listed(&fault.fault),
        [QuestionViolation::NeedsInputWithoutBlocking.to_string()]
    );
}

/// The result-block fixtures: each case's name, its `block.yaml` and its `result.json`.
const RESULT_BLOCKS: [(&str, &str, &str); 3] = [
    (
        "complete-assumptions",
        include_str!("fixtures/result-blocks/complete-assumptions/block.yaml"),
        include_str!("fixtures/result-blocks/complete-assumptions/result.json"),
    ),
    (
        "complete-empty",
        include_str!("fixtures/result-blocks/complete-empty/block.yaml"),
        include_str!("fixtures/result-blocks/complete-empty/result.json"),
    ),
    (
        "needs-input",
        include_str!("fixtures/result-blocks/needs-input/block.yaml"),
        include_str!("fixtures/result-blocks/needs-input/result.json"),
    ),
];

#[test]
fn each_result_block_fixture_gives_its_record() {
    for (case, block, result) in RESULT_BLOCKS {
        let lines: Vec<&str> = block.trim_end_matches('\n').split('\n').collect();
        let block: ResultBlock = serde_json::from_str(result)
            .unwrap_or_else(|error| panic!("{case}: result.json: {error}"));
        let expected = StageOutcome {
            status: block.status,
            artefact: block.artefact,
            round: 1,
            outputs: vec![StageOutput {
                kind: block.artefact,
                path: block.outputs[0].clone(),
                sha256: digest(DOCUMENT.as_bytes()),
            }],
            questions: block.questions,
            reason: block.reason,
            commit: block.commit,
            pr_title: block.pr_title,
        };
        let captured =
            capture(&result_reply(&lines), 1).unwrap_or_else(|fault| panic!("{case}: {fault}"));
        assert_eq!(captured.outcome, expected, "{case}");
        let record: StageOutcome = serde_json::from_str(&captured.record).unwrap();
        assert_eq!(record, expected, "{case}");
        assert_eq!(captured.document, DOCUMENT);
        assert_eq!(captured.characters, DOCUMENT.chars().count());
    }
}

#[test]
fn transcript_edge_records_select_as_python_does() {
    let reply = result_reply(&[
        "msw-result:",
        "  status: complete",
        "  artefact: review",
        "  outputs: [.mintswarm/job/outputs/review.md]",
        "  questions: []",
        "  reason: \"\"",
    ]);
    let reply_json = serde_json::to_string(&reply).unwrap();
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
    let found = capture_transcript(&transcript, 1);
    let message = found.message.expect("a message is selected");
    assert_eq!(message.describe(), "assistant message 1 of 4 (msg_1)");
    assert_eq!(found.result.expect("the reply is saved").document, DOCUMENT);

    let none = capture_transcript("{\"type\": \"user\"}\n", 1);
    assert_eq!(none.message, None);
    let fault = none.result.expect_err("no assistant text");
    assert_eq!(fault.fault, "no assistant text in the transcript");
    assert_eq!(fault.rule, "rule 1");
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

#[test]
fn capture_refuses_an_unknown_artefact_kind() {
    let fault = capture(
        &reply_with("summary", "[.mintswarm/job/outputs/summary.md]"),
        1,
    )
    .expect_err("an unknown kind");
    assert_eq!(fault.rule, "Result block");
    assert_eq!(fault.quote, CONTENT_RULE);
    assert_eq!(listed(&fault.fault).len(), 1, "{}", fault.fault);
}

#[test]
fn capture_refuses_a_block_without_exactly_one_output() {
    for outputs in ["[]", "[.mintswarm/job/outputs/plan.md, extra.md]"] {
        let fault = capture(&reply_with("plan", outputs), 1).expect_err(outputs);
        assert_eq!(fault.rule, "Result block");
        assert_eq!(fault.quote, CONTENT_RULE);
        assert_eq!(listed(&fault.fault).len(), 1, "{}", fault.fault);
    }
}

#[test]
fn capture_records_the_kind_path_and_sha256_of_the_saved_bytes() {
    let reply = reply_with("review", "[.mintswarm/job/outputs/review.md]")
        .replace('\n', "\r\n")
        .replacen("````\r\n", "\n\n````\r\n", 1);
    let captured = capture(&reply, 1).expect("the reply is saved");
    assert_eq!(captured.document, DOCUMENT);
    assert_eq!(
        captured.outcome.outputs,
        [StageOutput {
            kind: ArtefactKind::Review,
            path: ".mintswarm/job/outputs/review.md".into(),
            sha256: digest(captured.document.as_bytes()),
        }]
    );
    assert_eq!(captured.outcome.artefact, ArtefactKind::Review);
}

#[test]
fn capture_records_its_round() {
    let reply = reply_with("review", "[.mintswarm/job/outputs/review.md]");
    for round in [1, 2] {
        let captured = capture(&reply, round).expect("the reply is saved");
        assert_eq!(captured.outcome.round, round);
        let record: serde_json::Value = serde_json::from_str(&captured.record).unwrap();
        assert_eq!(record["round"], round);
        assert_eq!(
            record["outputs"][0]["path"],
            ".mintswarm/job/outputs/review.md"
        );
    }
}
