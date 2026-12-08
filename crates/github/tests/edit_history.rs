//! The edit history of a pull request's body and of a comment against a scripted local server
//! answering with recorded-shape GraphQL replies: edits oldest first over two pages, a deleted
//! revision and the page cap making a history partial, the last editor, edit and creation times,
//! a missing or wrong subject as not found, GraphQL errors, and the token's permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::cla::ContentEdit;
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{EditHistoryReads, MAX_PAGES, Permissions, ReadError, RetryPolicy, Token};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghs_ed1tsT0kenV4lue";
const BODY_EDITS_1: &str = include_str!("fixtures/cla/pull-body-edits-1.json");
const BODY_EDITS_2: &str = include_str!("fixtures/cla/pull-body-edits-2.json");
const COMMENT_EDITS: &str = include_str!("fixtures/cla/comment-edits.json");
const NODE_NULL: &str = include_str!("fixtures/cla/node-null.json");
const NODE_OTHER_TYPE: &str = include_str!("fixtures/cla/node-other-type.json");
const PULL_NULL: &str = include_str!("fixtures/cla/pull-null.json");
const COMMENT_OTHER_REPO: &str = include_str!("fixtures/cla/comment-other-repo.json");
const COMMENT_ON_ISSUE: &str = include_str!("fixtures/cla/comment-on-issue.json");
const COMMENT_OTHER_PULL: &str = include_str!("fixtures/cla/comment-other-pull.json");
const COMMENT_NODE: &str = "IC_kwDOExample1";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> EditHistoryReads {
    EditHistoryReads::new(&responder.base, "acme", "widgets")
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn login(name: &str) -> Option<Login> {
    Some(Login(name.to_owned()))
}

fn edit(editor: Option<&str>, edited_at: &str, text: &str) -> ContentEdit {
    ContentEdit {
        editor: editor.and_then(login),
        edited_at: edited_at.to_owned(),
        deleted: false,
        text: Some(text.to_owned()),
    }
}

/// The JSON body of a request.
fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

#[test]
fn edit_history_permissions_are_reading_issues_and_pull_requests() {
    assert_eq!(
        EditHistoryReads::permissions(),
        Permissions::read(["issues", "pull_requests", "metadata"])
    );
}

#[tokio::test]
async fn pull_body_history_over_two_pages() {
    let responder = Responder::start().await;
    responder.reply(200, BODY_EDITS_1);
    responder.reply(200, BODY_EDITS_2);
    let history = client(&responder)
        .read_pull_body(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(
        history.edits,
        [
            edit(Some("ada"), "2026-12-01T10:00:00Z", "Adds the gear."),
            edit(
                Some("mintswarm-dev-keeper[bot]"),
                "2026-12-01T11:00:00Z",
                "Adds the gear.\n\n<!-- mintswarm: cla -->",
            ),
            edit(
                Some("ada"),
                "2026-12-01T12:00:00Z",
                "Adds the gear.\n\nI have read the CLA and I sign it.",
            ),
        ]
    );
    assert!(history.complete);
    assert!(history.includes_created_edit);
    assert_eq!(history.last_edited_by, login("ada"));
    assert_eq!(
        history.last_edited_at.as_deref(),
        Some("2026-12-01T12:00:00Z")
    );
    assert_eq!(history.created_at, "2026-12-01T10:00:00Z");

    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/graphql");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    let first = body(&requests[0]);
    assert!(first["query"].as_str().unwrap().starts_with("query("));
    assert!(
        first["query"]
            .as_str()
            .unwrap()
            .contains("pullRequest(number: $number)")
    );
    assert_eq!(first["variables"]["owner"], "acme");
    assert_eq!(first["variables"]["repo"], "widgets");
    assert_eq!(first["variables"]["number"], 7);
    assert_eq!(first["variables"]["after"], Value::Null);
    assert_eq!(
        body(&requests[1])["variables"]["after"],
        "Y3Vyc29yOnYyOpK5MjAyNi0xMi0wMVQxMTowMDowMFo="
    );
}

#[tokio::test]
async fn comment_history_by_node_id() {
    let responder = Responder::start().await;
    responder.reply(200, COMMENT_EDITS);
    let history = client(&responder)
        .read_comment(&token(), PrNumber(7), COMMENT_NODE)
        .await
        .unwrap();
    assert_eq!(
        history.edits,
        [
            ContentEdit {
                editor: None,
                edited_at: "2026-12-02T09:00:00Z".to_owned(),
                deleted: true,
                text: None,
            },
            edit(
                Some("ada"),
                "2026-12-02T09:30:00Z",
                "I have read the CLA and I sign it.",
            ),
        ]
    );
    assert!(!history.complete);
    assert_eq!(history.last_edited_by, login("ada"));
    assert_eq!(
        history.last_edited_at.as_deref(),
        Some("2026-12-02T09:30:00Z")
    );
    assert_eq!(history.created_at, "2026-12-02T09:00:00Z");
    let sent = body(&responder.requests()[0]);
    let query = sent["query"].as_str().unwrap();
    assert!(query.contains("... on IssueComment"));
    assert!(query.contains("repository { name owner { login } }"));
    assert!(query.contains("pullRequest { number }"));
    assert_eq!(sent["variables"]["id"], COMMENT_NODE);
}

#[tokio::test]
async fn a_body_never_edited_has_no_edits_and_is_complete() {
    let responder = Responder::start().await;
    let mut reply: Value = serde_json::from_str(BODY_EDITS_2).unwrap();
    let pull = &mut reply["data"]["repository"]["pullRequest"];
    pull["lastEditedAt"] = Value::Null;
    pull["editor"] = Value::Null;
    pull["includesCreatedEdit"] = false.into();
    pull["userContentEdits"]["nodes"] = Value::Array(Vec::new());
    responder.reply(200, reply.to_string());
    let history = client(&responder)
        .read_pull_body(&token(), PrNumber(7))
        .await
        .unwrap();
    assert!(history.edits.is_empty());
    assert!(history.complete);
    assert!(!history.includes_created_edit);
    assert_eq!(history.last_edited_by, None);
    assert_eq!(history.last_edited_at, None);
}

#[tokio::test]
async fn history_past_the_page_cap_is_partial() {
    let responder = Responder::start().await;
    for _ in 0..MAX_PAGES {
        responder.reply(200, BODY_EDITS_1);
    }
    let history = client(&responder)
        .read_pull_body(&token(), PrNumber(7))
        .await
        .unwrap();
    assert!(!history.complete);
    assert_eq!(history.edits.len(), 2 * MAX_PAGES as usize);
    assert_eq!(responder.requests().len(), MAX_PAGES as usize);
}

#[tokio::test]
async fn missing_or_wrong_node_is_not_found() {
    let mut pull_null_alone: Value = serde_json::from_str(PULL_NULL).unwrap();
    pull_null_alone.as_object_mut().unwrap().remove("errors");
    for reply in [NODE_NULL, NODE_OTHER_TYPE] {
        let responder = Responder::start().await;
        responder.reply(200, reply);
        let history = client(&responder)
            .read_comment(&token(), PrNumber(7), COMMENT_NODE)
            .await;
        assert!(
            matches!(history, Err(ReadError::NotFound { .. })),
            "{history:?}"
        );
    }
    for reply in [PULL_NULL.to_owned(), pull_null_alone.to_string()] {
        let responder = Responder::start().await;
        responder.reply(200, reply);
        let history = client(&responder)
            .read_pull_body(&token(), PrNumber(99))
            .await;
        assert!(
            matches!(history, Err(ReadError::NotFound { .. })),
            "{history:?}"
        );
    }
}

#[tokio::test]
async fn other_graphql_errors_are_graphql_errors() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"data":null,"errors":[{"type":"FORBIDDEN","message":"no"}]}"#,
    );
    let history = client(&responder)
        .read_pull_body(&token(), PrNumber(7))
        .await;
    assert_eq!(
        history,
        Err(ReadError::GraphQl {
            endpoint: "POST /graphql".to_owned(),
            types: vec!["FORBIDDEN".to_owned()],
        })
    );
}

#[tokio::test]
async fn a_comment_off_this_pull_request_is_not_found() {
    for reply in [COMMENT_OTHER_REPO, COMMENT_ON_ISSUE, COMMENT_OTHER_PULL] {
        let responder = Responder::start().await;
        responder.reply(200, reply);
        let history = client(&responder)
            .read_comment(&token(), PrNumber(7), COMMENT_NODE)
            .await;
        assert!(
            matches!(history, Err(ReadError::NotFound { .. })),
            "{history:?}"
        );
    }
}

#[tokio::test]
async fn the_comment_repository_is_compared_ignoring_case() {
    let responder = Responder::start().await;
    let mut reply: Value = serde_json::from_str(COMMENT_EDITS).unwrap();
    reply["data"]["node"]["repository"]["owner"]["login"] = "ACME".into();
    reply["data"]["node"]["repository"]["name"] = "Widgets".into();
    responder.reply(200, reply.to_string());
    let history = client(&responder)
        .read_comment(&token(), PrNumber(7), COMMENT_NODE)
        .await;
    assert!(history.is_ok(), "{history:?}");
}

#[tokio::test]
async fn mixed_not_found_errors_stay_graphql_errors() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"data":null,"errors":[{"type":"NOT_FOUND"},{"type":"FORBIDDEN"}]}"#,
    );
    let history = client(&responder)
        .read_pull_body(&token(), PrNumber(7))
        .await;
    assert_eq!(
        history,
        Err(ReadError::GraphQl {
            endpoint: "POST /graphql".to_owned(),
            types: vec!["NOT_FOUND".to_owned(), "FORBIDDEN".to_owned()],
        })
    );
}
