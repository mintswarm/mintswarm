//! The project probe's reads against a scripted local server answering with hand-written
//! fixtures in the shape of GitHub's replies: a repository's `has_issues`, a 404 and a 403 told
//! apart, an organisation's issue types and a repository's labels across two pages, the
//! issues-readable list answered, refused or not found, a fork's parent, a repository's fork
//! facts with each role its `permissions` give, and the permissions of each read.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::{
    ForkFacts, GitHubReads, IssuesReadable, Kinds, PER_PAGE, Permissions, ReadError, RetryPolicy,
    Token, plane_installation_permissions,
};
use serde_json::Value;
use support::Responder;

const REPOSITORY: &str = include_str!("fixtures/reads/repository-issues.json");
const ISSUE_TYPES: &str = include_str!("fixtures/reads/issue-types.json");
const LABELS: &str = include_str!("fixtures/reads/labels.json");
const ISSUES: &str = include_str!("fixtures/reads/issues-list.json");
const REPOSITORY_PATH: &str = "/repos/acme/widgets";
const ISSUES_PATH: &str = "/repos/acme/widgets/issues?state=all&per_page=1";
const ISSUE_TYPES_PATH: &str = "/orgs/acme/issue-types";
const LABELS_PATH: &str = "/repos/acme/widgets/labels";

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
        attempts: 1,
        ..RetryPolicy::default()
    })
}

fn token() -> Token {
    Token::new("ghs_pr0jectT0kenV4lue".to_owned(), 0)
}

/// The repository fixture with `has_issues` set to `enabled`.
fn repository(enabled: bool) -> String {
    let mut body: Value = serde_json::from_str(REPOSITORY).unwrap();
    body["has_issues"] = Value::Bool(enabled);
    body.to_string()
}

/// A full page of [`PER_PAGE`] copies of the fixture's first entry, named `{prefix}-{n}`, and
/// the names it holds.
fn full_page(fixture: &str, prefix: &str) -> (String, Vec<String>) {
    let entries: Vec<Value> = serde_json::from_str(fixture).unwrap();
    let names: Vec<String> = (1..=PER_PAGE).map(|n| format!("{prefix}-{n}")).collect();
    let page: Vec<Value> = names
        .iter()
        .map(|name| {
            let mut entry = entries[0].clone();
            entry["name"] = Value::String(name.clone());
            entry
        })
        .collect();
    (Value::Array(page).to_string(), names)
}

/// The names of the fixture's entries.
fn fixture_names(fixture: &str) -> Vec<String> {
    let entries: Vec<Value> = serde_json::from_str(fixture).unwrap();
    entries
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_repository_with_issues_enabled_reads_true() {
    let responder = Responder::start().await;
    responder.reply(200, repository(true));
    assert_eq!(reads(&responder).read_has_issues(&token()).await, Ok(true));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, REPOSITORY_PATH);
}

#[tokio::test]
async fn a_repository_with_issues_disabled_reads_false() {
    let responder = Responder::start().await;
    responder.reply(200, repository(false));
    assert_eq!(reads(&responder).read_has_issues(&token()).await, Ok(false));
}

#[tokio::test]
async fn a_repository_without_has_issues_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"name":"widgets"}"#);
    let read = reads(&responder).read_has_issues(&token()).await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_missing_and_a_forbidden_repository_are_different_errors() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let missing = reads(&responder).read_has_issues(&token()).await;
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let forbidden = reads(&responder).read_has_issues(&token()).await;
    assert!(
        matches!(missing, Err(ReadError::NotFound { .. })),
        "{missing:?}"
    );
    assert!(
        matches!(forbidden, Err(ReadError::Status { status: 403, .. })),
        "{forbidden:?}"
    );
    assert_ne!(missing, forbidden);
}

/// The repository fixture as a fork of `parent`.
fn fork_of(parent: Value) -> String {
    let mut body: Value = serde_json::from_str(REPOSITORY).unwrap();
    body["fork"] = Value::Bool(true);
    body["parent"] = parent;
    body.to_string()
}

#[tokio::test]
async fn a_fork_reads_its_parent() {
    let responder = Responder::start().await;
    let parent =
        serde_json::json!({"id": 4000, "name": "widgets", "full_name": "upstream/widgets"});
    responder.reply(200, fork_of(parent));
    assert_eq!(
        reads(&responder).read_fork_parent(&token()).await,
        Ok(Some("upstream/widgets".to_owned()))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, REPOSITORY_PATH);
}

#[tokio::test]
async fn a_repository_that_is_no_fork_has_no_parent() {
    let responder = Responder::start().await;
    responder.reply(200, repository(true));
    assert_eq!(reads(&responder).read_fork_parent(&token()).await, Ok(None));
}

#[tokio::test]
async fn a_parent_without_a_full_name_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, fork_of(serde_json::json!({"id": 4000})));
    let read = reads(&responder).read_fork_parent(&token()).await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn the_parent_of_a_missing_repository_is_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let read = reads(&responder).read_fork_parent(&token()).await;
    assert!(matches!(read, Err(ReadError::NotFound { .. })), "{read:?}");
}

#[tokio::test]
async fn a_forks_facts_read_its_parent_issues_and_role_in_one_request() {
    let responder = Responder::start().await;
    let mut body: Value = serde_json::from_str(&fork_of(
        serde_json::json!({"id": 4000, "full_name": "upstream/widgets"}),
    ))
    .unwrap();
    body["has_issues"] = Value::Bool(false);
    body["permissions"] = serde_json::json!({
        "admin": false, "maintain": false, "push": true, "triage": true, "pull": true
    });
    responder.reply(200, body.to_string());
    assert_eq!(
        reads(&responder).read_fork_facts(&token()).await,
        Ok(ForkFacts {
            parent: Some("upstream/widgets".to_owned()),
            has_issues: false,
            viewer: RepoRole::Write,
        })
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, REPOSITORY_PATH);
}

#[tokio::test]
async fn a_repository_that_is_no_fork_has_facts_without_a_parent() {
    let responder = Responder::start().await;
    responder.reply(200, repository(true));
    assert_eq!(
        reads(&responder).read_fork_facts(&token()).await,
        Ok(ForkFacts {
            parent: None,
            has_issues: true,
            viewer: RepoRole::NoAccess,
        })
    );
}

#[tokio::test]
async fn each_permissions_level_reads_as_its_highest_role() {
    let levels = [
        (Some(("admin", true)), RepoRole::Admin),
        (Some(("maintain", true)), RepoRole::Maintain),
        (Some(("push", true)), RepoRole::Write),
        (Some(("triage", true)), RepoRole::Triage),
        (Some(("pull", true)), RepoRole::Read),
        (Some(("pull", false)), RepoRole::NoAccess),
        (None, RepoRole::NoAccess),
    ];
    for (level, role) in levels {
        let responder = Responder::start().await;
        let mut body: Value = serde_json::from_str(&repository(true)).unwrap();
        if let Some((highest, set)) = level {
            let mut permissions = serde_json::Map::new();
            let mut below = false;
            for key in ["admin", "maintain", "push", "triage", "pull"] {
                below |= key == highest;
                permissions.insert(key.to_owned(), Value::Bool(below && set));
            }
            body["permissions"] = Value::Object(permissions);
        }
        responder.reply(200, body.to_string());
        let read = reads(&responder).read_fork_facts(&token()).await.unwrap();
        assert_eq!(read.viewer, role, "{level:?}");
    }
}

#[tokio::test]
async fn fork_facts_without_has_issues_are_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"name":"widgets"}"#);
    let read = reads(&responder).read_fork_facts(&token()).await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn issue_types_are_read_across_two_pages() {
    let responder = Responder::start().await;
    let (first, mut expected) = full_page(ISSUE_TYPES, "type");
    responder.reply(200, first);
    responder.reply(200, ISSUE_TYPES);
    expected.extend(fixture_names(ISSUE_TYPES));
    assert_eq!(
        reads(&responder).read_issue_types(&token()).await,
        Ok(expected)
    );
    let paths: Vec<String> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            format!("{ISSUE_TYPES_PATH}?per_page=100&page=1"),
            format!("{ISSUE_TYPES_PATH}?per_page=100&page=2"),
        ]
    );
}

#[tokio::test]
async fn labels_are_read_across_two_pages() {
    let responder = Responder::start().await;
    let (first, mut expected) = full_page(LABELS, "label");
    responder.reply(200, first);
    responder.reply(200, LABELS);
    expected.extend(fixture_names(LABELS));
    assert_eq!(reads(&responder).read_labels(&token()).await, Ok(expected));
    let paths: Vec<String> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            format!("{LABELS_PATH}?per_page=100&page=1"),
            format!("{LABELS_PATH}?per_page=100&page=2"),
        ]
    );
}

#[tokio::test]
async fn a_label_without_a_name_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"[{"id": 1, "color": "ffffff"}]"#);
    let read = reads(&responder).read_labels(&token()).await;
    assert!(
        matches!(read, Err(ReadError::Unexpected { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn issue_types_of_a_missing_organisation_are_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let read = reads(&responder).read_issue_types(&token()).await;
    assert!(matches!(read, Err(ReadError::NotFound { .. })), "{read:?}");
}

#[tokio::test]
async fn listed_issues_are_readable() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUES);
    assert_eq!(
        reads(&responder).read_issues_readable(&token()).await,
        Ok(IssuesReadable::Readable)
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, ISSUES_PATH);
}

#[tokio::test]
async fn an_empty_issue_list_is_readable() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    assert_eq!(
        reads(&responder).read_issues_readable(&token()).await,
        Ok(IssuesReadable::Readable)
    );
}

#[tokio::test]
async fn a_forbidden_issue_list_is_refused() {
    let responder = Responder::start().await;
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    assert_eq!(
        reads(&responder).read_issues_readable(&token()).await,
        Ok(IssuesReadable::Refused { status: 403 })
    );
}

#[tokio::test]
async fn a_gone_issue_list_is_refused() {
    let responder = Responder::start().await;
    responder.reply(410, r#"{"message":"Issues are disabled for this repo"}"#);
    assert_eq!(
        reads(&responder).read_issues_readable(&token()).await,
        Ok(IssuesReadable::Refused { status: 410 })
    );
}

#[tokio::test]
async fn an_issue_list_of_a_missing_repository_is_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let read = reads(&responder).read_issues_readable(&token()).await;
    assert!(matches!(read, Err(ReadError::NotFound { .. })), "{read:?}");
}

#[test]
fn the_project_reads_ask_for_issues_and_metadata() {
    assert_eq!(
        GitHubReads::project_permissions(),
        Permissions::read(["issues", "metadata"])
    );
    assert!(GitHubReads::project_permissions().is_read_only());
    assert_eq!(
        GitHubReads::project_permissions().outside(&plane_installation_permissions()),
        None
    );
}

#[test]
fn the_fork_parent_read_asks_for_metadata_only() {
    assert_eq!(
        GitHubReads::fork_parent_permissions(),
        Permissions::read(["metadata"])
    );
    assert_eq!(
        GitHubReads::fork_parent_permissions().outside(&plane_installation_permissions()),
        None
    );
}

/// `metadata` is the repository permission that makes the repository-scoped mint's reply name
/// the repository; `issue_types` alone is an organisation permission, and the reply to it
/// carries no `repositories` list.
#[test]
fn the_issue_type_read_asks_for_issue_types_and_metadata() {
    assert_eq!(
        GitHubReads::issue_type_permissions(),
        Permissions::read(["issue_types", "metadata"])
    );
    assert!(GitHubReads::issue_type_permissions().is_read_only());
    assert_eq!(
        GitHubReads::issue_type_permissions().outside(&plane_installation_permissions()),
        None
    );
}
