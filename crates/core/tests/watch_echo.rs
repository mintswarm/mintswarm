//! What echo linking looks for in a delivery, on the recorded fixtures and on two derived copies
//! of them, which are not recordings: `issue_comment.created.via_sign_in`, the recorded comment
//! with its `performed_via_github_app` set to a placeholder sign-in App, and
//! `issues.field_added.by_person`, the recorded field change with its bot sender replaced by the
//! recorded `maintainer` account. The `edited` and `field_removed` variants are made in code
//! from those copies.

#![cfg(test)]

use std::path::PathBuf;
use std::time::Duration;

use mintswarm_core::watch::{ECHO_WINDOW, EchoQuery, EchoRule, echo_query};
use mintswarm_domain::ids::GitHubUserId;
use mintswarm_proto::auth::v1::ActionKind;
use serde_json::{Value, json};

/// The placeholder sign-in App's id in the derived comment fixture.
const SIGN_IN_APP: u64 = 2_000_001;

/// The recorded `maintainer` account's id.
const MAINTAINER: GitHubUserId = GitHubUserId(1_000_000);

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("the fixture is JSON")
}

fn query(event: &str, payload: &Value) -> EchoQuery {
    echo_query(event, payload, SIGN_IN_APP).expect("the delivery has an echo query")
}

#[test]
fn the_window_is_five_minutes() {
    assert_eq!(ECHO_WINDOW, Duration::from_secs(300));
}

#[test]
fn a_comment_via_the_sign_in_app_is_matched_by_its_id_and_can_be_flagged() {
    let query = query(
        "issue_comment",
        &fixture("issue_comment.created.via_sign_in"),
    );
    assert_eq!(
        query,
        EchoQuery {
            rule: EchoRule::Object {
                object_id: "7187926184".to_owned(),
                pending: true,
                commit: None,
            },
            kinds: &[
                "ACTION_KIND_COMMENT",
                "ACTION_KIND_APPROVE_DESIGN",
                "ACTION_KIND_APPROVE_PLAN",
                "ACTION_KIND_APPROVE_DECOMPOSITION",
            ],
            target: "mintswarm/mintswarm#547".to_owned(),
            github_user: MAINTAINER,
            via_sign_in: true,
            flaggable: true,
        }
    );
}

#[test]
fn a_comment_made_on_github_is_matched_by_its_id_only_and_never_flagged() {
    let query = query("issue_comment", &fixture("issue_comment.created"));
    assert_eq!(
        query.rule,
        EchoRule::Object {
            object_id: "7187926184".to_owned(),
            pending: false,
            commit: None,
        }
    );
    assert!(!query.via_sign_in);
    assert!(!query.flaggable);
    // Another App's comment is not the sign-in App's.
    let other = echo_query(
        "issue_comment",
        &fixture("issue_comment.created.via_sign_in"),
        SIGN_IN_APP + 1,
    )
    .expect("the delivery has an echo query");
    assert!(!other.via_sign_in && !other.flaggable);
}

#[test]
fn an_edited_comment_is_matched_by_its_comment_target_and_never_flagged() {
    let mut payload = fixture("issue_comment.created.via_sign_in");
    payload["action"] = json!("edited");
    let query = query("issue_comment", &payload);
    assert_eq!(query.rule, EchoRule::Edit);
    assert_eq!(query.kinds, &["ACTION_KIND_EDIT_COMMENT"]);
    assert_eq!(query.target, "mintswarm/mintswarm#547/comments/7187926184");
    assert!(query.via_sign_in);
    assert!(!query.flaggable);
}

#[test]
fn a_review_is_matched_by_its_id_and_its_commit() {
    let query = query(
        "pull_request_review",
        &fixture("pull_request_review.submitted.approved"),
    );
    assert_eq!(
        query,
        EchoQuery {
            rule: EchoRule::Object {
                object_id: "6072533687".to_owned(),
                pending: true,
                commit: Some("aed652497eb5ad526455e70e9507157aa587181b".to_owned()),
            },
            kinds: &["ACTION_KIND_REVIEW"],
            target: "mintswarm/mintswarm#551".to_owned(),
            github_user: MAINTAINER,
            via_sign_in: false,
            flaggable: false,
        }
    );
}

#[test]
fn labels_are_matched_by_the_tuple() {
    let payload = fixture("issues.labeled");
    let added = query("issues", &payload);
    assert_eq!(
        added,
        EchoQuery {
            rule: EchoRule::Tuple {
                value: "component:domain".to_owned(),
            },
            kinds: &["ACTION_KIND_ADD_LABEL", "ACTION_KIND_SET_FIELD"],
            target: "mintswarm/mintswarm#598".to_owned(),
            github_user: MAINTAINER,
            via_sign_in: false,
            flaggable: false,
        }
    );
    let mut removed = payload.clone();
    removed["action"] = json!("unlabeled");
    assert_eq!(
        query("issues", &removed).kinds,
        &["ACTION_KIND_REMOVE_LABEL"]
    );
    // A pull request's label names the pull request.
    let mut pull = payload;
    let issue = pull["issue"].clone();
    pull["pull_request"] = issue;
    let pull_query = query("pull_request", &pull);
    assert_eq!(pull_query.target, "mintswarm/mintswarm#598");
}

#[test]
fn fields_are_matched_by_the_tuple() {
    let payload = fixture("issues.field_added.by_person");
    let added = query("issues", &payload);
    assert_eq!(
        added,
        EchoQuery {
            rule: EchoRule::Tuple {
                value: "msw-state=queued".to_owned(),
            },
            kinds: &["ACTION_KIND_SET_FIELD"],
            target: "mintswarm/mintswarm#".to_owned() + &payload["issue"]["number"].to_string(),
            github_user: MAINTAINER,
            via_sign_in: false,
            flaggable: false,
        }
    );
    let mut removed = payload;
    removed["action"] = json!("field_removed");
    removed["issue_field_value"] = Value::Null;
    assert_eq!(
        query("issues", &removed).rule,
        EchoRule::Tuple {
            value: "msw-state=".to_owned(),
        }
    );
}

#[test]
fn other_events_have_no_echo_query() {
    for (event, name) in [
        ("pull_request_review", "pull_request_review.dismissed"),
        ("pull_request", "pull_request.assigned"),
        ("push", "push"),
        ("check_suite", "check_suite.completed"),
    ] {
        assert_eq!(
            echo_query(event, &fixture(name), SIGN_IN_APP),
            None,
            "{name}"
        );
    }
    // A payload without a sender has none either.
    let mut payload = fixture("issues.labeled");
    payload.as_object_mut().expect("an object").remove("sender");
    assert_eq!(echo_query("issues", &payload, SIGN_IN_APP), None);
}

#[test]
fn every_kind_is_an_action_kind_value_name() {
    let queries = [
        query("issue_comment", &fixture("issue_comment.created")),
        query(
            "pull_request_review",
            &fixture("pull_request_review.submitted.approved"),
        ),
        query("issues", &fixture("issues.labeled")),
        query("issues", &fixture("issues.field_added")),
    ];
    let mut edited = fixture("issue_comment.created");
    edited["action"] = json!("edited");
    let mut unlabeled = fixture("issues.labeled");
    unlabeled["action"] = json!("unlabeled");
    for query in queries
        .into_iter()
        .chain([query("issue_comment", &edited), query("issues", &unlabeled)])
    {
        for kind in query.kinds {
            assert!(ActionKind::from_str_name(kind).is_some(), "{kind}");
        }
    }
}
