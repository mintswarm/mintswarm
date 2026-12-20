//! Replying in a review thread and resolving it against a scripted local server: one GraphQL
//! request of both mutations, GitHub's answer checked for the resolved thread, its refusals
//! classed, and an ambiguous attempt answered by the thread probe.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_github::{
    Clock, ContentLimiter, Exhausted, Failure, PullWriteError, PullWrites, RetryPolicy, Token,
};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghs_thr3adT0kenV4lue";
const THREAD: &str = "PRRT_kwDOAbCdEs5AAAAC";
const BODY: &str = "Fixed in 0123456789abcdef0123456789abcdef01234567 (address round 2).";
const RESOLVED: &str = r#"{"data": {"addPullRequestReviewThreadReply": {"comment": {"id": "PRRC_1"}},
    "resolveReviewThread": {"thread": {"isResolved": true}}}}"#;

/// The thread as the call's first read finds it: open, its last comment the finding.
const OPEN: &str = r#"{"data": {"node": {"isResolved": false, "comments": {"nodes": [{"body": "**F1 · major** (round 2)"}]}}}}"#;

/// The thread with `BODY` as its last comment, resolved or not.
fn answered(resolved: bool) -> String {
    format!(
        r#"{{"data": {{"node": {{"isResolved": {resolved}, "comments": {{"nodes": [{{"body": "{BODY}"}}]}}}}}}}}"#
    )
}

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder, attempts: u32) -> PullWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    PullWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn body_of(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn is_mutation(request: &Request) -> bool {
    body_of(request)["query"]
        .as_str()
        .is_some_and(|query| query.starts_with("mutation"))
}

#[tokio::test]
async fn one_request_replies_and_resolves() {
    let responder = Responder::start().await;
    responder.reply(200, OPEN);
    responder.reply(200, RESOLVED);
    let done = client(&responder, 1)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert_eq!(done, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    // The first is the read of the thread, the second the one request of both mutations.
    assert!(!is_mutation(&requests[0]));
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/graphql");
    assert_eq!(
        requests[1].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    let sent = body_of(&requests[1]);
    let query = sent["query"].as_str().unwrap();
    assert!(query.contains("addPullRequestReviewThreadReply"), "{query}");
    assert!(query.contains("resolveReviewThread"), "{query}");
    assert_eq!(sent["variables"]["thread"], THREAD);
    assert_eq!(sent["variables"]["body"], BODY);
}

#[tokio::test]
async fn an_answer_without_the_thread_resolved_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, OPEN);
    responder.reply(
        200,
        r#"{"data": {"resolveReviewThread": {"thread": {"isResolved": false}}}}"#,
    );
    let done = client(&responder, 1)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert!(
        matches!(done, Err(PullWriteError::Unexpected { .. })),
        "{done:?}"
    );
}

#[tokio::test]
async fn graphql_refusals_are_classed() {
    for (kind, refused) in [("FORBIDDEN", true), ("NOT_FOUND", false)] {
        let responder = Responder::start().await;
        responder.reply(200, OPEN);
        responder.reply(
            200,
            format!(r#"{{"data": null, "errors": [{{"type": "{kind}", "message": "no"}}]}}"#),
        );
        let done = client(&responder, 1)
            .reply_and_resolve(&token(), THREAD, BODY)
            .await;
        if refused {
            assert!(
                matches!(done, Err(PullWriteError::Refused { .. })),
                "{done:?}"
            );
        } else {
            assert!(
                matches!(done, Err(PullWriteError::NotFound { .. })),
                "{done:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_refused_status_is_classed_as_every_pull_request_write() {
    let responder = Responder::start().await;
    responder.reply(200, OPEN);
    responder.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let done = client(&responder, 1)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert!(
        matches!(done, Err(PullWriteError::Refused { .. })),
        "{done:?}"
    );
}

#[tokio::test]
async fn an_ambiguous_attempt_that_landed_is_not_sent_again() {
    let responder = Responder::start().await;
    responder.reply(200, OPEN);
    responder.reply(502, "{}");
    responder.reply(200, answered(true));
    let done = client(&responder, 2)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert_eq!(done, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 3);
    assert!(!is_mutation(&requests[0]));
    assert!(is_mutation(&requests[1]));
    assert!(!is_mutation(&requests[2]));
    assert_eq!(body_of(&requests[2])["variables"]["thread"], THREAD);
}

#[tokio::test]
async fn an_ambiguous_attempt_that_did_not_land_is_sent_again() {
    let responder = Responder::start().await;
    responder.reply(200, OPEN);
    responder.reply(502, "{}");
    responder.reply(
        200,
        r#"{"data": {"node": {"isResolved": false, "comments": {"nodes": [{"body": "**F1 · major**"}]}}}}"#,
    );
    responder.reply(200, RESOLVED);
    let done = client(&responder, 2)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert_eq!(done, Ok(()));
    let mutations = responder
        .requests()
        .iter()
        .filter(|request| is_mutation(request))
        .count();
    assert_eq!(mutations, 2);
}

#[tokio::test]
async fn a_rerun_after_the_reply_landed_only_resolves() {
    // The reply landed but the resolve was refused: a rerun resolves and posts no second reply.
    let responder = Responder::start().await;
    responder.reply(200, answered(false));
    responder.reply(
        200,
        r#"{"data": {"resolveReviewThread": {"thread": {"isResolved": true}}}}"#,
    );
    let done = client(&responder, 1)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert_eq!(done, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    let query = body_of(&requests[1])["query"].as_str().unwrap().to_owned();
    assert!(query.contains("resolveReviewThread"), "{query}");
    assert!(
        !query.contains("addPullRequestReviewThreadReply"),
        "{query}"
    );
    assert_eq!(body_of(&requests[1])["variables"]["thread"], THREAD);
}

#[tokio::test]
async fn a_rerun_after_both_landed_sends_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, answered(true));
    let done = client(&responder, 1)
        .reply_and_resolve(&token(), THREAD, BODY)
        .await;
    assert_eq!(done, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert!(!is_mutation(&requests[0]));
}

#[tokio::test]
async fn a_long_pause_ends_the_reply_unsent() {
    let responder = Responder::start().await;
    // The thread is open and its last comment is another one, so both mutations are due.
    responder.reply(200, OPEN);
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    limiter.pause(Duration::from_secs(600));
    let client = PullWrites::new(&responder.base, "acme", "widgets", limiter).unwrap();
    let replied = tokio::time::timeout(
        Duration::from_secs(5),
        client.reply_and_resolve(&token(), THREAD, BODY),
    )
    .await
    .expect("the reply waited for the limiter's pause");
    assert!(
        matches!(
            replied,
            Err(PullWriteError::Exhausted(Exhausted {
                attempts: 0,
                last: Failure::RateLimited { wait: Some(_) },
                ..
            }))
        ),
        "{replied:?}"
    );
    assert!(!responder.requests().iter().any(is_mutation));
}
