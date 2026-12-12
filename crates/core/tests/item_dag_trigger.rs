//! The delivery reduction `item_dag::trigger::reduce`, over deliveries through the webhook
//! normaliser: the `reconcile` target of every number the listed `issues`, `issue_dependencies`
//! and `sub_issues` actions name, the sides outside the plane's repository, state-sync's entries
//! and the pick-up's merged into their numbers' targets, two spellings of one repository, and
//! the `reconcile` job a target plans.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{QUEUED, Trust};
use mintswarm_core::item_dag::trigger::{PickUp, Target, reconcile_job, reduce};
use mintswarm_core::state_sync::queue::Entry;
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::watch::{Normalised, Senders, normalise};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::{ItemKey, reconcile_key, reconcile_target};
use mintswarm_domain::item_graph::ItemRef;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{NewJobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, JobKind};
use serde_json::{Value, json};

const REPO: &str = "mintswarm/mintswarm";
const OTHER: &str = "someone/else";
const MAINTAINER: &str = "maintainer";
const KEEPER: &str = "keeper[bot]";

/// The listed `issues` actions, each reconciling its issue.
const ISSUE_ACTIONS: [&str; 10] = [
    "opened",
    "edited",
    "labeled",
    "unlabeled",
    "typed",
    "untyped",
    "closed",
    "reopened",
    "deleted",
    "transferred",
];

fn repository(name: &str) -> Value {
    json!({ "full_name": name })
}

fn sender(login: &str) -> Value {
    let kind = if login.ends_with("[bot]") {
        "Bot"
    } else {
        "User"
    };
    json!({ "login": login, "type": kind })
}

/// `payload` as a delivery of `event` through the webhook normaliser.
fn delivered(event: &str, payload: &Value) -> Normalised {
    let senders = Senders::new(&Trust::default(), vec![Login(KEEPER.to_owned())]);
    normalise(
        "00000000-0000-4000-8000-000000000001",
        event,
        serde_json::to_vec(payload).expect("a JSON value serialises"),
        &senders,
    )
    .expect("the delivery normalises")
}

/// An `issues` delivery of `action` on issue `number` of `repo`, by `by`.
fn issues(action: &str, repo: &str, number: u64, by: &str) -> Value {
    json!({
        "action": action,
        "issue": { "number": number, "title": format!("Issue {number}") },
        "repository": repository(repo),
        "sender": sender(by),
    })
}

/// An `issue_dependencies` delivery of `action` on the repository `repo`, with the blocked and
/// blocking sides, each `(repository, number)`.
fn dependency(action: &str, repo: &str, blocked: (&str, u64), blocking: (&str, u64)) -> Value {
    json!({
        "action": action,
        "blocked_issue": { "number": blocked.1 },
        "blocked_issue_repo": repository(blocked.0),
        "blocking_issue": { "number": blocking.1 },
        "blocking_issue_repo": repository(blocking.0),
        "repository": repository(repo),
        "sender": sender(MAINTAINER),
    })
}

/// A `sub_issues` delivery of `action` on the repository `repo`, in GitHub's documented shape:
/// the parent and sub-issue with their ids, and `parent_issue_repo` and `sub_issue_repo` when
/// `parent_repo` and `sub_repo` name them.
fn sub_issues(
    action: &str,
    repo: &str,
    parent: u64,
    parent_repo: Option<&str>,
    sub: u64,
    sub_repo: Option<&str>,
) -> Value {
    let mut payload = json!({
        "action": action,
        "parent_issue_id": 1000 + parent,
        "parent_issue": { "id": 1000 + parent, "number": parent, "title": "Parent" },
        "sub_issue_id": 2000 + sub,
        "sub_issue": { "id": 2000 + sub, "number": sub, "title": "Child" },
        "repository": repository(repo),
        "sender": sender(MAINTAINER),
    });
    if let Some(name) = parent_repo {
        payload["parent_issue_repo"] = repository(name);
    }
    if let Some(name) = sub_repo {
        payload["sub_issue_repo"] = repository(name);
    }
    payload
}

/// The numbers of `targets`, each `(repository, number)`.
fn items(targets: &[Target]) -> Vec<(String, u64)> {
    targets
        .iter()
        .map(|target| (target.item.repository().to_owned(), target.item.issue().0))
        .collect()
}

fn item(repository: &str, number: u64) -> (String, u64) {
    (repository.to_ascii_lowercase(), number)
}

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn labels_source() -> FieldSource {
    FieldSource::Labels {
        label: "msw-state:{option}".to_owned(),
    }
}

/// The raw payload of a `field_added` delivery on issue `number` that sets `msw-state` to
/// `option`, by `by`.
fn field_added(number: u64, option: &str, by: &str) -> Value {
    json!({
        "action": "field_added",
        "issue": { "number": number },
        "issue_field": { "field_type": "single_select", "id": 1, "name": "msw-state" },
        "issue_field_value": { "id": 2, "option": { "id": 3, "name": option }, "value_id": 3 },
        "repository": repository(REPO),
        "sender": sender(by),
    })
}

/// A `labeled` delivery of `label` on issue `number`, by `by`.
fn labeled(number: u64, label: &str, by: &str) -> Value {
    let mut payload = issues("labeled", REPO, number, by);
    payload["label"] = json!({ "name": label });
    payload
}

fn closed_entry() -> Entry {
    let mut entry = Entry::triggered(Vec::new());
    entry.fan_out = true;
    entry
}

#[test]
fn each_listed_issues_action_names_its_issue() {
    for action in ISSUE_ACTIONS {
        let targets = reduce(
            &delivered("issues", &issues(action, REPO, 7, MAINTAINER)),
            REPO,
            None,
        );
        assert_eq!(items(&targets), [item(REPO, 7)], "{action}");
        let entry = targets[0].entry.clone();
        if matches!(action, "closed" | "reopened") {
            assert_eq!(entry, Some(closed_entry()), "{action}");
        } else {
            assert_eq!(entry, None, "{action}");
        }
    }
}

#[test]
fn issues_of_another_repository_and_unlisted_actions_name_nothing() {
    let elsewhere = delivered("issues", &issues("closed", OTHER, 7, MAINTAINER));
    assert!(reduce(&elsewhere, REPO, None).is_empty());
    for action in ["assigned", "unassigned", "field_removed", "milestoned"] {
        let delivery = delivered("issues", &issues(action, REPO, 7, MAINTAINER));
        assert!(reduce(&delivery, REPO, None).is_empty(), "{action}");
    }
    // Number 0, a pull request and another event name nothing either.
    let zero = delivered("issues", &issues("closed", REPO, 0, MAINTAINER));
    assert!(reduce(&zero, REPO, None).is_empty());
    let mut pull = issues("closed", REPO, 7, MAINTAINER);
    pull["issue"]["pull_request"] = json!({ "url": "https://api.github.com/pulls/7" });
    assert!(reduce(&delivered("issues", &pull), REPO, None).is_empty());
    let comment = json!({
        "action": "created",
        "issue": { "number": 7 },
        "comment": { "id": 1, "body": "hello" },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    });
    assert!(reduce(&delivered("issue_comment", &comment), REPO, None).is_empty());
}

#[test]
fn each_dependency_action_names_both_sides() {
    for (action, change) in [
        ("blocked_by_added", BlockerChangeKind::Added),
        ("blocked_by_removed", BlockerChangeKind::Removed),
        ("blocking_added", BlockerChangeKind::Added),
        ("blocking_removed", BlockerChangeKind::Removed),
    ] {
        let delivery = delivered(
            "issue_dependencies",
            &dependency(action, REPO, (REPO, 6), (REPO, 3)),
        );
        let targets = reduce(&delivery, REPO, None);
        assert_eq!(items(&targets), [item(REPO, 6), item(REPO, 3)], "{action}");
        let cause = Cause::Triggered {
            blocker_changes: vec![BlockerChange {
                blocker: IssueNumber(3),
                repository: REPO.to_owned(),
                change,
            }],
        };
        assert_eq!(targets[0].entry, Some(Entry::of(cause)), "{action}");
        assert_eq!(targets[1].entry, None, "{action}");
    }

    // A blocking side in another repository is named in its own, and the blocked issue's cause
    // names it there.
    let delivery = delivered(
        "issue_dependencies",
        &dependency("blocked_by_added", REPO, (REPO, 6), (OTHER, 3)),
    );
    let targets = reduce(&delivery, REPO, None);
    assert_eq!(items(&targets), [item(REPO, 6), item(OTHER, 3)]);
    let cause = Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(3),
            repository: OTHER.to_owned(),
            change: BlockerChangeKind::Added,
        }],
    };
    assert_eq!(targets[0].entry, Some(Entry::of(cause)));
    assert_eq!(targets[1].entry, None);

    // A blocked side in another repository is reconciled, but gets no entry.
    let delivery = delivered(
        "issue_dependencies",
        &dependency("blocking_added", REPO, (OTHER, 6), (REPO, 3)),
    );
    let targets = reduce(&delivery, REPO, None);
    assert_eq!(items(&targets), [item(OTHER, 6), item(REPO, 3)]);
    assert!(targets.iter().all(|target| target.entry.is_none()));

    // Another action names nothing.
    let delivery = delivered(
        "issue_dependencies",
        &dependency("something_else", REPO, (REPO, 6), (REPO, 3)),
    );
    assert!(reduce(&delivery, REPO, None).is_empty());
}

#[test]
fn each_sub_issues_action_names_both_sides() {
    for action in [
        "sub_issue_added",
        "sub_issue_removed",
        "parent_issue_added",
        "parent_issue_removed",
    ] {
        let delivery = delivered("sub_issues", &sub_issues(action, REPO, 5, None, 9, None));
        let targets = reduce(&delivery, REPO, None);
        assert_eq!(items(&targets), [item(REPO, 5), item(REPO, 9)], "{action}");
        assert!(targets.iter().all(|target| target.entry.is_none()));
    }
    let unlisted = delivered(
        "sub_issues",
        &sub_issues("sub_issue_moved", REPO, 5, None, 9, None),
    );
    assert!(reduce(&unlisted, REPO, None).is_empty());
}

#[test]
fn a_parent_in_another_repository_is_named_in_its_own() {
    let delivery = delivered(
        "sub_issues",
        &sub_issues("sub_issue_added", REPO, 5, Some(OTHER), 9, Some(REPO)),
    );
    assert_eq!(
        items(&reduce(&delivery, REPO, None)),
        [item(OTHER, 5), item(REPO, 9)]
    );
    // The same link delivered to the parent's repository names both too.
    let delivery = delivered(
        "sub_issues",
        &sub_issues("parent_issue_added", OTHER, 5, Some(OTHER), 9, Some(REPO)),
    );
    assert_eq!(
        items(&reduce(&delivery, REPO, None)),
        [item(OTHER, 5), item(REPO, 9)]
    );
}

#[test]
fn sides_all_in_another_repository_name_nothing() {
    let dependency = delivered(
        "issue_dependencies",
        &dependency("blocked_by_added", OTHER, (OTHER, 6), (OTHER, 3)),
    );
    assert!(reduce(&dependency, REPO, None).is_empty());
    let sub = delivered(
        "sub_issues",
        &sub_issues("sub_issue_added", OTHER, 5, None, 9, None),
    );
    assert!(reduce(&sub, REPO, None).is_empty());
}

#[test]
fn a_pick_up_by_anyone_but_the_keeper_gives_an_entry() {
    let keeper = Login(KEEPER.to_owned());
    let field = field_source();
    let field_mode = Some(PickUp {
        source: &field,
        keeper: &keeper,
    });
    // A field write is not a listed action: the pick-up adds its number's target.
    let targets = reduce(
        &delivered("issues", &field_added(5, QUEUED, MAINTAINER)),
        REPO,
        field_mode,
    );
    assert_eq!(
        targets,
        [Target {
            item: ItemRef::new(REPO, IssueNumber(5)),
            entry: Some(Entry::triggered(Vec::new())),
        }]
    );
    // The keeper's own write gives no entry, and so no target.
    let own = delivered("issues", &field_added(5, QUEUED, KEEPER));
    assert!(reduce(&own, REPO, field_mode).is_empty());

    // In labels mode the listed `labeled` action and the pick-up merge into one target.
    let labels = labels_source();
    let labels_mode = Some(PickUp {
        source: &labels,
        keeper: &keeper,
    });
    let targets = reduce(
        &delivered("issues", &labeled(6, "msw-state:queued", MAINTAINER)),
        REPO,
        labels_mode,
    );
    assert_eq!(
        targets,
        [Target {
            item: ItemRef::new(REPO, IssueNumber(6)),
            entry: Some(Entry::triggered(Vec::new())),
        }]
    );
    // The keeper's `labeled` is still reconciled, with no entry.
    let targets = reduce(
        &delivered("issues", &labeled(6, "msw-state:queued", KEEPER)),
        REPO,
        labels_mode,
    );
    assert_eq!(
        targets,
        [Target {
            item: ItemRef::new(REPO, IssueNumber(6)),
            entry: None,
        }]
    );
    // Without the pick-up no write gives an entry.
    let targets = reduce(
        &delivered("issues", &labeled(6, "msw-state:queued", MAINTAINER)),
        REPO,
        None,
    );
    assert_eq!(targets[0].entry, None);
}

#[test]
fn two_spellings_of_one_repository_give_one_target() {
    let spelt = "MintSwarm/MintSwarm";
    // A close in the hand-off's spelling of a repository the delivery spells otherwise.
    let targets = reduce(
        &delivered("issues", &issues("closed", spelt, 7, MAINTAINER)),
        REPO,
        None,
    );
    assert_eq!(
        targets,
        [Target {
            item: ItemRef::new(REPO, IssueNumber(7)),
            entry: Some(closed_entry()),
        }]
    );
    // Both sides of one number, spelt two ways, are one target with the blocked side's entry.
    let delivery = delivered(
        "issue_dependencies",
        &dependency("blocked_by_added", REPO, (spelt, 7), (REPO, 7)),
    );
    let targets = reduce(&delivery, REPO, None);
    assert_eq!(items(&targets), [item(REPO, 7)]);
    let cause = Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(7),
            repository: REPO.to_owned(),
            change: BlockerChangeKind::Added,
        }],
    };
    assert_eq!(targets[0].entry, Some(Entry::of(cause)));
    // The hand-off's own spelling keys the reconcile alike.
    let key = |repository: &str| {
        reconcile_key(&ItemKey::new(
            ProjectId("p".to_owned()),
            repository,
            IssueNumber(7),
        ))
    };
    assert_eq!(key(spelt), key(REPO));
}

#[test]
fn a_target_plans_its_reconcile_job() {
    let key = ItemKey::new(ProjectId("p".to_owned()), "Acme/Widgets", IssueNumber(12));
    let job = reconcile_job(&key, -1);
    assert_eq!(
        job.coalesce_key.as_deref(),
        Some("reconcile:p:acme/widgets#12")
    );
    assert_eq!(job.kind, Kind::Job(JobKind::Reconcile));
    assert_eq!(job.executor, Executor::Plane);
    assert_eq!(
        job.scope,
        NewJobScope::Service(ServiceScope {
            project: ProjectId("p".to_owned()),
            issue: Some(IssueNumber(12)),
        })
    );
    assert_eq!(job.priority, -1);
    assert_eq!(job.delay, Duration::ZERO);
    assert_eq!(job.payload, json!({ "repository": "acme/widgets" }));
    assert_eq!(
        reconcile_target(&ProjectId("p".to_owned()), &IssueNumber(12), &job.payload),
        Some(key)
    );
}
