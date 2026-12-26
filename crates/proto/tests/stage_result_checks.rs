//! The stage contract over the generated `StageResult`: each question check,
//! field rule and the status rule of `.mintswarm/stages.md` gives its typed
//! error, with the wording `QuestionViolation`'s `Display` gives, and a
//! valid result is accepted. [`stage_header`] runs the field rules alone and
//! [`stage_questions`] the question checks and the status rule.

#![cfg(test)]

use mintswarm_proto::check::{
    QuestionViolation, Receive, ReceiveError, Rule, confidence, normalise_label, option_named,
    selection, stage_header, stage_question, stage_questions,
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
        recommended: None,
    }
}

fn labelled(id: &str, label: &str) -> QuestionOption {
    QuestionOption {
        label: label.to_owned(),
        ..option(id)
    }
}

fn recommend(choice: &[&str]) -> Option<QuestionRecommendation> {
    Some(QuestionRecommendation {
        choice: choice.iter().map(|&c| c.to_owned()).collect(),
        answer: None,
        reason: "it fits".to_owned(),
        confidence: None,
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
        confidence: None,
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
    q.options = vec![option("a"), option("b"), labelled("a", "c")];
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
        "q1: only an open question's recommendation has an answer or a confidence",
    );
}

#[test]
fn confidence_not_open() {
    let mut q = assumption("q1");
    if let Some(r) = q.recommendation.as_mut() {
        r.confidence = Some(70);
    }
    breaks(
        complete(q),
        "questions[0].recommendation.confidence",
        QuestionViolation::AnswerNotOpen { id: id() },
        "q1: only an open question's recommendation has an answer or a confidence",
    );
}

/// `option(id)` rated `rating`.
fn rated(id: &str, rating: u32) -> QuestionOption {
    QuestionOption {
        recommended: Some(rating),
        ..option(id)
    }
}

/// A valid `assumption` of shape `one` over `options`, choosing `a`.
fn rated_assumption(options: Vec<QuestionOption>) -> Question {
    Question {
        options,
        ..assumption("q1")
    }
}

#[test]
fn rated_options_are_accepted() {
    let q = rated_assumption(vec![rated("a", 100), rated("b", 0)]);
    let valid = complete(q);
    assert_eq!(valid.clone().receive(), Ok(valid));
}

#[test]
fn partly_rated() {
    breaks(
        complete(rated_assumption(vec![rated("a", 80), option("b")])),
        "questions[0].options",
        QuestionViolation::PartlyRated { id: id() },
        "q1: rate every option or none",
    );
}

#[test]
fn confidence_range_on_an_option() {
    breaks(
        complete(rated_assumption(vec![rated("a", 101), rated("b", 20)])),
        "questions[0].options",
        QuestionViolation::ConfidenceRange {
            id: id(),
            option: Some("a".to_owned()),
            value: 101,
        },
        "q1: option \"a\" is rated 101, above 100",
    );
}

#[test]
fn confidence_range_on_an_open_answer() {
    let mut q = must_decide("q1");
    q.shape = QuestionShape::Open.into();
    q.options = Vec::new();
    q.recommendation = Some(QuestionRecommendation {
        choice: Vec::new(),
        answer: Some("result_block".to_owned()),
        reason: "it reads well".to_owned(),
        confidence: Some(101),
    });
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].recommendation.confidence",
        QuestionViolation::ConfidenceRange {
            id: id(),
            option: None,
            value: 101,
        },
        "q1: the confidence 101 is above 100",
    );
}

#[test]
fn selection_outranked_at_an_equal_rating() {
    breaks(
        complete(rated_assumption(vec![rated("a", 50), rated("b", 50)])),
        "questions[0].recommendation.choice",
        QuestionViolation::SelectionOutranked {
            id: id(),
            chosen: "a".to_owned(),
            left_out: "b".to_owned(),
        },
        "q1: chosen option \"a\" is rated at or below option \"b\", which is left out",
    );
}

#[test]
fn selection_outranked_at_a_lower_rating() {
    let mut q = rated_assumption(vec![
        rated("a", 70),
        rated("b", 20),
        rated("c", 40),
        rated("d", 60),
        rated("e", 60),
    ]);
    q.shape = QuestionShape::Several.into();
    q.recommendation = recommend(&["a", "c"]);
    breaks(
        complete(q),
        "questions[0].recommendation.choice",
        QuestionViolation::SelectionOutranked {
            id: id(),
            chosen: "c".to_owned(),
            left_out: "d".to_owned(),
        },
        "q1: chosen option \"c\" is rated at or below option \"d\", which is left out",
    );
}

#[test]
fn selection_lists_the_chosen_options_in_listed_order() {
    let mut several = rated_assumption(vec![option("a"), option("b"), option("c")]);
    several.shape = QuestionShape::Several.into();
    several.recommendation = recommend(&["c", "a"]);
    let ids: Vec<&str> = selection(&several).iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["a", "c"]);

    let mut yes_no = assumption("q1");
    yes_no.shape = QuestionShape::YesNo.into();
    yes_no.options = Vec::new();
    yes_no.recommendation = recommend(&["yes"]);
    assert!(selection(&yes_no).is_empty());

    let mut open = must_decide("q1");
    open.shape = QuestionShape::Open.into();
    open.options = Vec::new();
    open.recommendation = Some(QuestionRecommendation {
        choice: Vec::new(),
        answer: Some("x".to_owned()),
        reason: "it fits".to_owned(),
        confidence: Some(40),
    });
    assert!(selection(&open).is_empty());
    assert!(selection(&must_decide("q1")).is_empty());
}

#[test]
fn confidence_reads_the_rated_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/stage-results/rated.json");
    let text = std::fs::read_to_string(path).expect("fixture reads");
    let value: serde_json::Value = serde_json::from_str(&text).expect("fixture is JSON");
    let result: StageResult = json::deserialize(value).expect("fixture parses");
    let got: Vec<Option<u32>> = result.questions.iter().map(confidence).collect();
    assert_eq!(got, [Some(80), Some(60), Some(90), Some(65)]);
}

#[test]
fn confidence_is_none_unrated_or_unchosen() {
    assert_eq!(confidence(&assumption("q1")), None);
    assert_eq!(
        confidence(&Question {
            recommendation: None,
            ..rated_assumption(vec![rated("a", 80), rated("b", 20)])
        }),
        None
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
            "questions[0].options",
            "q1: label \"a\" names more than one option after normalisation",
        ),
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
            "q1: label \"a\" names more than one option after normalisation",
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

/// A `must_decide` question `q1` of shape `shape` with `options`.
fn with_options(shape: QuestionShape, options: Vec<QuestionOption>) -> Question {
    Question {
        shape: shape.into(),
        options,
        ..must_decide("q1")
    }
}

/// The id of the option of `question` that `name` names.
fn named<'q>(question: &'q Question, name: &str) -> Option<&'q str> {
    option_named(question, name).map(|o| o.id.as_str())
}

#[test]
fn option_named_ignores_case_spacing_and_one_pair_of_quotes() {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("keep", "Keep it"), labelled("drop", "Drop it")],
    );
    for name in [
        "Keep it",
        "KEEP IT",
        "  keep   it ",
        "\"Keep it\"",
        "'Keep it'",
        "“Keep it”",
        "‘Keep it’",
    ] {
        assert_eq!(named(&q, name), Some("keep"), "{name:?}");
    }
    assert_eq!(named(&q, "drop IT"), Some("drop"));
}

#[test]
fn option_named_removes_only_one_pair_of_quotes() {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("keep", "Keep it"), labelled("drop", "Drop it")],
    );
    assert_eq!(named(&q, "\"\"Keep it\"\""), None);
    assert_eq!(normalise_label("\"\"x\"\""), "\"x\"");
}

#[test]
fn option_named_reads_labels_in_nfc() {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("cafe", "Café"), labelled("tea", "Tea")],
    );
    assert_eq!(named(&q, "Cafe\u{301}"), Some("cafe"));
    assert_eq!(normalise_label("Cafe\u{301}"), "café");
}

#[test]
fn option_named_names_yes_and_no_on_yes_no() {
    let plain = with_options(
        QuestionShape::YesNo,
        vec![labelled("yes", "Yes"), labelled("no", "No")],
    );
    assert_eq!(named(&plain, "yes"), Some("yes"));
    assert_eq!(named(&plain, "YES"), Some("yes"));
    assert_eq!(named(&plain, "no"), Some("no"));

    let worded = with_options(
        QuestionShape::YesNo,
        vec![labelled("yes", "Accept"), labelled("no", "Reject")],
    );
    assert_eq!(named(&worded, "yes"), Some("yes"));
    assert_eq!(named(&worded, "no"), Some("no"));
    assert_eq!(named(&worded, "Accept"), Some("yes"));

    let bare = with_options(QuestionShape::YesNo, Vec::new());
    assert_eq!(named(&bare, "yes"), None);
    let one = with_options(
        QuestionShape::One,
        vec![labelled("yes", "Accept"), labelled("no", "Reject")],
    );
    assert_eq!(named(&one, "yes"), None);
}

#[test]
fn option_named_refuses_a_prefix_or_an_unknown_name() {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("keep", "Keep it"), labelled("drop", "Drop it")],
    );
    assert_eq!(named(&q, "Keep"), None);
    assert_eq!(named(&q, "Keep it now"), None);
    assert_eq!(named(&q, "Something else"), None);
}

#[test]
fn label_clash() {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("a", "Keep it"), labelled("b", "  keep   IT ")],
    );
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::LabelClash {
            id: id(),
            label: "Keep it".to_owned(),
        },
        "q1: label \"Keep it\" names more than one option after normalisation",
    );
}

#[test]
fn labels_are_lower_cased_not_case_folded() {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("a", "Straße"), labelled("b", "STRASSE")],
    );
    let accepted = result(StageStatus::NeedsInput, vec![q.clone()]).receive();
    assert!(accepted.is_ok(), "{accepted:?}");
    assert_eq!(named(&q, "strasse"), Some("b"));
    assert_eq!(named(&q, "STRASSE"), Some("b"));
    assert_eq!(named(&q, "straße"), Some("a"));
    assert_eq!(normalise_label("STRASSE"), "strasse");
}

#[test]
fn label_clash_on_yes_no() {
    let q = with_options(
        QuestionShape::YesNo,
        vec![labelled("yes", "No"), labelled("no", "Reject")],
    );
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::LabelClash {
            id: id(),
            label: "No".to_owned(),
        },
        "q1: label \"No\" names more than one option after normalisation",
    );
}

#[test]
fn label_clash_on_yes_no_reported_once() {
    let q = with_options(
        QuestionShape::YesNo,
        vec![labelled("yes", "No"), labelled("no", "No")],
    );
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::LabelClash {
            id: id(),
            label: "No".to_owned(),
        },
        "q1: label \"No\" names more than one option after normalisation",
    );
}

/// Asserts that a question whose option `a` has `label` breaks exactly
/// `LabelForm` for `a`.
fn breaks_label_form(label: &str) {
    let q = with_options(
        QuestionShape::One,
        vec![labelled("a", label), labelled("b", "Other")],
    );
    breaks(
        result(StageStatus::NeedsInput, vec![q]),
        "questions[0].options",
        QuestionViolation::LabelForm {
            id: id(),
            option: "a".to_owned(),
        },
        "q1: the label of option \"a\" is empty or holds \";\" or a line break",
    );
}

#[test]
fn label_form_empty() {
    breaks_label_form("");
    breaks_label_form(" ");
    breaks_label_form("\"\"");
    breaks_label_form("“ ”");
}

#[test]
fn label_form_semicolon() {
    breaks_label_form("Keep; it");
}

#[test]
fn label_form_line_break() {
    breaks_label_form("Keep\nit");
    breaks_label_form("Keep\rit");
}
