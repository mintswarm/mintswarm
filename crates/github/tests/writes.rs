//! Reactions, comment edits and artifact creates and updates against a scripted local server
//! answering with fixtures trimmed from live recordings of the keeper App changing
//! `mintswarm-dev-bee`'s comment and artifact; only the refusal and the create's reply are
//! hand-written, as neither was recorded. The link writes, a blocker and a sub-issue, answer with
//! hand-written replies holding only the fields the writes read, and so does an issue create and
//! its probe's listing. A close's request and reply, its status change, and the recent listing's
//! page are hand-written to GitHub's REST reference for updating and listing issues, not recorded
//! from a live call, and so are an issue text update's replies.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Artifact, CloseReason, Comment, IssueState, Login};
use mintswarm_github::{
    Clock, ClosedIssue, ContentLimiter, CreatedIssue, EditedIssue, Exhausted, Failure, IssueClose,
    IssueWrites, LISTING_WAITS, LinkWrite, NewIssue, Permissions, RecentIssue, RetryPolicy, Token,
    WriteError,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_wr1tesT0kenV4lue";
const REACTION: &str = include_str!("fixtures/writes/reaction.json");
const COMMENT_EDITED: &str = include_str!("fixtures/writes/comment-edited.json");
const ARTIFACT_UPDATED: &str = include_str!("fixtures/writes/artifact-updated.json");
const ARTIFACT_CREATED: &str = include_str!("fixtures/writes/artifact-created.json");
const REFUSED: &str = include_str!("fixtures/writes/refused.json");
const COMMENT_ID: u64 = 7_202_074_597;
const ISSUE: IssueNumber = IssueNumber(593);
const REACTIONS_PATH: &str = "/repos/mintswarm/mintswarm/issues/comments/7202074597/reactions";
const COMMENT_PATH: &str = "/repos/mintswarm/mintswarm/issues/comments/7202074597";
const ARTIFACT_PATH: &str = "/repos/mintswarm/mintswarm/issues/593/artifacts/1";
const ARTIFACTS_PATH: &str = "/repos/mintswarm/mintswarm/issues/593/artifacts";
const LIST_PATH: &str = "/repos/mintswarm/mintswarm/issues/593/artifacts?per_page=100&page=1";
const ARTIFACT_NAME: &str = "Scratch artefact";
const CREATED: &str = "# Scratch artefact\n\nVersion 1, by the bee.";
const EDITED: &str =
    "<!-- mintswarm: note -->\nScratch comment by mintswarm-dev-bee, edited by the keeper.";
const UPDATED: &str = "# Scratch artefact\n\nVersion 2, by the keeper.";
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

/// A single attempt per write.
fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

/// Four attempts with millisecond waits, for the retries on a real socket.
fn fast_retries() -> RetryPolicy {
    RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    }
}

/// A clock the test moves by hand, starting at [`NOW`].
fn clock() -> (Clock, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(NOW));
    let read = Arc::clone(&now);
    (Clock::from_fn(move || read.load(Ordering::SeqCst)), now)
}

fn client(responder: &Responder, policy: RetryPolicy) -> (IssueWrites, Arc<ContentLimiter>) {
    let (clock, _) = clock();
    client_on(responder, policy, clock)
}

fn client_on(
    responder: &Responder,
    policy: RetryPolicy,
    clock: Clock,
) -> (IssueWrites, Arc<ContentLimiter>) {
    let limiter = Arc::new(ContentLimiter::new(clock));
    let client = IssueWrites::new(
        &responder.base,
        "mintswarm",
        "mintswarm",
        Arc::clone(&limiter),
    )
    .unwrap()
    .with_retry(policy);
    (client, limiter)
}

fn body(request: &Request) -> serde_json::Value {
    serde_json::from_str(&request.body).unwrap()
}

fn edited_comment() -> Comment {
    Comment {
        id: COMMENT_ID,
        author: Login("mintswarm-dev-bee[bot]".to_owned()),
        author_is_bot: true,
        body: EDITED.to_owned(),
        created_at: "2026-11-26T19:53:51Z".to_owned(),
        updated_at: "2026-11-26T19:54:10Z".to_owned(),
        url: "https://github.com/mintswarm/mintswarm/issues/593#issuecomment-7202074597".to_owned(),
    }
}

fn updated_artifact() -> Artifact {
    Artifact {
        name: "Scratch artefact".to_owned(),
        body: UPDATED.to_owned(),
    }
}

#[test]
fn a_write_token_asks_for_issues_and_pull_requests_write_and_metadata_read() {
    assert_eq!(
        IssueWrites::permissions(),
        Permissions::write(["issues", "pull_requests"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn react_returns_the_reaction_id_on_a_new_and_an_existing_reaction() {
    let responder = Responder::start().await;
    responder.reply(201, REACTION);
    responder.reply(200, REACTION);
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(client.react(&token(), COMMENT_ID).await, Ok(485_182_647));
    assert_eq!(client.react(&token(), COMMENT_ID).await, Ok(485_182_647));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, REACTIONS_PATH);
    }
}

#[tokio::test]
async fn react_without_an_id_in_the_answer_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(201, r#"{"content": "+1"}"#);
    let (client, _) = client(&responder, single_attempt());
    assert!(matches!(
        client.react(&token(), COMMENT_ID).await,
        Err(WriteError::Unexpected { .. })
    ));
}

#[tokio::test]
async fn react_plus_one_succeeds_on_a_new_and_an_existing_reaction() {
    let responder = Responder::start().await;
    // A new reaction, then GitHub's answer to the same POST again: the reaction it holds.
    responder.reply(201, REACTION);
    responder.reply(200, REACTION);
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(client.react_plus_one(&token(), COMMENT_ID).await, Ok(()));
    assert_eq!(responder.requests().len(), 1);
    assert_eq!(client.react_plus_one(&token(), COMMENT_ID).await, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, REACTIONS_PATH);
        assert_eq!(body(request), serde_json::json!({ "content": "+1" }));
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn edit_comment_as_another_app_returns_the_edited_comment() {
    let responder = Responder::start().await;
    responder.reply(200, COMMENT_EDITED);
    let (client, _) = client(&responder, single_attempt());
    // The comment is mintswarm-dev-bee's; the recording's token was the keeper's.
    assert_eq!(
        client.edit_comment(&token(), COMMENT_ID, EDITED).await,
        Ok(edited_comment())
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, COMMENT_PATH);
    assert_eq!(body(&requests[0]), serde_json::json!({ "body": EDITED }));
}

#[tokio::test]
async fn update_artifact_as_another_app_returns_the_new_body() {
    let responder = Responder::start().await;
    responder.reply(200, ARTIFACT_UPDATED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.update_artifact(&token(), ISSUE, 1, UPDATED).await,
        Ok(updated_artifact())
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, ARTIFACT_PATH);
    assert_eq!(body(&requests[0]), serde_json::json!({ "body": UPDATED }));
}

#[tokio::test]
async fn a_refused_edit_or_update_is_refused() {
    let responder = Responder::start().await;
    for _ in 0..3 {
        responder.reply(403, REFUSED);
    }
    let (client, _) = client(&responder, fast_retries());
    let refused = |path: &str, method: &str| {
        Err::<(), _>(WriteError::Refused {
            endpoint: format!("{method} {path}"),
        })
    };
    assert_eq!(
        client.react_plus_one(&token(), COMMENT_ID).await,
        refused(REACTIONS_PATH, "POST")
    );
    assert_eq!(responder.requests().len(), 1);
    assert_eq!(
        client
            .edit_comment(&token(), COMMENT_ID, EDITED)
            .await
            .map(drop),
        refused(COMMENT_PATH, "PATCH")
    );
    assert_eq!(responder.requests().len(), 2);
    assert_eq!(
        client
            .update_artifact(&token(), ISSUE, 1, UPDATED)
            .await
            .map(drop),
        refused(ARTIFACT_PATH, "PATCH")
    );
    assert_eq!(responder.requests().len(), 3);
}

#[tokio::test]
async fn other_failures_are_classed_by_status() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(200, "not json");
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.edit_comment(&token(), COMMENT_ID, EDITED).await,
        Err(WriteError::NotFound {
            endpoint: format!("PATCH {COMMENT_PATH}")
        })
    );
    assert_eq!(
        client.update_artifact(&token(), ISSUE, 1, UPDATED).await,
        Err(WriteError::Status {
            endpoint: format!("PATCH {ARTIFACT_PATH}"),
            status: 422,
        })
    );
    assert_eq!(
        client.update_artifact(&token(), ISSUE, 1, UPDATED).await,
        Err(WriteError::Unexpected {
            endpoint: format!("PATCH {ARTIFACT_PATH}")
        })
    );
}

#[tokio::test]
async fn a_rate_limited_403_is_not_a_refusal() {
    let responder = Responder::start().await;
    let reset = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 30;
    responder.reply_with(
        403,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset.to_string()),
        ],
        REFUSED,
    );
    let (client, limiter) = client(&responder, single_attempt());
    let error = client
        .edit_comment(&token(), COMMENT_ID, EDITED)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            WriteError::Exhausted(Exhausted {
                last: Failure::RateLimited { wait: Some(_) },
                ..
            })
        ),
        "{error:?}"
    );
    // The named wait pauses the limiter too.
    assert!(limiter.try_acquire().is_err());
}

#[tokio::test]
async fn every_write_is_retried_and_takes_a_grant_per_attempt() {
    for write in ["react", "edit", "update"] {
        let responder = Responder::start().await;
        responder.reply(502, "");
        responder.reply(
            200,
            match write {
                "react" => REACTION,
                "edit" => COMMENT_EDITED,
                _ => ARTIFACT_UPDATED,
            },
        );
        let (clock, now) = clock();
        let (client, limiter) = client_on(&responder, fast_retries(), clock);
        while limiter.try_acquire().is_ok() {}
        // Two seconds refill a minute's bucket by two grants and less than three.
        now.store(NOW + 2, Ordering::SeqCst);
        let written = match write {
            "react" => client.react_plus_one(&token(), COMMENT_ID).await,
            "edit" => client
                .edit_comment(&token(), COMMENT_ID, EDITED)
                .await
                .map(drop),
            _ => client
                .update_artifact(&token(), ISSUE, 1, UPDATED)
                .await
                .map(drop),
        };
        assert_eq!(written, Ok(()), "{write}");
        let requests = responder.requests();
        assert_eq!(requests.len(), 2, "{write}");
        assert_eq!(requests[0].path, requests[1].path);
        // Both grants went to the two attempts, so a third request waits.
        assert!(limiter.try_acquire().is_err(), "{write}");
    }
}

#[tokio::test]
async fn a_write_waits_for_the_limiter() {
    let responder = Responder::start().await;
    responder.reply(200, COMMENT_EDITED);
    let (clock, now) = clock();
    let (client, limiter) = client_on(&responder, single_attempt(), clock);
    while limiter.try_acquire().is_ok() {}
    let client = Arc::new(client);
    let task = tokio::spawn({
        let client = Arc::clone(&client);
        async move { client.edit_comment(&token(), COMMENT_ID, EDITED).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(responder.requests().is_empty());
    assert!(!task.is_finished());

    now.store(NOW + 60, Ordering::SeqCst);
    let edited = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the edit never got the limiter's grant")
        .unwrap();
    assert_eq!(edited, Ok(edited_comment()));
}

#[tokio::test]
async fn a_long_pause_ends_the_next_write_unsent() {
    let responder = Responder::start().await;
    responder.reply_with(429, &[("retry-after", "600")], "{}");
    let client = creating(&responder).with_retry(single_attempt());
    let first = client.react_plus_one(&token(), COMMENT_ID).await;
    assert!(
        matches!(first, Err(WriteError::Exhausted(_))),
        "the 429 ends the first write: {first:?}"
    );
    let second = tokio::time::timeout(Duration::from_secs(5), create(&client))
        .await
        .expect("the create waited for the limiter's pause");
    assert!(
        matches!(
            &second,
            Err(WriteError::Exhausted(Exhausted {
                endpoint,
                attempts: 0,
                last: Failure::RateLimited { wait: Some(_) },
            })) if endpoint == "POST /repos/mintswarm/mintswarm/issues"
        ),
        "{second:?}"
    );
    assert_eq!(responder.requests().len(), 1);
}

fn created_artifact() -> Artifact {
    Artifact {
        name: ARTIFACT_NAME.to_owned(),
        body: CREATED.to_owned(),
    }
}

/// A list of the issue's artifacts: the created one at each of `numbers`, beside an artifact
/// with another name.
fn listed(numbers: &[u64]) -> String {
    let created: serde_json::Value = serde_json::from_str(ARTIFACT_CREATED).unwrap();
    let mut entries: Vec<serde_json::Value> = numbers
        .iter()
        .map(|number| {
            let mut entry = created.clone();
            entry["number"] = serde_json::json!(number);
            entry["type"] = serde_json::json!("markdown");
            entry
        })
        .collect();
    entries.push(serde_json::json!({
        "id": 154_000,
        "number": 9,
        "name": "Scratch artefact 2",
        "type": "markdown",
        "body": "Another one."
    }));
    serde_json::Value::Array(entries).to_string()
}

fn methods(requests: &[Request]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request.method.as_str())
        .collect()
}

#[tokio::test]
async fn create_or_update_creates_then_updates_the_same_name() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, ARTIFACT_CREATED);
    responder.reply(200, listed(&[1]));
    responder.reply(200, ARTIFACT_UPDATED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .create_or_update_artifact(&token(), ISSUE, ARTIFACT_NAME, CREATED)
            .await,
        Ok(created_artifact())
    );
    assert_eq!(
        client
            .create_or_update_artifact(&token(), ISSUE, ARTIFACT_NAME, UPDATED)
            .await,
        Ok(updated_artifact())
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "POST", "GET", "PATCH"]);
    assert_eq!(requests[0].path, LIST_PATH);
    assert_eq!(requests[1].path, ARTIFACTS_PATH);
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({ "name": ARTIFACT_NAME, "body": CREATED })
    );
    assert_eq!(requests[2].path, LIST_PATH);
    assert_eq!(requests[3].path, ARTIFACT_PATH);
    assert_eq!(body(&requests[3]), serde_json::json!({ "body": UPDATED }));
}

#[tokio::test]
async fn a_name_with_a_colon_comma_or_nothing_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let (client, _) = client(&responder, single_attempt());
    for name in ["a:b", "a,b", "", "  "] {
        assert_eq!(
            client
                .create_or_update_artifact(&token(), ISSUE, name, CREATED)
                .await,
            Err(WriteError::InvalidName),
            "{name:?}"
        );
        assert_eq!(
            client.create_artifact(&token(), ISSUE, name, CREATED).await,
            Err(WriteError::InvalidName),
            "{name:?}"
        );
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn two_artefacts_with_the_same_name_fail_and_write_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, listed(&[1, 2]));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .create_or_update_artifact(&token(), ISSUE, ARTIFACT_NAME, UPDATED)
            .await,
        Err(WriteError::DuplicateName {
            endpoint: format!("GET {ARTIFACTS_PATH}")
        })
    );
    assert_eq!(methods(&responder.requests()), ["GET"]);
}

#[tokio::test]
async fn a_create_whose_attempt_landed_is_not_sent_again() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, listed(&[1]));
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(
        client
            .create_artifact(&token(), ISSUE, ARTIFACT_NAME, CREATED)
            .await,
        Ok(created_artifact())
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST", "GET"]);
    assert_eq!(requests[1].path, LIST_PATH);
}

#[tokio::test]
async fn a_create_whose_attempt_did_not_land_is_sent_again() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, "[]");
    responder.reply(201, ARTIFACT_CREATED);
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(
        client
            .create_artifact(&token(), ISSUE, ARTIFACT_NAME, CREATED)
            .await,
        Ok(created_artifact())
    );
    assert_eq!(methods(&responder.requests()), ["POST", "GET", "POST"]);
}

#[tokio::test]
async fn a_probe_that_finds_the_name_with_another_body_gives_up() {
    // An artifact that already had the name, not this call's attempt: it holds another body.
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, listed(&[1]));
    let (client, _) = client(&responder, fast_retries());
    let error = client
        .create_artifact(&token(), ISSUE, ARTIFACT_NAME, UPDATED)
        .await
        .unwrap_err();
    assert!(
        matches!(error, WriteError::Exhausted(Exhausted { attempts: 1, .. })),
        "{error:?}"
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST", "GET"]);
    assert_eq!(requests[1].path, LIST_PATH);
}

#[tokio::test]
async fn a_probe_that_finds_two_gives_up() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, listed(&[1, 2]));
    let (client, _) = client(&responder, fast_retries());
    let error = client
        .create_artifact(&token(), ISSUE, ARTIFACT_NAME, CREATED)
        .await
        .unwrap_err();
    assert!(
        matches!(error, WriteError::Exhausted(Exhausted { attempts: 1, .. })),
        "{error:?}"
    );
    assert_eq!(methods(&responder.requests()), ["POST", "GET"]);
}

const ISSUE_PATH: &str = "/repos/mintswarm/mintswarm/issues/593";

/// An issue reply holding `kind` as its `type`.
fn typed_issue(kind: &serde_json::Value) -> String {
    serde_json::json!({ "number": 593, "title": "Scratch", "type": kind }).to_string()
}

#[tokio::test]
async fn set_issue_type_patches_the_name_and_returns_the_replys_type() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        typed_issue(&serde_json::json!({ "id": 1, "name": "Plan" })),
    );
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.set_issue_type(&token(), ISSUE, "Plan").await,
        Ok(Some("Plan".to_owned()))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, ISSUE_PATH);
    assert_eq!(body(&requests[0]), serde_json::json!({ "type": "Plan" }));
}

#[tokio::test]
async fn a_reply_without_a_type_names_none() {
    let responder = Responder::start().await;
    responder.reply(200, typed_issue(&serde_json::Value::Null));
    responder.reply(200, r#"{"number": 593}"#);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.set_issue_type(&token(), ISSUE, "Plan").await,
        Ok(None)
    );
    assert_eq!(
        client.set_issue_type(&token(), ISSUE, "Plan").await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_refused_or_missing_type_write_is_classed_by_status() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let (client, _) = client(&responder, single_attempt());
    let endpoint = format!("PATCH {ISSUE_PATH}");
    assert_eq!(
        client.set_issue_type(&token(), ISSUE, "Plan").await,
        Err(WriteError::Refused {
            endpoint: endpoint.clone()
        })
    );
    assert_eq!(
        client.set_issue_type(&token(), ISSUE, "Plan").await,
        Err(WriteError::NotFound { endpoint })
    );
}

#[tokio::test]
async fn set_issue_state_patches_the_state_and_the_reason() {
    let responder = Responder::start().await;
    let cases = [
        (
            IssueState::Closed(CloseReason::Completed),
            serde_json::json!({ "state": "closed", "state_reason": "completed" }),
        ),
        (
            IssueState::Closed(CloseReason::NotPlanned),
            serde_json::json!({ "state": "closed", "state_reason": "not_planned" }),
        ),
        (
            IssueState::Closed(CloseReason::Duplicate),
            serde_json::json!({ "state": "closed", "state_reason": "duplicate" }),
        ),
        (IssueState::Open, serde_json::json!({ "state": "open" })),
    ];
    for _ in &cases {
        responder.reply(200, r#"{"number": 593}"#);
    }
    let (client, _) = client(&responder, single_attempt());
    for (state, _) in &cases {
        assert_eq!(
            client.set_issue_state(&token(), ISSUE, *state).await,
            Ok(())
        );
    }
    let requests = responder.requests();
    assert_eq!(requests.len(), cases.len());
    for (request, (state, sent)) in requests.iter().zip(&cases) {
        assert_eq!(request.method, "PATCH", "{state:?}");
        assert_eq!(request.path, ISSUE_PATH, "{state:?}");
        assert_eq!(body(request), *sent, "{state:?}");
    }
}

#[tokio::test]
async fn a_failed_state_write_is_sent_again() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(200, r#"{"number": 593}"#);
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(
        client
            .set_issue_state(&token(), ISSUE, IssueState::Open)
            .await,
        Ok(())
    );
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn a_refused_state_write_is_classed_by_status() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .set_issue_state(&token(), ISSUE, IssueState::Closed(CloseReason::Completed))
            .await,
        Err(WriteError::Refused {
            endpoint: format!("PATCH {ISSUE_PATH}")
        })
    );
}

const BLOCKED_BY_PATH: &str = "/repos/mintswarm/mintswarm/issues/593/dependencies/blocked_by";
const BLOCKERS_LIST_PATH: &str =
    "/repos/mintswarm/mintswarm/issues/593/dependencies/blocked_by?per_page=100&page=1";
const SUB_ISSUES_PATH: &str = "/repos/mintswarm/mintswarm/issues/593/sub_issues";
const PARENT_PATH: &str = "/repos/mintswarm/mintswarm/issues/601/parent";
const BLOCKER_ID: u64 = 3_600_000_001;
const CHILD: IssueNumber = IssueNumber(601);
const CHILD_ID: u64 = 3_600_000_601;

/// An issue reply with only the fields the link writes read.
fn issue_reply(id: u64, number: u64) -> String {
    format!(r#"{{"id":{id},"number":{number}}}"#)
}

#[tokio::test]
async fn a_blocker_is_added_with_its_id() {
    let responder = Responder::start().await;
    responder.reply(201, issue_reply(4_000, ISSUE.0));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.add_blocked_by(&token(), ISSUE, BLOCKER_ID).await,
        Ok(LinkWrite::Added)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST"]);
    assert_eq!(requests[0].path, BLOCKED_BY_PATH);
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({ "issue_id": BLOCKER_ID })
    );
}

#[tokio::test]
async fn a_blocker_already_listed_after_a_422_is_present() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(200, format!("[{}]", issue_reply(BLOCKER_ID, 12)));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.add_blocked_by(&token(), ISSUE, BLOCKER_ID).await,
        Ok(LinkWrite::Present)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST", "GET"]);
    assert_eq!(requests[1].path, BLOCKERS_LIST_PATH);
}

#[tokio::test]
async fn a_422_without_the_blocker_listed_stays_a_failure() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(200, format!("[{}]", issue_reply(BLOCKER_ID + 1, 13)));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.add_blocked_by(&token(), ISSUE, BLOCKER_ID).await,
        Err(WriteError::Status {
            endpoint: format!("POST {BLOCKED_BY_PATH}"),
            status: 422,
        })
    );
    assert_eq!(methods(&responder.requests()), ["POST", "GET"]);
}

#[tokio::test]
async fn a_sub_issue_is_added_without_replace_parent() {
    let responder = Responder::start().await;
    responder.reply(201, issue_reply(4_000, ISSUE.0));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.add_sub_issue(&token(), ISSUE, CHILD, CHILD_ID).await,
        Ok(LinkWrite::Added)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST"]);
    assert_eq!(requests[0].path, SUB_ISSUES_PATH);
    let sent = body(&requests[0]);
    assert_eq!(sent, serde_json::json!({ "sub_issue_id": CHILD_ID }));
    assert!(sent.get("replace_parent").is_none(), "{sent}");
}

#[tokio::test]
async fn a_sub_issue_whose_child_has_the_parent_after_a_422_is_present() {
    let responder = Responder::start().await;
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(200, issue_reply(4_000, ISSUE.0));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.add_sub_issue(&token(), ISSUE, CHILD, CHILD_ID).await,
        Ok(LinkWrite::Present)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST", "GET"]);
    assert_eq!(requests[1].path, PARENT_PATH);
}

#[tokio::test]
async fn a_422_on_a_child_with_another_parent_or_none_stays_a_failure() {
    let responder = Responder::start().await;
    // Another parent, then no parent at all.
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(200, issue_reply(4_001, 700));
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let (client, _) = client(&responder, single_attempt());
    for _ in 0..2 {
        assert_eq!(
            client.add_sub_issue(&token(), ISSUE, CHILD, CHILD_ID).await,
            Err(WriteError::Status {
                endpoint: format!("POST {SUB_ISSUES_PATH}"),
                status: 422,
            })
        );
    }
    assert_eq!(
        methods(&responder.requests()),
        ["POST", "GET", "POST", "GET"]
    );
}

#[tokio::test]
async fn a_refused_link_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    responder.reply(403, REFUSED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.add_blocked_by(&token(), ISSUE, BLOCKER_ID).await,
        Err(WriteError::Refused {
            endpoint: format!("POST {BLOCKED_BY_PATH}")
        })
    );
    assert_eq!(
        client.add_sub_issue(&token(), ISSUE, CHILD, CHILD_ID).await,
        Err(WriteError::Refused {
            endpoint: format!("POST {SUB_ISSUES_PATH}")
        })
    );
    assert_eq!(methods(&responder.requests()), ["POST", "POST"]);
}

const ISSUES_PATH: &str = "/repos/mintswarm/mintswarm/issues";
const CREATOR: &str = "mintswarm-dev-keeper[bot]";
const ISSUE_TITLE: &str = "feat(core): a child";
const ISSUE_BODY: &str = "Child of #593, key `a`, after: none.\n\n## Problem\n\nIt is needed.\n";
const CREATED_PROBE_PATH: &str = "/repos/mintswarm/mintswarm/issues?creator=mintswarm-dev-keeper%5Bbot%5D&state=all&sort=created&direction=desc&per_page=100&page=1";

/// An issue as GitHub answers a create or lists it, with `title` and `body`.
fn created_reply(number: u64, title: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": number * 10, "number": number, "title": title, "body": body,
        "html_url": format!("https://github.com/mintswarm/mintswarm/issues/{number}"),
        "type": {"id": 3, "name": "Task"},
        "labels": [{"id": 1, "name": "mintswarm"}, {"id": 2, "name": "component:core"}],
    })
}

fn new_issue_labels() -> Vec<String> {
    vec!["mintswarm".to_owned(), "component:core".to_owned()]
}

fn created_issue() -> CreatedIssue {
    CreatedIssue {
        number: IssueNumber(601),
        id: 6010,
        url: "https://github.com/mintswarm/mintswarm/issues/601".to_owned(),
        type_name: Some("Task".to_owned()),
        labels: new_issue_labels(),
        milestone: None,
    }
}

/// Fast retries, and listing waits of a millisecond, so the probe's three reads take no time.
fn creating(responder: &Responder) -> IssueWrites {
    client(responder, fast_retries())
        .0
        .with_listing_waits(vec![Duration::from_millis(1), Duration::from_millis(1)])
}

async fn create(client: &IssueWrites) -> Result<CreatedIssue, WriteError> {
    create_in(client, None).await
}

/// Creates the test issue in the milestone numbered `milestone`, or in none.
async fn create_in(
    client: &IssueWrites,
    milestone: Option<u64>,
) -> Result<CreatedIssue, WriteError> {
    let labels = new_issue_labels();
    let issue = NewIssue {
        title: ISSUE_TITLE,
        body: ISSUE_BODY,
        labels: &labels,
        type_name: Some("Task"),
        milestone,
    };
    client
        .create_issue(&token(), &issue, &Login(CREATOR.to_owned()))
        .await
}

#[test]
fn the_probe_reads_three_times_5_s_and_10_s_apart() {
    assert_eq!(
        LISTING_WAITS,
        [Duration::from_secs(5), Duration::from_secs(10)]
    );
}

#[tokio::test]
async fn an_issue_is_created_with_its_type_and_labels() {
    let responder = Responder::start().await;
    responder.reply(201, created_reply(601, ISSUE_TITLE, ISSUE_BODY).to_string());
    let client = creating(&responder);
    assert_eq!(create(&client).await, Ok(created_issue()));
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST"]);
    assert_eq!(requests[0].path, ISSUES_PATH);
    let sent = body(&requests[0]);
    assert_eq!(
        sent,
        serde_json::json!({
            "title": ISSUE_TITLE, "body": ISSUE_BODY,
            "labels": ["mintswarm", "component:core"], "type": "Task",
        })
    );
    assert!(sent.get("milestone").is_none(), "{sent}");
}

#[tokio::test]
async fn an_issue_created_without_a_type_sends_no_type() {
    let responder = Responder::start().await;
    let mut reply = created_reply(601, ISSUE_TITLE, ISSUE_BODY);
    reply["type"] = serde_json::Value::Null;
    responder.reply(201, reply.to_string());
    let client = creating(&responder);
    let labels = new_issue_labels();
    let issue = NewIssue {
        title: ISSUE_TITLE,
        body: ISSUE_BODY,
        labels: &labels,
        type_name: None,
        milestone: None,
    };
    let created = client
        .create_issue(&token(), &issue, &Login(CREATOR.to_owned()))
        .await;
    assert_eq!(
        created,
        Ok(CreatedIssue {
            type_name: None,
            ..created_issue()
        })
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST"]);
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({
            "title": ISSUE_TITLE, "body": ISSUE_BODY,
            "labels": ["mintswarm", "component:core"],
        })
    );
}

#[tokio::test]
async fn read_issue_returns_the_number_id_url_type_labels_and_milestone() {
    let responder = Responder::start().await;
    let mut reply = created_reply(601, ISSUE_TITLE, ISSUE_BODY);
    reply["milestone"] =
        serde_json::json!({ "id": 14_000_032, "number": 32, "title": "[MVP] Filing" });
    responder.reply(200, reply.to_string());
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.read_issue(&token(), IssueNumber(601)).await,
        Ok(CreatedIssue {
            milestone: Some(32),
            ..created_issue()
        })
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET"]);
    assert_eq!(requests[0].path, "/repos/mintswarm/mintswarm/issues/601");
}

#[tokio::test]
async fn read_issue_is_not_found_on_a_404_and_unexpected_on_another_shape() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    responder.reply(200, r#"{"number": 601}"#);
    responder.reply(403, REFUSED);
    let (client, _) = client(&responder, single_attempt());
    let token = token();
    for expected in ["not found", "unexpected", "refused"] {
        let read = client.read_issue(&token, IssueNumber(601)).await;
        let matched = match expected {
            "not found" => matches!(read, Err(WriteError::NotFound { .. })),
            "unexpected" => matches!(read, Err(WriteError::Unexpected { .. })),
            _ => matches!(read, Err(WriteError::Refused { .. })),
        };
        assert!(matched, "{expected}: {read:?}");
    }
}

#[tokio::test]
async fn an_issue_is_created_with_its_type_labels_and_milestone() {
    let responder = Responder::start().await;
    let mut reply = created_reply(601, ISSUE_TITLE, ISSUE_BODY);
    reply["milestone"] =
        serde_json::json!({ "id": 14_000_032, "number": 32, "title": "[MVP] Filing" });
    responder.reply(201, reply.to_string());
    let client = creating(&responder);
    assert_eq!(
        create_in(&client, Some(32)).await,
        Ok(CreatedIssue {
            milestone: Some(32),
            ..created_issue()
        })
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST"]);
    assert_eq!(requests[0].path, ISSUES_PATH);
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({
            "title": ISSUE_TITLE, "body": ISSUE_BODY,
            "labels": ["mintswarm", "component:core"], "type": "Task",
            "milestone": 32,
        })
    );
}

#[tokio::test]
async fn a_lost_create_the_probe_finds_is_not_sent_again() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let other = created_reply(600, ISSUE_TITLE, "Another body.");
    let found = created_reply(601, ISSUE_TITLE, ISSUE_BODY);
    responder.reply(200, serde_json::json!([found, other]).to_string());
    let client = creating(&responder);
    assert_eq!(create(&client).await, Ok(created_issue()));
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST", "GET"]);
    assert_eq!(requests[1].path, CREATED_PROBE_PATH);
}

#[tokio::test]
async fn a_lost_create_found_on_a_later_read_is_not_sent_again() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, "[]");
    responder.reply(
        200,
        serde_json::json!([created_reply(601, ISSUE_TITLE, ISSUE_BODY)]).to_string(),
    );
    let client = creating(&responder);
    assert_eq!(create(&client).await, Ok(created_issue()));
    assert_eq!(methods(&responder.requests()), ["POST", "GET", "GET"]);
}

#[tokio::test]
async fn a_lost_create_never_found_gives_up_after_three_reads() {
    let responder = Responder::start().await;
    responder.drop_connection();
    for _ in 0..3 {
        responder.reply(200, "[]");
    }
    let client = creating(&responder);
    let error = create(&client).await.unwrap_err();
    assert!(
        matches!(error, WriteError::Exhausted(Exhausted { attempts: 1, .. })),
        "{error:?}"
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["POST", "GET", "GET", "GET"]);
    assert!(requests[1..].iter().all(|r| r.path == CREATED_PROBE_PATH));
}

#[tokio::test]
async fn a_probe_that_finds_two_issues_gives_up_at_once() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let one = created_reply(601, ISSUE_TITLE, ISSUE_BODY);
    let two = created_reply(602, ISSUE_TITLE, ISSUE_BODY);
    responder.reply(200, serde_json::json!([one, two]).to_string());
    let client = creating(&responder);
    let error = create(&client).await.unwrap_err();
    assert!(matches!(error, WriteError::Exhausted(_)), "{error:?}");
    assert_eq!(methods(&responder.requests()), ["POST", "GET"]);
}

#[tokio::test]
async fn a_refused_create_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let client = creating(&responder);
    assert_eq!(
        create(&client).await,
        Err(WriteError::Refused {
            endpoint: format!("POST {ISSUES_PATH}")
        })
    );
    assert_eq!(methods(&responder.requests()), ["POST"]);
}

const CLOSE_DUPLICATE_REQUEST: &str = include_str!("fixtures/writes/close-duplicate-request.json");
const ISSUE_CLOSED_DUPLICATE: &str = include_str!("fixtures/writes/issue-closed-duplicate.json");
const RECENT_ISSUES: &str = include_str!("fixtures/writes/recent-issues.json");
const DUPLICATED_ID: u64 = 3_000_185;

/// An issue reply closed with `reason`.
fn closed_reply(reason: &str) -> String {
    serde_json::json!({ "number": 593, "state": "closed", "state_reason": reason }).to_string()
}

fn closed(reason: &str) -> ClosedIssue {
    ClosedIssue {
        state: "closed".to_owned(),
        state_reason: Some(reason.to_owned()),
    }
}

#[tokio::test]
async fn close_issue_sends_the_reason_and_the_duplicate_target() {
    let responder = Responder::start().await;
    responder.reply(200, closed_reply("completed"));
    responder.reply(200, closed_reply("not_planned"));
    responder.reply(200, ISSUE_CLOSED_DUPLICATE);
    let (client, _) = client(&responder, single_attempt());
    let cases = [
        (IssueClose::Completed, "completed"),
        (IssueClose::NotPlanned, "not_planned"),
        (IssueClose::Duplicate { of: DUPLICATED_ID }, "duplicate"),
    ];
    for (close, reason) in cases {
        assert_eq!(
            client.close_issue(&token(), ISSUE, close).await,
            Ok(closed(reason)),
            "{close:?}"
        );
    }
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["PATCH", "PATCH", "PATCH"]);
    assert!(requests.iter().all(|request| request.path == ISSUE_PATH));
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({ "state": "closed", "state_reason": "completed" })
    );
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({ "state": "closed", "state_reason": "not_planned" })
    );
    let duplicate: serde_json::Value = serde_json::from_str(CLOSE_DUPLICATE_REQUEST).unwrap();
    assert_eq!(body(&requests[2]), duplicate);
}

#[tokio::test]
async fn closing_an_already_closed_issue_with_the_same_reason_succeeds() {
    let responder = Responder::start().await;
    // GitHub answers the issue as it holds it: closed as the duplicate it already was.
    responder.reply(200, ISSUE_CLOSED_DUPLICATE);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .close_issue(&token(), ISSUE, IssueClose::Duplicate { of: DUPLICATED_ID })
            .await,
        Ok(closed("duplicate"))
    );
    assert_eq!(methods(&responder.requests()), ["PATCH"]);
}

#[tokio::test]
async fn a_closed_issue_is_closed_again_with_another_reason_through_its_status() {
    let cases = [
        (
            IssueClose::Duplicate { of: DUPLICATED_ID },
            "duplicate",
            serde_json::json!({ "status": "Duplicate", "duplicate_issue_id": DUPLICATED_ID }),
        ),
        (
            IssueClose::NotPlanned,
            "not_planned",
            serde_json::json!({ "status": "Not planned" }),
        ),
    ];
    for (close, reason, status) in cases {
        let responder = Responder::start().await;
        // Closed as completed, GitHub keeps that reason on the first PATCH, then takes the
        // status.
        responder.reply(200, closed_reply("completed"));
        responder.reply(200, closed_reply(reason));
        let (client, _) = client(&responder, single_attempt());
        assert_eq!(
            client.close_issue(&token(), ISSUE, close).await,
            Ok(closed(reason)),
            "{close:?}"
        );
        let requests = responder.requests();
        assert_eq!(methods(&requests), ["PATCH", "PATCH"], "{close:?}");
        assert!(requests.iter().all(|request| request.path == ISSUE_PATH));
        assert_eq!(body(&requests[1]), status, "{close:?}");
        // Neither PATCH reopens the issue.
        assert!(
            requests
                .iter()
                .all(|request| body(request)["state"] != "open")
        );
    }
}

#[tokio::test]
async fn a_reason_github_keeps_after_the_status_is_answered_as_it_holds_it() {
    let responder = Responder::start().await;
    responder.reply(200, closed_reply("completed"));
    responder.reply(200, closed_reply("completed"));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .close_issue(&token(), ISSUE, IssueClose::NotPlanned)
            .await,
        Ok(closed("completed"))
    );
    assert_eq!(methods(&responder.requests()), ["PATCH", "PATCH"]);
}

#[tokio::test]
async fn a_failed_close_is_sent_again() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(200, closed_reply("completed"));
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(
        client
            .close_issue(&token(), ISSUE, IssueClose::Completed)
            .await,
        Ok(closed("completed"))
    );
    assert_eq!(methods(&responder.requests()), ["PATCH", "PATCH"]);
}

#[tokio::test]
async fn a_refused_close_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .close_issue(&token(), ISSUE, IssueClose::Completed)
            .await,
        Err(WriteError::Refused {
            endpoint: format!("PATCH {ISSUE_PATH}")
        })
    );
}

/// An issue reply holding `title` and `body`.
fn text_reply(title: &str, body: &str) -> String {
    serde_json::json!({ "number": 593, "state": "closed", "title": title, "body": body })
        .to_string()
}

#[tokio::test]
async fn an_issue_text_update_sends_the_body_and_the_title_only_when_given() {
    let responder = Responder::start().await;
    responder.reply(200, text_reply("Old title", "New body"));
    responder.reply(200, text_reply("New title", "New body"));
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .update_issue_text(&token(), ISSUE, None, "New body")
            .await,
        Ok(EditedIssue {
            title: "Old title".to_owned(),
            body: "New body".to_owned(),
        })
    );
    assert_eq!(
        client
            .update_issue_text(&token(), ISSUE, Some("New title"), "New body")
            .await,
        Ok(EditedIssue {
            title: "New title".to_owned(),
            body: "New body".to_owned(),
        })
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["PATCH", "PATCH"]);
    assert!(requests.iter().all(|request| request.path == ISSUE_PATH));
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({ "body": "New body" })
    );
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({ "body": "New body", "title": "New title" })
    );
}

#[tokio::test]
async fn an_issue_text_update_reads_a_null_body_as_empty_and_refuses_a_missing_title() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        serde_json::json!({ "number": 593, "title": "T", "body": null }).to_string(),
    );
    responder.reply(200, serde_json::json!({ "number": 593 }).to_string());
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.update_issue_text(&token(), ISSUE, None, "").await,
        Ok(EditedIssue {
            title: "T".to_owned(),
            body: String::new(),
        })
    );
    assert!(matches!(
        client.update_issue_text(&token(), ISSUE, None, "").await,
        Err(WriteError::Unexpected { .. })
    ));
}

#[tokio::test]
async fn a_failed_issue_text_update_is_sent_again() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(200, text_reply("T", "B"));
    let (client, _) = client(&responder, fast_retries());
    assert_eq!(
        client
            .update_issue_text(&token(), ISSUE, None, "B")
            .await
            .map(|edited| edited.body),
        Ok("B".to_owned())
    );
    assert_eq!(methods(&responder.requests()), ["PATCH", "PATCH"]);
}

#[tokio::test]
async fn a_refused_issue_text_update_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client.update_issue_text(&token(), ISSUE, None, "B").await,
        Err(WriteError::Refused {
            endpoint: format!("PATCH {ISSUE_PATH}")
        })
    );
}

const BEE: &str = "mintswarm-dev-bee[bot]";
/// 2026-11-26T10:00:00Z.
const SINCE: u64 = NOW - 2 * 3600;
const RECENT_PAGE_1: &str = "/repos/mintswarm/mintswarm/issues?creator=mintswarm-dev-bee%5Bbot%5D&state=all&sort=created&direction=desc&since=2026-11-26T10%3A00%3A00Z&per_page=100&page=1";
const RECENT_PAGE_2: &str = "/repos/mintswarm/mintswarm/issues?creator=mintswarm-dev-bee%5Bbot%5D&state=all&sort=created&direction=desc&since=2026-11-26T10%3A00%3A00Z&per_page=100&page=2";

fn since() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(SINCE)
}

async fn recent(client: &IssueWrites) -> Result<Vec<RecentIssue>, WriteError> {
    client
        .recent_issues(&token(), &Login(BEE.to_owned()), since())
        .await
}

/// The entries of [`RECENT_ISSUES`] numbered `numbers`, in its order.
fn recent_entries(numbers: &[u64]) -> Vec<serde_json::Value> {
    let page: Vec<serde_json::Value> = serde_json::from_str(RECENT_ISSUES).unwrap();
    page.into_iter()
        .filter(|entry| numbers.contains(&entry["number"].as_u64().unwrap()))
        .collect()
}

fn recent_612() -> RecentIssue {
    RecentIssue {
        number: IssueNumber(612),
        id: 3_600_000_612,
        url: "https://github.com/mintswarm/mintswarm/issues/612".to_owned(),
        title: "Decision: the filing tool keeps one standing decision per issue".to_owned(),
        body: "Filed by the bee.".to_owned(),
        state: "open".to_owned(),
        state_reason: None,
        created_at: UNIX_EPOCH + Duration::from_secs(SINCE + 5400),
    }
}

fn recent_609() -> RecentIssue {
    RecentIssue {
        number: IssueNumber(609),
        id: 3_600_000_609,
        url: "https://github.com/mintswarm/mintswarm/issues/609".to_owned(),
        title: "Decision: a decision filed twice".to_owned(),
        body: String::new(),
        state: "closed".to_owned(),
        state_reason: Some("duplicate".to_owned()),
        created_at: since(),
    }
}

#[tokio::test]
async fn recent_issues_are_the_bots_issues_created_since_newest_first() {
    let responder = Responder::start().await;
    responder.reply(200, RECENT_ISSUES);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(recent(&client).await, Ok(vec![recent_612(), recent_609()]));
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET"]);
    assert_eq!(requests[0].path, RECENT_PAGE_1);
    assert!(!requests[0].path.contains("/search/"));
}

#[tokio::test]
async fn recent_issues_read_the_next_page_until_an_older_issue() {
    let responder = Responder::start().await;
    let next = format!(r#"<https://api.github.com{RECENT_PAGE_2}>; rel="next""#);
    responder.reply_with(
        200,
        &[("link", &next)],
        serde_json::Value::Array(recent_entries(&[612, 611])).to_string(),
    );
    // The older issue ends the listing, though GitHub names a further page.
    responder.reply_with(
        200,
        &[("link", &next)],
        serde_json::Value::Array(recent_entries(&[609, 600])).to_string(),
    );
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(recent(&client).await, Ok(vec![recent_612(), recent_609()]));
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "GET"]);
    assert_eq!(requests[0].path, RECENT_PAGE_1);
    assert_eq!(requests[1].path, RECENT_PAGE_2);
}

#[tokio::test]
async fn a_refused_listing_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        recent(&client).await,
        Err(WriteError::Refused {
            endpoint: format!("GET {RECENT_PAGE_1}")
        })
    );
}

#[tokio::test]
async fn a_403_with_no_message_is_a_refusal() {
    let responder = Responder::start().await;
    responder.reply(403, "");
    responder.reply(403, "");
    let (client, _) = client(&responder, single_attempt());
    assert_eq!(
        client
            .close_issue(&token(), ISSUE, IssueClose::Completed)
            .await,
        Err(WriteError::Refused {
            endpoint: format!("PATCH {ISSUE_PATH}")
        })
    );
    assert_eq!(
        recent(&client).await,
        Err(WriteError::Refused {
            endpoint: format!("GET {RECENT_PAGE_1}")
        })
    );
}

#[tokio::test]
async fn a_rate_limited_403_on_a_listing_is_not_a_refusal() {
    let responder = Responder::start().await;
    let reset = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 30;
    responder.reply_with(
        403,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset.to_string()),
        ],
        REFUSED,
    );
    let (client, _) = client(&responder, single_attempt());
    let error = recent(&client).await.unwrap_err();
    assert!(
        matches!(
            error,
            WriteError::Exhausted(Exhausted {
                last: Failure::RateLimited { .. },
                ..
            })
        ),
        "{error:?}"
    );
}
