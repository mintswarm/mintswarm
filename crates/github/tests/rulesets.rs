//! Listing, reading and creating a repository's rulesets, and reading the rules on a branch,
//! against a scripted local server answering in GitHub's documented shapes: the create's body,
//! typed required status checks read and sent, an ambiguous create answered only by an equal
//! ruleset of the name, lenient reads of unknown names, null actor ids, missing conditions and
//! missing check parameters, refusals as error classes, checks before any
//! request, and the tokens' permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    ActorType, BranchRule, BypassActor, BypassMode, Clock, Conditions, ContentLimiter, Enforcement,
    Permissions, PullRequestRule, PullWriteError, ReadError, RefNameCondition,
    RequiredStatusChecksRule, RetryPolicy, Rule, Ruleset, RulesetClient, RulesetError, RulesetRead,
    RulesetSummary, RulesetTarget, StatusCheck, Token,
};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghu_rul3setT0kenV4lue";
const RULESETS: &str = include_str!("fixtures/store/rulesets.json");
const RULESET: &str = include_str!("fixtures/store/ruleset.json");
const BRANCH_RULES: &str = include_str!("fixtures/store/branch-rules.json");
const REFUSED: &str = include_str!("fixtures/writes/refused.json");
const NAME_TAKEN: &str = r#"{"message":"Validation Failed","status":"422"}"#;
const RULESETS_PATH: &str = "/repos/acme/widgets/rulesets";
const LIST_PATH: &str = "/repos/acme/widgets/rulesets?per_page=100&page=1";
const BEE_APP: u64 = 3001;
const KEEPER_APP: u64 = 3002;

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> RulesetClient {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    RulesetClient::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn review_rule() -> PullRequestRule {
    PullRequestRule {
        required_approving_review_count: 2,
        dismiss_stale_reviews_on_push: true,
        require_code_owner_review: true,
        require_last_push_approval: true,
        required_review_thread_resolution: true,
    }
}

/// A `required_status_checks` rule: `gates` from the bee's App and `lint` from any source,
/// strict, enforced on create.
fn checks_rule() -> Rule {
    Rule::RequiredStatusChecks(RequiredStatusChecksRule {
        required_status_checks: vec![
            StatusCheck {
                context: "gates".to_owned(),
                integration_id: Some(BEE_APP),
            },
            StatusCheck {
                context: "lint".to_owned(),
                integration_id: None,
            },
        ],
        strict_required_status_checks_policy: true,
        do_not_enforce_on_create: false,
    })
}

/// The store's ruleset with [`checks_rule`] last.
fn memories_with_checks() -> Ruleset {
    let mut ruleset = memories();
    ruleset.rules.push(checks_rule());
    ruleset
}

/// The store's ruleset: every typed rule but the required status checks, and the keeper bypassing by pull request and the bee
/// always.
fn memories() -> Ruleset {
    Ruleset {
        name: "mintswarm-memories".to_owned(),
        target: RulesetTarget::Branch,
        enforcement: Enforcement::Active,
        conditions: Conditions {
            ref_name: RefNameCondition {
                include: vec!["refs/heads/mintswarm-memories".to_owned()],
                exclude: vec!["refs/heads/mintswarm-memories-archive".to_owned()],
            },
        },
        rules: vec![
            Rule::Creation,
            Rule::Update,
            Rule::Deletion,
            Rule::NonFastForward,
            Rule::PullRequest(review_rule()),
        ],
        bypass_actors: vec![
            BypassActor {
                actor_id: Some(KEEPER_APP),
                actor_type: ActorType::Integration,
                bypass_mode: BypassMode::PullRequest,
            },
            BypassActor {
                actor_id: Some(BEE_APP),
                actor_type: ActorType::Integration,
                bypass_mode: BypassMode::Always,
            },
        ],
    }
}

/// GitHub's reply describing `ruleset` as the repository's ruleset 42.
fn made(ruleset: &Ruleset) -> String {
    let mut body = serde_json::to_value(ruleset).unwrap();
    body["id"] = 42.into();
    body["source_type"] = "Repository".into();
    body["source"] = "acme/widgets".into();
    body["current_user_can_bypass"] = "always".into();
    body["node_id"] = "RRS_lACqUmVwb3NpdG9yec5lMa8qzgAAACo".into();
    body["created_at"] = "2026-12-08T10:00:00.000Z".into();
    body["updated_at"] = "2026-12-08T10:00:00.000Z".into();
    body.to_string()
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn count(requests: &[Request], method: &str) -> usize {
    requests.iter().filter(|r| r.method == method).count()
}

#[test]
fn ruleset_permissions_are_metadata_and_administration() {
    assert_eq!(
        RulesetClient::read_permissions(),
        Permissions::read(["metadata"])
    );
    assert_eq!(
        RulesetClient::create_permissions(),
        Permissions::write(["administration"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn create_sends_the_ruleset_it_was_given() {
    let responder = Responder::start().await;
    responder.reply(201, made(&memories()));
    let created = client(&responder).create(&token(), &memories()).await;
    assert_eq!(
        created,
        Ok(RulesetRead {
            id: 42,
            source_type: "Repository".to_owned(),
            source: "acme/widgets".to_owned(),
            ruleset: memories(),
        })
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, RULESETS_PATH);
    let sent = body(&requests[0]);
    assert_eq!(sent["name"], "mintswarm-memories");
    assert_eq!(sent["target"], "branch");
    assert_eq!(sent["enforcement"], "active");
    assert_eq!(
        sent["conditions"],
        serde_json::json!({
            "ref_name": {
                "include": ["refs/heads/mintswarm-memories"],
                "exclude": ["refs/heads/mintswarm-memories-archive"],
            },
        })
    );
    assert_eq!(
        sent["rules"],
        serde_json::json!([
            { "type": "creation" },
            { "type": "update" },
            { "type": "deletion" },
            { "type": "non_fast_forward" },
            {
                "type": "pull_request",
                "parameters": {
                    "required_approving_review_count": 2,
                    "dismiss_stale_reviews_on_push": true,
                    "require_code_owner_review": true,
                    "require_last_push_approval": true,
                    "required_review_thread_resolution": true,
                },
            },
        ])
    );
    assert_eq!(
        sent["bypass_actors"],
        serde_json::json!([
            { "actor_id": KEEPER_APP, "actor_type": "Integration", "bypass_mode": "pull_request" },
            { "actor_id": BEE_APP, "actor_type": "Integration", "bypass_mode": "always" },
        ])
    );
}

#[tokio::test]
async fn lists_and_reads_rulesets_in_githubs_shapes() {
    let responder = Responder::start().await;
    responder.reply(200, RULESETS);
    responder.reply(200, RULESET);
    let rulesets = client(&responder);
    let listed = rulesets.list(&token()).await;
    assert_eq!(
        listed,
        Ok(vec![
            RulesetSummary {
                id: 42,
                name: "mintswarm-memories".to_owned(),
                target: Some(RulesetTarget::Branch),
                source_type: "Repository".to_owned(),
                source: "acme/widgets".to_owned(),
                enforcement: Enforcement::Active,
            },
            RulesetSummary {
                id: 77,
                name: "org default branch".to_owned(),
                target: None,
                source_type: "Organization".to_owned(),
                source: "acme".to_owned(),
                enforcement: Enforcement::Evaluate,
            },
        ])
    );
    let read = rulesets.read(&token(), 42).await.unwrap();
    assert_eq!(read.id, 42);
    assert_eq!(read.source_type, "Repository");
    assert_eq!(read.source, "acme/widgets");
    let mut expected = memories();
    expected.rules = vec![
        Rule::Creation,
        Rule::Update,
        Rule::Deletion,
        Rule::NonFastForward,
        Rule::PullRequest(PullRequestRule {
            required_approving_review_count: 1,
            dismiss_stale_reviews_on_push: true,
            require_code_owner_review: false,
            require_last_push_approval: true,
            required_review_thread_resolution: true,
        }),
        Rule::RequiredStatusChecks(RequiredStatusChecksRule {
            required_status_checks: vec![StatusCheck {
                context: "gates".to_owned(),
                integration_id: Some(BEE_APP),
            }],
            strict_required_status_checks_policy: true,
            do_not_enforce_on_create: false,
        }),
    ];
    expected.bypass_actors = vec![
        BypassActor {
            actor_id: Some(BEE_APP),
            actor_type: ActorType::Integration,
            bypass_mode: BypassMode::PullRequest,
        },
        BypassActor {
            actor_id: Some(KEEPER_APP),
            actor_type: ActorType::Integration,
            bypass_mode: BypassMode::Always,
        },
        BypassActor {
            actor_id: None,
            actor_type: ActorType::DeployKey,
            bypass_mode: BypassMode::Always,
        },
    ];
    assert_eq!(read.ruleset, expected);
    let requests = responder.requests();
    assert_eq!(requests[0].path, LIST_PATH);
    assert_eq!(requests[1].path, "/repos/acme/widgets/rulesets/42");
}

#[tokio::test]
async fn reads_the_rules_for_a_branch_with_their_ruleset_ids() {
    let responder = Responder::start().await;
    responder.reply(200, BRANCH_RULES);
    let rules = client(&responder)
        .branch_rules(
            &token(),
            &BranchName("mintswarm-memory-change/x".to_owned()),
        )
        .await;
    let repository = |rule| BranchRule {
        rule,
        ruleset_id: 42,
        source_type: "Repository".to_owned(),
        source: "acme/widgets".to_owned(),
    };
    assert_eq!(
        rules,
        Ok(vec![
            repository(Rule::Creation),
            repository(Rule::PullRequest(PullRequestRule {
                required_approving_review_count: 1,
                dismiss_stale_reviews_on_push: true,
                require_code_owner_review: false,
                require_last_push_approval: true,
                required_review_thread_resolution: true,
            })),
            BranchRule {
                rule: Rule::Other("required_signatures".to_owned()),
                ruleset_id: 77,
                source_type: "Organization".to_owned(),
                source: "acme".to_owned(),
            },
        ])
    );
    assert_eq!(
        responder.requests()[0].path,
        "/repos/acme/widgets/rules/branches/mintswarm-memory-change/x?per_page=100&page=1"
    );
}

#[tokio::test]
async fn an_ambiguous_create_is_found_as_an_equal_ruleset() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, RULESETS);
    responder.reply(200, made(&memories()));
    let created = client(&responder).create(&token(), &memories()).await;
    assert_eq!(created.map(|read| read.ruleset), Ok(memories()));
    let requests = responder.requests();
    assert_eq!(count(&requests, "POST"), 1);
    assert_eq!(requests[1].path, LIST_PATH);
    assert_eq!(requests[2].path, "/repos/acme/widgets/rulesets/42");
}

#[tokio::test]
async fn a_create_holding_required_status_checks_sends_them() {
    let responder = Responder::start().await;
    responder.reply(201, made(&memories_with_checks()));
    let created = client(&responder)
        .create(&token(), &memories_with_checks())
        .await;
    assert_eq!(created.map(|read| read.ruleset), Ok(memories_with_checks()));
    let requests = responder.requests();
    assert_eq!(count(&requests, "POST"), 1);
    assert_eq!(requests.len(), 1);
    let sent = body(&requests[0]);
    assert_eq!(
        sent["rules"].as_array().unwrap().last(),
        Some(&serde_json::json!({
            "type": "required_status_checks",
            "parameters": {
                "required_status_checks": [
                    { "context": "gates", "integration_id": BEE_APP },
                    { "context": "lint" },
                ],
                "strict_required_status_checks_policy": true,
                "do_not_enforce_on_create": false,
            },
        }))
    );
}

#[tokio::test]
async fn an_ambiguous_create_with_required_status_checks_is_found_as_equal() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, RULESETS);
    responder.reply(200, made(&memories_with_checks()));
    let created = client(&responder)
        .create(&token(), &memories_with_checks())
        .await;
    assert_eq!(created.map(|read| read.ruleset), Ok(memories_with_checks()));
    assert_eq!(count(&responder.requests(), "POST"), 1);
}

#[tokio::test]
async fn a_different_ruleset_of_the_name_is_not_taken_for_the_create() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, RULESETS);
    responder.reply(200, RULESET);
    responder.reply(422, NAME_TAKEN);
    let created = client(&responder).create(&token(), &memories()).await;
    assert!(
        matches!(
            created,
            Err(RulesetError::Write(PullWriteError::Unprocessable { .. }))
        ),
        "{created:?}"
    );
    assert_eq!(count(&responder.requests(), "POST"), 2);
}

#[tokio::test]
async fn a_refused_create_is_an_error_class() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let created = client(&responder).create(&token(), &memories()).await;
    assert!(
        matches!(
            created,
            Err(RulesetError::Write(PullWriteError::Refused { .. }))
        ),
        "{created:?}"
    );
}

#[tokio::test]
async fn a_create_holding_an_untyped_rule_sends_nothing() {
    let responder = Responder::start().await;
    let mut ruleset = memories();
    ruleset
        .rules
        .push(Rule::Other("required_signatures".to_owned()));
    let created = client(&responder).create(&token(), &ruleset).await;
    assert_eq!(
        created,
        Err(RulesetError::UntypedRule {
            rule_type: "required_signatures".to_owned(),
        })
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn an_invalid_branch_reads_no_rules() {
    let responder = Responder::start().await;
    let rules = client(&responder)
        .branch_rules(&token(), &BranchName("bad..name".to_owned()))
        .await;
    assert_eq!(rules, Err(RulesetError::InvalidBranch));
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_push_ruleset_without_conditions_or_actors_reads_as_empty() {
    let responder = Responder::start().await;
    let push = serde_json::json!({
        "id": 9,
        "name": "no large files",
        "target": "push",
        "source_type": "Repository",
        "source": "acme/widgets",
        "enforcement": "active",
        "conditions": null,
        "rules": [{ "type": "max_file_size", "parameters": { "max_file_size": 10 } }],
    });
    responder.reply(200, push.to_string());
    let read = client(&responder).read(&token(), 9).await.unwrap();
    assert_eq!(read.ruleset.target, RulesetTarget::Push);
    assert_eq!(read.ruleset.conditions, Conditions::default());
    assert!(read.ruleset.bypass_actors.is_empty());
    assert_eq!(
        read.ruleset.rules,
        vec![Rule::Other("max_file_size".to_owned())]
    );
}

#[tokio::test]
async fn a_ruleset_of_another_shape_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"id": 9, "name": "no target"}"#);
    let read = client(&responder).read(&token(), 9).await;
    assert!(
        matches!(read, Err(RulesetError::Read(ReadError::Unexpected { .. }))),
        "{read:?}"
    );
}

#[test]
fn required_status_checks_read_each_check_and_both_parameters() {
    let rule: Rule = serde_json::from_value(serde_json::json!({
        "type": "required_status_checks",
        "parameters": {
            "required_status_checks": [
                { "context": "gates", "integration_id": KEEPER_APP },
                { "context": "lint" },
            ],
            "strict_required_status_checks_policy": false,
            "do_not_enforce_on_create": true,
            "added_by_github": "ignored",
        },
    }))
    .unwrap();
    assert_eq!(
        rule,
        Rule::RequiredStatusChecks(RequiredStatusChecksRule {
            required_status_checks: vec![
                StatusCheck {
                    context: "gates".to_owned(),
                    integration_id: Some(KEEPER_APP),
                },
                StatusCheck {
                    context: "lint".to_owned(),
                    integration_id: None,
                },
            ],
            strict_required_status_checks_policy: false,
            do_not_enforce_on_create: true,
        })
    );
    assert_eq!(
        serde_json::to_value(&rule).unwrap(),
        serde_json::json!({
            "type": "required_status_checks",
            "parameters": {
                "required_status_checks": [
                    { "context": "gates", "integration_id": KEEPER_APP },
                    { "context": "lint" },
                ],
                "strict_required_status_checks_policy": false,
                "do_not_enforce_on_create": true,
            },
        })
    );
    for bare in [
        serde_json::json!({ "type": "required_status_checks" }),
        serde_json::json!({ "type": "required_status_checks", "parameters": null }),
        serde_json::json!({ "type": "required_status_checks", "parameters": {} }),
    ] {
        let rule: Rule = serde_json::from_value(bare).unwrap();
        assert_eq!(
            rule,
            Rule::RequiredStatusChecks(RequiredStatusChecksRule::default())
        );
    }
}

#[test]
fn unknown_names_round_trip_as_other() {
    let actor: BypassActor = serde_json::from_value(serde_json::json!({
        "actor_id": 5,
        "actor_type": "EnterpriseOwner",
        "bypass_mode": "sometimes",
    }))
    .unwrap();
    assert_eq!(
        actor,
        BypassActor {
            actor_id: Some(5),
            actor_type: ActorType::Other("EnterpriseOwner".to_owned()),
            bypass_mode: BypassMode::Other("sometimes".to_owned()),
        }
    );
    assert_eq!(
        serde_json::to_value(&actor).unwrap(),
        serde_json::json!({
            "actor_id": 5,
            "actor_type": "EnterpriseOwner",
            "bypass_mode": "sometimes",
        })
    );
    let target: RulesetTarget = serde_json::from_value(serde_json::json!("repository")).unwrap();
    assert_eq!(target, RulesetTarget::Other("repository".to_owned()));
    assert_eq!(
        serde_json::to_value(&target).unwrap(),
        serde_json::json!("repository")
    );
    let enforcement: Enforcement = serde_json::from_value(serde_json::json!("paused")).unwrap();
    assert_eq!(enforcement, Enforcement::Other("paused".to_owned()));
    let rule: Rule = serde_json::from_value(serde_json::json!({ "type": "merge_queue" })).unwrap();
    assert_eq!(rule, Rule::Other("merge_queue".to_owned()));
    assert_eq!(
        serde_json::to_value(&rule).unwrap(),
        serde_json::json!({ "type": "merge_queue" })
    );
    let defaulted: BypassActor = serde_json::from_value(serde_json::json!({
        "actor_id": 1,
        "actor_type": "OrganizationAdmin",
    }))
    .unwrap();
    assert_eq!(defaulted.bypass_mode, BypassMode::Always);
}
