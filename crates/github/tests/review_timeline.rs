//! A pull request's review requests, reviews and dismissals against a scripted local server answering with
//! a recorded timeline, scrubbed: an approval dismissed by a push and its reviewer asked again.
//! Their order and fields, a dismissal without a commit, a team's request, a review without a
//! user, paging, and a review or dismissal without its fields.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{Login, ReviewTimelineEvent};
use mintswarm_github::{GitHubReads, Kinds, ReadError, RetryPolicy, Token};
use serde_json::{Value, json};
use support::Responder;

const TIMELINE: &str = include_str!("fixtures/reads/review-timeline.json");
const TIMELINE_PATH: &str = "/repos/acme/widgets/issues/7/timeline";
const PR: PrNumber = PrNumber(7);
/// The place of the first recorded review in [`TIMELINE`].
const REVIEW: usize = 1;
/// The place of the recorded dismissal in [`TIMELINE`].
const DISMISSAL: usize = 3;

async fn read(responder: &Responder) -> Result<Vec<ReviewTimelineEvent>, ReadError> {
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
    .read_review_timeline(&Token::new("ghs_t1mel1neT0kenV4lue".to_owned(), 0), PR)
    .await
}

/// The recorded entries, changed by `change`.
fn changed(change: impl FnOnce(&mut Value)) -> String {
    let mut entries: Value = serde_json::from_str(TIMELINE).unwrap();
    change(&mut entries);
    entries.to_string()
}

fn requested() -> ReviewTimelineEvent {
    ReviewTimelineEvent::Requested {
        login: Login("ada".to_owned()),
    }
}

fn reviewed(state: &str) -> ReviewTimelineEvent {
    ReviewTimelineEvent::Reviewed {
        login: Login("ada".to_owned()),
        state: state.to_owned(),
    }
}

/// Every event of [`TIMELINE`], its dismissal by `commit`.
fn recorded(commit: Option<&str>) -> [ReviewTimelineEvent; 6] {
    [
        requested(),
        reviewed("approved"),
        reviewed("dismissed"),
        dismissed(commit),
        requested(),
        reviewed("approved"),
    ]
}

fn dismissed(commit: Option<&str>) -> ReviewTimelineEvent {
    ReviewTimelineEvent::Dismissed {
        review: 6_409_543_192,
        was: "approved".to_owned(),
        commit: commit.map(|commit| RevId(commit.to_owned())),
    }
}

const DISMISSING: &str = "d3910c51c2900c7dc81631028b4e9545fa3b8f1a";

#[tokio::test]
async fn reads_the_requests_the_reviews_and_the_dismissal_in_order() {
    let responder = Responder::start().await;
    responder.reply(200, TIMELINE);
    assert_eq!(read(&responder).await.unwrap(), recorded(Some(DISMISSING)));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        format!("{TIMELINE_PATH}?per_page=100&page=1")
    );
}

#[tokio::test]
async fn a_dismissal_without_a_commit_is_read_with_none() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(|entries| {
            entries[DISMISSAL]["dismissed_review"]["dismissal_commit_id"] = Value::Null;
        }),
    );
    assert_eq!(read(&responder).await.unwrap(), recorded(None));
}

#[tokio::test]
async fn a_team_request_is_left_out() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(|entries| {
            let request = entries[0].as_object_mut().unwrap();
            request.remove("requested_reviewer");
            request.insert("requested_team".to_owned(), json!({ "slug": "owners" }));
        }),
    );
    assert_eq!(
        read(&responder).await.unwrap(),
        recorded(Some(DISMISSING))[1..]
    );
}

#[tokio::test]
async fn a_review_without_a_user_is_left_out() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(|entries| entries[REVIEW]["user"] = Value::Null),
    );
    let mut expected = recorded(Some(DISMISSING)).to_vec();
    expected.remove(REVIEW);
    assert_eq!(read(&responder).await.unwrap(), expected);
}

#[tokio::test]
async fn a_review_without_its_state_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(|entries| {
            entries[REVIEW].as_object_mut().unwrap().remove("state");
        }),
    );
    let events = read(&responder).await;
    assert!(
        matches!(events, Err(ReadError::Unexpected { .. })),
        "{events:?}"
    );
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
    assert_eq!(read(&responder).await.unwrap(), recorded(Some(DISMISSING)));
    assert_eq!(
        responder.requests()[1].path,
        format!("{TIMELINE_PATH}?per_page=100&page=2")
    );
}

#[tokio::test]
async fn a_dismissal_without_its_review_or_state_is_unexpected() {
    for field in ["review_id", "state"] {
        let responder = Responder::start().await;
        responder.reply(
            200,
            changed(|entries| {
                entries[DISMISSAL]["dismissed_review"]
                    .as_object_mut()
                    .unwrap()
                    .remove(field);
            }),
        );
        let events = read(&responder).await;
        assert!(
            matches!(events, Err(ReadError::Unexpected { .. })),
            "{field}: {events:?}"
        );
    }
}
