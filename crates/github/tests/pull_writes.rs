//! Opening and labelling pull requests against a scripted local server: one open, an ambiguous
//! create answered by the probe, a probe that finds nothing, a refused head, and labels; and
//! requesting reviewers: the request sent, a retry after an ambiguous attempt, a refused login
//! and an answer of another shape.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    Clock, ContentLimiter, Exhausted, Failure, OpenedPull, PullWriteError, PullWrites, RetryPolicy,
    Token,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_pu11T0kenV4lue";
const CREATED: &str =
    r#"{"number": 42, "html_url": "https://github.com/acme/widgets/pull/42", "state": "open"}"#;
const PULLS_PATH: &str = "/repos/acme/widgets/pulls";
const PROBE_PATH: &str =
    "/repos/acme/widgets/pulls?state=open&head=acme%3Amintswarm%2Fglossary-x&base=master";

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

fn client(responder: &Responder) -> PullWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    PullWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts())
}

fn head() -> BranchName {
    BranchName("mintswarm/glossary-x".to_owned())
}

fn base() -> BranchName {
    BranchName("master".to_owned())
}

fn opened() -> OpenedPull {
    OpenedPull {
        number: PrNumber(42),
        url: "https://github.com/acme/widgets/pull/42".to_owned(),
    }
}

fn posts(requests: &[Request]) -> usize {
    requests.iter().filter(|r| r.method == "POST").count()
}

#[tokio::test]
async fn a_pull_request_is_opened_once() {
    let responder = Responder::start().await;
    responder.reply(201, CREATED);
    let pull = client(&responder)
        .open(&token(), &head(), &base(), "docs: glossary", "Body.", false)
        .await;
    assert_eq!(pull, Ok(opened()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, PULLS_PATH);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(sent["head"], "mintswarm/glossary-x");
    assert_eq!(sent["base"], "master");
    assert_eq!(sent["draft"], false);
}

#[tokio::test]
async fn open_sends_the_draft_flag() {
    let responder = Responder::start().await;
    responder.reply(201, CREATED);
    let pull = client(&responder)
        .open(&token(), &head(), &base(), "docs: glossary", "Body.", true)
        .await;
    assert_eq!(pull, Ok(opened()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(sent["draft"], true);
}

#[tokio::test]
async fn an_ambiguous_create_is_answered_by_the_probe() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, format!("[{CREATED}]"));
    let pull = client(&responder)
        .open(&token(), &head(), &base(), "docs: glossary", "Body.", false)
        .await;
    assert_eq!(pull, Ok(opened()));
    let requests = responder.requests();
    assert_eq!(posts(&requests), 1);
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, PROBE_PATH);
}

#[tokio::test]
async fn a_probe_that_finds_nothing_opens_again() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, "[]");
    responder.reply(201, CREATED);
    let pull = client(&responder)
        .open(&token(), &head(), &base(), "docs: glossary", "Body.", false)
        .await;
    assert_eq!(pull, Ok(opened()));
    assert_eq!(posts(&responder.requests()), 2);
}

#[tokio::test]
async fn an_unprocessable_head_is_its_own_error() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    let pull = client(&responder)
        .open(&token(), &head(), &base(), "docs: glossary", "Body.", false)
        .await;
    assert!(
        matches!(pull, Err(PullWriteError::Unprocessable { .. })),
        "{pull:?}"
    );
}

#[tokio::test]
async fn labels_are_added() {
    let responder = Responder::start().await;
    responder.reply(200, r#"[{"name":"mintswarm:glossary"}]"#);
    let added = client(&responder)
        .add_labels(&token(), PrNumber(42), &["mintswarm:glossary"])
        .await;
    assert_eq!(added, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests[0].path, "/repos/acme/widgets/issues/42/labels");
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(sent["labels"][0], "mintswarm:glossary");
}

const REVIEWERS_PATH: &str = "/repos/acme/widgets/pulls/42/requested_reviewers";
const REQUESTED: &str = r#"{"number": 42, "requested_reviewers": [{"login": "alice"}, {"login": "Bob"}], "requested_teams": []}"#;

fn reviewers() -> Vec<Login> {
    vec![Login("alice".to_owned()), Login("bob".to_owned())]
}

#[tokio::test]
async fn reviewers_are_requested_and_the_answer_read() {
    let responder = Responder::start().await;
    responder.reply(201, REQUESTED);
    let requested = client(&responder)
        .request_reviewers(&token(), PrNumber(42), &reviewers())
        .await;
    assert_eq!(
        requested,
        Ok(vec![Login("alice".to_owned()), Login("Bob".to_owned())])
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, REVIEWERS_PATH);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(sent, serde_json::json!({ "reviewers": ["alice", "bob"] }));
}

#[tokio::test]
async fn a_review_request_is_sent_again_after_an_ambiguous_attempt() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(201, REQUESTED);
    let requested = client(&responder)
        .request_reviewers(&token(), PrNumber(42), &reviewers())
        .await;
    assert!(requested.is_ok(), "{requested:?}");
    let requests = responder.requests();
    assert_eq!(posts(&requests), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.path == REVIEWERS_PATH)
    );
}

#[tokio::test]
async fn a_refused_reviewer_is_unprocessable() {
    let responder = Responder::start().await;
    responder.reply(
        422,
        r#"{"message":"Reviews may only be requested from collaborators."}"#,
    );
    let requested = client(&responder)
        .request_reviewers(&token(), PrNumber(42), &reviewers())
        .await;
    assert!(
        matches!(requested, Err(PullWriteError::Unprocessable { .. })),
        "{requested:?}"
    );
}

#[tokio::test]
async fn a_review_answer_of_another_shape_is_unexpected() {
    for body in [
        r#"{"number": 42}"#,
        r#"{"requested_reviewers": [{"id": 1}]}"#,
        "not json",
    ] {
        let responder = Responder::start().await;
        responder.reply(201, body);
        let requested = client(&responder)
            .request_reviewers(&token(), PrNumber(42), &reviewers())
            .await;
        assert!(
            matches!(requested, Err(PullWriteError::Unexpected { .. })),
            "{body}: {requested:?}"
        );
    }
}

#[tokio::test]
async fn a_long_pause_ends_the_next_writes_unsent() {
    let responder = Responder::start().await;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    limiter.pause(Duration::from_secs(600));
    let client = PullWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts());
    let token = token();
    let sent = tokio::time::timeout(Duration::from_secs(5), async {
        [
            client
                .open(&token, &head(), &base(), "a title", "a body", false)
                .await
                .map(|_| ()),
            client
                .add_labels(&token, PrNumber(42), &["mintswarm"])
                .await,
            client
                .request_reviewers(&token, PrNumber(42), &reviewers())
                .await
                .map(|_| ()),
        ]
    })
    .await
    .expect("a write waited for the limiter's pause");
    for result in sent {
        assert!(
            matches!(
                result,
                Err(PullWriteError::Exhausted(Exhausted {
                    attempts: 0,
                    last: Failure::RateLimited { wait: Some(_) },
                    ..
                }))
            ),
            "{result:?}"
        );
    }
    assert!(responder.requests().is_empty());
}
