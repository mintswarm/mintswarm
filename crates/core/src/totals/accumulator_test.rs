//! The accumulator: counters add up, histograms place values in their buckets and keep the
//! exact sum, labels are one series in any order, a copy leaves the series as they were, and
//! each accumulator draws its own UUIDv7.

use uuid::Version;

use super::{Counter, Histogram, Labels, Point, SeriesValue, Totals};

static POLLS: Counter = Counter { name: "polls" };
static LATENCY: Histogram = Histogram {
    name: "latency",
    bounds: &[0.1, 1.0, 10.0],
};

fn value(totals: &Totals, name: &str, labels: &Labels) -> SeriesValue {
    totals
        .points()
        .into_iter()
        .find(|point| point.name == name && point.labels == *labels)
        .expect("the series")
        .value
}

#[test]
fn a_counter_adds_up() {
    let totals = Totals::new();
    let labels = Labels::new([("result", "ok")]);
    totals.add(&POLLS, labels.clone(), 3);
    totals.add(&POLLS, labels.clone(), 2);
    assert_eq!(value(&totals, "polls", &labels), SeriesValue::Counter(5));
}

#[test]
fn a_counter_saturates() {
    let totals = Totals::new();
    totals.add(&POLLS, Labels::default(), u64::MAX);
    totals.add(&POLLS, Labels::default(), 1);
    assert_eq!(
        value(&totals, "polls", &Labels::default()),
        SeriesValue::Counter(u64::MAX)
    );
}

#[test]
fn a_value_on_a_bound_lands_in_its_bucket_and_one_above_the_last_in_the_overflow() {
    let totals = Totals::new();
    for observed in [0.1, 1.0, 10.0, 10.5, 0.05] {
        totals.observe(&LATENCY, Labels::default(), observed);
    }
    let SeriesValue::Histogram { bounds, counts, .. } =
        value(&totals, "latency", &Labels::default())
    else {
        panic!("a histogram");
    };
    assert!(std::ptr::eq(bounds, LATENCY.bounds));
    assert_eq!(counts, vec![2, 1, 1, 1]);
}

#[test]
fn the_sum_is_the_exact_sum_observed() {
    let totals = Totals::new();
    let observed = [0.25, 3.5, 12.0];
    for one in observed {
        totals.observe(&LATENCY, Labels::default(), one);
    }
    let SeriesValue::Histogram { sum, .. } = value(&totals, "latency", &Labels::default()) else {
        panic!("a histogram");
    };
    assert_eq!(sum.to_bits(), observed.iter().sum::<f64>().to_bits());
}

#[test]
fn a_value_that_is_not_finite_is_dropped() {
    let totals = Totals::new();
    totals.observe(&LATENCY, Labels::default(), f64::NAN);
    totals.observe(&LATENCY, Labels::default(), f64::INFINITY);
    assert!(totals.points().is_empty());
}

#[test]
fn labels_in_any_order_are_one_series() {
    let totals = Totals::new();
    totals.add(&POLLS, Labels::new([("a", "1"), ("b", "2")]), 1);
    totals.add(&POLLS, Labels::new([("b", "2"), ("a", "1")]), 1);
    let points = totals.points();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].value, SeriesValue::Counter(2));
}

#[test]
fn points_leave_the_accumulator_as_it_was() {
    let totals = Totals::new();
    totals.add(&POLLS, Labels::default(), 4);
    totals.observe(&LATENCY, Labels::default(), 2.0);
    let first: Vec<Point> = totals.points();
    let second = totals.points();
    assert_eq!(first, second);
    assert_eq!(first.len(), 2);
}

#[test]
fn each_accumulator_draws_its_own_uuid_v7() {
    let first = Totals::new();
    let second = Totals::new();
    assert_ne!(first.id(), second.id());
    assert_eq!(first.id().get_version(), Some(Version::SortRand));
    assert_eq!(second.id().get_version(), Some(Version::SortRand));
}
