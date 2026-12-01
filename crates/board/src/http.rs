//! The board's routes.
//!
//! - `GET /api/board` serves the last published view with `Content-Type: application/json` and
//!   `Cache-Control: public, max-age=3`, or `503` before the first batch of the first read is published.
//! - `GET /healthz` answers `503` until then, and `200` after.
//! - `POST /api/webhooks` is mounted only with a webhook secret, and answers `404` without one.
//!   A body whose `X-Hub-Signature-256` is missing or does not match gets `401` with an empty
//!   body, and changes nothing. A verified body gets `202` with an empty body at once, whether it
//!   is applied or ignored: one of the six applied kinds asks the refresh task for a refresh of
//!   what it names, and the refresh runs after the reply.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use mintswarm_core::watch::{Senders, normalise};
use mintswarm_github::{Verdict, WebhookSecret, verify};
use mintswarm_proto::watch::v1;

use crate::{Handle, Scope};

/// The largest webhook body accepted, in bytes: GitHub's payload cap of 25 MB, read as 25 MiB.
pub const BODY_LIMIT: usize = 25 * 1024 * 1024;

/// The `Cache-Control` value of `/api/board`.
pub const BOARD_CACHE_CONTROL: &str = "public, max-age=3";

/// The header carrying the HMAC-SHA256 of a delivery's body.
pub const SIGNATURE_HEADER: &str = "x-hub-signature-256";

/// The header carrying a delivery's event name.
pub const EVENT_HEADER: &str = "x-github-event";

/// The header carrying a delivery's GUID.
pub const DELIVERY_HEADER: &str = "x-github-delivery";

/// The delivery kinds the board applies.
pub const APPLIED_EVENTS: [&str; 8] = [
    "issues",
    "issue_comment",
    "pull_request",
    "pull_request_review",
    "sub_issues",
    "issue_dependencies",
    "check_run",
    "check_suite",
];

struct Routes {
    handle: Handle,
    secret: Option<WebhookSecret>,
    repository: String,
}

/// The routes, reading from `handle`; the webhook route is mounted only with `secret`, and
/// deliveries are applied for `repository` (`owner/name`) only.
pub fn router(handle: Handle, secret: Option<WebhookSecret>, repository: String) -> Router {
    let webhooks = secret.is_some();
    let routes = Arc::new(Routes {
        handle,
        secret,
        repository,
    });
    let router = Router::new()
        .route("/api/board", get(board))
        .route("/healthz", get(healthz));
    let router = if webhooks {
        router.route(
            "/api/webhooks",
            post(webhook).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
    } else {
        router
    };
    router.with_state(routes)
}

async fn board(State(routes): State<Arc<Routes>>) -> Response {
    match routes.handle.board() {
        Some(body) => (
            [
                (CONTENT_TYPE, "application/json"),
                (CACHE_CONTROL, BOARD_CACHE_CONTROL),
            ],
            body,
        )
            .into_response(),
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn healthz(State(routes): State<Arc<Routes>>) -> StatusCode {
    if routes.handle.is_ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn webhook(State(routes): State<Arc<Routes>>, headers: HeaderMap, body: Bytes) -> StatusCode {
    let Some(secret) = &routes.secret else {
        return StatusCode::NOT_FOUND;
    };
    let verdict = verify(
        secret,
        &body,
        headers.get(SIGNATURE_HEADER).map(|value| value.as_bytes()),
    );
    if let Some(rejection) = verdict.rejection() {
        tracing::info!(rejection, "a webhook delivery was refused");
        return StatusCode::UNAUTHORIZED;
    }
    debug_assert_eq!(verdict, Verdict::Valid);
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    };
    if let Some(scope) = scope_of(
        header(EVENT_HEADER),
        header(DELIVERY_HEADER),
        body.to_vec(),
        &routes.repository,
    ) {
        routes.handle.request(scope);
    }
    StatusCode::ACCEPTED
}

/// The refresh a verified delivery of `event` asks for, or `None` when it is ignored: a kind
/// the board does not apply, a body [`normalise`] refuses, or another repository's delivery.
///
/// `sub_issues` names its parent and sub-issue; one naming neither, and a delivery naming no
/// number, ask for the changed items. `issue_dependencies` names
/// both sides that are in `repository`; the others name the issue or pull request they are
/// about.
pub fn scope_of(event: &str, delivery: &str, body: Vec<u8>, repository: &str) -> Option<Scope> {
    if !APPLIED_EVENTS.contains(&event) {
        return None;
    }
    if event == "check_run" || event == "check_suite" {
        return check_scope(event, &body, repository);
    }
    let sub_issues = (event == "sub_issues")
        .then(|| sub_issue_numbers(&body))
        .flatten();
    let normalised = normalise(delivery, event, body, &Senders::default()).ok()?;
    let subject = normalised.event.subject.unwrap_or_default();
    if !subject.repository.is_empty() && !subject.repository.eq_ignore_ascii_case(repository) {
        return None;
    }
    if let Some(numbers) = sub_issues {
        return Some(Scope::Named(numbers));
    }
    if event == "sub_issues" || subject.number == 0 {
        return Some(Scope::changed());
    }
    let mut numbers = BTreeSet::from([subject.number]);
    if let Some(v1::watch_event::Body::GithubWebhook(webhook)) = normalised.event.body
        && let Some(dependency) = webhook.dependency
    {
        for side in [dependency.blocked, dependency.blocking]
            .into_iter()
            .flatten()
        {
            if side.repository.eq_ignore_ascii_case(repository) && side.number > 0 {
                numbers.insert(side.number);
            }
        }
    }
    Some(Scope::Named(numbers))
}

/// A `check_run` or `check_suite` delivery for `repository`: the pull requests its run or suite
/// belongs to, or the changed items when it names none (a push to a branch with no pull request
/// yet, or one the payload leaves out).
fn check_scope(event: &str, body: &[u8], repository: &str) -> Option<Scope> {
    let body = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let full_name = body.get("repository")?.get("full_name")?.as_str()?;
    if !full_name.eq_ignore_ascii_case(repository) {
        return None;
    }
    let numbers = body
        .get(event)
        .and_then(|subject| subject.get("pull_requests"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pull| pull.get("number")?.as_u64())
        .filter(|number| *number > 0)
        .collect::<BTreeSet<_>>();
    Some(if numbers.is_empty() {
        Scope::changed()
    } else {
        Scope::Named(numbers)
    })
}

/// The parent's and the sub-issue's numbers a `sub_issues` delivery names, when it names both.
fn sub_issue_numbers(body: &[u8]) -> Option<BTreeSet<u64>> {
    let body = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let number = |key: &str| body.get(key)?.get("number")?.as_u64().filter(|n| *n > 0);
    Some(BTreeSet::from([
        number("parent_issue")?,
        number("sub_issue")?,
    ]))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const REPO: &str = "octo/board";

    fn scope(event: &str, body: serde_json::Value) -> Option<Scope> {
        scope_of(event, "d-1", body.to_string().into_bytes(), REPO)
    }

    fn named(numbers: &[u64]) -> Option<Scope> {
        Some(Scope::Named(numbers.iter().copied().collect()))
    }

    #[test]
    fn each_applied_kind_names_its_subject() {
        let repository = json!({"full_name": "octo/board"});
        let issue = json!({"number": 4, "title": "t"});
        assert_eq!(
            scope(
                "issues",
                json!({"action": "closed", "issue": issue, "repository": repository})
            ),
            named(&[4])
        );
        assert_eq!(
            scope(
                "issue_comment",
                json!({"action": "created", "issue": issue, "repository": repository})
            ),
            named(&[4])
        );
        let pull = json!({"number": 8});
        for event in ["pull_request", "pull_request_review"] {
            assert_eq!(
                scope(
                    event,
                    json!({"action": "submitted", "pull_request": pull, "repository": repository})
                ),
                named(&[8])
            );
        }
        assert_eq!(
            scope(
                "sub_issues",
                json!({"action": "sub_issue_added", "repository": repository})
            ),
            Some(Scope::changed())
        );
        assert_eq!(
            scope(
                "issue_dependencies",
                json!({
                    "action": "blocked_by_added",
                    "blocked_issue": {"number": 4},
                    "blocking_issue": {"number": 6,
                                       "repository_url": "https://api.github.com/repos/octo/board"},
                    "repository": repository,
                })
            ),
            named(&[4, 6])
        );
        assert_eq!(
            scope(
                "issue_dependencies",
                json!({
                    "action": "blocked_by_added",
                    "blocked_issue": {"number": 4},
                    "blocking_issue": {"number": 6,
                                       "repository_url": "https://api.github.com/repos/x/y"},
                    "repository": repository,
                })
            ),
            named(&[4])
        );
    }

    #[test]
    fn a_check_delivery_names_its_pull_requests() {
        let repository = json!({"full_name": REPO});
        assert_eq!(
            scope(
                "check_run",
                json!({"action": "completed", "repository": repository,
                       "check_run": {"pull_requests": [{"number": 12}, {"number": 14}]}})
            ),
            named(&[12, 14])
        );
        assert_eq!(
            scope(
                "check_suite",
                json!({"action": "requested", "repository": repository,
                       "check_suite": {"pull_requests": []}})
            ),
            Some(Scope::changed())
        );
        assert_eq!(
            scope(
                "check_run",
                json!({"action": "completed", "repository": {"full_name": "other/repo"},
                       "check_run": {"pull_requests": [{"number": 12}]}})
            ),
            None
        );
    }

    #[test]
    fn a_delivery_without_a_number_asks_for_the_changed_items() {
        assert_eq!(
            scope(
                "issues",
                json!({"action": "deleted", "repository": {"full_name": REPO}})
            ),
            Some(Scope::changed())
        );
    }

    #[test]
    fn other_deliveries_are_ignored() {
        assert_eq!(scope("push", json!({"ref": "refs/heads/master"})), None);
        assert_eq!(scope_of("issues", "d-1", b"not json".to_vec(), REPO), None);
        assert_eq!(scope_of("issues", "", b"{}".to_vec(), REPO), None);
        assert_eq!(
            scope(
                "issues",
                json!({"issue": {"number": 4}, "repository": {"full_name": "x/y"}})
            ),
            None
        );
    }
}
