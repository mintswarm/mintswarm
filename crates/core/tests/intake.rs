//! The pure rules a ticket draft is judged by: the body it is filed with, the tracker's limits
//! counted in code points, and one finding for each problem, in the order of `TicketDraft`'s
//! fields.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_core::intake::{
    BODY_MAX_CHARS, BODY_RESERVE_CHARS, TITLE_MAX_CHARS, TicketContent, findings, over_limit,
    render_body,
};
use mintswarm_domain::tracker::{IssueType, Kinds};

/// A character of four bytes in UTF-8 and one code point.
const WIDE: &str = "🐝";

/// The most code points a draft's counted body may have.
const COUNTED_MAX: usize = BODY_MAX_CHARS - BODY_RESERVE_CHARS;

fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// A complete ticket of the project [`judged`] gives.
fn complete() -> TicketContent {
    TicketContent {
        kind: "implementation".to_owned(),
        title: "feat(core): a title".to_owned(),
        problem: "What is wrong.".to_owned(),
        suggested_approach: "What to do.".to_owned(),
        non_goals: "What to leave.".to_owned(),
        acceptance_criteria: texts(&["It works.", "It is tested."]),
        components: texts(&["core", "docs"]),
        parent: Some(7),
        blocked_by: vec![8, 9],
        labels: texts(&["anything"]),
        mintswarm_label: true,
    }
}

/// The findings on `content`, as field, reason and message, in a project that maps `plan` and
/// `implementation`, a goal and an idea, has the components `core` and `docs` and holds issues 7
/// to 9.
fn judged(content: &TicketContent) -> Vec<(String, String, String)> {
    let kinds = Kinds::issue_types([
        (IssueType::Plan, "Plan".to_owned()),
        (IssueType::Implementation, "Task".to_owned()),
    ])
    .with_goal("Goal".to_owned())
    .with_idea("Idea".to_owned());
    let components: BTreeSet<String> = texts(&["core", "docs"]).into_iter().collect();
    findings(content, &kinds, &components, &BTreeSet::from([7, 8, 9]))
        .into_iter()
        .map(|finding| (finding.field, finding.reason, finding.message))
        .collect()
}

/// The findings on `content`, as field and reason.
fn reasons(content: &TicketContent) -> Vec<(String, String)> {
    judged(content)
        .into_iter()
        .map(|(field, reason, _)| (field, reason))
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(field, reason)| ((*field).to_owned(), (*reason).to_owned()))
        .collect()
}

#[test]
fn a_complete_ticket_has_no_findings() {
    assert_eq!(judged(&complete()), []);
    let top_level = TicketContent {
        components: Vec::new(),
        parent: None,
        blocked_by: Vec::new(),
        labels: Vec::new(),
        mintswarm_label: false,
        ..complete()
    };
    assert_eq!(
        judged(&top_level),
        [],
        "components, parent and blockers are optional"
    );
}

#[test]
fn an_empty_ticket_misses_every_required_field_in_order() {
    assert_eq!(
        reasons(&TicketContent::default()),
        pairs(&[
            ("kind", "KIND_INVALID"),
            ("title", "FIELD_MISSING"),
            ("problem", "FIELD_MISSING"),
            ("suggested_approach", "FIELD_MISSING"),
            ("non_goals", "FIELD_MISSING"),
            ("acceptance_criteria", "FIELD_MISSING"),
        ])
    );
}

#[test]
fn only_a_mapped_work_kind_is_valid() {
    for kind in ["plan", "implementation"] {
        let content = TicketContent {
            kind: kind.to_owned(),
            ..complete()
        };
        assert_eq!(judged(&content), [], "{kind}");
    }
    for kind in [
        "", "design", "goal", "idea", "Idea", "Plan", "Task", " plan", "bug",
    ] {
        let content = TicketContent {
            kind: kind.to_owned(),
            ..complete()
        };
        assert_eq!(
            reasons(&content),
            pairs(&[("kind", "KIND_INVALID")]),
            "{kind:?}"
        );
    }
}

#[test]
fn blank_text_is_missing() {
    let content = TicketContent {
        title: " \t".to_owned(),
        problem: "\n\n".to_owned(),
        suggested_approach: "\u{a0}".to_owned(),
        non_goals: " ".to_owned(),
        acceptance_criteria: texts(&["", " \n"]),
        ..complete()
    };
    assert_eq!(
        reasons(&content),
        pairs(&[
            ("title", "FIELD_MISSING"),
            ("problem", "FIELD_MISSING"),
            ("suggested_approach", "FIELD_MISSING"),
            ("non_goals", "FIELD_MISSING"),
            ("acceptance_criteria", "FIELD_MISSING"),
        ])
    );
    let one_left = TicketContent {
        acceptance_criteria: texts(&["", "It works."]),
        ..complete()
    };
    assert_eq!(judged(&one_left), [], "one criterion is enough");
}

#[test]
fn each_distinct_unknown_name_and_number_is_one_finding() {
    let content = TicketContent {
        components: texts(&["web", "core", "web", "Core"]),
        parent: Some(40),
        blocked_by: vec![41, 8, 41, 40],
        ..complete()
    };
    let found = judged(&content);
    assert_eq!(
        found
            .iter()
            .map(|(field, reason, _)| (field.as_str(), reason.as_str()))
            .collect::<Vec<_>>(),
        [
            ("components", "COMPONENT_UNKNOWN"),
            ("components", "COMPONENT_UNKNOWN"),
            ("parent", "ISSUE_UNKNOWN"),
            ("blocked_by", "ISSUE_UNKNOWN"),
            ("blocked_by", "ISSUE_UNKNOWN"),
        ]
    );
    for ((_, _, message), named) in found
        .iter()
        .zip(["\"web\"", "\"Core\"", "#40", "#41", "#40"])
    {
        assert!(message.contains(named), "{message} names {named}");
    }
}

#[test]
fn a_message_quotes_at_most_100_characters_of_a_name() {
    let content = TicketContent {
        kind: WIDE.repeat(101),
        components: vec![WIDE.repeat(100)],
        ..complete()
    };
    let found = judged(&content);
    assert!(found[0].2.contains(&format!("\"{}…\"", WIDE.repeat(100))));
    assert!(found[1].2.contains(&format!("\"{}\"", WIDE.repeat(100))));
}

#[test]
fn the_body_has_four_sections_and_a_numbered_list_without_blank_criteria() {
    let content = TicketContent {
        acceptance_criteria: texts(&["One:\n- a\n\n- b", " ", "Two."]),
        ..complete()
    };
    assert_eq!(
        render_body(&content),
        "## Problem\n\nWhat is wrong.\n\n\
         ## Suggested approach\n\nWhat to do.\n\n\
         ## Non-goals\n\nWhat to leave.\n\n\
         ## Acceptance criteria\n\n\
         1. One:\n   - a\n\n   - b\n2. Two.\n"
    );
}

#[test]
fn a_title_is_limited_in_code_points() {
    let titled = |length: usize| TicketContent {
        title: WIDE.repeat(length),
        ..complete()
    };
    assert_eq!(over_limit(&titled(TITLE_MAX_CHARS)), None);
    assert_eq!(over_limit(&titled(TITLE_MAX_CHARS + 1)), Some("title"));
}

#[test]
fn a_body_is_limited_in_code_points_less_the_reserve() {
    let empty = TicketContent {
        problem: String::new(),
        ..complete()
    };
    let rest = render_body(&empty).chars().count();
    let filled = |length: usize| TicketContent {
        problem: WIDE.repeat(length),
        ..complete()
    };
    let fits = filled(COUNTED_MAX - rest);
    assert_eq!(render_body(&fits).chars().count(), COUNTED_MAX);
    assert_eq!(over_limit(&fits), None);
    assert_eq!(over_limit(&filled(COUNTED_MAX - rest + 1)), Some("body"));
}

#[test]
fn blank_criteria_count_towards_the_body() {
    for criteria in [
        vec![" ".repeat(COUNTED_MAX)],
        vec![String::new(); COUNTED_MAX / 4],
    ] {
        let content = TicketContent {
            acceptance_criteria: criteria,
            ..complete()
        };
        assert!(
            render_body(&content).chars().count() < 1_000,
            "the filed body leaves them out"
        );
        assert_eq!(over_limit(&content), Some("body"));
    }
}

/// The filed body leaves the blank criteria out, so its markers never get longer than the
/// counted ones: a body that fits as counted fits as filed.
#[test]
fn the_filed_body_is_never_longer_than_the_counted_one() {
    let mut criteria = vec![String::new(); 12];
    criteria.push("first\nsecond".to_owned());
    let content = |problem: usize| TicketContent {
        problem: "x".repeat(problem),
        acceptance_criteria: criteria.clone(),
        ..complete()
    };
    let longest = (0..=COUNTED_MAX)
        .rev()
        .find(|length| over_limit(&content(*length)).is_none())
        .expect("a problem that fits");
    let filed = render_body(&content(longest)).chars().count();
    // Nine markers of three characters and three of four, each with a line break, are left
    // out, and the kept criterion's marker and indentation shrink by one each.
    assert_eq!(filed, COUNTED_MAX - (9 * 4 + 3 * 5) - 2);
}
