//! Listing the installations a user token reaches, and each one's repositories, against a
//! scripted local server: each App's id and granted permissions, whether it is suspended, the
//! repositories' full names, and a refusal of a token that is not a user's as an error class.
//! The fixtures follow GitHub's reply shapes, `suspended_at` and `suspended_by` included.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_github::{ReadError, RetryPolicy, Token, UserInstallationReads};
use support::Responder;

const TOKEN: &str = "ghu_us3rT0kenV4lue";
const INSTALLATIONS: &str = include_str!("fixtures/store/installations.json");
const REPOSITORIES: &str = include_str!("fixtures/store/installation-repositories.json");
const SUSPENDED: &str = include_str!("fixtures/store/installations-suspended.json");
const REFUSED: &str = include_str!("fixtures/writes/refused.json");

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> UserInstallationReads {
    UserInstallationReads::new(&responder.base)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

#[tokio::test]
async fn lists_installations_with_app_ids_and_administration_and_their_repositories() {
    let responder = Responder::start().await;
    responder.reply(200, INSTALLATIONS);
    responder.reply(200, REPOSITORIES);
    let reads = client(&responder);
    let installations = reads.list(&token()).await.unwrap();
    let apps: Vec<(u64, u64)> = installations
        .iter()
        .map(|installation| (installation.id, installation.app_id))
        .collect();
    assert_eq!(apps, vec![(9001, 3003), (9002, 3001)]);
    assert_eq!(installations[0].level("administration"), Some("write"));
    assert_eq!(installations[1].level("administration"), None);
    assert_eq!(installations[1].level("issues"), Some("write"));
    assert!(
        installations
            .iter()
            .all(|installation| !installation.suspended)
    );
    let repositories = reads.repositories(&token(), 9001).await;
    assert_eq!(
        repositories,
        Ok(vec!["acme/widgets".to_owned(), "acme/gadgets".to_owned()])
    );
    let requests = responder.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/user/installations?per_page=100&page=1");
    assert_eq!(
        requests[1].path,
        "/user/installations/9001/repositories?per_page=100&page=1"
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer ghu_us3rT0kenV4lue")
    );
}

#[tokio::test]
async fn an_installation_token_refused_is_an_error() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let listed = client(&responder).list(&token()).await;
    assert!(
        matches!(listed, Err(ReadError::Status { status: 403, .. })),
        "{listed:?}"
    );
}

#[tokio::test]
async fn an_installation_without_permissions_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"total_count": 1, "installations": [{"id": 1, "app_id": 2}]}"#,
    );
    let listed = client(&responder).list(&token()).await;
    assert!(
        matches!(listed, Err(ReadError::Unexpected { .. })),
        "{listed:?}"
    );
}

#[tokio::test]
async fn an_installation_with_suspended_at_set_is_suspended() {
    let responder = Responder::start().await;
    responder.reply(200, SUSPENDED);
    let installations = client(&responder).list(&token()).await.unwrap();
    let suspended: Vec<(u64, bool)> = installations
        .iter()
        .map(|installation| (installation.id, installation.suspended))
        .collect();
    assert_eq!(suspended, vec![(9101, true), (9102, false)]);
    assert_eq!(installations[0].level("issues"), Some("write"));
}

#[tokio::test]
async fn an_installation_without_suspended_at_is_not_suspended() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"total_count": 1, "installations": [{"id": 1, "app_id": 2, "permissions": {"issues": "read"}}]}"#,
    );
    let installations = client(&responder).list(&token()).await.unwrap();
    assert_eq!(installations.len(), 1);
    assert!(!installations[0].suspended);
}
