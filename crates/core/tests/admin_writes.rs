//! A person's admin writes with their user token against a scripted local GitHub, with no
//! database: each of the five endpoint admin rows sends one request on its endpoint with the
//! user token and no request for an installation token, returns its id, and declares the
//! permissions its endpoint row names; and how a 403, a 404, a 401, a rate limit and an issue
//! field's answers end. The replies to a user token's admin writes were not recorded, so they are
//! modelled on GitHub's documented shapes.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::{Duration, Instant};

use mintswarm_core::action_endpoints::endpoint;
use mintswarm_core::admin_window::ENDPOINT_ADMIN_ROWS;
use mintswarm_core::tracker::github::{AdminWrite, USER_WRITE_RETRY, UserWriteError, UserWrites};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{
    BranchProtection, BranchProtectionWrites, Clock, Conditions, Enforcement, IssueFieldWrites,
    IssueTypeCreate, IssueTypeWrites, Permissions, RefNameCondition, RepositorySettings,
    RepositorySettingsWrites, Rule, Ruleset, RulesetClient, RulesetTarget, Token,
};

const USER_TOKEN: &str = "ghu_us3rT0kenV4lue";
const REPOSITORY: &str = "acme/widgets";
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by integration"}"#;
const NOT_FOUND: &str = r#"{"message":"Not Found"}"#;
const UNAUTHORISED: &str = r#"{"message":"Bad credentials"}"#;
const PROTECTED: &str =
    r#"{"url": "https://api.github.com/repos/acme/widgets/branches/main/protection"}"#;
/// The ruleset as GitHub answers its create.
const RULESET_MADE: &str = r#"{
  "id": 42, "name": "mintswarm-memories", "target": "branch", "source_type": "Repository",
  "source": "acme/widgets", "enforcement": "active", "bypass_actors": [],
  "conditions": {"ref_name": {"include": ["refs/heads/mintswarm-memories"], "exclude": []}},
  "rules": [{"type": "deletion"}]
}"#;
const UPDATED: &str = r#"{"id": 1296269, "full_name": "acme/widgets"}"#;
const TYPE_MADE: &str = r#"{"id": 410, "name": "Decision", "is_enabled": true}"#;
const FIELD_MADE: &str = r#"{"id": 101, "name": "Effort", "data_type": "single_select"}"#;
/// The organisation's fields after a refused create: Effort is there.
const FIELDS_LISTED: &str = r#"[{"id": 101, "name": "Effort"}]"#;
/// Effort with only one of the two options asked for.
const FIELD_HELD: &str = r#"{"id": 101, "name": "Effort", "options": [{"id": 1, "name": "S"}]}"#;
const REJECTED: &str = r#"{"message":"Validation Failed"}"#;

fn token() -> Token {
    Token::new(USER_TOKEN.to_owned(), u64::MAX)
}

fn writes(responder: &Responder) -> UserWrites {
    UserWrites::new(&responder.base, Clock::from_fn(|| NOW))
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

fn effort() -> AdminWrite {
    AdminWrite::IssueFields {
        name: "Effort".to_owned(),
        options: Some(vec!["S".to_owned(), "M".to_owned()]),
    }
}

/// One admin write of each endpoint admin row, in [`ENDPOINT_ADMIN_ROWS`]' order.
fn every_write() -> [AdminWrite; 5] {
    [
        AdminWrite::BranchProtection {
            branch: BranchName("main".to_owned()),
            protection: BranchProtection {
                enforce_admins: Some(true),
                ..BranchProtection::default()
            },
        },
        AdminWrite::Rulesets { ruleset: ruleset() },
        AdminWrite::RepositorySettings {
            settings: RepositorySettings {
                allow_squash_merge: Some(true),
                ..RepositorySettings::default()
            },
        },
        AdminWrite::IssueTypes {
            issue_type: IssueTypeCreate {
                name: "Decision".to_owned(),
                description: None,
                color: None,
                is_enabled: true,
            },
        },
        effort(),
    ]
}

/// What each write sends, the reply it gets, the id it gives and its client's permissions.
type Expected = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Permissions,
);

fn expected() -> [Expected; 5] {
    [
        (
            "PUT /repos/acme/widgets/branches/main/protection",
            PROTECTED,
            None,
            BranchProtectionWrites::permissions(),
        ),
        (
            "POST /repos/acme/widgets/rulesets",
            RULESET_MADE,
            Some("42"),
            RulesetClient::create_permissions(),
        ),
        (
            "PATCH /repos/acme/widgets",
            UPDATED,
            None,
            RepositorySettingsWrites::permissions(),
        ),
        (
            "POST /orgs/acme/issue-types",
            TYPE_MADE,
            Some("410"),
            IssueTypeWrites::permissions(),
        ),
        (
            "POST /orgs/acme/issue-fields",
            FIELD_MADE,
            None,
            IssueFieldWrites::permissions(),
        ),
    ]
}

fn summary(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

/// The error of `write` when GitHub answers `status` with `reply`, and the requests sent.
async fn answered(write: &AdminWrite, status: u16, reply: &str) -> (UserWriteError, Vec<Request>) {
    let responder = Responder::start().await;
    responder.reply(status, reply);
    let error = writes(&responder)
        .admin_write(&token(), REPOSITORY, write)
        .await
        .unwrap_err();
    (error, responder.requests())
}

#[test]
fn the_writes_cover_every_endpoint_admin_row() {
    assert_eq!(every_write().map(|write| write.kind()), ENDPOINT_ADMIN_ROWS);
}

#[test]
fn each_client_declares_the_permissions_its_endpoint_row_names() {
    for (write, (_, _, _, permissions)) in every_write().iter().zip(expected()) {
        let row = endpoint(write.kind()).expect("an endpoint admin row has a row");
        assert_eq!((row.permissions)(), permissions, "{:?}", write.kind());
    }
}

#[tokio::test]
async fn each_write_sends_its_one_request_with_the_user_token_and_returns_its_id() {
    for (write, (sent, reply, id, _)) in every_write().iter().zip(expected()) {
        let responder = Responder::start().await;
        responder.reply(200, reply);
        let written = writes(&responder)
            .admin_write(&token(), REPOSITORY, write)
            .await;
        assert_eq!(written, Ok(id.map(str::to_owned)), "{:?}", write.kind());
        let requests = responder.requests();
        assert_eq!(summary(&requests), [sent], "{:?}", write.kind());
        assert_eq!(
            requests[0].header("authorization"),
            Some(format!("Bearer {USER_TOKEN}").as_str()),
            "{:?}",
            write.kind()
        );
        assert!(
            requests
                .iter()
                .all(|request| !request.path.starts_with("/app/installations/")),
            "{:?} asked for an installation token",
            write.kind()
        );
    }
}

#[tokio::test]
async fn a_403_and_a_404_are_refused_and_a_401_unauthorised_for_each_write() {
    for write in every_write() {
        let (error, requests) = answered(&write, 403, FORBIDDEN).await;
        assert!(
            matches!(error, UserWriteError::Refused { .. }),
            "{:?}: {error:?}",
            write.kind()
        );
        assert_eq!(requests.len(), 1, "{:?}", write.kind());
        let (error, _) = answered(&write, 404, NOT_FOUND).await;
        assert!(
            matches!(error, UserWriteError::Refused { .. }),
            "{:?}: {error:?}",
            write.kind()
        );
        let (error, _) = answered(&write, 401, UNAUTHORISED).await;
        assert!(
            matches!(error, UserWriteError::Unauthorised { .. }),
            "{:?}: {error:?}",
            write.kind()
        );
    }
}

#[tokio::test]
async fn a_rate_limit_ends_each_write_at_once_with_its_wait() {
    for write in every_write() {
        let responder = Responder::start().await;
        responder.reply_with(
            429,
            &[("retry-after", "60")],
            r#"{"message":"API rate limit exceeded"}"#,
        );
        let started = Instant::now();
        let error = writes(&responder)
            .admin_write(&token(), REPOSITORY, &write)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            UserWriteError::RateLimited {
                wait: Duration::from_secs(60)
            },
            "{:?}",
            write.kind()
        );
        assert_eq!(responder.requests().len(), 1, "{:?}", write.kind());
        assert!(
            started.elapsed() < USER_WRITE_RETRY.total,
            "the wait was not waited out"
        );
    }
}

#[tokio::test]
async fn a_ruleset_with_an_untyped_rule_and_a_bad_branch_send_nothing() {
    let responder = Responder::start().await;
    let mut untyped = ruleset();
    untyped.rules.push(Rule::Other("workflows".to_owned()));
    let writes = writes(&responder);
    for write in [
        AdminWrite::Rulesets { ruleset: untyped },
        AdminWrite::BranchProtection {
            branch: BranchName("bad..name".to_owned()),
            protection: BranchProtection::default(),
        },
    ] {
        let error = writes
            .admin_write(&token(), REPOSITORY, &write)
            .await
            .unwrap_err();
        assert!(
            matches!(
                error,
                UserWriteError::Failed {
                    may_have_landed: false,
                    ..
                }
            ),
            "{:?}: {error:?}",
            write.kind()
        );
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn an_issue_field_there_without_every_option_is_a_failure() {
    let responder = Responder::start().await;
    responder.reply(422, REJECTED);
    responder.reply(200, FIELDS_LISTED);
    responder.reply(200, FIELD_HELD);
    let error = writes(&responder)
        .admin_write(&token(), REPOSITORY, &effort())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            UserWriteError::Failed {
                may_have_landed: true,
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_issue_field_refused_and_not_there_is_a_failure() {
    let responder = Responder::start().await;
    responder.reply(422, REJECTED);
    responder.reply(200, "[]");
    let error = writes(&responder)
        .admin_write(&token(), REPOSITORY, &effort())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            UserWriteError::Failed {
                may_have_landed: false,
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_issue_field_there_already_with_every_option_is_done() {
    let responder = Responder::start().await;
    responder.reply(422, REJECTED);
    responder.reply(200, FIELDS_LISTED);
    responder.reply(
        200,
        r#"{"id": 101, "name": "Effort", "options": [{"id": 1, "name": "S"}, {"id": 2, "name": "M"}]}"#,
    );
    let written = writes(&responder)
        .admin_write(&token(), REPOSITORY, &effort())
        .await;
    assert_eq!(written, Ok(None));
}
