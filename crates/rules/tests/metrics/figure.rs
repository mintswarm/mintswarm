//! `metrics::Figure`: optional parts, the q3 sum over an optional key, coverage and newest.

use mintswarm_rules::metrics::figure::{MISSING_KEY, NEVER_RECORDED};
use mintswarm_rules::metrics::{Contribution, Figure, Shape};

use super::support::{as_provenance, at, fact, stage_run};

#[test]
fn never_recorded_is_unknown_with_its_gap() {
    let figure = Figure::never_recorded();
    assert_eq!(
        (figure.value, figure.numerator, figure.denominator),
        (None, None, None)
    );
    assert_eq!(figure.coverage.gaps[NEVER_RECORDED], 1);
    assert_eq!(figure.coverage.reconstructed_share(), None);
    assert_eq!(figure.newest, None);
}

#[test]
fn a_missing_key_leaves_the_sum_unknown() {
    let a = fact(stage_run(1, "review", "a", "2026-12-02T10:00:00Z"));
    let b = fact(stage_run(1, "review", "b", "2026-12-03T10:00:00Z"));
    let known = Contribution::one(&a, Ok(2.0));
    let missing = Contribution::one(&b, Err(MISSING_KEY));
    let partial = Figure::of(Shape::Amount, &[&known, &missing]);
    assert_eq!(partial.value, None);
    assert_eq!(partial.numerator, None);
    assert_eq!(partial.denominator, Some(2.0));
    assert_eq!(partial.coverage.gaps[MISSING_KEY], 1);
    let whole = Figure::of(Shape::Amount, &[&known]);
    assert_eq!((whole.value, whole.numerator), (Some(2.0), Some(2.0)));
    let none = Figure::of(Shape::Amount, &[]);
    assert_eq!(none.value, Some(0.0));
}

#[test]
fn a_ratio_without_a_denominator_is_unknown() {
    let a = fact(stage_run(1, "review", "a", "2026-12-02T10:00:00Z"));
    let one = Contribution::one(&a, Ok(1.0));
    let zero = Contribution::one(&a, Ok(0.0));
    assert_eq!(Figure::of(Shape::Ratio, &[&one, &zero]).value, Some(0.5));
    let empty = Figure::of(Shape::Ratio, &[]);
    assert_eq!(empty.value, None);
    assert_eq!(empty.denominator, Some(0.0));
}

#[test]
fn coverage_counts_reconstructed_facts_and_their_gaps_and_the_newest() {
    let live = fact(stage_run(1, "review", "a", "2026-12-02T10:00:00Z"));
    let rebuilt = fact(as_provenance(
        stage_run(1, "review", "b", "2026-12-05T10:00:00Z"),
        "reconstructed",
        &["start_unrecorded", "trigger_unknown"],
    ));
    let also = fact(as_provenance(
        stage_run(1, "review", "c", "2026-12-04T10:00:00Z"),
        "reconstructed",
        &["start_unrecorded"],
    ));
    let first = Contribution::one(&live, Ok(1.0));
    let second = Contribution {
        also: vec![&also],
        ..Contribution::one(&rebuilt, Ok(1.0))
    };
    let figure = Figure::of(Shape::Amount, &[&first, &second]);
    assert_eq!(figure.coverage.facts, 3);
    assert_eq!(figure.coverage.reconstructed, 2);
    assert_eq!(figure.coverage.reconstructed_share(), Some(2.0 / 3.0));
    assert_eq!(figure.coverage.gaps["start_unrecorded"], 2);
    assert_eq!(figure.coverage.gaps["trigger_unknown"], 1);
    assert_eq!(figure.newest, Some(at("2026-12-05T10:00:00Z")));
}
