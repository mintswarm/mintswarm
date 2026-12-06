//! The relation stop rule: which relations stop, when a question names an item, and the findings
//! of a related list.

use mintswarm_domain::{RelatedItem, Relation};
use mintswarm_rules::related::{is_stop, names_item, unquestioned};

fn row(item: &str, relation: Relation) -> RelatedItem {
    RelatedItem {
        item: item.to_owned(),
        relation,
        evidence: "Both ask for it.".to_owned(),
    }
}

#[test]
fn only_duplicate_and_contradicts_stop() {
    for relation in Relation::ALL {
        assert_eq!(
            is_stop(relation),
            matches!(relation, Relation::Duplicate | Relation::Contradicts),
            "{}",
            relation.as_str()
        );
    }
}

#[test]
fn the_item_is_named_exactly() {
    for question in [
        "Is #12 the same change?",
        "#12",
        "Close it as a duplicate of #12.",
        "Does this replace (#12)?",
        "See #12, then decide",
        "Keep #12-like work apart from #12?",
    ] {
        assert!(names_item(question, "#12"), "{question}");
    }
    for question in [
        "Is #123 the same change?",
        "Is #12x the same change?",
        "Is #12_a the same change?",
        "Is owner/repo#12 the same change?",
        "Is repo-#12 the same change?",
        "Is a.#12 the same change?",
        "Is a#12 the same change?",
        "No item here.",
    ] {
        assert!(!names_item(question, "#12"), "{question}");
    }
}

#[test]
fn a_cross_repository_item_is_named_whole() {
    assert!(names_item(
        "Is owner/repo#7 the same change?",
        "owner/repo#7"
    ));
    assert!(!names_item(
        "Is other/owner/repo#7 the same change?",
        "owner/repo#7"
    ));
    assert!(!names_item(
        "Is owner/repo#77 the same change?",
        "owner/repo#7"
    ));
    assert!(!names_item("Is #7 the same change?", "owner/repo#7"));
}

#[test]
fn an_empty_item_is_never_named() {
    assert!(!names_item("Anything at all?", ""));
    assert!(!names_item("", ""));
    assert_eq!(
        unquestioned(&[row("", Relation::Duplicate)], &["Anything at all?"]),
        vec!["duplicate : no must_decide question names it".to_owned()]
    );
}

#[test]
fn a_later_occurrence_can_name_the_item() {
    assert!(names_item("#123 or #12?", "#12"));
}

#[test]
fn each_unquestioned_stop_row_is_one_finding_in_order() {
    let rows = [
        row("#3", Relation::Overlaps),
        row("#12", Relation::Duplicate),
        row("owner/repo#4", Relation::Contradicts),
        row("#5", Relation::DependsOn),
        row("#6", Relation::Contradicts),
    ];
    assert_eq!(
        unquestioned(&rows, &["Is #6 still wanted?", "Is #123 the same?"]),
        vec![
            "duplicate #12: no must_decide question names it".to_owned(),
            "contradicts owner/repo#4: no must_decide question names it".to_owned(),
        ]
    );
}

#[test]
fn rows_that_do_not_stop_or_an_empty_list_give_nothing() {
    let rows = [
        row("#3", Relation::Overlaps),
        row("#5", Relation::DependsOn),
        row("#7", Relation::Blocks),
        row("#8", Relation::Supersedes),
    ];
    assert!(unquestioned(&rows, &[]).is_empty());
    assert!(unquestioned(&[], &[]).is_empty());
}

#[test]
fn only_the_questions_given_count() {
    // The caller passes the must_decide questions only; a recommended or assumption question
    // naming the item is simply not among them.
    let rows = [row("#12", Relation::Duplicate)];
    assert_eq!(
        unquestioned(&rows, &[]),
        vec!["duplicate #12: no must_decide question names it".to_owned()]
    );
    assert!(unquestioned(&rows, &["Is #12 the same change?"]).is_empty());
}

#[test]
fn the_item_is_written_on_one_line() {
    let rows = [row("#12\n  x", Relation::Duplicate)];
    assert_eq!(
        unquestioned(&rows, &[]),
        vec!["duplicate #12 x: no must_decide question names it".to_owned()]
    );
}
