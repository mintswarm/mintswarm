//! The stage contract over [`StageResult`]: its typed artefact, stage round
//! and outputs, and the question checks and the status rule of
//! `.mintswarm/stages.md`, with the wording and order that
//! [`QuestionViolation`]'s `Display` gives, which `tests/stage_result_checks.rs`
//! pins.
//!
//! [`stage_header`] runs the field rules alone, on a header the frontmatter
//! reader has read, which has no round or outputs yet; [`stage_questions`]
//! runs the question checks and the status rule, which the savers report
//! under their own rule.

use std::collections::BTreeSet;
use std::fmt;

use unicode_normalization::UnicodeNormalization;

use super::{At, Receive, ReceiveError, Rule, enum_value, full_name};
use crate::runner::v1::{
    ArtefactKind, Question, QuestionKind, QuestionOption, QuestionReferenceKind, QuestionShape,
    StageResult, StageStatus,
};

/// A rule a question or a stage result's questions break. Each names the
/// question's id, except the status rule for `needs_input`, which concerns
/// the result as a whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionViolation {
    /// A `recommended` or `assumption` question has no recommendation.
    MissingRecommendation {
        /// The question's id.
        id: String,
    },
    /// An `assumption` has shape `open`.
    AssumptionOpen {
        /// The question's id.
        id: String,
    },
    /// `question` is empty or only whitespace.
    EmptyQuestion {
        /// The question's id.
        id: String,
    },
    /// `why` is empty or only whitespace.
    EmptyWhy {
        /// The question's id.
        id: String,
    },
    /// A `must_decide` or `recommended` question of shape `one` or `several`
    /// has fewer than two options.
    TooFewOptions {
        /// The question's id.
        id: String,
    },
    /// A `yes_no` question has options whose ids are not exactly `yes` and
    /// `no`.
    YesNoOptions {
        /// The question's id.
        id: String,
    },
    /// An `open` question has options.
    OpenWithOptions {
        /// The question's id.
        id: String,
    },
    /// Two or more of the question's options share this option id.
    DuplicateOptionId {
        /// The question's id.
        id: String,
        /// The shared option id.
        option: String,
    },
    /// An option's label is empty or only whitespace, reads as empty after
    /// [`normalise_label`] (a bare pair of quotes), or holds `;`, a line feed
    /// or a carriage return.
    LabelForm {
        /// The question's id.
        id: String,
        /// The option's id.
        option: String,
    },
    /// Two or more of the question's options have labels equal after
    /// [`normalise_label`], or, on `yes_no`, the `yes` option's label reads
    /// as `no` or the `no` option's as `yes`.
    LabelClash {
        /// The question's id.
        id: String,
        /// The label as written: the first of those that clash.
        label: String,
    },
    /// Some of the question's options are rated and others are not.
    PartlyRated {
        /// The question's id.
        id: String,
    },
    /// An option's rating, or the recommendation's confidence, is above 100.
    ConfidenceRange {
        /// The question's id.
        id: String,
        /// The rated option's id, or `None` for the recommendation's
        /// confidence; boxed, as `SelectionOutranked`'s ids are.
        option: Option<Box<str>>,
        /// The rating or confidence as written.
        value: u32,
    },
    /// The recommendation chooses the wrong number of options for the shape.
    ChoiceCount {
        /// The question's id.
        id: String,
        /// The question's shape.
        shape: QuestionShape,
        /// How many ids the recommendation chooses.
        count: usize,
    },
    /// The recommendation chooses an id that is not a valid option for the
    /// shape.
    UnknownChoice {
        /// The question's id.
        id: String,
        /// The chosen id.
        choice: String,
    },
    /// The recommendation chooses this id more than once.
    DuplicateChoice {
        /// The question's id.
        id: String,
        /// The chosen id.
        choice: String,
    },
    /// The recommendation has an `answer` or a `confidence` on a shape other
    /// than `open`.
    AnswerNotOpen {
        /// The question's id.
        id: String,
    },
    /// A chosen option is rated at or below an option the recommendation
    /// leaves out.
    SelectionOutranked {
        /// The question's id.
        id: String,
        /// The id of the lowest-rated chosen option, boxed to keep the violation, and so every
        /// receive error, small.
        chosen: Box<str>,
        /// The id of the highest-rated option left out, boxed as `chosen` is.
        left_out: Box<str>,
    },
    /// Two or more questions share this id.
    DuplicateId {
        /// The shared id.
        id: String,
    },
    /// A `needs_input` result has no `must_decide` or `recommended` question.
    NeedsInputWithoutBlocking,
    /// A `complete` or `failed` result holds a `must_decide` or `recommended`
    /// question.
    BlockingNotNeedsInput {
        /// The question's id.
        id: String,
        /// The result's status.
        status: StageStatus,
    },
}

/// The name a shape has in `.mintswarm/stages.md`.
fn shape_name(shape: QuestionShape) -> &'static str {
    match shape {
        QuestionShape::Unspecified => "unspecified",
        QuestionShape::One => "one",
        QuestionShape::Several => "several",
        QuestionShape::YesNo => "yes_no",
        QuestionShape::Open => "open",
    }
}

/// The name a status has in `.mintswarm/stages.md`.
fn status_name(status: StageStatus) -> &'static str {
    match status {
        StageStatus::Unspecified => "unspecified",
        StageStatus::Complete => "complete",
        StageStatus::NeedsInput => "needs_input",
        StageStatus::Failed => "failed",
    }
}

impl fmt::Display for QuestionViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuestionViolation::MissingRecommendation { id } => {
                write!(
                    f,
                    "{id}: a recommended or assumption question needs a recommendation"
                )
            }
            QuestionViolation::AssumptionOpen { id } => {
                write!(f, "{id}: an assumption cannot have shape open")
            }
            QuestionViolation::EmptyQuestion { id } => write!(f, "{id}: question is empty"),
            QuestionViolation::EmptyWhy { id } => write!(f, "{id}: why is empty"),
            QuestionViolation::TooFewOptions { id } => {
                write!(
                    f,
                    "{id}: must_decide and recommended questions of shape one or several need at least two options; ask an open question when they cannot be named"
                )
            }
            QuestionViolation::YesNoOptions { id } => {
                write!(f, "{id}: yes_no options must be exactly yes and no")
            }
            QuestionViolation::OpenWithOptions { id } => {
                write!(f, "{id}: an open question has no options")
            }
            QuestionViolation::DuplicateOptionId { id, option } => {
                write!(f, "{id}: option id {option:?} is not unique")
            }
            QuestionViolation::LabelForm { id, option } => {
                write!(
                    f,
                    "{id}: the label of option {option:?} is empty or holds \";\" or a line break"
                )
            }
            QuestionViolation::LabelClash { id, label } => {
                write!(
                    f,
                    "{id}: label {label:?} names more than one option after normalisation"
                )
            }
            QuestionViolation::PartlyRated { id } => {
                write!(f, "{id}: rate every option or none")
            }
            QuestionViolation::ConfidenceRange {
                id,
                option: Some(option),
                value,
            } => {
                write!(f, "{id}: option {option:?} is rated {value}, above 100")
            }
            QuestionViolation::ConfidenceRange {
                id,
                option: None,
                value,
            } => {
                write!(f, "{id}: the confidence {value} is above 100")
            }
            QuestionViolation::ChoiceCount { id, shape, count } => {
                let shape = shape_name(*shape);
                write!(f, "{id}: {count} choices do not fit shape {shape}")
            }
            QuestionViolation::UnknownChoice { id, choice } => {
                write!(f, "{id}: choice {choice:?} is not an option id")
            }
            QuestionViolation::DuplicateChoice { id, choice } => {
                write!(f, "{id}: choice {choice:?} is chosen more than once")
            }
            QuestionViolation::AnswerNotOpen { id } => {
                write!(
                    f,
                    "{id}: only an open question's recommendation has an answer or a confidence"
                )
            }
            QuestionViolation::SelectionOutranked {
                id,
                chosen,
                left_out,
            } => {
                write!(
                    f,
                    "{id}: chosen option {chosen:?} is rated at or below option {left_out:?}, which is left out"
                )
            }
            QuestionViolation::DuplicateId { id } => write!(f, "{id}: the id is not unique"),
            QuestionViolation::NeedsInputWithoutBlocking => {
                f.write_str("needs_input needs a must_decide or recommended question")
            }
            QuestionViolation::BlockingNotNeedsInput { id, status } => {
                let status = status_name(*status);
                write!(f, "{id}: a {status} outcome may hold assumptions only")
            }
        }
    }
}

impl std::error::Error for QuestionViolation {}

/// Returns every violation at once; see [`violations`] for the order.
impl Receive for StageResult {
    type Error = Vec<ReceiveError>;

    fn receive(self) -> Result<Self, Vec<ReceiveError>> {
        let name = full_name::<Self>();
        let out = violations(&At::root(&name), &self);
        if out.is_empty() { Ok(self) } else { Err(out) }
    }
}

/// The ids that occur more than once, each once, in order of first use.
fn repeated<'a>(ids: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen: Vec<&str> = Vec::new();
    let mut repeated: Vec<&str> = Vec::new();
    for id in ids {
        if !seen.contains(&id) {
            seen.push(id);
        } else if !repeated.contains(&id) {
            repeated.push(id);
        }
    }
    repeated
}

/// Whether a question of the raw `kind` makes its result blocking; a kind
/// this build does not know is non-blocking.
fn is_blocking(kind: i32) -> bool {
    matches!(
        QuestionKind::try_from(kind),
        Ok(QuestionKind::MustDecide | QuestionKind::Recommended)
    )
}

/// Every violation of `result`, at `at`, in this order:
///
/// 1. `status`: `Unspecified` or `UnknownValue`;
/// 2. `artefact`: `Unspecified` or `UnknownValue`;
/// 3. `round`: `Zero`;
/// 4. each output in turn: its `kind` `Unspecified` or `UnknownValue`, then
///    its `sha256` `MalformedSha256`;
/// 5. each question in turn: first its field rules (an empty `id`, an
///    unspecified or unknown `kind` or `shape`, an empty option id, an
///    unspecified or unknown reference kind), then, unless its `kind` or
///    `shape` broke a field rule, its own violations (see
///    [`question_violations`]);
/// 6. one `DuplicateId` per id that two or more questions share, in order of
///    first use, on `questions`;
/// 7. unless `status` broke its field rule, the status rule on `status`:
///    `NeedsInputWithoutBlocking` when a `needs_input` result has no
///    `must_decide` or `recommended` question, or one `BlockingNotNeedsInput`
///    per such question in a `complete` or `failed` result.
pub(super) fn violations(at: &At<'_>, result: &StageResult) -> Vec<ReceiveError> {
    let mut out = Vec::new();
    let status = status_and_artefact(at, result, &mut out);
    if let Err(error) = at.non_zero("round", u64::from(result.round)) {
        out.push(error);
    }
    for (index, output) in result.outputs.iter().enumerate() {
        let at = at.item("outputs", index);
        if let Err(error) = at.required::<ArtefactKind>("kind", output.kind) {
            out.push(error);
        }
        if let Err(error) = at.sha256("sha256", &output.sha256) {
            out.push(error);
        }
    }
    for (index, question) in result.questions.iter().enumerate() {
        let at = at.item("questions", index);
        if let Some((kind, shape)) = question_fields(&at, question, &mut out) {
            out.extend(
                question_violations(question, kind, shape)
                    .into_iter()
                    .map(|(field, violation)| at.fail(field, Rule::Question(violation))),
            );
        }
    }
    out.extend(
        duplicate_ids(&result.questions)
            .into_iter()
            .map(|violation| at.fail("questions", Rule::Question(violation))),
    );
    if let Some(status) = status {
        out.extend(
            status_rule(status, &result.questions)
                .into_iter()
                .map(|violation| at.fail("status", Rule::Question(violation))),
        );
    }
    out
}

/// The field rules of a stage result's header, the items 1, 2 and 5 of
/// `violations` without the questions' own violations: an unspecified or
/// unknown `status` or `artefact`, and each question's field rules (an empty
/// `id`, an unspecified or unknown `kind` or `shape`, an empty option id, an
/// unspecified or unknown reference kind), in that order.
///
/// It reads neither `round` nor `outputs`, which the saver fills after the
/// header is read, and leaves the question checks and the status rule to
/// [`stage_questions`]. The frontmatter reader runs it on every header.
pub fn stage_header(result: &StageResult) -> Vec<ReceiveError> {
    let name = full_name::<StageResult>();
    let at = At::root(&name);
    let mut out = Vec::new();
    status_and_artefact(&at, result, &mut out);
    for (index, question) in result.questions.iter().enumerate() {
        question_fields(&at.item("questions", index), question, &mut out);
    }
    out
}

/// The question checks and the status rule of a stage result with `status`
/// and `questions`, items 5 to 7 of `violations` without the field rules,
/// in this order:
///
/// 1. each question's own violations, in question order (see
///    `question_violations`), for a question whose `kind` and `shape` are
///    known;
/// 2. one `DuplicateId` per id that two or more questions share, in order of
///    first use;
/// 3. the status rule: `NeedsInputWithoutBlocking` when a `needs_input`
///    result has no `must_decide` or `recommended` question, or one
///    `BlockingNotNeedsInput` per such question in a `complete` or `failed`
///    result.
///
/// The savers run it on a header the frontmatter reader has read.
pub fn stage_questions(status: StageStatus, questions: &[Question]) -> Vec<QuestionViolation> {
    let mut out: Vec<QuestionViolation> = questions.iter().flat_map(stage_question).collect();
    out.extend(duplicate_ids(questions));
    out.extend(status_rule(status, questions));
    out
}

/// The violations of `question` alone, in the order `question_violations` lists them; none
/// when its `kind` or `shape` is unspecified or unknown, which [`stage_header`] refuses. The
/// renderer of a question's bullets runs it on each question in turn.
pub fn stage_question(question: &Question) -> Vec<QuestionViolation> {
    let kind = enum_value::<QuestionKind>(question.kind).ok();
    let shape = enum_value::<QuestionShape>(question.shape).ok();
    match (kind, shape) {
        (Some(kind), Some(shape)) => question_violations(question, kind, shape)
            .into_iter()
            .map(|(_, violation)| violation)
            .collect(),
        _ => Vec::new(),
    }
}

/// Items 1 and 2 of [`violations`] into `out`, and the status when it keeps
/// its rule.
fn status_and_artefact(
    at: &At<'_>,
    result: &StageResult,
    out: &mut Vec<ReceiveError>,
) -> Option<StageStatus> {
    let status = match enum_value::<StageStatus>(result.status) {
        Ok(status) => Some(status),
        Err(rule) => {
            out.push(at.fail("status", rule));
            None
        }
    };
    if let Err(error) = at.required::<ArtefactKind>("artefact", result.artefact) {
        out.push(error);
    }
    status
}

/// The field rules of `question`, at `at`, into `out`, and its kind and shape
/// when both keep their rules.
fn question_fields(
    at: &At<'_>,
    question: &Question,
    out: &mut Vec<ReceiveError>,
) -> Option<(QuestionKind, QuestionShape)> {
    if question.id.is_empty() {
        out.push(at.fail("id", Rule::EmptyId));
    }
    let kind = enum_value::<QuestionKind>(question.kind)
        .map_err(|rule| out.push(at.fail("kind", rule)))
        .ok();
    let shape = enum_value::<QuestionShape>(question.shape)
        .map_err(|rule| out.push(at.fail("shape", rule)))
        .ok();
    for (option_index, option) in question.options.iter().enumerate() {
        if option.id.is_empty() {
            out.push(at.item("options", option_index).fail("id", Rule::EmptyId));
        }
    }
    for (reference_index, reference) in question.references.iter().enumerate() {
        if let Err(rule) = enum_value::<QuestionReferenceKind>(reference.kind) {
            out.push(at.item("references", reference_index).fail("kind", rule));
        }
    }
    kind.zip(shape)
}

/// One `DuplicateId` per id that two or more of `questions` share, in order
/// of first use.
fn duplicate_ids(questions: &[Question]) -> Vec<QuestionViolation> {
    repeated(questions.iter().map(|q| q.id.as_str()))
        .into_iter()
        .map(|id| QuestionViolation::DuplicateId { id: id.into() })
        .collect()
}

/// The status rule over `status` and `questions`.
fn status_rule(status: StageStatus, questions: &[Question]) -> Vec<QuestionViolation> {
    match status {
        StageStatus::NeedsInput => {
            if questions.iter().any(|q| is_blocking(q.kind)) {
                Vec::new()
            } else {
                vec![QuestionViolation::NeedsInputWithoutBlocking]
            }
        }
        StageStatus::Complete | StageStatus::Failed => questions
            .iter()
            .filter(|q| is_blocking(q.kind))
            .map(|q| QuestionViolation::BlockingNotNeedsInput {
                id: q.id.clone(),
                status,
            })
            .collect(),
        StageStatus::Unspecified => Vec::new(),
    }
}

/// The form an option label is compared in (design T28), in this order:
///
/// 1. Unicode NFC;
/// 2. trimmed;
/// 3. one pair of matching surrounding quotes removed, `"…"`, `'…'`, `“…”` or
///    `‘…’`, when the trimmed text is at least two characters long, so that
///    `""x""` reads as `"x"`;
/// 4. trimmed again;
/// 5. every run of white space read as one ASCII space;
/// 6. each character lower-cased with [`char::to_lowercase`], Unicode's simple
///    lowercase mapping rather than full case folding, so `Straße` and
///    `STRASSE` stay apart.
pub fn normalise_label(label: &str) -> String {
    let composed: String = label.nfc().collect();
    let trimmed = composed.trim();
    let unquoted = unquote(trimmed).trim();
    let mut out = String::with_capacity(unquoted.len());
    let mut in_space = false;
    for c in unquoted.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.extend(c.to_lowercase());
            in_space = false;
        }
    }
    out
}

/// `text` without one pair of matching surrounding quotes, or `text` as it
/// is when it has none.
fn unquote(text: &str) -> &str {
    const PAIRS: [(char, char); 4] = [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')];
    if text.chars().count() < 2 {
        return text;
    }
    PAIRS
        .iter()
        .find_map(|&(open, close)| text.strip_prefix(open)?.strip_suffix(close))
        .unwrap_or(text)
}

/// The option of `question` that `name` names, or `None`:
///
/// - the first option whose label equals `name` after [`normalise_label`];
/// - failing that, on shape `yes_no` only, when `name` normalises to `yes` or
///   `no`, the option whose id is that word.
///
/// It matches no prefix, distance, letter or number. A shape this build does
/// not know gets no `yes` or `no` reading. On a `yes_no` question without
/// options it names nothing.
pub fn option_named<'q>(question: &'q Question, name: &str) -> Option<&'q QuestionOption> {
    let name = normalise_label(name);
    question
        .options
        .iter()
        .find(|o| normalise_label(&o.label) == name)
        .or_else(|| {
            let yes_no = matches!(
                enum_value::<QuestionShape>(question.shape),
                Ok(QuestionShape::YesNo)
            );
            if yes_no && (name == "yes" || name == "no") {
                question.options.iter().find(|o| o.id == name)
            } else {
                None
            }
        })
}

/// Whether `label` breaks the form rule of `LabelForm`: it is empty after
/// [`normalise_label`], which also covers an empty or white-space label, or it
/// holds `;`, a line feed or a carriage return.
fn bad_label_form(label: &str) -> bool {
    normalise_label(label).is_empty() || label.contains([';', '\n', '\r'])
}

/// The `LabelClash` violations of `question`, of shape `shape`, over the
/// labels that keep their form rule: first one per normalised label that two
/// or more options share, in order of first use, naming the first such label
/// as written; then, on `yes_no`, one per option whose id is `yes` and whose
/// label normalises to `no`, or whose id is `no` and whose label normalises
/// to `yes`, in option order, unless the first rule already named its
/// normalised label.
fn label_clashes(question: &Question, shape: QuestionShape) -> Vec<QuestionViolation> {
    let labels: Vec<(&QuestionOption, String)> = question
        .options
        .iter()
        .filter(|o| !bad_label_form(&o.label))
        .map(|o| (o, normalise_label(&o.label)))
        .collect();
    let shared = repeated(labels.iter().map(|(_, normal)| normal.as_str()));
    let mut out: Vec<QuestionViolation> = shared
        .iter()
        .filter_map(|&normal| labels.iter().find(|(_, n)| n == normal))
        .map(|(option, _)| QuestionViolation::LabelClash {
            id: question.id.clone(),
            label: option.label.clone(),
        })
        .collect();
    if shape == QuestionShape::YesNo {
        out.extend(
            labels
                .iter()
                .filter(|(option, normal)| {
                    let crossed = matches!(
                        (option.id.as_str(), normal.as_str()),
                        ("yes", "no") | ("no", "yes")
                    );
                    crossed && !shared.contains(&normal.as_str())
                })
                .map(|(option, _)| QuestionViolation::LabelClash {
                    id: question.id.clone(),
                    label: option.label.clone(),
                }),
        );
    }
    out
}

/// The ids a recommendation may choose: the option ids, `yes` and `no` for
/// `yes_no` without options, and none for `open`.
fn valid_choices(question: &Question, shape: QuestionShape) -> Vec<&str> {
    match shape {
        QuestionShape::Open => Vec::new(),
        QuestionShape::YesNo if question.options.is_empty() => vec!["yes", "no"],
        _ => question.options.iter().map(|o| o.id.as_str()).collect(),
    }
}

/// The violations of `question` alone, each with the field it concerns, in
/// this order:
///
/// 1. `MissingRecommendation` on `recommendation`: `recommended` and
///    `assumption` need a recommendation.
/// 2. `AssumptionOpen` on `shape`: an `assumption` has shape `one`,
///    `several` or `yes_no`.
/// 3. `EmptyQuestion` on `question` and `EmptyWhy` on `why`: neither is empty
///    or whitespace.
/// 4. `TooFewOptions` on `options`: `must_decide` and `recommended` questions
///    of shape `one` or `several` have at least two options.
/// 5. `YesNoOptions` on `options`: `yes_no` has no options, or exactly two
///    with the ids `yes` and `no`.
/// 6. `OpenWithOptions` on `options`: `open` has no options.
/// 7. `DuplicateOptionId` on `options`, once per option id that two or more
///    options share, in order of first use.
/// 8. `LabelForm` on `options`, once per option in option order whose label
///    is empty or only white space, reads as empty after [`normalise_label`],
///    or holds `;`, a line feed or a carriage return.
/// 9. `LabelClash` on `options`, over the labels that keep the form rule:
///    once per label that two or more options share after
///    [`normalise_label`], in order of first use, naming the first as
///    written; then, on `yes_no`, once per option in option order whose id is
///    `yes` and whose label reads as `no`, or the other way round, unless the
///    first rule already named that label.
/// 10. `PartlyRated` on `options`, once: the options are all rated or none
///     is.
/// 11. `ConfidenceRange` on `options`, once per option in option order whose
///     `recommended` is above 100.
///
/// With a recommendation:
///
/// 12. `ChoiceCount` on `recommendation.choice`: it holds exactly one id for
///     `one` and `yes_no`, at least one for `several`, and none for `open`.
/// 13. `UnknownChoice` on `recommendation.choice`, once per bad id in
///     `choice` order, except for `open`: each id is an option id, or `yes` or
///     `no` for `yes_no` without options.
/// 14. `DuplicateChoice` on `recommendation.choice`, once per id that
///     `choice` holds more than once, in order of first use.
/// 15. `AnswerNotOpen`, once, on a shape other than `open`: on
///     `recommendation.answer` when an `answer` is set, otherwise on
///     `recommendation.confidence` when a `confidence` is set.
/// 16. `ConfidenceRange` on `recommendation.confidence` when it is above 100.
/// 17. `SelectionOutranked` on `recommendation.choice`, once, when every
///     option is rated, at least one is chosen and at least one is left out,
///     and the lowest rating among the chosen options (see [`selection`]) is
///     at or below the highest rating among those left out; it names that
///     lowest chosen option and that highest left-out option, the first in
///     option order on ties.
fn question_violations(
    question: &Question,
    kind: QuestionKind,
    shape: QuestionShape,
) -> Vec<(&'static str, QuestionViolation)> {
    let id = || question.id.clone();
    let mut out = Vec::new();
    let choice: &[String] = question
        .recommendation
        .as_ref()
        .map_or(&[], |r| r.choice.as_slice());
    let valid = valid_choices(question, shape);

    if kind != QuestionKind::MustDecide && question.recommendation.is_none() {
        out.push((
            "recommendation",
            QuestionViolation::MissingRecommendation { id: id() },
        ));
    }
    if kind == QuestionKind::Assumption && shape == QuestionShape::Open {
        out.push(("shape", QuestionViolation::AssumptionOpen { id: id() }));
    }
    if question.question.trim().is_empty() {
        out.push(("question", QuestionViolation::EmptyQuestion { id: id() }));
    }
    if question.why.trim().is_empty() {
        out.push(("why", QuestionViolation::EmptyWhy { id: id() }));
    }
    match shape {
        QuestionShape::One | QuestionShape::Several
            if kind != QuestionKind::Assumption && question.options.len() < 2 =>
        {
            out.push(("options", QuestionViolation::TooFewOptions { id: id() }));
        }
        QuestionShape::YesNo if !question.options.is_empty() => {
            let ids: BTreeSet<&str> = question.options.iter().map(|o| o.id.as_str()).collect();
            if question.options.len() != 2 || ids != BTreeSet::from(["no", "yes"]) {
                out.push(("options", QuestionViolation::YesNoOptions { id: id() }));
            }
        }
        QuestionShape::Open if !question.options.is_empty() => {
            out.push(("options", QuestionViolation::OpenWithOptions { id: id() }));
        }
        _ => {}
    }
    out.extend(
        repeated(question.options.iter().map(|o| o.id.as_str()))
            .into_iter()
            .map(|option| {
                (
                    "options",
                    QuestionViolation::DuplicateOptionId {
                        id: id(),
                        option: option.into(),
                    },
                )
            }),
    );
    for option in question.options.iter().filter(|o| bad_label_form(&o.label)) {
        out.push((
            "options",
            QuestionViolation::LabelForm {
                id: id(),
                option: option.id.clone(),
            },
        ));
    }
    out.extend(
        label_clashes(question, shape)
            .into_iter()
            .map(|violation| ("options", violation)),
    );
    let rated = question
        .options
        .iter()
        .filter(|o| o.recommended.is_some())
        .count();
    if rated != 0 && rated != question.options.len() {
        out.push(("options", QuestionViolation::PartlyRated { id: id() }));
    }
    for option in &question.options {
        if let Some(value) = option.recommended.filter(|&v| v > MAX_RATING) {
            out.push((
                "options",
                QuestionViolation::ConfidenceRange {
                    id: id(),
                    option: Some(option.id.as_str().into()),
                    value,
                },
            ));
        }
    }
    if let Some(recommendation) = &question.recommendation {
        let count = choice.len();
        let fits = match shape {
            QuestionShape::One | QuestionShape::YesNo => count == 1,
            QuestionShape::Several => count >= 1,
            QuestionShape::Open => count == 0,
            QuestionShape::Unspecified => true,
        };
        if !fits {
            out.push((
                "recommendation.choice",
                QuestionViolation::ChoiceCount {
                    id: id(),
                    shape,
                    count,
                },
            ));
        }
        if shape != QuestionShape::Open {
            for c in choice.iter().filter(|c| !valid.contains(&c.as_str())) {
                out.push((
                    "recommendation.choice",
                    QuestionViolation::UnknownChoice {
                        id: id(),
                        choice: c.clone(),
                    },
                ));
            }
        }
        out.extend(
            repeated(choice.iter().map(String::as_str))
                .into_iter()
                .map(|c| {
                    (
                        "recommendation.choice",
                        QuestionViolation::DuplicateChoice {
                            id: id(),
                            choice: c.into(),
                        },
                    )
                }),
        );
        if shape != QuestionShape::Open {
            let field = if recommendation.answer.is_some() {
                Some("recommendation.answer")
            } else if recommendation.confidence.is_some() {
                Some("recommendation.confidence")
            } else {
                None
            };
            if let Some(field) = field {
                out.push((field, QuestionViolation::AnswerNotOpen { id: id() }));
            }
        }
        if let Some(value) = recommendation.confidence.filter(|&v| v > MAX_RATING) {
            out.push((
                "recommendation.confidence",
                QuestionViolation::ConfidenceRange {
                    id: id(),
                    option: None,
                    value,
                },
            ));
        }
        if let Some((chosen, left_out)) = outranked(question) {
            out.push((
                "recommendation.choice",
                QuestionViolation::SelectionOutranked {
                    id: id(),
                    chosen: chosen.id.as_str().into(),
                    left_out: left_out.id.as_str().into(),
                },
            ));
        }
    }
    out
}

/// The highest rating or confidence a question may carry.
const MAX_RATING: u32 = 100;

/// The lowest-rated chosen option of `question` and the highest-rated option
/// it leaves out, each the first in option order on ties, when every option
/// is rated, at least one is chosen and one left out, and the first is rated
/// at or below the second.
fn outranked(question: &Question) -> Option<(&QuestionOption, &QuestionOption)> {
    let chosen = selection(question);
    let left_out: Vec<&QuestionOption> = question
        .options
        .iter()
        .filter(|o| !chosen.iter().any(|c| std::ptr::eq(*c, *o)))
        .collect();
    let rating = |o: &QuestionOption| o.recommended;
    if question.options.iter().any(|o| rating(o).is_none()) {
        return None;
    }
    let lowest = chosen
        .iter()
        .copied()
        .reduce(|low, o| if rating(o) < rating(low) { o } else { low })?;
    let highest = left_out
        .iter()
        .copied()
        .reduce(|high, o| if rating(o) > rating(high) { o } else { high })?;
    (rating(lowest) <= rating(highest)).then_some((lowest, highest))
}

/// The options of `question` that its recommendation chooses, in listed
/// order, each once. It returns none without a recommendation, for `open` and
/// for a `yes_no` without options, whose `yes` or `no` stays in `choice`.
pub fn selection(question: &Question) -> Vec<&QuestionOption> {
    let Some(recommendation) = &question.recommendation else {
        return Vec::new();
    };
    if matches!(
        enum_value::<QuestionShape>(question.shape),
        Ok(QuestionShape::Open)
    ) {
        return Vec::new();
    }
    question
        .options
        .iter()
        .filter(|o| recommendation.choice.contains(&o.id))
        .collect()
}

/// The confidence of the recommended answer of `question`: on `open`, the
/// recommendation's `confidence`; otherwise the lowest `recommended` among
/// its [`selection`], or `None` when nothing is chosen or a chosen option is
/// unrated.
pub fn confidence(question: &Question) -> Option<u32> {
    if matches!(
        enum_value::<QuestionShape>(question.shape),
        Ok(QuestionShape::Open)
    ) {
        return question.recommendation.as_ref()?.confidence;
    }
    selection(question)
        .into_iter()
        .map(|o| o.recommended)
        .try_fold(None, |low: Option<u32>, rating| {
            let rating = rating?;
            Some(Some(low.map_or(rating, |low| low.min(rating))))
        })
        .flatten()
}
