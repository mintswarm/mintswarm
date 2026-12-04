//! The decomposition floor on in-memory bundles: every rule case of
//! `decomposition-approval/selftest.py`, the verdict's shape and bindings, and the unusable
//! classes of the config at the base and of the documents.
//!
//! The reasons the floor writes in its own wording are pinned; no parser's text is.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{BaseRef, Json};
use mintswarm_rules::binding::digest;
use mintswarm_rules::decomposition_floor::{self, Bundle, CHILD_RULES, RULES, UNPARSABLE};
use mintswarm_rules::exit::{self, Verdict};
use mintswarm_rules::plan_floor::Item;
use serde_json::{Value, json};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BASE_COMPONENTS: [&str; 3] = ["agents", "docs", "web"];

fn config_yaml(components: &[&str]) -> Vec<u8> {
    let mut lines = vec!["version: 1".to_owned(), "components:".to_owned()];
    for name in components {
        lines.push(format!("  {name}:"));
        lines.push("    paths:".to_owned());
        lines.push(format!("      - \"{name}/**\""));
    }
    lines.push("gates:".to_owned());
    lines.push("  run: []".to_owned());
    format!("{}\n", lines.join("\n")).into_bytes()
}

const CHILDREN: &str = r#"children:
  - key: floor
    kind: implementation
    title: "Decomposition floor"
    components: [agents]
    depends_on: []
    problem: |
      A floor is needed.
    acceptance_criteria:
      - "the floor writes floor.json"
  - key: decision
    kind: implementation
    title: "Decision"
    components: [web, docs]
    depends_on: [floor]
    problem: |
      A decision is needed.
  - key: rollout
    kind: plan
    title: "Rollout"
    depends_on:
      - floor
      - decision
"#;

const COVERAGE: [&str; 3] = [
    "| 1. The floor writes a verdict | `floor` |",
    "| 2. The decision reads it | `decision` |",
    "| 3. It rolls out | `rollout` |",
];

/// A child as ordered fields; a field set to `None` is dropped.
type Child = Vec<(&'static str, Option<Value>)>;

fn child(key: &str) -> Child {
    vec![
        ("key", Some(json!(key))),
        ("kind", Some(json!("implementation"))),
        ("components", Some(json!(["agents"]))),
        ("depends_on", Some(json!([]))),
    ]
}

fn with(mut child: Child, name: &'static str, value: Option<Value>) -> Child {
    match child.iter_mut().find(|(field, _)| *field == name) {
        Some(entry) => entry.1 = value,
        None => child.push((name, value)),
    }
    child
}

fn keyless() -> Child {
    with(child("x"), "key", None)
}

/// A children block from the children, values in flow form.
fn child_yaml(children: &[Child]) -> String {
    let mut out = vec!["children:".to_owned()];
    for child in children {
        let mut first = true;
        for (name, value) in child {
            let Some(value) = value else { continue };
            let lead = if first { "  - " } else { "    " };
            out.push(format!("{lead}{name}: {value}"));
            first = false;
        }
    }
    format!("{}\n", out.join("\n"))
}

fn decomposition_with(children: &str, coverage: &[&str], block: Option<&str>) -> String {
    let block = block.map_or_else(
        || format!("## Children\n\n```yaml\n{children}```\n"),
        str::to_owned,
    );
    let rows: String = coverage.iter().map(|row| format!("{row}\n")).collect();
    format!(
        "# Decomposition: An example\n\nThree children.\n\n## Approach\n\nSplit it.\n\n{block}\
         \n## Coverage\n\n| Acceptance criterion of the issue | Covered by |\n| --- | --- |\n\
         {rows}\n## Order\n\nfloor, then decision, then rollout.\n\n## Questions\n"
    )
}

fn decomposition(children: &str) -> String {
    decomposition_with(children, &COVERAGE, None)
}

fn with_block(block: &str) -> String {
    decomposition_with(CHILDREN, &COVERAGE, Some(block))
}

const CRITERIA: &str = "1. The floor writes a verdict.\n2. The decision reads it,\n   wrapped onto a second line.\n3. It rolls out.\n";

fn issue_with(criteria: &str, heading: &str) -> String {
    let section = if heading.is_empty() {
        String::new()
    } else {
        format!("{heading}\n\n{criteria}\n")
    };
    format!(
        "# An example\n\n- **Issue:** #9\n- **Kind:** plan\n\n## Problem\n\nIt is needed.\n\n\
         {section}## Comments\n\n## Acceptance criteria\n\n4. A decoy criterion in a comment.\n"
    )
}

fn issue() -> String {
    issue_with(CRITERIA, "## Acceptance criteria")
}

fn bundle_of(decomposition: Vec<u8>, issue: Vec<u8>, config: Vec<u8>) -> Bundle {
    Bundle {
        decomposition: Item::new("cases/decomposition.md", decomposition),
        issue_document: Item::new("cases/issue.md", issue),
        base: BaseRef {
            reference: "base".to_owned(),
            commit: RevId(COMMIT.to_owned()),
        },
        config: Item::new(
            format!(
                "{}/{}",
                mintswarm_config::DEFINITIONS_DIR,
                mintswarm_config::CONFIG_FILE
            ),
            config,
        ),
    }
}

fn bundle(decomposition: &str, issue: &str) -> Bundle {
    bundle_of(
        decomposition.as_bytes().to_vec(),
        issue.as_bytes().to_vec(),
        config_yaml(&BASE_COMPONENTS),
    )
}

/// The record as serde JSON, for comparisons.
fn value(record: &Json) -> Value {
    serde_json::to_value(record).expect("the record serialises")
}

/// The floor's verdict on the documents, checked for shape, and each rule's result and reasons.
struct Run {
    record: Value,
}

impl Run {
    fn results(&self) -> Vec<(String, String)> {
        self.record["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .map(|r| {
                (
                    r["rule"].as_str().expect("a rule").to_owned(),
                    r["result"].as_str().expect("a result").to_owned(),
                )
            })
            .collect()
    }

    fn reasons(&self, rule: &str) -> Vec<String> {
        self.record["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .find(|r| r["rule"] == rule)
            .map(|r| {
                r["reasons"]
                    .as_array()
                    .expect("reasons")
                    .iter()
                    .map(|s| s.as_str().expect("a reason").to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn all_reasons(&self) -> Vec<String> {
        RULES.iter().flat_map(|rule| self.reasons(rule)).collect()
    }
}

fn run(decomposition: &str, issue: &str) -> Run {
    let bundle = bundle(decomposition, issue);
    let floor = decomposition_floor::floor(&bundle).expect("a verdict");
    let record = value(floor.record());
    let keys: Vec<&str> = record
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut sorted_keys = keys.clone();
    sorted_keys.sort_unstable();
    let mut wanted_keys = [
        "tool",
        "version",
        "decomposition",
        "issue_document",
        "base",
        "config",
        "components",
        "verdict",
        "rules",
        "not_evaluated",
    ];
    wanted_keys.sort_unstable();
    assert_eq!(sorted_keys, wanted_keys);
    assert_eq!(record["tool"], "mintswarm-decomposition-floor");
    assert_eq!(record["version"], 1);
    assert_eq!(
        record["decomposition"],
        json!({"path": "cases/decomposition.md", "sha256": digest(decomposition.as_bytes())})
    );
    assert_eq!(
        record["issue_document"],
        json!({"path": "cases/issue.md", "sha256": digest(issue.as_bytes())})
    );
    assert_eq!(record["base"], json!({"ref": "base", "commit": COMMIT}));
    assert_eq!(record["config"], ".mintswarm/config.yaml");
    assert_eq!(record["components"], json!(BASE_COMPONENTS));
    let skipped: Vec<&str> = record["not_evaluated"]
        .as_array()
        .expect("not_evaluated")
        .iter()
        .map(|s| s.as_str().expect("a rule"))
        .collect();
    assert!(skipped.is_empty() || skipped == CHILD_RULES, "{skipped:?}");
    let evaluated: Vec<String> = RULES
        .iter()
        .filter(|rule| !skipped.contains(rule))
        .map(|rule| (*rule).to_owned())
        .collect();
    let run = Run {
        record: record.clone(),
    };
    let results = run.results();
    assert_eq!(
        results.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>(),
        evaluated
    );
    for rule in record["rules"].as_array().expect("rules") {
        let keys: Vec<&String> = rule.as_object().expect("a rule").keys().collect();
        assert_eq!(keys.len(), 3);
        let hit = rule["result"] == "hit";
        assert_eq!(
            hit,
            !rule["reasons"].as_array().expect("reasons").is_empty()
        );
    }
    let hit = results.iter().any(|(_, r)| r == "hit");
    assert_eq!(record["verdict"], if hit { "hit" } else { "clean" });
    assert_eq!(
        exit::code(&floor.outcome()),
        if hit { 1 } else { 0 },
        "the outcome follows the verdict"
    );
    let mut lines = Vec::new();
    for rule in record["rules"].as_array().expect("rules") {
        let mut line = format!(
            "{:<7} {}",
            rule["result"].as_str().expect("a result"),
            rule["rule"].as_str().expect("a rule")
        );
        if let Some(first) = rule["reasons"].as_array().and_then(|r| r.first()) {
            line.push_str(&format!(": {}", first.as_str().expect("a reason")));
        }
        lines.push(line);
    }
    lines.push(format!(
        "floor: {}",
        record["verdict"].as_str().expect("verdict")
    ));
    assert_eq!(floor.lines(), format!("{}\n", lines.join("\n")));
    run
}

/// Exactly the rules in `hits` are hits; with `skipped`, the child rules are not evaluated.
fn case(decomposition: &str, issue: &str, hits: &[&str], skipped: bool) -> Run {
    let run = run(decomposition, issue);
    let wanted: Vec<(String, String)> = RULES
        .iter()
        .filter(|rule| !(skipped && CHILD_RULES.contains(rule)))
        .map(|rule| {
            let result = if hits.contains(rule) { "hit" } else { "clean" };
            ((*rule).to_owned(), result.to_owned())
        })
        .collect();
    assert_eq!(run.results(), wanted);
    assert_eq!(
        run.record["not_evaluated"]
            .as_array()
            .expect("a list")
            .len(),
        if skipped { CHILD_RULES.len() } else { 0 }
    );
    run
}

fn clean(decomposition: &str) -> Run {
    case(decomposition, &issue(), &[], false)
}

fn block_hit(decomposition: &str) -> Run {
    case(decomposition, &issue(), &["children-block"], true)
}

fn hits(decomposition: &str, rules: &[&str]) -> Run {
    case(decomposition, &issue(), rules, false)
}

fn contains(run: &Run, text: &str) {
    let reasons = run.all_reasons();
    assert!(
        reasons.iter().any(|r| r.contains(text)),
        "no reason names {text:?}: {reasons:?}"
    );
}

// --- clean ------------------------------------------------------------------

#[test]
fn clean_base() {
    clean(&decomposition(CHILDREN));
}

#[test]
fn clean_flow_form_children() {
    clean(&decomposition(&child_yaml(&[
        child("a"),
        with(child("b"), "depends_on", Some(json!(["a"]))),
    ])));
}

#[test]
fn verdict_text_keeps_the_key_order() {
    let floor =
        decomposition_floor::floor(&bundle(&decomposition(CHILDREN), &issue())).expect("a verdict");
    let text = floor.text();
    let order = [
        "\"tool\"",
        "\"version\"",
        "\"decomposition\"",
        "\"issue_document\"",
        "\"base\"",
        "\"config\"",
        "\"components\"",
        "\"verdict\"",
        "\"rules\"",
        "\"not_evaluated\"",
    ];
    let positions: Vec<usize> = order
        .iter()
        .map(|key| text.find(key).expect("the key is written"))
        .collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]), "{text}");
    assert!(text.ends_with("}\n"));
    assert_eq!(floor.outcome(), Ok(Verdict::Clean));
}

// --- children-block -----------------------------------------------------------

#[test]
fn no_children_section() {
    block_hit(&with_block(&format!("## Kids\n\n```yaml\n{CHILDREN}```\n")));
}

#[test]
fn no_fence() {
    block_hit(&with_block(&format!("## Children\n\n{CHILDREN}")));
}

#[test]
fn tilde_fence() {
    block_hit(&with_block(&format!(
        "## Children\n\n~~~yaml\n{CHILDREN}~~~\n"
    )));
}

#[test]
fn bare_yaml_opener() {
    block_hit(&with_block(&format!("## Children\n\nyaml\n{CHILDREN}")));
}

#[test]
fn unclosed_fence_swallows_coverage() {
    let run = case(
        &with_block(&format!("## Children\n\n```yaml\n{CHILDREN}")),
        &issue(),
        &["children-block", "coverage"],
        true,
    );
    contains(&run, "not closed");
}

#[test]
fn fence_lines_with_trailing_whitespace() {
    clean(&with_block(&format!(
        "## Children\n\n```yaml  \n{CHILDREN}```\t\n"
    )));
}

#[test]
fn unparsable_yaml_has_the_fixed_reason() {
    let run = block_hit(&decomposition("children: [\n  - key: a\n"));
    assert_eq!(run.reasons("children-block"), [UNPARSABLE]);
}

#[test]
fn multi_document_yaml() {
    block_hit(&decomposition(&format!("{CHILDREN}---\n{CHILDREN}")));
}

#[test]
fn empty_children_block() {
    block_hit(&decomposition(""));
}

#[test]
fn merge_key_is_a_hit() {
    block_hit(&decomposition(
        "base: &b\n  kind: plan\nchildren:\n  - <<: *b\n    key: a\n    depends_on: []\n",
    ));
}

#[test]
fn children_empty() {
    block_hit(&decomposition("children: []\n"));
}

#[test]
fn children_not_a_list() {
    block_hit(&decomposition("children:\n  key: a\n"));
}

#[test]
fn no_children_key() {
    block_hit(&decomposition("kids: []\n"));
}

#[test]
fn child_not_a_mapping() {
    block_hit(&decomposition("children:\n  - floor\n"));
}

#[test]
fn duplicate_key() {
    let run = block_hit(&decomposition(&child_yaml(&[child("a"), child("a")])));
    contains(&run, "'a'");
}

#[test]
fn duplicate_yaml_key() {
    block_hit(&decomposition(
        "children:\n  - key: a\n    key: b\n    depends_on: []\n",
    ));
}

#[test]
fn missing_key() {
    block_hit(&decomposition(&child_yaml(&[child("a"), keyless()])));
}

#[test]
fn missing_depends_on() {
    block_hit(&decomposition(&child_yaml(&[with(
        child("a"),
        "depends_on",
        None,
    )])));
}

#[test]
fn depends_on_not_strings() {
    block_hit(&decomposition(&child_yaml(&[
        child("a"),
        with(child("b"), "depends_on", Some(json!([1]))),
    ])));
}

// --- child rules ----------------------------------------------------------------

const NEEDS: &str =
    "child 'a': an implementation child needs a non-empty 'components' list of names";

#[test]
fn plan_child() {
    clean(&decomposition(&child_yaml(&[
        child("a"),
        with(
            with(child("b"), "kind", Some(json!("plan"))),
            "components",
            None,
        ),
    ])));
}

#[test]
fn kind_design() {
    let run = hits(
        &decomposition(&child_yaml(&[with(
            child("a"),
            "kind",
            Some(json!("design")),
        )])),
        &["child-kind"],
    );
    assert_eq!(
        run.reasons("child-kind"),
        ["child 'a': kind 'design' is not 'implementation' or 'plan'"]
    );
}

#[test]
fn kind_missing() {
    let run = hits(
        &decomposition(&child_yaml(&[with(child("a"), "kind", None)])),
        &["child-kind"],
    );
    assert_eq!(
        run.reasons("child-kind"),
        ["child 'a': kind None is not 'implementation' or 'plan'"]
    );
}

#[test]
fn kind_not_a_string_is_written_as_python_does() {
    let run = hits(
        &decomposition(&child_yaml(&[with(
            child("a"),
            "kind",
            Some(json!(["x", 1, true])),
        )])),
        &["child-kind"],
    );
    assert_eq!(
        run.reasons("child-kind"),
        ["child 'a': kind ['x', 1, True] is not 'implementation' or 'plan'"]
    );
}

fn component_case(components: Option<Value>, rules: &[&str]) -> Run {
    hits(
        &decomposition(&child_yaml(&[with(child("a"), "components", components)])),
        rules,
    )
}

#[test]
fn components_missing() {
    let run = component_case(None, &["child-component"]);
    assert_eq!(run.reasons("child-component"), [NEEDS]);
}

#[test]
fn components_empty() {
    let run = component_case(Some(json!([])), &["child-component"]);
    assert_eq!(run.reasons("child-component"), [NEEDS]);
}

#[test]
fn components_a_string() {
    let run = component_case(Some(json!("agents")), &["child-component"]);
    assert_eq!(run.reasons("child-component"), [NEEDS]);
}

#[test]
fn components_holding_an_empty_name() {
    let run = component_case(
        Some(json!(["agents", ""])),
        &["child-component", "known-components"],
    );
    assert_eq!(run.reasons("child-component"), [NEEDS]);
    assert_eq!(
        run.reasons("known-components"),
        ["child 'a': component '' is not in the base config"]
    );
}

#[test]
fn a_component_key() {
    let run = hits(
        &decomposition(&child_yaml(&[with(
            with(child("a"), "components", None),
            "component",
            Some(json!("agents")),
        )])),
        &["child-component"],
    );
    assert_eq!(
        run.reasons("child-component"),
        [
            "child 'a': has a 'component' key; an implementation child names its components in a 'components' list"
        ]
    );
}

#[test]
fn a_name_twice() {
    let run = component_case(
        Some(json!(["agents", "docs", "agents", "agents"])),
        &["child-component"],
    );
    assert_eq!(
        run.reasons("child-component"),
        ["child 'a': components names 'agents' twice"]
    );
}

#[test]
fn components_list_of_two() {
    component_case(Some(json!(["agents", "docs"])), &[]);
}

#[test]
fn component_web_known_at_base() {
    component_case(Some(json!(["web"])), &[]);
}

#[test]
fn component_extra_unknown_at_base() {
    let run = component_case(Some(json!(["extra"])), &["known-components"]);
    contains(&run, "extra");
}

#[test]
fn one_unknown_name_in_a_list_of_two() {
    let run = component_case(Some(json!(["agents", "extra"])), &["known-components"]);
    assert_eq!(
        run.reasons("known-components"),
        ["child 'a': component 'extra' is not in the base config"]
    );
}

#[test]
fn an_unknown_name_twice_is_reported_once() {
    let run = component_case(
        Some(json!(["extra", "extra"])),
        &["child-component", "known-components"],
    );
    assert_eq!(
        run.reasons("known-components"),
        ["child 'a': component 'extra' is not in the base config"]
    );
}

#[test]
fn plan_child_with_unknown_component() {
    hits(
        &decomposition(&child_yaml(&[with(
            with(child("a"), "kind", Some(json!("plan"))),
            "components",
            Some(json!(["nope"])),
        )])),
        &["known-components"],
    );
}

// --- dependencies -----------------------------------------------------------------

fn depends(key: &str, deps: Value) -> Child {
    with(child(key), "depends_on", Some(deps))
}

#[test]
fn diamond_dependencies() {
    clean(&decomposition(&child_yaml(&[
        child("a"),
        depends("b", json!(["a"])),
        depends("c", json!(["a", "b"])),
    ])));
}

#[test]
fn non_sibling_depends_on() {
    let run = hits(
        &decomposition(&child_yaml(&[child("a"), depends("b", json!(["zzz"]))])),
        &["depends-on-siblings"],
    );
    assert_eq!(
        run.reasons("depends-on-siblings"),
        ["child 'b': depends_on names 'zzz', which is not a sibling"]
    );
}

#[test]
fn two_child_cycle() {
    let run = hits(
        &decomposition(&child_yaml(&[
            depends("a", json!(["b"])),
            depends("b", json!(["a"])),
        ])),
        &["no-cycles"],
    );
    assert_eq!(
        run.reasons("no-cycles"),
        ["the dependencies form a cycle: a, b, a"]
    );
}

#[test]
fn self_dependency() {
    let run = hits(
        &decomposition(&child_yaml(&[child("a"), depends("b", json!(["b"]))])),
        &["no-cycles"],
    );
    assert_eq!(
        run.reasons("no-cycles"),
        ["the dependencies form a cycle: b, b"]
    );
}

#[test]
fn duplicate_edges_are_kept() {
    let run = hits(
        &decomposition(&child_yaml(&[depends("a", json!(["a", "a"]))])),
        &["no-cycles"],
    );
    assert_eq!(
        run.reasons("no-cycles"),
        [
            "the dependencies form a cycle: a, a",
            "the dependencies form a cycle: a, a"
        ]
    );
}

#[test]
fn cycles_follow_document_order() {
    let run = hits(
        &decomposition(&child_yaml(&[
            depends("a", json!(["b"])),
            depends("b", json!(["c"])),
            depends("c", json!(["a", "b"])),
        ])),
        &["no-cycles"],
    );
    assert_eq!(
        run.reasons("no-cycles"),
        [
            "the dependencies form a cycle: a, b, c, a",
            "the dependencies form a cycle: b, c, b"
        ]
    );
}

// --- coverage -------------------------------------------------------------------------

fn coverage_case(decomposition: &str, issue: &str, hit: bool) -> Run {
    let rules: &[&str] = if hit { &["coverage"] } else { &[] };
    case(decomposition, issue, rules, false)
}

#[test]
fn missing_coverage_row() {
    let run = coverage_case(
        &decomposition_with(CHILDREN, &COVERAGE[..2], None),
        &issue(),
        true,
    );
    assert_eq!(
        run.reasons("coverage"),
        ["criterion 3 of the issue has no Coverage row"]
    );
}

#[test]
fn empty_covered_by_cell() {
    let rows = [COVERAGE[0], COVERAGE[1], "| 3. It rolls out |  |"];
    let run = coverage_case(&decomposition_with(CHILDREN, &rows, None), &issue(), true);
    contains(&run, "criterion 3");
}

#[test]
fn reworded_rows() {
    let rows = [
        "| 1. A verdict is written | `floor` |",
        "| 2) Read by the decision | `decision` |",
        COVERAGE[2],
    ];
    coverage_case(&decomposition_with(CHILDREN, &rows, None), &issue(), false);
}

#[test]
fn criteria_in_paren_form() {
    let paren = CRITERIA
        .replace("1.", "1)")
        .replace("2.", "2)")
        .replace("3.", "3)");
    coverage_case(
        &decomposition(CHILDREN),
        &issue_with(&paren, "## Acceptance criteria"),
        false,
    );
}

#[test]
fn bullet_criteria() {
    let run = coverage_case(
        &decomposition(CHILDREN),
        &issue_with("- one\n- two\n", "## Acceptance criteria"),
        true,
    );
    assert_eq!(
        run.reasons("coverage"),
        ["the issue document: '## Acceptance criteria' holds no numbered criterion"]
    );
}

#[test]
fn no_criteria_section() {
    let run = coverage_case(&decomposition(CHILDREN), &issue_with("", ""), true);
    assert_eq!(
        run.reasons("coverage"),
        ["the issue document: no '## Acceptance criteria' section"]
    );
}

#[test]
fn row_10_does_not_cover_1() {
    let rows = ["| 10. x | a |", COVERAGE[1], COVERAGE[2]];
    coverage_case(&decomposition_with(CHILDREN, &rows, None), &issue(), true);
}

#[test]
fn no_coverage_table_header() {
    let text = decomposition(CHILDREN).replace(
        "| Acceptance criterion of the issue | Covered by |\n| --- | --- |\n",
        "",
    );
    let run = coverage_case(&text, &issue(), true);
    assert_eq!(
        run.reasons("coverage"),
        ["the decomposition: '## Coverage' does not start with a table header and a '---' row"]
    );
}

#[test]
fn no_coverage_section() {
    let text = decomposition(CHILDREN).replace("## Coverage\n", "## Mapping\n");
    let run = coverage_case(&text, &issue(), true);
    assert_eq!(
        run.reasons("coverage"),
        ["the decomposition: no '## Coverage' section"]
    );
}

// --- unusable -------------------------------------------------------------------------

fn unusable(bundle: &Bundle) -> String {
    let error = decomposition_floor::floor(bundle).expect_err("unusable input");
    assert_eq!(exit::code(&Err(error.clone())), 2);
    error.message().to_owned()
}

fn with_config(config: &[u8]) -> Bundle {
    bundle_of(
        decomposition(CHILDREN).into_bytes(),
        issue().into_bytes(),
        config.to_vec(),
    )
}

#[test]
fn config_not_utf8() {
    assert_eq!(
        unusable(&with_config(b"version: 1\ncomponents:\n  \xff: {}\n")),
        "config: .mintswarm/config.yaml at the base is not UTF-8"
    );
}

#[test]
fn config_not_valid_yaml() {
    assert_eq!(
        unusable(&with_config(b"components: [\n")),
        "config: .mintswarm/config.yaml at the base is not valid YAML"
    );
}

#[test]
fn config_not_a_mapping() {
    assert_eq!(
        unusable(&with_config(b"- agents\n")),
        format!(".mintswarm/config.yaml at {COMMIT} is not a mapping")
    );
}

#[test]
fn components_not_a_mapping() {
    let message = format!("config: components at {COMMIT} is not a mapping");
    assert_eq!(
        unusable(&with_config(b"version: 1\ncomponents:\n  - agents\n")),
        message
    );
    assert_eq!(unusable(&with_config(b"version: 1\n")), message);
}

#[test]
fn decomposition_not_utf8() {
    let bundle = bundle_of(
        b"# Decomposition\n\n\xff\xfe\n".to_vec(),
        issue().into_bytes(),
        config_yaml(&BASE_COMPONENTS),
    );
    assert_eq!(
        unusable(&bundle),
        "cannot read the decomposition cases/decomposition.md: it is not UTF-8 at byte 17"
    );
}

#[test]
fn issue_document_not_utf8() {
    let bundle = bundle_of(
        decomposition(CHILDREN).into_bytes(),
        b"# Issue\n\xff".to_vec(),
        config_yaml(&BASE_COMPONENTS),
    );
    assert_eq!(
        unusable(&bundle),
        "cannot read the issue document cases/issue.md: it is not UTF-8 at byte 8"
    );
}

#[test]
fn a_broken_binding_is_unusable() {
    let mut bundle = bundle(&decomposition(CHILDREN), &issue());
    bundle.decomposition.bytes.push(b'x');
    let message = unusable(&bundle);
    assert!(
        message.contains("does not match its sha256 binding"),
        "{message}"
    );
}
