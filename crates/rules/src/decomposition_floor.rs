//! The decomposition floor over a bound input bundle: the pure part of
//! `.mintswarm/dogfood/decomposition-approval/floor.py`.
//!
//! [`floor`] takes a [`Bundle`], the decomposition and the parent issue's document, each held to
//! its sha256, the base and the raw config at the base, and gives the `floor.json` record with
//! the verdict and each rule's outcome, or [`Unusable`] where `floor.py` exits 2. The children
//! are read from the decomposition's frontmatter through [`frontmatter::read`], once, and each
//! child's body is its `### <key>` section under `## Children`. It checks structure, and the
//! related list against the questions:
//!
//! - `children-block`: the frontmatter reads as a decomposition's, and its `children` list is
//!   not empty;
//! - `unique-keys`: no key is empty, and no two children share a key;
//! - `child-component`: an implementation child names one or more components, each once;
//! - `known-components`: every name in a child's `components` is a component of the base config;
//! - `depends-on-siblings`: `depends_on` names only siblings;
//! - `no-cycles`: the dependencies have no cycle;
//! - `external-waits`: each external wait is a positive issue number;
//! - `child-sections`: each child has exactly one `### <key>` section under `## Children`, and
//!   no such section names an unknown key;
//! - `section-layout`: each child's section holds nothing before `#### Problem`, its `####`
//!   subsections are exactly [`LAYOUT`] in that order, and `#### Acceptance criteria` holds a
//!   numbered item;
//! - `coverage`: each numbered criterion of the issue has a row in `## Coverage`;
//! - `related-questions`: each `duplicate` or `contradicts` row of the frontmatter's `related`
//!   list has a `must_decide` question of its header naming its item, by the relation stop rule
//!   of [`crate::related`]; clean when the frontmatter does not read as a decomposition's, which
//!   `children-block` holds.
//!
//! Headings are found outside fenced blocks only. After a `children-block` hit the child rules
//! ([`CHILD_RULES`]) are not evaluated. Its reasons are the floor's own fixed wording, never the
//! reader's. It reads nothing itself: extracting the bundle from git and writing the verdict
//! belong to the caller.

use mintswarm_config::parse_yaml;
use mintswarm_domain::question::QuestionKind;
use mintswarm_domain::records::{BaseRef, Json, RuleResult, Verdict as RuleVerdict};
use mintswarm_domain::{
    ChildKind, DecompositionChild, DecompositionData, Frontmatter, KindFrontmatter,
};
use serde_json::Value;

use crate::binding::digest;
use crate::exit::{Outcome, Unusable, Verdict};
use crate::frontmatter;
use crate::json::{self, Style};
use crate::markdown::{document_lines, headings_to, issue_body, py_strip, section};
use crate::plan_floor::documents::{is_separator, table_cells};
use crate::plan_floor::{Item, rule, verdict_name};
use crate::py::repr_str;
use crate::related;

/// The tool's name, as the verdict records it.
pub const TOOL: &str = "mintswarm-decomposition-floor";

/// The verdict's version.
pub const VERSION: i64 = 3;

/// The rules, in the order they are evaluated and reported.
pub const RULES: [&str; 11] = [
    "children-block",
    "unique-keys",
    "child-component",
    "known-components",
    "depends-on-siblings",
    "no-cycles",
    "external-waits",
    "child-sections",
    "section-layout",
    "coverage",
    "related-questions",
];

/// The rules that read the children, not evaluated after a `children-block` hit.
pub const CHILD_RULES: [&str; 8] = [
    "unique-keys",
    "child-component",
    "known-components",
    "depends-on-siblings",
    "no-cycles",
    "external-waits",
    "child-sections",
    "section-layout",
];

/// The `children-block` reason for a decomposition whose frontmatter does not read as a
/// decomposition's.
pub const NOT_A_DECOMPOSITION: &str =
    "the decomposition: its frontmatter does not read as a decomposition";

/// The `children-block` reason for an empty `children` list.
pub const NO_CHILDREN: &str = "the decomposition: 'children' is empty";

/// The `####` subsections of a child's section, in their order.
pub const LAYOUT: [&str; 4] = [
    "Problem",
    "Suggested approach",
    "Non-goals",
    "Acceptance criteria",
];

/// What the decomposition floor reads, each document bound by its sha256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    /// The decomposition.
    pub decomposition: Item,
    /// The parent issue's document.
    pub issue_document: Item,
    /// The base ref as given and the commit it resolves to.
    pub base: BaseRef,
    /// The repository config's source document at the base commit, at its own path, which the
    /// record names.
    pub config: Item,
}

/// The verdict the floor reaches.
#[derive(Clone, Debug, PartialEq)]
pub struct Floor {
    record: Json,
    rules: Vec<RuleResult>,
    verdict: RuleVerdict,
}

impl Floor {
    /// The verdict record, as `floor.json` holds it, in `floor.py`'s key order.
    pub fn record(&self) -> &Json {
        &self.record
    }

    /// The rules evaluated, in [`RULES`] order.
    pub fn rules(&self) -> &[RuleResult] {
        &self.rules
    }

    /// The outcome: [`Verdict::Hit`] when any rule is hit, else [`Verdict::Clean`].
    pub fn outcome(&self) -> Outcome {
        Ok(match self.verdict {
            RuleVerdict::Hit => Verdict::Hit,
            RuleVerdict::Clean => Verdict::Clean,
        })
    }

    /// The text of `floor.json`, as `json.dumps(verdict, indent=2, ensure_ascii=False) + "\n"`
    /// writes it.
    pub fn text(&self) -> String {
        json::to_file_text(&self.record, Style::DISK)
    }

    /// What the floor prints: one `{result:<7} {rule}` line per rule evaluated, with `: ` and its
    /// first reason when it has one, then `floor: clean` or `floor: hit`.
    pub fn lines(&self) -> String {
        let mut lines = String::new();
        for rule in &self.rules {
            lines.push_str(&format!("{:<7} {}", verdict_name(rule.result), rule.rule));
            if let Some(first) = rule.reasons.first() {
                lines.push_str(&format!(": {first}"));
            }
            lines.push('\n');
        }
        lines.push_str(&format!("floor: {}\n", verdict_name(self.verdict)));
        lines
    }
}

/// The verdict `floor.py` reaches on the inputs `bundle` holds, or why they cannot be used.
///
/// Each document's binding, the config's last, is checked first. Then the config at the base must
/// be UTF-8, must parse as YAML, must be a mapping, and its `components` must be a mapping; the
/// documents must be UTF-8. The rules run in [`RULES`] order.
pub fn floor(bundle: &Bundle) -> Result<Floor, Unusable> {
    for (what, item) in [
        ("decomposition", &bundle.decomposition),
        ("issue document", &bundle.issue_document),
        ("config", &bundle.config),
    ] {
        if digest(&item.bytes) != item.sha256 {
            return Err(Unusable::new(format!(
                "the {what} {} does not match its sha256 binding {}",
                item.path, item.sha256
            )));
        }
    }
    let components = components(&bundle.config, &bundle.base.commit.0)?;
    let decomposition = text("decomposition", &bundle.decomposition)?;
    let issue = text("issue document", &bundle.issue_document)?;
    let (rules, not_evaluated) = conclude(decomposition, issue, &components);
    let verdict = if rules.iter().any(|r| r.result == RuleVerdict::Hit) {
        RuleVerdict::Hit
    } else {
        RuleVerdict::Clean
    };
    let record = record_json(bundle, &components, verdict, &rules, &not_evaluated);
    Ok(Floor {
        record,
        rules,
        verdict,
    })
}

/// The component names of the config `item` at `commit`, sorted; the lines name its path.
fn components(item: &Item, commit: &str) -> Result<Vec<String>, Unusable> {
    let path = &item.path;
    let text = std::str::from_utf8(&item.bytes)
        .map_err(|_| Unusable::new(format!("config: {path} at the base is not UTF-8")))?;
    let value = parse_yaml(text)
        .map_err(|_| Unusable::new(format!("config: {path} at the base is not valid YAML")))?;
    let Value::Object(config) = value else {
        return Err(Unusable::new(format!(
            "{path} at {commit} is not a mapping"
        )));
    };
    let Some(Value::Object(components)) = config.get("components") else {
        return Err(Unusable::new(format!(
            "config: components at {commit} is not a mapping"
        )));
    };
    let mut names: Vec<String> = components.keys().cloned().collect();
    names.sort();
    Ok(names)
}

fn text<'b>(what: &str, item: &'b Item) -> Result<&'b str, Unusable> {
    std::str::from_utf8(&item.bytes).map_err(|error| {
        Unusable::new(format!(
            "cannot read the {what} {}: it is not UTF-8 at byte {}",
            item.path,
            error.valid_up_to()
        ))
    })
}

fn string(s: &str) -> Json {
    Json::String(s.to_owned())
}

fn strings(items: &[String]) -> Json {
    Json::Array(items.iter().map(|s| string(s)).collect())
}

fn bound_json(item: &Item) -> Json {
    Json::Object(vec![
        ("path".into(), string(&item.path)),
        ("sha256".into(), string(&item.sha256)),
    ])
}

/// The record as a JSON tree in `floor.py`'s key order.
fn record_json(
    bundle: &Bundle,
    components: &[String],
    verdict: RuleVerdict,
    rules: &[RuleResult],
    not_evaluated: &[String],
) -> Json {
    let rules = rules
        .iter()
        .map(|r| {
            Json::Object(vec![
                ("rule".into(), string(&r.rule)),
                ("result".into(), string(verdict_name(r.result))),
                ("reasons".into(), strings(&r.reasons)),
            ])
        })
        .collect();
    Json::Object(vec![
        ("tool".into(), string(TOOL)),
        ("version".into(), Json::Int(VERSION)),
        ("decomposition".into(), bound_json(&bundle.decomposition)),
        ("issue_document".into(), bound_json(&bundle.issue_document)),
        (
            "base".into(),
            Json::Object(vec![
                ("ref".into(), string(&bundle.base.reference)),
                ("commit".into(), string(&bundle.base.commit.0)),
            ]),
        ),
        ("config".into(), string(&bundle.config.path)),
        ("components".into(), strings(components)),
        ("verdict".into(), string(verdict_name(verdict))),
        ("rules".into(), Json::Array(rules)),
        ("not_evaluated".into(), strings(not_evaluated)),
    ])
}

/// The rules evaluated on the documents, and the rules not evaluated: `floor.py`'s `conclude`.
fn conclude(
    decomposition: &str,
    issue: &str,
    components: &[String],
) -> (Vec<RuleResult>, Vec<String>) {
    let mut results = Vec::new();
    let mut skipped = Vec::new();
    let document = frontmatter::read(decomposition).ok();
    let read = document
        .as_ref()
        .and_then(|document| match &document.frontmatter {
            KindFrontmatter::Decomposition(read) => Some(read),
            _ => None,
        });
    match read_children(read) {
        Err(reason) => {
            results.push(rule("children-block", vec![reason.to_owned()]));
            skipped = CHILD_RULES.iter().map(|r| (*r).to_owned()).collect();
        }
        Ok(children) => {
            let lines = document_lines(decomposition);
            results.push(rule("children-block", Vec::new()));
            results.push(rule("unique-keys", key_reasons(&children)));
            results.push(rule("child-component", component_reasons(&children)));
            results.push(rule(
                "known-components",
                known_reasons(&children, components),
            ));
            results.push(rule("depends-on-siblings", sibling_reasons(&children)));
            results.push(rule("no-cycles", cycle_reasons(&children)));
            results.push(rule("external-waits", wait_reasons(&children)));
            let (sections, layout) = match child_sections(&lines) {
                Ok(found) => (
                    section_reasons(&children, &found),
                    layout_reasons(&children, &found),
                ),
                Err(reason) => (vec![reason], Vec::new()),
            };
            results.push(rule("child-sections", sections));
            results.push(rule("section-layout", layout));
        }
    }
    results.push(rule("coverage", coverage_reasons(issue, decomposition)));
    results.push(rule("related-questions", related_reasons(read)));
    (results, skipped)
}

/// The `related-questions` reasons: one `the decomposition: <relation> <item>: no must_decide
/// question names it` per `duplicate` or `contradicts` row no `must_decide` question of the
/// header names; none when the frontmatter does not read as a decomposition's.
fn related_reasons(read: Option<&Frontmatter<DecompositionData>>) -> Vec<String> {
    let Some(read) = read else {
        return Vec::new();
    };
    let must_decide: Vec<&str> = read
        .header
        .questions
        .iter()
        .filter(|question| question.kind == QuestionKind::MustDecide)
        .map(|question| question.question.as_str())
        .collect();
    related::unquestioned(&read.data.related, &must_decide)
        .into_iter()
        .map(|reason| format!("the decomposition: {reason}"))
        .collect()
}

// --- the children -----------------------------------------------------------

/// The children of the decomposition's frontmatter, `read` when it reads as a decomposition's,
/// or the `children-block` reason.
fn read_children(
    read: Option<&Frontmatter<DecompositionData>>,
) -> Result<Vec<DecompositionChild>, &'static str> {
    let children = read.ok_or(NOT_A_DECOMPOSITION)?.data.children.clone();
    if children.is_empty() {
        return Err(NO_CHILDREN);
    }
    Ok(children)
}

/// The keys of `children` in order, each once.
fn unique_keys(children: &[DecompositionChild]) -> Vec<&str> {
    let mut keys: Vec<&str> = Vec::new();
    for child in children {
        if !keys.contains(&child.key.as_str()) {
            keys.push(&child.key);
        }
    }
    keys
}

fn key_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let mut reasons = Vec::new();
    let mut repeated: Vec<&str> = Vec::new();
    for (index, child) in children.iter().enumerate() {
        let key = child.key.as_str();
        if key.is_empty() {
            reasons.push(format!("child {}: the key is empty", index + 1));
        } else if children[..index].iter().any(|c| c.key == key) && !repeated.contains(&key) {
            repeated.push(key);
            reasons.push(format!(
                "the key {} is used by more than one child",
                repr_str(key)
            ));
        }
    }
    reasons
}

fn component_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let mut reasons = Vec::new();
    for c in children {
        if c.kind != ChildKind::Implementation {
            continue;
        }
        let key = repr_str(&c.key);
        let names = &c.components;
        if names.is_empty() || names.iter().any(String::is_empty) {
            reasons.push(format!(
                "child {key}: an implementation child needs a non-empty 'components' list of names"
            ));
            continue;
        }
        for (index, name) in names.iter().enumerate() {
            if names[index + 1..].contains(name) && !names[..index].contains(name) {
                reasons.push(format!(
                    "child {key}: components names {} twice",
                    repr_str(name)
                ));
            }
        }
    }
    reasons
}

fn known_reasons(children: &[DecompositionChild], components: &[String]) -> Vec<String> {
    let mut reasons = Vec::new();
    for c in children {
        let mut seen: Vec<&str> = Vec::new();
        for name in &c.components {
            if seen.contains(&name.as_str()) {
                continue;
            }
            seen.push(name);
            if !components.iter().any(|known| known == name) {
                reasons.push(format!(
                    "child {}: component {} is not in the base config",
                    repr_str(&c.key),
                    repr_str(name)
                ));
            }
        }
    }
    reasons
}

fn sibling_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let mut reasons = Vec::new();
    for c in children {
        for dep in &c.depends_on {
            if !children.iter().any(|sibling| &sibling.key == dep) {
                reasons.push(format!(
                    "child {}: depends_on names {}, which is not a sibling",
                    repr_str(&c.key),
                    repr_str(dep)
                ));
            }
        }
    }
    reasons
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Colour {
    White,
    Grey,
    Black,
}

/// One reason per back edge found by a three-colour depth-first search over the sibling edges,
/// children and edges in document order, duplicate edges kept. An edge goes to the first child
/// with the key it names.
fn cycle_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let index = |key: &str| children.iter().position(|c| c.key == key);
    let edges: Vec<Vec<usize>> = children
        .iter()
        .map(|c| c.depends_on.iter().filter_map(|dep| index(dep)).collect())
        .collect();
    let mut colour = vec![Colour::White; children.len()];
    let mut path = Vec::new();
    let mut reasons = Vec::new();

    fn visit(
        node: usize,
        children: &[DecompositionChild],
        edges: &[Vec<usize>],
        colour: &mut [Colour],
        path: &mut Vec<usize>,
        reasons: &mut Vec<String>,
    ) {
        colour[node] = Colour::Grey;
        path.push(node);
        for &dep in &edges[node] {
            match colour[dep] {
                Colour::Grey => {
                    let from = path.iter().position(|n| *n == dep).unwrap_or(0);
                    let cycle: Vec<&str> = path[from..]
                        .iter()
                        .chain(std::iter::once(&dep))
                        .map(|n| children[*n].key.as_str())
                        .collect();
                    reasons.push(format!(
                        "the dependencies form a cycle: {}",
                        cycle.join(", ")
                    ));
                }
                Colour::White => visit(dep, children, edges, colour, path, reasons),
                Colour::Black => {}
            }
        }
        path.pop();
        colour[node] = Colour::Black;
    }

    for node in 0..children.len() {
        if colour[node] == Colour::White {
            visit(node, children, &edges, &mut colour, &mut path, &mut reasons);
        }
    }
    reasons
}

fn wait_reasons(children: &[DecompositionChild]) -> Vec<String> {
    children
        .iter()
        .flat_map(|c| {
            c.external_waits
                .iter()
                .filter(|wait| **wait == 0)
                .map(move |wait| {
                    format!(
                        "child {}: external wait {wait} is not a positive issue number",
                        repr_str(&c.key)
                    )
                })
        })
        .collect()
}

// --- the child sections -------------------------------------------------------

/// A `### <name>` section under `## Children`: the lines after its heading up to the next `###`
/// heading or the end of `## Children`, and its `####` subsections.
struct ChildSection<'a> {
    name: &'a str,
    body: &'a [&'a str],
    /// The index in `body` and the title of each `####` heading, in order.
    subsections: Vec<(usize, &'a str)>,
}

/// The `### ` sections under `## Children`, in document order, or the `child-sections` reason
/// when the document has no single `## Children` section.
fn child_sections<'a>(lines: &'a [&'a str]) -> Result<Vec<ChildSection<'a>>, String> {
    let body = section(lines, "Children", &[1, 2])
        .map_err(|error| error.message("the decomposition", "Children"))?
        .body;
    let marks = headings_to(body, 4);
    let starts: Vec<usize> = marks
        .iter()
        .filter(|(_, level)| *level == 3)
        .map(|(index, _)| *index)
        .collect();
    let mut found = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(body.len());
        let subsections = marks
            .iter()
            .filter(|(index, level)| *level == 4 && *index > start && *index < end)
            .map(|(index, _)| (index - start - 1, py_strip(&body[*index][5..])))
            .collect();
        found.push(ChildSection {
            name: py_strip(&body[start][4..]),
            body: &body[start + 1..end],
            subsections,
        });
    }
    Ok(found)
}

fn section_reasons(children: &[DecompositionChild], sections: &[ChildSection<'_>]) -> Vec<String> {
    let keys = unique_keys(children);
    let mut reasons = Vec::new();
    for key in &keys {
        match sections.iter().filter(|s| s.name == *key).count() {
            0 => reasons.push(format!(
                "child {}: no '### {key}' section under '## Children'",
                repr_str(key)
            )),
            1 => {}
            count => reasons.push(format!(
                "child {}: {count} '### {key}' sections under '## Children'",
                repr_str(key)
            )),
        }
    }
    for found in sections {
        if !keys.contains(&found.name) {
            reasons.push(format!(
                "the decomposition: '### {}' under '## Children' names no child",
                found.name
            ));
        }
    }
    reasons
}

fn layout_reasons(children: &[DecompositionChild], sections: &[ChildSection<'_>]) -> Vec<String> {
    let keys = unique_keys(children);
    let mut reasons = Vec::new();
    for found in sections.iter().filter(|s| keys.contains(&s.name)) {
        let key = repr_str(found.name);
        let first = found
            .subsections
            .first()
            .map_or(found.body.len(), |(index, _)| *index);
        if found.body[..first]
            .iter()
            .any(|line| !py_strip(line).is_empty())
        {
            reasons.push(format!("child {key}: text before '#### Problem'"));
        }
        let titles: Vec<&str> = found.subsections.iter().map(|(_, title)| *title).collect();
        if titles != LAYOUT {
            reasons.push(format!(
                "child {key}: its '####' subsections are {}, not {}",
                list(&titles),
                list(&LAYOUT)
            ));
        }
        if let Some(n) = titles.iter().position(|t| *t == "Acceptance criteria") {
            let start = found.subsections[n].0 + 1;
            let end = found
                .subsections
                .get(n + 1)
                .map_or(found.body.len(), |(index, _)| *index);
            if !found.body[start..end]
                .iter()
                .any(|line| criterion(line).is_some())
            {
                reasons.push(format!(
                    "child {key}: '#### Acceptance criteria' holds no numbered item"
                ));
            }
        }
    }
    reasons
}

/// `items` as Python writes a list of strings.
fn list(items: &[&str]) -> String {
    let items: Vec<String> = items.iter().map(|item| repr_str(item)).collect();
    format!("[{}]", items.join(", "))
}

// --- coverage ---------------------------------------------------------------

/// The number of a criterion item at the start of `line`, by `floor.py`'s `CRITERION`:
/// `([0-9]+)[.)](?:[ \t]|$)`.
fn criterion(line: &str) -> Option<&str> {
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return None;
    }
    let rest = line[digits..].strip_prefix(['.', ')'])?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(&line[..digits])
}

fn coverage_reasons(issue: &str, decomposition: &str) -> Vec<String> {
    let issue_lines = document_lines(issue);
    let criteria = match section(issue_body(&issue_lines), "Acceptance criteria", &[1, 2]) {
        Ok(found) => found.body,
        Err(error) => return vec![error.message("the issue document", "Acceptance criteria")],
    };
    let numbers: Vec<&str> = criteria.iter().filter_map(|line| criterion(line)).collect();
    if numbers.is_empty() {
        return vec![
            "the issue document: '## Acceptance criteria' holds no numbered criterion".into(),
        ];
    }
    let lines = document_lines(decomposition);
    let coverage = match section(&lines, "Coverage", &[1, 2]) {
        Ok(found) => found.body,
        Err(error) => return vec![error.message("the decomposition", "Coverage")],
    };
    let start = coverage
        .iter()
        .position(|line| !py_strip(line).is_empty())
        .unwrap_or(coverage.len());
    let table: Vec<&str> = coverage[start..]
        .iter()
        .take_while(|line| line.trim_start_matches([' ', '\t']).starts_with('|'))
        .copied()
        .collect();
    if table.len() < 2 || !table_cells(table[1]).iter().all(|c| is_separator(c)) {
        return vec![
            "the decomposition: '## Coverage' does not start with a table header and a '---' row"
                .into(),
        ];
    }
    let rows: Vec<Vec<String>> = table[2..].iter().map(|line| table_cells(line)).collect();
    numbers
        .into_iter()
        .filter(|n| {
            let dot = format!("{n}.");
            let paren = format!("{n})");
            !rows.iter().any(|cells| {
                cells.len() >= 2
                    && {
                        let first = py_strip(&cells[0]);
                        first.starts_with(&dot) || first.starts_with(&paren)
                    }
                    && !py_strip(&cells[1]).is_empty()
            })
        })
        .map(|n| format!("criterion {n} of the issue has no Coverage row"))
        .collect()
}
