//! Submitting reviews against a scripted local server answering with hand-written replies that
//! hold only the fields the submission reads: the request GitHub documents for each event, the
//! token in its header only, line comments sent in the one review, an ambiguous submission
//! answered by the probe, probes that find another author's or another body's review, and
//! GitHub's refusals as error classes; and
//! dismissing reviews: the PUT GitHub documents with the given message, and an ambiguous
//! dismissal settled by one read of the review.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{Login, Review};
use mintswarm_github::{
    Clock, ContentLimiter, DiffSide, Exhausted, Failure, LineComment, Permissions, PullWriteError,
    RetryPolicy, ReviewEvent, ReviewWrites, Token,
};
use support::{Request, Responder};

const TOKEN: &str = "ghu_rev1ewT0kenV4lue";
const REVIEWS_PATH: &str = "/repos/acme/widgets/pulls/42/reviews";
const PROBE_PATH: &str = "/repos/acme/widgets/pulls/42/reviews?per_page=100&page=1";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const AUTHOR: &str = "octo-reviewer";
const BODY: &str = "Looks right.";
const URL: &str = "https://github.com/acme/widgets/pull/42#pullrequestreview-80";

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

fn client(responder: &Responder) -> ReviewWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    ReviewWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts())
}

/// A review as GitHub lists or returns it, with only the fields read.
fn review_json(id: u64, login: &str, body: &str, state: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "user": { "login": login, "type": "User" },
        "body": body,
        "state": state,
        "submitted_at": "2026-12-07T10:00:00Z",
        "commit_id": COMMIT,
        "html_url": URL,
    })
}

fn review(id: u64, state: &str) -> Review {
    Review {
        id,
        author: Login(AUTHOR.to_owned()),
        state: state.to_owned(),
        submitted_at: Some("2026-12-07T10:00:00Z".to_owned()),
        commit: Some(RevId(COMMIT.to_owned())),
        url: URL.to_owned(),
        author_is_bot: false,
        body: BODY.to_owned(),
    }
}

async fn submit(responder: &Responder, event: ReviewEvent) -> Result<Review, PullWriteError> {
    client(responder)
        .submit(
            &token(),
            PrNumber(42),
            &RevId(COMMIT.to_owned()),
            event,
            BODY,
            &[],
            &Login(AUTHOR.to_owned()),
        )
        .await
}

fn posts(requests: &[Request]) -> usize {
    requests.iter().filter(|r| r.method == "POST").count()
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

/// Submitting and dismissing alike ask for writing pull requests.
#[test]
fn review_permissions_are_the_reviews_function() {
    assert_eq!(
        ReviewWrites::permissions(),
        Permissions::write(["pull_requests"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn a_review_is_submitted_with_the_token() {
    let responder = Responder::start().await;
    responder.reply(200, review_json(80, AUTHOR, BODY, "APPROVED").to_string());
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert_eq!(submitted, Ok(review(80, "APPROVED")));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, REVIEWS_PATH);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({ "commit_id": COMMIT, "body": BODY, "event": "APPROVE" })
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn each_event_is_sent_as_documented() {
    for (event, sent, state) in [
        (
            ReviewEvent::RequestChanges,
            "REQUEST_CHANGES",
            "CHANGES_REQUESTED",
        ),
        (ReviewEvent::Comment, "COMMENT", "COMMENTED"),
    ] {
        let responder = Responder::start().await;
        responder.reply(200, review_json(81, AUTHOR, BODY, state).to_string());
        let submitted = submit(&responder, event).await;
        assert_eq!(submitted, Ok(review(81, state)));
        let requests = responder.requests();
        let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        assert_eq!(body["event"], sent);
    }
}

#[tokio::test]
async fn line_comments_are_sent_in_the_one_review() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        review_json(82, AUTHOR, BODY, "CHANGES_REQUESTED").to_string(),
    );
    let comments = [
        LineComment {
            path: "src/gear.rs".to_owned(),
            line: 12,
            side: DiffSide::Right,
            body: "The gear slips.".to_owned(),
        },
        LineComment {
            path: "docs/gear.md".to_owned(),
            line: 3,
            side: DiffSide::Right,
            body: "Say which gear.".to_owned(),
        },
    ];
    let submitted = client(&responder)
        .submit(
            &token(),
            PrNumber(42),
            &RevId(COMMIT.to_owned()),
            ReviewEvent::RequestChanges,
            BODY,
            &comments,
            &Login(AUTHOR.to_owned()),
        )
        .await;
    assert_eq!(submitted, Ok(review(82, "CHANGES_REQUESTED")));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({
            "commit_id": COMMIT,
            "body": BODY,
            "event": "REQUEST_CHANGES",
            "comments": [
                { "path": "src/gear.rs", "line": 12, "side": "RIGHT", "body": "The gear slips." },
                { "path": "docs/gear.md", "line": 3, "side": "RIGHT", "body": "Say which gear." },
            ],
        })
    );
}

#[tokio::test]
async fn an_ambiguous_submit_is_answered_by_the_probe() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let listed = serde_json::json!([
        review_json(79, "someone-else", "Earlier.", "COMMENTED"),
        review_json(80, AUTHOR, BODY, "APPROVED"),
    ]);
    responder.reply(200, listed.to_string());
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert_eq!(submitted, Ok(review(80, "APPROVED")));
    let requests = responder.requests();
    assert_eq!(posts(&requests), 1);
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, PROBE_PATH);
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_probe_ignores_another_authors_review() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let listed = serde_json::json!([review_json(79, "someone-else", BODY, "APPROVED")]);
    responder.reply(200, listed.to_string());
    responder.reply(200, review_json(80, AUTHOR, BODY, "APPROVED").to_string());
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert_eq!(submitted, Ok(review(80, "APPROVED")));
    assert_eq!(posts(&responder.requests()), 2);
}

#[tokio::test]
async fn a_probe_ignores_another_body() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let listed = serde_json::json!([review_json(79, AUTHOR, "Another body.", "APPROVED")]);
    responder.reply(200, listed.to_string());
    responder.reply(200, review_json(80, AUTHOR, BODY, "APPROVED").to_string());
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert_eq!(submitted, Ok(review(80, "APPROVED")));
    assert_eq!(posts(&responder.requests()), 2);
}

#[tokio::test]
async fn a_probe_that_finds_nothing_submits_again() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, "[]");
    responder.reply(200, review_json(80, AUTHOR, BODY, "APPROVED").to_string());
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert_eq!(submitted, Ok(review(80, "APPROVED")));
    assert_eq!(posts(&responder.requests()), 2);
}

#[tokio::test]
async fn a_reply_without_an_id_is_unexpected() {
    let responder = Responder::start().await;
    let mut reply = review_json(80, AUTHOR, BODY, "APPROVED");
    reply.as_object_mut().unwrap().remove("id");
    responder.reply(200, reply.to_string());
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert!(
        matches!(submitted, Err(PullWriteError::Unexpected { .. })),
        "{submitted:?}"
    );
}

#[tokio::test]
async fn an_unprocessable_review_is_its_own_error() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"scripted"}"#);
    let submitted = submit(&responder, ReviewEvent::Approve).await;
    assert!(
        matches!(submitted, Err(PullWriteError::Unprocessable { .. })),
        "{submitted:?}"
    );
}

#[tokio::test]
async fn a_refusal_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, r#"{"message":"scripted"}"#);
    let submitted = submit(&responder, ReviewEvent::Comment).await;
    assert!(
        matches!(submitted, Err(PullWriteError::Refused { .. })),
        "{submitted:?}"
    );
}

const DISMISSAL_PATH: &str = "/repos/acme/widgets/pulls/42/reviews/77/dismissals";
const REVIEW_PATH: &str = "/repos/acme/widgets/pulls/42/reviews/77";
const MESSAGE: &str = "Superseded by the new head.";

async fn dismiss(responder: &Responder) -> Result<Review, PullWriteError> {
    client(responder)
        .dismiss(&token(), PrNumber(42), 77, MESSAGE)
        .await
}

#[tokio::test]
async fn a_dismissal_sends_the_message_for_the_review() {
    let responder = Responder::start().await;
    responder.reply(200, review_json(77, AUTHOR, BODY, "DISMISSED").to_string());
    let dismissed = dismiss(&responder).await;
    assert_eq!(dismissed, Ok(review(77, "DISMISSED")));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PUT");
    assert_eq!(requests[0].path, DISMISSAL_PATH);
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({ "message": MESSAGE, "event": "DISMISS" })
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn an_undismissable_review_is_unprocessable() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"scripted"}"#);
    let dismissed = dismiss(&responder).await;
    assert!(
        matches!(dismissed, Err(PullWriteError::Unprocessable { .. })),
        "{dismissed:?}"
    );
    // A refusal after no ambiguous attempt reads nothing.
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn an_ambiguous_dismissal_of_a_dismissed_review_returns_it() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(422, r#"{"message":"scripted"}"#);
    responder.reply(200, review_json(77, AUTHOR, BODY, "DISMISSED").to_string());
    let dismissed = dismiss(&responder).await;
    assert_eq!(dismissed, Ok(review(77, "DISMISSED")));
    let requests = responder.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].method, "PUT");
    assert_eq!(requests[2].method, "GET");
    assert_eq!(requests[2].path, REVIEW_PATH);
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn an_ambiguous_dismissal_of_a_standing_review_keeps_its_error() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(422, r#"{"message":"scripted"}"#);
    responder.reply(
        200,
        review_json(77, AUTHOR, BODY, "CHANGES_REQUESTED").to_string(),
    );
    let dismissed = dismiss(&responder).await;
    assert!(
        matches!(dismissed, Err(PullWriteError::Unprocessable { .. })),
        "{dismissed:?}"
    );
    assert_eq!(responder.requests().len(), 3);
}

#[tokio::test]
async fn a_long_pause_ends_the_next_writes_unsent() {
    let responder = Responder::start().await;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    limiter.pause(Duration::from_secs(600));
    let client = ReviewWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts());
    let token = token();
    let (commit, author) = (RevId(COMMIT.to_owned()), Login(AUTHOR.to_owned()));
    let sent = tokio::time::timeout(Duration::from_secs(5), async {
        [
            client
                .submit(
                    &token,
                    PrNumber(42),
                    &commit,
                    ReviewEvent::Approve,
                    BODY,
                    &[],
                    &author,
                )
                .await,
            client.dismiss(&token, PrNumber(42), 77, MESSAGE).await,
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
