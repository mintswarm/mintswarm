//! The reply rules over a set's stored questions: each shape rule and fault, by label and by id.

use mintswarm_domain::interaction::reply::{FaultKind, Reference, ReplyEntry, ReplyFault, Source};
use mintswarm_proto::runner::v1::{
    Question, QuestionKind, QuestionOption, QuestionRecommendation, QuestionShape,
};

use super::check::{SetAnswer, Settled, check};

fn option(id: &str, label: &str, recommended: Option<u32>, selected: bool) -> QuestionOption {
    QuestionOption {
        id: id.to_owned(),
        label: label.to_owned(),
        consequence: "It follows.".to_owned(),
        trade_off: None,
        recommended,
        selected: selected.then_some(true),
    }
}

/// A `recommended` question `id` of `shape`, rated and selecting `a`.
fn recommended(id: &str, shape: QuestionShape) -> Question {
    Question {
        id: id.to_owned(),
        kind: QuestionKind::Recommended.into(),
        question: "Which?".to_owned(),
        why: "It matters.".to_owned(),
        shape: shape.into(),
        options: vec![
            option("a", "Keep it", Some(80), true),
            option("b", "Drop it", Some(20), false),
            option("c", "Move it", Some(10), false),
        ],
        recommendation: Some(QuestionRecommendation {
            answer: None,
            reason: "It fits.".to_owned(),
            confidence: None,
        }),
        references: Vec::new(),
    }
}

fn must_decide(id: &str) -> Question {
    Question {
        kind: QuestionKind::MustDecide.into(),
        options: vec![
            option("a", "Keep it", None, false),
            option("b", "Drop it", None, false),
        ],
        recommendation: None,
        ..recommended(id, QuestionShape::One)
    }
}

fn assumption(id: &str) -> Question {
    Question {
        kind: QuestionKind::Assumption.into(),
        ..recommended(id, QuestionShape::One)
    }
}

fn open(id: &str, answer: Option<&str>) -> Question {
    Question {
        options: Vec::new(),
        recommendation: Some(QuestionRecommendation {
            answer: answer.map(str::to_owned),
            reason: "It fits.".to_owned(),
            confidence: answer.map(|_| 70),
        }),
        ..recommended(id, QuestionShape::Open)
    }
}

fn yes_no(id: &str) -> Question {
    Question {
        options: vec![
            option("yes", "Keep accepting them", Some(85), true),
            option("no", "Refuse them", Some(15), false),
        ],
        ..recommended(id, QuestionShape::YesNo)
    }
}

fn answer(question: &str, labels: &[&str], text: Option<&str>) -> ReplyEntry {
    ReplyEntry::Answer {
        set: 1,
        question: question.to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        text: text.map(str::to_owned),
    }
}

fn settled(id: &str, options: &[&str], text: Option<&str>, source: Source) -> Settled {
    Settled {
        id: id.to_owned(),
        options: options.iter().map(|option| (*option).to_owned()).collect(),
        text: text.map(str::to_owned),
        source,
    }
}

/// The faults of `entries` over `questions`, each as its reference and name.
fn faults(entries: &[ReplyEntry], questions: &[Question]) -> Vec<(String, &'static str)> {
    let entries: Vec<&ReplyEntry> = entries.iter().collect();
    match check(1, &entries, questions) {
        Ok(answer) => panic!("refused, not {answer:?}"),
        Err(faults) => faults
            .iter()
            .map(|fault: &ReplyFault| {
                let reference = fault.reference.as_ref().map(Reference::to_string);
                (reference.unwrap_or_default(), fault.name())
            })
            .collect(),
    }
}

fn answered(entries: &[ReplyEntry], questions: &[Question]) -> Vec<Settled> {
    let entries: Vec<&ReplyEntry> = entries.iter().collect();
    match check(1, &entries, questions) {
        Ok(SetAnswer::Answered(settled)) => settled,
        other => panic!("answered, not {other:?}"),
    }
}

fn one(reference: &str, kind: FaultKind) -> Vec<(String, &'static str)> {
    vec![(reference.to_owned(), kind.name())]
}

#[test]
fn labels_name_options_and_a_left_out_question_takes_its_selection() {
    let questions = [
        recommended("q1", QuestionShape::One),
        recommended("q2", QuestionShape::One),
        assumption("q3"),
    ];
    assert_eq!(
        answered(&[answer("q1", &["  drop IT "], Some("Notes."))], &questions),
        [
            settled("q1", &["b"], Some("Notes."), Source::Person),
            settled("q2", &["a"], None, Source::Recommendation),
        ]
    );
}

#[test]
fn several_takes_any_number_of_options() {
    let questions = [recommended("q1", QuestionShape::Several)];
    assert_eq!(
        answered(&[answer("q1", &["Move it", "Keep it"], None)], &questions),
        [settled("q1", &["c", "a"], None, Source::Person)]
    );
}

#[test]
fn one_and_yes_no_take_at_most_one_option() {
    let cases = [
        (
            recommended("q1", QuestionShape::One),
            ["Keep it", "Drop it"],
        ),
        (yes_no("q1"), ["yes", "no"]),
    ];
    for (question, labels) in cases {
        assert_eq!(
            faults(&[answer("q1", &labels, None)], &[question]),
            one("s1/q1", FaultKind::TooManyOptions)
        );
    }
}

#[test]
fn a_yes_no_question_is_answered_yes_by_id() {
    assert_eq!(
        answered(&[answer("q1", &["Yes"], None)], &[yes_no("q1")]),
        [settled("q1", &["yes"], None, Source::Person)]
    );
}

#[test]
fn an_unknown_label_and_a_repeated_one_are_faults() {
    let questions = [recommended("q1", QuestionShape::Several)];
    assert_eq!(
        faults(&[answer("q1", &["Nope"], None)], &questions),
        one("s1/q1", FaultKind::UnknownLabel)
    );
    assert_eq!(
        faults(&[answer("q1", &["Keep it", "keep  it"], None)], &questions),
        one("s1/q1", FaultKind::RepeatedLabel)
    );
}

#[test]
fn an_open_question_takes_text_and_no_option() {
    let questions = [open("q1", Some("Use the blob store."))];
    assert_eq!(
        answered(&[answer("q1", &[], Some("Use Postgres."))], &questions),
        [settled("q1", &[], Some("Use Postgres."), Source::Person)]
    );
    assert_eq!(
        faults(&[answer("q1", &["Use Postgres."], None)], &questions),
        one("s1/q1", FaultKind::OptionsOnOpen)
    );
}

#[test]
fn a_left_out_open_question_takes_its_recommended_answer() {
    let questions = [
        recommended("q1", QuestionShape::One),
        open("q2", Some("Use the blob store.")),
    ];
    assert_eq!(
        answered(&[answer("q1", &["Keep it"], None)], &questions),
        [
            settled("q1", &["a"], None, Source::Person),
            settled(
                "q2",
                &[],
                Some("Use the blob store."),
                Source::Recommendation
            ),
        ]
    );
}

#[test]
fn text_alone_answers_a_choice_and_nothing_is_an_empty_answer() {
    let questions = [recommended("q1", QuestionShape::One)];
    assert_eq!(
        answered(&[answer("q1", &[], Some("Neither: split it."))], &questions),
        [settled(
            "q1",
            &[],
            Some("Neither: split it."),
            Source::Person
        )]
    );
    for text in [None, Some("  \n")] {
        assert_eq!(
            faults(&[answer("q1", &[], text)], &questions),
            one("s1/q1", FaultKind::EmptyAnswer)
        );
    }
}

#[test]
fn a_left_out_must_decide_question_is_a_fault() {
    let questions = [recommended("q1", QuestionShape::One), must_decide("q2")];
    assert_eq!(
        faults(&[answer("q1", &["Keep it"], None)], &questions),
        one("s1/q2", FaultKind::MustDecideLeftOut)
    );
    assert_eq!(
        answered(&[answer("q2", &["Drop it"], None)], &questions),
        [
            settled("q1", &["a"], None, Source::Recommendation),
            settled("q2", &["b"], None, Source::Person),
        ]
    );
}

#[test]
fn a_left_out_recommended_question_without_a_recommendation_is_a_fault() {
    let mut bare = open("q2", None);
    bare.recommendation = None;
    let questions = [recommended("q1", QuestionShape::One), bare];
    assert_eq!(
        faults(&[answer("q1", &["Keep it"], None)], &questions),
        one("s1/q2", FaultKind::NoRecommendation)
    );
}

#[test]
fn an_assumption_and_an_unknown_question_are_faults() {
    let questions = [recommended("q1", QuestionShape::One), assumption("q2")];
    assert_eq!(
        faults(
            &[
                answer("q2", &["Keep it"], None),
                answer("q9", &[], Some("x"))
            ],
            &questions
        ),
        vec![
            ("s1/q2".to_owned(), FaultKind::AssumptionNotTaken.name()),
            ("s1/q9".to_owned(), FaultKind::UnknownReference.name()),
        ]
    );
}

#[test]
fn investigate_ends_a_set_with_blocking_questions_only() {
    let investigate = ReplyEntry::Investigate {
        set: 1,
        text: Some("Look again.".to_owned()),
    };
    let entries = [&investigate];
    assert_eq!(
        check(1, &entries, &[must_decide("q1")]),
        Ok(SetAnswer::Investigate(Some("Look again.".to_owned())))
    );
    assert_eq!(
        check(1, &entries, &[assumption("q1")]),
        Err(vec![ReplyFault::at(
            Reference::Set(1),
            FaultKind::NothingToInvestigate
        )])
    );
}

#[test]
fn every_fault_of_a_set_is_given() {
    let questions = [
        recommended("q1", QuestionShape::One),
        open("q2", Some("x")),
        must_decide("q3"),
    ];
    assert_eq!(
        faults(
            &[
                answer("q1", &["Nope", "Keep it"], None),
                answer("q2", &["x"], None),
            ],
            &questions
        ),
        vec![
            ("s1/q1".to_owned(), FaultKind::UnknownLabel.name()),
            ("s1/q1".to_owned(), FaultKind::TooManyOptions.name()),
            ("s1/q2".to_owned(), FaultKind::OptionsOnOpen.name()),
            ("s1/q3".to_owned(), FaultKind::MustDecideLeftOut.name()),
        ]
    );
}
