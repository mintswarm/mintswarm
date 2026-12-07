//! Closing and reopening pull requests against a scripted local server answering with
//! hand-written replies that hold only the fields the calls read: the PATCH GitHub documents,
//! the token in its header only, a refused reopen as its own outcome, GitHub's other refusals as
//! error classes, and a transient failure sent again.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::PrNumber;
use mintswarm_github::{
    Clock, ContentLimiter, Permissions, PullStateWrites, PullWriteError, ReopenOutcome,
    RetryPolicy, Token,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_pu11St4teT0kenV4lue";
const PULL_PATH: &str = "/repos/acme/widgets/pulls/42";
const OPEN: &str = r#"{"number": 42, "state": "open"}"#;
const CLOSED: &str = r#"{"number": 42, "state": "closed"}"#;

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

fn client(responder: &Responder) -> PullStateWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    PullStateWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts())
}

/// The JSON body of a request.
fn body(request: &Request) -> serde_json::Value {
    serde_json::from_str(&request.body).unwrap()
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
fn pull_state_permissions_are_writing_pull_requests() {
    assert_eq!(
        PullStateWrites::permissions(),
        Permissions::write(["pull_requests"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn a_close_patches_the_state_with_the_token() {
    let responder = Responder::start().await;
    responder.reply(200, CLOSED);
    let closed = client(&responder).close(&token(), PrNumber(42)).await;
    assert_eq!(closed, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, PULL_PATH);
    assert_eq!(body(&requests[0]), serde_json::json!({ "state": "closed" }));
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_reopen_is_reopened() {
    let responder = Responder::start().await;
    responder.reply(200, OPEN);
    let reopened = client(&responder).reopen(&token(), PrNumber(42)).await;
    assert_eq!(reopened, Ok(ReopenOutcome::Reopened));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, PULL_PATH);
    assert_eq!(body(&requests[0]), serde_json::json!({ "state": "open" }));
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_refused_reopen_is_refused() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"scripted"}"#);
    let reopened = client(&responder).reopen(&token(), PrNumber(42)).await;
    assert_eq!(reopened, Ok(ReopenOutcome::Refused));
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn reopen_failures_keep_their_class() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"scripted"}"#);
    let reopened = client(&responder).reopen(&token(), PrNumber(42)).await;
    assert!(
        matches!(reopened, Err(PullWriteError::NotFound { .. })),
        "{reopened:?}"
    );

    let responder = Responder::start().await;
    responder.reply(403, r#"{"message":"scripted"}"#);
    let reopened = client(&responder).reopen(&token(), PrNumber(42)).await;
    assert!(
        matches!(reopened, Err(PullWriteError::Refused { .. })),
        "{reopened:?}"
    );
}

#[tokio::test]
async fn a_close_failure_keeps_its_class() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"scripted"}"#);
    let closed = client(&responder).close(&token(), PrNumber(42)).await;
    assert!(
        matches!(closed, Err(PullWriteError::Unprocessable { .. })),
        "{closed:?}"
    );
}

#[tokio::test]
async fn a_transient_failure_is_sent_again() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(200, CLOSED);
    let closed = client(&responder).close(&token(), PrNumber(42)).await;
    assert_eq!(closed, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.method == "PATCH" && r.path == PULL_PATH)
    );
}
