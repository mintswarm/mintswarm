//! The decision body template: rendering, parsing, its refusals and the filing key.

use mintswarm_domain::corpus::document::DecisionState;
use mintswarm_domain::decision::{
    DecisionBody, TemplateError, TextError, check_line, check_text, decision_key, split_key,
    state_named,
};
use mintswarm_domain::issue_key::{IssueKey, with_key};

fn full() -> DecisionBody {
    DecisionBody {
        context: "Standing decisions had no home.\n\nThey were scattered.".into(),
        rejected: Some("- A wiki page: no stage reads it.".into()),
        depends_on: Some("`docs/architecture/project-trackers.md`".into()),
        gate: Some("`rust-test`".into()),
        components: vec!["runner".into(), "docs".into()],
        sources: vec!["https://github.com/o/r/issues/1#issuecomment-2".into()],
        revoked: None,
    }
}

#[test]
fn render_then_parse_is_the_identity() {
    let minimal = DecisionBody {
        context: "Why.".into(),
        ..DecisionBody::default()
    };
    let mut revoked = full();
    revoked.revoked = Some("Overtaken by events.".into());
    for body in [full(), minimal, revoked] {
        let text = body.render();
        assert_eq!(DecisionBody::parse(&text), Ok(body.clone()), "{text}");
    }
}

#[test]
fn render_writes_the_sections_in_order() {
    let text = full().render();
    let headings: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("## "))
        .collect();
    assert_eq!(
        headings,
        [
            "Context",
            "Alternatives rejected",
            "Depends on",
            "Enforced by",
            "Concerns",
            "Sources"
        ]
    );
    assert!(text.contains("- `runner`\n- `docs`\n"));
    let empty = DecisionBody {
        context: "Why.".into(),
        ..DecisionBody::default()
    }
    .render();
    assert_eq!(empty.matches("None.").count(), 5);
}

#[test]
fn parse_refuses_a_missing_reordered_or_unknown_heading() {
    let text = full().render();
    let without_gate = text.replace("## Enforced by\n\n`rust-test`\n\n", "");
    assert_eq!(
        DecisionBody::parse(&without_gate),
        Err(TemplateError::Missing("Enforced by".into()))
    );
    let truncated = &text[..text.find("## Sources").unwrap()];
    assert_eq!(
        DecisionBody::parse(truncated),
        Err(TemplateError::Missing("Sources".into()))
    );
    let unknown = text.replace("## Depends on", "## Depends upon");
    assert_eq!(
        DecisionBody::parse(&unknown),
        Err(TemplateError::Unexpected("Depends upon".into()))
    );
    let reordered = text
        .replace("## Context", "## TEMP")
        .replace("## Alternatives rejected", "## Context")
        .replace("## TEMP", "## Alternatives rejected");
    assert!(DecisionBody::parse(&reordered).is_err());
    assert_eq!(
        DecisionBody::parse(&format!("Intro.\n\n{text}")),
        Err(TemplateError::Preamble)
    );
    let bad_entry = text.replace("- `runner`", "runner");
    assert_eq!(
        DecisionBody::parse(&bad_entry),
        Err(TemplateError::Entry("Concerns".into()))
    );
}

#[test]
fn texts_with_headings_or_markers_are_refused() {
    let key = IssueKey::parse("decision/x").unwrap();
    assert_eq!(check_text("a\n## b"), Err(TextError::Heading));
    assert_eq!(check_text(&with_key("a", &key)), Err(TextError::KeyMarker));
    assert_eq!(check_text("a\n### b is fine"), Ok(()));
    assert_eq!(check_line("two\nlines"), Err(TextError::NotOneLine));
    assert_eq!(check_line("  "), Err(TextError::NotOneLine));
    let mut body = full();
    body.gate = Some("## Sources".into());
    assert_eq!(body.check(), Err(TextError::Heading));
    assert_eq!(full().check(), Ok(()));
}

#[test]
fn add_source_lists_each_source_once() {
    let mut body = full();
    assert!(!body.add_source("https://github.com/o/r/issues/1#issuecomment-2"));
    assert!(body.add_source("https://github.com/o/r/pull/3"));
    assert_eq!(body.sources.len(), 2);
}

#[test]
fn split_key_takes_off_the_marker() {
    let key = decision_key("https://example.com/a", None);
    let rendered = full().render();
    let body = with_key(&rendered, &key);
    let (text, found) = split_key(&body);
    assert_eq!(found, Some(key));
    assert_eq!(DecisionBody::parse(text), Ok(full()));
    assert_eq!(split_key(&rendered), (rendered.as_str(), None));
}

#[test]
fn the_key_depends_on_the_source_and_part_only() {
    let source = "https://github.com/o/r/issues/1#issuecomment-2";
    let key = decision_key(source, None);
    assert_eq!(key, decision_key(source, None));
    assert_ne!(key, decision_key(source, Some("2")));
    assert_ne!(
        decision_key(source, Some("1")),
        decision_key(source, Some("2"))
    );
    assert_ne!(key, decision_key("https://github.com/o/r/pull/3", None));
    assert!(key.as_str().starts_with("decision/"));
    assert_eq!(key.as_str().len(), "decision/".len() + 32);

    let long = format!("https://example.com/{}", "a".repeat(2000));
    let long_key = decision_key(&long, Some("part"));
    assert_eq!(IssueKey::parse(long_key.as_str()), Ok(long_key));
}

#[test]
fn states_read_by_name() {
    for state in DecisionState::ALL {
        assert_eq!(state_named(state.as_str()), Some(*state));
    }
    assert_eq!(state_named("withdrawn"), None);
}
