//! Listing and approving workflow runs against a scripted local server answering with
//! hand-written replies in the shape GitHub documents, holding only the fields the calls read:
//! the listing's query and filter, its pages, a malformed head refused before any request, one
//! approve per run, and an ambiguous approve settled by one read of the run.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::RevId;
use mintswarm_github::{
    Clock, ContentLimiter, Permissions, PullWriteError, RetryPolicy, Token, WaitingRun,
    WorkflowRuns,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_w0rkf1owT0kenV4lue";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const RUNS_PATH: &str = "/repos/acme/widgets/actions/runs";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn two_attempts() -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    }
}

fn client(responder: &Responder) -> WorkflowRuns {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    WorkflowRuns::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(two_attempts())
}

fn listing_path(page: usize) -> String {
    format!("{RUNS_PATH}?head_sha={HEAD}&status=action_required&per_page=100&page={page}")
}

fn run_url(id: u64) -> String {
    format!("https://github.com/acme/widgets/actions/runs/{id}")
}

/// A run as GitHub lists or returns it, with only the fields read.
fn run_json(
    id: u64,
    name: Option<&str>,
    status: &str,
    conclusion: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "head_sha": HEAD,
        "status": status,
        "conclusion": conclusion,
        "html_url": run_url(id),
    })
}

fn listing(runs: &[serde_json::Value]) -> String {
    serde_json::json!({ "total_count": runs.len(), "workflow_runs": runs }).to_string()
}

fn waiting(id: u64, name: Option<&str>) -> WaitingRun {
    WaitingRun {
        id,
        name: name.map(str::to_owned),
        url: run_url(id),
    }
}

/// No request shows the token outside its `authorization` header.
fn assert_token_only_in_authorization(requests: &[Request]) {
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert!(!request.path.contains(TOKEN));
        assert!(!request.body.contains(TOKEN));
        for (name, value) in &request.headers {
            assert!(name == "authorization" || !value.contains(TOKEN), "{name}");
        }
    }
}

#[test]
fn workflow_run_permissions_are_writing_actions() {
    assert_eq!(
        WorkflowRuns::permissions(),
        Permissions::write(["actions"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn the_listing_keeps_only_waiting_runs() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        listing(&[
            run_json(1, Some("CI"), "completed", Some("success")),
            run_json(2, Some("CI"), "action_required", None),
            run_json(3, Some("Lint"), "completed", Some("action_required")),
            run_json(4, None, "action_required", None),
        ]),
    );
    let listed = client(&responder)
        .waiting(&token(), &RevId(HEAD.to_owned()))
        .await;
    assert_eq!(
        listed,
        Ok(vec![
            waiting(2, Some("CI")),
            waiting(3, Some("Lint")),
            waiting(4, None),
        ])
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, listing_path(1));
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn the_listing_reads_every_page() {
    let responder = Responder::start().await;
    let next = format!("<{}{}>; rel=\"next\"", responder.base, listing_path(2));
    responder.reply_with(
        200,
        &[("link", next.as_str())],
        listing(&[run_json(5, Some("CI"), "action_required", None)]),
    );
    responder.reply(
        200,
        listing(&[run_json(
            6,
            Some("CI"),
            "completed",
            Some("action_required"),
        )]),
    );
    let listed = client(&responder)
        .waiting(&token(), &RevId(HEAD.to_owned()))
        .await;
    assert_eq!(
        listed,
        Ok(vec![waiting(5, Some("CI")), waiting(6, Some("CI"))])
    );
    let paths: Vec<String> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, [listing_path(1), listing_path(2)]);
}

#[tokio::test]
async fn a_listing_of_another_shape_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    let listed = client(&responder)
        .waiting(&token(), &RevId(HEAD.to_owned()))
        .await;
    assert!(
        matches!(listed, Err(PullWriteError::Unexpected { .. })),
        "{listed:?}"
    );

    let responder = Responder::start().await;
    let mut run = run_json(7, Some("CI"), "action_required", None);
    run.as_object_mut().unwrap().remove("html_url");
    responder.reply(200, listing(&[run]));
    let listed = client(&responder)
        .waiting(&token(), &RevId(HEAD.to_owned()))
        .await;
    assert!(
        matches!(listed, Err(PullWriteError::Unexpected { .. })),
        "{listed:?}"
    );
}

#[tokio::test]
async fn a_malformed_head_sends_nothing() {
    let responder = Responder::start().await;
    for head in [
        "main",
        "0123456&status=completed",
        "0123456789ABCDEF0123456789ABCDEF01234567",
    ] {
        let listed = client(&responder)
            .waiting(&token(), &RevId(head.to_owned()))
            .await;
        assert_eq!(listed, Err(PullWriteError::InvalidRev), "{head}");
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn each_run_is_approved_once() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        listing(&[
            run_json(11, Some("CI"), "action_required", None),
            run_json(12, Some("Lint"), "completed", Some("action_required")),
        ]),
    );
    responder.reply(201, "{}");
    responder.reply(201, "{}");
    let runs = client(&responder);
    let listed = runs
        .waiting(&token(), &RevId(HEAD.to_owned()))
        .await
        .unwrap();
    for run in &listed {
        assert_eq!(runs.approve(&token(), run.id).await, Ok(()));
    }
    let requests = responder.requests();
    let posts: Vec<(&str, &str)> = requests
        .iter()
        .filter(|r| r.method == "POST")
        .map(|r| (r.path.as_str(), r.body.as_str()))
        .collect();
    assert_eq!(
        posts,
        [
            ("/repos/acme/widgets/actions/runs/11/approve", "{}"),
            ("/repos/acme/widgets/actions/runs/12/approve", "{}"),
        ]
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_refused_approve_is_refused() {
    let responder = Responder::start().await;
    responder.reply(403, r#"{"message":"scripted"}"#);
    let approved = client(&responder).approve(&token(), 11).await;
    assert!(
        matches!(approved, Err(PullWriteError::Refused { .. })),
        "{approved:?}"
    );
    // A refusal after no ambiguous attempt reads nothing.
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn an_ambiguous_approve_of_a_run_that_no_longer_waits_is_done() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(403, r#"{"message":"scripted"}"#);
    responder.reply(200, run_json(11, Some("CI"), "queued", None).to_string());
    let approved = client(&responder).approve(&token(), 11).await;
    assert_eq!(approved, Ok(()));
    let requests = responder.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].method, "GET");
    assert_eq!(requests[2].path, "/repos/acme/widgets/actions/runs/11");
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn an_ambiguous_approve_of_a_run_that_still_waits_keeps_its_error() {
    for (status, conclusion) in [
        ("action_required", None),
        ("completed", Some("action_required")),
    ] {
        let responder = Responder::start().await;
        responder.reply(502, "");
        responder.reply(403, r#"{"message":"scripted"}"#);
        responder.reply(
            200,
            run_json(11, Some("CI"), status, conclusion).to_string(),
        );
        let approved = client(&responder).approve(&token(), 11).await;
        assert!(
            matches!(approved, Err(PullWriteError::Refused { .. })),
            "{approved:?}"
        );
        assert_eq!(responder.requests().len(), 3);
    }
}
