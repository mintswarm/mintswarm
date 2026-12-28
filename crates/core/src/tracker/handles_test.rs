//! The handle registry: `tracking` refuses a source key and gives a tracking key's handle, and
//! the executor refuses a job that meets the refusal under the never-retry class.

use std::sync::Arc;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{MappingName, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::queue::RetryClass;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use super::handles::{TrackerHandles, TrackingError};
use crate::executor::tracking_failure;

fn key(text: &str) -> TrackerKey {
    TrackerKey::new(text).expect("a tracker key")
}

fn tracker(name: &str, locator: &str, role: TrackerRole) -> Tracker {
    Tracker {
        tracker_key: key(name),
        kind: Host::Github,
        locator: locator.to_owned(),
        field_account: None,
        installation_id: None,
        role,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: match role {
            TrackerRole::Source => Some(key("own")),
            TrackerRole::Tracking => None,
        },
    }
}

/// The record's trackers: `own` tracking on `octo/widgets`, `upstream` a source on
/// `up/widgets`, each with a handle named after its key.
fn registry() -> TrackerHandles<String> {
    let trackers = [
        tracker("own", "octo/widgets", TrackerRole::Tracking),
        tracker("upstream", "up/widgets", TrackerRole::Source),
    ];
    TrackerHandles::from_trackers(&trackers, |tracker| {
        Some(Arc::new(tracker.tracker_key.as_str().to_owned()))
    })
}

fn refused_key(error: TrackingError) -> TrackerKey {
    match error {
        TrackingError::Refused(refused) => {
            assert!(
                refused.to_string().contains(refused.key().as_str()),
                "the message names the key: {refused}"
            );
            refused.key().clone()
        }
        TrackingError::Unknown(key) => panic!("expected a refusal, got unknown {key}"),
    }
}

#[test]
fn tracking_refuses_a_source_key_with_a_handle() {
    let error = registry()
        .tracking(&key("upstream"))
        .expect_err("a source is refused");
    assert_eq!(refused_key(error), key("upstream"));
}

#[test]
fn tracking_refuses_a_source_key_without_a_handle() {
    let trackers = [
        tracker("own", "octo/widgets", TrackerRole::Tracking),
        tracker("upstream", "up/widgets", TrackerRole::Source),
    ];
    let built = TrackerHandles::<String>::from_trackers(&trackers, |_| None);
    let error = built
        .tracking(&key("upstream"))
        .expect_err("a source is refused");
    assert_eq!(refused_key(error), key("upstream"));
    let bare = TrackerHandles::<String>::new([(key("upstream"), TrackerRole::Source, None)]);
    let error = bare
        .tracking(&key("upstream"))
        .expect_err("a source is refused");
    assert_eq!(refused_key(error), key("upstream"));
}

#[test]
fn tracking_gives_the_registered_handle_of_a_tracking_key() {
    let handle = Arc::new("own".to_owned());
    let given = TrackerHandles::new([
        (key("own"), TrackerRole::Tracking, Some(Arc::clone(&handle))),
        (
            key("upstream"),
            TrackerRole::Source,
            Some(Arc::new("upstream".to_owned())),
        ),
    ]);
    let got = given.tracking(&key("own")).expect("a tracking handle");
    assert!(Arc::ptr_eq(&got, &handle));
    let built = registry().tracking(&key("own")).expect("a tracking handle");
    assert_eq!(built.as_str(), "own");
}

#[test]
fn tracking_does_not_know_a_missing_key_or_a_tracking_key_without_a_handle() {
    assert_eq!(
        registry()
            .tracking(&key("other"))
            .expect_err("not in the record"),
        TrackingError::Unknown(key("other"))
    );
    let bare = TrackerHandles::<String>::new([(key("own"), TrackerRole::Tracking, None)]);
    assert_eq!(
        bare.tracking(&key("own")).expect_err("no handle"),
        TrackingError::Unknown(key("own"))
    );
}

#[test]
fn source_gives_a_read_handle_for_either_role_and_none_without_one() {
    let registry = registry();
    assert!(registry.source(&key("own")).is_some());
    assert!(registry.source(&key("upstream")).is_some());
    assert!(registry.source(&key("other")).is_none());
    let bare = TrackerHandles::<String>::new([(key("upstream"), TrackerRole::Source, None)]);
    assert!(bare.source(&key("upstream")).is_none());
}

#[test]
fn key_for_matches_a_locator_ignoring_case() {
    let registry = registry();
    assert_eq!(
        registry.key_for(Host::Github, "Up/Widgets"),
        Some(&key("upstream"))
    );
    assert_eq!(
        registry.key_for(Host::Github, "octo/widgets"),
        Some(&key("own"))
    );
    assert_eq!(registry.key_for(Host::Github, "octo/gadgets"), None);
}

#[test]
fn a_refusal_fails_the_attempt_under_the_never_retry_class() {
    let refused = registry()
        .tracking(&key("upstream"))
        .expect_err("a source is refused");
    let failure = tracking_failure(&refused);
    assert_eq!(failure.class, RetryClass::Never);
    assert_eq!(failure.outcome, AttemptOutcomeKind::Failed);
}

#[test]
fn an_unknown_key_fails_the_attempt_as_retryable() {
    let failure = tracking_failure(&TrackingError::Unknown(key("other")));
    assert_eq!(failure.class, RetryClass::Retryable);
}
