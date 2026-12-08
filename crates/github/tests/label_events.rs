//! A pull request's timeline label events against a scripted local server answering with
//! recorded-shape replies: only `labeled` and `unlabeled` entries, in GitHub's order, with their
//! label, actor and App, paged, and the token's permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::num::NonZeroU64;
use std::time::Duration;

use mintswarm_domain::cla::{LabelEvent, LabelEventKind};
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{LabelEventReads, Permissions, ReadError, RetryPolicy, Token};
use serde_json::Value;
use support::Responder;

const TOKEN: &str = "ghs_t1mel1neT0kenV4lue";
const TIMELINE: &str = include_str!("fixtures/cla/timeline.json");
const TIMELINE_PATH: &str = "/repos/acme/widgets/issues/7/timeline";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> LabelEventReads {
    LabelEventReads::new(&responder.base, "acme", "widgets")
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn event(
    kind: LabelEventKind,
    label: &str,
    actor: Option<&str>,
    app: Option<&str>,
    created_at: &str,
    id: u64,
) -> LabelEvent {
    LabelEvent {
        kind,
        label: label.to_owned(),
        actor: actor.map(|login| Login(login.to_owned())),
        app: app.map(str::to_owned),
        created_at: created_at.to_owned(),
        id: NonZeroU64::new(id).unwrap(),
    }
}

#[test]
fn label_event_permissions_are_reading_issues_and_pull_requests() {
    assert_eq!(
        LabelEventReads::permissions(),
        Permissions::read(["issues", "pull_requests", "metadata"])
    );
}

#[tokio::test]
async fn reads_labeled_and_unlabeled_in_order() {
    let responder = Responder::start().await;
    responder.reply(200, TIMELINE);
    let events = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            event(
                LabelEventKind::Labeled,
                "cla-pending",
                Some("ada"),
                None,
                "2026-12-01T10:01:00Z",
                9001,
            ),
            event(
                LabelEventKind::Unlabeled,
                "cla-pending",
                Some("mintswarm-dev-keeper[bot]"),
                Some("mintswarm-dev-keeper"),
                "2026-12-01T10:03:00Z",
                9002,
            ),
            event(
                LabelEventKind::Labeled,
                "cla-signed",
                Some("mintswarm-dev-keeper[bot]"),
                Some("mintswarm-dev-keeper"),
                "2026-12-01T10:03:01Z",
                9003,
            ),
            event(
                LabelEventKind::Unlabeled,
                "cla-signed",
                None,
                None,
                "2026-12-01T11:00:00Z",
                9004,
            ),
        ]
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        format!("{TIMELINE_PATH}?per_page=100&page=1")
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
        Value::Array(entries[..2].to_vec()).to_string(),
    );
    responder.reply(200, Value::Array(entries[2..].to_vec()).to_string());
    let events = client(&responder)
        .read(&token(), PrNumber(7))
        .await
        .unwrap();
    let ids: Vec<u64> = events.iter().map(|event| event.id.get()).collect();
    assert_eq!(ids, [9001, 9002, 9003, 9004]);
    assert_eq!(
        responder.requests()[1].path,
        format!("{TIMELINE_PATH}?per_page=100&page=2")
    );
}

#[tokio::test]
async fn a_label_event_without_its_label_is_unexpected() {
    let responder = Responder::start().await;
    let mut entries: Value = serde_json::from_str(TIMELINE).unwrap();
    entries[0].as_object_mut().unwrap().remove("label");
    responder.reply(200, entries.to_string());
    let events = client(&responder).read(&token(), PrNumber(7)).await;
    assert!(
        matches!(events, Err(ReadError::Unexpected { .. })),
        "{events:?}"
    );
}
