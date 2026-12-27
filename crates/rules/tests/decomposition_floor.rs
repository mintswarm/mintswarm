//! The decomposition floor on in-memory bundles: every rule case of
//! `decomposition-approval/selftest.py`, the verdict's shape and bindings, and the unusable
//! classes of the config at the base and of the documents.
//!
//! The reasons the floor writes in its own wording are pinned; no parser's text is.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{BaseRef, Json};
use mintswarm_rules::binding::digest;
use mintswarm_rules::decomposition_floor::{
    self, Bundle, CHILD_RULES, NO_CHILDREN, NOT_A_DECOMPOSITION, RULES,
};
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
    external_waits: [859]
  - key: decision
    kind: implementation
    title: "Decision"
    components: [web, docs]
    depends_on: [floor]
  - key: rollout
    kind: plan
    title: "Rollout"
    depends_on:
      - floor
      - decision
"#;

const KEYS: [&str; 3] = ["floor", "decision", "rollout"];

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
        ("title", Some(json!(format!("Child {key}")))),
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

/// A `children` key from the children, values in flow form.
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

/// The body section of the child `key`, with every subsection.
fn body(key: &str) -> String {
    format!(
        "### {key}\n\n#### Problem\n\nIt is needed.\n\n#### Suggested approach\n\n- Do it.\n\n\
         #### Non-goals\n\n- Nothing else.\n\n#### Acceptance criteria\n\n1. It is done.\n\
         2. It is checked.\n\n"
    )
}

/// The body sections of `keys`, in order.
fn bodies(keys: &[&str]) -> String {
    keys.iter().map(|key| body(key)).collect()
}

/// A decomposition with the frontmatter data `children`, the `## Children` section body
/// `sections` and the coverage rows.
fn document(children: &str, sections: &str, coverage: &[&str]) -> String {
    let rows: String = coverage.iter().map(|row| format!("{row}\n")).collect();
    format!(
        "---\nstatus: complete\nartefact: decomposition\nquestions: []\nreason: \"\"\n{children}---\n\
         # Decomposition: An example\n\nThree children.\n\n## Approach\n\nSplit it.\n\n\
         ## Children\n\n{sections}## Coverage\n\n| Acceptance criterion of the issue | Covered by |\n\
         | --- | --- |\n{rows}\n## Order\n\nfloor, then decision, then rollout.\n"
    )
}

/// The base decomposition.
fn base() -> String {
    document(CHILDREN, &bodies(&KEYS), &COVERAGE)
}

/// A decomposition of `children`, each with its body section.
fn decomposition(children: &[Child]) -> String {
    let keys: Vec<&str> = children
        .iter()
        .filter_map(|child| {
            child
                .iter()
                .find(|(name, _)| *name == "key")
                .and_then(|(_, value)| value.as_ref()?.as_str())
        })
        .collect();
    document(&child_yaml(children), &bodies(&keys), &COVERAGE)
}

/// The base decomposition with the `## Children` section body `sections`.
fn with_sections(sections: &str) -> String {
    document(CHILDREN, sections, &COVERAGE)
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
    assert_eq!(record["version"], 3);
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
    clean(&base());
}

#[test]
fn clean_flow_form_children() {
    clean(&decomposition(&[
        child("a"),
        with(child("b"), "depends_on", Some(json!(["a"]))),
    ]));
}

#[test]
fn verdict_text_keeps_the_key_order() {
    let floor = decomposition_floor::floor(&bundle(&base(), &issue())).expect("a verdict");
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

#[test]
fn deeper_headings_and_fenced_headings_are_clean() {
    let floor = body("floor").replace(
        "- Do it.\n",
        "- Do it.\n\n##### Detail\n\n```text\n### decoy\n#### Problem\n```\n",
    );
    clean(&with_sections(&format!(
        "{floor}{}",
        bodies(&["decision", "rollout"])
    )));
}

#[test]
fn text_before_the_first_child_section_is_ignored() {
    clean(&with_sections(&format!(
        "Three children follow.\n\n{}",
        bodies(&KEYS)
    )));
}

// --- children-block -----------------------------------------------------------

#[test]
fn no_frontmatter() {
    let text = base();
    let (_, rest) = text[4..].split_once("---\n").expect("a frontmatter");
    let run = block_hit(rest);
    assert_eq!(run.reasons("children-block"), [NOT_A_DECOMPOSITION]);
}

#[test]
fn another_kind() {
    let run = block_hit(&base().replace("artefact: decomposition", "artefact: plan"));
    assert_eq!(run.reasons("children-block"), [NOT_A_DECOMPOSITION]);
}

#[test]
fn children_missing() {
    let run = block_hit(&document("", &bodies(&KEYS), &COVERAGE));
    assert_eq!(run.reasons("children-block"), [NOT_A_DECOMPOSITION]);
}

#[test]
fn children_empty() {
    let run = block_hit(&document("children: []\n", &bodies(&KEYS), &COVERAGE));
    assert_eq!(run.reasons("children-block"), [NO_CHILDREN]);
}

#[test]
fn the_reader_refusals_are_block_hits() {
    let cases = [
        with(child("a"), "problem", Some(json!("A body"))),
        with(child("a"), "external_waits", Some(json!(["x"]))),
        with(child("a"), "external_waits", Some(json!([1.5]))),
        with(child("a"), "kind", Some(json!("design"))),
        with(child("a"), "kind", None),
        with(child("a"), "key", None),
        with(child("a"), "component", Some(json!("agents"))),
        with(child("a"), "depends_on", Some(json!([1]))),
    ];
    for case in cases {
        let run = block_hit(&decomposition(&[case]));
        assert_eq!(run.reasons("children-block"), [NOT_A_DECOMPOSITION]);
    }
}

#[test]
fn a_multi_line_title_is_a_block_hit() {
    let run = block_hit(&decomposition(&[with(
        child("a"),
        "title",
        Some(json!("one\ntwo")),
    )]));
    assert_eq!(run.reasons("children-block"), [NOT_A_DECOMPOSITION]);
}

// --- unique-keys ----------------------------------------------------------------

#[test]
fn duplicate_key() {
    let run = hits(
        &decomposition(&[child("a"), child("a"), child("a")]),
        &["unique-keys", "child-sections"],
    );
    assert_eq!(
        run.reasons("unique-keys"),
        ["the key 'a' is used by more than one child"]
    );
    assert_eq!(
        run.reasons("child-sections"),
        ["child 'a': 3 '### a' sections under '## Children'"]
    );
}

#[test]
fn empty_key() {
    let run = hits(
        &document(
            &child_yaml(&[child("a"), child("")]),
            &bodies(&["a"]),
            &COVERAGE,
        ),
        &["unique-keys", "child-sections"],
    );
    assert_eq!(run.reasons("unique-keys"), ["child 2: the key is empty"]);
}

// --- child rules ----------------------------------------------------------------

const NEEDS: &str =
    "child 'a': an implementation child needs a non-empty 'components' list of names";

#[test]
fn plan_child() {
    clean(&decomposition(&[
        child("a"),
        with(
            with(child("b"), "kind", Some(json!("plan"))),
            "components",
            None,
        ),
    ]));
}

fn component_case(components: Option<Value>, rules: &[&str]) -> Run {
    hits(
        &decomposition(&[with(child("a"), "components", components)]),
        rules,
    )
}

#[test]
fn components_missing() {
    let run = component_case(None, &["child-component"]);
    assert_eq!(run.reasons("child-component"), [NEEDS]);
}

#[test]
fn components_null() {
    let run = component_case(Some(Value::Null), &["child-component"]);
    assert_eq!(run.reasons("child-component"), [NEEDS]);
}

#[test]
fn components_empty() {
    let run = component_case(Some(json!([])), &["child-component"]);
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
        &decomposition(&[with(
            with(child("a"), "kind", Some(json!("plan"))),
            "components",
            Some(json!(["nope"])),
        )]),
        &["known-components"],
    );
}

// --- dependencies -----------------------------------------------------------------

fn depends(key: &str, deps: Value) -> Child {
    with(child(key), "depends_on", Some(deps))
}

#[test]
fn diamond_dependencies() {
    clean(&decomposition(&[
        child("a"),
        depends("b", json!(["a"])),
        depends("c", json!(["a", "b"])),
    ]));
}

#[test]
fn depends_on_absent_or_null() {
    clean(&decomposition(&[
        with(child("a"), "depends_on", None),
        with(child("b"), "depends_on", Some(Value::Null)),
    ]));
}

#[test]
fn non_sibling_depends_on() {
    let run = hits(
        &decomposition(&[child("a"), depends("b", json!(["zzz"]))]),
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
        &decomposition(&[depends("a", json!(["b"])), depends("b", json!(["a"]))]),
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
        &decomposition(&[child("a"), depends("b", json!(["b"]))]),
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
        &decomposition(&[depends("a", json!(["a", "a"]))]),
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
        &decomposition(&[
            depends("a", json!(["b"])),
            depends("b", json!(["c"])),
            depends("c", json!(["a", "b"])),
        ]),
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

// --- external-waits ---------------------------------------------------------------

#[test]
fn positive_waits_are_clean() {
    clean(&decomposition(&[with(
        child("a"),
        "external_waits",
        Some(json!([1, 859])),
    )]));
}

#[test]
fn a_zero_wait() {
    let run = hits(
        &decomposition(&[with(child("a"), "external_waits", Some(json!([859, 0])))]),
        &["external-waits"],
    );
    assert_eq!(
        run.reasons("external-waits"),
        ["child 'a': external wait 0 is not a positive issue number"]
    );
}

// --- existing -------------------------------------------------------------------------

#[test]
fn a_child_naming_an_existing_issue_is_clean() {
    clean(&decomposition(&[with(
        child("a"),
        "existing",
        Some(json!(1299)),
    )]));
}

#[test]
fn an_existing_that_is_not_a_positive_number_is_a_block_hit() {
    for existing in [json!(0), json!(-1), json!("x"), json!(1.5)] {
        let run = block_hit(&decomposition(&[with(
            child("a"),
            "existing",
            Some(existing.clone()),
        )]));
        assert_eq!(
            run.reasons("children-block"),
            [NOT_A_DECOMPOSITION],
            "{existing}"
        );
    }
}

// --- child-sections ---------------------------------------------------------------

#[test]
fn a_child_without_a_section() {
    let run = hits(
        &with_sections(&bodies(&["floor", "rollout"])),
        &["child-sections"],
    );
    assert_eq!(
        run.reasons("child-sections"),
        ["child 'decision': no '### decision' section under '## Children'"]
    );
}

#[test]
fn a_section_for_an_unknown_key() {
    let run = hits(
        &with_sections(&bodies(&["floor", "decision", "rollout", "extra"])),
        &["child-sections"],
    );
    assert_eq!(
        run.reasons("child-sections"),
        ["the decomposition: '### extra' under '## Children' names no child"]
    );
}

#[test]
fn a_child_with_two_sections() {
    let run = hits(
        &with_sections(&bodies(&["floor", "decision", "floor", "rollout"])),
        &["child-sections"],
    );
    assert_eq!(
        run.reasons("child-sections"),
        ["child 'floor': 2 '### floor' sections under '## Children'"]
    );
}

#[test]
fn a_fenced_section_heading_is_not_a_section() {
    let run = hits(
        &with_sections(&format!(
            "{}```markdown\n{}```\n\n",
            bodies(&["floor", "decision"]),
            body("rollout")
        )),
        &["child-sections"],
    );
    assert_eq!(
        run.reasons("child-sections"),
        ["child 'rollout': no '### rollout' section under '## Children'"]
    );
}

#[test]
fn no_children_section() {
    let run = hits(
        &base().replace("## Children\n", "## Kids\n"),
        &["child-sections"],
    );
    assert_eq!(
        run.reasons("child-sections"),
        ["the decomposition: no '## Children' section"]
    );
}

// --- section-layout ---------------------------------------------------------------

const ALL: &str = "['Problem', 'Suggested approach', 'Non-goals', 'Acceptance criteria']";

fn layout_case(floor: &str) -> Run {
    hits(
        &with_sections(&format!("{floor}{}", bodies(&["decision", "rollout"]))),
        &["section-layout"],
    )
}

#[test]
fn a_missing_subsection() {
    let run = layout_case(&body("floor").replace("#### Non-goals\n\n- Nothing else.\n\n", ""));
    assert_eq!(
        run.reasons("section-layout"),
        [format!(
            "child 'floor': its '####' subsections are ['Problem', 'Suggested approach', \
             'Acceptance criteria'], not {ALL}"
        )]
    );
}

#[test]
fn subsections_out_of_order() {
    let floor = "### floor\n\n#### Suggested approach\n\n- Do it.\n\n#### Problem\n\nIt is needed.\n\n\
                 #### Non-goals\n\n- None.\n\n#### Acceptance criteria\n\n1. It is done.\n\n";
    let run = layout_case(floor);
    assert_eq!(
        run.reasons("section-layout"),
        [format!(
            "child 'floor': its '####' subsections are ['Suggested approach', 'Problem', \
             'Non-goals', 'Acceptance criteria'], not {ALL}"
        )]
    );
}

#[test]
fn an_empty_criteria_list() {
    let run = layout_case(
        &body("floor").replace("1. It is done.\n2. It is checked.\n", "- It is done.\n"),
    );
    assert_eq!(
        run.reasons("section-layout"),
        ["child 'floor': '#### Acceptance criteria' holds no numbered item"]
    );
}

#[test]
fn text_before_problem() {
    let run =
        layout_case(&body("floor").replace("### floor\n\n", "### floor\n\nA stray line.\n\n"));
    assert_eq!(
        run.reasons("section-layout"),
        ["child 'floor': text before '#### Problem'"]
    );
}

#[test]
fn an_unknown_section_is_not_laid_out() {
    let run = hits(
        &with_sections(&format!("{}### extra\n\nAnything.\n\n", bodies(&KEYS))),
        &["child-sections"],
    );
    assert!(run.reasons("section-layout").is_empty());
}

// --- coverage -------------------------------------------------------------------------

fn coverage_case(decomposition: &str, issue: &str, hit: bool) -> Run {
    let rules: &[&str] = if hit { &["coverage"] } else { &[] };
    case(decomposition, issue, rules, false)
}

#[test]
fn missing_coverage_row() {
    let run = coverage_case(
        &document(CHILDREN, &bodies(&KEYS), &COVERAGE[..2]),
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
    let run = coverage_case(&document(CHILDREN, &bodies(&KEYS), &rows), &issue(), true);
    contains(&run, "criterion 3");
}

#[test]
fn reworded_rows() {
    let rows = [
        "| 1. A verdict is written | `floor` |",
        "| 2) Read by the decision | `decision` |",
        COVERAGE[2],
    ];
    coverage_case(&document(CHILDREN, &bodies(&KEYS), &rows), &issue(), false);
}

#[test]
fn criteria_in_paren_form() {
    let paren = CRITERIA
        .replace("1.", "1)")
        .replace("2.", "2)")
        .replace("3.", "3)");
    coverage_case(
        &base(),
        &issue_with(&paren, "## Acceptance criteria"),
        false,
    );
}

const CHECKLIST: &str = "- [ ] The floor writes a verdict.\n- [x] The decision reads it,\n  wrapped onto a second line.\n- [ ] It rolls out.\n";

fn criteria(text: &str) -> String {
    issue_with(text, "## Acceptance criteria")
}

#[test]
fn checklist_criteria_counted_in_order() {
    coverage_case(&base(), &criteria(CHECKLIST), false);
}

#[test]
fn bullet_criteria_counted_in_order() {
    coverage_case(&base(), &criteria("- one\n* two\n+ three\n"), false);
}

#[test]
fn counted_criterion_without_row() {
    let run = coverage_case(
        &document(CHILDREN, &bodies(&KEYS), &COVERAGE[..2]),
        &criteria(CHECKLIST),
        true,
    );
    assert_eq!(
        run.reasons("coverage"),
        ["criterion 3 of the issue has no Coverage row"]
    );
}

#[test]
fn row_past_counted_criteria() {
    let run = coverage_case(&base(), &criteria("- [ ] one\n- [ ] two\n"), true);
    assert_eq!(
        run.reasons("coverage"),
        ["the Coverage row numbered 3 names no criterion of the issue"]
    );
}

#[test]
fn row_past_numbered_criteria() {
    let rows = [
        COVERAGE[0],
        COVERAGE[1],
        COVERAGE[2],
        "| 4. Extra | `floor` |",
    ];
    let run = coverage_case(&document(CHILDREN, &bodies(&KEYS), &rows), &issue(), true);
    assert_eq!(
        run.reasons("coverage"),
        ["the Coverage row numbered 4 names no criterion of the issue"]
    );
}

#[test]
fn no_list_item() {
    let run = coverage_case(
        &base(),
        &criteria("The floor writes a verdict, and the decision reads it.\n"),
        true,
    );
    assert_eq!(
        run.reasons("coverage"),
        ["the issue document: '## Acceptance criteria' holds no list item"]
    );
}

#[test]
fn mixed_numbered_and_unnumbered_items() {
    let run = coverage_case(&base(), &criteria("1. a\n- b\n3. c\n"), true);
    assert_eq!(
        run.reasons("coverage"),
        [
            "the issue document: '## Acceptance criteria' mixes numbered and unnumbered top-level items"
        ]
    );
}

#[test]
fn nested_bullets_not_counted() {
    coverage_case(
        &base(),
        &criteria("- a\n  - nested\n    - deeper\n- b\n- c\n"),
        false,
    );
}

#[test]
fn nested_bullet_under_numbered_item() {
    coverage_case(&base(), &criteria("1. a\n   - n\n2. b\n3. c\n"), false);
}

#[test]
fn nested_numbered_under_bullet() {
    coverage_case(
        &base(),
        &criteria("- a\n   1. sub\n   2. sub\n- b\n- c\n"),
        false,
    );
}

#[test]
fn no_criteria_section() {
    let run = coverage_case(&base(), &issue_with("", ""), true);
    assert_eq!(
        run.reasons("coverage"),
        ["the issue document: no '## Acceptance criteria' section"]
    );
}

#[test]
fn row_10_does_not_cover_1() {
    let rows = ["| 10. x | a |", COVERAGE[1], COVERAGE[2]];
    let run = coverage_case(&document(CHILDREN, &bodies(&KEYS), &rows), &issue(), true);
    assert_eq!(
        run.reasons("coverage"),
        [
            "criterion 1 of the issue has no Coverage row",
            "the Coverage row numbered 10 names no criterion of the issue",
        ]
    );
}

#[test]
fn no_coverage_table_header() {
    let text = base().replace(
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
    let text = base().replace("## Coverage\n", "## Mapping\n");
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
    bundle_of(base().into_bytes(), issue().into_bytes(), config.to_vec())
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
        base().into_bytes(),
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
    let mut bundle = bundle(&base(), &issue());
    bundle.decomposition.bytes.push(b'x');
    let message = unusable(&bundle);
    assert!(
        message.contains("does not match its sha256 binding"),
        "{message}"
    );
}

// --- related-questions ----------------------------------------------------------------

/// The base decomposition with the header's `questions` replaced by `questions`, each a
/// `(kind, question)` pair, and the `related` lines put after its children.
fn with_related(questions: &[(&str, &str)], related: &str) -> String {
    related_in(&base(), questions, related)
}

/// `decomposition`, as [`document`] writes it, with its questions and related lines replaced as
/// [`with_related`] does.
fn related_in(decomposition: &str, questions: &[(&str, &str)], related: &str) -> String {
    let mut header = String::from(if questions.is_empty() {
        "questions: []\n"
    } else {
        "questions:\n"
    });
    for (i, (kind, question)) in questions.iter().enumerate() {
        header.push_str(&format!(
            "  - id: q{}\n    kind: {kind}\n    question: {question:?}\n    why: A case.\n    \
             shape: yes_no\n",
            i + 1
        ));
        if *kind == "must_decide" {
            header.push_str(
                "    options:\n      - {id: \"yes\", label: Yes, consequence: A case.}\n      \
                 - {id: \"no\", label: No, consequence: Another case.}\n",
            );
        } else {
            header.push_str(
                "    options:\n      - {id: \"yes\", label: Yes, consequence: A case., \
                 recommended: 80, selected: true}\n      - {id: \"no\", label: No, \
                 consequence: Another case., recommended: 20}\n    recommendation: \
                 {reason: A case.}\n",
            );
        }
    }
    let status = if questions.iter().all(|(kind, _)| *kind == "assumption") {
        "status: complete\n"
    } else {
        "status: needs_input\n"
    };
    decomposition
        .replacen("status: complete\n", status, 1)
        .replacen("questions: []\n", &header, 1)
        .replacen(
            "---\n# Decomposition",
            &format!("{related}\n---\n# Decomposition"),
            1,
        )
}

const DUPLICATE: &str =
    "related:\n  - {item: \"#12\", relation: duplicate, evidence: Both ask for it.}";

#[test]
fn a_duplicate_row_without_its_question_is_a_related_questions_hit() {
    for questions in [
        &[][..],
        &[("assumption", "Is #12 the same change?")][..],
        &[("recommended", "Is #12 the same change?")][..],
        &[("must_decide", "Is #123 the same change?")][..],
    ] {
        let run = hits(&with_related(questions, DUPLICATE), &["related-questions"]);
        assert_eq!(
            run.reasons("related-questions"),
            ["the decomposition: duplicate #12: no must_decide question names it"],
            "{questions:?}"
        );
    }
}

#[test]
fn a_contradicts_row_with_its_question_is_clean() {
    clean(&with_related(
        &[("must_decide", "Does this undo (#12)?")],
        "related:\n  - {item: \"#12\", relation: contradicts, evidence: It undoes it.}",
    ));
}

#[test]
fn each_unquestioned_stop_row_is_named_in_order() {
    let run = hits(
        &with_related(
            &[("must_decide", "Is #13 still wanted?")],
            "related:\n  - {item: \"owner/repo#4\", relation: contradicts, evidence: E.}\n  - \
             {item: \"#5\", relation: overlaps, evidence: E.}\n  - {item: \"#13\", relation: \
             duplicate, evidence: E.}\n  - {item: \"#12\", relation: duplicate, evidence: E.}",
        ),
        &["related-questions"],
    );
    assert_eq!(
        run.reasons("related-questions"),
        [
            "the decomposition: contradicts owner/repo#4: no must_decide question names it",
            "the decomposition: duplicate #12: no must_decide question names it",
        ]
    );
}

#[test]
fn an_empty_or_non_stop_related_list_is_clean() {
    clean(&with_related(&[], "related: []"));
    clean(&with_related(
        &[],
        "related:\n  - {item: \"#3\", relation: overlaps, evidence: E.}\n  - {item: \"#4\", \
         relation: depends_on, evidence: E.}\n  - {item: \"#5\", relation: blocks, evidence: \
         E.}\n  - {item: \"#6\", relation: supersedes, evidence: E.}",
    ));
}

#[test]
fn related_questions_is_the_last_rule_and_reads_no_children() {
    assert_eq!(RULES.last(), Some(&"related-questions"));
    assert!(!CHILD_RULES.contains(&"related-questions"));
    // An empty children list is a children-block hit; the related list is still read.
    let empty = document("children: []\n", &bodies(&KEYS), &COVERAGE);
    let run = case(
        &related_in(&empty, &[], DUPLICATE),
        &issue(),
        &["children-block", "related-questions"],
        true,
    );
    assert_eq!(run.reasons("children-block"), [NO_CHILDREN]);
    // A frontmatter that does not read as a decomposition's leaves the rule clean.
    let run = case(
        &with_related(&[], DUPLICATE).replacen("reason: \"\"\n", "reason: \"\"\nunknown: 1\n", 1),
        &issue(),
        &["children-block"],
        true,
    );
    assert_eq!(run.reasons("children-block"), [NOT_A_DECOMPOSITION]);
}
