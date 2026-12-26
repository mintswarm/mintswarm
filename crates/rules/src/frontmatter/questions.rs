//! The `questions` renderer: any list of [`Question`] as the bullets of a `## Questions` section.
//!
//! # Contract
//!
//! This renderer owns the question bullets format for any list of [`Question`]: a header's
//! `questions`, through [`render`], and the lists of the data-only `questions` and `assumptions`
//! kinds, through [`bullets`] in their canonical human forms. The list is the data, and the
//! bullets are only its rendering for people. Each question is one bullet, in order, and every
//! line ends with LF; no questions give empty output, never a placeholder.
//!
//! **Markers.** A bullet opens with its kind's marker and the question text:
//!
//! ```text
//! - **Must decide:** <question>
//! - **Recommended:** <question> → <answer>
//! - **Assumption:** <question> → <answer>
//! ```
//!
//! **Sub-bullets.** Under the bullet, indented two spaces, in this order, each only when its
//! condition holds:
//!
//! 1. `Why:` and the question's `why`, always;
//! 2. on a `Must decide` or `Recommended` with options, `Options:` and every option; on an
//!    `Assumption` that leaves an option unchosen, `Alternatives:` and the options its answer
//!    does not choose;
//! 3. on a `Must decide` with a recommendation, `Recommendation:` and its answer;
//! 4. `Confidence:` and the ratings, when the question is rated: on a closed question whose
//!    options are rated, one `<n>%` per option, separated by ` · `, in the order the bullet shows
//!    the options, `Options:` order, or on an `Assumption` its answer's options and then its
//!    `Alternatives:`; on `open`, the recommendation's `confidence` as one `<n>%`;
//! 5. `Reason:` and the recommendation's `reason`, whenever there is a recommendation;
//! 6. `Shape:` and the shape, only where the reading rules would not infer it: always for
//!    `several` and `yes_no`, never for `one`, whose options are always listed, nor for `open`,
//!    which lists none;
//! 7. `References:` and every reference, when there are any.
//!
//! **Options** are written `(<id>) <label>: <consequence>`, or with a trade-off
//! `(<id>) <label>: <consequence>; <trade-off>`, separated by ` · `, ids as stored:
//!
//! ```text
//!   - Options: (a) Domain reader: one place; family children add arms · (b) Runner: no domain change; data types far from the reader
//! ```
//!
//! **Answers on a `Must decide` or `Recommended`**, after ` → ` or `Recommendation:`, read from
//! the chosen options, [`check::selection`](mintswarm_proto::check::selection), in listed order:
//!
//! - `one`, and `yes_no` with its options listed: the chosen letter, a space and the chosen
//!   option's label, `(a) Domain reader` or `(yes) Yes`;
//! - `several`: the chosen letters, a space and the chosen labels separated by ` · `,
//!   `(a) (c) Domain reader · Runner`; the text after the letters only restates them, as the
//!   format allows;
//! - `yes_no` without options: `yes` or `no`;
//! - `open`: the recommendation's free-text `answer`, without a letter.
//!
//! **Answers on an `Assumption`**: the chosen options written in full, separated by ` · `, and
//! the options it leaves out under `Alternatives:` in the same form, in listed order, a line
//! that appears only when the assumption leaves an option unchosen; a `yes_no` assumption
//! without options answers `yes` or `no` and gives the other under `Alternatives:`. An
//! assumption is never `open`.
//!
//! ```text
//! - **Assumption:** Which reader? → (a) Domain reader: one place
//!   - Why: It decides where the arms go.
//!   - Alternatives: (b) Runner: no domain change · (c) Rules: no new crate
//!   - Confidence: 70% · 20% · 10%
//!   - Reason: The data types live in domain.
//! - **Assumption:** Refuse it? → yes
//!   - Why: It decides what the reader accepts.
//!   - Alternatives: no
//!   - Reason: One byte form.
//!   - Shape: yes_no
//! ```
//!
//! **References** are written `<kind> <target>`, or on a `file` or `artefact` reference with
//! lines `<kind> <target>:<lines>`, separated by ` · `. `<kind>`, the first word, is one of
//! `file`, `artefact`, `ticket`, `design`, `answer` or `url`:
//!
//! ```text
//!   - References: file crates/rules/src/frontmatter.rs:40-72 · ticket #884 · answer analysis/q2
//! ```
//!
//! # Refusals
//!
//! A question no bullet could carry back unchanged is refused as
//! [`RenderError::Question`](super::RenderError::Question) with its id and the
//! [`QuestionRule`] it breaks, and nothing is rendered:
//!
//! - any violation [`check::stage_question`](mintswarm_proto::check::stage_question) lists;
//! - its id is not `q<n>` for the n-th question;
//! - its text holds ` → `;
//! - an option id that is not one or more lower-case ASCII letters;
//! - an empty consequence or given trade-off;
//! - a label holding `: `, or beginning with `(`, lower-case ASCII letters and `)`;
//! - a consequence holding `; `;
//! - an option field holding ` · `;
//! - a recommendation with an empty `reason`;
//! - an `open` recommendation with a missing or empty `answer`;
//! - a reference target that is empty or holds ` · `;
//! - `lines` on a reference other than `file` or `artefact`;
//! - `lines` that are not digits, or digits, `-` and digits;
//! - a `file` or `artefact` target without `lines` that ends in `:` and such lines;
//! - an assumption whose chosen options are not its first options, in order.
//!
//! # Example
//!
//! ```
//! use mintswarm_rules::frontmatter::{read, render};
//!
//! let text = "---
//! status: needs_input
//! artefact: design
//! reason: ''
//! glossary: { terms: [], remove: [] }
//! questions:
//!   - id: q1
//!     kind: recommended
//!     question: Where does the kind dispatch live?
//!     why: Family children add their arms there.
//!     shape: one
//!     options:
//!       - { id: a, label: Domain reader, consequence: one place, trade_off: domain grows }
//!       - { id: b, label: Rules, consequence: no domain change }
//!     recommendation: { choice: [a], reason: The data types live in domain. }
//!     references:
//!       - { kind: file, target: crates/domain/src/frontmatter.rs, lines: 40-72 }
//! ---
//! # Design
//! ";
//! let document = read(text).expect("the document reads");
//! assert_eq!(
//!     render(&document, "questions").expect("the questions render"),
//!     "- **Recommended:** Where does the kind dispatch live? → (a) Domain reader
//!   - Why: Family children add their arms there.
//!   - Options: (a) Domain reader: one place; domain grows · (b) Rules: no domain change
//!   - Reason: The data types live in domain.
//!   - References: file crates/domain/src/frontmatter.rs:40-72
//! "
//! );
//! ```

use std::fmt;

use mintswarm_proto::check::{QuestionViolation, confidence, selection, stage_question};
use mintswarm_proto::runner::v1::{
    Question, QuestionKind, QuestionOption, QuestionRecommendation, QuestionReference,
    QuestionReferenceKind, QuestionShape,
};

use super::{Document, RenderError};

/// The separator between options and between references.
const SEPARATOR: &str = " · ";

/// The separator between a question and its answer.
const ARROW: &str = " → ";

/// The rule of the bullet format a question breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionRule {
    /// The question breaks a rule of the domain type.
    Violation(QuestionViolation),
    /// The id is not the one its place gives.
    IdOrder { expected: String },
    /// The question text holds ` → `.
    ArrowInQuestion,
    /// The option id is not one or more lower-case ASCII letters.
    OptionId { option: String },
    /// The option's consequence or given trade-off is empty.
    EmptyOptionField { option: String },
    /// The option's label holds `: `.
    LabelColon { option: String },
    /// The option's label begins with `(`, lower-case ASCII letters and `)`.
    LabelLetters { option: String },
    /// The option's consequence holds `; `.
    ConsequenceSemicolon { option: String },
    /// A field of the option holds ` · `.
    OptionSeparator { option: String },
    /// The recommendation's reason is empty.
    EmptyReason,
    /// The `open` recommendation's answer is missing or empty.
    EmptyAnswer,
    /// A reference target is empty.
    EmptyTarget,
    /// A reference target holds ` · `.
    TargetSeparator,
    /// `lines` is set on a reference other than `file` or `artefact`.
    LinesKind,
    /// `lines` is not digits, or digits, `-` and digits.
    LinesForm,
    /// A `file` or `artefact` target without `lines` ends in `:` and lines.
    TargetEndsInLines,
    /// The assumption's chosen options are not its first options, in order.
    ChosenNotFirst,
}

impl fmt::Display for QuestionRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Violation(violation) => write!(f, "{violation}"),
            Self::IdOrder { expected } => write!(f, "its id must be {expected}"),
            Self::ArrowInQuestion => f.write_str("its text holds \" → \""),
            Self::OptionId { option } => {
                write!(f, "option id {option:?} is not lower-case letters")
            }
            Self::EmptyOptionField { option } => write!(f, "option {option:?} has an empty field"),
            Self::LabelColon { option } => write!(f, "the label of option {option:?} holds \": \""),
            Self::LabelLetters { option } => write!(
                f,
                "the label of option {option:?} begins with letters in parentheses"
            ),
            Self::ConsequenceSemicolon { option } => {
                write!(f, "the consequence of option {option:?} holds \"; \"")
            }
            Self::OptionSeparator { option } => write!(f, "option {option:?} holds \" · \""),
            Self::EmptyReason => f.write_str("the recommendation's reason is empty"),
            Self::EmptyAnswer => f.write_str("the open recommendation has no answer"),
            Self::EmptyTarget => f.write_str("a reference target is empty"),
            Self::TargetSeparator => f.write_str("a reference target holds \" · \""),
            Self::LinesKind => f.write_str("only file and artefact references have lines"),
            Self::LinesForm => f.write_str("reference lines are not a line number or range"),
            Self::TargetEndsInLines => {
                f.write_str("a reference target without lines ends in a line number")
            }
            Self::ChosenNotFirst => {
                f.write_str("the assumption's chosen options are not its first options")
            }
        }
    }
}

/// Renders the document's questions as the bullets the module doc describes: the
/// [`bullets`] of its header's questions.
///
/// # Errors
///
/// [`RenderError::Question`] for the first question that breaks a rule, as the module doc lists
/// them.
pub fn render(document: &Document) -> Result<String, RenderError> {
    bullets(&document.frontmatter.header().questions)
}

/// Renders `questions` as the bullets the module doc describes, one per question in order, with
/// empty output for none. It is the one bullet writer: [`render`] calls it for a header's
/// questions, and the canonical human forms of `questions` and `assumptions` in
/// [`human_form`](super::human_form) for their lists.
///
/// # Errors
///
/// [`RenderError::Question`] for the first question that breaks a rule, as the module doc lists
/// them.
pub fn bullets(questions: &[Question]) -> Result<String, RenderError> {
    let mut out = String::new();
    for (index, question) in questions.iter().enumerate() {
        let lines = bullet(index, question).map_err(|rule| RenderError::Question {
            id: question.id.clone(),
            rule,
        })?;
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// The lines of the bullet of `question`, the `index`-th, or the first rule it breaks.
fn bullet(index: usize, question: &Question) -> Result<Vec<String>, QuestionRule> {
    check(index, question)?;
    let recommendation = question.recommendation.as_ref();
    let (marker, assumption) = match question.kind() {
        // Both readers refuse an unspecified kind, so it never reaches a bullet.
        QuestionKind::MustDecide | QuestionKind::Unspecified => ("Must decide", false),
        QuestionKind::Recommended => ("Recommended", false),
        QuestionKind::Assumption => ("Assumption", true),
    };
    let chosen = selection(question);
    let left_out: Vec<&QuestionOption> = question
        .options
        .iter()
        .filter(|option| !chosen.iter().any(|c| std::ptr::eq(*c, *option)))
        .collect();

    let mut head = format!("- **{marker}:** {}", question.question);
    let mut lines = Vec::new();
    lines.push(format!("  - Why: {}", question.why));
    if assumption {
        let recommendation = recommendation.ok_or(QuestionRule::Violation(
            QuestionViolation::MissingRecommendation {
                id: question.id.clone(),
            },
        ))?;
        let (answer, alternatives) =
            if question.shape() == QuestionShape::YesNo && question.options.is_empty() {
                let answer = recommendation.choice.join("");
                let other = if answer == "yes" { "no" } else { "yes" };
                (answer, other.to_owned())
            } else {
                (options(&chosen), options(&left_out))
            };
        head.push_str(ARROW);
        head.push_str(&answer);
        if !alternatives.is_empty() {
            lines.push(format!("  - Alternatives: {alternatives}"));
        }
    } else {
        if !question.options.is_empty() {
            let listed: Vec<&QuestionOption> = question.options.iter().collect();
            lines.push(format!("  - Options: {}", options(&listed)));
        }
        if let Some(recommendation) = recommendation {
            let answer = restated(question, recommendation, &chosen);
            if question.kind() == QuestionKind::Recommended {
                head.push_str(ARROW);
                head.push_str(&answer);
            } else {
                lines.push(format!("  - Recommendation: {answer}"));
            }
        }
    }
    let shown: Vec<&QuestionOption> = if assumption {
        chosen.iter().chain(&left_out).copied().collect()
    } else {
        question.options.iter().collect()
    };
    if let Some(ratings) = ratings(question, &shown) {
        lines.push(format!("  - Confidence: {ratings}"));
    }
    if let Some(recommendation) = recommendation {
        lines.push(format!("  - Reason: {}", recommendation.reason));
    }
    if matches!(
        question.shape(),
        QuestionShape::Several | QuestionShape::YesNo
    ) {
        lines.push(format!("  - Shape: {}", shape_name(question.shape())));
    }
    if !question.references.is_empty() {
        let references: Vec<String> = question.references.iter().map(reference).collect();
        lines.push(format!("  - References: {}", references.join(SEPARATOR)));
    }
    lines.insert(0, head);
    Ok(lines)
}

/// The answer of a `Must decide` or `Recommended`: the letters and the labels of the `chosen`
/// options, `yes` or `no` on a `yes_no` without options, or the free text.
fn restated(
    question: &Question,
    recommendation: &QuestionRecommendation,
    chosen: &[&QuestionOption],
) -> String {
    match question.shape() {
        QuestionShape::YesNo if question.options.is_empty() => recommendation.choice.join(""),
        QuestionShape::One | QuestionShape::Several | QuestionShape::YesNo => {
            let letters: Vec<String> = chosen
                .iter()
                .map(|option| format!("({})", option.id))
                .collect();
            let labels: Vec<&str> = chosen.iter().map(|option| option.label.as_str()).collect();
            format!("{} {}", letters.join(" "), labels.join(SEPARATOR))
        }
        QuestionShape::Open | QuestionShape::Unspecified => {
            recommendation.answer.clone().unwrap_or_default()
        }
    }
}

/// The ratings of the `Confidence:` line: on `open`, its [`confidence`]; otherwise, when every
/// option is rated, the rating of each of `shown`, in order; `None` when the question is unrated.
fn ratings(question: &Question, shown: &[&QuestionOption]) -> Option<String> {
    if question.shape() == QuestionShape::Open {
        return confidence(question).map(|value| format!("{value}%"));
    }
    let written: Option<Vec<String>> = shown
        .iter()
        .map(|option| option.recommended.map(|value| format!("{value}%")))
        .collect();
    written
        .filter(|written| !written.is_empty())
        .map(|written| written.join(SEPARATOR))
}

/// The name of `shape`, as a document writes it.
fn shape_name(shape: QuestionShape) -> &'static str {
    match shape {
        QuestionShape::Unspecified => "unspecified",
        QuestionShape::One => "one",
        QuestionShape::Several => "several",
        QuestionShape::YesNo => "yes_no",
        QuestionShape::Open => "open",
    }
}

/// `options` written in full and separated by ` · `.
fn options(options: &[&QuestionOption]) -> String {
    let written: Vec<String> = options
        .iter()
        .map(|option| match &option.trade_off {
            Some(trade_off) => format!(
                "({}) {}: {}; {trade_off}",
                option.id, option.label, option.consequence
            ),
            None => format!("({}) {}: {}", option.id, option.label, option.consequence),
        })
        .collect();
    written.join(SEPARATOR)
}

/// `reference` as `<kind> <target>` or `<kind> <target>:<lines>`.
fn reference(reference: &QuestionReference) -> String {
    let kind = reference_kind(reference.kind());
    match &reference.lines {
        Some(lines) => format!("{kind} {}:{lines}", reference.target),
        None => format!("{kind} {}", reference.target),
    }
}

/// The word a reference of `kind` begins with.
fn reference_kind(kind: QuestionReferenceKind) -> &'static str {
    match kind {
        QuestionReferenceKind::Unspecified => "unspecified",
        QuestionReferenceKind::File => "file",
        QuestionReferenceKind::Artefact => "artefact",
        QuestionReferenceKind::Ticket => "ticket",
        QuestionReferenceKind::Design => "design",
        QuestionReferenceKind::Answer => "answer",
        QuestionReferenceKind::Url => "url",
    }
}

/// Whether `text` is a line number or range: digits, or digits, `-` and digits.
fn is_lines(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match text.split_once('-') {
        Some((first, last)) => digits(first) && digits(last),
        None => digits(text),
    }
}

/// Whether `label` begins with `(`, one or more lower-case ASCII letters and `)`.
fn begins_with_letters(label: &str) -> bool {
    label
        .strip_prefix('(')
        .and_then(|rest| rest.split_once(')'))
        .is_some_and(|(letters, _)| {
            !letters.is_empty() && letters.bytes().all(|b| b.is_ascii_lowercase())
        })
}

/// The first rule of the module doc's list that the `index`-th question, `question`, breaks.
fn check(index: usize, question: &Question) -> Result<(), QuestionRule> {
    if let Some(violation) = stage_question(question).into_iter().next() {
        return Err(QuestionRule::Violation(violation));
    }
    let expected = format!("q{}", index + 1);
    if question.id != expected {
        return Err(QuestionRule::IdOrder { expected });
    }
    if question.question.contains(ARROW) {
        return Err(QuestionRule::ArrowInQuestion);
    }
    for option in &question.options {
        check_option(option)?;
    }
    if let Some(recommendation) = &question.recommendation {
        if recommendation.reason.trim().is_empty() {
            return Err(QuestionRule::EmptyReason);
        }
        if question.shape() == QuestionShape::Open
            && recommendation
                .answer
                .as_deref()
                .is_none_or(|answer| answer.trim().is_empty())
        {
            return Err(QuestionRule::EmptyAnswer);
        }
    }
    for target in &question.references {
        check_reference(target)?;
    }
    if question.kind() == QuestionKind::Assumption
        && let Some(recommendation) = &question.recommendation
    {
        let first = question
            .options
            .iter()
            .take(recommendation.choice.len())
            .map(|option| &option.id);
        if question.shape() != QuestionShape::YesNo && !first.eq(recommendation.choice.iter()) {
            return Err(QuestionRule::ChosenNotFirst);
        }
    }
    Ok(())
}

/// The first option rule `option` breaks.
fn check_option(option: &QuestionOption) -> Result<(), QuestionRule> {
    let id = || option.id.clone();
    if option.id.is_empty() || !option.id.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(QuestionRule::OptionId { option: id() });
    }
    let trade_off = option.trade_off.as_deref();
    if option.consequence.trim().is_empty() || trade_off.is_some_and(|text| text.trim().is_empty())
    {
        return Err(QuestionRule::EmptyOptionField { option: id() });
    }
    if option.label.contains(": ") {
        return Err(QuestionRule::LabelColon { option: id() });
    }
    if begins_with_letters(&option.label) {
        return Err(QuestionRule::LabelLetters { option: id() });
    }
    if option.consequence.contains("; ") {
        return Err(QuestionRule::ConsequenceSemicolon { option: id() });
    }
    let fields = [option.label.as_str(), option.consequence.as_str()];
    if fields
        .into_iter()
        .chain(trade_off)
        .any(|field| field.contains(SEPARATOR))
    {
        return Err(QuestionRule::OptionSeparator { option: id() });
    }
    Ok(())
}

/// The first reference rule `target` breaks.
fn check_reference(target: &QuestionReference) -> Result<(), QuestionRule> {
    if target.target.trim().is_empty() {
        return Err(QuestionRule::EmptyTarget);
    }
    if target.target.contains(SEPARATOR) {
        return Err(QuestionRule::TargetSeparator);
    }
    let with_lines = matches!(
        target.kind(),
        QuestionReferenceKind::File | QuestionReferenceKind::Artefact
    );
    match &target.lines {
        Some(_) if !with_lines => Err(QuestionRule::LinesKind),
        Some(lines) if !is_lines(lines) => Err(QuestionRule::LinesForm),
        None if with_lines
            && target
                .target
                .rsplit_once(':')
                .is_some_and(|(_, tail)| is_lines(tail)) =>
        {
            Err(QuestionRule::TargetEndsInLines)
        }
        _ => Ok(()),
    }
}
