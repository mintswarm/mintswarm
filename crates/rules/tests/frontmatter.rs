//! `rules::frontmatter`: the document reader and its refusals by class, the renderer table with a
//! fixture key, the questions renderer's exact bullets over every kind and shape, with each
//! refusal by class, the envelope renderer's exact package and landing-comment lines, and the
//! related renderer's exact table and empty section, and the findings, responses and verification
//! renderers' exact sections over every severity and response value, with their empty sections
//! and refusals by class, a finding's route as its last line, the canonical human form of a `result` with and without an outcome
//! and artefacts, the forms of a `questions` and an `assumptions` as the header's question
//! bullets, with a bullet refusal by class, the form of an `access_request` with its strings
//! inert, the forms of a `gate_report` with gates and fenced output, keeping a tab and stripping
//! control characters, and without gates, and the exact forms of a `verdict` with and without safety verdicts, an
//! `approval_record` with and without a threshold, an `approval_package` with and without
//! bindings, a `candidate` with a multi-line diff whose backtick run lengthens the fence and whose
//! `\r` is cleaned, a `pr_ref`, a `refusal` of each kind, a `steer` with and without an edit time,
//! its multi-line text fenced with its backtick run, marker line and `\r` cleaned, and a
//! `review_result` with, with a routed and without findings, a `floor_record` with two hits, a detail's backtick
//! run lengthening its fence and its `\r` cleaned, and a clean one with no hits, a `ticket_refs`
//! with and without tickets, partial and not, and the exact forms of a `plan_data`, an
//! `analysis_data` and a `decomposition_data`, each full and with every list empty, with their
//! absent optional keys as `None.` paragraphs, a backtick and a line break in an inert string
//! made `'` and a space, and a `|` escaped only inside a related table cell, and the exact forms
//! of a `glossary_changes` with an entry and a removal, with a multi-line definition and empty,
//! of a `design_data`, full and with every list empty, and of an `address_data` with every
//! response and with none. The stored data document reader is checked over both forms: what each
//! accepts, the header beside the data included, and what each refuses, a `---` line in every
//! place the YAML parser itself takes one among it.

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::records::LayerStatus;
use mintswarm_proto::check::QuestionViolation;
use mintswarm_proto::frontmatter::FrontmatterError;
use mintswarm_rules::frontmatter::questions::QuestionRule;
use mintswarm_rules::frontmatter::{
    DataForm, Document, ReadError, RenderError, Renderers, read, read_data_document, render,
    render_with, split,
};
use mintswarm_rules::render::comment::{JudgementView, judgement_rows};
use serde_json::{Value, json};

const VALID: &str = "---\n\
status: complete\n\
artefact: plan\n\
reason: ''\n\
pr_title: 'feat(rules): a reader'\n\
footprint: { files: [crates/rules/src/frontmatter.rs], estimated_lines: 40, production_lines: 30 }\n\
size: { value: S, reasons: [One reader.] }\n\
glossary: { terms: [], remove: [] }\n\
---\n\
# Plan\n\
\n\
Body text.\n";

#[test]
fn a_valid_document_gives_its_frontmatter_and_body() {
    let document = read(VALID).expect("the document reads");
    assert_eq!(
        document.value,
        json!({
            "status": "complete",
            "artefact": "plan",
            "reason": "",
            "pr_title": "feat(rules): a reader",
            "footprint": {
                "files": ["crates/rules/src/frontmatter.rs"],
                "estimated_lines": 40,
                "production_lines": 30,
            },
            "size": { "value": "S", "reasons": ["One reader."] },
            "glossary": { "terms": [], "remove": [] },
        })
    );
    assert_eq!(document.body, "# Plan\n\nBody text.\n");
    assert_eq!(document.frontmatter.kind(), ArtefactKind::Plan);
}

#[test]
fn a_closing_line_at_the_end_gives_an_empty_body() {
    let text = "---\nstatus: complete\nartefact: review\nreason: ''\nfindings: []\n---";
    let document = read(text).expect("the document reads");
    assert_eq!(document.body, "");
    assert_eq!(
        split("---\na: 1\n---\n").expect("it splits"),
        ("a: 1\n", "")
    );
}

/// `read` on `text`, which must fail.
fn refused(text: &str) -> ReadError {
    read(text).expect_err("the document is refused")
}

#[test]
fn each_refusal_has_its_class() {
    assert_eq!(refused("# Plan\n"), ReadError::NoBlock);
    assert_eq!(refused(""), ReadError::NoBlock);
    assert_eq!(refused(&format!("\u{feff}{VALID}")), ReadError::NoBlock);
    assert_eq!(
        refused(&VALID.replacen("---\n", "---\r\n", 1)),
        ReadError::NoBlock
    );
    assert_eq!(
        refused("---\nstatus: complete\nartefact: plan\n"),
        ReadError::Unclosed
    );
    assert_eq!(
        refused("---\nstatus: complete\nartefact: plan\nreason: ''\n---\r\nbody\n"),
        ReadError::Unclosed
    );
    assert_eq!(
        refused("---\nstatus: complete\n---  \n"),
        ReadError::Unclosed
    );
    assert!(matches!(
        refused("---\nstatus: [complete\n---\n"),
        ReadError::Yaml(_)
    ));
    assert_eq!(
        refused("---\n---\nbody\n"),
        ReadError::Schema(FrontmatterError::NotMapping)
    );
    assert_eq!(
        refused("---\n- status\n---\n"),
        ReadError::Schema(FrontmatterError::NotMapping)
    );
    assert_eq!(
        refused("---\nstatus: complete\nreason: ''\n---\n"),
        ReadError::NoArtefact
    );
    assert_eq!(
        refused("---\nstatus: complete\nartefact: 3\nreason: ''\n---\n"),
        ReadError::NoArtefact
    );
    assert_eq!(
        refused("---\nstatus: complete\nartefact: memo\nreason: ''\n---\n"),
        ReadError::UnknownArtefact {
            name: "memo".to_owned()
        }
    );
    assert_eq!(
        refused("---\nstatus: complete\nartefact: decision\nreason: ''\n---\n"),
        ReadError::Schema(FrontmatterError::NoFrontmatter {
            kind: ArtefactKind::Decision
        })
    );
    assert!(matches!(
        refused("---\nstatus: complete\nartefact: design\nreason: ''\nsize: L\n---\n"),
        ReadError::Schema(FrontmatterError::UnknownKey { .. })
    ));
    assert!(matches!(
        refused("---\nstatus: done\nartefact: design\nreason: ''\n---\n"),
        ReadError::Schema(FrontmatterError::Header(_))
    ));
    assert!(matches!(
        refused("---\nstatus: complete\nartefact: design\nreason: |\n  one\n  two\n---\n"),
        ReadError::Schema(FrontmatterError::LineBreak { .. })
    ));
    assert!(matches!(
        refused("---\nstatus: complete\nartefact: design\nreason: ''\n---\n"),
        ReadError::Schema(FrontmatterError::Data(_))
    ));
    assert!(matches!(
        refused(
            "---\nstatus: complete\nartefact: design\nreason: ''\n\
             glossary: { terms: [{ term: bee, definition: Pushes. }] }\n---\n"
        ),
        ReadError::Schema(FrontmatterError::Data(_))
    ));
}

/// A fixture renderer: the document's `reason`.
fn reason(document: &Document) -> Result<String, RenderError> {
    Ok(format!("{}\n", document.frontmatter.header().reason))
}

#[test]
fn a_registered_key_dispatches_to_its_renderer() {
    let document =
        read("---\nstatus: failed\nartefact: plan\nreason: it broke\n---\n").expect("it reads");
    let renderers = Renderers::default().with("fixture", reason);
    assert_eq!(
        renderers.keys().collect::<Vec<_>>(),
        [
            "envelope",
            "findings",
            "fixture",
            "questions",
            "related",
            "responses",
            "verification"
        ]
    );
    assert_eq!(
        render_with(&renderers, &document, "fixture").expect("it renders"),
        "it broke\n"
    );
    assert!(matches!(
        render_with(&renderers, &document, "other"),
        Err(RenderError::UnknownKey { key, known }) if key == "other" && known == ["envelope", "findings", "fixture", "questions", "related", "responses", "verification"]
    ));
    assert!(matches!(
        render(&document, "fixture"),
        Err(RenderError::UnknownKey { .. })
    ));
    assert_eq!(render(&document, "questions").expect("no questions"), "");
}

/// A design document holding `questions`, written as JSON, which is YAML.
fn with_questions(questions: &Value) -> Document {
    let frontmatter = json!({
        "status": "needs_input",
        "artefact": "design",
        "reason": "",
        "questions": questions,
        "glossary": { "terms": [], "remove": [] },
    });
    read(&format!("---\n{frontmatter}\n---\n# Design\n")).expect("the document reads")
}

/// The questions of `questions` rendered.
fn bullets(questions: &Value) -> String {
    render(&with_questions(questions), "questions").expect("the questions render")
}

/// The rule the first refused question of `questions` breaks.
fn rule(questions: &Value) -> QuestionRule {
    match render(&with_questions(questions), "questions") {
        Err(RenderError::Question { rule, .. }) => rule,
        other => panic!("expected a question refusal, got {other:?}"),
    }
}

/// Two options, `a` with a trade-off and `b` without.
fn two() -> Value {
    json!([
        { "id": "a", "label": "Domain", "consequence": "one place", "trade_off": "domain grows" },
        { "id": "b", "label": "Rules", "consequence": "no domain change" }
    ])
}

/// Three options without trade-offs.
fn three() -> Value {
    json!([
        { "id": "a", "label": "Domain", "consequence": "one place" },
        { "id": "b", "label": "Rules", "consequence": "beside the reader" },
        { "id": "c", "label": "Runner", "consequence": "no library change" }
    ])
}

/// A question `q1` of `kind` and `shape`, with `extra` keys merged in.
fn question(kind: &str, shape: &str, extra: Value) -> Value {
    let mut question = json!({
        "id": "q1",
        "kind": kind,
        "question": "Which way?",
        "why": "It decides the layout.",
        "shape": shape,
    });
    for (key, value) in extra.as_object().expect("an object") {
        question[key] = value.clone();
    }
    question
}

#[test]
fn must_decide_renders_in_every_shape() {
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "one",
            json!({ "options": two() })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place; domain grows · (b) Rules: no domain change\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "one",
            json!({ "options": two(), "recommendation": { "choice": ["b"], "reason": "Smaller." } })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place; domain grows · (b) Rules: no domain change\n\
         \x20 - Recommendation: (b) Rules\n\
         \x20 - Reason: Smaller.\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "several",
            json!({ "options": three() })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place · (b) Rules: beside the reader · (c) Runner: no library change\n\
         \x20 - Shape: several\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "several",
            json!({ "options": three(), "recommendation": { "choice": ["a", "c"], "reason": "Both." } })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place · (b) Rules: beside the reader · (c) Runner: no library change\n\
         \x20 - Recommendation: (a) (c) Domain · Runner\n\
         \x20 - Reason: Both.\n\
         \x20 - Shape: several\n"
    );
    assert_eq!(
        bullets(&json!([question("must_decide", "yes_no", json!({}))])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "yes_no",
            json!({ "recommendation": { "choice": ["no"], "reason": "Not now." } })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Recommendation: no\n\
         \x20 - Reason: Not now.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question("must_decide", "open", json!({}))])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "open",
            json!({ "recommendation": { "answer": "Ask the owner", "reason": "They know." } })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Recommendation: Ask the owner\n\
         \x20 - Reason: They know.\n"
    );
}

#[test]
fn recommended_renders_in_every_shape() {
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "one",
            json!({ "options": two(), "recommendation": { "choice": ["a"], "reason": "One place." } })
        )])),
        "- **Recommended:** Which way? → (a) Domain\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place; domain grows · (b) Rules: no domain change\n\
         \x20 - Reason: One place.\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "several",
            json!({ "options": three(), "recommendation": { "choice": ["b", "c"], "reason": "Both." } })
        )])),
        "- **Recommended:** Which way? → (b) (c) Rules · Runner\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place · (b) Rules: beside the reader · (c) Runner: no library change\n\
         \x20 - Reason: Both.\n\
         \x20 - Shape: several\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "yes_no",
            json!({ "recommendation": { "choice": ["yes"], "reason": "Safe." } })
        )])),
        "- **Recommended:** Which way? → yes\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Reason: Safe.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "open",
            json!({ "recommendation": { "answer": "Keep both", "reason": "Cheap." } })
        )])),
        "- **Recommended:** Which way? → Keep both\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Reason: Cheap.\n"
    );
}

#[test]
fn assumption_renders_in_every_shape_it_takes() {
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "one",
            json!({ "options": two(), "recommendation": { "choice": ["a"], "reason": "One place." } })
        )])),
        "- **Assumption:** Which way? → (a) Domain: one place; domain grows\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Alternatives: (b) Rules: no domain change\n\
         \x20 - Reason: One place.\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "several",
            json!({ "options": three(), "recommendation": { "choice": ["a", "b"], "reason": "Both." } })
        )])),
        "- **Assumption:** Which way? → (a) Domain: one place · (b) Rules: beside the reader\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Alternatives: (c) Runner: no library change\n\
         \x20 - Reason: Both.\n\
         \x20 - Shape: several\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "yes_no",
            json!({ "recommendation": { "choice": ["no"], "reason": "Not now." } })
        )])),
        "- **Assumption:** Which way? → no\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Alternatives: yes\n\
         \x20 - Reason: Not now.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "one",
            json!({
                "options": [{ "id": "a", "label": "Domain", "consequence": "one place" }],
                "recommendation": { "choice": ["a"], "reason": "Only one." }
            })
        )])),
        "- **Assumption:** Which way? → (a) Domain: one place\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Reason: Only one.\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "several",
            json!({ "options": two(), "recommendation": { "choice": ["a", "b"], "reason": "Both." } })
        )])),
        "- **Assumption:** Which way? → (a) Domain: one place; domain grows · (b) Rules: no domain change\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Reason: Both.\n\
         \x20 - Shape: several\n"
    );
}

#[test]
fn references_render_with_and_without_lines() {
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "open",
            json!({ "references": [
                { "kind": "file", "target": "crates/rules/src/lib.rs", "lines": "40-72" },
                { "kind": "artefact", "target": "plan", "lines": "12" },
                { "kind": "ticket", "target": "#884" },
                { "kind": "design", "target": "§7" },
                { "kind": "answer", "target": "analysis/q2" },
                { "kind": "url", "target": "https://example.com/a:1" }
            ] })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - References: file crates/rules/src/lib.rs:40-72 · artefact plan:12 · ticket #884 · \
         design §7 · answer analysis/q2 · url https://example.com/a:1\n"
    );
}

#[test]
fn several_questions_render_in_order() {
    let mut second = question(
        "assumption",
        "yes_no",
        json!({ "recommendation": { "choice": ["yes"], "reason": "Safe." } }),
    );
    second["id"] = json!("q2");
    second["question"] = json!("Refuse it?");
    assert_eq!(
        bullets(&json!([question("must_decide", "open", json!({})), second])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         - **Assumption:** Refuse it? → yes\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Alternatives: no\n\
         \x20 - Reason: Safe.\n\
         \x20 - Shape: yes_no\n"
    );
}

#[test]
fn no_questions_render_as_nothing() {
    assert_eq!(bullets(&json!([])), "");
}

/// A `must_decide` `one` question whose first option is `option`.
fn with_option(option: Value) -> Value {
    json!([question(
        "must_decide",
        "one",
        json!({ "options": [option, { "id": "b", "label": "Rules", "consequence": "beside" }] })
    )])
}

/// A `must_decide` `open` question with the one reference `target`.
fn with_reference(target: Value) -> Value {
    json!([question(
        "must_decide",
        "open",
        json!({ "references": [target] })
    )])
}

#[test]
fn each_question_refusal_has_its_class() {
    assert!(matches!(
        rule(&json!([question(
            "assumption",
            "open",
            json!({ "recommendation": { "answer": "x", "reason": "y" } })
        )])),
        QuestionRule::Violation(QuestionViolation::AssumptionOpen { .. })
    ));
    let mut misnumbered = question("must_decide", "open", json!({}));
    misnumbered["id"] = json!("q2");
    assert_eq!(
        rule(&json!([misnumbered])),
        QuestionRule::IdOrder {
            expected: "q1".to_owned()
        }
    );
    let mut arrow = question("must_decide", "open", json!({}));
    arrow["question"] = json!("This → that?");
    assert_eq!(rule(&json!([arrow])), QuestionRule::ArrowInQuestion);

    let option = |id: &str, label: &str, consequence: &str| json!({ "id": id, "label": label, "consequence": consequence });
    let a = || "a".to_owned();
    assert_eq!(
        rule(&with_option(option("A", "Domain", "here"))),
        QuestionRule::OptionId {
            option: "A".to_owned()
        }
    );
    assert!(matches!(
        rule(&with_option(option("a", "", "here"))),
        QuestionRule::Violation(QuestionViolation::LabelForm { .. })
    ));
    assert_eq!(
        rule(&with_option(option("a", "Domain", " "))),
        QuestionRule::EmptyOptionField { option: a() }
    );
    assert_eq!(
        rule(&with_option(
            json!({ "id": "a", "label": "Domain", "consequence": "here", "trade_off": "" })
        )),
        QuestionRule::EmptyOptionField { option: a() }
    );
    assert_eq!(
        rule(&with_option(option("a", "Domain: reader", "here"))),
        QuestionRule::LabelColon { option: a() }
    );
    assert_eq!(
        rule(&with_option(option("a", "(b) Domain", "here"))),
        QuestionRule::LabelLetters { option: a() }
    );
    assert_eq!(
        rule(&with_option(option("a", "Domain", "here; there"))),
        QuestionRule::ConsequenceSemicolon { option: a() }
    );
    assert_eq!(
        rule(&with_option(option("a", "Domain · Rules", "here"))),
        QuestionRule::OptionSeparator { option: a() }
    );
    assert_eq!(
        rule(&with_option(
            json!({ "id": "a", "label": "Domain", "consequence": "here", "trade_off": "x · y" })
        )),
        QuestionRule::OptionSeparator { option: a() }
    );

    assert_eq!(
        rule(&json!([question(
            "recommended",
            "one",
            json!({ "options": two(), "recommendation": { "choice": ["a"], "reason": "" } })
        )])),
        QuestionRule::EmptyReason
    );
    assert_eq!(
        rule(&json!([question(
            "recommended",
            "open",
            json!({ "recommendation": { "reason": "Cheap." } })
        )])),
        QuestionRule::EmptyAnswer
    );
    assert_eq!(
        rule(&json!([question(
            "must_decide",
            "open",
            json!({ "recommendation": { "answer": " ", "reason": "Cheap." } })
        )])),
        QuestionRule::EmptyAnswer
    );

    assert_eq!(
        rule(&with_reference(json!({ "kind": "ticket", "target": "" }))),
        QuestionRule::EmptyTarget
    );
    assert_eq!(
        rule(&with_reference(json!({ "kind": "url", "target": "a · b" }))),
        QuestionRule::TargetSeparator
    );
    assert_eq!(
        rule(&with_reference(
            json!({ "kind": "ticket", "target": "#884", "lines": "4" })
        )),
        QuestionRule::LinesKind
    );
    for lines in ["40-", "a", "", "-4", "4-5-6"] {
        assert_eq!(
            rule(&with_reference(
                json!({ "kind": "file", "target": "a.rs", "lines": lines })
            )),
            QuestionRule::LinesForm,
            "{lines:?}"
        );
    }
    assert_eq!(
        rule(&with_reference(
            json!({ "kind": "artefact", "target": "plan:40-72" })
        )),
        QuestionRule::TargetEndsInLines
    );

    assert_eq!(
        rule(&json!([question(
            "assumption",
            "one",
            json!({ "options": two(), "recommendation": { "choice": ["b"], "reason": "Smaller." } })
        )])),
        QuestionRule::ChosenNotFirst
    );
    assert_eq!(
        rule(&json!([question(
            "assumption",
            "several",
            json!({ "options": three(), "recommendation": { "choice": ["b", "a"], "reason": "Both." } })
        )])),
        QuestionRule::ChosenNotFirst
    );
}

/// The `yes` and `no` options, rated `yes` and `no` when given.
fn yes_no(ratings: Option<(u32, u32)>) -> Value {
    let mut options = json!([
        { "id": "yes", "label": "Yes", "consequence": "refuse" },
        { "id": "no", "label": "No", "consequence": "accept" }
    ]);
    if let Some((yes, no)) = ratings {
        options[0]["recommended"] = json!(yes);
        options[1]["recommended"] = json!(no);
    }
    options
}

#[test]
fn a_listed_yes_no_renders_like_other_options() {
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "yes_no",
            json!({ "options": yes_no(None) })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (yes) Yes: refuse · (no) No: accept\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "yes_no",
            json!({
                "options": yes_no(Some((30, 70))),
                "recommendation": { "choice": ["no"], "reason": "Not now." }
            })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (yes) Yes: refuse · (no) No: accept\n\
         \x20 - Recommendation: (no) No\n\
         \x20 - Confidence: 30% · 70%\n\
         \x20 - Reason: Not now.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "yes_no",
            json!({
                "options": yes_no(None),
                "recommendation": { "choice": ["yes"], "reason": "Safe." }
            })
        )])),
        "- **Recommended:** Which way? → (yes) Yes\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (yes) Yes: refuse · (no) No: accept\n\
         \x20 - Reason: Safe.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "yes_no",
            json!({
                "options": yes_no(Some((80, 20))),
                "recommendation": { "choice": ["yes"], "reason": "Safe." }
            })
        )])),
        "- **Recommended:** Which way? → (yes) Yes\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (yes) Yes: refuse · (no) No: accept\n\
         \x20 - Confidence: 80% · 20%\n\
         \x20 - Reason: Safe.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "yes_no",
            json!({
                "options": yes_no(None),
                "recommendation": { "choice": ["yes"], "reason": "Safe." }
            })
        )])),
        "- **Assumption:** Which way? → (yes) Yes: refuse\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Alternatives: (no) No: accept\n\
         \x20 - Reason: Safe.\n\
         \x20 - Shape: yes_no\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "assumption",
            "yes_no",
            json!({
                "options": yes_no(Some((10, 90))),
                "recommendation": { "choice": ["no"], "reason": "Not now." }
            })
        )])),
        "- **Assumption:** Which way? → (no) No: accept\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Alternatives: (yes) Yes: refuse\n\
         \x20 - Confidence: 90% · 10%\n\
         \x20 - Reason: Not now.\n\
         \x20 - Shape: yes_no\n"
    );
}

/// `three()` rated `a`, `b` and `c` in turn.
fn three_rated(a: u32, b: u32, c: u32) -> Value {
    let mut options = three();
    for (index, rating) in [a, b, c].into_iter().enumerate() {
        options[index]["recommended"] = json!(rating);
    }
    options
}

#[test]
fn a_saved_reply_shows_the_ratings_of_its_assumption() {
    let document = r"---
status: complete
artefact: design
reason: ''
glossary: { terms: [], remove: [] }
questions:
  - id: q1
    kind: assumption
    question: Which crate holds the reader?
    why: It decides the reviewers.
    shape: one
    options:
      - { id: a, label: Domain, consequence: one place, recommended: 70 }
      - { id: b, label: Rules, consequence: beside the renderer, recommended: 20 }
      - { id: c, label: Runner, consequence: no library change, recommended: 10 }
    recommendation: { choice: [a], reason: The types live in domain. }
---
# Design
";
    let saved = mintswarm_rules::output::capture(
        &format!("````markdown\n{document}````\n"),
        1,
        ".mintswarm/job/outputs/design.md",
    )
    .expect("the reply is saved");
    let read_back = read(&saved.document).expect("the saved document reads");
    assert_eq!(
        render(&read_back, "questions").expect("the questions render"),
        "- **Assumption:** Which crate holds the reader? → (a) Domain: one place\n\
         \x20 - Why: It decides the reviewers.\n\
         \x20 - Alternatives: (b) Rules: beside the renderer · (c) Runner: no library change\n\
         \x20 - Confidence: 70% · 20% · 10%\n\
         \x20 - Reason: The types live in domain.\n"
    );
}

#[test]
fn a_rated_several_and_a_rated_open_show_their_confidence() {
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "several",
            json!({
                "options": three_rated(60, 10, 70),
                "recommendation": { "choice": ["c", "a"], "reason": "Both." }
            })
        )])),
        "- **Recommended:** Which way? → (a) (c) Domain · Runner\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place · (b) Rules: beside the reader · (c) Runner: no library change\n\
         \x20 - Confidence: 60% · 10% · 70%\n\
         \x20 - Reason: Both.\n\
         \x20 - Shape: several\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "recommended",
            "open",
            json!({
                "recommendation": { "answer": "Keep both", "reason": "Cheap.", "confidence": 65 }
            })
        )])),
        "- **Recommended:** Which way? → Keep both\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Confidence: 65%\n\
         \x20 - Reason: Cheap.\n"
    );
    assert_eq!(
        bullets(&json!([question(
            "must_decide",
            "one",
            json!({ "options": three_rated(50, 30, 20) })
        )])),
        "- **Must decide:** Which way?\n\
         \x20 - Why: It decides the layout.\n\
         \x20 - Options: (a) Domain: one place · (b) Rules: beside the reader · (c) Runner: no library change\n\
         \x20 - Confidence: 50% · 30% · 20%\n"
    );
}

#[test]
fn an_unrated_question_has_no_confidence_line() {
    let several = question(
        "recommended",
        "several",
        json!({ "options": three(), "recommendation": { "choice": ["a", "c"], "reason": "Both." } }),
    );
    let mut open = question(
        "recommended",
        "open",
        json!({ "recommendation": { "answer": "Keep both", "reason": "Cheap." } }),
    );
    open["id"] = json!("q2");
    let rendered = bullets(&json!([several, open]));
    assert!(!rendered.contains("Confidence:"), "{rendered}");
}

#[test]
fn a_refusal_names_the_question() {
    let mut second = question("must_decide", "open", json!({}));
    second["id"] = json!("q3");
    assert!(matches!(
        render(
            &with_questions(&json!([question("must_decide", "open", json!({})), second])),
            "questions"
        ),
        Err(RenderError::Question { id, .. }) if id == "q3"
    ));
}

// --- the envelope renderer -----------------------------------------------------------------------

/// A fixture assessment: needs-review, one authority trigger and two doubts.
const ASSESSMENT: &str = "---\n\
status: complete\n\
artefact: assessment\n\
questions: []\n\
reason: ''\n\
envelope:\n\
\x20 confidence: 72\n\
\x20 band: needs-review\n\
\x20 hard_triggers: [credentials]\n\
\x20 reason: The plan adds a token to the runner.\n\
\x20 doubts:\n\
\x20   - statement: The token may reach project code.\n\
\x20     consequence: A leaked credential.\n\
\x20     resolution: Read the runner's environment handling.\n\
\x20   - statement: The gate may not cover it.\n\
\x20     consequence: A broken gate lands.\n\
\x20     resolution: Run the gate.\n\
---\n\
# Assessment: a plan\n\
\n\
The judgement.\n";

/// A fixture landing document: likely-safe with one doubt and no trigger.
const LANDING: &str = "---\n\
status: complete\n\
artefact: landing\n\
questions: []\n\
reason: ''\n\
envelope:\n\
\x20 confidence: 88\n\
\x20 band: likely-safe\n\
\x20 reason: Every criterion is met inside the footprint.\n\
\x20 doubts:\n\
\x20   - { statement: The stub is right., consequence: A wrong merge., resolution: Read it. }\n\
---\n\
# Landing: a change\n\
\n\
The judgement.\n";

#[test]
fn the_envelope_renders_the_package_lines_of_an_assessment() {
    let document = read(ASSESSMENT).expect("the assessment reads");
    assert_eq!(
        render(&document, "envelope").expect("it renders"),
        "- **Confidence:** `Needs review · 72`, `The plan adds a token to the runner.`\n\
         - **Hard triggers:** `credentials`\n\
         - **Doubt:** `The token may reach project code.`; if wrong: `A leaked credential.`; \
         resolved by: `Read the runner's environment handling.`\n\
         - **Doubt:** `The gate may not cover it.`; if wrong: `A broken gate lands.`; resolved \
         by: `Run the gate.`\n"
    );
}

#[test]
fn the_envelope_renders_the_landing_comment_lines() {
    let document = read(LANDING).expect("the landing document reads");
    assert_eq!(
        render(&document, "envelope").expect("it renders"),
        "- **Confidence:** `Likely safe · 88`, `Every criterion is met inside the footprint.`\n\
         - **Hard triggers:** none\n\
         - **Doubt:** `The stub is right.`; if wrong: `A wrong merge.`; resolved by: `Read it.`\n"
    );
}

#[test]
fn each_doubt_row_is_the_row_the_comments_write() {
    for text in [ASSESSMENT, LANDING] {
        let document = read(text).expect("the document reads");
        let envelope = document.frontmatter.envelope().expect("an envelope");
        let reasons = [envelope.reason.clone()];
        let view = JudgementView {
            status: LayerStatus::Usable,
            band: Some(envelope.band),
            confidence: Some(envelope.confidence),
            hard_triggers: &envelope.hard_triggers,
            doubts: &envelope.doubts,
            reasons: &reasons,
        };
        let comment: Vec<String> = judgement_rows(view, 80, "", &[])
            .into_iter()
            .filter(|row| row.starts_with("- **Doubt:**"))
            .collect();
        let rendered = render(&document, "envelope").expect("it renders");
        let package: Vec<&str> = rendered
            .lines()
            .filter(|row| row.starts_with("- **Doubt:**"))
            .collect();
        assert_eq!(package, comment);
        assert_eq!(package.len(), envelope.doubts.len());
        assert!(!envelope.doubts.is_empty());
    }
}

#[test]
fn a_document_without_an_envelope_renders_nothing() {
    let failed =
        read("---\nstatus: failed\nartefact: assessment\nreason: an input is missing\n---\n")
            .expect("a failed assessment reads");
    assert_eq!(render(&failed, "envelope"), Err(RenderError::NoEnvelope));
    let plan = read(VALID).expect("the plan reads");
    assert_eq!(render(&plan, "envelope"), Err(RenderError::NoEnvelope));
}

/// The table two rows render as; the second row's `|` is escaped and its backticks become `'`.
const RELATED_TABLE: &str = "## Related\n\
\n\
| Item | Relation | Evidence |\n\
| --- | --- | --- |\n\
| #12 | depends_on | It needs the store. |\n\
| acme/tools#3 | overlaps | Reads 'a \\| b' the same way. |\n";

/// The two related rows, as YAML lines.
const RELATED_ROWS: &str = "related:\n\
\x20 - { item: \"#12\", relation: depends_on, evidence: It needs the store. }\n\
\x20 - { item: \"acme/tools#3\", relation: overlaps, evidence: \"Reads `a | b` the same way.\" }\n";

/// A plan's footprint and size, as YAML lines.
const PLAN_DATA: &str = "footprint: { files: [crates/rules/src/lib.rs], estimated_lines: 10, \
    production_lines: 10 }\n\
    size: { value: XS, reasons: [One file.] }\n\
    glossary: { terms: [], remove: [] }\n";

#[test]
fn the_related_list_of_a_plan_renders_as_a_table() {
    let plan = read(&format!(
        "---\nstatus: complete\nartefact: plan\nreason: ''\n{RELATED_ROWS}{PLAN_DATA}---\n# Plan\n"
    ))
    .expect("the plan reads");
    assert_eq!(render(&plan, "related").expect("it renders"), RELATED_TABLE);
}

#[test]
fn the_related_list_of_a_decomposition_renders_as_a_table() {
    let decomposition = read(&format!(
        "---\nstatus: complete\nartefact: decomposition\nreason: ''\n\
         children:\n  - {{ key: a, kind: implementation, title: A child }}\n{RELATED_ROWS}---\n"
    ))
    .expect("the decomposition reads");
    assert_eq!(
        render(&decomposition, "related").expect("it renders"),
        RELATED_TABLE
    );
}

#[test]
fn an_empty_or_absent_related_list_renders_as_none() {
    for related in ["related: []\n", "related: null\n", ""] {
        let analysis = read(&format!(
            "---\nstatus: complete\nartefact: analysis\nreason: ''\n\
             split: {{ proposed: false, reason: none, finding: '' }}\n\
             size: {{ value: M, reasons: [One reason.] }}\n\
             short_title: Related list\nglossary: {{ terms: [], remove: [] }}\n{related}---\n"
        ))
        .expect("the analysis reads");
        assert_eq!(
            render(&analysis, "related").expect("it renders"),
            "## Related\n\nNone.\n",
            "{related:?}"
        );
    }
}

#[test]
fn a_kind_without_a_related_list_is_refused() {
    let review = read("---\nstatus: complete\nartefact: review\nreason: ''\nfindings: []\n---\n")
        .expect("the review reads");
    assert_eq!(render(&review, "related"), Err(RenderError::NoRelated));
}

/// A review with one finding per severity; the second's backticks become `'`.
const REVIEW: &str = "---\n\
status: complete\n\
artefact: review\n\
reason: ''\n\
findings:\n\
\x20 - { id: F1, severity: blocker, location: 'crates/a.rs:1', claim: It breaks., evidence: A test fails., suggested_fix: Fix it. }\n\
\x20 - { id: F2, severity: major, location: crates/b.rs, claim: 'It reads `x`.', evidence: The read., suggested_fix: Change it. }\n\
\x20 - { id: F3, severity: minor, location: docs/a.md, claim: It is stale., evidence: The text., suggested_fix: Update it. }\n\
\x20 - { id: F4, severity: nit, location: docs/b.md, claim: A typo., evidence: The word., suggested_fix: Spell it. }\n\
---\n\
# Review\n";

#[test]
fn findings_render_one_bullet_per_finding_over_every_severity() {
    let review = read(REVIEW).expect("the review reads");
    assert_eq!(
        render(&review, "findings").expect("it renders"),
        "## Findings\n\
         \n\
         - **F1** · `blocker` · `crates/a.rs:1`: It breaks.\n\
         \x20 - Evidence: A test fails.\n\
         \x20 - Fix: Fix it.\n\
         - **F2** · `major` · `crates/b.rs`: It reads 'x'.\n\
         \x20 - Evidence: The read.\n\
         \x20 - Fix: Change it.\n\
         - **F3** · `minor` · `docs/a.md`: It is stale.\n\
         \x20 - Evidence: The text.\n\
         \x20 - Fix: Update it.\n\
         - **F4** · `nit` · `docs/b.md`: A typo.\n\
         \x20 - Evidence: The word.\n\
         \x20 - Fix: Spell it.\n"
    );
}

#[test]
fn a_routed_finding_renders_its_route_last() {
    let routed = REVIEW.replace(
        "suggested_fix: Fix it. }",
        "suggested_fix: Fix it., route: analysis }",
    );
    let review = read(&routed).expect("the review reads");
    let rendered = render(&review, "findings").expect("it renders");
    assert!(
        rendered.contains("  - Fix: Fix it.\n  - Route: `analysis`\n- **F2**"),
        "{rendered}"
    );
    assert_eq!(rendered.matches("Route:").count(), 1, "{rendered}");
}

/// An address round with every response, a fixed one with and one without a commit.
const ADDRESS: &str = "---\n\
status: complete\n\
artefact: address\n\
reason: ''\n\
responses:\n\
\x20 - { finding: F1, response: fixed, commit: abc1234, detail: Fixed the read. }\n\
\x20 - { finding: F2, response: fixed, detail: Fixed in the staged work. }\n\
\x20 - { finding: F3, response: disputed, detail: 'It holds: a | b.' }\n\
\x20 - { finding: F4, response: left, detail: Below the setting. }\n\
---\n\
# Address round 1\n";

#[test]
fn responses_render_as_a_table_over_every_response() {
    let address = read(ADDRESS).expect("the address round reads");
    assert_eq!(
        render(&address, "responses").expect("it renders"),
        "## Responses\n\
         \n\
         | Finding | Response | Commit | Detail |\n\
         | --- | --- | --- | --- |\n\
         | F1 | fixed | `abc1234` | Fixed the read. |\n\
         | F2 | fixed | — | Fixed in the staged work. |\n\
         | F3 | disputed | — | It holds: a \\| b. |\n\
         | F4 | left | — | Below the setting. |\n"
    );
}

#[test]
fn verification_renders_as_a_table() {
    let handoff = read(
        "---\nstatus: complete\nartefact: handoff\nreason: ''\n\
         verification:\n\
         \x20 - { criterion: The schema holds the list., evidence: '`check` passes.' }\n\
         \x20 - { criterion: It renders., evidence: 'A test: a | b.' }\n---\n# Handoff\n",
    )
    .expect("the handoff reads");
    assert_eq!(
        render(&handoff, "verification").expect("it renders"),
        "## Verification\n\
         \n\
         | Acceptance criterion | How it is met |\n\
         | --- | --- |\n\
         | The schema holds the list. | 'check' passes. |\n\
         | It renders. | A test: a \\| b. |\n"
    );
}

#[test]
fn empty_loop_lists_render_as_none() {
    for (kind, key, heading) in [
        ("review", "findings", "Findings"),
        ("address", "responses", "Responses"),
        ("handoff", "verification", "Verification"),
    ] {
        let empty = read(&format!(
            "---\nstatus: complete\nartefact: {kind}\nreason: ''\n{key}: []\n---\n"
        ))
        .expect("an empty list reads");
        let failed = read(&format!(
            "---\nstatus: failed\nartefact: {kind}\nreason: An input is missing.\n---\n"
        ))
        .expect("a failed reply reads without its list");
        for document in [empty, failed] {
            assert_eq!(
                render(&document, key).expect("it renders"),
                format!("## {heading}\n\nNone.\n")
            );
        }
    }
}

#[test]
fn other_kinds_carry_no_loop_list() {
    let plan = read(VALID).expect("the plan reads");
    assert_eq!(render(&plan, "findings"), Err(RenderError::NoFindings));
    assert_eq!(render(&plan, "responses"), Err(RenderError::NoResponses));
    assert_eq!(
        render(&plan, "verification"),
        Err(RenderError::NoVerification)
    );
    let review = read(REVIEW).expect("the review reads");
    assert_eq!(render(&review, "responses"), Err(RenderError::NoResponses));
}

#[test]
fn a_review_without_findings_is_refused() {
    assert!(matches!(
        refused("---\nstatus: complete\nartefact: review\nreason: ''\n---\n# Review\n"),
        ReadError::Schema(FrontmatterError::Data(_))
    ));
}

/// The canonical human form of the `result` `value`, read through `read_data`.
fn result_form(value: Value) -> String {
    let data = mintswarm_proto::frontmatter::read_data(ArtefactKind::Result, value)
        .expect("the result reads");
    mintswarm_rules::frontmatter::human_form::render(&data).expect("the result renders")
}

#[test]
fn a_complete_result_renders_its_status_outcome_and_artefacts() {
    let form = result_form(json!({
        "status": "complete",
        "outcome": "change",
        "artefacts": [
            { "kind": "plan", "name": "plan" },
            { "kind": "release_notes", "name": "the `notes`" },
        ],
    }));
    assert_eq!(
        form,
        "**Status:** complete\n\n\
         **Outcome:** change\n\n\
         **Artefacts:**\n\n\
         - plan (plan)\n\
         - the 'notes' (release_notes)\n"
    );
}

#[test]
fn a_suspended_result_without_artefacts_renders_none() {
    assert_eq!(
        result_form(json!({ "status": "suspended" })),
        "**Status:** suspended\n\n**Artefacts:** None.\n"
    );
    assert_eq!(
        result_form(json!({ "status": "cannot_proceed", "artefacts": [] })),
        "**Status:** cannot_proceed\n\n**Artefacts:** None.\n"
    );
}

/// The canonical human form of a `kind` document holding `questions` under `key`, read through
/// `read_data`.
fn question_form(kind: ArtefactKind, key: &str, questions: &Value) -> Result<String, RenderError> {
    let data = mintswarm_proto::frontmatter::read_data(kind, json!({ key: questions }))
        .expect("the question list reads");
    mintswarm_rules::frontmatter::human_form::render(&data)
}

#[test]
fn the_question_forms_are_the_header_bullets() {
    let assumptions = json!([
        question(
            "assumption",
            "one",
            json!({ "options": two(), "recommendation": { "choice": ["a"], "reason": "One place." } }),
        ),
        {
            "id": "q2",
            "kind": "assumption",
            "question": "Refuse it?",
            "why": "It decides what the reader accepts.",
            "shape": "yes_no",
            "recommendation": { "choice": ["yes"], "reason": "One byte form." },
            "references": [{ "kind": "file", "target": "crates/domain/src/frontmatter.rs", "lines": "40-72" }],
        },
    ]);
    let mut questions = assumptions.clone();
    questions[0] = question(
        "must_decide",
        "several",
        json!({ "options": three(), "recommendation": { "choice": ["a", "c"], "reason": "Both." } }),
    );
    for (kind, key, list) in [
        (ArtefactKind::Questions, "questions", &questions),
        (ArtefactKind::Assumptions, "assumptions", &assumptions),
    ] {
        let header = bullets(list);
        assert!(!header.is_empty(), "{key}");
        let typed: Vec<mintswarm_proto::runner::v1::Question> = list
            .as_array()
            .expect("a list")
            .iter()
            .map(|item| {
                mintswarm_proto::serde_naming::from_value(
                    item,
                    mintswarm_proto::serde_naming::Read::Strict,
                )
                .expect("the question reads")
            })
            .collect();
        assert_eq!(
            question_form(kind, key, list).expect("the form renders"),
            header,
            "{key}"
        );
        assert_eq!(
            mintswarm_rules::frontmatter::questions::bullets(&typed).expect("the bullets render"),
            header,
            "{key}"
        );
        assert_eq!(
            question_form(kind, key, &json!([])).expect("an empty form renders"),
            "",
            "{key}"
        );
    }
}

#[test]
fn a_question_form_refuses_a_bullet_rule_by_class() {
    let mut item = question(
        "assumption",
        "one",
        json!({ "options": two(), "recommendation": { "choice": ["a"], "reason": "One place." } }),
    );
    item["id"] = json!("q7");
    for (kind, key) in [
        (ArtefactKind::Questions, "questions"),
        (ArtefactKind::Assumptions, "assumptions"),
    ] {
        assert!(
            matches!(
                question_form(kind, key, &json!([item])),
                Err(RenderError::Question { ref id, rule: QuestionRule::IdOrder { ref expected } })
                    if id == "q7" && expected == "q1"
            ),
            "{key}"
        );
    }
}

/// The canonical human form of the data-only `kind` read from `value`.
fn data_form(kind: ArtefactKind, value: Value) -> String {
    let data = mintswarm_proto::frontmatter::read_data(kind, value).expect("the document reads");
    mintswarm_rules::frontmatter::human_form::render(&data).expect("the document renders")
}

#[test]
fn an_access_request_renders_its_access_purpose_and_reason_inert() {
    let form = data_form(
        ArtefactKind::AccessRequest,
        json!({
            "access": "contents: write on mintswarm/tenets",
            "purpose": "Push the tenet branch",
            "reason": "The job edits `tenets`.\nIts token only reads.",
        }),
    );
    assert_eq!(
        form,
        "**Access:** contents: write on mintswarm/tenets\n\n\
         **Purpose:** Push the tenet branch\n\n\
         **Reason:** The job edits 'tenets'. Its token only reads.\n"
    );
}

#[test]
fn a_failed_gate_report_renders_its_gates_and_fenced_output() {
    let form = data_form(
        ArtefactKind::GateReport,
        json!({
            "round": 2,
            "commit": "abc123",
            "verdict": "failed",
            "passed": 1,
            "failed": 1,
            "skipped": 1,
            "gates": [
                { "name": "rust-format", "status": "passed" },
                {
                    "name": "rust-test",
                    "status": "failed",
                    "message": "1 of 3 failed",
                    "output": "test\tresult\r\n```diff\u{1b}[0m\n- a\n",
                },
                { "name": "typescript-test", "status": "skipped", "message": "no change" },
            ],
        }),
    );
    assert_eq!(
        form,
        "**Round:** 2, at abc123\n\n\
         **Verdict:** failed: 1 passed, 1 failed, 1 skipped\n\n\
         **Gates:**\n\n\
         - rust-format: passed\n\
         - rust-test: failed, 1 of 3 failed\n\
         - typescript-test: skipped, no change\n\
         \n\
         **Output of rust-test:**\n\n\
         ````text\n\
         test\tresult\n\
         ```diff[0m\n\
         - a\n\
         ````\n"
    );
}

#[test]
fn a_passed_gate_report_without_gates_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::GateReport,
            json!({
                "round": 1,
                "commit": "def456",
                "verdict": "passed",
                "passed": 0,
                "failed": 0,
                "skipped": 0,
            }),
        ),
        "**Round:** 1, at def456\n\n\
         **Verdict:** passed: 0 passed, 0 failed, 0 skipped\n\n\
         **Gates:** None.\n"
    );
}

#[test]
fn a_verdict_renders_its_envelope_lines_and_revision() {
    let form = data_form(
        ArtefactKind::Verdict,
        json!({
            "envelope": {
                "confidence": 72,
                "band": "needs-review",
                "hard_triggers": ["credentials"],
                "reason": "The plan adds a token to the runner.",
                "doubts": [
                    {
                        "statement": "The token may reach project code.",
                        "consequence": "A leaked credential.",
                        "resolution": "Read the runner's environment handling.",
                    },
                    {
                        "statement": "The gate may not cover it.",
                        "consequence": "A broken gate lands.",
                        "resolution": "Run the gate.",
                    },
                ],
            },
            "revision": "3f1c9a0e",
        }),
    );
    assert_eq!(
        form,
        "- **Confidence:** `Needs review · 72`, `The plan adds a token to the runner.`\n\
         - **Hard triggers:** `credentials`\n\
         - **Doubt:** `The token may reach project code.`; if wrong: `A leaked credential.`; \
         resolved by: `Read the runner's environment handling.`\n\
         - **Doubt:** `The gate may not cover it.`; if wrong: `A broken gate lands.`; resolved \
         by: `Run the gate.`\n\
         - **Revision:** `3f1c9a0e`\n"
    );
    let document = read(ASSESSMENT).expect("the assessment reads");
    let lines = render(&document, "envelope").expect("it renders");
    assert!(
        form.starts_with(&lines),
        "the verdict's envelope lines are the package's"
    );
}

#[test]
fn a_verdict_renders_one_line_per_safety_verdict_before_its_revision() {
    let form = data_form(
        ArtefactKind::Verdict,
        json!({
            "envelope": { "confidence": 85, "band": "likely-safe", "reason": "Two guards move." },
            "revision": "3f1c9a0e",
            "safety_verdicts": [
                { "subjects": ["AGENTS.md"], "result": "safe", "reason": "A wording fix." },
                {
                    "subjects": ["credentials", "a`b.yml"],
                    "result": "unsafe",
                    "reason": "The token reaches @project `code`.",
                },
            ],
        }),
    );
    assert_eq!(
        form,
        "- **Confidence:** `Likely safe · 85`, `Two guards move.`\n\
         - **Hard triggers:** none\n\
         - **Safety verdict:** safe on `AGENTS.md`: `A wording fix.`\n\
         - **Safety verdict:** unsafe on `credentials`, `a'b.yml`: \
         `The token reaches @project 'code'.`\n\
         - **Revision:** `3f1c9a0e`\n"
    );
}

#[test]
fn an_approval_record_renders_its_rows_with_and_without_a_threshold() {
    assert_eq!(
        data_form(
            ArtefactKind::ApprovalRecord,
            json!({
                "call_path": "plan.approve_plan",
                "outcome": "approve",
                "person": "mintswarm-dev-keeper[bot]",
                "mode": "judged",
                "min_confidence": 80,
                "subject": "69604139b7b2",
            }),
        ),
        "**Action:** plan.approve_plan\n\n\
         **Outcome:** approve\n\n\
         **Person:** mintswarm-dev-keeper[bot]\n\n\
         **Mode:** judged\n\n\
         **Threshold:** 80\n\n\
         **Subject:** `69604139b7b2`\n"
    );
    assert_eq!(
        data_form(
            ArtefactKind::ApprovalRecord,
            json!({
                "call_path": "plan.approve_plan",
                "outcome": "the `change`",
                "person": "a-person",
                "mode": "dangerously-auto",
                "subject": "69604139b7b2",
            }),
        ),
        "**Action:** plan.approve_plan\n\n\
         **Outcome:** the 'change'\n\n\
         **Person:** a-person\n\n\
         **Mode:** dangerously-auto\n\n\
         **Subject:** `69604139b7b2`\n"
    );
}

#[test]
fn an_approval_package_renders_its_text_unchanged_and_its_bindings() {
    assert_eq!(
        data_form(
            ArtefactKind::ApprovalPackage,
            json!({
                "text": "## Plan approval\n\nReply `approve`.",
                "bindings": [
                    { "kind": "plan", "sha256": "69604139b7b2" },
                    { "kind": "analysis", "sha256": "0a1b2c3d4e5f" },
                ],
            }),
        ),
        "## Plan approval\n\nReply `approve`.\n\n\
         **Binds:**\n\n\
         - plan `69604139b7b2`\n\
         - analysis `0a1b2c3d4e5f`\n"
    );
    assert_eq!(
        data_form(
            ArtefactKind::ApprovalPackage,
            json!({ "text": "Reply `approve`.\n" }),
        ),
        "Reply `approve`.\n\n**Binds:** None.\n"
    );
}

#[test]
fn a_candidate_renders_its_commits_digests_and_fenced_diff() {
    assert_eq!(
        data_form(
            ArtefactKind::Candidate,
            json!({
                "pr": 1548,
                "head": "3f1c9a0e",
                "base": "bb06fb09",
                "diff": "--- a/x.md\r\n+++ b/x.md\n@@ -1 +1 @@\n-old\n+```rust\n",
                "diff_sha256": "0a1b2c3d4e5f",
                "plan_sha256": "69604139b7b2",
            }),
        ),
        "**Pull request:** 1548\n\n\
         **Head:** `3f1c9a0e`\n\n\
         **Base:** `bb06fb09`\n\n\
         **Plan revision:** `69604139b7b2`\n\n\
         **Diff:** `0a1b2c3d4e5f`\n\n\
         ````diff\n\
         --- a/x.md\n\
         +++ b/x.md\n\
         @@ -1 +1 @@\n\
         -old\n\
         +```rust\n\
         ````\n"
    );
}

#[test]
fn a_pr_ref_renders_its_repository_number_head_and_run() {
    assert_eq!(
        data_form(
            ArtefactKind::PrRef,
            json!({
                "repository": "mintswarm/mintswarm",
                "number": 1548,
                "head": "mintswarm/1282-landing-kinds",
                "run": "run-42",
            }),
        ),
        "**Repository:** mintswarm/mintswarm\n\n\
         **Pull request:** 1548\n\n\
         **Head:** `mintswarm/1282-landing-kinds`\n\n\
         **Opened by run:** `run-42`\n"
    );
}

#[test]
fn a_refusal_of_each_kind_renders_its_kind_and_fenced_content() {
    for (kind, content, expected) in [
        (
            "checks_failed",
            "rust-test failed\n\tassertion failed",
            "**Refusal:** checks_failed\n\n```text\nrust-test failed\n\tassertion failed\n```\n",
        ),
        (
            "conflict",
            "crates/domain/src/lib.rs",
            "**Refusal:** conflict\n\n```text\ncrates/domain/src/lib.rs\n```\n",
        ),
        (
            "changes_requested",
            "Use `inert` here.\r\nAnd a test.",
            "**Refusal:** changes_requested\n\n```text\nUse `inert` here.\nAnd a test.\n```\n",
        ),
    ] {
        assert_eq!(
            data_form(
                ArtefactKind::Refusal,
                json!({ "kind": kind, "content": content }),
            ),
            expected,
            "{kind}"
        );
    }
}

#[test]
fn a_steer_renders_its_provenance_and_fenced_text_inert_and_cleaned() {
    assert_eq!(
        data_form(
            ArtefactKind::Steer,
            json!({
                "text": "## Not a heading\r\n<!-- mintswarm: steer -->\nKeep ```rust``` fenced.",
                "kind": "pr_comment",
                "author": "a `person`",
                "time": "2026-12-05T07:55:41Z",
                "edited_at": "2026-12-05T08:01:02Z",
                "url": "https://github.com/mintswarm/mintswarm/pull/1553#issuecomment-1",
                "via": "marker",
            }),
        ),
        "**Steer:** pr_comment by a 'person', via marker\n\n\
         **Given:** `2026-12-05T07:55:41Z`, edited `2026-12-05T08:01:02Z`\n\n\
         **Link:** https://github.com/mintswarm/mintswarm/pull/1553#issuecomment-1\n\n\
         ````text\n\
         ## Not a heading\n\
         <!-- mintswarm: steer -->\n\
         Keep ```rust``` fenced.\n\
         ````\n"
    );
}

#[test]
fn a_steer_never_edited_renders_without_an_edit_time() {
    assert_eq!(
        data_form(
            ArtefactKind::Steer,
            json!({
                "text": "Approve.",
                "kind": "issue_comment",
                "author": "a-person",
                "time": "2026-12-05T07:55:41Z",
                "url": "https://github.com/mintswarm/mintswarm/issues/1241#issuecomment-1",
                "via": "account",
            }),
        ),
        "**Steer:** issue_comment by a-person, via account\n\n\
         **Given:** `2026-12-05T07:55:41Z`\n\n\
         **Link:** https://github.com/mintswarm/mintswarm/issues/1241#issuecomment-1\n\n\
         ```text\n\
         Approve.\n\
         ```\n"
    );
}

#[test]
fn an_answer_given_in_mintswarm_renders_without_a_link() {
    assert_eq!(
        data_form(
            ArtefactKind::Steer,
            json!({
                "text": "Split the reader.",
                "kind": "answer",
                "author": "a-person",
                "time": "2026-12-05T07:55:41Z",
                "via": "account",
            }),
        ),
        "**Steer:** answer by a-person, via account\n\n\
         **Given:** `2026-12-05T07:55:41Z`\n\n\
         ```text\n\
         Split the reader.\n\
         ```\n"
    );
}

#[test]
fn a_review_result_renders_its_verdict_and_finding_bullets() {
    assert_eq!(
        data_form(
            ArtefactKind::ReviewResult,
            json!({
                "verdict": "changes_required",
                "findings": [
                    {
                        "id": "F1",
                        "severity": "major",
                        "location": "crates/domain/src/review.rs:52",
                        "claim": "The `id` check is copied.",
                        "evidence": "Two loops hold it.",
                        "suggested_fix": "Share one function.",
                    },
                    {
                        "id": "F2",
                        "severity": "nit",
                        "location": "docs/architecture/runner-protocol.md",
                        "claim": "A row is stale.",
                        "evidence": "It names review_data.",
                        "suggested_fix": "Name review_result.",
                    },
                ],
            }),
        ),
        "**Verdict:** changes_required\n\n\
         **Findings:**\n\n\
         - **F1** · `major` · `crates/domain/src/review.rs:52`: The 'id' check is copied.\n  \
         - Evidence: Two loops hold it.\n  \
         - Fix: Share one function.\n\
         - **F2** · `nit` · `docs/architecture/runner-protocol.md`: A row is stale.\n  \
         - Evidence: It names review_data.\n  \
         - Fix: Name review_result.\n"
    );
}

#[test]
fn a_review_result_renders_a_routed_finding() {
    assert_eq!(
        data_form(
            ArtefactKind::ReviewResult,
            json!({
                "verdict": "changes_required",
                "findings": [{
                    "id": "F1",
                    "severity": "major",
                    "location": "plan.md",
                    "claim": "No recording holds the case.",
                    "evidence": "The fixture has one event.",
                    "suggested_fix": "Decide what the criterion means.",
                    "route": "plan",
                }],
            }),
        ),
        "**Verdict:** changes_required\n\n\
         **Findings:**\n\n\
         - **F1** · `major` · `plan.md`: No recording holds the case.\n  \
         - Evidence: The fixture has one event.\n  \
         - Fix: Decide what the criterion means.\n  \
         - Route: `plan`\n"
    );
}

#[test]
fn a_review_result_without_findings_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::ReviewResult,
            json!({ "verdict": "pass", "findings": [] }),
        ),
        "**Verdict:** pass\n\n**Findings:** None.\n"
    );
}

/// The canonical human form of `data`, built without the reader's string rules.
fn form(data: &mintswarm_proto::frontmatter::DataFrontmatter) -> String {
    mintswarm_rules::frontmatter::human_form::render(data).expect("the document renders")
}

/// The related list of the prose data samples, a `|` and a backtick in its evidence.
fn related_json() -> Value {
    json!([
        { "item": "#12", "relation": "overlaps", "evidence": "Part `a` | b." },
        { "item": "acme/tools#4", "relation": "depends_on", "evidence": "Needs it." },
    ])
}

/// The related paragraph of [`related_json`].
const RELATED_FORM: &str = "**Related:**\n\n\
    | Item | Relation | Evidence |\n\
    | --- | --- | --- |\n\
    | #12 | overlaps | Part 'a' \\| b. |\n\
    | acme/tools#4 | depends_on | Needs it. |\n";

/// The glossary changes of the prose data samples, one entry and one removal.
fn glossary_json() -> Value {
    json!({
        "terms": [{ "term": "bee", "definition": "The App that writes `branches`.", "kind": "project" }],
        "remove": ["steward"],
    })
}

/// The glossary paragraph of [`glossary_json`].
const GLOSSARY_FORM: &str = "**Glossary:**\n\n\
    - adds or replaces bee: The App that writes 'branches'.\n\
    - removes steward";

#[test]
fn a_full_analysis_data_renders_its_split_size_title_glossary_and_related() {
    assert_eq!(
        data_form(
            ArtefactKind::AnalysisData,
            json!({
                "related": related_json(),
                "split": {
                    "proposed": true,
                    "reason": "components",
                    "components": ["domain", "api"],
                    "finding": "Two changes | `apart`.",
                },
                "size": { "value": "XL", "reasons": ["Three schemas.", "Three forms."] },
                "short_title": "Prose data",
                "glossary": glossary_json(),
            }),
        ),
        format!(
            "**Split:** yes, reason components, components domain, api\n\n\
             **Finding:** Two changes | 'apart'.\n\n\
             **Size:** XL\n\n\
             - Three schemas.\n\
             - Three forms.\n\n\
             **Short title:** Prose data\n\n\
             {GLOSSARY_FORM}\n\n\
             {RELATED_FORM}"
        )
    );
}

#[test]
fn an_analysis_data_with_every_list_empty_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::AnalysisData,
            json!({
                "related": [],
                "split": { "proposed": false, "reason": "none", "components": [], "finding": "" },
                "size": { "value": "S", "reasons": ["One reader."] },
                "short_title": "Prose data",
                "glossary": { "terms": [], "remove": [] },
            }),
        ),
        "**Split:** no, reason none, components none\n\n\
         **Size:** S\n\n\
         - One reader.\n\n\
         **Short title:** Prose data\n\n\
         **Glossary:** None.\n\n\
         **Related:** None.\n"
    );
}

#[test]
fn a_full_plan_data_renders_its_footprint_size_glossary_and_related() {
    assert_eq!(
        data_form(
            ArtefactKind::PlanData,
            json!({
                "related": related_json(),
                "footprint": {
                    "files": ["crates/domain/src/plan.rs", "crates/domain/Cargo.toml"],
                    "new_files": ["crates/domain/src/plan.rs"],
                    "estimated_lines": 300,
                    "production_lines": 200,
                    "new_dependencies": [{ "name": "serde", "manifest": "crates/domain/Cargo.toml" }],
                    "external_steps": ["Create the `bucket`."],
                    "gate_changes": ["rust-test runs | more."],
                    "overridden_assumptions": [{ "assumption": "Which reader?", "reason": "The domain owns it." }],
                },
                "size": { "value": "M", "reasons": ["One reader moves."] },
                "glossary": glossary_json(),
            }),
        ),
        format!(
            "**Files:**\n\n\
             - `crates/domain/src/plan.rs` (new)\n\
             - `crates/domain/Cargo.toml`\n\n\
             **Lines:** 300 estimated, 200 production\n\n\
             **New dependencies:**\n\n\
             - `serde` in `crates/domain/Cargo.toml`\n\n\
             **External steps:**\n\n\
             - Create the 'bucket'.\n\n\
             **Gate changes:**\n\n\
             - rust-test runs | more.\n\n\
             **Overridden assumptions:**\n\n\
             - Which reader?: The domain owns it.\n\n\
             **Size:** M\n\n\
             - One reader moves.\n\n\
             {GLOSSARY_FORM}\n\n\
             {RELATED_FORM}"
        )
    );
}

#[test]
fn a_plan_data_with_every_list_empty_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::PlanData,
            json!({
                "related": [],
                "footprint": {
                    "files": ["crates/domain/src/plan.rs"],
                    "new_files": [],
                    "estimated_lines": 10,
                    "production_lines": 5,
                    "new_dependencies": [],
                    "external_steps": [],
                    "gate_changes": [],
                    "overridden_assumptions": [],
                },
                "size": { "value": "XS", "reasons": ["One line."] },
                "glossary": { "terms": [], "remove": [] },
            }),
        ),
        "**Files:**\n\n\
         - `crates/domain/src/plan.rs`\n\n\
         **Lines:** 10 estimated, 5 production\n\n\
         **New dependencies:** None.\n\n\
         **External steps:** None.\n\n\
         **Gate changes:** None.\n\n\
         **Overridden assumptions:** None.\n\n\
         **Size:** XS\n\n\
         - One line.\n\n\
         **Glossary:** None.\n\n\
         **Related:** None.\n"
    );
}

#[test]
fn absent_optional_keys_render_as_none_paragraphs() {
    use mintswarm_domain::{AnalysisData, PlanData};
    use mintswarm_proto::frontmatter::DataFrontmatter;
    assert_eq!(
        form(&DataFrontmatter::AnalysisData(AnalysisData::default())),
        "**Split:** None.\n\n\
         **Size:** None.\n\n\
         **Short title:** None.\n\n\
         **Glossary:** None.\n\n\
         **Related:** None.\n"
    );
    assert_eq!(
        form(&DataFrontmatter::PlanData(PlanData::default())),
        "**Footprint:** None.\n\n\
         **Size:** None.\n\n\
         **Glossary:** None.\n\n\
         **Related:** None.\n"
    );
}

#[test]
fn a_line_break_in_an_inert_string_is_flattened() {
    use mintswarm_domain::AnalysisData;
    use mintswarm_proto::frontmatter::DataFrontmatter;
    let analysis: AnalysisData = serde_json::from_value(json!({
        "short_title": "Prose\ndata",
        "related": [{ "item": "#1", "relation": "blocks", "evidence": "One\r\ntwo | three" }],
    }))
    .expect("the data deserialises");
    assert_eq!(
        form(&DataFrontmatter::AnalysisData(analysis)),
        "**Split:** None.\n\n\
         **Size:** None.\n\n\
         **Short title:** Prose data\n\n\
         **Glossary:** None.\n\n\
         **Related:**\n\n\
         | Item | Relation | Evidence |\n\
         | --- | --- | --- |\n\
         | #1 | blocks | One two \\| three |\n"
    );
}

#[test]
fn a_full_decomposition_data_renders_its_child_bullets_and_related() {
    assert_eq!(
        data_form(
            ArtefactKind::DecompositionData,
            json!({
                "children": [
                    {
                        "key": "data-only",
                        "kind": "implementation",
                        "title": "The `data` kinds",
                        "components": ["api", "domain"],
                        "depends_on": ["string-rules", "reader"],
                        "external_waits": [12, 14],
                        "existing": 7,
                    },
                    { "key": "docs", "kind": "plan", "title": "Docs | more" },
                ],
                "related": related_json(),
            }),
        ),
        format!(
            "**Children:**\n\n\
             - `data-only` (implementation): The 'data' kinds; components: api, domain; \
             after: `string-rules`, `reader`; waits on issues 12, 14; is issue 7\n\
             - `docs` (plan): Docs | more\n\n\
             {RELATED_FORM}"
        )
    );
}

#[test]
fn a_decomposition_data_with_every_list_empty_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::DecompositionData,
            json!({ "children": [], "related": [] }),
        ),
        "**Children:** None.\n\n**Related:** None.\n"
    );
}

#[test]
fn a_floor_record_renders_its_outcome_counts_and_fenced_hits() {
    assert_eq!(
        data_form(
            ArtefactKind::FloorRecord,
            json!({
                "outcome": "hit",
                "evaluated": 12,
                "hit": 2,
                "not_evaluated": 1,
                "hits": [
                    { "rule": "size `ceiling`", "detail": "The change is L.\r\nThe ceiling is M." },
                    { "rule": "weakens_safeguard", "detail": "It drops ```rust``` checks." },
                ],
            }),
        ),
        "**Outcome:** hit: 12 evaluated, 2 hit, 1 not evaluated\n\n\
         **Hit size 'ceiling':**\n\n\
         ```text\n\
         The change is L.\n\
         The ceiling is M.\n\
         ```\n\n\
         **Hit weakens_safeguard:**\n\n\
         ````text\n\
         It drops ```rust``` checks.\n\
         ````\n"
    );
}

#[test]
fn a_clean_floor_record_renders_no_hits() {
    assert_eq!(
        data_form(
            ArtefactKind::FloorRecord,
            json!({ "outcome": "clean", "evaluated": 12, "hit": 0, "not_evaluated": 0 }),
        ),
        "**Outcome:** clean: 12 evaluated, 0 hit, 0 not evaluated\n\n**Hits:** None.\n"
    );
}

#[test]
fn ticket_refs_render_each_ticket_and_partial() {
    assert_eq!(
        data_form(
            ArtefactKind::TicketRefs,
            json!({
                "tickets": [
                    {
                        "key": "record-`kinds`",
                        "number": 1284,
                        "url": "https://github.com/mintswarm/mintswarm/issues/1284",
                    },
                    {
                        "key": "prose-kinds",
                        "number": 1285,
                        "url": "https://github.com/mintswarm/mintswarm/issues/1285",
                    },
                ],
                "partial": true,
            }),
        ),
        "**Tickets:**\n\n\
         - record-'kinds': 1284, https://github.com/mintswarm/mintswarm/issues/1284\n\
         - prose-kinds: 1285, https://github.com/mintswarm/mintswarm/issues/1285\n\n\
         **Partial:** yes\n"
    );
    assert_eq!(
        data_form(
            ArtefactKind::TicketRefs,
            json!({ "tickets": [], "partial": false }),
        ),
        "**Tickets:** None.\n\n**Partial:** no\n"
    );
}

#[test]
fn a_glossary_changes_renders_its_entries_and_removals() {
    assert_eq!(
        data_form(ArtefactKind::GlossaryChanges, glossary_json()),
        format!("{GLOSSARY_FORM}\n")
    );
}

#[test]
fn a_glossary_changes_with_a_multi_line_definition_renders_it_on_one_line() {
    assert_eq!(
        data_form(
            ArtefactKind::GlossaryChanges,
            json!({
                "terms": [{ "term": "keeper", "definition": "The App that lands.\nIt merges.", "kind": "project" }],
            }),
        ),
        "**Glossary:**\n\n- adds or replaces keeper: The App that lands. It merges.\n"
    );
}

#[test]
fn an_empty_glossary_changes_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::GlossaryChanges,
            json!({ "terms": [], "remove": [] }),
        ),
        "**Glossary:** None.\n"
    );
}

#[test]
fn a_full_design_data_renders_its_glossary_and_related() {
    assert_eq!(
        data_form(
            ArtefactKind::DesignData,
            json!({ "related": related_json(), "glossary": glossary_json() }),
        ),
        format!("{GLOSSARY_FORM}\n\n{RELATED_FORM}")
    );
}

#[test]
fn a_design_data_with_every_list_empty_renders_none() {
    assert_eq!(
        data_form(
            ArtefactKind::DesignData,
            json!({ "related": [], "glossary": { "terms": [], "remove": [] } }),
        ),
        "**Glossary:** None.\n\n**Related:** None.\n"
    );
}

#[test]
fn an_address_data_renders_its_responses_as_the_address_table() {
    let address = read(ADDRESS).expect("the address round reads");
    let section = render(&address, "responses").expect("it renders");
    let table = section
        .strip_prefix("## Responses\n\n")
        .expect("the section opens with its heading");
    assert_eq!(
        data_form(
            ArtefactKind::AddressData,
            json!({ "responses": address.value["responses"] }),
        ),
        format!("**Responses:**\n\n{table}")
    );
    assert_eq!(
        data_form(ArtefactKind::AddressData, json!({ "responses": [] })),
        "**Responses:** None.\n"
    );
}

/// A `review_result`'s data in block style, with a `---` line indented in a block scalar, which is
/// text and no marker.
const BLOCK_STYLE: &str = "verdict: changes_required\n\
findings:\n\
\x20 - id: F1\n\
\x20   severity: major\n\
\x20   location: a.rs\n\
\x20   claim: A claim.\n\
\x20   evidence: >-\n\
\x20     ---\n\
\x20   suggested_fix: A fix.\n";

/// A `review_result`'s data in flow style.
const FLOW_STYLE: &str = "{ verdict: pass, findings: [] }\n";

/// The header's keys, as a custom kind's template writes them.
const HEADER_KEYS: &str = "status: complete\nartefact: review\nquestions: []\nreason: ''\n\
commit: 'feat: a title'\npr_title: 'feat: a title'\n";

/// `text` read as a stored `review_result` in `form`.
fn stored(
    form: DataForm,
    text: &str,
) -> Result<mintswarm_proto::frontmatter::DataFrontmatter, ReadError> {
    read_data_document(ArtefactKind::ReviewResult, form, text)
}

/// `block` as the frontmatter block of a document with a body, which holds a `---` line itself.
fn document(block: &str) -> String {
    format!("---\n{block}---\n# Review\n\n---\nBody.\n")
}

#[test]
fn both_stored_forms_read_in_block_and_flow_style() {
    for (data, value) in [
        (
            BLOCK_STYLE,
            json!({ "verdict": "changes_required", "findings": [{
                "id": "F1", "severity": "major", "location": "a.rs", "claim": "A claim.",
                "evidence": "---", "suggested_fix": "A fix.",
            }] }),
        ),
        (FLOW_STYLE, json!({ "verdict": "pass", "findings": [] })),
    ] {
        let expected = mintswarm_proto::frontmatter::read_data(ArtefactKind::ReviewResult, value)
            .expect("the data reads");
        assert_eq!(stored(DataForm::Bare, data), Ok(expected.clone()), "{data}");
        assert_eq!(
            stored(DataForm::Frontmatter, &document(data)),
            Ok(expected),
            "{data}"
        );
    }
    let beside = format!("{HEADER_KEYS}{BLOCK_STYLE}");
    assert_eq!(
        stored(DataForm::Frontmatter, &document(&beside)),
        stored(DataForm::Bare, BLOCK_STYLE)
    );
}

#[test]
fn the_frontmatter_form_keeps_a_header_key_the_data_has() {
    let report = "status: complete\nartefact: gates\nreason: ''\nround: 1\ncommit: abc123\n\
        verdict: passed\npassed: 0\nfailed: 0\nskipped: 0\n";
    let read = read_data_document(
        ArtefactKind::GateReport,
        DataForm::Frontmatter,
        &document(report),
    )
    .expect("the gate report reads");
    let mintswarm_proto::frontmatter::DataFrontmatter::GateReport(report) = read else {
        panic!("a gate_report reads as its own variant");
    };
    assert_eq!(report.commit, "abc123");
}

/// `review_result` data whose YAML holds a `---` line, by what is special about it. Each reads
/// once its marker is gone.
const MARKED: [(&str, &str); 8] = [
    ("a leading marker", "---\nverdict: pass\nfindings: []\n"),
    (
        "a marker ending in CR LF",
        "---\r\nverdict: pass\r\nfindings: []\r\n",
    ),
    (
        "a marker and a space",
        "--- \nverdict: pass\nfindings: []\n",
    ),
    ("a marker and a tab", "---\t\nverdict: pass\nfindings: []\n"),
    (
        "data on the marker's line",
        "--- { verdict: pass, findings: [] }\n",
    ),
    ("a later marker", "verdict: pass\nfindings: []\n---\n"),
    (
        "a marker between lone CRs",
        "# a comment\r---\rverdict: pass\nfindings: []\n",
    ),
    (
        "a directive and its marker",
        "%YAML 1.2\n---\nverdict: pass\nfindings: []\n",
    ),
];

#[test]
fn a_marker_in_the_yaml_is_refused_in_both_forms() {
    for (name, yaml) in MARKED {
        let unmarked = yaml.replace("%YAML 1.2\n", "").replace("---", "");
        assert!(
            stored(DataForm::Bare, unmarked.trim_start()).is_ok(),
            "{name}"
        );
        assert!(
            matches!(stored(DataForm::Bare, yaml), Err(ReadError::Yaml(_))),
            "{name}"
        );
    }
    // `split` itself ends the block at a line that is exactly `---`, so the block's own markers
    // are the ones it does not take for the closing line.
    for (name, yaml) in MARKED {
        if yaml.split('\n').any(|line| line == "---") {
            continue;
        }
        assert!(
            matches!(
                stored(DataForm::Frontmatter, &document(yaml)),
                Err(ReadError::Yaml(_))
            ),
            "{name}"
        );
    }
}

#[test]
fn the_bare_form_refuses_what_is_not_the_data_alone() {
    assert!(matches!(
        stored(DataForm::Bare, ""),
        Err(ReadError::Yaml(_))
    ));
    for text in [
        format!("status: complete\n{BLOCK_STYLE}"),
        format!("round: 1\n{BLOCK_STYLE}"),
    ] {
        assert!(
            matches!(
                stored(DataForm::Bare, &text),
                Err(ReadError::StoredData(FrontmatterError::UnknownKey { .. }))
            ),
            "{text}"
        );
    }
    assert_eq!(
        stored(DataForm::Bare, "- verdict: pass\n"),
        Err(ReadError::StoredData(FrontmatterError::NotMapping))
    );
    assert!(matches!(
        stored(DataForm::Bare, &document(FLOW_STYLE)),
        Err(ReadError::Yaml(_))
    ));
}

#[test]
fn a_bare_refusal_does_not_speak_of_a_frontmatter() {
    for (text, message) in [
        (
            "---\nverdict: pass\nfindings: []\n",
            "the document's YAML is not valid: a data document's YAML holds no --- line",
        ),
        (
            "round: 1\nverdict: pass\nfindings: []\n",
            "the document's data does not read: unknown key round",
        ),
        (
            "- verdict: pass\n",
            "the document's data does not read: the YAML is not a mapping",
        ),
    ] {
        let error = stored(DataForm::Bare, text).expect_err("the document is refused");
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn the_frontmatter_form_refuses_what_is_not_a_block_of_the_data() {
    assert_eq!(
        stored(DataForm::Frontmatter, BLOCK_STYLE),
        Err(ReadError::NoBlock)
    );
    assert_eq!(
        stored(DataForm::Frontmatter, &format!("---\n{BLOCK_STYLE}")),
        Err(ReadError::Unclosed)
    );
    assert_eq!(
        stored(
            DataForm::Frontmatter,
            &document(&format!("{HEADER_KEYS}round: 1\n{BLOCK_STYLE}"))
        ),
        Err(ReadError::StoredData(FrontmatterError::UnknownKey {
            key: "round".to_owned()
        }))
    );
    assert!(matches!(
        stored(DataForm::Frontmatter, "---\n---\n"),
        Err(ReadError::Yaml(_))
    ));
}

#[test]
fn a_kind_that_is_not_data_only_is_refused_in_both_forms() {
    let kind = ArtefactKind::Review;
    for (form, text) in [
        (DataForm::Bare, "findings: []\n".to_owned()),
        (DataForm::Frontmatter, document("findings: []\n")),
    ] {
        assert_eq!(
            read_data_document(kind, form, &text),
            Err(ReadError::StoredData(FrontmatterError::NotDataOnly {
                kind
            })),
            "{form:?}"
        );
    }
}
