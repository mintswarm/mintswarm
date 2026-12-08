//! A pull request and its comments against a scripted local server: a pull request from the
//! repository itself, from a fork and from a deleted fork, read as `PullRequestData`, and its
//! comments, a deleted author's among them, read as `PrComment`s with their edit histories, and
//! the token's permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::num::NonZeroU64;
use std::time::Duration;

use mintswarm_domain::cla::Account;
use mintswarm_domain::data_kinds::{
    PullRequestAuthor, PullRequestBase, PullRequestData, PullRequestHead, PullRequestSource,
    PullRequestState,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{Permissions, PullRequestReads, RetryPolicy, Token};
use serde_json::{Value, json};
use support::Responder;

const TOKEN: &str = "ghs_pu11Requ3stT0kenV4lue";
const COMMENT_EDITS: &str = include_str!("fixtures/cla/comment-edits.json");
const PULL_PATH: &str = "/repos/acme/widgets/pulls/7";
const COMMENTS_PATH: &str = "/repos/acme/widgets/issues/7/comments";
const HEAD: &str = "3333333333333333333333333333333333333333";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> PullRequestReads {
    PullRequestReads::new(&responder.base, "acme", "widgets")
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

/// REST's pull request 7, its head in `head_repo` (`None` for a deleted fork).
fn pull(head_repo: Option<&str>, body: Value) -> String {
    let repo = |name: &str| json!({ "full_name": name });
    json!({
        "number": 7,
        "html_url": "https://github.com/acme/widgets/pull/7",
        "state": "open",
        "title": "feat(widgets): add the gear",
        "body": body,
        "user": { "login": "ada", "id": 2001, "type": "User" },
        "head": {
            "ref": "gear",
            "sha": HEAD,
            "repo": head_repo.map(repo),
        },
        "base": { "ref": "master", "repo": repo("acme/widgets") },
        "labels": [{ "name": "cla: signed" }],
    })
    .to_string()
}

/// GraphQL's `lastEditedAt` of the pull request.
fn edited(at: Option<&str>) -> String {
    json!({ "data": { "repository": { "pullRequest": { "lastEditedAt": at } } } }).to_string()
}

fn expected(
    source: PullRequestSource,
    repository: Option<&str>,
    body: &str,
    edited_at: Option<&str>,
) -> PullRequestData {
    PullRequestData {
        number: NonZeroU64::new(7).unwrap(),
        url: "https://github.com/acme/widgets/pull/7".to_owned(),
        title: "feat(widgets): add the gear".to_owned(),
        body: body.to_owned(),
        body_sha256: sha256_hex(body.as_bytes()),
        body_edited_at: edited_at.map(str::to_owned),
        author: PullRequestAuthor {
            login: Login("ada".to_owned()),
            id: NonZeroU64::new(2001).unwrap(),
            r#type: "User".to_owned(),
        },
        head: PullRequestHead {
            sha: HEAD.to_owned(),
            r#ref: "gear".to_owned(),
            repository: repository.map(str::to_owned),
        },
        base: PullRequestBase {
            r#ref: "master".to_owned(),
        },
        state: PullRequestState::Open,
        labels: vec!["cla: signed".to_owned()],
        source,
    }
}

#[test]
fn pull_request_permissions_are_reading_pull_requests_and_issues() {
    assert_eq!(
        PullRequestReads::permissions(),
        Permissions::read(["pull_requests", "issues", "metadata"])
    );
}

#[tokio::test]
async fn a_pull_request_from_the_repository_itself() {
    let responder = Responder::start().await;
    responder.reply(200, pull(Some("Acme/Widgets"), json!("The gear.")));
    responder.reply(200, edited(Some("2026-12-02T10:00:00Z")));
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(
        read,
        expected(
            PullRequestSource::Repository,
            Some("Acme/Widgets"),
            "The gear.",
            Some("2026-12-02T10:00:00Z"),
        )
    );
    let requests = responder.requests();
    assert_eq!(requests[0].path, PULL_PATH);
    assert_eq!(requests[1].path, "/graphql");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_pull_request_from_a_fork() {
    let responder = Responder::start().await;
    responder.reply(200, pull(Some("ada/widgets"), json!("The gear.")));
    responder.reply(200, edited(None));
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(
        read,
        expected(
            PullRequestSource::Fork,
            Some("ada/widgets"),
            "The gear.",
            None
        )
    );
}

#[tokio::test]
async fn a_pull_request_from_a_deleted_fork_with_no_body() {
    let responder = Responder::start().await;
    responder.reply(200, pull(None, Value::Null));
    responder.reply(200, edited(None));
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read, expected(PullRequestSource::Fork, None, "", None));
}

#[tokio::test]
async fn comments_carry_their_authors_and_histories() {
    let responder = Responder::start().await;
    let comments = json!([
        {
            "id": 501,
            "node_id": "IC_kwDOExample1",
            "html_url": "https://github.com/acme/widgets/pull/7#issuecomment-501",
            "user": { "login": "ada", "id": 2001, "type": "User" },
            "body": "I have read the CLA and I sign it.",
            "created_at": "2026-12-02T09:00:00Z",
        },
        {
            "id": 502,
            "node_id": "IC_kwDOExample2",
            "html_url": "https://github.com/acme/widgets/pull/7#issuecomment-502",
            "user": null,
            "body": "Gone.",
            "created_at": "2026-12-02T09:10:00Z",
        },
    ]);
    responder.reply(200, comments.to_string());
    responder.reply(200, COMMENT_EDITS);
    let mut other: Value = serde_json::from_str(COMMENT_EDITS).unwrap();
    other["data"]["node"]["userContentEdits"]["nodes"] = Value::Array(Vec::new());
    responder.reply(200, other.to_string());
    let read = client(&responder)
        .read_comments(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read.len(), 2);
    let first = &read[0];
    assert_eq!(first.id.get(), 501);
    assert_eq!(
        first.author,
        Some(Account {
            login: Login("ada".to_owned()),
            id: NonZeroU64::new(2001).unwrap(),
            user_type: Some("User".to_owned()),
        })
    );
    assert_eq!(first.body, "I have read the CLA and I sign it.");
    assert_eq!(
        first.sha256,
        sha256_hex(b"I have read the CLA and I sign it.")
    );
    assert_eq!(first.created_at, "2026-12-02T09:00:00Z");
    assert_eq!(first.history.edits.len(), 2);
    assert!(!first.history.complete);
    let deleted_author = &read[1];
    assert_eq!(deleted_author.author, None);
    assert!(deleted_author.history.edits.is_empty());

    let requests = responder.requests();
    assert_eq!(
        requests[0].path,
        format!("{COMMENTS_PATH}?per_page=100&page=1")
    );
    let node = |n: usize| -> Value {
        let body: Value = serde_json::from_str(&requests[n].body).unwrap();
        body["variables"]["id"].clone()
    };
    assert_eq!(node(1), "IC_kwDOExample1");
    assert_eq!(node(2), "IC_kwDOExample2");
}
