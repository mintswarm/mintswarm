//! The children renderer: #831's approved decomposition, rewritten in the frontmatter format,
//! renders the titles, bodies, types and labels of #851 to #858 as they were filed; the
//! decomposition's refusals; the heading shift outside fences only; the approval sentence of
//! each record form; and the key a filed body names.
//!
//! The reasons the renderer gives are the floor's own wording, so they are pinned; no parser's
//! text is.

use std::sync::LazyLock;

use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_rules::children::{
    Inputs, Refused, RenderedChild, approval_sentence, filed_key, key_prefix, render,
};
use serde_json::Value;

const DECOMPOSITION_831: &str = include_str!("fixtures/children/831/decomposition.md");
const RECORD_831: &str = include_str!("fixtures/children/831/record.md");
const EXPECTED_831: &str = include_str!("fixtures/children/831/expected.json");
const RECORD_URL_831: &str =
    "https://github.com/mintswarm/mintswarm/issues/831#issuecomment-7276052778";
const ARTEFACT_831: &str = "https://github.com/mintswarm/mintswarm/issues/831/artifacts/5";
const ANSWER_RECORD: &str = include_str!("fixtures/approval-record/record.md");

fn trusted() -> Vec<String> {
    vec!["mintswarm".to_owned()]
}

/// The component labels of the project #831's children were filed in, `component:{name}`.
static LABELS: LazyLock<ComponentLabels> = LazyLock::new(ComponentLabels::default);

fn inputs<'a>(parent: u64, sentence: &'a str, labels: &'a [String]) -> Inputs<'a> {
    Inputs {
        parent,
        approval_sentence: sentence,
        decomposition_url: ARTEFACT_831,
        trusted_labels: labels,
        component_labels: &LABELS,
    }
}

/// The kinds of the project #831's children were filed in.
fn kinds() -> Kinds {
    Kinds::issue_types([
        (IssueType::Design, "Design".to_owned()),
        (IssueType::Plan, "Plan".to_owned()),
        (IssueType::Implementation, "Task".to_owned()),
    ])
}

#[test]
fn renders_831_as_filed() {
    let sentence = approval_sentence(RECORD_831, RECORD_URL_831).expect("a decision record");
    assert_eq!(
        sentence,
        "The maintainer approved the decomposition \
         (https://github.com/mintswarm/mintswarm/issues/831#issuecomment-7276015392)."
    );
    let labels = trusted();
    let children = render(DECOMPOSITION_831, &inputs(831, &sentence, &labels)).unwrap();
    let expected: Vec<Value> = serde_json::from_str(EXPECTED_831).unwrap();
    assert_eq!(children.len(), expected.len());
    let kinds = kinds();
    for (child, want) in children.iter().zip(&expected) {
        assert_eq!(
            child.title,
            want["title"].as_str().unwrap(),
            "{}",
            child.key
        );
        assert_eq!(child.body, want["body"].as_str().unwrap(), "{}", child.key);
        assert_eq!(
            kinds.name_of(child.issue_type),
            want["type"].as_str(),
            "{}",
            child.key
        );
        let mut got: Vec<&str> = child.labels.iter().map(String::as_str).collect();
        let mut wanted: Vec<&str> = want["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|label| label.as_str().unwrap())
            .collect();
        got.sort_unstable();
        wanted.sort_unstable();
        assert_eq!(got, wanted, "{}", child.key);
    }
    let storage = children.iter().find(|c| c.key == "storage").unwrap();
    assert_eq!(storage.external_waits, [801]);
    assert_eq!(storage.depends_on, ["model"]);
    assert_eq!(storage.existing, None);
}

/// A decomposition whose frontmatter holds `children` and whose `## Children` holds `sections`.
fn document(children: &str, sections: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: decomposition\nquestions: []\nreason: \"\"\n{children}\
         related: []\n---\n# Decomposition: An example\n\n## Children\n\n{sections}## Coverage\n\n\
         None.\n"
    )
}

fn section(key: &str, problem: &str) -> String {
    format!(
        "### {key}\n\n#### Problem\n\n{problem}\n\n#### Suggested approach\n\n- Do it.\n\n\
         #### Non-goals\n\n- Nothing else.\n\n#### Acceptance criteria\n\n1. It is done.\n\n"
    )
}

const TWO: &str = "children:\n  - key: a\n    kind: implementation\n    title: \"A\"\n    \
                   components: [core]\n    depends_on: []\n  - key: b\n    kind: plan\n    \
                   title: \"B\"\n    components: [docs, core]\n    depends_on: [a]\n    \
                   external_waits: [12]\n    existing: 40\n";

fn rendered(text: &str) -> Result<Vec<RenderedChild>, Refused> {
    let labels = trusted();
    render(text, &inputs(9, "Approved (u).", &labels))
}

#[test]
fn each_child_carries_the_labels_tracker_components_builds() {
    let text = document(
        TWO,
        &format!("{}{}", section("a", "P a."), section("b", "P b.")),
    );
    let components = ComponentLabels::from_block(Some(&serde_json::json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "core": "svc:core" },
    })))
    .expect("the block resolves");
    let labels = trusted();
    let children = render(
        &text,
        &Inputs {
            component_labels: &components,
            ..inputs(9, "Approved (u).", &labels)
        },
    )
    .unwrap();
    assert_eq!(children[0].labels, ["mintswarm", "svc:core"]);
    assert_eq!(children[1].labels, ["mintswarm", "docs", "svc:core"]);
}

#[test]
fn renders_each_child_with_its_key_line_kind_and_labels() {
    let text = document(
        TWO,
        &format!("{}{}", section("a", "P a."), section("b", "P b.")),
    );
    let children = rendered(&text).unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(
        children[0].body,
        format!(
            "Child of #9, key `a`, after: none. Approved (u). Decomposition: {ARTEFACT_831}\n\n\
             ## Problem\n\nP a.\n\n## Suggested approach\n\n- Do it.\n\n## Non-goals\n\n\
             - Nothing else.\n\n## Acceptance criteria\n\n1. It is done.\n"
        )
    );
    assert_eq!(children[0].issue_type, IssueType::Implementation);
    assert_eq!(children[0].labels, ["mintswarm", "component:core"]);
    assert!(
        children[1]
            .body
            .starts_with("Child of #9, key `b`, after: `a`. Approved (u).")
    );
    assert_eq!(children[1].issue_type, IssueType::Plan);
    assert_eq!(
        children[1].labels,
        ["mintswarm", "component:docs", "component:core"]
    );
    assert_eq!(children[1].external_waits, [12]);
    assert_eq!(children[1].existing, Some(40));
}

#[test]
fn headings_inside_fences_are_left_alone() {
    let problem = "Text.\n\n```markdown\n#### Inside\n```\n\n##### Deeper";
    let text = document(
        "children:\n  - key: a\n    kind: implementation\n    title: \"A\"\n    \
         components: [core]\n    depends_on: []\n",
        &section("a", problem),
    );
    let body = &rendered(&text).unwrap()[0].body;
    assert!(body.contains("```markdown\n#### Inside\n```"), "{body}");
    assert!(body.contains("\n### Deeper\n"), "{body}");
    assert!(body.contains("\n## Problem\n"), "{body}");
}

#[test]
fn refuses_an_unknown_sibling() {
    let children = TWO.replace("depends_on: [a]", "depends_on: [z]");
    let text = document(
        &children,
        &format!("{}{}", section("a", "P."), section("b", "P.")),
    );
    assert_eq!(
        rendered(&text),
        Err(Refused(vec![
            "child 'b': depends_on names 'z', which is not a sibling".to_owned()
        ]))
    );
}

#[test]
fn refuses_a_cycle() {
    let children = TWO.replace("depends_on: []", "depends_on: [b]");
    let text = document(
        &children,
        &format!("{}{}", section("a", "P."), section("b", "P.")),
    );
    assert_eq!(
        rendered(&text),
        Err(Refused(vec![
            "the dependencies form a cycle: a, b, a".to_owned()
        ]))
    );
}

#[test]
fn refuses_a_missing_or_repeated_section() {
    let missing = document(TWO, &section("a", "P."));
    assert_eq!(
        rendered(&missing),
        Err(Refused(vec![
            "child 'b': no '### b' section under '## Children'".to_owned()
        ]))
    );
    let repeated = document(
        TWO,
        &format!(
            "{}{}{}",
            section("a", "P."),
            section("b", "P."),
            section("b", "Q.")
        ),
    );
    assert_eq!(
        rendered(&repeated),
        Err(Refused(vec![
            "child 'b': 2 '### b' sections under '## Children'".to_owned()
        ]))
    );
}

#[test]
fn refuses_a_repeated_key_and_a_document_that_is_no_decomposition() {
    let children = TWO.replace("key: b", "key: a").replace("[a]", "[]");
    let text = document(&children, &section("a", "P."));
    let Err(Refused(reasons)) = rendered(&text) else {
        panic!("a repeated key is refused");
    };
    assert!(reasons.contains(&"the key 'a' is used by more than one child".to_owned()));
    assert_eq!(
        rendered("# Not a decomposition\n"),
        Err(Refused(vec![
            "the decomposition: its frontmatter does not read as a decomposition".to_owned()
        ]))
    );
    assert_eq!(
        rendered(&document("children: []\n", "")),
        Err(Refused(vec![
            "the decomposition: 'children' is empty".to_owned()
        ]))
    );
}

#[test]
fn an_answer_marker_names_the_approving_comment() {
    let url = "https://github.com/o/r/issues/7#issuecomment-72";
    assert_eq!(
        approval_sentence(ANSWER_RECORD, url).as_deref(),
        Some(
            "The maintainer approved the decomposition (https://github.com/o/r/issues/7#issuecomment-71)."
        )
    );
}

#[test]
fn a_judged_record_gives_its_ruling_sentence() {
    let record = "<!-- mintswarm: decomposition approved -->\n<!-- mintswarm: steer -->\n\
                  **Decomposition approved** by `keeper` at `2026-12-03T11:00:00Z` under the \
                  maintainer's standing judged-80 policy.\n\n- Package: https://x/p\n\
                  - Decomposition sha256: aaaa\n\n> Judged: 92, floor clean.\n";
    assert_eq!(
        approval_sentence(record, "https://github.com/o/r/issues/7#issuecomment-80").as_deref(),
        Some(
            "**Decomposition approved** by `keeper` at `2026-12-03T11:00:00Z` under the \
             maintainer's standing judged-80 policy \
             (https://github.com/o/r/issues/7#issuecomment-80)."
        )
    );
    assert_eq!(approval_sentence("Just a comment.", "https://x"), None);
}

const RECORD_URL: &str = "https://github.com/o/r/issues/7#issuecomment-80";

/// A decomposition record with the ruling `ruling`, the stable line's JSON `decided`, an answer
/// marker when `answer` holds, and a sentence no reader knows.
fn reworded(ruling: &str, answer: bool, decided: &str) -> String {
    let answer = if answer {
        "<!-- mintswarm: answer 71 -->\n"
    } else {
        ""
    };
    format!(
        "<!-- mintswarm: decomposition {ruling} -->\n<!-- mintswarm: steer -->\n{answer}\
         <!-- mintswarm: decided {decided} -->\n\nThis split was settled.\n\n\
         - Package: https://x/p\n- Decomposition sha256: aaaa\n\nNote: none.\n"
    )
}

/// The stable line's JSON for `ruling` by `keeper`, with `policy` as JSON.
fn decided(ruling: &str, policy: &str) -> String {
    format!(
        r#"{{"ruling":"{ruling}","by":"keeper","at":"2026-12-03T11:00:00Z","policy":{policy}}}"#
    )
}

#[test]
fn a_reworded_record_gives_the_same_sentence_from_its_line() {
    let judged = "**Decomposition approved** by `keeper` at `2026-12-03T11:00:00Z` under the \
                  maintainer's standing judged-80 policy \
                  (https://github.com/o/r/issues/7#issuecomment-80).";
    for answer in [false, true] {
        let record = reworded("approved", answer, &decided("approved", "\"judged-80\""));
        assert_eq!(
            approval_sentence(&record, RECORD_URL).as_deref(),
            Some(judged),
            "answer: {answer}"
        );
    }
    let by_label = reworded("approved", false, &decided("approved", "null"));
    let sentence = "**Decomposition approved** by `keeper` at `2026-12-03T11:00:00Z` \
                    (https://github.com/o/r/issues/7#issuecomment-80).";
    for record in [by_label.clone(), by_label.replace('\n', "\r\n")] {
        assert_eq!(
            approval_sentence(&record, RECORD_URL).as_deref(),
            Some(sentence)
        );
    }
    let by_command = reworded("approved", true, &decided("approved", "null"));
    assert_eq!(
        approval_sentence(&by_command, RECORD_URL).as_deref(),
        Some(
            "The maintainer approved the decomposition (https://github.com/o/r/issues/7#issuecomment-71)."
        )
    );
}

#[test]
fn a_policy_that_approves_no_decomposition_gives_no_sentence() {
    for answer in [false, true] {
        for (ruling, policy) in [
            ("rejected", "\"judged-80\""),
            ("approved", "\"another\""),
            ("rejected", "\"another\""),
        ] {
            let record = reworded(ruling, answer, &decided(ruling, policy));
            assert_eq!(
                approval_sentence(&record, RECORD_URL),
                None,
                "{ruling} {policy}"
            );
        }
        let no_policy = r#"{"ruling":"approved","by":"keeper","at":"2026-12-03T11:00:00Z"}"#;
        assert_eq!(
            approval_sentence(&reworded("approved", answer, no_policy), RECORD_URL),
            None
        );
    }
}

/// The judged record <https://github.com/mintswarm/mintswarm/issues/646#issuecomment-7601715620>,
/// posted before records carried the stable line.
const JUDGED_646: &str = "<!-- mintswarm: decomposition approved -->
<!-- mintswarm: steer -->
**Decomposition approved** by `mintswarm-dev-keeper[bot]` at `2026-12-10T21:52:52Z` under the maintainer's standing judged-80 policy.

- Package: https://github.com/mintswarm/mintswarm/issues/646#issuecomment-7601714587
- Decomposition sha256: f11bb1e6a06ced86b0b9973a1d6f3c24a8a3690b8eb4246c4b4d844453db7008

> Judged: Likely safe · 85, floor clean ([assessment](https://github.com/mintswarm/mintswarm/issues/646/artifacts/5)).
";

#[test]
fn a_stored_judged_record_gives_its_ruling_sentence() {
    let url = "https://github.com/mintswarm/mintswarm/issues/646#issuecomment-7601715620";
    assert_eq!(
        approval_sentence(JUDGED_646, url),
        Some(format!(
            "**Decomposition approved** by `mintswarm-dev-keeper[bot]` at `2026-12-10T21:52:52Z` \
             under the maintainer's standing judged-80 policy ({url})."
        ))
    );
}

#[test]
fn a_filed_body_names_its_key() {
    let body = format!(
        "{} after: none. Text.\n\n## Problem\n",
        key_prefix(9, "a-b")
    );
    assert_eq!(filed_key(9, &body), Some("a-b"));
    assert_eq!(filed_key(8, &body), None);
    assert_eq!(filed_key(9, "Child of #9, key ``, after: none."), None);
    assert_eq!(filed_key(9, "Some issue.\nChild of #9, key `a`,"), None);
}
