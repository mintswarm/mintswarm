//! The five admin calls with a person's user token against a scripted local server: branch
//! protection, ruleset create, repository update, issue type create and issue field create. Each
//! sends exactly one request, on its method and path, with the user token as its bearer, the
//! body expected, and no request for an installation token; each client's `permissions()` is
//! its row's admin set; a 403, a 404 and a 401 keep their classes; and an issue type create whose
//! attempt may have landed is answered by its probe. The replies to a user token's admin writes
//! were not recorded, so they are modelled on GitHub's documented shapes.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    BranchProtection, BranchProtectionError, BranchProtectionWrites, Clock, Conditions,
    ContentLimiter, Enforcement, FieldCreated, IssueFieldWrites, IssueTypeCreate, IssueTypeMade,
    IssueTypeWrites, OrgAdmin, ProtectionCheck, PullWriteError, RefNameCondition, RepoAdmin,
    RepositorySettings, RepositorySettingsWrites, RequiredChecks, RetryPolicy, Rule, Ruleset,
    RulesetClient, RulesetError, RulesetTarget, Token, Written,
};
use serde_json::{Value, json};
use support::{Request, Responder};

const USER_TOKEN: &str = "ghu_adm1nUs3rT0kenV4lue";
const RULESET: &str = include_str!("fixtures/store/ruleset.json");
const PROTECTION_PATH: &str = "/repos/acme/widgets/branches/main/protection";
const REPOSITORY_PATH: &str = "/repos/acme/widgets";
const RULESETS_PATH: &str = "/repos/acme/widgets/rulesets";
const TYPES_PATH: &str = "/orgs/acme/issue-types";
const FIELDS_PATH: &str = "/orgs/acme/issue-fields";
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by integration"}"#;
const NOT_FOUND: &str = r#"{"message":"Not Found"}"#;
const UNAUTHORISED: &str = r#"{"message":"Bad credentials"}"#;
/// The protection as GitHub answers an update, cut to what the client does not read.
const PROTECTED: &str =
    r#"{"url": "https://api.github.com/repos/acme/widgets/branches/main/protection"}"#;
/// The repository as GitHub answers an update, cut to a few fields.
const UPDATED: &str = r#"{"id": 1296269, "full_name": "acme/widgets", "allow_squash_merge": true}"#;
/// The issue type as GitHub answers its create.
const TYPE_MADE: &str = r#"{
  "id": 410, "node_id": "IT_kwDNAd3NAZo", "name": "Decision", "description": "A decision.",
  "color": "purple", "is_enabled": true,
  "created_at": "2026-12-30T12:00:00Z", "updated_at": "2026-12-30T12:00:00Z"
}"#;
/// The organisation's types after an ambiguous create that landed.
const TYPES_LISTED: &str = r#"[
  {"id": 401, "name": "Task", "is_enabled": true},
  {"id": 410, "name": "Decision", "description": "A decision.", "color": "purple", "is_enabled": true}
]"#;
const FIELD_MADE: &str = r#"{"id": 101, "name": "Effort", "data_type": "single_select"}"#;

fn token() -> Token {
    Token::new(USER_TOKEN.to_owned(), u64::MAX)
}

fn limiter() -> Arc<ContentLimiter> {
    Arc::new(ContentLimiter::new(Clock::system()))
}

fn quick() -> RetryPolicy {
    RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    }
}

fn main_branch() -> BranchName {
    BranchName("main".to_owned())
}

fn protection() -> BranchProtection {
    BranchProtection {
        required_status_checks: Some(RequiredChecks {
            strict: true,
            checks: vec![ProtectionCheck {
                context: "gates".to_owned(),
                app_id: Some(3001),
            }],
        }),
        required_linear_history: Some(true),
        ..BranchProtection::default()
    }
}

fn ruleset() -> Ruleset {
    Ruleset {
        name: "mintswarm-memories".to_owned(),
        target: RulesetTarget::Branch,
        enforcement: Enforcement::Active,
        conditions: Conditions {
            ref_name: RefNameCondition {
                include: vec!["refs/heads/mintswarm-memories".to_owned()],
                exclude: Vec::new(),
            },
        },
        rules: vec![Rule::Deletion],
        bypass_actors: Vec::new(),
    }
}

fn settings() -> RepositorySettings {
    RepositorySettings {
        allow_squash_merge: Some(true),
        delete_branch_on_merge: Some(true),
        ..RepositorySettings::default()
    }
}

fn decision() -> IssueTypeCreate {
    IssueTypeCreate {
        name: "Decision".to_owned(),
        description: Some("A decision.".to_owned()),
        color: Some("purple".to_owned()),
        is_enabled: true,
    }
}

fn protections(responder: &Responder) -> BranchProtectionWrites {
    BranchProtectionWrites::new(&responder.base, "acme", "widgets", limiter())
        .unwrap()
        .with_retry(quick())
}

fn rulesets(responder: &Responder) -> RulesetClient {
    RulesetClient::new(&responder.base, "acme", "widgets", limiter())
        .unwrap()
        .with_retry(quick())
}

fn repositories(responder: &Responder) -> RepositorySettingsWrites {
    RepositorySettingsWrites::new(&responder.base, "acme", "widgets", limiter())
        .unwrap()
        .with_retry(quick())
}

fn types(responder: &Responder) -> IssueTypeWrites {
    IssueTypeWrites::new(&responder.base, "acme", limiter())
        .unwrap()
        .with_retry(quick())
}

fn fields(responder: &Responder) -> IssueFieldWrites {
    IssueFieldWrites::new(&responder.base, "acme", token())
        .unwrap()
        .with_retry(quick())
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

/// The one request sent: its method and path, the user token as its bearer, and no request for
/// an installation token.
fn only_request(responder: &Responder, method: &str, path: &str) -> Request {
    let requests = responder.requests();
    assert!(
        requests
            .iter()
            .all(|request| !request.path.starts_with("/app/installations/")),
        "an installation token was asked for"
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request = requests.into_iter().next().unwrap();
    assert_eq!(request.method, method);
    assert_eq!(request.path, path);
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {USER_TOKEN}").as_str())
    );
    request
}

#[test]
fn each_client_declares_its_row_s_admin_set() {
    assert_eq!(
        BranchProtectionWrites::permissions(),
        RepoAdmin::permissions()
    );
    assert_eq!(
        RulesetClient::create_permissions(),
        RepoAdmin::permissions()
    );
    assert_eq!(
        RepositorySettingsWrites::permissions(),
        RepoAdmin::permissions()
    );
    assert_eq!(IssueTypeWrites::permissions(), OrgAdmin::permissions());
    assert_eq!(IssueFieldWrites::permissions(), OrgAdmin::permissions());
}

#[tokio::test]
async fn branch_protection_sends_the_four_required_keys_with_the_user_token() {
    let responder = Responder::start().await;
    responder.reply(200, PROTECTED);
    protections(&responder)
        .update(&token(), &main_branch(), &protection())
        .await
        .unwrap();
    let request = only_request(&responder, "PUT", PROTECTION_PATH);
    assert_eq!(
        body(&request),
        json!({
            "required_status_checks": {
                "strict": true,
                "checks": [{"context": "gates", "app_id": 3001}],
            },
            "enforce_admins": null,
            "required_pull_request_reviews": null,
            "restrictions": null,
            "required_linear_history": true,
        })
    );
}

#[tokio::test]
async fn branch_protection_refuses_a_branch_git_refuses_before_any_request() {
    let responder = Responder::start().await;
    let refused = protections(&responder)
        .update(&token(), &BranchName("bad..name".to_owned()), &protection())
        .await;
    assert_eq!(refused, Err(BranchProtectionError::InvalidBranch));
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn ruleset_create_sends_the_ruleset_with_the_user_token() {
    let responder = Responder::start().await;
    responder.reply(201, RULESET);
    let made = rulesets(&responder)
        .create(&token(), &ruleset())
        .await
        .unwrap();
    assert_eq!(made.id, 42);
    let request = only_request(&responder, "POST", RULESETS_PATH);
    assert_eq!(body(&request), serde_json::to_value(ruleset()).unwrap());
}

#[tokio::test]
async fn repository_update_sends_only_the_fields_given_with_the_user_token() {
    let responder = Responder::start().await;
    responder.reply(200, UPDATED);
    repositories(&responder)
        .update(&token(), &settings())
        .await
        .unwrap();
    let request = only_request(&responder, "PATCH", REPOSITORY_PATH);
    assert_eq!(
        body(&request),
        json!({ "allow_squash_merge": true, "delete_branch_on_merge": true })
    );
}

#[tokio::test]
async fn issue_type_create_sends_the_type_with_the_user_token_and_returns_its_id() {
    let responder = Responder::start().await;
    responder.reply(201, TYPE_MADE);
    let made = types(&responder).create(&token(), &decision()).await;
    assert_eq!(
        made,
        Ok(IssueTypeMade {
            id: 410,
            name: "Decision".to_owned(),
        })
    );
    let request = only_request(&responder, "POST", TYPES_PATH);
    assert_eq!(
        body(&request),
        json!({
            "name": "Decision",
            "description": "A decision.",
            "color": "purple",
            "is_enabled": true,
        })
    );
}

#[tokio::test]
async fn issue_type_create_refuses_an_organisation_github_would_refuse() {
    let responder = Responder::start().await;
    assert!(IssueTypeWrites::new(&responder.base, "acme/widgets", limiter()).is_err());
}

#[tokio::test]
async fn an_ambiguous_issue_type_create_is_answered_by_its_probe() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, TYPES_LISTED);
    let made = types(&responder).create(&token(), &decision()).await;
    assert_eq!(
        made,
        Ok(IssueTypeMade {
            id: 410,
            name: "Decision".to_owned(),
        })
    );
    let requests = responder.requests();
    let sent: Vec<String> = requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        sent,
        [format!("POST {TYPES_PATH}"), format!("GET {TYPES_PATH}")]
    );
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {USER_TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn issue_field_create_sends_the_field_with_the_user_token() {
    let responder = Responder::start().await;
    responder.reply(201, FIELD_MADE);
    let options = ["S", "M"].map(String::from);
    let created = fields(&responder)
        .create_field("Effort", Some(&options))
        .await
        .unwrap();
    assert_eq!(
        created,
        FieldCreated {
            field: Written::Created,
            options: vec![
                ("S".to_owned(), Written::Created),
                ("M".to_owned(), Written::Created),
            ],
        }
    );
    let request = only_request(&responder, "POST", FIELDS_PATH);
    assert_eq!(
        body(&request),
        json!({
            "name": "Effort",
            "data_type": "single_select",
            "options": [{"name": "S"}, {"name": "M"}],
        })
    );
}

/// The error class each repository-level call gives for `status`.
async fn repository_classes(status: u16, reply: &str) -> [PullWriteError; 3] {
    let responder = Responder::start().await;
    responder.reply(status, reply);
    let protected = protections(&responder)
        .update(&token(), &main_branch(), &protection())
        .await
        .unwrap_err();
    let BranchProtectionError::Write(protected) = protected else {
        panic!("{protected:?}");
    };
    let responder = Responder::start().await;
    responder.reply(status, reply);
    let ruled = rulesets(&responder)
        .create(&token(), &ruleset())
        .await
        .unwrap_err();
    let RulesetError::Write(ruled) = ruled else {
        panic!("{ruled:?}");
    };
    let responder = Responder::start().await;
    responder.reply(status, reply);
    let updated = repositories(&responder)
        .update(&token(), &settings())
        .await
        .unwrap_err();
    [protected, ruled, updated]
}

#[tokio::test]
async fn the_repository_calls_keep_the_classes_of_a_403_a_404_and_a_401() {
    for error in repository_classes(403, FORBIDDEN).await {
        assert!(matches!(error, PullWriteError::Refused { .. }), "{error:?}");
    }
    for error in repository_classes(404, NOT_FOUND).await {
        assert!(
            matches!(error, PullWriteError::NotFound { .. }),
            "{error:?}"
        );
    }
    for error in repository_classes(401, UNAUTHORISED).await {
        assert!(
            matches!(error, PullWriteError::Status { status: 401, .. }),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn the_organisation_calls_keep_the_classes_of_a_403_a_404_and_a_401() {
    for (status, reply) in [(403, FORBIDDEN), (404, NOT_FOUND), (401, UNAUTHORISED)] {
        let responder = Responder::start().await;
        responder.reply(status, reply);
        let error = types(&responder)
            .create(&token(), &decision())
            .await
            .unwrap_err();
        let fits = match status {
            403 => matches!(error, PullWriteError::Refused { .. }),
            404 => matches!(error, PullWriteError::NotFound { .. }),
            _ => matches!(error, PullWriteError::Status { status: 401, .. }),
        };
        assert!(fits, "{status}: {error:?}");
    }
    for status in [403, 404] {
        let responder = Responder::start().await;
        responder.reply(status, FORBIDDEN);
        let created = fields(&responder).create_field("Effort", None).await;
        assert_eq!(
            created.unwrap(),
            FieldCreated {
                field: Written::Refused(status),
                options: Vec::new(),
            }
        );
    }
    let responder = Responder::start().await;
    responder.reply(401, UNAUTHORISED);
    let error = fields(&responder)
        .create_field("Effort", None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            mintswarm_github::IssueFieldWriteError::Status { status: 401, .. }
        ),
        "{error:?}"
    );
}
