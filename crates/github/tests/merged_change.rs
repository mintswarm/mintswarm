//! A commit's merged pull request, its merger and its reviews at the merge (R20), against a
//! scripted local server. The fixtures were built by hand in the shape of the recorded ones and
//! of GitHub's documented responses, not recorded: a squash-merged commit's pull request listing,
//! the pull request, and its timeline with a dismissed review, an approval, the merge and a
//! review after it. The composite read, each read alone, a direct push, another merge commit, a
//! deleted merger, a dismissal before and after the merge, missing fields and paging.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::auth::{MergeReviewState, MergedChange, ReviewAtMerge, TimedReviewEvent};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CommitPull, GitHubReads, Kinds, ReadError, RetryPolicy, Token};
use serde_json::{Value, json};
use support::Responder;

const COMMIT_PULLS: &str = include_str!("fixtures/reads/commit-pulls.json");
const PULL: &str = include_str!("fixtures/reads/pull-merged.json");
const TIMELINE: &str = include_str!("fixtures/reads/merged-timeline.json");
/// The squash commit the fixtures merge.
const COMMIT: &str = "5e7f3a91c04b2d68e1f0a9b8c7d6e5f4a3b2c1d0";
const PULLS_PATH: &str = "/repos/acme/widgets/commits/5e7f3a91c04b2d68e1f0a9b8c7d6e5f4a3b2c1d0/pulls?per_page=100&page=1";
const PULL_PATH: &str = "/repos/acme/widgets/pulls/412";
const TIMELINE_PATH: &str = "/repos/acme/widgets/issues/412/timeline";
const PR: PrNumber = PrNumber(412);
/// The place of `carol`'s dismissed review in [`TIMELINE`].
const CAROL: usize = 2;
/// The place of the dismissal of `carol`'s review in [`TIMELINE`].
const DISMISSAL: usize = 3;
/// The place of `ada`'s approval in [`TIMELINE`].
const ADA: usize = 4;
const CAROL_REVIEW: u64 = 1_000_601;
const ADA_REVIEW: u64 = 1_000_602;
const MERGED_AT: &str = "2026-12-20T12:00:00Z";

fn client(responder: &Responder) -> GitHubReads {
    GitHubReads::new(
        &responder.base,
        "acme",
        "widgets",
        Kinds::issue_types([]),
        Vec::new(),
        Login("bot[bot]".into()),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    })
}

fn token() -> Token {
    Token::new("ghs_m3rgedChang3T0kenV4lue".to_owned(), 0)
}

fn commit() -> RevId {
    RevId(COMMIT.to_owned())
}

async fn merged_change(responder: &Responder) -> Result<Option<MergedChange>, ReadError> {
    client(responder)
        .read_merged_change(&token(), &commit())
        .await
}

async fn review_states(responder: &Responder) -> Result<Vec<TimedReviewEvent>, ReadError> {
    client(responder).read_review_states(&token(), PR).await
}

/// `fixture` changed by `change`.
fn changed(fixture: &str, change: impl FnOnce(&mut Value)) -> String {
    let mut body: Value = serde_json::from_str(fixture).unwrap();
    change(&mut body);
    body.to_string()
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn at_merge(review: u64, reviewer: &str, state: MergeReviewState) -> ReviewAtMerge {
    ReviewAtMerge {
        review,
        reviewer: login(reviewer),
        state,
    }
}

/// The change the fixtures describe, with `carol`'s review in `carol` and `ada`'s in `ada`.
fn change(carol: MergeReviewState, ada: MergeReviewState) -> MergedChange {
    MergedChange {
        pull: PR,
        author: Some(login("bob")),
        merged_by: Some(login("ada")),
        reviews: vec![
            at_merge(CAROL_REVIEW, "carol", carol),
            at_merge(ADA_REVIEW, "ada", ada),
        ],
    }
}

/// Serves the three fixtures, the timeline as `timeline`.
fn serve(responder: &Responder, timeline: impl Into<String>) {
    responder.reply(200, COMMIT_PULLS);
    responder.reply(200, PULL);
    responder.reply(200, timeline);
}

#[tokio::test]
async fn reads_a_squash_merged_commits_change() {
    let responder = Responder::start().await;
    serve(&responder, TIMELINE);
    assert_eq!(
        merged_change(&responder).await.unwrap(),
        Some(change(
            MergeReviewState::Dismissed,
            MergeReviewState::Approved
        ))
    );
    let paths: Vec<String> = responder
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        [
            PULLS_PATH.to_owned(),
            PULL_PATH.to_owned(),
            format!("{TIMELINE_PATH}?per_page=100&page=1"),
        ]
    );
}

#[tokio::test]
async fn reads_a_commits_pull_requests() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_PULLS);
    assert_eq!(
        client(&responder)
            .read_commit_pulls(&token(), &commit())
            .await
            .unwrap(),
        [CommitPull {
            number: PR,
            base: BranchName("master".to_owned()),
            merged_at: Some(MERGED_AT.to_owned()),
        }]
    );
    assert_eq!(responder.requests()[0].path, PULLS_PATH);
}

#[tokio::test]
async fn reads_the_review_states_with_their_ids_and_times() {
    let responder = Responder::start().await;
    responder.reply(200, TIMELINE);
    let reviewed =
        |review, reviewer: &str, state: &str, submitted_at: &str| TimedReviewEvent::Reviewed {
            review,
            reviewer: login(reviewer),
            state: state.to_owned(),
            submitted_at: submitted_at.to_owned(),
        };
    assert_eq!(
        review_states(&responder).await.unwrap(),
        [
            reviewed(CAROL_REVIEW, "carol", "dismissed", "2026-12-20T10:00:00Z"),
            TimedReviewEvent::Dismissed {
                review: CAROL_REVIEW,
                was: "approved".to_owned(),
                at: "2026-12-20T10:30:00Z".to_owned(),
            },
            reviewed(ADA_REVIEW, "ada", "approved", "2026-12-20T11:00:00Z"),
            reviewed(1_000_603, "ada", "commented", "2026-12-20T13:00:00Z"),
        ]
    );
}

#[tokio::test]
async fn a_commit_without_a_pull_request_has_no_change() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    assert_eq!(merged_change(&responder).await.unwrap(), None);
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn an_unmerged_pull_request_is_not_read() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(COMMIT_PULLS, |pulls| pulls[0]["merged_at"] = Value::Null),
    );
    assert_eq!(merged_change(&responder).await.unwrap(), None);
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_pull_request_merged_as_another_commit_is_no_change() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_PULLS);
    responder.reply(
        200,
        changed(PULL, |pull| {
            pull["merge_commit_sha"] = json!("0000000000000000000000000000000000000412");
        }),
    );
    assert_eq!(merged_change(&responder).await.unwrap(), None);
    assert_eq!(responder.requests().len(), 2);
}

/// Any but the last commit of a rebase merge: GitHub lists the pull request that introduced it,
/// whose merge commit is the last rebased commit, so the commit reads as no change.
#[tokio::test]
async fn an_earlier_commit_of_a_rebase_merge_is_no_change() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_PULLS);
    responder.reply(
        200,
        changed(PULL, |pull| {
            pull["merge_commit_sha"] = json!("9a8b7c6d5e4f30211f0e9d8c7b6a5f4e3d2c1b0a");
        }),
    );
    assert_eq!(merged_change(&responder).await.unwrap(), None);
    let paths: Vec<String> = responder
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(paths, [PULLS_PATH.to_owned(), PULL_PATH.to_owned()]);
}

#[tokio::test]
async fn a_deleted_merger_is_read_as_none() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_PULLS);
    responder.reply(200, changed(PULL, |pull| pull["merged_by"] = Value::Null));
    responder.reply(200, TIMELINE);
    let change = merged_change(&responder).await.unwrap().unwrap();
    assert_eq!(change.merged_by, None);
    assert_eq!(change.author, Some(login("bob")));
}

#[tokio::test]
async fn a_merged_pull_request_without_its_merge_time_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_PULLS);
    responder.reply(200, changed(PULL, |pull| pull["merged_at"] = Value::Null));
    let change = merged_change(&responder).await;
    assert!(
        matches!(change, Err(ReadError::Unexpected { .. })),
        "{change:?}"
    );
}

#[tokio::test]
async fn a_dismissal_before_the_merge_is_dismissed() {
    let responder = Responder::start().await;
    serve(
        &responder,
        changed(TIMELINE, |entries| {
            entries[ADA]["state"] = json!("dismissed");
            let mut dismissal = entries[DISMISSAL].clone();
            dismissal["dismissed_review"]["review_id"] = json!(ADA_REVIEW);
            dismissal["created_at"] = json!("2026-12-20T11:30:00Z");
            entries.as_array_mut().unwrap().insert(ADA + 1, dismissal);
        }),
    );
    assert_eq!(
        merged_change(&responder).await.unwrap(),
        Some(change(
            MergeReviewState::Dismissed,
            MergeReviewState::Dismissed
        ))
    );
}

#[tokio::test]
async fn a_dismissal_after_the_merge_stays_approved() {
    let responder = Responder::start().await;
    serve(
        &responder,
        changed(TIMELINE, |entries| {
            let mut dismissal = entries.as_array_mut().unwrap().remove(DISMISSAL);
            dismissal["created_at"] = json!("2026-12-20T12:30:00Z");
            entries.as_array_mut().unwrap().push(dismissal);
        }),
    );
    assert_eq!(
        merged_change(&responder).await.unwrap(),
        Some(change(
            MergeReviewState::Approved,
            MergeReviewState::Approved
        ))
    );
}

#[tokio::test]
async fn a_review_without_its_id_or_submission_time_is_unexpected() {
    for field in ["id", "submitted_at"] {
        let responder = Responder::start().await;
        responder.reply(
            200,
            changed(TIMELINE, |entries| {
                entries[CAROL].as_object_mut().unwrap().remove(field);
            }),
        );
        let events = review_states(&responder).await;
        assert!(
            matches!(events, Err(ReadError::Unexpected { .. })),
            "{field}: {events:?}"
        );
    }
}

#[tokio::test]
async fn a_dismissal_without_its_time_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(TIMELINE, |entries| {
            entries[DISMISSAL]
                .as_object_mut()
                .unwrap()
                .remove("created_at");
        }),
    );
    let events = review_states(&responder).await;
    assert!(
        matches!(events, Err(ReadError::Unexpected { .. })),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_review_without_a_user_is_left_out() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(TIMELINE, |entries| entries[CAROL]["user"] = Value::Null),
    );
    let events = review_states(&responder).await.unwrap();
    assert_eq!(events.len(), 3);
    assert!(matches!(
        &events[0],
        TimedReviewEvent::Dismissed { review, .. } if *review == CAROL_REVIEW
    ));
}

#[tokio::test]
async fn the_timeline_is_read_page_by_page() {
    let responder = Responder::start().await;
    let entries: Vec<Value> = serde_json::from_str(TIMELINE).unwrap();
    let next = format!(
        "<{}{TIMELINE_PATH}?per_page=100&page=2>; rel=\"next\"",
        responder.base
    );
    responder.reply_with(
        200,
        &[("link", next.as_str())],
        Value::Array(entries[..DISMISSAL].to_vec()).to_string(),
    );
    responder.reply(200, Value::Array(entries[DISMISSAL..].to_vec()).to_string());
    assert_eq!(review_states(&responder).await.unwrap().len(), 4);
    assert_eq!(
        responder.requests()[1].path,
        format!("{TIMELINE_PATH}?per_page=100&page=2")
    );
}
