//! The plane-fact builder: the provenance, source and item key of the facts it makes, the issue
//! number the caller gives against the job's own, and the facts it refuses.

use std::time::SystemTime;

use mintswarm_domain::facts::catalogue::{Provenance, ProvenanceKind, ProvenanceSource};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item, LogFact, kinds};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{
    IssueNumber, JobId, LeaseEpoch, MappingName, ProjectId, TrackerKey, WorkItemId,
};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Job, JobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus};
use mintswarm_proto::otlp::{self, Origin};
use serde_json::json;

use super::plane::{
    PLANE_SERVICE_NAME, PlaneFactError, one_shot_origin, plane_fact, plane_item,
    plane_item_for_job, plane_origin,
};

/// The time every fact of the tests carries, in Unix nanoseconds.
const TIME: u64 = 1_767_000_000_000_000_000;

/// The tracker `o/r` on GitHub.
fn tracker(locator: &str) -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new("main").expect("a tracker key"),
        kind: Host::Github,
        locator: locator.to_owned(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Tracking,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: None,
    }
}

/// A job of `scope`.
fn job(scope: JobScope) -> Job {
    let at = SystemTime::UNIX_EPOCH;
    Job {
        id: JobId("11".to_owned()),
        scope,
        kind: Kind::Job(JobKind::Evaluate),
        executor: Executor::Plane,
        status: JobStatus::Open,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        not_before: at,
        open_since: at,
        created_at: at,
        attempts: 0,
        gate_rounds: 0,
        coalesce_key: None,
        rerun: false,
        assigned_runner: None,
        assigned_at: None,
        last_executor: None,
        lease: None,
        lease_epoch: LeaseEpoch(0),
        refused_at: None,
    }
}

/// A service job of project `p` and issue `number`.
fn service_job(number: u64) -> Job {
    job(JobScope::Service(ServiceScope {
        project: ProjectId("p".to_owned()),
        issue: Some(IssueNumber(number)),
    }))
}

fn origin() -> Origin {
    plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host")
}

/// A `state_changed` fact about `item` with `provenance`.
fn state_changed(item: Item, provenance: Provenance) -> Fact {
    Fact::StateChanged(LogFact {
        item,
        time: TIME,
        concerns: None,
        attributes: kinds::StateChanged {
            provenance,
            from: "ready".to_owned(),
            to: "implementing".to_owned(),
            cause: None,
            delivery: None,
        },
    })
}

/// The decoded fact of the plane fact about `item`.
fn built(item: Item) -> Fact {
    let export = plane_fact(&origin(), item, state_changed).expect("a plane fact");
    otlp::decode(&export).expect("the plane fact decodes")
}

fn assert_plane(fact: &Fact, key: &str) {
    assert_eq!(fact.provenance().kind, ProvenanceKind::Live);
    assert_eq!(fact.provenance().source, ProvenanceSource::Plane);
    assert_eq!(fact.item().key().to_string(), key);
}

#[test]
fn a_job_without_an_issue_given_names_its_own_number() {
    let item = plane_item_for_job(
        &tracker("o/r"),
        &service_job(3),
        None,
        IssueType::Implementation,
        vec!["core".to_owned()],
    )
    .expect("an item");
    let fact = built(item);
    assert_plane(&fact, "github.com/o/r#3");
    assert_eq!(fact.item().components(), ["core".to_owned()]);
}

#[test]
fn an_issue_given_names_that_issue_not_the_jobs() {
    let item = plane_item_for_job(
        &tracker("o/r"),
        &service_job(3),
        Some(IssueNumber(7)),
        IssueType::Implementation,
        Vec::new(),
    )
    .expect("an item");
    assert_plane(&built(item), "github.com/o/r#7");
}

#[test]
fn an_item_job_with_no_issue_given_has_no_issue() {
    let item_job = job(JobScope::Item(WorkItemId("9".to_owned())));
    let item = plane_item_for_job(
        &tracker("o/r"),
        &item_job,
        None,
        IssueType::Implementation,
        Vec::new(),
    );
    assert!(matches!(item, Err(PlaneFactError::NoIssue)), "{item:?}");
}

#[test]
fn an_item_needs_no_job() {
    let item =
        plane_item(&tracker("o/r"), IssueNumber(5), IssueType::Plan, Vec::new()).expect("an item");
    assert_plane(&built(item), "github.com/o/r#5");
}

#[test]
fn the_origin_is_the_planes() {
    let origin = origin();
    assert_eq!(origin.service_name, PLANE_SERVICE_NAME);
    assert_eq!(origin.host_name, "plane-host");
}

#[test]
fn each_one_shot_origin_is_a_writer_instance_of_its_own() {
    let first = one_shot_origin("tool-host");
    let second = one_shot_origin("tool-host");
    let plane = origin();
    for made in [&first, &second] {
        assert_eq!(made.service_name, plane.service_name);
        assert_eq!(made.service_version, plane.service_version);
        assert_eq!(made.host_name, "tool-host");
        let id = uuid::Uuid::parse_str(&made.instance_id).expect("a UUID");
        assert_eq!(id.get_version_num(), 7, "{id}");
    }
    assert_ne!(first.instance_id, second.instance_id);
}

#[test]
fn a_fact_with_another_provenance_is_refused() {
    let item =
        plane_item(&tracker("o/r"), IssueNumber(5), IssueType::Plan, Vec::new()).expect("an item");
    let refused = plane_fact(&origin(), item, |item, _| {
        state_changed(
            item,
            Provenance {
                kind: ProvenanceKind::Live,
                source: ProvenanceSource::Tool,
                gaps: None,
            },
        )
    });
    assert!(
        matches!(refused, Err(PlaneFactError::Provenance)),
        "{refused:?}"
    );
}

#[test]
fn a_plane_fact_may_carry_gaps() {
    let item =
        plane_item(&tracker("o/r"), IssueNumber(5), IssueType::Plan, Vec::new()).expect("an item");
    let gaps = vec!["request_unrecorded".to_owned()];
    let export = plane_fact(&origin(), item, |item, provenance| {
        state_changed(
            item,
            Provenance {
                gaps: Some(gaps.clone()),
                ..provenance
            },
        )
    })
    .expect("a plane fact with gaps");
    let fact = otlp::decode(&export).expect("the plane fact decodes");
    assert_plane(&fact, "github.com/o/r#5");
    assert_eq!(fact.provenance().gaps, Some(gaps));
}

#[test]
fn a_fact_about_another_item_is_refused() {
    let item =
        plane_item(&tracker("o/r"), IssueNumber(5), IssueType::Plan, Vec::new()).expect("an item");
    let other = Item::new(
        ItemKey::new("github.com", "o", "r", 6).expect("a key"),
        IssueType::Plan,
        Vec::new(),
    );
    let refused = plane_fact(&origin(), item, |_, provenance| {
        state_changed(other, provenance)
    });
    assert!(matches!(refused, Err(PlaneFactError::Item)), "{refused:?}");
}

#[test]
fn a_locator_without_one_slash_is_refused() {
    for locator in ["or", "o/r/x"] {
        let item = plane_item(
            &tracker(locator),
            IssueNumber(5),
            IssueType::Plan,
            Vec::new(),
        );
        assert!(
            matches!(item, Err(PlaneFactError::Locator(_))),
            "{locator}: {item:?}"
        );
    }
}
