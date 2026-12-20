//! Adding and removing labels against a scripted local server answering with hand-written
//! replies that hold only the fields the writes read: the requests GitHub documents, the token
//! in its header only, a missing label told from a missing item, a retried add and a refusal.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{
    Clock, ContentLimiter, Exhausted, Failure, LabelWrites, Permissions, RetryPolicy, Token,
    WriteError,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_1abe1sT0kenV4lue";
const LABELS_PATH: &str = "/repos/acme/widgets/issues/7/labels";
const LABELS_READ_PATH: &str = "/repos/acme/widgets/issues/7/labels?per_page=100&page=1";
const LABEL: &str = "mintswarm:glossary";
const BOTH: &str = r#"[{"name":"mintswarm:glossary"},{"name":"component:docs"}]"#;
const REMAINING: &str = r#"[{"name":"component:docs"}]"#;

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn two_attempts() -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    }
}

fn client(responder: &Responder) -> LabelWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    LabelWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts())
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

/// No request shows the token outside its `authorization` header.
fn assert_token_only_in_authorization(requests: &[Request]) {
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert!(!request.path.contains(TOKEN));
        assert!(!request.body.contains(TOKEN));
        for (name, value) in &request.headers {
            assert!(name == "authorization" || !value.contains(TOKEN), "{name}");
        }
    }
}

#[test]
fn label_permissions_are_the_labels_function() {
    assert_eq!(
        LabelWrites::permissions(),
        Permissions::write(["issues"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn labels_are_added_with_the_token() {
    let responder = Responder::start().await;
    responder.reply(200, BOTH);
    let added = client(&responder)
        .add(&token(), IssueNumber(7), &[LABEL, "component:docs"])
        .await;
    assert_eq!(added, Ok(names(&[LABEL, "component:docs"])));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, LABELS_PATH);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({ "labels": [LABEL, "component:docs"] })
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_label_is_removed_with_the_token() {
    let responder = Responder::start().await;
    responder.reply(200, REMAINING);
    let removed = client(&responder)
        .remove(&token(), IssueNumber(7), LABEL)
        .await;
    assert_eq!(removed, Ok(names(&["component:docs"])));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "DELETE");
    assert_eq!(
        requests[0].path,
        "/repos/acme/widgets/issues/7/labels/mintswarm%3Aglossary"
    );
    assert!(requests[0].body.is_empty());
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn labels_on_a_pull_request_use_its_number() {
    let responder = Responder::start().await;
    responder.reply(200, BOTH);
    responder.reply(200, REMAINING);
    let client = client(&responder);
    // Pull request 42 is issue 42.
    let added = client.add(&token(), IssueNumber(42), &[LABEL]).await;
    assert!(added.is_ok(), "{added:?}");
    let removed = client.remove(&token(), IssueNumber(42), LABEL).await;
    assert!(removed.is_ok(), "{removed:?}");
    let requests = responder.requests();
    assert_eq!(requests[0].path, "/repos/acme/widgets/issues/42/labels");
    assert_eq!(
        requests[1].path,
        "/repos/acme/widgets/issues/42/labels/mintswarm%3Aglossary"
    );
}

#[tokio::test]
async fn a_missing_label_counts_as_removed() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"scripted"}"#);
    responder.reply(200, REMAINING);
    let removed = client(&responder)
        .remove(&token(), IssueNumber(7), LABEL)
        .await;
    assert_eq!(removed, Ok(names(&["component:docs"])));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, LABELS_READ_PATH);
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_label_still_listed_keeps_the_remove_error() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"scripted"}"#);
    responder.reply(200, BOTH);
    let removed = client(&responder)
        .remove(&token(), IssueNumber(7), LABEL)
        .await;
    assert!(
        matches!(removed, Err(WriteError::NotFound { .. })),
        "{removed:?}"
    );
}

#[tokio::test]
async fn a_missing_item_is_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"scripted"}"#);
    responder.reply(404, r#"{"message":"scripted"}"#);
    let removed = client(&responder)
        .remove(&token(), IssueNumber(7), LABEL)
        .await;
    assert!(
        matches!(removed, Err(WriteError::NotFound { .. })),
        "{removed:?}"
    );
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn an_ambiguous_add_is_retried() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, BOTH);
    let added = client(&responder)
        .add(&token(), IssueNumber(7), &[LABEL])
        .await;
    assert_eq!(added, Ok(names(&[LABEL, "component:docs"])));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.method == "POST"));
}

#[tokio::test]
async fn a_long_pause_ends_the_next_write_unsent() {
    let responder = Responder::start().await;
    responder.reply_with(429, &[("retry-after", "600")], "{}");
    let client = client(&responder);
    let first = client.add(&token(), IssueNumber(7), &[LABEL]).await;
    assert!(matches!(first, Err(WriteError::Exhausted(_))), "{first:?}");
    let second = tokio::time::timeout(
        Duration::from_secs(5),
        client.remove(&token(), IssueNumber(7), LABEL),
    )
    .await
    .expect("the remove waited for the limiter's pause");
    assert!(
        matches!(
            second,
            Err(WriteError::Exhausted(Exhausted {
                attempts: 0,
                last: Failure::RateLimited { wait: Some(_) },
                ..
            }))
        ),
        "{second:?}"
    );
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_refusal_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, r#"{"message":"scripted"}"#);
    let added = client(&responder)
        .add(&token(), IssueNumber(7), &[LABEL])
        .await;
    assert!(
        matches!(added, Err(WriteError::Refused { .. })),
        "{added:?}"
    );
}

#[tokio::test]
async fn a_reply_that_is_no_label_list_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"name":"mintswarm:glossary"}"#);
    let added = client(&responder)
        .add(&token(), IssueNumber(7), &[LABEL])
        .await;
    assert!(
        matches!(added, Err(WriteError::Unexpected { .. })),
        "{added:?}"
    );
}
