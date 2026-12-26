//! A team's members read against a scripted local server answering with a hand-written fixture
//! in the shape of GitHub's team members list: the request path, paging, a bot member, a 404, a
//! 403 and the permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use mintswarm_domain::tracker::Login;
use mintswarm_github::{GitHubReads, Kinds, Permissions, ReadError, RetryPolicy, Token};
use serde_json::Value;
use support::Responder;

const MEMBERS: &str = include_str!("fixtures/reads/team-members.json");
const MEMBERS_PATH: &str = "/orgs/acme/teams/core-team/members";

async fn read(responder: &Responder, slug: &str) -> Result<Vec<Login>, ReadError> {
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
        attempts: 1,
        ..RetryPolicy::default()
    })
    .read_team_members(&Token::new("ghs_t3amT0kenV4lue".to_owned(), 0), slug)
    .await
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| Login((*name).to_owned())).collect()
}

#[tokio::test]
async fn reads_every_member_in_the_host_s_order_bots_included() {
    let responder = Responder::start().await;
    responder.reply(200, MEMBERS);
    assert_eq!(
        read(&responder, "core-team").await,
        Ok(logins(&["ada", "Grace", "widgets-helper[bot]"]))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        format!("{MEMBERS_PATH}?per_page=100&page=1")
    );
}

#[tokio::test]
async fn the_slug_is_escaped_in_the_path() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    assert_eq!(read(&responder, "a b/c").await, Ok(Vec::new()));
    assert_eq!(
        responder.requests()[0].path,
        "/orgs/acme/teams/a%20b%2Fc/members?per_page=100&page=1"
    );
}

#[tokio::test]
async fn two_pages_are_read_into_one_list() {
    let responder = Responder::start().await;
    let members: Vec<Value> = serde_json::from_str(MEMBERS).unwrap();
    let next = format!(
        "<{}{MEMBERS_PATH}?per_page=100&page=2>; rel=\"next\"",
        responder.base
    );
    responder.reply_with(
        200,
        &[("link", next.as_str())],
        Value::Array(members[..1].to_vec()).to_string(),
    );
    responder.reply(200, Value::Array(members[1..].to_vec()).to_string());
    assert_eq!(
        read(&responder, "core-team").await,
        Ok(logins(&["ada", "Grace", "widgets-helper[bot]"]))
    );
    assert_eq!(
        responder.requests()[1].path,
        format!("{MEMBERS_PATH}?per_page=100&page=2")
    );
}

#[tokio::test]
async fn a_team_not_found_is_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let members = read(&responder, "core-team").await;
    assert!(
        matches!(members, Err(ReadError::NotFound { .. })),
        "{members:?}"
    );
}

#[tokio::test]
async fn a_refusal_is_a_status() {
    let responder = Responder::start().await;
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let members = read(&responder, "core-team").await;
    assert!(
        matches!(members, Err(ReadError::Status { status: 403, .. })),
        "{members:?}"
    );
}

#[tokio::test]
async fn a_member_without_a_login_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"[{"id": 1, "type": "User"}]"#);
    let members = read(&responder, "core-team").await;
    assert!(
        matches!(members, Err(ReadError::Unexpected { .. })),
        "{members:?}"
    );
}

#[test]
fn the_read_asks_for_members_and_metadata() {
    assert_eq!(
        GitHubReads::team_permissions(),
        Permissions::read(["members", "metadata"])
    );
    assert!(GitHubReads::team_permissions().is_read_only());
}
