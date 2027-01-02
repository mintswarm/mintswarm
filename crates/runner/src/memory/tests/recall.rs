//! Recall's ranking, without git: scope filters, the order by distinct matching words then path,
//! and the limit.

use mintswarm_domain::memory::Scope;

use super::{memory, stored};
use crate::memory::recall::{rank, words};
use crate::memory::store::StoredMemory;

/// The paths of `ranked`, in order.
fn paths(ranked: &[&StoredMemory]) -> Vec<String> {
    ranked.iter().map(|stored| stored.path.clone()).collect()
}

/// A project, a stage and a component memory, each matching `word`.
fn scoped() -> Vec<StoredMemory> {
    vec![
        stored("memories/project/a.md", memory("A", Scope::Project, "word")),
        stored(
            "memories/stage/plan/b.md",
            memory("B", Scope::Stage("plan".to_owned()), "word"),
        ),
        stored(
            "memories/component/runner/c.md",
            memory("C", Scope::Component("runner".to_owned()), "word"),
        ),
    ]
}

#[test]
fn words_split_on_non_alphanumerics_and_lower_case() {
    let found = words("Run the RUNNER's tests: ТЕСТЫ, nextest-2!");
    let expected: Vec<&str> = vec![
        "2",
        "nextest",
        "run",
        "runner",
        "s",
        "tests",
        "the",
        "тесты",
    ];
    assert_eq!(
        found.iter().map(String::as_str).collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn rank_filters_by_scope() {
    let memories = scoped();
    let only_stage = rank(&memories, "word", &[Scope::Stage("plan".to_owned())], 10);
    assert_eq!(paths(&only_stage), ["memories/stage/plan/b.md"]);
    let two = rank(
        &memories,
        "word",
        &[Scope::Project, Scope::Component("runner".to_owned())],
        10,
    );
    assert_eq!(
        paths(&two),
        ["memories/component/runner/c.md", "memories/project/a.md"]
    );
    let other = rank(
        &memories,
        "word",
        &[Scope::Component("plane".to_owned())],
        10,
    );
    assert!(other.is_empty());
    let all = rank(&memories, "word", &[], 10);
    assert_eq!(all.len(), 3);
}

#[test]
fn rank_orders_by_distinct_matching_words_then_path() {
    let mut both = memory("Nextest", Scope::Project, "Запускать ТЕСТЫ");
    both.applies_when = Some("a stage runs the tests".to_owned());
    let memories = vec![
        stored(
            "memories/project/repeat.md",
            memory("nextest", Scope::Project, "nextest nextest NEXTEST"),
        ),
        stored("memories/project/both.md", both),
        stored(
            "memories/project/none.md",
            memory("Unrelated", Scope::Project, "nothing here"),
        ),
        stored(
            "memories/project/also.md",
            memory("Other", Scope::Project, "uses nextest"),
        ),
    ];
    let ranked = rank(&memories, "nextest тесты", &[], 10);
    assert_eq!(
        paths(&ranked),
        [
            "memories/project/both.md",
            "memories/project/also.md",
            "memories/project/repeat.md",
        ]
    );
}

#[test]
fn rank_keeps_at_most_limit() {
    let memories = scoped();
    assert_eq!(rank(&memories, "word", &[], 2).len(), 2);
    assert_eq!(rank(&memories, "word", &[], 1).len(), 1);
    assert!(rank(&memories, "word", &[], 0).is_empty());
    assert_eq!(rank(&memories, "word", &[], 100).len(), 3);
}

#[test]
fn nfd_and_nfc_forms_of_a_word_match() {
    // `й` and `ё` as one code point each, and as a base letter and a combining mark.
    let nfc = "Чайник ёлки";
    let nfd = "Чаи\u{306}ник е\u{308}лки";
    assert_ne!(nfc, nfd);
    assert_eq!(words(nfd), words(nfc));
    let expected: Vec<&str> = vec!["чайник", "ёлки"];
    assert_eq!(
        words(nfd).iter().map(String::as_str).collect::<Vec<_>>(),
        expected
    );
    let memories = vec![stored(
        "memories/project/kettle.md",
        memory("Kettle", Scope::Project, nfd),
    )];
    assert_eq!(rank(&memories, nfc, &[], 10).len(), 1);
    let ranked = rank(&memories, "ЧАЙНИК ЁЛКИ", &[], 10);
    assert_eq!(paths(&ranked), ["memories/project/kettle.md"]);
}
