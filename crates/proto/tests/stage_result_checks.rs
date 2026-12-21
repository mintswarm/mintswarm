//! The stage contract over the generated `StageResult`: each question check,
//! field rule and the status rule of `.mintswarm/stages.md` gives its typed
//! error, with the wording `QuestionViolation`'s `Display` gives, and a
//! valid result is accepted. [`stage_header`] runs the field rules alone and
//! [`stage_questions`] the question checks and the status rule.

#![cfg(test)]

use mintswarm_proto::check::{
    QuestionViolation, Receive, ReceiveError, Rule, stage_header, stage_question, stage_questions,
};
use mintswarm_proto::json;
use mintswarm_proto::runner::v1::{
    ArtefactKind, Question, QuestionKind, QuestionOption, QuestionRecommendation,
    QuestionReference, QuestionReferenceKind, QuestionShape, StageOutput, StageResult, StageStatus,
};

const MESSAGE: &str = "mintswarm.runner.v1.StageResult";

fn option(id: &str) -> QuestionOption {
    QuestionOption {
        id: id.to_owned(),
        label: id.to_owned(),
        consequence: "it follows".to_owned(),
        trade_off: None,
    }
}

fn recommend(choice: &[&str]) -> Option<QuestionRecommendation> {
    Some(QuestionRecommendation {
        choice: choice.iter().map(|&c| c.to_owned()).collect(),
        answer: None,
        reason: "it fits".to_owned(),
    })
}

/// A valid `assumption` of shape `one`, choosing `a` of `a` and `b`.
fn assumption(id: &str) -> Question {
    Question {
        id: id.to_owned(),
        kind: QuestionKind::Assumption.into(),
        question: "Which?".to_owned(),
        why: "It matters.".to_owned(),
        shape: QuestionShape::One.into(),
        options: vec![option("a"), option("b")],
        recommendation: recommend(&["a"]),
        references: Vec::new(),
    }
}

/// A valid `must_decide` of shape `one`, with no recommendation.
fn must_decide(id: &str) -> Question {
    Question {
        kind: QuestionKind::MustDecide.into(),
        recommendation: None,
        ..assumption(id)
    }
}

fn result(status: StageStatus, questions: Vec<Question>) -> StageResult {
    StageResult {
        status: status.into(),
        artefact: ArtefactKind::Plan.into(),
        outputs: vec![StageOutput {
            kind: ArtefactKind::Plan.into(),
            path: ".mintswarm/job/outputs/plan.md".to_owned(),
            sha256: "0f".repeat(32),
        }],
        questions,
        reason: String::new(),
        commit: None,
        pr_title: None,
        round: 1,
    }
}

fn complete(question: Question) -> StageResult {
    result(StageStatus::Complete, vec![question])
}

fn error(field: &str, rule: Rule) -> ReceiveError {
    ReceiveError {
        message: MESSAGE.to_owned(),
        field: field.to_owned(),
        rule,
    }
}

/// Asserts that `result` gives exactly `violation` on `field`, with `text`.
fn breaks(result: StageResult, field: &str, violation: QuestionViolation, text: &str) {
    assert_eq!(violation.to_string(), text);
    assert_eq!(
        result.receive().expect_err("the result is refused"),
        vec![error(field, Rule::Question(violation))]
    );
}

fn id() -> String {
    "q1".to_owned()
}

#[test]
fn a_valid_result_is_accepted_unchanged() {
    let mut open = must_decide("q2");
    open.shape = QuestionShape::Open.into();
    open.options = Vec::new();
    open.recommendation = Some(QuestionRecommendation {
        choice: Vec::new(),
        answer: Some("result_block".to_owned()),
        reason: "it reads well".to_owned(),
    });
    open.references = vec![QuestionReference {
        kind: QuestionReferenceKind::File.into(),
        target: "crates/proto/src/check".to_owned(),
        lines: None,
    }];
    let valid = result(StageStatus::NeedsInput, vec![assumption("q1"), open]);
    assert_eq!(valid.clone().receive(), Ok(valid));
    let empty = result(StageStatus::Complete, Vec::new());
    assert_eq!(empty.clone().receive(), Ok(empty));
}

#[test]
fn the_stage_result_fixtures_are_accepted() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stage-results");
    let mut read = 0;
    for entry in std::fs::read_dir(&dir).expect("fixtures directory") {
        let path = entry.expect("directory entry").path();
        let text = std::fs::read_to_string(&path).expect("fixture reads");
        let value: serde_json::Value = serde_json::from_str(&text).expect("fixture is JSON");
        let result: StageResult = json::deserialize(value).expect("fixture parses");
        if let Err(errors) = result.receive() {
            panic!("{} is accepted: {errors:?}", path.display());
        }
        read += 1;
    }
    assert!(read >= 3, "read {read} fixtures");
}

#[test]
fn the_default_result_is_refused() {
    assert_eq!(
        StageResult::default().receive(),
        Err(vec![
            error("status", Rule::Unspecified),
            error("artefact", Rule::Unspecified),
            error("round", Rule::Zero),
        ])
    );
}

#[test]
fn refuses_an_unspecified_artefact_or_output_kind() {
    let mut r = result(StageStatus::Complete, Vec::new());
    r.artefact = ArtefactKind::Unspecified.into();
    assert_eq!(r.receive(), Err(vec![error("artefact", Rule::Unspecified)]));
    let mut r = result(StageStatus::Complete, Vec::new());
    r.artefact = 99;
    r.outputs[0].kind = ArtefactKind::Unspecified.into();
    assert_eq!(
        r.receive(),
        Err(vec![
            error("artefact", Rule::UnknownValue { raw: 99 }),
            error("outputs[0].kind", Rule::Unspecified),
        ])
    );
}

#[test]
fn refuses_a_malformed_output_sha256() {
    for sha256 in [
        String::new(),
        "AB".repeat(32),
        "ab".repeat(31),
        "g".repeat(64),
    ] {
        let mut r = result(StageStatus::Complete, Vec::new());
        r.outputs[0].sha256 = sha256;
        assert_eq!(
            r.receive(),
            Err(vec![error("outputs[0].sha256", Rule::MalformedSha256)])
        );
    }
}

#[test]
fn refuses_round_zero() {
    let mut r = result(StageStatus::Complete, Vec::new());
    r.round = 0;
    assert_eq!(r.receive(), Err(vec![error("round", Rule::Zero)]));
}

// The field rules.

#[test]
fn an_unknown_status_is_an_unknown_value_and_skips_the_status_rule() {
    let mut r = result(StageStatus::Complete, vec![must_decide("q1")]);
    r.status = 9;
    assert_eq!(
        r.receive(),
        Err(vec![error("status", Rule::UnknownValue { raw: 9 })])
    );
}

#[test]
fn an_empty_question_id_is_an_empty_id() {
    let mut q = assumption("");
    q.id = String::new();
    assert_eq!(
        complete(q).receive(),
        Err(vec![error("questions[0].id", Rule::EmptyId)])
    );
}

#[test]
fn an_unspecified_kind_or_shape_skips_the_question_rules() {
    let mut q = assumption("q1");
    q.kind = QuestionKind::Unspecified.into();
    q.question = String::new();
    assert_eq!(
        complete(q).receive(),
        Err(vec![error("questions[0].kind", Rule::Unspecified)])
    );
    let mut q = assumption("q1");
    q.shape = 42;
    q.why = String::new();
    assert_eq!(
        complete(q).receive(),
        Err(vec![error(
            "questions[0].shape",
            Rule::UnknownValue { raw: 42 }
        )])
    );
}

#[test]
fn an_unknown_kind_is_non_blocking() {
    let mut q = assumption("q1");
    q.kind = 7;
    assert_eq!(
        result(StageStatus::NeedsInput, vec![q]).receive(),
        Err(vec![
            error("questions[0].kind", Rule::UnknownValue { raw: 7 }),
            error(
                "status",
                Rule::Question(QuestionViolation::NeedsInputWithoutBlocking)
            ),
        ])
    );
}

#[test]
fn an_empty_option_id_is_an_empty_id() {
    let mut q = assumption("q1");
    q.options[1].id = String::new();
    assert_eq!(
        complete(q).receive(),
        Err(vec![error("questions[0].options[1].id", Rule::EmptyId)])
    );
}

#[test]
fn an_unspecified_reference_kind_is_unspecified() {
    let mut q = assumption("q1");
    q.references = vec![QuestionReference {
        kind: QuestionReferenceKind::Unspecified.into(),
        target: "x".to_owned(),
        lines: None,
    }];
    assert_eq!(
        complete(q).receive(),
        Err(vec![error(
            "questions[0].references[0].kind",
            Rule::Unspecified
        )])
    );
}

// The question checks, in `Question::violations` order.

#[test]
fn missing_recommendation() {
    let mut q = must_decide("q1");
    q.kind = QuestionKind::Recommended.into();
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].recommendation",
        QuestionViolation::MissingRecommendation { id: id() },
        "q1: a recommended or assumption question needs a recommendation",
    );
}

#[test]
fn assumption_open() {
    let mut q = assumption("q1");
    q.shape = QuestionShape::Open.into();
    q.options = Vec::new();
    q.recommendation = recommend(&[]);
    breaks(
        complete(q),
        "questions[0].shape",
        QuestionViolation::AssumptionOpen { id: id() },
        "q1: an assumption cannot have shape open",
    );
}

#[test]
fn an_assumption_may_carry_only_the_option_it_chooses() {
    let mut q = assumption("q1");
    q.options = vec![option("a")];
    let valid = complete(q);
    assert_eq!(valid.clone().receive(), Ok(valid));
}

#[test]
fn empty_question() {
    let mut q = assumption("q1");
    q.question = "  ".to_owned();
    breaks(
        complete(q),
        "questions[0].question",
        QuestionViolation::EmptyQuestion { id: id() },
        "q1: question is empty",
    );
}

#[test]
fn empty_why() {
    let mut q = assumption("q1");
    q.why = String::new();
    breaks(
        complete(q),
        "questions[0].why",
        QuestionViolation::EmptyWhy { id: id() },
        "q1: why is empty",
    );
}

#[test]
fn too_few_options() {
    let mut recommended = must_decide("q1");
    recommended.kind = QuestionKind::Recommended.into();
    recommended.recommendation = recommend(&["a"]);
    for mut q in [must_decide("q1"), recommended] {
        q.options = vec![option("a")];
        breaks(
            result(StageStatus::NeedsInput, vec![q]),
            "questions[0].options",
            QuestionViolation::TooFewOptions { id: id() },
            "q1: must_decide and recommended questions of shape one or several need at least two options; ask an open question when they cannot be named",
        );
    }
}

#[test]
fn yes_no_options() {
    let mut q = must_decide("q1");
    q.shape = QuestionShape::YesNo.into();
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::YesNoOptions { id: id() },
        "q1: yes_no options must be exactly yes and no",
    );
}

#[test]
fn open_with_options() {
    let mut q = must_decide("q1");
    q.shape = QuestionShape::Open.into();
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::OpenWithOptions { id: id() },
        "q1: an open question has no options",
    );
}

#[test]
fn duplicate_option_id() {
    let mut q = must_decide("q1");
    q.options = vec![option("a"), option("b"), option("a")];
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::DuplicateOptionId {
            id: id(),
            option: "a".to_owned(),
        },
        "q1: option id \"a\" is not unique",
    );
}

#[test]
fn choice_count() {
    let mut q = must_decide("q1");
    q.recommendation = recommend(&[]);
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].recommendation.choice",
        QuestionViolation::ChoiceCount {
            id: id(),
            shape: QuestionShape::One,
            count: 0,
        },
        "q1: 0 choices do not fit shape one",
    );
}

#[test]
fn unknown_choice() {
    let mut q = assumption("q1");
    q.options.push(option("c"));
    q.recommendation = recommend(&["z"]);
    breaks(
        complete(q),
        "questions[0].recommendation.choice",
        QuestionViolation::UnknownChoice {
            id: id(),
            choice: "z".to_owned(),
        },
        "q1: choice \"z\" is not an option id",
    );
}

#[test]
fn duplicate_choice() {
    let mut q = assumption("q1");
    q.shape = QuestionShape::Several.into();
    q.options.push(option("c"));
    q.recommendation = recommend(&["a", "a"]);
    breaks(
        complete(q),
        "questions[0].recommendation.choice",
        QuestionViolation::DuplicateChoice {
            id: id(),
            choice: "a".to_owned(),
        },
        "q1: choice \"a\" is chosen more than once",
    );
}

#[test]
fn answer_not_open() {
    let mut q = assumption("q1");
    if let Some(r) = q.recommendation.as_mut() {
        r.answer = Some("a".to_owned());
    }
    breaks(
        complete(q),
        "questions[0].recommendation.answer",
        QuestionViolation::AnswerNotOpen { id: id() },
        "q1: only an open question's recommendation has an answer",
    );
}

#[test]
fn duplicate_id() {
    let r = result(
        StageStatus::Complete,
        vec![assumption("q1"), assumption("q1")],
    );
    breaks(
        r,
        "questions",
        QuestionViolation::DuplicateId { id: id() },
        "q1: the id is not unique",
    );
}

// The status rule.

#[test]
fn needs_input_without_blocking() {
    breaks(
        result(StageStatus::NeedsInput, vec![assumption("q1")]),
        "status",
        QuestionViolation::NeedsInputWithoutBlocking,
        "needs_input needs a must_decide or recommended question",
    );
}

#[test]
fn blocking_not_needs_input() {
    breaks(
        result(StageStatus::Complete, vec![must_decide("q1")]),
        "status",
        QuestionViolation::BlockingNotNeedsInput {
            id: id(),
            status: StageStatus::Complete,
        },
        "q1: a complete outcome may hold assumptions only",
    );
    breaks(
        result(StageStatus::Failed, vec![must_decide("q1")]),
        "status",
        QuestionViolation::BlockingNotNeedsInput {
            id: id(),
            status: StageStatus::Failed,
        },
        "q1: a failed outcome may hold assumptions only",
    );
}

#[test]
fn every_violation_is_returned_in_the_domain_order() {
    let mut first = must_decide("q1");
    first.question = String::new();
    first.options = vec![option("a"), option("a")];
    first.recommendation = recommend(&["a", "a"]);
    let mut second = assumption("q2");
    second.shape = QuestionShape::Open.into();
    second.options = Vec::new();
    second.recommendation = None;
    let third = must_decide("q1");
    let errors = result(StageStatus::Complete, vec![first, second, third])
        .receive()
        .expect_err("the result is refused");
    let got: Vec<(String, String)> = errors
        .iter()
        .map(|e| (e.field.clone(), e.rule.to_string()))
        .collect();
    let want = [
        ("questions[0].question", "q1: question is empty"),
        ("questions[0].options", "q1: option id \"a\" is not unique"),
        (
            "questions[0].recommendation.choice",
            "q1: 2 choices do not fit shape one",
        ),
        (
            "questions[0].recommendation.choice",
            "q1: choice \"a\" is chosen more than once",
        ),
        (
            "questions[1].recommendation",
            "q2: a recommended or assumption question needs a recommendation",
        ),
        (
            "questions[1].shape",
            "q2: an assumption cannot have shape open",
        ),
        ("questions", "q1: the id is not unique"),
        ("status", "q1: a complete outcome may hold assumptions only"),
        ("status", "q1: a complete outcome may hold assumptions only"),
    ];
    assert_eq!(
        got,
        want.iter()
            .map(|&(f, r)| (f.to_owned(), r.to_owned()))
            .collect::<Vec<_>>()
    );
    assert!(errors.iter().all(|e| e.message == MESSAGE));
}

#[test]
fn stage_header_ignores_round_outputs_and_question_violations() {
    let mut first = must_decide("q1");
    first.question = String::new();
    let header = StageResult {
        round: 0,
        outputs: vec![StageOutput::default()],
        ..result(StageStatus::Complete, vec![first, must_decide("q1")])
    };
    assert_eq!(stage_header(&header), Vec::new());
}

#[test]
fn stage_header_lists_the_field_rules_in_order() {
    let mut first = must_decide("");
    first.options = vec![option(""), option("b")];
    first.references = vec![QuestionReference {
        kind: 0,
        target: "x".to_owned(),
        lines: None,
    }];
    let mut second = assumption("q2");
    second.kind = 0;
    let header = StageResult {
        status: 0,
        artefact: 99,
        ..result(StageStatus::Complete, vec![first, second])
    };
    assert_eq!(
        stage_header(&header),
        vec![
            error("status", Rule::Unspecified),
            error("artefact", Rule::UnknownValue { raw: 99 }),
            error("questions[0].id", Rule::EmptyId),
            error("questions[0].options[0].id", Rule::EmptyId),
            error("questions[0].references[0].kind", Rule::Unspecified),
            error("questions[1].kind", Rule::Unspecified),
        ]
    );
}

#[test]
fn stage_questions_lists_the_question_violations_in_order() {
    let mut first = must_decide("q1");
    first.question = String::new();
    first.options = vec![option("a"), option("a")];
    first.recommendation = recommend(&["a", "a"]);
    let mut second = assumption("q2");
    second.shape = QuestionShape::Open.into();
    second.options = Vec::new();
    second.recommendation = None;
    let mut unknown = must_decide("q3");
    unknown.kind = 0;
    unknown.question = String::new();
    let third = must_decide("q1");
    let got: Vec<String> = stage_questions(StageStatus::Complete, &[first, second, unknown, third])
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        got,
        [
            "q1: question is empty",
            "q1: option id \"a\" is not unique",
            "q1: 2 choices do not fit shape one",
            "q1: choice \"a\" is chosen more than once",
            "q2: a recommended or assumption question needs a recommendation",
            "q2: an assumption cannot have shape open",
            "q1: the id is not unique",
            "q1: a complete outcome may hold assumptions only",
            "q1: a complete outcome may hold assumptions only",
        ]
    );
    assert_eq!(
        stage_questions(StageStatus::NeedsInput, &[assumption("q1")]),
        [QuestionViolation::NeedsInputWithoutBlocking]
    );
    assert_eq!(
        stage_questions(StageStatus::NeedsInput, &[must_decide("q1")]),
        []
    );
}

#[test]
fn stage_question_lists_one_question_s_own_violations() {
    let mut question = assumption("q1");
    question.shape = QuestionShape::Open.into();
    question.options = Vec::new();
    question.recommendation = None;
    assert_eq!(
        stage_question(&question),
        [
            QuestionViolation::MissingRecommendation { id: id() },
            QuestionViolation::AssumptionOpen { id: id() },
        ]
    );
    assert_eq!(stage_question(&must_decide("q1")), []);
    question.kind = 0;
    assert_eq!(stage_question(&question), []);
}
