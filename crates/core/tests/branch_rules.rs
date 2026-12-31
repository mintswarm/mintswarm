//! The branch-rules reader: the fold of a branch's ruleset rules into the two facts the ownership
//! policy relies on over a scripted `FakeOwnership`, read, stated or unreadable, and the keeper's
//! read of them over a scripted GitHub, with a token that asks for metadata read alone. The
//! reply mirrors `crates/github/tests/fixtures/store/branch-rules.json`, which is hand-built in
//! the shape of GitHub's documented rules-for-a-branch answer.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use mintswarm_config::StatedRules;
use mintswarm_core::accepted_states::{
    BranchRules, KeeperOwnershipReads, RuleFacts, Unavailable, branch_rules, fold_rules,
};
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{
    BranchRule, Clock, Permissions, PullRequestRule, RetryPolicy, Rule, RulesetClient, SecretBytes,
    TokenClient, plane_installation_permissions,
};

const MAIN: &str = "main";
const KEEPER_APP: u64 = 2;
const KEEPER_INSTALLATION: i64 = 4343;
const KEEPER_SECRET: &str = "ghs_K33perSecret0123456789abcdefNeverLogged";
const EXPIRES_AT: &str = "2099-01-15T09:00:00Z";
/// A message GitHub might send with a refusal, which no error may carry.
const GITHUB_MESSAGE: &str = "Upgrade to GitHub Pro or make this repository public";

/// The rules of `branch-rules.json`, in the same shape: a repository ruleset's creation rule,
/// its `pull_request` rule, and an organisation's required signatures.
const BRANCH_RULES: &str = r#"[
  {"type": "creation", "ruleset_source_type": "Repository", "ruleset_source": "acme/widgets",
   "ruleset_id": 42},
  {"type": "pull_request",
   "parameters": {"required_approving_review_count": 1, "dismiss_stale_reviews_on_push": true,
                  "require_code_owner_review": false, "require_last_push_approval": true,
                  "required_review_thread_resolution": true},
   "ruleset_source_type": "Repository", "ruleset_source": "acme/widgets", "ruleset_id": 42},
  {"type": "required_signatures", "ruleset_source_type": "Organization", "ruleset_source": "acme",
   "ruleset_id": 77}
]"#;

fn main_branch() -> BranchName {
    BranchName(MAIN.to_owned())
}

fn rule(rule: Rule, source_type: &str, source: &str, ruleset_id: u64) -> BranchRule {
    BranchRule {
        rule,
        ruleset_id,
        source_type: source_type.to_owned(),
        source: source.to_owned(),
    }
}

fn pull_request(code_owner_review: bool, dismiss_stale: bool) -> Rule {
    Rule::PullRequest(PullRequestRule {
        required_approving_review_count: 1,
        dismiss_stale_reviews_on_push: dismiss_stale,
        require_code_owner_review: code_owner_review,
        require_last_push_approval: false,
        required_review_thread_resolution: false,
    })
}

fn facts(code_owner_review: bool, dismiss_stale_approvals: bool) -> RuleFacts {
    RuleFacts {
        code_owner_review,
        dismiss_stale_approvals,
    }
}

const STATED: StatedRules = StatedRules {
    code_owner_review: true,
    dismiss_stale_approvals: false,
};

#[tokio::test]
async fn a_repository_pull_request_rule_with_code_owners_review_is_read() {
    let repo = FakeOwnership::new(MAIN);
    repo.rules(
        MAIN,
        vec![rule(
            pull_request(true, false),
            "Repository",
            "acme/widgets",
            42,
        )],
    );
    let read = branch_rules(&repo, &main_branch(), None).await;
    assert_eq!(read, BranchRules::Read(facts(true, false)));
    // A read gives the read facts, whatever was stated.
    let read = branch_rules(&repo, &main_branch(), Some(STATED)).await;
    assert_eq!(read, BranchRules::Read(facts(true, false)));
    assert_eq!(repo.calls(), ["branch_rules main", "branch_rules main"]);
}

#[tokio::test]
async fn a_repository_rule_and_an_organisation_rule_combine_with_any_of() {
    let repo = FakeOwnership::new(MAIN);
    repo.rules(
        MAIN,
        vec![
            rule(pull_request(false, true), "Repository", "acme/widgets", 42),
            rule(pull_request(true, false), "Organization", "acme", 77),
        ],
    );
    let read = branch_rules(&repo, &main_branch(), None).await;
    assert_eq!(read, BranchRules::Read(facts(true, true)));
}

#[tokio::test]
async fn rules_without_a_pull_request_rule_are_unreadable_or_stated() {
    let rules = vec![
        rule(Rule::Creation, "Repository", "acme/widgets", 42),
        rule(
            Rule::Other("required_signatures".to_owned()),
            "Organization",
            "acme",
            77,
        ),
    ];
    assert_eq!(fold_rules(&rules), None);
    let repo = FakeOwnership::new(MAIN);
    repo.rules(MAIN, rules);
    let BranchRules::Unreadable(unavailable) = branch_rules(&repo, &main_branch(), None).await
    else {
        panic!("no pull_request rule is unreadable");
    };
    assert_eq!(unavailable.read, "branch_rules");
    assert_eq!(
        branch_rules(&repo, &main_branch(), Some(STATED)).await,
        BranchRules::Stated(facts(true, false))
    );
    // A branch with no rule at all is unreadable too.
    let BranchRules::Unreadable(_) =
        branch_rules(&repo, &BranchName("other".to_owned()), None).await
    else {
        panic!("no rule is unreadable");
    };
}

#[tokio::test]
async fn a_failed_read_is_unreadable_naming_branch_rules_or_stated() {
    let repo = FakeOwnership::new(MAIN);
    repo.rules(
        MAIN,
        vec![rule(
            pull_request(true, true),
            "Repository",
            "acme/widgets",
            42,
        )],
    );
    repo.fail(Some("branch_rules"));
    let BranchRules::Unreadable(unavailable) = branch_rules(&repo, &main_branch(), None).await
    else {
        panic!("a failed read is unreadable");
    };
    assert_eq!(unavailable.read, "branch_rules");
    assert_eq!(
        branch_rules(&repo, &main_branch(), Some(STATED)).await,
        BranchRules::Stated(facts(true, false))
    );
}

#[tokio::test]
async fn an_invalid_branch_name_is_refused_before_any_read() {
    let repo = FakeOwnership::new(MAIN);
    let read = branch_rules(&repo, &BranchName("bad..name".to_owned()), None).await;
    let BranchRules::Unreadable(unavailable) = read else {
        panic!("an invalid name is unreadable");
    };
    assert_eq!(unavailable.read, "branch_rules");
    assert!(repo.calls().is_empty());
}

// ---------------------------------------------------------------------------------------------
// The keeper's read, on a scripted GitHub.

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("branch-rules")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let private = dir.join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out", private.to_str().unwrap(), "2048"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key");
        assert!(status.success(), "openssl genrsa");
        let key = std::fs::read(&private).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        key
    })
}

/// The keeper's token client on the GitHub at `base`, with one attempt and the plane's limit.
fn keeper_tokens(base: &str) -> Arc<TokenClient> {
    Arc::new(
        TokenClient::with_app_key(
            base.to_owned(),
            KEEPER_APP,
            SecretBytes::new(private_key().to_vec()),
            Clock::system(),
            mintswarm_github::Sources::from_records([]),
        )
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        })
        .with_limit(plane_installation_permissions()),
    )
}

/// Scripts the keeper's installation lookup and its metadata-read token's mint.
fn script_keeper(github: &Responder) {
    github.reply(200, format!(r#"{{"id": {KEEPER_INSTALLATION}}}"#));
    github.reply(
        201,
        format!(
            r#"{{"token": "{KEEPER_SECRET}", "expires_at": "{EXPIRES_AT}",
                "repositories": [{{"full_name": "acme/widgets"}}],
                "permissions": {{"metadata": "read"}}}}"#
        ),
    );
}

/// The keeper's reads of `acme/widgets` on `github`.
fn keeper_reads(github: &Responder) -> KeeperOwnershipReads {
    KeeperOwnershipReads::new(&github.base, keeper_tokens(&github.base), "acme/widgets").unwrap()
}

#[tokio::test]
async fn the_keepers_read_folds_the_branch_rules_with_a_metadata_read_token() {
    let github = Responder::start().await;
    script_keeper(&github);
    github.reply(200, BRANCH_RULES);
    let reads = keeper_reads(&github);

    let read = branch_rules(&reads, &main_branch(), None).await;
    assert_eq!(read, BranchRules::Read(facts(false, true)));

    let requests = github.requests();
    let sent: Vec<String> = requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[0], "GET /repos/acme/widgets/installation");
    assert_eq!(
        sent[1],
        format!("POST /app/installations/{KEEPER_INSTALLATION}/access_tokens")
    );
    assert!(
        sent[2].starts_with("GET /repos/acme/widgets/rules/branches/main"),
        "{sent:?}"
    );
    let minted: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        RulesetClient::read_permissions(),
        Permissions::read(["metadata"])
    );
    assert_eq!(
        minted["permissions"],
        serde_json::json!({"metadata": "read"})
    );
    let authorisation = requests[2].header("authorization").unwrap_or_default();
    assert!(
        authorisation.contains(KEEPER_SECRET),
        "the rules read carries the minted token"
    );
}

#[tokio::test]
async fn a_refused_rules_read_is_unavailable_without_githubs_text() {
    for status in [403, 404] {
        let github = Responder::start().await;
        script_keeper(&github);
        github.reply(
            status,
            format!(r#"{{"message": "{GITHUB_MESSAGE}", "status": "{status}"}}"#),
        );
        let reads = keeper_reads(&github);

        let read =
            mintswarm_core::accepted_states::BranchRulesReads::branch_rules(&reads, &main_branch())
                .await;
        let Err(Unavailable { read, error }) = read else {
            panic!("a {status} is unavailable");
        };
        assert_eq!(read, "branch_rules");
        assert!(!error.contains(GITHUB_MESSAGE), "{error}");

        let github = Responder::start().await;
        script_keeper(&github);
        github.reply(
            status,
            format!(r#"{{"message": "{GITHUB_MESSAGE}", "status": "{status}"}}"#),
        );
        let reads = keeper_reads(&github);
        let BranchRules::Unreadable(unavailable) = branch_rules(&reads, &main_branch(), None).await
        else {
            panic!("a {status} is unreadable");
        };
        assert_eq!(unavailable.read, "branch_rules");
        assert!(!unavailable.error.contains(GITHUB_MESSAGE));
    }
}
