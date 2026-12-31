//! The item-less counts: every label value is a fixed enum's, an outcome's class is its failure
//! fact's, and the observer counts a rate limit inside the item-less scope only.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_github::observe::{Observed, Operation, Outcome, RateResource, RequestObserver};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::{InteractionKind, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use super::{
    Labels, OPERATIONAL, Operational, OperationalClass, OperationalKind, OperationalSource,
    SeriesValue, Totals, TotalsObserver, itemless, itemless_source,
};
use crate::executor::facts::error_class;

/// Whether `value` is lower-case snake case: lower-case letters and digits, joined by single
/// underscores.
fn snake_case(value: &str) -> bool {
    !value.is_empty()
        && value.split('_').all(|word| {
            !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// Asserts that `values` are distinct and all snake case.
fn fixed(values: &[&'static str]) {
    let distinct: BTreeSet<_> = values.iter().collect();
    assert_eq!(distinct.len(), values.len(), "{values:?}");
    for value in values {
        assert!(snake_case(value), "{value}");
    }
}

/// The operational series of `totals`, by labels, with their values.
fn operational(totals: &Totals) -> Vec<(Labels, u64)> {
    totals
        .points()
        .into_iter()
        .filter(|point| point.name == OPERATIONAL.name)
        .map(|point| {
            let SeriesValue::Counter(value) = point.value else {
                panic!("a counter");
            };
            (point.labels, value)
        })
        .collect()
}

fn rate_limited(resource: Option<RateResource>) -> Observed {
    Observed {
        operation: Operation::Rest,
        outcome: Outcome::RateLimited,
        elapsed: Duration::from_millis(10),
        resource,
    }
}

#[test]
fn every_enum_has_distinct_snake_case_values() {
    fixed(&OperationalKind::ALL.map(OperationalKind::as_str));
    fixed(&OperationalClass::ALL.map(OperationalClass::as_str));
    fixed(&OperationalSource::ALL.map(OperationalSource::as_str));
}

#[test]
fn an_outcomes_class_is_its_error_facts_class() {
    for outcome in [
        AttemptOutcomeKind::Unspecified,
        AttemptOutcomeKind::Succeeded,
        AttemptOutcomeKind::Failed,
        AttemptOutcomeKind::TimedOut,
        AttemptOutcomeKind::Stalled,
        AttemptOutcomeKind::Cancelled,
        AttemptOutcomeKind::Throttled,
        AttemptOutcomeKind::InvalidOutput,
        AttemptOutcomeKind::ModelUnavailable,
        AttemptOutcomeKind::Lost,
    ] {
        assert_eq!(
            OperationalClass::of_outcome(outcome).as_str(),
            error_class(outcome),
            "{outcome:?}"
        );
    }
}

#[test]
fn a_resources_class_is_its_name_and_an_unlisted_read_is_other() {
    for resource in RateResource::ALL {
        assert_eq!(
            OperationalClass::of_resource(resource).as_str(),
            resource.as_str()
        );
    }
    for class in [
        "read_rate_limited",
        "read_transport",
        "token_exhausted",
        "token_server_error",
    ] {
        assert_eq!(OperationalClass::of_read(class).as_str(), class);
    }
    assert_eq!(
        OperationalClass::of_read("read_unexpected"),
        OperationalClass::Other
    );
}

#[test]
fn every_label_the_recorder_writes_is_a_fixed_value() {
    let totals = Arc::new(Totals::new());
    let recorder = Operational::new(Arc::clone(&totals));
    for source in OperationalSource::ALL {
        recorder.dispatch(source);
        for class in OperationalClass::ALL {
            recorder.error(source, class);
            recorder.retry(source, class);
            recorder.rate_limited(source, class);
        }
    }
    let kinds: BTreeSet<_> = OperationalKind::ALL.map(OperationalKind::as_str).into();
    let classes: BTreeSet<_> = OperationalClass::ALL.map(OperationalClass::as_str).into();
    let sources: BTreeSet<_> = OperationalSource::ALL.map(OperationalSource::as_str).into();
    let series = operational(&totals);
    assert_eq!(
        series.len(),
        OperationalSource::ALL.len() * (1 + 3 * OperationalClass::ALL.len())
    );
    for (labels, value) in series {
        assert_eq!(value, 1);
        for (key, label) in labels.iter() {
            let allowed = match key {
                "kind" => &kinds,
                "class" => &classes,
                "source" => &sources,
                other => panic!("an unexpected label {other}"),
            };
            assert!(allowed.contains(label), "{key}={label}");
        }
    }
}

#[test]
fn a_dispatch_carries_no_class() {
    let totals = Arc::new(Totals::new());
    Operational::new(Arc::clone(&totals)).dispatch(OperationalSource::Sweep);
    assert_eq!(
        operational(&totals),
        vec![(Labels::new([("kind", "dispatch"), ("source", "sweep")]), 1)]
    );
}

#[tokio::test]
async fn the_scope_holds_its_source_and_none_outside() {
    assert_eq!(itemless_source(), None);
    let inside = itemless(OperationalSource::TrustLoop, async { itemless_source() }).await;
    assert_eq!(inside, Some(OperationalSource::TrustLoop));
    let nested = itemless(OperationalSource::Sweep, async {
        itemless(OperationalSource::ProjectProbe, async { itemless_source() }).await
    })
    .await;
    assert_eq!(nested, Some(OperationalSource::ProjectProbe));
    assert_eq!(itemless_source(), None);
}

#[tokio::test]
async fn a_rate_limit_inside_the_scope_counts_under_its_resource_and_source() {
    let totals = Arc::new(Totals::new());
    let observer = TotalsObserver::new(Arc::clone(&totals));
    itemless(OperationalSource::Sweep, async {
        observer.observe(&rate_limited(Some(RateResource::Search)));
        observer.observe(&rate_limited(Some(RateResource::Search)));
    })
    .await;
    assert_eq!(
        operational(&totals),
        vec![(
            Labels::new([
                ("kind", "rate_limited"),
                ("class", "search"),
                ("source", "sweep")
            ]),
            2
        )]
    );
}

#[tokio::test]
async fn a_rate_limit_outside_the_scope_or_with_no_resource_counts_nothing() {
    let totals = Arc::new(Totals::new());
    let observer = TotalsObserver::new(Arc::clone(&totals));
    observer.observe(&rate_limited(Some(RateResource::Core)));
    itemless(OperationalSource::ProjectProbe, async {
        observer.observe(&rate_limited(None));
        observer.observe(&Observed {
            operation: Operation::Rest,
            outcome: Outcome::ServerError,
            elapsed: Duration::from_millis(10),
            resource: None,
        });
    })
    .await;
    assert_eq!(operational(&totals), vec![]);
    // The latency of each attempt is still recorded.
    assert_eq!(totals.points().len(), 2);
}

#[test]
fn a_job_kind_has_a_source_exactly_when_it_may_lack_a_work_item() {
    let jobs: Vec<JobKind> = (0..=i32::from(u8::MAX))
        .filter_map(|number| JobKind::try_from(number).ok())
        .collect();
    assert!(
        jobs.iter()
            .filter(|kind| Kind::Job(**kind).may_lack_work_item())
            .count()
            >= 12,
        "{jobs:?}"
    );
    for kind in jobs {
        assert_eq!(
            OperationalSource::of_kind(Kind::Job(kind)).is_some(),
            Kind::Job(kind).may_lack_work_item(),
            "{kind:?}"
        );
    }
    let interactions: Vec<InteractionKind> = (0..=i32::from(u8::MAX))
        .filter_map(|number| InteractionKind::try_from(number).ok())
        .collect();
    assert!(interactions.len() > 1, "{interactions:?}");
    for kind in interactions {
        assert_eq!(
            OperationalSource::of_kind(Kind::Interaction(kind)),
            None,
            "{kind:?}"
        );
    }
}
