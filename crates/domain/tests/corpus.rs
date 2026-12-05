//! The tracker corpus model, design #848 §5 and §6.3: trust, comment selection, documents and
//! their marks, the chunker, the known markers and the consumer stages.

#![cfg(test)]

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::corpus::{
    AuthorAssociation, BEE_CUTOVER, CAP, CommentFacts, DecisionState, Document, Evidence,
    FactoryLogins, ItemFacts, ItemState, ItemType, KNOWN_MARKERS, Marks, Part, Status,
    comment_indexed, consumes_tracker_corpus, documents, is_trusted,
};
use mintswarm_domain::facts::catalogue::Stage;
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{IssueType, Login, RepoRole};

const STEER: &str = "<!-- mintswarm: steer -->";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn factory() -> FactoryLogins {
    FactoryLogins {
        keeper: Some(login(KEEPER)),
        bee: Some(login(BEE)),
    }
}

fn item(role: TrackerRole, item_type: Option<ItemType>, trusted: bool, body: &str) -> ItemFacts {
    ItemFacts {
        tracker_key: TrackerKey::new("main").unwrap(),
        role,
        number: IssueNumber(42),
        title: "Corpus model".to_owned(),
        body: body.to_owned(),
        status: Status::new(item_type, ItemState::Open).unwrap(),
        labels: vec!["mintswarm".to_owned()],
        milestone: Some("[POC] Corpus".to_owned()),
        author: login("someone"),
        author_trusted: trusted,
        url: "https://github.com/o/r/issues/42".to_owned(),
        created_at: "2026-12-05T10:00:00Z".to_owned(),
        closed_at: None,
        parent: Some(IssueNumber(848)),
        blocked_by: vec![],
        decision_state: None,
    }
}

fn comment(id: u64, author: &str, bot: bool, trusted: bool, body: &str, at: &str) -> CommentFacts {
    CommentFacts {
        id,
        author: login(author),
        author_is_bot: bot,
        author_trusted: trusted,
        body: body.to_owned(),
        created_at: at.to_owned(),
    }
}

const AFTER: &str = "2026-12-02T00:00:00Z";
const BEFORE: &str = "2026-11-30T00:00:00Z";

// --- consumers, cut-over and markers --------------------------------------------------------

#[test]
fn consumer_stages_are_the_planning_stages_and_assessments() {
    let consumers = [
        Stage::Analyse,
        Stage::Design,
        Stage::Plan,
        Stage::Decompose,
        Stage::Assess,
        Stage::AssessDecomposition,
    ];
    for stage in Stage::ALL {
        assert_eq!(
            consumes_tracker_corpus(*stage),
            consumers.contains(stage),
            "{stage:?}"
        );
    }
    for stage in [
        Stage::Implement,
        Stage::Gates,
        Stage::Review,
        Stage::Landing,
    ] {
        assert!(!consumes_tracker_corpus(stage), "{stage:?}");
    }
}

#[test]
fn the_cutover_is_a_readable_time() {
    assert!(parse_utc_seconds(BEE_CUTOVER).is_some());
}

#[test]
fn the_known_markers_hold_the_steer_line_once() {
    assert_eq!(KNOWN_MARKERS.iter().filter(|m| **m == STEER).count(), 1);
}

// --- trust ----------------------------------------------------------------------------------

#[test]
fn source_without_installation_trusts_owner_member_and_collaborator() {
    for value in ["OWNER", "MEMBER", "COLLABORATOR"] {
        let association = AuthorAssociation::parse(value);
        assert!(
            is_trusted(&Evidence::SourceWithoutInstallation {
                association: &association
            }),
            "{value}"
        );
    }
    for value in [
        "CONTRIBUTOR",
        "FIRST_TIME_CONTRIBUTOR",
        "FIRST_TIMER",
        "MANNEQUIN",
        "NONE",
        "owner",
        "Member",
        "collaborator",
        "SOMETHING_NEW",
        "",
    ] {
        let association = AuthorAssociation::parse(value);
        assert_eq!(association, AuthorAssociation::Other(value.to_owned()));
        assert!(
            !is_trusted(&Evidence::SourceWithoutInstallation {
                association: &association
            }),
            "{value}"
        );
    }
}

const WRITERS: [RepoRole; 3] = [RepoRole::Admin, RepoRole::Maintain, RepoRole::Write];
const READERS: [RepoRole; 3] = [RepoRole::Triage, RepoRole::Read, RepoRole::NoAccess];

#[test]
fn source_with_installation_trusts_write_or_higher() {
    for role in WRITERS {
        assert!(is_trusted(&Evidence::Source {
            permission: Some(role)
        }));
    }
    for role in READERS {
        assert!(!is_trusted(&Evidence::Source {
            permission: Some(role)
        }));
    }
    assert!(!is_trusted(&Evidence::Source { permission: None }));
}

#[test]
fn tracking_trusts_listed_authors_or_writers() {
    let author = login("Someone");
    let listed = [login("other"), login("someone")];
    let tracking = |authors, permission| {
        is_trusted(&Evidence::Tracking {
            login: &author,
            trusted_authors: authors,
            permission,
        })
    };
    assert!(tracking(&listed, None), "listed, compared in lower case");
    assert!(tracking(&listed, Some(RepoRole::Read)));
    for role in WRITERS {
        assert!(tracking(&[], Some(role)), "{role:?}");
        assert!(tracking(&listed[..1], Some(role)), "{role:?} with a list");
    }
    for role in READERS {
        assert!(!tracking(&listed[..1], Some(role)), "{role:?}");
    }
    assert!(!tracking(&[], None));
}

// --- documents ------------------------------------------------------------------------------

#[test]
fn an_untrusted_item_author_gives_title_and_fields_only() {
    let facts = item(
        TrackerRole::Tracking,
        Some(ItemType::Implementation),
        false,
        "Secret body",
    );
    let docs = documents(&facts, &[], &factory());
    assert_eq!(docs.len(), 1);
    let doc = &docs[0];
    assert_eq!(doc.key.part, Part::Item);
    assert_eq!(doc.key.number, IssueNumber(42));
    assert_eq!(doc.text, "Corpus model");
    assert_eq!(doc.fields.title, "Corpus model");
    assert_eq!(doc.fields.item_type, Some(ItemType::Implementation));
    assert_eq!(doc.fields.state, ItemState::Open);
    assert_eq!(doc.fields.labels, vec!["mintswarm".to_owned()]);
    assert_eq!(doc.fields.milestone.as_deref(), Some("[POC] Corpus"));
    assert_eq!(doc.fields.role, TrackerRole::Tracking);
    assert_eq!(doc.chunks(), vec!["#42 Corpus model".to_owned()]);
}

#[test]
fn a_trusted_item_author_gives_the_body() {
    let facts = item(
        TrackerRole::Tracking,
        Some(ItemType::Implementation),
        true,
        "The body",
    );
    let docs = documents(&facts, &[], &factory());
    assert_eq!(docs[0].text, "Corpus model\n\nThe body");
    assert_eq!(
        docs[0].chunks(),
        vec![
            "#42 Corpus model".to_owned(),
            "#42 Corpus model\n\nThe body".to_owned()
        ]
    );
}

#[test]
fn comments_from_trusted_humans_only() {
    let facts = item(TrackerRole::Tracking, None, true, "");
    let comments = [
        comment(1, "alice", false, true, "Looks right", AFTER),
        comment(2, "other[bot]", true, true, "Bot text", AFTER),
        comment(3, "mallory", false, false, "Untrusted", AFTER),
    ];
    let indexed: Vec<Part> = documents(&facts, &comments, &factory())
        .into_iter()
        .map(|doc| doc.key.part)
        .collect();
    assert_eq!(indexed, vec![Part::Item, Part::Comment(1)]);
}

#[test]
fn keeper_comments_need_a_known_marker() {
    let role = TrackerRole::Tracking;
    for marker in KNOWN_MARKERS {
        let body = format!("Intro\n  {marker}  \nText");
        let keeper = comment(1, KEEPER, true, false, &body, AFTER);
        assert!(comment_indexed(role, &keeper, &factory()), "{marker}");
    }
    let plain = comment(1, KEEPER, true, true, "Just a note", AFTER);
    assert!(!comment_indexed(role, &plain, &factory()));
    let inline = comment(1, KEEPER, true, true, &format!("see {STEER} here"), AFTER);
    assert!(!comment_indexed(role, &inline, &factory()));
    let other = comment(1, KEEPER, true, true, "<!-- mintswarm: answer 7 -->", AFTER);
    assert!(!comment_indexed(role, &other, &factory()));
    let upper = comment(1, &KEEPER.to_uppercase(), true, false, STEER, AFTER);
    assert!(
        comment_indexed(role, &upper, &factory()),
        "logins in lower case"
    );
}

#[test]
fn bee_comments_count_before_the_cutover_only() {
    let role = TrackerRole::Tracking;
    let before = comment(1, BEE, true, false, STEER, BEFORE);
    assert!(comment_indexed(role, &before, &factory()));
    let before_plain = comment(1, BEE, true, false, "Note", BEFORE);
    assert!(!comment_indexed(role, &before_plain, &factory()));
    let at = comment(1, BEE, true, true, STEER, BEE_CUTOVER);
    assert!(!comment_indexed(role, &at, &factory()));
    let after = comment(1, BEE, true, true, STEER, AFTER);
    assert!(!comment_indexed(role, &after, &factory()));
    for unreadable in ["", "2026-11-30", "2026-11-30T00:00:00+00:00", "yesterday"] {
        let bee = comment(1, BEE, true, true, STEER, unreadable);
        assert!(!comment_indexed(role, &bee, &factory()), "{unreadable:?}");
    }
}

#[test]
fn factory_logins_count_as_bots_whatever_the_flag() {
    let role = TrackerRole::Tracking;
    let bee = comment(1, BEE, false, true, "Note", AFTER);
    assert!(!comment_indexed(role, &bee, &factory()));
    let unknown = FactoryLogins::default();
    let keeper_unknown = comment(1, KEEPER, true, true, STEER, AFTER);
    assert!(!comment_indexed(role, &keeper_unknown, &unknown));
}

#[test]
fn on_a_source_tracker_factory_markers_are_plain_text() {
    let role = TrackerRole::Source;
    let keeper = comment(1, KEEPER, true, true, STEER, AFTER);
    assert!(!comment_indexed(role, &keeper, &factory()));
    let bee = comment(2, BEE, true, true, STEER, BEFORE);
    assert!(!comment_indexed(role, &bee, &factory()));
    let human = comment(
        3,
        "upstream",
        false,
        true,
        &format!("{STEER}\nDo it"),
        AFTER,
    );
    let untrusted = comment(4, "visitor", false, false, STEER, AFTER);
    let facts = item(role, Some(ItemType::Implementation), true, "");
    let docs = documents(&facts, &[keeper, bee, human, untrusted], &factory());
    let parts: Vec<Part> = docs.iter().map(|doc| doc.key.part).collect();
    assert_eq!(parts, vec![Part::Item, Part::Comment(3)]);
    let marks = Marks {
        ungroomed: false,
        decision: None,
        source: true,
    };
    assert!(docs.iter().all(|doc| doc.marks == marks));
}

#[test]
fn marks_follow_type_and_role() {
    let marks = |role, item_type, state| {
        let mut facts = item(role, item_type, true, "");
        facts.decision_state = state;
        documents(&facts, &[], &factory())[0].marks
    };
    let idea = marks(TrackerRole::Tracking, Some(ItemType::Idea), None);
    assert!(idea.ungroomed && idea.decision.is_none() && !idea.source);
    let decision = marks(
        TrackerRole::Tracking,
        Some(ItemType::Decision),
        Some(DecisionState::Superseded),
    );
    assert!(!decision.ungroomed && !decision.source);
    assert_eq!(decision.decision, Some(Some(DecisionState::Superseded)));
    let unread = marks(TrackerRole::Tracking, Some(ItemType::Decision), None);
    assert_eq!(unread.decision, Some(None));
    let source = marks(TrackerRole::Source, None, None);
    assert!(source.source && !source.ungroomed && source.decision.is_none());
    let source_decision = marks(TrackerRole::Source, Some(ItemType::Decision), None);
    assert!(source_decision.source && source_decision.decision.is_some());
    assert_eq!(
        marks(TrackerRole::Tracking, Some(ItemType::Implementation), None),
        Marks::default()
    );
}

#[test]
fn every_document_of_an_item_carries_its_marks() {
    let facts = item(TrackerRole::Source, Some(ItemType::Idea), true, "Body");
    let human = comment(9, "alice", false, true, "Yes", AFTER);
    let docs = documents(&facts, &[human], &factory());
    assert_eq!(docs.len(), 2);
    assert!(
        docs.iter()
            .all(|doc| doc.marks.ungroomed && doc.marks.source)
    );
    assert!(docs.iter().all(|doc| doc.fields == docs[0].fields));
}

#[test]
fn part_display_forms() {
    assert_eq!(Part::Item.to_string(), "item");
    assert_eq!(Part::Comment(7_543_210).to_string(), "comment:7543210");
    assert_eq!(
        Part::Artefact(ArtefactKind::Plan).to_string(),
        format!("artefact:{}", ArtefactKind::Plan.as_str())
    );
}

#[test]
fn only_a_pull_request_is_merged() {
    assert!(Status::new(Some(ItemType::PullRequest), ItemState::Merged).is_ok());
    for item_type in ItemType::ALL
        .iter()
        .copied()
        .filter(|t| *t != ItemType::PullRequest)
    {
        assert!(Status::new(Some(item_type), ItemState::Merged).is_err());
    }
    assert!(Status::new(None, ItemState::Merged).is_err());
    let names: Vec<&str> = ItemType::ALL.iter().map(|t| t.as_str()).collect();
    assert_eq!(
        names,
        ["design", "plan", "implementation", "idea", "decision", "pr"]
    );
}

// --- chunks ---------------------------------------------------------------------------------

/// The chunks of an item by a trusted author with `body`.
fn chunks(body: &str) -> Vec<String> {
    let facts = item(
        TrackerRole::Tracking,
        Some(ItemType::Implementation),
        true,
        body,
    );
    documents(&facts, &[], &factory())[0].chunks()
}

/// The texts of `chunks` after the title chunk, without their prefix.
fn texts(chunks: &[String]) -> Vec<String> {
    chunks[1..]
        .iter()
        .map(|chunk| {
            chunk
                .split_once("\n\n")
                .map(|(_, text)| text.to_owned())
                .expect("a chunk has a prefix")
        })
        .collect()
}

#[test]
fn headings_split_sections_with_their_path() {
    let body = "Intro\n\n# Top\n\nA\n\n## Sub\n\nB\n\n### Deep ###\n\nC\n\n## Next\n\nD\n";
    let got = chunks(body);
    assert_eq!(
        got,
        vec![
            "#42 Corpus model",
            "#42 Corpus model\n\nIntro",
            "#42 Corpus model\nTop\n\nA",
            "#42 Corpus model\nTop / Sub\n\nB",
            "#42 Corpus model\nTop / Sub / Deep\n\nC",
            "#42 Corpus model\nTop / Next\n\nD",
        ]
    );
}

#[test]
fn a_heading_with_no_text_before_a_subsection_gives_no_chunk() {
    let got = chunks("# Top\n## Sub\nText\n# Last\n");
    assert_eq!(
        got,
        vec![
            "#42 Corpus model",
            "#42 Corpus model\nTop / Sub\n\nText",
            "#42 Corpus model\nLast\n\n",
        ]
    );
}

#[test]
fn hash_lines_in_a_fence_do_not_split() {
    let body = "# Real\n\n```sh\n# not a heading\n\n## nor this\n```\nAfter\n";
    let got = chunks(body);
    assert_eq!(got.len(), 2);
    assert_eq!(
        got[1],
        "#42 Corpus model\nReal\n\n```sh\n# not a heading\n\n## nor this\n```\nAfter"
    );
}

#[test]
fn a_heading_in_an_html_comment_does_not_split() {
    let got = chunks("Before\n<!--\n# hidden\n-->\nAfter\n");
    assert_eq!(texts(&got), vec!["Before\n<!--\n# hidden\n-->\nAfter"]);
}

#[test]
fn setext_and_malformed_headings_do_not_split() {
    let got = chunks("Title\n=====\n\n#NoSpace\n\n    # indented\n\n####### seven\n");
    assert_eq!(got.len(), 2);
}

#[test]
fn a_long_section_splits_at_paragraph_breaks() {
    let paragraph = "word ".repeat(100);
    let paragraph = paragraph.trim_end();
    let body: Vec<&str> = std::iter::repeat_n(paragraph, 8).collect();
    let got = chunks(&format!("# Long\n\n{}", body.join("\n\n")));
    let texts = texts(&got);
    assert!(texts.len() > 1);
    for text in &texts {
        assert!(
            text.chars().count() <= CAP,
            "{} chars",
            text.chars().count()
        );
        assert!(
            text.split("\n\n").all(|p| p == paragraph),
            "whole paragraphs"
        );
    }
    let total: usize = texts.iter().map(|t| t.split("\n\n").count()).sum();
    assert_eq!(total, 8);
    assert!(
        got[1..]
            .iter()
            .all(|c| c.starts_with("#42 Corpus model\nLong\n\n"))
    );
}

#[test]
fn blank_lines_in_a_long_fence_are_not_breaks() {
    let line = "x".repeat(80);
    let lines: Vec<&str> = std::iter::repeat_n(line.as_str(), 30).collect();
    let fence = format!("```\n{}\n```", lines.join("\n\n"));
    assert!(fence.chars().count() > CAP);
    let got = chunks(&format!("Lead\n\n{fence}\n\nTail"));
    assert_eq!(
        texts(&got),
        vec!["Lead".to_owned(), fence, "Tail".to_owned()]
    );
}

#[test]
fn a_long_paragraph_stays_whole() {
    let long = "y".repeat(CAP * 2);
    let got = chunks(&format!("Short\n\n{long}"));
    assert_eq!(texts(&got), vec!["Short".to_owned(), long]);
}

#[test]
fn the_cap_counts_chars() {
    let paragraph = "é".repeat(799);
    let body = format!("{paragraph}\n\n{paragraph}");
    assert!(body.len() > CAP && body.chars().count() <= CAP);
    assert_eq!(texts(&chunks(&body)), vec![body]);
}

#[test]
fn a_comment_is_one_chunk_without_headings() {
    let facts = item(TrackerRole::Tracking, None, true, "");
    let human = comment(5, "alice", false, true, "# Not split\n\nText", AFTER);
    let docs = documents(&facts, &[human], &factory());
    assert_eq!(
        docs[1].chunks(),
        vec!["#42 Corpus model\n\n# Not split\n\nText".to_owned()]
    );
}

#[test]
fn a_long_comment_splits_at_paragraph_breaks() {
    let paragraph = "z".repeat(1000);
    let body = format!("{paragraph}\n\n{paragraph}");
    let doc = Document {
        text: body,
        ..documents(
            &item(TrackerRole::Tracking, None, true, ""),
            &[],
            &factory(),
        )[0]
        .clone()
    };
    let doc = Document {
        key: mintswarm_domain::corpus::DocumentKey {
            part: Part::Comment(1),
            ..doc.key.clone()
        },
        ..doc
    };
    let got = doc.chunks();
    assert_eq!(got.len(), 2);
    assert!(
        got.iter()
            .all(|c| c == &format!("#42 Corpus model\n\n{paragraph}"))
    );
}

#[test]
fn a_heading_in_an_unsettled_group_still_splits() {
    let got = chunks("a ` b\n# Next\nc\n");
    assert_eq!(
        got,
        vec![
            "#42 Corpus model",
            "#42 Corpus model\n\na ` b",
            "#42 Corpus model\nNext\n\nc",
        ]
    );
}

#[test]
fn a_kind_gives_the_item_type_of_the_same_name() {
    for (kind, item_type) in [
        (IssueType::Design, ItemType::Design),
        (IssueType::Plan, ItemType::Plan),
        (IssueType::Implementation, ItemType::Implementation),
    ] {
        assert_eq!(ItemType::from(kind), item_type, "{kind:?}");
    }
}
