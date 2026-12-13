//! An issue's field history against a scripted local server: the `msw-state` changes of the
//! issue field events GitHub gave for #1612, page by page, an empty timeline, GraphQL errors and
//! a timeline too long to read, and in labels mode the label events of one pattern. Error
//! classes only.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::field::{FieldChange, FieldChangeKind};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{GitHubReads, Kinds, MAX_PAGES, ReadError, RetryPolicy, Token};
use serde_json::{Value, json};
use support::Responder;

const TOKEN: &str = "ghs_h1st0ryT0kenV4lue";
/// GitHub's reply for #1612's issue field events, as captured, with every node kept.
const GRAPHQL: &str = include_str!("fixtures/fields/history-graphql.json");
const TIMELINE: &str = include_str!("fixtures/fields/history-timeline.json");
const TIMELINE_PATH: &str = "/repos/acme/widgets/issues/1612/timeline";
const ISSUE: IssueNumber = IssueNumber(1612);

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn reads(responder: &Responder) -> GitHubReads {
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

fn added(at: &str, option: &str) -> FieldChange {
    FieldChange {
        at: at.to_owned(),
        kind: FieldChangeKind::Added(option.to_owned()),
    }
}

fn removed(at: &str, option: &str) -> FieldChange {
    FieldChange {
        at: at.to_owned(),
        kind: FieldChangeKind::Removed(Some(option.to_owned())),
    }
}

/// The `msw-state` changes of #1612, as its timeline gives them.
fn the_1612_changes() -> Vec<FieldChange> {
    vec![
        added("2026-12-12T19:17:54Z", "analysing"),
        removed("2026-12-12T19:21:33Z", "analysing"),
        added("2026-12-12T19:21:33Z", "planning"),
        removed("2026-12-12T19:34:00Z", "planning"),
        added("2026-12-12T19:34:00Z", "awaiting approval"),
        removed("2026-12-12T20:08:49Z", "awaiting approval"),
        added("2026-12-12T20:08:49Z", "in review"),
    ]
}

/// A reply in the captured shape holding `nodes`, with the page info given.
fn page(nodes: &[Value], more: bool, cursor: &str) -> String {
    json!({"data": {"repository": {"issue": {"timelineItems": {
        "totalCount": nodes.len(),
        "pageInfo": {"hasNextPage": more, "endCursor": cursor},
        "nodes": nodes,
    }}}}})
    .to_string()
}

fn captured_nodes() -> Vec<Value> {
    let reply: Value = serde_json::from_str(GRAPHQL).unwrap();
    reply
        .pointer("/data/repository/issue/timelineItems/nodes")
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

fn body(request: &support::Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

#[tokio::test]
async fn the_1612_field_timeline_reads_as_its_msw_state_changes() {
    let responder = Responder::start().await;
    responder.reply(200, GRAPHQL);
    let changes = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await
        .unwrap();
    assert_eq!(changes, the_1612_changes());

    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/graphql");
    let sent = body(&requests[0]);
    assert_eq!(sent["variables"]["number"], 1612);
    assert_eq!(sent["variables"]["after"], Value::Null);
    let query = sent["query"].as_str().unwrap();
    for item in [
        "ISSUE_FIELD_ADDED_EVENT",
        "ISSUE_FIELD_CHANGED_EVENT",
        "ISSUE_FIELD_REMOVED_EVENT",
    ] {
        assert!(query.contains(item), "{query}");
    }
}

#[tokio::test]
async fn the_field_timeline_is_read_page_by_page() {
    let responder = Responder::start().await;
    let nodes = captured_nodes();
    responder.reply(200, page(&nodes[..3], true, "CURSOR_1"));
    responder.reply(200, page(&nodes[3..], false, "CURSOR_2"));
    let changes = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await
        .unwrap();
    assert_eq!(changes, the_1612_changes());
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(body(&requests[0])["variables"]["after"], Value::Null);
    assert_eq!(body(&requests[1])["variables"]["after"], "CURSOR_1");
}

#[tokio::test]
async fn other_fields_are_left_out() {
    let responder = Responder::start().await;
    responder.reply(200, GRAPHQL);
    let changes = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-plan")
        .await
        .unwrap();
    assert_eq!(changes, [added("2026-12-12T19:33:46Z", "likely-safe")]);
}

#[tokio::test]
async fn a_removed_event_clears_the_field() {
    let responder = Responder::start().await;
    let mut nodes = captured_nodes();
    nodes.push(json!({
        "__typename": "IssueFieldRemovedEvent",
        "createdAt": "2026-12-12T21:00:00Z",
        "issueField": {"__typename": "IssueFieldSingleSelect", "name": "msw-state"},
    }));
    responder.reply(200, page(&nodes, false, "CURSOR"));
    let changes = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await
        .unwrap();
    assert_eq!(
        changes.last(),
        Some(&FieldChange {
            at: "2026-12-12T21:00:00Z".into(),
            kind: FieldChangeKind::Removed(None),
        })
    );
}

#[tokio::test]
async fn an_empty_timeline_is_an_empty_history() {
    let responder = Responder::start().await;
    responder.reply(200, page(&[], false, ""));
    let changes = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await
        .unwrap();
    assert!(changes.is_empty());
}

#[tokio::test]
async fn graphql_errors_and_a_missing_issue_fail_by_class() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"data":null,"errors":[{"type":"FORBIDDEN","message":"no"}]}"#,
    );
    let read = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await;
    assert!(matches!(read, Err(ReadError::GraphQl { .. })), "{read:?}");

    let responder = Responder::start().await;
    responder.reply(200, r#"{"data":{"repository":{"issue":null}}}"#);
    let read = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await;
    assert!(matches!(read, Err(ReadError::NotFound { .. })), "{read:?}");
}

#[tokio::test]
async fn a_kept_event_without_its_value_is_unexpected() {
    let responder = Responder::start().await;
    let mut nodes = captured_nodes();
    nodes[0].as_object_mut().unwrap().remove("value");
    responder.reply(200, page(&nodes, false, "CURSOR"));
    let read = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_field_timeline_too_long_is_too_many_pages() {
    let responder = Responder::start().await;
    let nodes = captured_nodes();
    for _ in 0..MAX_PAGES {
        responder.reply(200, page(&nodes[..1], true, "MORE"));
    }
    let read = reads(&responder)
        .read_field_history(&token(), ISSUE, "msw-state")
        .await;
    assert!(
        matches!(read, Err(ReadError::TooManyPages { .. })),
        "{read:?}"
    );
    assert_eq!(responder.requests().len(), MAX_PAGES as usize);
}

#[tokio::test]
async fn label_events_of_the_pattern_read_in_timeline_order() {
    let responder = Responder::start().await;
    responder.reply(200, TIMELINE);
    let changes = reads(&responder)
        .read_label_history(&token(), ISSUE, "msw-state:{option}")
        .await
        .unwrap();
    assert_eq!(
        changes,
        [
            added("2026-12-12T19:17:54Z", "analysing"),
            removed("2026-12-12T19:21:33Z", "analysing"),
            added("2026-12-12T19:21:33Z", "planning"),
            added("2026-12-12T19:34:00Z", "awaiting approval"),
            removed("2026-12-12T19:34:00Z", "planning"),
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
async fn a_label_event_without_its_label_is_unexpected() {
    let responder = Responder::start().await;
    let mut entries: Value = serde_json::from_str(TIMELINE).unwrap();
    entries[0].as_object_mut().unwrap().remove("label");
    responder.reply(200, entries.to_string());
    let read = reads(&responder)
        .read_label_history(&token(), ISSUE, "msw-state:{option}")
        .await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}
