//! The three document rules: `blocking-questions`, `acceptance-criteria` and `first-of-kind`,
//! `evaluate_documents` and the functions it calls in `.mintswarm/dogfood/plan-approval/floor.py`.
//! `blocking-questions` also holds the plan's `duplicate` and `contradicts` rows that no
//! [`QuestionKind::MustDecide`] question names, by the relation stop rule of [`crate::related`].
//!
//! Every question kind is a [`QuestionKind`] of the frontmatter header, and its name is its serde
//! form: the floor holds no kind name of its own, and every decision on a kind is an exhaustive
//! match, so a kind the header adds fails to compile here until the floor handles it.

use std::collections::BTreeSet;

use mintswarm_domain::question::QuestionKind;
use mintswarm_domain::records::{Json, RuleResult};
use serde::Deserialize;
use serde::de::IntoDeserializer;

use super::rule;
use crate::frontmatter::{self, ReadError};
use crate::json;
use crate::markdown::{document_lines, headings, is_py_space, issue_body, py_strip, section};
use crate::py::{flat, repr_str};
use crate::related;

const KIND: &str = "- **Kind:**";
const COMPONENTS: &str = "- **Components:**";

/// Whether a question of `kind` is a `blocking-questions` reason: true for
/// [`QuestionKind::MustDecide`] and [`QuestionKind::Recommended`], false for
/// [`QuestionKind::Assumption`].
fn blocks(kind: QuestionKind) -> bool {
    match kind {
        QuestionKind::MustDecide | QuestionKind::Recommended => true,
        QuestionKind::Assumption => false,
    }
}

/// Whether a question of `kind` names the plan's `duplicate` and `contradicts` rows: true only for
/// [`QuestionKind::MustDecide`].
fn names_related(kind: QuestionKind) -> bool {
    match kind {
        QuestionKind::MustDecide => true,
        QuestionKind::Recommended | QuestionKind::Assumption => false,
    }
}

/// The kind after `kind` in declaration order, starting from `None` and ending in `None`.
fn next_kind(kind: Option<QuestionKind>) -> Option<QuestionKind> {
    match kind {
        None => Some(QuestionKind::MustDecide),
        Some(QuestionKind::MustDecide) => Some(QuestionKind::Recommended),
        Some(QuestionKind::Recommended) => Some(QuestionKind::Assumption),
        Some(QuestionKind::Assumption) => None,
    }
}

/// The name of `kind`: its serde form.
fn kind_name(kind: QuestionKind) -> String {
    match serde_json::to_value(kind) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{kind:?}"),
    }
}

/// The cause of a record question whose kind is not one of the header's:
/// `a question's kind is not <a>, <b> or <c>`, every kind by its name.
fn kind_cause() -> String {
    let names: Vec<String> = std::iter::successors(next_kind(None), |kind| next_kind(Some(*kind)))
        .map(kind_name)
        .collect();
    let listed = match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    };
    format!("a question's kind is not {listed}")
}

/// The kind a record question names, read through [`QuestionKind`]'s serde form.
fn record_kind(kind: Option<&Json>) -> Option<QuestionKind> {
    let Some(Json::String(kind)) = kind else {
        return None;
    };
    let deserializer: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
        kind.as_str().into_deserializer();
    QuestionKind::deserialize(deserializer).ok()
}

fn get<'j>(entries: &'j [(String, Json)], key: &str) -> Option<&'j Json> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The `(kind, question)` pairs of a result record, as `record_questions` reads them, or its
/// fixed cause when it is not usable.
fn record_questions(text: &str) -> Result<Vec<(QuestionKind, String)>, String> {
    let record = json::read(text).map_err(|_| "it is not strict JSON".to_owned())?;
    let Json::Object(entries) = &record else {
        return Err("it is not a JSON object".into());
    };
    let Some(Json::Array(questions)) = get(entries, "questions") else {
        return Err("its questions is not a list".into());
    };
    let mut pairs = Vec::with_capacity(questions.len());
    for question in questions {
        let Json::Object(fields) = question else {
            return Err("a question is not a JSON object".into());
        };
        let Some(kind) = record_kind(get(fields, "kind")) else {
            return Err(kind_cause());
        };
        let Some(Json::String(text)) = get(fields, "question") else {
            return Err("a question's question is not a string".into());
        };
        pairs.push((kind, text.clone()));
    }
    Ok(pairs)
}

/// The `(kind, question)` pairs of a document's frontmatter header.
fn header_questions(document: &frontmatter::Document) -> Vec<(QuestionKind, String)> {
    document
        .frontmatter
        .header()
        .questions
        .iter()
        .map(|question| (question.kind, question.question.clone()))
        .collect()
}

/// The plan's related reasons under `blocking-questions`, as `plan_related_reasons` gives them:
/// one per `duplicate` or `contradicts` row of the plan's own frontmatter that no
/// [`QuestionKind::MustDecide`] question names, `plan: ` followed by the finding exactly as
/// [`crate::related::unquestioned`] words it, whose text is fixed.
///
/// A plan whose first line is not exactly `---`, or whose frontmatter does not read, has no
/// related list: the footprint rule already says so. The questions come from the record when
/// there is one, none when it is not usable, and otherwise from the frontmatter.
fn plan_related_reasons(text: &str, record: Option<&str>) -> Vec<String> {
    if text.split('\n').next() != Some("---") {
        return Vec::new();
    }
    let Ok(document) = frontmatter::read(text) else {
        return Vec::new();
    };
    let Some(rows) = document.frontmatter.related() else {
        return Vec::new();
    };
    let questions = match record {
        Some(record) => record_questions(record).unwrap_or_default(),
        None => header_questions(&document),
    };
    let naming: Vec<&str> = questions
        .iter()
        .filter(|(kind, _)| names_related(*kind))
        .map(|(_, question)| question.as_str())
        .collect();
    related::unquestioned(rows, &naming)
        .into_iter()
        .map(|reason| format!("plan: {reason}"))
        .collect()
}

/// The `blocking-questions` reasons of one document, as `question_reasons` gives them; `record`
/// is the text of its result record, or `None` when it has none.
///
/// The questions come from the record when there is one, and otherwise from the document's
/// frontmatter header; prose is never read. Each [`QuestionKind::MustDecide`] or
/// [`QuestionKind::Recommended`] question is one reason,
/// `<what>: blocking question (<kind>): <question>`.
fn question_reasons(text: &str, what: &str, record: Option<&str>) -> Vec<String> {
    let pairs = match record {
        Some(record) => match record_questions(record) {
            Ok(pairs) => pairs,
            Err(cause) => return vec![format!("{what}: the result record is not usable: {cause}")],
        },
        None => match frontmatter::read(text) {
            Ok(document) => header_questions(&document),
            Err(ReadError::NoBlock) => {
                return vec![format!("{what}: no result record and no frontmatter")];
            }
            Err(_) => return vec![format!("{what}: the frontmatter is not usable")],
        },
    };
    pairs
        .iter()
        .filter(|(kind, _)| blocks(*kind))
        .map(|(kind, question)| {
            format!(
                "{what}: blocking question ({}): {}",
                kind_name(*kind),
                flat(question)
            )
        })
        .collect()
}

/// The words of `text` joined by single spaces: `" ".join(text.split())`.
fn normalise(text: &str) -> String {
    text.split(is_py_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// What follows a list marker when `rest` is all of the line after it: `None` unless it is empty
/// or starts with a space or tab, which `(?:[ \t]+|$)(.*)` then drops.
fn after_marker(rest: &str) -> Option<&str> {
    if rest.is_empty() || rest.starts_with([' ', '\t']) {
        Some(rest.trim_start_matches([' ', '\t']))
    } else {
        None
    }
}

/// The text of a criterion item on `line`, by `floor.py`'s `ITEM` and `CHECKBOX`.
fn item(line: &str) -> Option<&str> {
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = if digits > 0 {
        line[digits..].strip_prefix(['.', ')'])?
    } else {
        line.strip_prefix(['-', '*', '+'])?
    };
    let rest = after_marker(rest)?;
    let boxed = rest
        .strip_prefix("[ ]")
        .or_else(|| rest.strip_prefix("[x]"))
        .and_then(after_marker);
    Some(boxed.unwrap_or(rest))
}

/// The issue's criteria, as `issue_criteria` reads them.
fn issue_criteria(text: &str) -> Result<Vec<String>, String> {
    let lines = document_lines(text);
    let body = issue_body(&lines);
    let found = section(body, "Acceptance criteria", &[1, 2])
        .map_err(|error| error.message("the issue document", "Acceptance criteria"))?;
    let mut criteria: Vec<Vec<&str>> = Vec::new();
    let mut open = false;
    let mut gap = false;
    for line in found.body {
        if py_strip(line).is_empty() {
            gap = true;
            continue;
        }
        if let Some(text) = item(line) {
            criteria.push(vec![text]);
            open = true;
        } else if open && (!gap || line.starts_with([' ', '\t'])) {
            if let Some(current) = criteria.last_mut() {
                current.push(line);
            }
        } else {
            open = false;
        }
        gap = false;
    }
    Ok(criteria
        .iter()
        .map(|parts| normalise(&parts.join(" ")))
        .collect())
}

/// The cells of a table row, as `table_cells` splits them.
pub(crate) fn table_cells(line: &str) -> Vec<String> {
    let mut row = py_strip(line);
    if let Some(rest) = row.strip_prefix('|') {
        row = rest;
    }
    if row.ends_with('|') && !row.ends_with("\\|") {
        row = &row[..row.len() - 1];
    }
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut previous = None;
    for c in row.chars() {
        if c == '|' && previous != Some('\\') {
            cells.push(std::mem::take(&mut cell));
        } else {
            cell.push(c);
        }
        previous = Some(c);
    }
    cells.push(cell);
    cells
        .into_iter()
        .map(|cell| cell.replace("\\|", "|"))
        .collect()
}

/// Whether `cell` is a separator cell: `[ \t]*:?-{3,}:?[ \t]*`.
pub(crate) fn is_separator(cell: &str) -> bool {
    let core = cell.trim_matches([' ', '\t']);
    let core = core.strip_prefix(':').unwrap_or(core);
    let core = core.strip_suffix(':').unwrap_or(core);
    core.len() >= 3 && core.chars().all(|c| c == '-')
}

/// The criteria the plan's `## Verification` table quotes, as `plan_criteria` reads them.
fn plan_criteria(text: &str) -> Result<Vec<String>, String> {
    let lines = document_lines(text);
    let found = section(&lines, "Verification", &[1, 2])
        .map_err(|error| error.message("the plan", "Verification"))?;
    let rows = found
        .body
        .iter()
        .position(|line| !py_strip(line).is_empty())
        .map_or(&[][..], |first| &found.body[first..]);
    let table: Vec<&str> = rows
        .iter()
        .take_while(|line| line.trim_start_matches([' ', '\t']).starts_with('|'))
        .copied()
        .collect();
    if table.len() < 2 || !table_cells(table[1]).iter().all(|c| is_separator(c)) {
        return Err(
            "the plan: '## Verification' does not start with a table header and a '---' row".into(),
        );
    }
    Ok(table[2..]
        .iter()
        .map(|line| {
            table_cells(line)
                .first()
                .map_or_else(String::new, |cell| normalise(cell))
        })
        .collect())
}

/// The `acceptance-criteria` reasons, as `criteria_reasons` gives them.
fn criteria_reasons(issue: &str, plan: &str) -> Vec<String> {
    let wanted = match issue_criteria(issue) {
        Ok(wanted) if wanted.is_empty() => {
            return vec!["the issue document: '## Acceptance criteria' holds no criteria".into()];
        }
        Ok(wanted) => wanted,
        Err(reason) => return vec![reason],
    };
    let quoted = match plan_criteria(plan) {
        Ok(quoted) => quoted,
        Err(reason) => return vec![reason],
    };
    let mut reasons = Vec::new();
    let mut remaining = quoted.clone();
    for criterion in &wanted {
        match remaining.iter().position(|row| row == criterion) {
            Some(at) => {
                remaining.remove(at);
            }
            None => reasons.push(format!(
                "the Verification table lacks the criterion: {}",
                flat(criterion)
            )),
        }
    }
    let mut extra = wanted;
    for row in &quoted {
        match extra.iter().position(|criterion| criterion == row) {
            Some(at) => {
                extra.remove(at);
            }
            None => reasons.push(format!(
                "the Verification table has a row that is not a criterion of the issue: {}",
                flat(row)
            )),
        }
    }
    reasons
}

/// The value of the one header line starting with `marker`, or why there is none.
fn header_value<'a>(header: &[&'a str], marker: &str) -> Result<&'a str, String> {
    let found: Vec<&str> = header
        .iter()
        .copied()
        .filter(|line| line.starts_with(marker))
        .collect();
    match found.as_slice() {
        [line] => Ok(py_strip(&line[marker.len()..])),
        _ => Err(format!(
            "the issue document's header has {} '{marker}' lines, expected 1",
            found.len()
        )),
    }
}

/// The scope of `subject` when it starts as `[A-Za-z]+\(([^()]*)\)!?: ` matches: the text
/// between the parentheses.
fn scope(subject: &str) -> Option<&str> {
    let rest = subject.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    if rest.len() == subject.len() {
        return None;
    }
    let rest = rest.strip_prefix('(')?;
    let end = rest.find(['(', ')'])?;
    let after = rest[end..].strip_prefix(')')?;
    after
        .strip_prefix('!')
        .unwrap_or(after)
        .starts_with(": ")
        .then(|| &rest[..end])
}

/// The `first-of-kind` reasons, as `first_of_kind_reasons` gives them.
fn first_of_kind_reasons(issue: &str, components: &[String], subjects: &[&str]) -> Vec<String> {
    let lines = document_lines(issue);
    let body = issue_body(&lines);
    let first = headings(body)
        .into_iter()
        .find(|(_, level)| *level == 2)
        .map_or(body.len(), |(i, _)| i);
    let header = &body[..first];
    let mut reasons = Vec::new();
    match header_value(header, KIND) {
        Err(why) => reasons.push(why),
        Ok(kind) if kind != "implementation" => reasons.push(format!(
            "the issue's kind is {}, not implementation",
            repr_str(&flat(kind))
        )),
        Ok(_) => {}
    }
    match header_value(header, COMPONENTS) {
        Err(why) => reasons.push(why),
        Ok(named) => {
            let listed: BTreeSet<&str> = named.split(',').map(py_strip).collect();
            let given: BTreeSet<&str> = components.iter().map(String::as_str).collect();
            if listed != given {
                reasons.push(format!(
                    "the issue's components are {}, not --components {}",
                    repr_str(&flat(named)),
                    components.join(",")
                ));
            }
        }
    }
    if !reasons.is_empty() {
        return reasons;
    }
    let scopes: BTreeSet<&str> = subjects
        .iter()
        .filter_map(|subject| scope(subject))
        .flat_map(|scope| scope.split(','))
        .collect();
    for component in components {
        if !scopes.contains(component.as_str()) {
            reasons.push(format!(
                "first of its kind: no commit reachable from the base commit has a subject scoped \
                 ({component})"
            ));
        }
    }
    reasons
}

/// The documents the three rules read, as text.
pub struct Documents<'a> {
    /// The plan.
    pub plan: &'a str,
    /// The issue document, when given.
    pub issue: Option<&'a str>,
    /// The analysis, when given.
    pub analysis: Option<&'a str>,
    /// The analysis's result record, when there is one; read only with the analysis.
    pub analysis_record: Option<&'a str>,
    /// The plan's result record, when there is one.
    pub plan_record: Option<&'a str>,
}

/// The three document rules, in order, as `evaluate_documents` gives them.
pub fn evaluate(
    documents: &Documents<'_>,
    components: &[String],
    subjects: &[&str],
) -> Vec<RuleResult> {
    let mut reasons = match documents.analysis {
        None => vec!["no analysis given (--analysis)".to_owned()],
        Some(analysis) => question_reasons(analysis, "analysis", documents.analysis_record),
    };
    reasons.extend(question_reasons(
        documents.plan,
        "plan",
        documents.plan_record,
    ));
    reasons.extend(plan_related_reasons(documents.plan, documents.plan_record));
    let no_issue = || vec!["no issue document given (--issue-document)".to_owned()];
    vec![
        rule("blocking-questions", reasons),
        rule(
            "acceptance-criteria",
            documents
                .issue
                .map_or_else(no_issue, |issue| criteria_reasons(issue, documents.plan)),
        ),
        rule(
            "first-of-kind",
            documents.issue.map_or_else(no_issue, |issue| {
                first_of_kind_reasons(issue, components, subjects)
            }),
        ),
    ]
}
