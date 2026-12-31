//! Reads of GitHub's status page against a scripted local server answering with hand-written
//! components documents in the shape of `https://www.githubstatus.com/api/v2/components.json`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use mintswarm_github::observe::{self, Observed, Operation, Outcome, RequestObserver};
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

/// An observer that keeps what it is given.
#[derive(Default)]
struct Recording(Mutex<Vec<Observed>>);

impl RequestObserver for Recording {
    fn observe(&self, observed: &Observed) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(*observed);
    }
}

/// Reads the page once under a recording observer, and checks that the read was observed once,
/// as a status-page request with no resource and an elapsed time within the call's; gives the
/// read's result and the observed outcome.
async fn observed_read(
    responder: &Responder,
) -> (Result<Vec<ComponentReading>, StatusPageError>, Outcome) {
    let client = client_on(responder).await;
    let recording = Arc::new(Recording::default());
    let started = Instant::now();
    let result = observe::scope(recording.clone(), client.read()).await;
    let took = started.elapsed();
    let seen = recording
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].operation, Operation::StatusPage);
    assert_eq!(seen[0].resource, None);
    assert!(seen[0].elapsed <= took, "{seen:?} took {took:?}");
    (result, seen[0].outcome)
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

#[tokio::test]
async fn a_good_read_is_observed_as_a_success() {
    let responder = Responder::start().await;
    responder.reply(200, GOOD);
    let (result, outcome) = observed_read(&responder).await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(outcome, Outcome::Success);
}

#[tokio::test]
async fn an_unreadable_success_is_observed_as_a_success() {
    let responder = Responder::start().await;
    responder.reply(200, "<html>maintenance</html>");
    let (result, outcome) = observed_read(&responder).await;
    assert_eq!(result, Err(StatusPageError::Unreadable));
    assert_eq!(outcome, Outcome::Success);
}

#[tokio::test]
async fn a_server_error_is_observed_as_one() {
    let responder = Responder::start().await;
    responder.reply(503, GOOD);
    let (result, outcome) = observed_read(&responder).await;
    assert_eq!(result, Err(StatusPageError::Unreachable));
    assert_eq!(outcome, Outcome::ServerError);
}

#[tokio::test]
async fn a_not_found_is_observed_as_a_client_error() {
    let responder = Responder::start().await;
    responder.reply(404, "not here");
    let (result, outcome) = observed_read(&responder).await;
    assert_eq!(result, Err(StatusPageError::Unreachable));
    assert_eq!(outcome, Outcome::ClientError);
}

#[tokio::test]
async fn a_dropped_connection_is_observed_as_a_transport_error() {
    let responder = Responder::start().await;
    responder.drop_connection();
    let (result, outcome) = observed_read(&responder).await;
    assert_eq!(result, Err(StatusPageError::Unreachable));
    assert_eq!(outcome, Outcome::TransportError);
}

#[test]
fn the_watched_names_are_githubs() {
    let names: Vec<_> = WatchedComponent::ALL.iter().map(|c| c.name()).collect();
    assert_eq!(
        names,
        ["Actions", "Webhooks", "API Requests", "Pull Requests"]
    );
}
