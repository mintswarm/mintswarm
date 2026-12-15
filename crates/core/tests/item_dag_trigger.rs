//! The delivery reductions `item_dag::trigger::reduce` and `reduce_pull`, over deliveries
//! through the webhook normaliser: the `reconcile` target of every number the listed `issues`,
//! `issue_dependencies` and `sub_issues` actions name, the assignment and field writes whoever
//! sent them, the sides outside the plane's repository, state-sync's entries and the pick-up's
//! merged into their numbers' targets, two spellings of one repository, the `reconcile` job a
//! target plans, and the pull request the listed `pull_request` and `pull_request_review`
//! actions name in a code repository.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{QUEUED, Trust};
use mintswarm_core::item_dag::trigger::{PickUp, Target, reconcile_job, reduce, reduce_pull};
use mintswarm_core::state_sync::queue::Entry;
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::watch::{Normalised, Senders, normalise};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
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
const ISSUE_ACTIONS: [&str; 14] = [
    "opened",
    "edited",
    "labeled",
    "unlabeled",
    "typed",
    "untyped",
    "assigned",
    "unassigned",
    "field_added",
    "field_removed",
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

/// The raw payload of a `field_added` delivery on issue `number` that sets the field `field` to
/// `option`, by `by`.
fn field_set(number: u64, field: &str, option: &str, by: &str) -> Value {
    let mut payload = field_added(number, option, by);
    payload["issue_field"]["name"] = json!(field);
    payload
}

/// The raw payload of a `field_removed` delivery on issue `number` that clears `msw-state`, by
/// `by`.
fn field_removed(number: u64, by: &str) -> Value {
    json!({
        "action": "field_removed",
        "issue": { "number": number },
        "issue_field": { "field_type": "single_select", "id": 1, "name": "msw-state" },
        "issue_field_value": null,
        "repository": repository(REPO),
        "sender": sender(by),
    })
}

/// An `assigned` or `unassigned` delivery of `action` on issue `number`, by `by`.
fn assignment(action: &str, number: u64, by: &str) -> Value {
    let mut payload = issues(action, REPO, number, by);
    payload["assignee"] = sender("someone");
    payload
}

/// A `pull_request` delivery of `action` on pull request `number` of `repo`.
fn pull_request(action: &str, repo: &str, number: u64) -> Value {
    json!({
        "action": action,
        "number": number,
        "pull_request": {
            "number": number,
            "title": format!("Pull request {number}"),
            "draft": false,
            "merged": false,
            "head": { "ref": "feat/1-thing", "sha": "0123456789abcdef0123456789abcdef01234567" },
        },
        "repository": repository(repo),
        "sender": sender(MAINTAINER),
    })
}

/// A `pull_request_review` delivery of `action` on pull request `number` of `repo`.
fn pull_request_review(action: &str, repo: &str, number: u64) -> Value {
    json!({
        "action": action,
        "review": { "id": 1, "state": "approved", "body": "" },
        "pull_request": {
            "number": number,
            "title": format!("Pull request {number}"),
            "head": { "ref": "feat/1-thing", "sha": "0123456789abcdef0123456789abcdef01234567" },
        },
        "repository": repository(repo),
        "sender": sender(MAINTAINER),
    })
}

/// The recorded delivery `tests/fixtures/webhooks/<name>.json`.
fn fixture(name: &str) -> Value {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("the fixture is JSON")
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
    let unlisted = delivered("issues", &issues("milestoned", REPO, 7, MAINTAINER));
    assert!(reduce(&unlisted, REPO, None).is_empty());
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
        // The parent gets the children mark; the child keeps its reconcile alone.
        assert_eq!(targets[0].entry, Some(Entry::children()), "{action}");
        assert_eq!(targets[1].entry, None, "{action}");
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
    let targets = reduce(&delivery, REPO, None);
    assert_eq!(items(&targets), [item(OTHER, 5), item(REPO, 9)]);
    // A parent in another repository gets no entry here, and the child none either.
    assert!(targets.iter().all(|target| target.entry.is_none()));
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
    // The field write is a listed action, and the pick-up merges its entry into the target.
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
    // The keeper's own write is reconciled with no entry.
    let own = delivered("issues", &field_added(5, QUEUED, KEEPER));
    assert_eq!(
        reduce(&own, REPO, field_mode),
        [Target {
            item: ItemRef::new(REPO, IssueNumber(5)),
            entry: None,
        }]
    );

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
fn assignment_and_field_actions_reconcile_their_issue_whoever_sent_them() {
    let keeper = Login(KEEPER.to_owned());
    let field = field_source();
    let field_mode = PickUp {
        source: &field,
        keeper: &keeper,
    };
    for by in [MAINTAINER, KEEPER] {
        let payloads = [
            ("assigned", assignment("assigned", 7, by)),
            ("unassigned", assignment("unassigned", 7, by)),
            ("field_added", field_added(7, QUEUED, by)),
            ("field_removed", field_removed(7, by)),
        ];
        for (action, payload) in payloads {
            let delivery = delivered("issues", &payload);
            for pick_up in [None, Some(field_mode)] {
                let picked = pick_up.is_some() && action == "field_added" && by == MAINTAINER;
                let entry = picked.then(|| Entry::triggered(Vec::new()));
                assert_eq!(
                    reduce(&delivery, REPO, pick_up),
                    [Target {
                        item: ItemRef::new(REPO, IssueNumber(7)),
                        entry,
                    }],
                    "{action} by {by}, pick-up {}",
                    pick_up.is_some()
                );
            }
        }
    }
}

#[test]
fn only_a_field_pick_up_gives_the_pair() {
    let keeper = Login(KEEPER.to_owned());
    let field = field_source();
    let field_mode = Some(PickUp {
        source: &field,
        keeper: &keeper,
    });
    let labels = labels_source();
    let labels_mode = Some(PickUp {
        source: &labels,
        keeper: &keeper,
    });
    let target = |entry: Option<Entry>| Target {
        item: ItemRef::new(REPO, IssueNumber(5)),
        entry,
    };
    let picked = delivered("issues", &field_added(5, QUEUED, MAINTAINER));
    assert_eq!(
        reduce(&picked, REPO, field_mode),
        [target(Some(Entry::triggered(Vec::new())))]
    );
    let reconciled_alone = [
        ("the keeper's write", field_added(5, QUEUED, KEEPER)),
        ("a cleared state", field_removed(5, MAINTAINER)),
        (
            "another field",
            field_set(5, "msw-short-title", QUEUED, MAINTAINER),
        ),
        ("another state", field_added(5, "blocked", MAINTAINER)),
    ];
    for (what, payload) in &reconciled_alone {
        let delivery = delivered("issues", payload);
        assert_eq!(
            reduce(&delivery, REPO, field_mode),
            [target(None)],
            "{what}"
        );
    }
    // In labels mode no field write is a pick-up.
    for (what, payload) in reconciled_alone
        .into_iter()
        .chain([("the maintainer's write", field_added(5, QUEUED, MAINTAINER))])
    {
        let delivery = delivered("issues", &payload);
        assert_eq!(
            reduce(&delivery, REPO, labels_mode),
            [target(None)],
            "{what} in labels mode"
        );
    }
}

#[test]
fn a_recorded_field_write_reconciles_its_issue() {
    let keeper = Login(KEEPER.to_owned());
    let field = field_source();
    let field_mode = Some(PickUp {
        source: &field,
        keeper: &keeper,
    });
    let mut recorded = fixture("issues.field_added");
    assert_eq!(recorded["action"], "field_added");
    let target = |entry: Option<Entry>| Target {
        item: ItemRef::new(REPO, IssueNumber(512)),
        entry,
    };
    assert_eq!(
        reduce(&delivered("issues", &recorded), REPO, field_mode),
        [target(Some(Entry::triggered(Vec::new())))]
    );
    recorded["sender"] = sender(KEEPER);
    assert_eq!(
        reduce(&delivered("issues", &recorded), REPO, field_mode),
        [target(None)]
    );
}

#[test]
fn each_listed_pull_action_names_its_pull_request_in_a_code_repository() {
    let code = [REPO.to_owned()];
    let upper = [REPO.to_ascii_uppercase()];
    let other = [OTHER.to_owned()];
    let named = Some((REPO.to_owned(), PrNumber(7)));
    let listed = [
        "opened",
        "edited",
        "synchronize",
        "ready_for_review",
        "converted_to_draft",
        "review_requested",
        "review_request_removed",
        "closed",
        "reopened",
    ]
    .map(|action| ("pull_request", action, pull_request(action, REPO, 7)))
    .into_iter()
    .chain(["submitted", "dismissed"].map(|action| {
        (
            "pull_request_review",
            action,
            pull_request_review(action, REPO, 7),
        )
    }));
    for (event, action, payload) in listed {
        let delivery = delivered(event, &payload);
        assert_eq!(reduce_pull(&delivery, &code), named, "{event} {action}");
        assert_eq!(reduce_pull(&delivery, &upper), named, "{event} {action}");
        assert_eq!(reduce_pull(&delivery, &other), None, "{event} {action}");
        assert_eq!(reduce_pull(&delivery, &[]), None, "{event} {action}");
    }
    let unlisted = [
        ("pull_request", pull_request("assigned", REPO, 7)),
        ("pull_request", pull_request("labeled", REPO, 7)),
        (
            "pull_request_review",
            pull_request_review("edited", REPO, 7),
        ),
        ("issues", issues("closed", REPO, 7, MAINTAINER)),
        ("pull_request", pull_request("opened", REPO, 0)),
    ];
    for (event, payload) in unlisted {
        let delivery = delivered(event, &payload);
        assert_eq!(
            reduce_pull(&delivery, &code),
            None,
            "{event} {}",
            payload["action"]
        );
    }
}

#[test]
fn recorded_pull_deliveries_name_their_pull_request() {
    let code = [REPO.to_owned()];
    for (event, name) in [
        ("pull_request", "pull_request.closed"),
        (
            "pull_request_review",
            "pull_request_review.submitted.approved",
        ),
    ] {
        let recorded = fixture(name);
        let number = recorded["pull_request"]["number"]
            .as_u64()
            .expect("the recorded pull request has a number");
        assert_eq!(
            reduce_pull(&delivered(event, &recorded), &code),
            Some((REPO.to_owned(), PrNumber(number))),
            "{name}"
        );
    }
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
