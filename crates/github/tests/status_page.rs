//! Reads of GitHub's status page against a scripted local server answering with hand-written
//! components documents in the shape of `https://www.githubstatus.com/api/v2/components.json`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use mintswarm_github::status_page::{
    ComponentReading, StatusPageClient, StatusPageError, WatchedComponent,
};
use support::Responder;

/// A components document holding the four watched components and one other.
const GOOD: &str = r#"{
  "page": {"id": "kctbh9vrtdwd", "name": "GitHub"},
  "components": [
    {"id": "a1", "name": "Git Operations", "status": "operational"},
    {"id": "a2", "name": "Webhooks", "status": "degraded_performance"},
    {"id": "a3", "name": "API Requests", "status": "operational"},
    {"id": "a4", "name": "Actions", "status": "major_outage"},
    {"id": "a5", "name": "Pull Requests", "status": "partial_outage"}
  ]
}"#;

/// A components document without Webhooks, and with an empty status for Pull Requests.
const MISSING: &str = r#"{
  "components": [
    {"name": "API Requests", "status": "operational"},
    {"name": "Actions", "status": "operational"},
    {"name": "Pull Requests", "status": ""}
  ]
}"#;

fn reading(component: WatchedComponent, status: Option<&str>) -> ComponentReading {
    ComponentReading {
        component,
        status: status.map(str::to_owned),
    }
}

async fn client_on(responder: &Responder) -> StatusPageClient {
    StatusPageClient::new(format!("{}/api/v2/components.json", responder.base))
        .expect("the client is built")
}

#[tokio::test]
async fn a_good_body_gives_the_four_watched_components_in_order() {
    let responder = Responder::start().await;
    responder.reply(200, GOOD);
    let readings = client_on(&responder).await.read().await.expect("read");
    assert_eq!(
        readings,
        vec![
            reading(WatchedComponent::Actions, Some("major_outage")),
            reading(WatchedComponent::Webhooks, Some("degraded_performance")),
            reading(WatchedComponent::ApiRequests, Some("operational")),
            reading(WatchedComponent::PullRequests, Some("partial_outage")),
        ]
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/api/v2/components.json");
    assert_eq!(requests[0].header("user-agent"), Some("mintswarm"));
    assert_eq!(requests[0].header("authorization"), None);
}

#[tokio::test]
async fn a_missing_component_or_empty_status_reads_as_none() {
    let responder = Responder::start().await;
    responder.reply(200, MISSING);
    let readings = client_on(&responder).await.read().await.expect("read");
    assert_eq!(
        readings,
        vec![
            reading(WatchedComponent::Actions, Some("operational")),
            reading(WatchedComponent::Webhooks, None),
            reading(WatchedComponent::ApiRequests, Some("operational")),
            reading(WatchedComponent::PullRequests, None),
        ]
    );
}

#[tokio::test]
async fn a_body_that_is_not_json_is_unreadable() {
    let responder = Responder::start().await;
    responder.reply(200, "<html>maintenance</html>");
    let result = client_on(&responder).await.read().await;
    assert_eq!(result, Err(StatusPageError::Unreadable));
}

#[tokio::test]
async fn a_body_without_components_is_unreadable() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"page": {"name": "GitHub"}}"#);
    let result = client_on(&responder).await.read().await;
    assert_eq!(result, Err(StatusPageError::Unreadable));
    responder.reply(200, r#"{"components": {"name": "Actions"}}"#);
    let result = client_on(&responder).await.read().await;
    assert_eq!(result, Err(StatusPageError::Unreadable));
}

#[tokio::test]
async fn a_failure_status_is_unreachable_and_is_not_retried() {
    let responder = Responder::start().await;
    responder.reply(503, GOOD);
    responder.reply(200, GOOD);
    let result = client_on(&responder).await.read().await;
    assert_eq!(result, Err(StatusPageError::Unreachable));
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_closed_port_is_unreachable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let client = StatusPageClient::new(format!("http://{address}/api/v2/components.json"))
        .expect("the client is built");
    assert_eq!(client.read().await, Err(StatusPageError::Unreachable));
}

#[tokio::test]
async fn a_dropped_connection_is_unreachable() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let result = client_on(&responder).await.read().await;
    assert_eq!(result, Err(StatusPageError::Unreachable));
}

#[test]
fn the_watched_names_are_githubs() {
    let names: Vec<_> = WatchedComponent::ALL.iter().map(|c| c.name()).collect();
    assert_eq!(
        names,
        ["Actions", "Webhooks", "API Requests", "Pull Requests"]
    );
}
