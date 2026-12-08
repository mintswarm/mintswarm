//! A pull request's commits against a scripted local server answering with recorded-shape
//! replies: each commit's identities, whole message and verification, the 250-commit end of
//! GitHub's list reported as truncated only when the pull request has more, and the token's
//! permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use std::num::NonZeroU64;

use mintswarm_domain::cla::{Account, CommitIdentity};
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    MAX_PR_COMMITS, Permissions, PullCommitReads, ReadError, RetryPolicy, Token,
};
use serde_json::Value;
use support::Responder;

const TOKEN: &str = "ghs_c0mm1tsT0kenV4lue";
const COMMITS: &str = include_str!("fixtures/cla/pull-commits.json");
const PULL: &str = include_str!("fixtures/cla/pull-commits-pull.json");
const COMMITS_PATH: &str = "/repos/acme/widgets/pulls/7/commits";
const PULL_PATH: &str = "/repos/acme/widgets/pulls/7";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> PullCommitReads {
    PullCommitReads::new(&responder.base, "acme", "widgets")
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

/// The pull request fixture with its `commits` count set to `count`.
fn pull_with(count: u64) -> String {
    let mut pull: Value = serde_json::from_str(PULL).unwrap();
    pull["commits"] = count.into();
    pull.to_string()
}

/// A page of `count` commits, each the fixture's first with its own sha.
fn page_of(count: usize, from: usize) -> String {
    let commits: Value = serde_json::from_str(COMMITS).unwrap();
    let page: Vec<Value> = (from..from + count)
        .map(|n| {
            let mut commit = commits[0].clone();
            commit["sha"] = format!("{n:040x}").into();
            commit
        })
        .collect();
    Value::Array(page).to_string()
}

/// Serves 250 commits in pages of 100, 100 and 50, and the pull request with `count` commits.
fn serve_250(responder: &Responder, count: u64) {
    responder.reply(200, page_of(100, 0));
    responder.reply(200, page_of(100, 100));
    responder.reply(200, page_of(50, 200));
    responder.reply(200, pull_with(count));
}

#[test]
fn commit_permissions_are_reading_pull_requests() {
    assert_eq!(
        PullCommitReads::permissions(),
        Permissions::read(["pull_requests", "metadata"])
    );
}

#[tokio::test]
async fn reads_identities_message_and_verification() {
    let responder = Responder::start().await;
    responder.reply(200, COMMITS);
    responder.reply(200, PULL);
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read.total, 3);
    assert!(!read.truncated);
    assert_eq!(read.commits.len(), 3);

    let first = &read.commits[0];
    assert_eq!(first.sha, "1111111111111111111111111111111111111111");
    assert_eq!(
        first.author,
        CommitIdentity {
            name: Some("Ada Lovelace".to_owned()),
            email: Some("ada@example.com".to_owned()),
            account: Some(Account {
                login: Login("ada".to_owned()),
                id: NonZeroU64::new(2001).unwrap(),
                user_type: Some("User".to_owned()),
            }),
        }
    );
    assert_eq!(
        first.message,
        "feat(widgets): add the gear\n\nThe gear turns the wheel.\n\n\
         Co-authored-by: Charles Babbage <charles@example.com>"
    );
    assert!(!first.verified);

    let unresolved = &read.commits[1];
    assert_eq!(unresolved.author.account, None);
    assert_eq!(unresolved.author.name.as_deref(), Some("Someone Unknown"));
    assert_eq!(
        unresolved.author.email.as_deref(),
        Some("unknown@example.org")
    );
    assert_eq!(
        unresolved
            .committer
            .account
            .as_ref()
            .map(|a| a.login.0.as_str()),
        Some("web-flow")
    );
    assert!(unresolved.verified);

    let bot = &read.commits[2];
    let account = bot.author.account.as_ref().unwrap();
    assert_eq!(account.login.0, "dependabot[bot]");
    assert_eq!(account.user_type.as_deref(), Some("Bot"));
    assert!(bot.verified);

    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].path,
        format!("{COMMITS_PATH}?per_page=100&page=1")
    );
    assert_eq!(requests[1].path, PULL_PATH);
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn reports_truncation_past_250() {
    let responder = Responder::start().await;
    serve_250(&responder, 300);
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read.commits.len(), MAX_PR_COMMITS);
    assert_eq!(read.total, 300);
    assert!(read.truncated);
    let paths: Vec<String> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            format!("{COMMITS_PATH}?per_page=100&page=1"),
            format!("{COMMITS_PATH}?per_page=100&page=2"),
            format!("{COMMITS_PATH}?per_page=100&page=3"),
            PULL_PATH.to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_full_third_page_asks_for_no_fourth() {
    let responder = Responder::start().await;
    responder.reply(200, page_of(100, 0));
    responder.reply(200, page_of(100, 100));
    responder.reply(200, page_of(100, 200));
    responder.reply(200, pull_with(300));
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read.commits.len(), MAX_PR_COMMITS);
    assert!(read.truncated);
    assert_eq!(responder.requests().len(), 4);
}

#[tokio::test]
async fn exactly_250_is_not_truncated() {
    let responder = Responder::start().await;
    serve_250(&responder, 250);
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read.commits.len(), MAX_PR_COMMITS);
    assert!(!read.truncated);
}

#[tokio::test]
async fn count_above_short_list_is_not_truncated() {
    let responder = Responder::start().await;
    responder.reply(200, COMMITS);
    responder.reply(200, pull_with(5));
    let read = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(read.commits.len(), 3);
    assert_eq!(read.total, 5);
    assert!(!read.truncated);
}

#[tokio::test]
async fn a_missing_pull_request_is_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let read = client(&responder).read(&token(), PrNumber(7)).await;
    assert!(matches!(read, Err(ReadError::NotFound { .. })), "{read:?}");
}

#[tokio::test]
async fn a_commit_without_verification_is_unexpected() {
    let responder = Responder::start().await;
    let mut commits: Value = serde_json::from_str(COMMITS).unwrap();
    commits[0]["commit"]
        .as_object_mut()
        .unwrap()
        .remove("verification");
    responder.reply(200, commits.to_string());
    let read = client(&responder).read(&token(), PrNumber(7)).await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}
