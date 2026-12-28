//! The reply rules that need a question (#339 Decision 8): one set's entries checked against the
//! set's stored questions, the generated `runner/v1` `Question`s its ask holds.
//!
//! The question's kind and shape are read as the generated [`QuestionKind`] and [`QuestionShape`],
//! and its options and recommendation through `crates/proto`'s [`option_named`], [`selection`]
//! and [`has_recommendation`], so no rule here holds a copy of the question schema.

use mintswarm_domain::interaction::reply::{FaultKind, Reference, ReplyEntry, ReplyFault, Source};
use mintswarm_proto::check::{has_recommendation, option_named, selection};
use mintswarm_proto::runner::v1::{Question, QuestionKind, QuestionShape};

/// One question of a set as the reply settles it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Settled {
    /// The question's id.
    pub(crate) id: String,
    /// The chosen options' ids, in the order they were named.
    pub(crate) options: Vec<String>,
    /// The answer's text: the answer itself with no option, the notes with options, the
    /// recommended answer of an `open` question left out.
    pub(crate) text: Option<String>,
    /// Whether the person chose it or it took the recommendation.
    pub(crate) source: Source,
}

/// How a reply settles one set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SetAnswer {
    /// Each blocking question of the set, in the set's order.
    Answered(Vec<Settled>),
    /// `investigate`, with its text.
    Investigate(Option<String>),
}

/// The kind of `question`, `None` for one this build does not know.
fn kind(question: &Question) -> Option<QuestionKind> {
    QuestionKind::try_from(question.kind).ok()
}

/// Whether `question` blocks the asking job: a `must_decide` or `recommended` question.
fn blocks(question: &Question) -> bool {
    matches!(
        kind(question),
        Some(QuestionKind::MustDecide | QuestionKind::Recommended)
    )
}

/// The text of an answer, `None` when it is blank.
fn text_of(text: Option<&String>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty()).cloned()
}

/// How `entries`, the reply's entries for set `set`, settle it, given the set's stored
/// `questions`; every fault otherwise, each once. A repeated entry and `investigate` beside
/// answers are the domain's [`structure_faults`](mintswarm_domain::interaction::reply::structure_faults):
/// here the first entry for a question counts, and `investigate` wins.
pub(crate) fn check(
    set: u64,
    entries: &[&ReplyEntry],
    questions: &[Question],
) -> Result<SetAnswer, Vec<ReplyFault>> {
    let mut faults: Vec<ReplyFault> = Vec::new();
    let mut fault = |reference: Reference, kind: FaultKind| {
        let fault = ReplyFault::at(reference, kind);
        if !faults.contains(&fault) {
            faults.push(fault);
        }
    };
    let investigate = entries.iter().find_map(|entry| match entry {
        ReplyEntry::Investigate { text, .. } => Some(text_of(text.as_ref())),
        ReplyEntry::Answer { .. } => None,
    });
    if let Some(text) = investigate {
        if !questions.iter().any(blocks) {
            fault(Reference::Set(set), FaultKind::NothingToInvestigate);
            return Err(faults);
        }
        return Ok(SetAnswer::Investigate(text));
    }
    let mut chosen: Vec<Settled> = Vec::new();
    for entry in entries {
        let ReplyEntry::Answer {
            question: id,
            labels,
            text,
            ..
        } = entry
        else {
            continue;
        };
        if chosen.iter().any(|settled| &settled.id == id) {
            continue;
        }
        let reference = Reference::Question(set, id.clone());
        let Some(question) = questions.iter().find(|question| &question.id == id) else {
            fault(reference, FaultKind::UnknownReference);
            continue;
        };
        if !blocks(question) {
            fault(reference, FaultKind::AssumptionNotTaken);
            continue;
        }
        let text = text_of(text.as_ref());
        if labels.is_empty() {
            if text.is_none() {
                fault(reference, FaultKind::EmptyAnswer);
                continue;
            }
            chosen.push(Settled {
                id: id.clone(),
                options: Vec::new(),
                text,
                source: Source::Person,
            });
            continue;
        }
        let shape = QuestionShape::try_from(question.shape).ok();
        if shape == Some(QuestionShape::Open) {
            fault(reference, FaultKind::OptionsOnOpen);
            continue;
        }
        let mut options: Vec<String> = Vec::new();
        let mut broken = false;
        for label in labels {
            match option_named(question, label) {
                None => {
                    fault(reference.clone(), FaultKind::UnknownLabel);
                    broken = true;
                }
                Some(option) if options.contains(&option.id) => {
                    fault(reference.clone(), FaultKind::RepeatedLabel);
                    broken = true;
                }
                Some(option) => options.push(option.id.clone()),
            }
        }
        let at_most_one = !matches!(shape, Some(QuestionShape::Several));
        if at_most_one && labels.len() > 1 {
            fault(reference, FaultKind::TooManyOptions);
            broken = true;
        }
        if !broken {
            chosen.push(Settled {
                id: id.clone(),
                options,
                text,
                source: Source::Person,
            });
        }
    }
    let mut settled = Vec::new();
    for question in questions.iter().filter(|question| blocks(question)) {
        if let Some(answer) = chosen.iter().find(|settled| settled.id == question.id) {
            settled.push(answer.clone());
            continue;
        }
        let named = entries.iter().any(
            |entry| matches!(entry, ReplyEntry::Answer { question: id, .. } if *id == question.id),
        );
        if named {
            continue;
        }
        let reference = Reference::Question(set, question.id.clone());
        if kind(question) == Some(QuestionKind::MustDecide) {
            fault(reference, FaultKind::MustDecideLeftOut);
            continue;
        }
        if !has_recommendation(question) {
            fault(reference, FaultKind::NoRecommendation);
            continue;
        }
        let open = QuestionShape::try_from(question.shape).ok() == Some(QuestionShape::Open);
        settled.push(Settled {
            id: question.id.clone(),
            options: selection(question)
                .into_iter()
                .map(|option| option.id.clone())
                .collect(),
            text: open
                .then(|| question.recommendation.as_ref()?.answer.clone())
                .flatten(),
            source: Source::Recommendation,
        });
    }
    if faults.is_empty() {
        Ok(SetAnswer::Answered(settled))
    } else {
        Err(faults)
    }
}
