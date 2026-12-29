//! The `reconcile` handler's GitHub reads against a scripted local server: the issue read without
//! its comments, and the organisation issue fields read by name from `issue-field-values`,
//! revalidated with `If-None-Match`, with read-only tokens, and `reconcile_pull`'s read of a
//! team's members with a token for the team read.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_config::{Eligibility, Trust, TrustPermission};
use mintswarm_core::executor::reconcile::ReconcileReads;
use mintswarm_core::executor::reconcile::github::GitHubReconcileReads;
use mintswarm_core::executor::reconcile::pull::PullReads;
use mintswarm_core::tracker::github::InstallationTokens;
use mintswarm_core::watch::{AdmissionSettings, ProjectActions};
use mintswarm_domain::field::{FieldError, FieldFinding};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{IssueType, Kinds, Login};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{GitHubReads, Permissions, Token, TokenError};

const REPO: &str = "acme/widgets";
const ISSUE: IssueNumber = IssueNumber(180);
const ISSUE_PATH: &str = "/repos/acme/widgets/issues/180";
const FIELDS_PATH: &str = "/repos/acme/widgets/issues/180/issue-field-values";

/// Issue 180 as `GET issues/180` answers it.
fn issue_json() -> String {
    serde_json::json!({
        "number": 180,
        "title": "feat(core): reads",
        "body": "",
        "state": "open",
        "html_url": "https://github.com/acme/widgets/issues/180",
        "user": { "login": "maintainer", "type": "User" },
        "labels": [],
        "assignees": [{ "login": "maintainer", "type": "User" }],
        "type": { "name": "Task" },
        "created_at": "2026-11-20T09:00:00Z",
        "updated_at": "2026-11-24T10:00:00Z",
        "closed_at": null,
    })
    .to_string()
}

/// Tokens that record the permissions each request asked for.
#[derive(Default)]
struct RecordingTokens {
    asked: Mutex<Vec<Permissions>>,
}

impl RecordingTokens {
    fn asked(&self) -> Vec<Permissions> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl InstallationTokens for RecordingTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(permissions.clone());
        Ok(Token::new("ghs_r34dT0ken".to_owned(), u64::MAX))
    }
}

fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login("maintainer".to_owned())],
            ..Trust::default()
        },
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
    }
}

fn reads(
    responder: &Responder,
    tokens: &Arc<RecordingTokens>,
) -> GitHubReconcileReads<RecordingTokens> {
    GitHubReconcileReads::new(
        &responder.base,
        Arc::clone(tokens),
        Login("mintswarm-dev-bee[bot]".to_owned()),
    )
}

fn names() -> Vec<String> {
    vec!["msw-state".to_owned(), "msw-short-title".to_owned()]
}

/// The issue's field values: `msw-state` a single-select option, the short title a text value.
fn field_values() -> String {
    serde_json::json!([
        {
            "issue_field_id": 1,
            "issue_field_name": "msw-state",
            "single_select_option": { "id": 11, "name": "planning" },
        },
        { "issue_field_id": 2, "issue_field_name": "msw-short-title", "value": "Reads" },
    ])
    .to_string()
}

#[tokio::test]
async fn the_issue_read_is_one_get_and_no_comments() {
    let responder = Responder::start().await;
    responder.reply(200, issue_json());
    let tokens = Arc::new(RecordingTokens::default());
    let issue = reads(&responder, &tokens)
        .read_issue(REPO, &settings(), ISSUE)
        .await
        .unwrap();
    assert_eq!(issue.number, ISSUE);
    assert_eq!(issue.updated_at.as_deref(), Some("2026-11-24T10:00:00Z"));
    assert_eq!(issue.assignees.len(), 1);
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, ISSUE_PATH);
    assert!(
        requests
            .iter()
            .all(|request| !request.path.contains("/comments"))
    );
    assert_eq!(tokens.asked(), [GitHubReads::permissions()]);
}

#[tokio::test]
async fn who_set_the_labels_is_one_request_with_the_read_only_token() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"data": {"repository": {"issue": {"timelineItems": {
            "pageInfo": {"hasPreviousPage": false, "startCursor": null},
            "nodes": [{
                "__typename": "LabeledEvent",
                "label": {"name": "mintswarm"},
                "actor": {"__typename": "User", "login": "maintainer"}
            }]
        }}}}}"#,
    );
    let tokens = Arc::new(RecordingTokens::default());
    let labels = ["mintswarm".to_owned()];
    let setters = reads(&responder, &tokens)
        .read_label_setters(REPO, &settings(), ISSUE, &labels)
        .await
        .unwrap();
    assert_eq!(
        settings().trust.eligible(&labels, &setters),
        Eligibility::Trusted
    );
    assert_eq!(responder.requests().len(), 1);
    assert_eq!(tokens.asked(), [GitHubReads::permissions()]);
}

#[tokio::test]
async fn field_values_are_read_by_name_and_revalidated_with_if_none_match() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("etag", "\"fields-v1\"")], field_values());
    responder.reply(304, "");
    let tokens = Arc::new(RecordingTokens::default());
    let reads = reads(&responder, &tokens);
    let first = reads
        .read_named_fields(REPO, &settings(), ISSUE, &names())
        .await
        .unwrap();
    assert_eq!(
        first,
        [Some("planning".to_owned()), Some("Reads".to_owned())]
    );
    let second = reads
        .read_named_fields(REPO, &settings(), ISSUE, &names())
        .await
        .unwrap();
    assert_eq!(second, first, "a 304 gives the same values");
    let requests = responder.requests();
    assert_eq!(requests.len(), 2, "one request per call for both names");
    for request in &requests {
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, FIELDS_PATH);
    }
    assert_eq!(requests[0].header("if-none-match"), None);
    assert_eq!(requests[1].header("if-none-match"), Some("\"fields-v1\""));
    assert_eq!(
        tokens.asked(),
        [GitHubReads::permissions(), GitHubReads::permissions()],
        "every token is the read-only one"
    );
}

#[tokio::test]
async fn an_unset_field_reads_as_none() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    let tokens = Arc::new(RecordingTokens::default());
    let values = reads(&responder, &tokens)
        .read_named_fields(REPO, &settings(), ISSUE, &names())
        .await
        .unwrap();
    assert_eq!(values, [None, None]);
}

#[tokio::test]
async fn a_refusal_without_rate_limit_headers_is_a_field_finding() {
    let responder = Responder::start().await;
    responder.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let tokens = Arc::new(RecordingTokens::default());
    let error = reads(&responder, &tokens)
        .read_named_fields(REPO, &settings(), ISSUE, &names())
        .await
        .unwrap_err();
    assert!(
        matches!(error, FieldError::Field(FieldFinding::FieldMissing)),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_team_s_members_are_read_with_the_team_read_s_token() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"[{"login": "ada", "id": 1, "type": "User"}, {"login": "helper[bot]", "id": 2, "type": "Bot"}]"#,
    );
    let tokens = Arc::new(RecordingTokens::default());
    let members = reads(&responder, &tokens)
        .read_team_members(REPO, &settings(), "core")
        .await
        .unwrap();
    assert_eq!(
        members,
        [Login("ada".to_owned()), Login("helper[bot]".to_owned())]
    );
    let owner = REPO.split_once('/').unwrap().0;
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        format!("/orgs/{owner}/teams/core/members?per_page=100&page=1")
    );
    assert_eq!(tokens.asked(), [GitHubReads::team_permissions()]);
}
