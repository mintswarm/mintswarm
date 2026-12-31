//! The request observer over a scripted local server: a rate-limited request gives it the
//! limit's resource, from the `x-ratelimit-resource` header or, without one, the request's own
//! API's.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::{Arc, Mutex, PoisonError};

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::observe::{
    self, Observed, Operation, Outcome, RateResource, RequestObserver,
};
use mintswarm_github::{GitHubReads, Kinds, RetryPolicy, Token};
use support::Responder;

fn token() -> Token {
    Token::new("ghs_0bserverT0kenV4lue".to_owned(), 0)
}

/// A client that makes one attempt per call, so each call is one observation.
fn client(responder: &Responder) -> GitHubReads {
    GitHubReads::new(
        &responder.base,
        "acme",
        "widgets",
        Kinds::issue_types([]),
        Vec::new(),
        Login("bee[bot]".to_owned()),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    })
}

/// An observer that keeps what it is given.
#[derive(Default)]
struct Recording(Mutex<Vec<Observed>>);

impl RequestObserver for Recording {
    fn observe(&self, observed: &Observed) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(*observed);
    }
}

/// The one observation a REST read of an issue makes against the queued reply.
async fn observed_rest(responder: &Responder) -> Observed {
    let client = client(responder);
    let recording = Arc::new(Recording::default());
    let result = observe::scope(
        recording.clone(),
        client.read_issue_alone(&token(), IssueNumber(180)),
    )
    .await;
    assert!(result.is_err(), "a rate limit is not a reply");
    let seen = recording
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    seen[0]
}

#[tokio::test]
async fn a_named_resource_is_given_to_the_observer() {
    let responder = Responder::start().await;
    responder.reply_with(
        403,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-resource", "search"),
        ],
        r#"{"message":"API rate limit exceeded"}"#,
    );
    let seen = observed_rest(&responder).await;
    assert_eq!(seen.operation, Operation::Rest);
    assert_eq!(seen.outcome, Outcome::RateLimited);
    assert_eq!(seen.resource, Some(RateResource::Search));
}

#[tokio::test]
async fn a_rest_limit_without_the_header_is_core() {
    let responder = Responder::start().await;
    responder.reply(429, r#"{"message":"slow down"}"#);
    let seen = observed_rest(&responder).await;
    assert_eq!(seen.operation, Operation::Rest);
    assert_eq!(seen.outcome, Outcome::RateLimited);
    assert_eq!(seen.resource, Some(RateResource::Core));
}

#[tokio::test]
async fn an_unknown_resource_is_other() {
    let responder = Responder::start().await;
    responder.reply_with(
        429,
        &[("x-ratelimit-resource", "something_new")],
        r#"{"message":"slow down"}"#,
    );
    let seen = observed_rest(&responder).await;
    assert_eq!(seen.outcome, Outcome::RateLimited);
    assert_eq!(seen.resource, Some(RateResource::Other));
}

#[tokio::test]
async fn a_graphql_limit_without_the_header_is_graphql() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#,
    );
    let client = client(&responder);
    let recording = Arc::new(Recording::default());
    let result = observe::scope(
        recording.clone(),
        client.read_body_edited_reply(&token(), IssueNumber(180)),
    )
    .await;
    assert!(result.is_err(), "a rate limit is not a reply");
    let seen = recording
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].operation, Operation::Graphql);
    assert_eq!(seen[0].outcome, Outcome::RateLimited);
    assert_eq!(seen[0].resource, Some(RateResource::Graphql));
}

#[tokio::test]
async fn a_success_carries_no_resource() {
    let responder = Responder::start().await;
    responder.reply_with(
        200,
        &[("x-ratelimit-resource", "core")],
        include_str!("fixtures/reads/issue.json"),
    );
    let client = client(&responder);
    let recording = Arc::new(Recording::default());
    observe::scope(
        recording.clone(),
        client.read_issue_alone(&token(), IssueNumber(180)),
    )
    .await
    .unwrap();
    let seen = recording
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].outcome, Outcome::Success);
    assert_eq!(seen[0].resource, None);
}
