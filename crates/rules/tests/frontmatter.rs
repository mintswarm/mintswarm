//! `rules::frontmatter`: the document reader and its refusals by class, the renderer table with a
//! fixture key, and the questions renderer's exact bullets over every kind and shape, with each
//! refusal by class.

use mintswarm_domain::{ArtefactKind, FrontmatterError, QuestionViolation};
use mintswarm_rules::frontmatter::questions::QuestionRule;
use mintswarm_rules::frontmatter::{
    Document, ReadError, RenderError, Renderers, read, render, render_with, split,
};
use serde_json::{Value, json};

const VALID: &str = "---\n\
status: complete\n\
artefact: plan\n\
reason: ''\n\
pr_title: 'feat(rules): a reader'\n\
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
        })
    );
    assert_eq!(document.body, "# Plan\n\nBody text.\n");
    assert_eq!(document.frontmatter.header().artefact, ArtefactKind::Plan);
}

#[test]
fn a_closing_line_at_the_end_gives_an_empty_body() {
    let text = "---\nstatus: complete\nartefact: review\nreason: ''\n---";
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
        refused("---\nstatus: complete\nartefact: plan\nreason: ''\nsize: L\n---\n"),
        ReadError::Schema(FrontmatterError::UnknownKey { .. })
    ));
    assert!(matches!(
        refused("---\nstatus: done\nartefact: plan\nreason: ''\n---\n"),
        ReadError::Schema(FrontmatterError::Header(_))
    ));
    assert!(matches!(
        refused("---\nstatus: complete\nartefact: plan\nreason: |\n  one\n  two\n---\n"),
        ReadError::Schema(FrontmatterError::LineBreak { .. })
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
        ["fixture", "questions"]
    );
    assert_eq!(
        render_with(&renderers, &document, "fixture").expect("it renders"),
        "it broke\n"
    );
    assert!(matches!(
        render_with(&renderers, &document, "other"),
        Err(RenderError::UnknownKey { key, known }) if key == "other" && known == ["fixture", "questions"]
    ));
    assert!(matches!(
        render(&document, "fixture"),
        Err(RenderError::UnknownKey { .. })
    ));
    assert_eq!(render(&document, "questions").expect("no questions"), "");
}

/// A plan document holding `questions`, written as JSON, which is YAML.
fn with_questions(questions: &Value) -> Document {
    let frontmatter = json!({
        "status": "needs_input",
        "artefact": "plan",
        "reason": "",
        "questions": questions,
    });
    read(&format!("---\n{frontmatter}\n---\n# Plan\n")).expect("the document reads")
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
    assert_eq!(
        rule(&with_option(option("a", "", "here"))),
        QuestionRule::EmptyOptionField { option: a() }
    );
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
    assert_eq!(
        rule(&json!([question(
            "must_decide",
            "yes_no",
            json!({ "options": [
                { "id": "yes", "label": "Yes", "consequence": "refuse" },
                { "id": "no", "label": "No", "consequence": "accept" }
            ] })
        )])),
        QuestionRule::YesNoOptions
    );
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
