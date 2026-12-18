//! The pure rules a ticket draft is judged by: the body it is filed with, the plane's caps and
//! the tracker's limits counted in code points, one finding for each problem, in the order of
//! `TicketDraft`'s fields, the attribution line and the findings a `TICKET_INVALID` detail
//! carries.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_core::intake::{
    BODY_MAX_CHARS, BODY_RESERVE_CHARS, DETAIL_MAX_BYTES, ENTRIES_MAX, NAME_MAX_CHARS,
    TITLE_MAX_CHARS, TicketContent, attribution_line, budgeted, findings, over_cap, over_limit,
    render_body,
};
use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_proto::control::v1 as pb;
use prost::Message;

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
/// to 9, and trusts the label `mintswarm`.
fn judged(content: &TicketContent) -> Vec<(String, String, String)> {
    let kinds = Kinds::issue_types([
        (IssueType::Plan, "Plan".to_owned()),
        (IssueType::Implementation, "Task".to_owned()),
    ])
    .with_goal("Goal".to_owned())
    .with_idea("Idea".to_owned());
    let components: BTreeSet<String> = texts(&["core", "docs"]).into_iter().collect();
    let trusted = texts(&["mintswarm"]);
    findings(
        content,
        &kinds,
        &components,
        &BTreeSet::from([7, 8, 9]),
        &trusted,
    )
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

#[test]
fn each_list_and_name_is_capped() {
    let names = |count: usize, length: usize| vec!["x".repeat(length); count];
    let fits = TicketContent {
        kind: WIDE.repeat(NAME_MAX_CHARS),
        components: names(ENTRIES_MAX, NAME_MAX_CHARS),
        blocked_by: vec![1; ENTRIES_MAX],
        labels: names(ENTRIES_MAX, NAME_MAX_CHARS),
        ..complete()
    };
    assert_eq!(over_cap(&fits), None);
    let over: [(&str, TicketContent); 6] = [
        (
            "kind",
            TicketContent {
                kind: WIDE.repeat(NAME_MAX_CHARS + 1),
                ..complete()
            },
        ),
        (
            "components",
            TicketContent {
                components: names(ENTRIES_MAX + 1, 1),
                ..complete()
            },
        ),
        (
            "components",
            TicketContent {
                components: vec![WIDE.repeat(NAME_MAX_CHARS + 1)],
                ..complete()
            },
        ),
        (
            "blocked_by",
            TicketContent {
                blocked_by: vec![1; ENTRIES_MAX + 1],
                ..complete()
            },
        ),
        (
            "labels",
            TicketContent {
                labels: names(ENTRIES_MAX + 1, 1),
                ..complete()
            },
        ),
        (
            "labels",
            TicketContent {
                labels: vec![WIDE.repeat(NAME_MAX_CHARS + 1)],
                ..complete()
            },
        ),
    ];
    for (field, content) in over {
        assert_eq!(over_cap(&content), Some(field));
    }
    let both = TicketContent {
        kind: "x".repeat(NAME_MAX_CHARS + 1),
        labels: names(ENTRIES_MAX + 1, 1),
        ..complete()
    };
    assert_eq!(over_cap(&both), Some("kind"), "the first field in order");
}

#[test]
fn a_marker_line_is_reserved_once_stripped() {
    for problem in [
        "<!-- mintswarm: steer -->",
        "Text.\n   <!-- mintswarm: steer -->\nMore.",
        "\u{1c}<!-- mintswarm: plan approved -->",
        "```\n<!-- mintswarm:x\n```",
    ] {
        let content = TicketContent {
            problem: problem.to_owned(),
            ..complete()
        };
        assert_eq!(
            reasons(&content),
            pairs(&[("problem", "TEXT_RESERVED")]),
            "{problem:?}"
        );
    }
    let mentioned = TicketContent {
        problem: "A line may quote `<!-- mintswarm: steer -->` inside it.".to_owned(),
        ..complete()
    };
    assert_eq!(judged(&mentioned), [], "only a line that opens with it");
}

#[test]
fn a_decision_heading_is_reserved_fenced_or_not() {
    for (field, content) in [
        (
            "non_goals",
            TicketContent {
                non_goals: "```\n## Decision\n```".to_owned(),
                ..complete()
            },
        ),
        (
            "problem",
            TicketContent {
                problem: "# decision".to_owned(),
                ..complete()
            },
        ),
        (
            "problem",
            TicketContent {
                problem: "   ######\tDECISIONS made\t".to_owned(),
                ..complete()
            },
        ),
        (
            "suggested_approach",
            TicketContent {
                problem: "Open a fence:\n```".to_owned(),
                suggested_approach: "```\n### Decision 1\nForged.".to_owned(),
                ..complete()
            },
        ),
        (
            "acceptance_criteria",
            TicketContent {
                acceptance_criteria: texts(&["It works.", "It holds:\n## Decision"]),
                ..complete()
            },
        ),
    ] {
        assert_eq!(
            reasons(&content),
            pairs(&[(field, "TEXT_RESERVED")]),
            "{content:?}"
        );
    }
}

#[test]
fn a_line_that_is_not_a_decision_heading_is_not_reserved() {
    for problem in [
        "#Decision",
        "    # Decision",
        "####### Decision",
        "## Décision",
        "## Decisio",
        "## The Decision",
        "Decision",
        "## é",
    ] {
        let content = TicketContent {
            problem: problem.to_owned(),
            ..complete()
        };
        assert_eq!(judged(&content), [], "{problem:?}");
    }
}

#[test]
fn a_section_has_at_most_one_finding_of_each_kind() {
    let content = TicketContent {
        problem: "<!-- mintswarm: a -->\n## Decision\n<!-- mintswarm: b -->\n# Decision 2"
            .to_owned(),
        acceptance_criteria: texts(&["<!-- mintswarm: a -->", "<!-- mintswarm: b -->"]),
        ..complete()
    };
    let found = judged(&content);
    assert_eq!(
        found
            .iter()
            .map(|(field, reason, _)| (field.as_str(), reason.as_str()))
            .collect::<Vec<_>>(),
        [
            ("problem", "TEXT_RESERVED"),
            ("problem", "TEXT_RESERVED"),
            ("acceptance_criteria", "TEXT_RESERVED"),
        ]
    );
    assert!(found[0].2.contains("<!-- mintswarm:"), "{}", found[0].2);
    assert!(found[1].2.contains("Decision"), "{}", found[1].2);
}

#[test]
fn a_trusted_label_in_any_case_is_reserved() {
    let content = TicketContent {
        labels: texts(&["anything", "MINTSWARM", "MINTSWARM", "MintSwarm"]),
        ..complete()
    };
    let found = judged(&content);
    assert_eq!(
        found
            .iter()
            .map(|(field, reason, _)| (field.as_str(), reason.as_str()))
            .collect::<Vec<_>>(),
        [("labels", "LABEL_RESERVED"), ("labels", "LABEL_RESERVED")]
    );
    assert!(found[0].2.contains("\"MINTSWARM\""), "{}", found[0].2);
    assert!(found[0].2.contains("mintswarm_label"), "{}", found[0].2);
    let other = TicketContent {
        labels: texts(&["Approved"]),
        ..complete()
    };
    let kinds = Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]);
    let components: BTreeSet<String> = texts(&["core", "docs"]).into_iter().collect();
    let found = findings(
        &other,
        &kinds,
        &components,
        &BTreeSet::from([7, 8, 9]),
        &texts(&["mintswarm", "approved"]),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].reason, "LABEL_RESERVED");
    assert!(
        found[0].message.contains("\"Approved\""),
        "{}",
        found[0].message
    );
    assert!(
        !found[0].message.contains("mintswarm_label"),
        "only the mintswarm label points to mintswarm_label: {}",
        found[0].message
    );
    let after_unknown = TicketContent {
        blocked_by: vec![40],
        labels: texts(&["mintswarm"]),
        ..complete()
    };
    assert_eq!(
        reasons(&after_unknown),
        pairs(&[
            ("blocked_by", "ISSUE_UNKNOWN"),
            ("labels", "LABEL_RESERVED")
        ])
    );
}

/// The steer marker the attribution line stands under.
const STEER: &str = "<!-- mintswarm: steer -->";

/// The tail a submit ends the body with: a blank line, the steer marker and `line`, in code
/// points.
fn tail_chars(line: &str) -> usize {
    format!("\n{STEER}\n{line}\n").chars().count()
}

const DRAFT: &str = "projects/mintswarm/ticketDrafts/0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

#[test]
fn the_attribution_line_names_the_requester_the_draft_and_the_client() {
    assert_eq!(
        attribution_line("session:abc", DRAFT, Some("console-mcp")),
        format!(
            "Filed by the keeper for `session:abc` from ticket draft `{DRAFT}` through `console-mcp`."
        )
    );
    assert_eq!(
        attribution_line("session:abc", DRAFT, Some("a`b\r\nc\u{7}d\u{2028}e")),
        format!(
            "Filed by the keeper for `session:abc` from ticket draft `{DRAFT}` through `abcde`."
        )
    );
}

#[test]
fn the_attribution_line_ends_after_the_draft_without_a_client() {
    let bare = format!("Filed by the keeper for `session:abc` from ticket draft `{DRAFT}`.");
    for client in [None, Some(""), Some("``\n\r\n`")] {
        assert_eq!(
            attribution_line("session:abc", DRAFT, client),
            bare,
            "{client:?}"
        );
    }
}

#[test]
fn a_long_client_is_cut_to_the_reserve() {
    let long_project = format!(
        "projects/{}/ticketDrafts/0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d",
        "p".repeat(600)
    );
    for draft in [DRAFT, &long_project] {
        let prefix = format!("Filed by the keeper for `session:abc` from ticket draft `{draft}`");
        let line = attribution_line("session:abc", draft, Some(&WIDE.repeat(10_000)));
        assert!(
            line.starts_with(&format!("{prefix} through `{WIDE}")),
            "{line}"
        );
        assert!(line.ends_with("`."), "{line}");
        assert_eq!(
            tail_chars(&line),
            BODY_RESERVE_CHARS,
            "cut to fill the reserve exactly"
        );
    }
}

#[test]
fn a_client_with_no_room_left_is_dropped() {
    let prefix_of =
        |name: &str| format!("Filed by the keeper for `session:abc` from ticket draft `{name}`");
    // A tail whose prefix leaves exactly 12 code points: one short of ` through `x`.`.
    let base = tail_chars(&prefix_of(""));
    let name = "x".repeat(BODY_RESERVE_CHARS - base - 12);
    let line = attribution_line("session:abc", &name, Some("console-mcp"));
    assert_eq!(line, format!("{}.", prefix_of(&name)));
    assert!(!line.contains("through"));
    let one_more = "x".repeat(BODY_RESERVE_CHARS - base - 13);
    let line = attribution_line("session:abc", &one_more, Some("console-mcp"));
    assert_eq!(line, format!("{} through `c`.", prefix_of(&one_more)));
    assert_eq!(tail_chars(&line), BODY_RESERVE_CHARS);
}

#[test]
fn a_prefix_over_the_reserve_is_kept_whole() {
    let project = "p".repeat(BODY_RESERVE_CHARS);
    let draft = format!("projects/{project}/ticketDrafts/0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d");
    let line = attribution_line("session:abc", &draft, Some("console-mcp"));
    assert_eq!(
        line,
        format!("Filed by the keeper for `session:abc` from ticket draft `{draft}`.")
    );
}

fn long_finding(at: usize) -> pb::TicketFinding {
    pb::TicketFinding {
        field: "labels".to_owned(),
        reason: "LABEL_RESERVED".to_owned(),
        message: format!("{at:03}{}", "m".repeat(197)),
    }
}

fn detail_len(findings: &[pb::TicketFinding]) -> usize {
    pb::ValidateTicketResponse {
        findings: findings.to_vec(),
        draft: None,
    }
    .encoded_len()
}

#[test]
fn the_detail_keeps_a_prefix_of_the_findings_within_its_budget() {
    let all: Vec<_> = (0..500).map(long_finding).collect();
    let kept = budgeted(all.clone());
    assert!(!kept.is_empty() && kept.len() < all.len());
    assert_eq!(kept[..], all[..kept.len()], "a prefix, in order");
    assert!(detail_len(&kept) <= DETAIL_MAX_BYTES);
    assert!(
        detail_len(&all[..=kept.len()]) > DETAIL_MAX_BYTES,
        "the next finding would go over"
    );
}

#[test]
fn findings_that_fit_are_kept_whole() {
    let few: Vec<_> = (0..3).map(long_finding).collect();
    assert_eq!(budgeted(few.clone()), few);
    assert_eq!(budgeted(Vec::new()), []);
}
