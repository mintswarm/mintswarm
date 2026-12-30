//! The executor's failure facts: what [`failure_facts`] builds from a failure and the queue's
//! [`FailedAttempt`], and which items [`DagItems`] names.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, SystemTime};

use mintswarm_config::{Trust, TrustPermission};
use mintswarm_domain::facts::{Fact, Item};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, JobId, LeaseEpoch, ProjectId, RevId};
use mintswarm_domain::item_dag::{Edge, EdgeKind, NodeKind, RowWrite};
use mintswarm_domain::queue::{RetryClass, RetryDecision};
use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{AttemptFailure, Job, JobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus};
use mintswarm_proto::otlp::{self, Export, Origin};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::facts::{DagItems, FactItems, error_class, failure_facts};
use crate::facts::plane::{plane_item_at, plane_origin};
use crate::item_dag::{ItemDag, ItemWrite, LockedItems, MemoryItemDag, TrackedItems};
use crate::probe::ProbeVerdict;
use crate::queue::FailedAttempt;
use crate::testing::item_dag::{PROJECT, full_row, key, project_view};
use crate::watch::{AdmissionSettings, ComponentLabels, ProjectActions, ProjectAdmission};

/// [`at`] in Unix nanoseconds.
const AT_NANOS: u64 = 1_767_000_000_000_000_000;

/// The failing transaction's clock in every test.
fn at() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_nanos(AT_NANOS)
}

fn origin() -> Origin {
    plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host")
}

/// The item of issue 1 in `o/r`, an implementation of the component `core`.
fn item() -> Item {
    plane_item_at(
        Host::Github,
        "o/r",
        IssueNumber(1),
        IssueType::Implementation,
        vec!["core".to_owned()],
    )
    .expect("an item")
}

fn attempt(decision: RetryDecision, attempt: u32) -> FailedAttempt {
    FailedAttempt {
        decision,
        attempt,
        at: at(),
    }
}

fn retried() -> RetryDecision {
    RetryDecision::Retry {
        delay: Duration::ZERO,
    }
}

fn throttled(wait: Option<Duration>) -> AttemptFailure {
    AttemptFailure {
        outcome: AttemptOutcomeKind::Throttled,
        retry_after: wait,
        class: RetryClass::Retryable,
    }
}

/// The facts `exports` decode to.
fn decoded(exports: &[Export]) -> Vec<Fact> {
    exports
        .iter()
        .map(|export| otlp::decode(export).expect("a fact decodes"))
        .collect()
}

/// The class of the one `error` among `facts`, which is about [`item`], at [`at`], on the root.
fn error_of(facts: &[Fact]) -> String {
    let errors: Vec<_> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::Error(error) => Some(error),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "one error: {facts:?}");
    let error = errors[0];
    assert_eq!(error.time, AT_NANOS);
    assert_eq!(error.concerns, None);
    assert_eq!(error.item, item());
    error.attributes.class.clone()
}

/// The attempts of the `retry` facts among `facts`.
fn retries_of(facts: &[Fact]) -> Vec<u32> {
    facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::Retry(retry) => Some(retry.attributes.attempt),
            _ => None,
        })
        .collect()
}

/// The limit, reset and time of each `rate_limited` fact among `facts`.
fn limits_of(facts: &[Fact]) -> Vec<(String, u64, u64)> {
    facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::RateLimited(limited) => Some((
                limited.attributes.limit.clone(),
                limited.attributes.reset,
                limited.time,
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_retried_failure_writes_an_error_and_the_next_attempt() {
    let facts = decoded(&failure_facts(
        &origin(),
        &item(),
        &AttemptFailure::failed(),
        &attempt(retried(), 2),
    ));
    assert_eq!(facts.len(), 2);
    assert_eq!(error_of(&facts), "failed");
    assert_eq!(retries_of(&facts), [3]);
    assert!(limits_of(&facts).is_empty());
}

#[test]
fn an_escalated_or_refused_failure_writes_the_error_alone() {
    for decision in [RetryDecision::Escalate, RetryDecision::Refuse] {
        let facts = decoded(&failure_facts(
            &origin(),
            &item(),
            &AttemptFailure::failed(),
            &attempt(decision, 3),
        ));
        assert_eq!(facts.len(), 1, "{decision:?}");
        assert_eq!(error_of(&facts), "failed");
    }
}

#[test]
fn a_throttled_failure_with_a_wait_writes_rate_limited_until_the_reset() {
    let facts = decoded(&failure_facts(
        &origin(),
        &item(),
        &throttled(Some(Duration::from_secs(90))),
        &attempt(retried(), 1),
    ));
    assert_eq!(error_of(&facts), "rate_limited");
    assert_eq!(retries_of(&facts), [2]);
    assert_eq!(
        limits_of(&facts),
        [("github".to_owned(), AT_NANOS + 90_000_000_000, AT_NANOS)]
    );
}

#[test]
fn a_throttled_failure_without_a_wait_writes_no_rate_limited() {
    let facts = decoded(&failure_facts(
        &origin(),
        &item(),
        &throttled(None),
        &attempt(RetryDecision::Escalate, 3),
    ));
    assert_eq!(facts.len(), 1);
    assert_eq!(error_of(&facts), "rate_limited");
    assert!(limits_of(&facts).is_empty());
}

#[test]
fn the_error_class_is_the_outcomes_name() {
    let facts = decoded(&failure_facts(
        &origin(),
        &item(),
        &AttemptFailure {
            outcome: AttemptOutcomeKind::TimedOut,
            ..AttemptFailure::failed()
        },
        &attempt(RetryDecision::Escalate, 3),
    ));
    assert_eq!(error_of(&facts), "timed_out");
    assert_eq!(error_class(AttemptOutcomeKind::Lost), "lost");
    assert_eq!(error_class(AttemptOutcomeKind::Throttled), "rate_limited");
}

/// A project whose components are labelled `component:<name>`, with the component `core`.
fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust::default(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ProjectActions::default(),
        components: Some(
            ComponentLabels::from_block(Some(
                &json!({ "source": "labels", "label": "component:{name}" }),
            ))
            .expect("the block resolves"),
        ),
        component_names: BTreeSet::from(["core".to_owned()]),
        settings_commit: RevId("c".repeat(40)),
        definitions_commit: RevId("c".repeat(40)),
    }
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// A `reconcile` service job of `issue` in the project, with `payload`.
fn job(issue: u64, payload: Value) -> Job {
    let at = SystemTime::UNIX_EPOCH;
    Job {
        id: JobId("11".to_owned()),
        scope: JobScope::Service(ServiceScope {
            project: project(),
            issue: Some(IssueNumber(issue)),
        }),
        kind: Kind::Job(JobKind::Reconcile),
        executor: Executor::Plane,
        status: JobStatus::Leased,
        requirements: json!({}),
        payload,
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
        lease_epoch: LeaseEpoch(1),
        refused_at: None,
    }
}

/// A store holding issue 1, a full implementation labelled `component:core` and blocked by
/// issue 2, which is a stub; and issue 3, a full goal.
async fn dag() -> MemoryItemDag {
    let dag = MemoryItemDag::new().with_project(project_view());
    let mut one = full_row(key(1));
    one.labels = vec!["component:core".to_owned(), "mintswarm".to_owned()];
    let mut goal = full_row(key(3));
    goal.kind = Some(NodeKind::Goal);
    let mut tx = dag.begin().await.expect("begin");
    tx.write(
        ItemWrite::new(key(1), RowWrite::Insert(one), None).with_edges(BTreeSet::from([Edge {
            kind: EdgeKind::BlockedBy,
            to: key(2),
        }])),
    )
    .await
    .expect("issue 1 is written");
    tx.write(ItemWrite::new(key(3), RowWrite::Insert(goal), None))
        .await
        .expect("issue 3 is written");
    tx.commit().await.expect("the seed commits");
    dag
}

/// The items of [`dag`], with the project's settings loaded when `loaded`.
async fn items(loaded: bool) -> DagItems<MemoryItemDag> {
    let admission = ProjectAdmission::default();
    if loaded {
        admission.set(&project(), settings());
        admission.record_verdict(&project(), ProbeVerdict::Passed);
    }
    DagItems::new(
        dag().await,
        admission,
        HashMap::from([(project(), "o/r".to_owned())]),
    )
}

#[tokio::test]
async fn a_full_implementation_row_names_the_item_with_its_components() {
    let items = items(true).await;
    let named = items.item(&job(1, json!({})), IssueNumber(1)).await;
    assert_eq!(named, Some(item()));
    let named = items
        .item(&job(1, json!({ "repository": "o/r" })), IssueNumber(1))
        .await;
    assert_eq!(named, Some(item()), "the payload's repository");
}

#[tokio::test]
async fn a_stub_a_goal_or_a_missing_row_names_no_item() {
    let items = items(true).await;
    for issue in [2, 3, 99] {
        let named = items.item(&job(issue, json!({})), IssueNumber(issue)).await;
        assert_eq!(named, None, "issue {issue}");
    }
}

#[tokio::test]
async fn a_project_whose_settings_are_not_loaded_names_no_item() {
    let items = items(false).await;
    assert_eq!(items.item(&job(1, json!({})), IssueNumber(1)).await, None);
}
