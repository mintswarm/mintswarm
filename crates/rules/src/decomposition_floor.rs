//! The decomposition floor over a bound input bundle: the pure part of
//! `.mintswarm/dogfood/decomposition-approval/floor.py`.
//!
//! [`floor`] takes a [`Bundle`], the decomposition and the parent issue's document, each held to
//! its sha256, the base and the raw config at the base, and gives the `floor.json` record with
//! the verdict and each rule's outcome, or [`Unusable`] where `floor.py` exits 2. It checks
//! structure only:
//!
//! - `children-block`: the `## Children` section opens with a `` ```yaml `` fence whose block
//!   parses and has the decompose stage's shape;
//! - `child-kind`: each child's kind is `implementation` or `plan`;
//! - `child-component`: an implementation child names one or more components, each once, in a
//!   `components` list;
//! - `known-components`: every name in a child's `components` is a component of the base config;
//! - `depends-on-siblings`: `depends_on` names only siblings;
//! - `no-cycles`: the dependencies have no cycle;
//! - `coverage`: each numbered criterion of the issue has a row in `## Coverage`.
//!
//! After a `children-block` hit the child rules ([`CHILD_RULES`]) are not evaluated. A reason
//! for a children block that does not parse is the floor's own fixed wording, never the
//! parser's. It reads nothing itself: extracting the bundle from git and writing the verdict
//! belong to the caller.

use mintswarm_config::parse_yaml;
use mintswarm_domain::records::{BaseRef, Json, RuleResult, Verdict as RuleVerdict};
use serde_json::Value;

use crate::binding::digest;
use crate::exit::{Outcome, Unusable, Verdict};
use crate::json::{self, Style};
use crate::markdown::{document_lines, issue_body, py_rstrip, py_strip, section};
use crate::plan_floor::documents::{is_separator, table_cells};
use crate::plan_floor::{Item, rule, verdict_name};
use crate::py::{repr, repr_str};

/// The tool's name, as the verdict records it.
pub const TOOL: &str = "mintswarm-decomposition-floor";

/// The verdict's version.
pub const VERSION: i64 = 1;

/// The rules, in the order they are evaluated and reported.
pub const RULES: [&str; 7] = [
    "children-block",
    "child-kind",
    "child-component",
    "known-components",
    "depends-on-siblings",
    "no-cycles",
    "coverage",
];

/// The rules that read the children, not evaluated after a `children-block` hit.
pub const CHILD_RULES: [&str; 5] = [
    "child-kind",
    "child-component",
    "known-components",
    "depends-on-siblings",
    "no-cycles",
];

/// The kinds a child may have.
const KINDS: [&str; 2] = ["implementation", "plan"];

/// The fixed reason for a children block that does not parse as one YAML document.
pub const UNPARSABLE: &str = "the children block does not parse";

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
/// be UTF-8, must
/// parse as YAML, must be a mapping, and its `components` must be a mapping; the documents must
/// be UTF-8. The rules run in [`RULES`] order.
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
    match parse_children(decomposition) {
        Err(reason) => {
            results.push(rule("children-block", vec![reason]));
            skipped = CHILD_RULES.iter().map(|r| (*r).to_owned()).collect();
        }
        Ok(children) => {
            results.push(rule("children-block", Vec::new()));
            results.push(rule("child-kind", kind_reasons(&children)));
            results.push(rule("child-component", component_reasons(&children)));
            results.push(rule(
                "known-components",
                known_reasons(&children, components),
            ));
            results.push(rule("depends-on-siblings", sibling_reasons(&children)));
            results.push(rule("no-cycles", cycle_reasons(&children)));
        }
    }
    results.push(rule("coverage", coverage_reasons(issue, decomposition)));
    (results, skipped)
}

// --- the children block -----------------------------------------------------

/// A child whose shape [`parse_children`] checked: a mapping with a non-empty string `key` and a
/// `depends_on` list of strings.
#[derive(Clone, Debug)]
struct Child {
    key: String,
    depends_on: Vec<String>,
    fields: serde_json::Map<String, Value>,
}

impl Child {
    fn get(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }
}

/// The body of the yaml fence that opens `## Children`, or the `children-block` reason.
fn children_fence(text: &str) -> Result<String, String> {
    let lines = document_lines(text);
    let found = section(&lines, "Children", &[1, 2])
        .map_err(|error| error.message("the decomposition", "Children"))?;
    let body = found.body;
    let start = body.iter().position(|line| !py_strip(line).is_empty());
    let start = match start {
        Some(start) if py_rstrip(body[start]) == "```yaml" => start,
        _ => {
            return Err(
                "the decomposition: '## Children' does not start with a '```yaml' fence".into(),
            );
        }
    };
    let end = body[start + 1..]
        .iter()
        .position(|line| py_rstrip(line) == "```")
        .ok_or_else(|| {
            "the decomposition: the '## Children' yaml fence is not closed by a '```' line"
                .to_owned()
        })?;
    Ok(body[start + 1..start + 1 + end]
        .iter()
        .map(|line| format!("{line}\n"))
        .collect())
}

/// The children of the decomposition, their shape checked, or the `children-block` reason.
fn parse_children(text: &str) -> Result<Vec<Child>, String> {
    let block = children_fence(text)?;
    let value = parse_yaml(&block).map_err(|_| UNPARSABLE.to_owned())?;
    let Value::Object(mut value) = value else {
        return Err("the children block is not a mapping with a 'children' key".into());
    };
    let Some(children) = value.remove("children") else {
        return Err("the children block is not a mapping with a 'children' key".into());
    };
    let children = match children {
        Value::Array(children) if !children.is_empty() => children,
        _ => return Err("'children' is not a non-empty list".into()),
    };
    let mut parsed: Vec<Child> = Vec::new();
    for (n, child) in children.into_iter().enumerate() {
        let n = n + 1;
        let Value::Object(fields) = child else {
            return Err(format!("child {n} is not a mapping"));
        };
        let key = match fields.get("key") {
            Some(Value::String(key)) if !key.is_empty() => key.clone(),
            _ => return Err(format!("child {n} has no 'key' that is a non-empty string")),
        };
        if parsed.iter().any(|c| c.key == key) {
            return Err(format!(
                "the key {} is used by more than one child",
                repr_str(&key)
            ));
        }
        let depends_on = match fields.get("depends_on") {
            Some(Value::Array(deps)) => deps
                .iter()
                .map(|dep| dep.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        let Some(depends_on) = depends_on else {
            return Err(format!(
                "child {}: 'depends_on' is not a list of strings",
                repr_str(&key)
            ));
        };
        parsed.push(Child {
            key,
            depends_on,
            fields,
        });
    }
    Ok(parsed)
}

/// `value` as the [`Json`] tree [`repr`] writes.
fn to_json(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map(Json::Int)
            .or_else(|| n.as_u64().map(Json::UInt))
            .unwrap_or_else(|| Json::Float(n.as_f64().unwrap_or(f64::NAN))),
        Value::String(s) => string(s),
        Value::Array(items) => Json::Array(items.iter().map(to_json).collect()),
        Value::Object(entries) => Json::Object(
            entries
                .iter()
                .map(|(key, item)| (key.clone(), to_json(item)))
                .collect(),
        ),
    }
}

fn kind_reasons(children: &[Child]) -> Vec<String> {
    children
        .iter()
        .filter(|c| !matches!(c.get("kind"), Some(Value::String(kind)) if KINDS.contains(&kind.as_str())))
        .map(|c| {
            let kind = c.get("kind").map_or(Json::Null, to_json);
            format!(
                "child {}: kind {} is not 'implementation' or 'plan'",
                repr_str(&c.key),
                repr(&kind)
            )
        })
        .collect()
}

fn component_reasons(children: &[Child]) -> Vec<String> {
    let mut reasons = Vec::new();
    for c in children {
        if c.get("kind").and_then(Value::as_str) != Some("implementation") {
            continue;
        }
        let key = repr_str(&c.key);
        if c.get("component").is_some() {
            reasons.push(format!(
                "child {key}: has a 'component' key; an implementation child names its \
                 components in a 'components' list"
            ));
            continue;
        }
        let names = match c.get("components") {
            Some(Value::Array(names)) if !names.is_empty() => names
                .iter()
                .map(|n| n.as_str().filter(|n| !n.is_empty()))
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        let Some(names) = names else {
            reasons.push(format!(
                "child {key}: an implementation child needs a non-empty 'components' list of names"
            ));
            continue;
        };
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

fn known_reasons(children: &[Child], components: &[String]) -> Vec<String> {
    let mut reasons = Vec::new();
    for c in children {
        let Some(Value::Array(names)) = c.get("components") else {
            continue;
        };
        let mut seen: Vec<&str> = Vec::new();
        for name in names.iter().filter_map(Value::as_str) {
            if seen.contains(&name) {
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

fn sibling_reasons(children: &[Child]) -> Vec<String> {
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
/// keys and edges in document order, duplicate edges kept.
fn cycle_reasons(children: &[Child]) -> Vec<String> {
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
        children: &[Child],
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
