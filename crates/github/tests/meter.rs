//! The meter over a scripted local server: requests with their retries, 304 replies, one quota
//! per resource, replies without the headers, and nothing counted outside a scope.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    CORE_RESOURCE, GRAPHQL_RESOURCE, GitHubReads, Kinds, Meter, Metered, Quota, RetryPolicy, Token,
};
use support::Responder;

const ISSUE: &str = include_str!("fixtures/reads/issue.json");
const EDITED: &str = r#"{"data":{"repository":{"issue":{"lastEditedAt":"2026-12-01T10:00:00Z"}}}}"#;

fn token() -> Token {
    Token::new("ghs_m3terT0kenV4lue".to_owned(), 0)
}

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
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    })
}

fn quota(remaining: u64, limit: Option<u64>) -> Quota {
    Quota { remaining, limit }
}

/// The rate limit headers of `resource`.
fn headers<'a>(remaining: &'a str, resource: &'a str) -> [(&'a str, &'a str); 4] {
    [
        ("etag", "\"v1\""),
        ("x-ratelimit-remaining", remaining),
        ("x-ratelimit-limit", "5000"),
        ("x-ratelimit-resource", resource),
    ]
}

#[tokio::test]
async fn retries_and_304_replies_are_counted_and_the_lowest_quota_is_kept() {
    let responder = Responder::start().await;
    responder.reply(502, "{}");
    responder.reply_with(200, &headers("4990", CORE_RESOURCE), ISSUE);
    responder.reply_with(304, &headers("4995", CORE_RESOURCE), "");
    let client = client(&responder);
    let meter = Meter::new();
    meter
        .scope(async {
            for _ in 0..2 {
                client
                    .read_issue_alone(&token(), IssueNumber(180))
                    .await
                    .unwrap();
            }
        })
        .await;
    assert_eq!(responder.requests().len(), 3);
    assert_eq!(
        meter.read(),
        Metered {
            rest: 3,
            graphql: 0,
            not_modified: 1,
            quotas: [(CORE_RESOURCE.to_owned(), quota(4990, Some(5000)))].into(),
        }
    );
}

#[tokio::test]
async fn rest_and_graphql_have_quotas_of_their_own() {
    let responder = Responder::start().await;
    responder.reply_with(200, &headers("7", CORE_RESOURCE), ISSUE);
    responder.reply_with(200, &headers("4321", GRAPHQL_RESOURCE), EDITED);
    let client = client(&responder);
    let meter = Meter::new();
    meter
        .scope(async {
            let issue = IssueNumber(180);
            client
                .read_issue_alone(&token(), issue.clone())
                .await
                .unwrap();
            client
                .read_body_edited_reply(&token(), issue)
                .await
                .unwrap();
        })
        .await;
    let read = meter.read();
    assert_eq!((read.rest, read.graphql), (1, 1));
    assert_eq!(
        read.quotas,
        [
            (CORE_RESOURCE.to_owned(), quota(7, Some(5000))),
            (GRAPHQL_RESOURCE.to_owned(), quota(4321, Some(5000))),
        ]
        .into()
    );
}

#[tokio::test]
async fn a_reply_without_the_headers_counts_and_names_no_quota() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE);
    responder.reply_with(200, &[("x-ratelimit-remaining", "12")], EDITED);
    let client = client(&responder);
    let meter = Meter::new();
    let issue = IssueNumber(180);
    meter
        .scope(client.read_issue_alone(&token(), issue.clone()))
        .await
        .unwrap();
    assert!(meter.read().quotas.is_empty());
    meter
        .scope(client.read_body_edited_reply(&token(), issue))
        .await
        .unwrap();
    let read = meter.read();
    assert_eq!((read.rest, read.graphql), (1, 1));
    // A count with no resource belongs to the API that was asked.
    assert_eq!(
        read.quotas,
        [(GRAPHQL_RESOURCE.to_owned(), quota(12, None))].into()
    );
}

#[tokio::test]
async fn nothing_outside_the_scope_is_counted() {
    let responder = Responder::start().await;
    responder.reply_with(200, &headers("9", CORE_RESOURCE), ISSUE);
    let meter = Meter::new();
    meter.scope(async {}).await;
    client(&responder)
        .read_issue_alone(&token(), IssueNumber(180))
        .await
        .unwrap();
    assert_eq!(responder.requests().len(), 1);
    assert_eq!(meter.read(), Metered::default());
}
