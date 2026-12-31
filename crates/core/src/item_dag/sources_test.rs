//! The rule of the source items a tracking item's body names: [`named_sources`] and
//! [`ProjectSources::of`]; and the body rewrite, [`rewritten_body`].

use std::collections::BTreeSet;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, MappingName, TrackerKey};
use mintswarm_domain::markup::Class;
use mintswarm_domain::project::{ProjectRecord, Tracker, TrackerRole};
use mintswarm_domain::source_ref::{
    DROP_MARKER, Finding, NeutraliserMode, RepoLocator, SourceRefs, SourceRepo, Surface,
    find_in_mode,
};

use super::sources::{ProjectSources, SourceItem, named_sources, rewritten_body};
use crate::testing::project::parts;

/// The tracking tracker the bodies are on.
const LANDING: &str = "o/r";
/// A source whose target is the tracker the bodies are on.
const UPSTREAM: &str = "up/stream";
/// A source whose target is another tracking tracker.
const ELSEWHERE: &str = "else/where";

fn locator(text: &str) -> RepoLocator {
    RepoLocator::parse(text).expect("a locator")
}

fn sources() -> ProjectSources {
    ProjectSources::new(vec![(locator(UPSTREAM), true), (locator(ELSEWHERE), false)])
}

fn item(repository: &str, issue: u64) -> SourceItem {
    SourceItem::new(repository, IssueNumber(issue))
}

/// What `body` names on [`LANDING`] with [`sources`].
fn named(body: &str) -> BTreeSet<SourceItem> {
    named_sources(body, &locator(LANDING), &sources())
}

fn one(repository: &str, issue: u64) -> BTreeSet<SourceItem> {
    BTreeSet::from([item(repository, issue)])
}

#[test]
fn a_plain_source_line_names_its_item() {
    assert_eq!(named("Work.\n\nSource: up/stream#12\n"), one(UPSTREAM, 12));
    assert_eq!(
        named("  Source:   https://github.com/up/stream/issues/7  \r\n"),
        one(UPSTREAM, 7)
    );
}

#[test]
fn a_code_spanned_source_line_names_its_item() {
    assert_eq!(named("Source: `up/stream#12`"), one(UPSTREAM, 12));
    assert_eq!(named("Source: `` up/stream#12 ``"), one(UPSTREAM, 12));
}

#[test]
fn a_source_line_in_an_unsettled_paragraph_still_counts() {
    // The unpaired backtick leaves the paragraph's code spans open.
    assert_eq!(
        named("A stray ` backtick\nSource: up/stream#3\n"),
        one(UPSTREAM, 3)
    );
}

#[test]
fn a_source_line_names_only_its_item_beside_other_references() {
    let body = "Seen with up/stream#1 and up/stream#2.\n\nSource: up/stream#3\n\nAlso up/stream#4.";
    assert_eq!(named(body), one(UPSTREAM, 3));
}

#[test]
fn two_source_lines_name_both_items() {
    let body = "Source: up/stream#3\nSource: `up/stream#5`\n";
    assert_eq!(
        named(body),
        BTreeSet::from([item(UPSTREAM, 3), item(UPSTREAM, 5)])
    );
}

#[test]
fn a_source_line_in_code_or_a_comment_does_not_count() {
    for body in [
        "```\nSource: up/stream#3\n```\n",
        "Text.\n\n    Source: up/stream#3\n",
        "<!--\nSource: up/stream#3\n-->\n",
        "<!-- Source: up/stream#3 -->\n",
    ] {
        // No line opens with `Source:` outside code and comments, so the one reference is the
        // body's sole one.
        assert_eq!(named(body), one(UPSTREAM, 3), "{body:?}");
    }
    let body = "```\nSource: up/stream#3\n```\n\nSee up/stream#4.";
    assert!(named(body).is_empty(), "two references name nothing");
}

#[test]
fn a_source_value_that_is_not_one_reference_names_nothing() {
    for body in [
        "Source: up/stream#3 and up/stream#4",
        "Source: see up/stream#3",
        "Source: up/stream#3, mostly",
        "Source: nothing here",
        "Source:",
        "Source: `up/stream#3` up/stream#4",
    ] {
        assert!(named(body).is_empty(), "{body:?}");
    }
}

#[test]
fn a_source_opener_naming_nothing_disables_the_sole_reference() {
    // A line opening with `Source:` is present, so the body's one other reference names nothing,
    // although the line's value is not one source reference and so it is no Source line.
    assert!(named("Source: unknown\n\nSee up/stream#4.").is_empty());
    assert!(named("Source: o/r#2\n\nSee up/stream#4.").is_empty());
    assert!(named("Source:\nup/stream#4").is_empty());
}

#[test]
fn a_sole_reference_names_its_item() {
    assert_eq!(named("Follows up/stream#9."), one(UPSTREAM, 9));
    assert_eq!(
        named("See https://github.com/up/stream/pull/9 for it."),
        one(UPSTREAM, 9)
    );
    // In code too: the count reads code and comments.
    assert_eq!(named("Follows `up/stream#9`."), one(UPSTREAM, 9));
}

#[test]
fn a_link_with_the_reference_in_its_text_is_one_reference() {
    let body = "Follows [up/stream#9](https://github.com/up/stream/issues/9).";
    assert_eq!(named(body), one(UPSTREAM, 9));
}

#[test]
fn two_references_name_nothing() {
    assert!(named("Follows up/stream#9 and up/stream#10.").is_empty());
    assert!(named("Follows up/stream#9, as up/stream#9 says.").is_empty());
    assert!(named("Nothing at all.").is_empty());
}

#[test]
fn a_source_of_another_target_names_nothing() {
    assert!(named("Follows else/where#9.").is_empty());
    assert!(named("Source: else/where#9").is_empty());
    // It still counts as a second reference.
    assert!(named("Follows else/where#9 and up/stream#10.").is_empty());
    // Beside a Source line, only the line's item is named.
    assert_eq!(
        named("Source: up/stream#10\n\nSee else/where#9."),
        one(UPSTREAM, 10)
    );
}

#[test]
fn a_repository_that_is_not_a_source_is_no_reference() {
    assert!(named("Follows some/repo#9.").is_empty());
    assert!(named("Source: some/repo#9").is_empty());
    // It does not count, so the one source reference is the sole one.
    assert_eq!(
        named("Follows some/repo#9 and up/stream#10."),
        one(UPSTREAM, 10)
    );
    // A bare number names the tracking tracker's own item, never a source's.
    assert!(named("Follows #9.").is_empty());
}

#[test]
fn spellings_fold_to_lower_case() {
    assert_eq!(named("Source: Up/Stream#4"), one(UPSTREAM, 4));
    let mixed = ProjectSources::new(vec![(locator("Up/STREAM"), true)]);
    assert_eq!(
        named_sources("Follows up/stream#4.", &locator(LANDING), &mixed),
        one(UPSTREAM, 4)
    );
    assert_eq!(item("Up/Stream", 4).repository(), UPSTREAM);
}

#[test]
fn no_sources_name_nothing() {
    let none = ProjectSources::new(Vec::new());
    assert!(none.is_empty());
    assert!(named_sources("Source: up/stream#4", &locator(LANDING), &none).is_empty());
}

fn tracker(key: &str, locator: &str, role: TrackerRole, target: Option<&str>) -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new(key).expect("a tracker key"),
        kind: Host::Github,
        locator: locator.to_owned(),
        field_account: None,
        installation_id: None,
        role,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: target.map(|target| TrackerKey::new(target).expect("a tracker key")),
    }
}

#[test]
fn project_sources_keep_the_targets_of_the_record() {
    let mut parts = parts("p", &[(LANDING, "main")], LANDING);
    let decision = parts.decision_tracker.as_str().to_owned();
    parts.trackers.extend([
        tracker("o--other", "o/other", TrackerRole::Tracking, None),
        tracker("up", UPSTREAM, TrackerRole::Source, Some(&decision)),
        tracker("else", ELSEWHERE, TrackerRole::Source, Some("o--other")),
    ]);
    let record = ProjectRecord::new(parts).expect("a valid project record");
    let sources = ProjectSources::of(&record);
    assert!(!sources.is_empty());
    let landing = locator(LANDING);
    assert_eq!(
        named_sources("Follows up/stream#4.", &landing, &sources),
        one(UPSTREAM, 4)
    );
    assert!(named_sources("Follows else/where#4.", &landing, &sources).is_empty());
    // Both sources count references.
    assert!(named_sources("Follows up/stream#4 and else/where#5.", &landing, &sources).is_empty());
    // The tracking trackers are no sources.
    assert!(named_sources("Follows o/other#4.", &landing, &sources).is_empty());
}

/// Both neutraliser modes.
const MODES: [NeutraliserMode; 2] = [NeutraliserMode::Drop, NeutraliserMode::Span];

/// `body` rewritten on [`LANDING`] with [`sources`] under `mode`.
fn rewritten(body: &str, mode: NeutraliserMode) -> Option<String> {
    rewritten_body(body, &locator(LANDING), &sources(), mode)
}

/// The findings of `text` on the issue surface of [`LANDING`] under `mode`.
fn findings(text: &str, mode: NeutraliserMode) -> Vec<Finding> {
    let refs = SourceRefs::new(
        [UPSTREAM, ELSEWHERE]
            .into_iter()
            .map(|source| SourceRepo {
                locator: locator(source),
                forks: Vec::new(),
            })
            .collect(),
    );
    find_in_mode(mode, text, Surface::IssueText, &locator(LANDING), &refs)
}

#[test]
fn a_raw_reference_is_rewritten_in_both_modes() {
    for body in [
        "Follows up/stream#5 closely.",
        "See https://github.com/up/stream/issues/5 and else/where#2.\n",
    ] {
        let drop = rewritten(body, NeutraliserMode::Drop).expect("a Drop rewrite");
        assert!(
            findings(&drop, NeutraliserMode::Drop).is_empty(),
            "{drop:?}"
        );
        assert!(drop.contains(DROP_MARKER), "{drop:?}");
        assert_eq!(rewritten(&drop, NeutraliserMode::Drop), None);

        let span = rewritten(body, NeutraliserMode::Span).expect("a Span rewrite");
        let found = findings(&span, NeutraliserMode::Span);
        assert!(!found.is_empty(), "{span:?}");
        assert!(found.iter().all(|found| !found.forbidden), "{span:?}");
        assert!(
            found.iter().all(|found| found.class == Class::Code),
            "{span:?}"
        );
        assert_eq!(rewritten(&span, NeutraliserMode::Span), None);
    }
}

#[test]
fn a_sole_reference_ends_with_a_source_line_in_span_mode() {
    for body in [
        "Follows up/stream#5 closely.",
        "Follows up/stream#5 closely.\n",
    ] {
        let span = rewritten(body, NeutraliserMode::Span).expect("a Span rewrite");
        assert!(span.ends_with("\n\nSource: `up/stream#5`\n"), "{span:?}");
        assert_eq!(named(&span), one(UPSTREAM, 5), "{span:?}");
        assert_eq!(named(&span), named(body));

        let drop = rewritten(body, NeutraliserMode::Drop).expect("a Drop rewrite");
        assert!(
            !drop.lines().any(|line| line.contains("Source:")),
            "{drop:?}"
        );
    }
}

#[test]
fn a_sole_reference_of_another_target_gets_no_source_line() {
    let span = rewritten("Follows else/where#5.", NeutraliserMode::Span).expect("a rewrite");
    assert!(!span.contains("Source:"), "{span:?}");
}

#[test]
fn two_references_get_no_source_line() {
    let body = "Follows up/stream#5, and up/stream#6 too.";
    assert!(named(body).is_empty());
    for mode in MODES {
        let out = rewritten(body, mode).expect("a rewrite");
        assert!(!out.contains("Source:"), "{mode:?}: {out:?}");
        assert!(named(&out).is_empty(), "{mode:?}: {out:?}");
    }
}

#[test]
fn a_neutralised_body_needs_no_rewrite() {
    for mode in MODES {
        assert_eq!(rewritten(&format!("Follows {DROP_MARKER}."), mode), None);
        assert_eq!(
            rewritten("Nothing to see, o/r#4 and some/repo#5.", mode),
            None
        );
        assert_eq!(rewritten("", mode), None);
    }
    // A reference in a code span is neutral in Span mode alone.
    assert_eq!(
        rewritten("Follows `up/stream#5`.", NeutraliserMode::Span),
        None
    );
    assert!(rewritten("Follows `up/stream#5`.", NeutraliserMode::Drop).is_some());
}

#[test]
fn no_sources_need_no_rewrite() {
    let none = ProjectSources::new(Vec::new());
    for mode in MODES {
        assert_eq!(
            rewritten_body("Follows up/stream#5.", &locator(LANDING), &none, mode),
            None
        );
    }
}
