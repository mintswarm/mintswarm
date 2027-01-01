//! Merge commit and ancestry reads against a scripted local server answering in the shape of
//! GitHub's REST API. `compare-identical.json` and `compare-behind.json` are hand-built in the
//! shape GitHub's REST reference documents, not recorded.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::hosting::{Ancestry, MergeCommit, MergeReads, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_github::{ClientError, GitHubMergeReads, RetryPolicy, Token};
use serde_json::Value;
use support::Responder;

const TOKEN: &str = "ghs_m3rg3T0kenV4lue";
const PULL_MERGED: &str = include_str!("fixtures/reads/pull-merged.json");
const PR_400: &str = include_str!("fixtures/pulls/pr-400.json");
const COMPARE_AHEAD: &str = include_str!("fixtures/repo/compare.json");
const COMPARE_DIVERGED: &str = include_str!("fixtures/repo/compare-diverged.json");
const COMPARE_IDENTICAL: &str = include_str!("fixtures/repo/compare-identical.json");
const COMPARE_BEHIND: &str = include_str!("fixtures/repo/compare-behind.json");
const NOT_FOUND: &str = r#"{"message":"Not Found","status":"404"}"#;
const UNPROCESSABLE: &str = r#"{"message":"No common ancestor between a and b.","status":"422"}"#;
const LIMITED: &str = r#"{"message":"API rate limit exceeded","status":"403"}"#;
/// The merge commit `pull-merged.json` records.
const MERGE_COMMIT: &str = "5e7f3a91c04b2d68e1f0a9b8c7d6e5f4a3b2c1d0";
const BASE: &str = "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";
const HEAD: &str = "2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e";

/// The reads of `acme/widgets` at the responder, with `token` if any, one attempt per read.
fn reader(responder: &Responder, token: Option<&str>) -> GitHubMergeReads {
    GitHubMergeReads::new(
        &responder.base,
        "acme/widgets",
        token.map(|token| Token::new(token.to_owned(), 0)),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    })
}

fn rev(sha: &str) -> RevId {
    RevId(sha.to_owned())
}

/// The open pull request of `pr-400.json`, which carries a test merge commit.
fn open_pull() -> Value {
    serde_json::from_str::<Value>(PR_400).unwrap()["pull"].clone()
}

/// The merge commit read of change `number` against one scripted reply.
async fn merge_commit(status: u16, body: &str, number: u64) -> Result<MergeCommit, RepoReadError> {
    let responder = Responder::start().await;
    responder.reply(status, body);
    reader(&responder, Some(TOKEN))
        .merge_commit(PrNumber(number))
        .await
}

/// The ancestry read of [`HEAD`] against [`BASE`] with one scripted reply.
async fn ancestry(status: u16, body: &str) -> Result<Ancestry, RepoReadError> {
    let responder = Responder::start().await;
    responder.reply(status, body);
    reader(&responder, Some(TOKEN))
        .ancestry(&rev(HEAD), &rev(BASE))
        .await
}

#[tokio::test]
async fn a_merged_pull_request_gives_its_merge_commit() {
    let responder = Responder::start().await;
    responder.reply(200, PULL_MERGED);
    let got = reader(&responder, Some(TOKEN))
        .merge_commit(PrNumber(412))
        .await
        .unwrap();
    assert_eq!(got, MergeCommit::Merged(rev(MERGE_COMMIT)));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/repos/acme/widgets/pulls/412");
}

#[tokio::test]
async fn an_open_pull_request_is_not_merged_despite_its_test_merge_commit() {
    let pull = open_pull();
    assert!(pull["merge_commit_sha"].is_string());
    let got = merge_commit(200, &pull.to_string(), 400).await.unwrap();
    assert_eq!(got, MergeCommit::NotMerged);
}

#[tokio::test]
async fn a_closed_unmerged_pull_request_is_not_merged() {
    let mut pull = open_pull();
    pull["state"] = Value::from("closed");
    pull["closed_at"] = Value::from("2026-12-21T10:00:00Z");
    let got = merge_commit(200, &pull.to_string(), 400).await.unwrap();
    assert_eq!(got, MergeCommit::NotMerged);
}

#[tokio::test]
async fn an_unknown_change_is_an_error() {
    let error = merge_commit(404, NOT_FOUND, 9999).await.unwrap_err();
    assert_eq!(error, RepoReadError::Inaccessible);
}

#[tokio::test]
async fn a_merged_pull_request_without_a_full_merge_commit_is_unexpected() {
    let mut pull: Value = serde_json::from_str(PULL_MERGED).unwrap();
    for sha in [Value::Null, Value::from("5e7f3a9")] {
        pull["merge_commit_sha"] = sha.clone();
        let error = merge_commit(200, &pull.to_string(), 412).await.unwrap_err();
        assert_eq!(error, RepoReadError::Unexpected, "{sha}");
    }
}

#[tokio::test]
async fn identical_and_ahead_descend() {
    for body in [COMPARE_IDENTICAL, COMPARE_AHEAD] {
        assert_eq!(ancestry(200, body).await.unwrap(), Ancestry::Descends);
    }
}

#[tokio::test]
async fn behind_and_diverged_do_not_descend() {
    for body in [COMPARE_BEHIND, COMPARE_DIVERGED] {
        assert_eq!(ancestry(200, body).await.unwrap(), Ancestry::DoesNotDescend);
    }
}

#[tokio::test]
async fn the_comparison_reads_base_then_head() {
    let responder = Responder::start().await;
    responder.reply(200, COMPARE_AHEAD);
    reader(&responder, None)
        .ancestry(&rev(HEAD), &rev(BASE))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        format!("/repos/acme/widgets/compare/{BASE}...{HEAD}?per_page=1")
    );
}

#[tokio::test]
async fn a_failed_or_unexpected_comparison_is_an_error() {
    assert_eq!(
        ancestry(404, NOT_FOUND).await.unwrap_err(),
        RepoReadError::Inaccessible
    );
    assert_eq!(
        ancestry(422, UNPROCESSABLE).await.unwrap_err(),
        RepoReadError::Unexpected
    );
    let unknown = COMPARE_AHEAD.replace(r#""status": "ahead""#, r#""status": "sideways""#);
    assert_ne!(unknown, COMPARE_AHEAD);
    assert_eq!(
        ancestry(200, &unknown).await.unwrap_err(),
        RepoReadError::Unexpected
    );
    assert_eq!(
        ancestry(200, "<html>not json</html>").await.unwrap_err(),
        RepoReadError::Unexpected
    );
    let error = ancestry(500, "").await.unwrap_err();
    assert!(matches!(error, RepoReadError::Transport(_)), "{error:?}");
}

#[tokio::test]
async fn a_short_commit_id_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = reader(&responder, None);
    for (head, base) in [("2b3c4d5", BASE), (HEAD, "1a2b3c4"), (HEAD, "master")] {
        let error = reads.ancestry(&rev(head), &rev(base)).await.unwrap_err();
        assert_eq!(error, RepoReadError::InvalidRev, "{head} {base}");
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_rate_limit_is_its_own_error_for_both_reads() {
    let limits: [(u16, &[(&str, &str)]); 2] = [
        (403, &[("x-ratelimit-remaining", "0"), ("retry-after", "1")]),
        (429, &[("retry-after", "1")]),
    ];
    for (status, headers) in limits {
        for merge in [true, false] {
            let responder = Responder::start().await;
            responder.reply_with(status, headers, LIMITED);
            let reads = reader(&responder, None);
            let error = if merge {
                reads.merge_commit(PrNumber(412)).await.unwrap_err()
            } else {
                reads.ancestry(&rev(HEAD), &rev(BASE)).await.unwrap_err()
            };
            assert!(
                error.is_rate_limited(),
                "{status}, merge {merge}: {error:?}"
            );
            assert_eq!(error.retry_after(), Some(Duration::from_secs(1)));
        }
    }
}

#[tokio::test]
async fn other_failures_are_not_rate_limits() {
    for (status, body) in [(404, NOT_FOUND), (500, "")] {
        let merge = merge_commit(status, body, 412).await.unwrap_err();
        assert!(!merge.is_rate_limited(), "{status}: {merge:?}");
        let compare = ancestry(status, body).await.unwrap_err();
        assert!(!compare.is_rate_limited(), "{status}: {compare:?}");
    }
}

#[tokio::test]
async fn without_a_token_no_credential_is_sent() {
    let responder = Responder::start().await;
    responder.reply(200, PULL_MERGED);
    responder.reply(200, COMPARE_AHEAD);
    let reads = reader(&responder, None);
    reads.merge_commit(PrNumber(412)).await.unwrap();
    reads.ancestry(&rev(HEAD), &rev(BASE)).await.unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.header("authorization"), None, "{}", request.path);
    }
}

#[tokio::test]
async fn with_a_token_it_is_sent_as_a_bearer_token() {
    let responder = Responder::start().await;
    responder.reply(200, PULL_MERGED);
    responder.reply(200, COMPARE_AHEAD);
    let reads = reader(&responder, Some(TOKEN));
    reads.merge_commit(PrNumber(412)).await.unwrap();
    reads.ancestry(&rev(HEAD), &rev(BASE)).await.unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    let bearer = format!("Bearer {TOKEN}");
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(bearer.as_str()),
            "{}",
            request.path
        );
    }
}

#[tokio::test]
async fn the_debug_output_never_shows_the_token() {
    let responder = Responder::start().await;
    let with = format!("{:?}", reader(&responder, Some(TOKEN)));
    assert!(!with.contains(TOKEN), "{with}");
    assert!(with.contains("acme") && with.contains("widgets"), "{with}");
    assert!(with.contains("token: true"), "{with}");
    let without = format!("{:?}", reader(&responder, None));
    assert!(without.contains("token: false"), "{without}");
}

#[test]
fn a_repository_that_is_not_owner_and_name_is_refused() {
    for repository in ["mintswarm", "a/b/c", "/x", "x/", "a b/c"] {
        let error = GitHubMergeReads::new("http://127.0.0.1:9", repository, None).unwrap_err();
        assert!(
            matches!(error, ClientError::InvalidName { .. }),
            "{repository}: {error:?}"
        );
    }
}
