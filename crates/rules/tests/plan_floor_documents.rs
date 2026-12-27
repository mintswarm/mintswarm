//! `rules::plan_floor::documents`: the exact `blocking-questions` reasons, from a result record
//! with a question of each kind, an unknown kind, a kind that is not a string and a record that is
//! not strict JSON; from the frontmatter header with a question of each kind, no frontmatter and a
//! frontmatter that does not read; and for a plan's `duplicate` row, named or not by a question of
//! each blocking kind.

use mintswarm_domain::records::RuleResult;
use mintswarm_rules::plan_floor::documents::{Documents, evaluate};

/// A plan's footprint and size, as YAML lines.
const PLAN_DATA: &str = "footprint: { files: [crates/rules/src/lib.rs], estimated_lines: 10, \
    production_lines: 10 }\n\
    size: { value: XS, reasons: [One file.] }\n\
    glossary: { terms: [], remove: [] }\n";

/// An analysis's data, as YAML lines.
const ANALYSIS_DATA: &str = "split: { proposed: false, reason: none, finding: '' }\n\
    size: { value: M, reasons: [One reason.] }\n\
    short_title: Floor rules\nglossary: { terms: [], remove: [] }\n";

/// A plan with no questions and no related list.
const PLAN: &str = "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: ''\n\
    footprint: { files: [crates/rules/src/lib.rs], estimated_lines: 10, production_lines: 10 }\n\
    size: { value: XS, reasons: [One file.] }\n\
    glossary: { terms: [], remove: [] }\n---\n# Plan\n";

/// An analysis with no questions.
const ANALYSIS: &str = "---\nstatus: complete\nartefact: analysis\nquestions: []\nreason: ''\n\
    split: { proposed: false, reason: none, finding: '' }\n\
    size: { value: M, reasons: [One reason.] }\n\
    short_title: Floor rules\nglossary: { terms: [], remove: [] }\n---\n# Analysis\n";

/// A result record holding one question of `kind`, its text `question`.
fn record(kind: &str, question: &str) -> String {
    format!(
        "{{\"status\": \"complete\", \"questions\": [{{\"kind\": {kind}, \"question\": \
         \"{question}\"}}]}}"
    )
}

/// One frontmatter question of `kind`, its text `question`, as YAML lines.
fn header_question(kind: &str, question: &str) -> String {
    let recommendation = if kind == "must_decide" {
        "    options:\n      - { id: \"yes\", label: Yes, consequence: Simpler. }\n      \
         - { id: \"no\", label: No, consequence: Harder. }\n"
            .to_owned()
    } else {
        "    options:\n      - { id: \"yes\", label: Yes, consequence: Simpler., recommended: 80, \
         selected: true }\n      - { id: \"no\", label: No, consequence: Harder., \
         recommended: 20 }\n    recommendation: { reason: It is simpler. }\n"
            .to_owned()
    };
    format!(
        "  - id: q1\n    kind: {kind}\n    question: \"{question}\"\n    why: It matters.\n    \
         shape: yes_no\n{recommendation}"
    )
}

/// The status a document with one question of `kind` carries.
fn status(kind: &str) -> &'static str {
    if kind == "assumption" {
        "complete"
    } else {
        "needs_input"
    }
}

/// A plan whose frontmatter holds one question of `kind` and the `related` lines `related`.
fn plan_with(kind: &str, question: &str, related: &str) -> String {
    format!(
        "---\nstatus: {}\nartefact: plan\nquestions:\n{}reason: ''\n{related}{PLAN_DATA}---\n\
         # Plan\n",
        status(kind),
        header_question(kind, question)
    )
}

/// An analysis whose frontmatter holds one question of `kind`.
fn analysis_with(kind: &str, question: &str) -> String {
    format!(
        "---\nstatus: {}\nartefact: analysis\nquestions:\n{}reason: ''\n{ANALYSIS_DATA}---\n\
         # Analysis\n",
        status(kind),
        header_question(kind, question)
    )
}

/// The `blocking-questions` reasons of `documents`.
fn blocking(documents: &Documents<'_>) -> Vec<String> {
    let results: Vec<RuleResult> = evaluate(documents, &[], &[]);
    let found = results
        .into_iter()
        .find(|result| result.rule == "blocking-questions")
        .expect("the rule is there");
    found.reasons
}

/// The documents with `plan` and `analysis`, and their records.
fn documents<'a>(
    plan: &'a str,
    analysis: &'a str,
    plan_record: Option<&'a str>,
    analysis_record: Option<&'a str>,
) -> Documents<'a> {
    Documents {
        plan,
        issue: None,
        analysis: Some(analysis),
        analysis_record,
        plan_record,
    }
}

#[test]
fn record_questions_of_each_kind_give_their_reasons() {
    let must = record("\"must_decide\"", "Which store?");
    assert_eq!(
        blocking(&documents(PLAN, ANALYSIS, None, Some(&must))),
        ["analysis: blocking question (must_decide): Which store?"]
    );
    let recommended = record("\"recommended\"", "Keep the reader?");
    assert_eq!(
        blocking(&documents(PLAN, ANALYSIS, Some(&recommended), None)),
        ["plan: blocking question (recommended): Keep the reader?"]
    );
    let assumption = record("\"assumption\"", "Old rounds read?");
    assert_eq!(
        blocking(&documents(
            PLAN,
            ANALYSIS,
            Some(&assumption),
            Some(&assumption)
        )),
        Vec::<String>::new()
    );
}

#[test]
fn a_record_kind_that_is_not_a_kind_makes_the_record_unusable() {
    let cause = "plan: the result record is not usable: a question's kind is not must_decide, \
                 recommended or assumption";
    for kind in ["\"maybe\"", "3", "null", "\"MUST_DECIDE\""] {
        let unknown = record(kind, "Which store?");
        assert_eq!(
            blocking(&documents(PLAN, ANALYSIS, Some(&unknown), None)),
            [cause],
            "{kind}"
        );
    }
    let missing = "{\"questions\": [{\"question\": \"Which store?\"}]}";
    assert_eq!(
        blocking(&documents(PLAN, ANALYSIS, Some(missing), None)),
        [cause]
    );
}

#[test]
fn a_record_that_is_not_strict_json_is_unusable() {
    assert_eq!(
        blocking(&documents(PLAN, ANALYSIS, Some("{'questions': []}"), None)),
        ["plan: the result record is not usable: it is not strict JSON"]
    );
}

#[test]
fn without_a_record_a_document_needs_its_frontmatter() {
    assert_eq!(
        blocking(&documents(
            "# Plan\n\nNo frontmatter.\n",
            ANALYSIS,
            None,
            None
        )),
        ["plan: no result record and no frontmatter"]
    );
    assert_eq!(
        blocking(&documents(
            "---\nstatus: [complete\n---\n# Plan\n",
            ANALYSIS,
            None,
            None
        )),
        ["plan: the frontmatter is not usable"]
    );
}

#[test]
fn header_questions_of_each_kind_give_the_record_reasons() {
    let analysis = analysis_with("must_decide", "Which store?");
    assert_eq!(
        blocking(&documents(PLAN, &analysis, None, None)),
        ["analysis: blocking question (must_decide): Which store?"]
    );
    let plan = plan_with("recommended", "Keep the reader?", "");
    assert_eq!(
        blocking(&documents(&plan, ANALYSIS, None, None)),
        ["plan: blocking question (recommended): Keep the reader?"]
    );
    let analysis = analysis_with("assumption", "Old rounds read?");
    let plan = plan_with("assumption", "Old rounds read?", "");
    assert_eq!(
        blocking(&documents(&plan, &analysis, None, None)),
        Vec::<String>::new()
    );
}

/// The plan's `related` lines with one `duplicate` row of `#12`.
const DUPLICATE: &str =
    "related:\n  - { item: \"#12\", relation: duplicate, evidence: The same ask. }\n";

#[test]
fn a_duplicate_row_needs_a_must_decide_question_naming_it() {
    let unnamed = plan_with("assumption", "Old rounds read?", DUPLICATE);
    assert_eq!(
        blocking(&documents(&unnamed, ANALYSIS, None, None)),
        ["plan: duplicate #12: no must_decide question names it"]
    );
    let named = plan_with("must_decide", "Is this #12 again?", DUPLICATE);
    assert_eq!(
        blocking(&documents(&named, ANALYSIS, None, None)),
        ["plan: blocking question (must_decide): Is this #12 again?"]
    );
    let recommended = plan_with("recommended", "Is this #12 again?", DUPLICATE);
    assert_eq!(
        blocking(&documents(&recommended, ANALYSIS, None, None)),
        [
            "plan: blocking question (recommended): Is this #12 again?",
            "plan: duplicate #12: no must_decide question names it",
        ]
    );
}
