//! The routine counters: a request lands in its latency bucket under its operation and outcome,
//! a poll counts one under its source and result, and every label value is a fixed enum's.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_github::observe::{Observed, Operation, Outcome, RateResource, RequestObserver};

use super::{
    Labels, POLLS, PollResult, PollSource, Polls, REQUEST_DURATION, SeriesValue, Totals,
    TotalsObserver,
};

fn request(operation: Operation, outcome: Outcome, elapsed: Duration) -> Observed {
    Observed {
        operation,
        outcome,
        elapsed,
        resource: (outcome == Outcome::RateLimited).then_some(RateResource::Core),
    }
}

fn request_labels(operation: &'static str, outcome: &'static str) -> Labels {
    Labels::new([("operation", operation), ("outcome", outcome)])
}

/// The bucket counts of the latency series under `labels`.
fn counts(totals: &Totals, labels: &Labels) -> Vec<u64> {
    let point = totals
        .points()
        .into_iter()
        .find(|point| point.name == REQUEST_DURATION.name && point.labels == *labels)
        .expect("the series");
    let SeriesValue::Histogram { counts, .. } = point.value else {
        panic!("a histogram");
    };
    counts
}

/// The index of `bound` among the latency bounds.
fn bucket_of(bound: f64) -> usize {
    REQUEST_DURATION
        .bounds
        .iter()
        .position(|one| *one == bound)
        .expect("a bound")
}

#[test]
fn a_request_lands_in_the_bucket_of_its_elapsed_time() {
    let totals = Arc::new(Totals::new());
    let observer = TotalsObserver::new(Arc::clone(&totals));
    observer.observe(&request(
        Operation::Rest,
        Outcome::Success,
        Duration::from_millis(300),
    ));
    observer.observe(&request(
        Operation::Rest,
        Outcome::Success,
        Duration::from_millis(500),
    ));
    let mut expected = vec![0; REQUEST_DURATION.bounds.len() + 1];
    expected[bucket_of(0.5)] = 2;
    assert_eq!(
        counts(&totals, &request_labels("rest", "success")),
        expected
    );
}

#[test]
fn a_request_past_the_last_bound_lands_in_the_overflow() {
    let totals = Arc::new(Totals::new());
    TotalsObserver::new(Arc::clone(&totals)).observe(&request(
        Operation::Graphql,
        Outcome::TransportError,
        Duration::from_secs(45),
    ));
    let counts = counts(&totals, &request_labels("graphql", "transport_error"));
    assert_eq!(counts.last(), Some(&1));
    assert_eq!(counts.iter().sum::<u64>(), 1);
}

#[test]
fn requests_stay_apart_by_operation_and_outcome() {
    let totals = Arc::new(Totals::new());
    let observer = TotalsObserver::new(Arc::clone(&totals));
    let second = Duration::from_secs(1);
    observer.observe(&request(Operation::Rest, Outcome::Success, second));
    observer.observe(&request(Operation::Rest, Outcome::ServerError, second));
    observer.observe(&request(Operation::StatusPage, Outcome::Success, second));
    observer.observe(&request(Operation::Rest, Outcome::Success, second));
    let total = |labels| counts(&totals, &labels).iter().sum::<u64>();
    assert_eq!(total(request_labels("rest", "success")), 2);
    assert_eq!(total(request_labels("rest", "server_error")), 1);
    assert_eq!(total(request_labels("status_page", "success")), 1);
    assert_eq!(totals.points().len(), 3);
}

#[test]
fn a_poll_counts_one_under_its_source_and_result() {
    let totals = Arc::new(Totals::new());
    let polls = Polls::new(Arc::clone(&totals));
    polls.record(PollSource::ProjectProbe, PollResult::Changed);
    polls.record(PollSource::ProjectProbe, PollResult::Changed);
    polls
        .clone()
        .record(PollSource::TrustLoop, PollResult::Failed);
    let value = |source, result| {
        totals
            .points()
            .into_iter()
            .find(|point| {
                point.name == POLLS.name
                    && point.labels == Labels::new([("source", source), ("result", result)])
            })
            .map(|point| point.value)
    };
    assert_eq!(
        value("project_probe", "changed"),
        Some(SeriesValue::Counter(2))
    );
    assert_eq!(value("trust_loop", "failed"), Some(SeriesValue::Counter(1)));
    assert_eq!(value("trust_loop", "changed"), None);
}

#[test]
fn every_label_value_is_a_fixed_enums() {
    let totals = Arc::new(Totals::new());
    let observer = TotalsObserver::new(Arc::clone(&totals));
    let polls = Polls::new(Arc::clone(&totals));
    for operation in Operation::ALL {
        for outcome in Outcome::ALL {
            observer.observe(&request(operation, outcome, Duration::from_millis(20)));
        }
    }
    for source in PollSource::ALL {
        for result in PollResult::ALL {
            polls.record(source, result);
        }
    }
    let operations: Vec<&str> = Operation::ALL.iter().map(|one| one.as_str()).collect();
    let outcomes: Vec<&str> = Outcome::ALL.iter().map(|one| one.as_str()).collect();
    let sources: Vec<&str> = PollSource::ALL.iter().map(|one| one.as_str()).collect();
    let results: Vec<&str> = PollResult::ALL.iter().map(|one| one.as_str()).collect();
    for values in [&operations, &outcomes, &sources, &results] {
        let distinct: BTreeSet<&str> = values.iter().copied().collect();
        assert_eq!(distinct.len(), values.len(), "{values:?}");
    }
    let points = totals.points();
    assert_eq!(
        points.len(),
        operations.len() * outcomes.len() + sources.len() * results.len()
    );
    for point in points {
        for (key, value) in point.labels.iter() {
            let allowed = match (point.name, key) {
                (name, "operation") if name == REQUEST_DURATION.name => &operations,
                (name, "outcome") if name == REQUEST_DURATION.name => &outcomes,
                (name, "source") if name == POLLS.name => &sources,
                (name, "result") if name == POLLS.name => &results,
                other => panic!("an unexpected label {other:?}"),
            };
            assert!(allowed.contains(&value), "{key}={value}");
        }
    }
}
