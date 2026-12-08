//! Listing the installations a user token reaches, and each one's repositories, against a
//! scripted local server: each App's id and granted permissions, the repositories' full names,
//! and a refusal of a token that is not a user's as an error class.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_github::{ReadError, RetryPolicy, Token, UserInstallationReads};
use support::Responder;

const TOKEN: &str = "ghu_us3rT0kenV4lue";
const INSTALLATIONS: &str = include_str!("fixtures/store/installations.json");
const REPOSITORIES: &str = include_str!("fixtures/store/installation-repositories.json");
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
