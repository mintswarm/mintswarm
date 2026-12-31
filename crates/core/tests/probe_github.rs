//! The project probe's GitHub host against a scripted local server: the installation read as an
//! App, none on a 404 and the id and permissions on a 200, the credentialed head and role reads
//! minted for the credential's installation and repository, a 403 read as inaccessible, and a
//! rate limit on a role read or the installation read classed as one, and a keeper client carrying
//! a source that reads its issues but refuses its issue types unsent. Only variants, classes and
//! requests are checked.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_core::pins::github::GitHubPinHost;
use mintswarm_core::pins::{HostedRepo, PinError};
use mintswarm_core::probe::github::GitHubProbeHost;
use mintswarm_core::probe::{Credential, ProjectProbeHost};
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::{InstallationId, RevId};
use mintswarm_domain::project::AppRole;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{
    Clock, IssuesReadable, RetryPolicy, SecretBytes, SourceRepository, Sources, TokenClient,
};
use serde_json::{Value, json};

/// The keeper App's id.
const APP_ID: u64 = 4242;
/// The keeper's installation the credentials name.
const INSTALLATION: i64 = 7;
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;
/// The minted token.
const TOKEN: &str = "ghs_pr0beT0kenV4lue";
/// A head commit.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("probe-github")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).expect("the key directory is created");
        let path = dir.join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&path)
            .arg("2048")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key, and is missing");
        assert!(status.success(), "openssl genrsa failed");
        let key = std::fs::read(&path).expect("the private key reads");
        let _ = std::fs::remove_dir_all(&dir);
        key
    })
}

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

/// The keeper's token client on `github`, carrying `sources`, one attempt per request.
fn keeper_client(github: &Responder, sources: Sources) -> Arc<TokenClient> {
    Arc::new(
        TokenClient::with_app_key(
            github.base.clone(),
            APP_ID,
            SecretBytes::new(private_key().to_vec()),
            Clock::from_fn(|| NOW),
            sources,
        )
        .unwrap()
        .with_retry(single_attempt()),
    )
}

/// The probe host on `github`, its pin host minting as the keeper, holding the keeper's key,
/// whose client names no source.
fn host(github: &Responder) -> GitHubProbeHost<TokenClient> {
    host_with(github, Sources::from_records([]))
}

/// [`host`], with the keeper's client carrying `sources`.
fn host_with(github: &Responder, sources: Sources) -> GitHubProbeHost<TokenClient> {
    let keeper = keeper_client(github, sources);
    let pins = GitHubPinHost::new(
        &github.base,
        Arc::clone(&keeper),
        Login("mintswarm-dev-keeper[bot]".to_owned()),
    );
    GitHubProbeHost::new(pins, vec![(AppRole::Keeper, keeper)])
}

fn repo(repository: &str) -> HostedRepo {
    HostedRepo {
        host: Host::Github,
        repository: repository.to_owned(),
    }
}

/// The keeper's credential for [`INSTALLATION`], minted for `repository`.
fn credential(repository: &str) -> Credential {
    Credential {
        app: AppRole::Keeper,
        installation: InstallationId(INSTALLATION),
        repository: repo(repository),
    }
}

/// Scripts the token mint for `repository` (`owner/name`).
fn script_mint(github: &Responder, repository: &str) {
    github.reply(
        201,
        json!({
            "token": TOKEN,
            "expires_at": "2027-01-15T09:00:00Z",
            "repositories": [{ "full_name": repository }],
        })
        .to_string(),
    );
}

/// The method and path of every request `github` received.
fn sent(github: &Responder) -> Vec<String> {
    github
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

/// Scripts a 429 whose rate-limit reset lies beyond any call's time, so no read waits it out.
fn script_rate_limit(github: &Responder) {
    let reset = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    github.reply_with(
        429,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", &reset.to_string()),
        ],
        r#"{"message": "API rate limit exceeded"}"#,
    );
}

/// The class a read error gets.
fn class_of(error: RepoReadError) -> &'static str {
    PinError::Head {
        location: None,
        repository: "acme/widgets".to_owned(),
        branch: BranchName("main".to_owned()),
        error,
    }
    .class()
}

#[tokio::test]
async fn an_installation_read_that_answers_404_is_none() {
    let github = Responder::start().await;
    github.reply(404, r#"{"message": "Not Found"}"#);
    let installation = host(&github)
        .installation(AppRole::Keeper, &repo("acme/widgets"))
        .await
        .unwrap();
    assert_eq!(installation, None);
    assert_eq!(sent(&github), ["GET /repos/acme/widgets/installation"]);
}

#[tokio::test]
async fn an_installation_read_that_answers_200_gives_the_id_and_permissions() {
    let github = Responder::start().await;
    github.reply(
        200,
        json!({ "id": INSTALLATION, "permissions": { "issues": "write", "metadata": "read" } })
            .to_string(),
    );
    let installation = host(&github)
        .installation(AppRole::Keeper, &repo("acme/widgets"))
        .await
        .unwrap()
        .expect("an installation");
    assert_eq!(installation.id, InstallationId(INSTALLATION));
    assert_eq!(installation.level("issues"), Some("write"));
    assert_eq!(installation.level("metadata"), Some("read"));
}

#[tokio::test]
async fn an_installation_read_rate_limited_is_rate_limited() {
    let github = Responder::start().await;
    script_rate_limit(&github);
    let error = host(&github)
        .installation(AppRole::Keeper, &repo("acme/widgets"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, RepoReadError::RateLimited { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_app_whose_key_is_not_held_reads_nothing() {
    let github = Responder::start().await;
    let host = host(&github);
    assert_eq!(host.held_apps(), [AppRole::Keeper]);
    let error = host
        .installation(AppRole::Bee, &repo("acme/widgets"))
        .await
        .unwrap_err();
    assert_eq!(error, RepoReadError::Inaccessible);
    assert_eq!(sent(&github), Vec::<String>::new());
}

#[tokio::test]
async fn branch_head_with_mints_for_the_credentials_installation_and_repository() {
    let github = Responder::start().await;
    script_mint(&github, "acme/widgets");
    github.reply(
        200,
        json!({ "name": "mintswarm-settings", "commit": { "sha": HEAD } }).to_string(),
    );
    let head = host(&github)
        .branch_head_with(
            &repo("acme/widgets"),
            &BranchName("mintswarm-settings".to_owned()),
            &credential("acme/widgets"),
        )
        .await
        .unwrap();
    assert_eq!(head, RevId(HEAD.to_owned()));
    assert_eq!(
        sent(&github),
        [
            format!("POST /app/installations/{INSTALLATION}/access_tokens"),
            "GET /repos/acme/widgets/branches/mintswarm-settings".to_owned(),
        ]
    );
    let requests = github.requests();
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body.get("repositories"),
        Some(&json!(["widgets"])),
        "{body}"
    );
    assert_eq!(
        requests[1].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_role_read_mints_for_the_credentials_installation_and_repository() {
    let github = Responder::start().await;
    script_mint(&github, "acme/target");
    github.reply(200, "[]");
    let readable = host(&github)
        .issues_readable(&repo("other/public"), &credential("acme/target"))
        .await
        .unwrap();
    assert_eq!(readable, IssuesReadable::Readable);
    assert_eq!(
        sent(&github),
        [
            format!("POST /app/installations/{INSTALLATION}/access_tokens"),
            "GET /repos/other/public/issues?state=all&per_page=1".to_owned(),
        ]
    );
    let requests = github.requests();
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body.get("repositories"), Some(&json!(["target"])), "{body}");
    assert_eq!(
        body.get("permissions"),
        Some(&json!({ "issues": "read", "metadata": "read" })),
        "{body}"
    );
}

#[tokio::test]
async fn a_403_on_the_repository_read_is_inaccessible() {
    let github = Responder::start().await;
    script_mint(&github, "acme/widgets");
    github.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let error = host(&github)
        .repository_facts(&repo("acme/widgets"), &credential("acme/widgets"))
        .await
        .unwrap_err();
    assert_eq!(error, RepoReadError::Inaccessible);
}

#[tokio::test]
async fn a_rate_limited_repository_read_is_rate_limited() {
    let github = Responder::start().await;
    script_mint(&github, "acme/widgets");
    script_rate_limit(&github);
    let error = host(&github)
        .repository_facts(&repo("acme/widgets"), &credential("acme/widgets"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, RepoReadError::RateLimited { .. }),
        "{error:?}"
    );
    assert_eq!(class_of(error), "read_rate_limited");
}

#[tokio::test]
async fn a_head_read_whose_mint_fails_is_no_missing_branch() {
    let github = Responder::start().await;
    github.reply(
        422,
        r#"{"message": "The permissions requested are not granted to this installation."}"#,
    );
    let error = host(&github)
        .branch_head_with(
            &repo("acme/widgets"),
            &BranchName("mintswarm-settings".to_owned()),
            &credential("acme/widgets"),
        )
        .await
        .unwrap_err();
    assert_ne!(error, RepoReadError::Inaccessible);
    assert_eq!(class_of(error), "read_unexpected");
    assert_eq!(
        sent(&github),
        [format!(
            "POST /app/installations/{INSTALLATION}/access_tokens"
        )]
    );
}

#[tokio::test]
async fn the_repository_read_asks_for_metadata_only() {
    let github = Responder::start().await;
    script_mint(&github, "acme/widgets");
    github.reply(200, json!({ "has_issues": true }).to_string());
    let facts = host(&github)
        .repository_facts(&repo("acme/widgets"), &credential("acme/widgets"))
        .await
        .unwrap();
    assert!(facts.has_issues);
    let requests = github.requests();
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body.get("permissions"),
        Some(&json!({ "metadata": "read" })),
        "{body}"
    );
}

#[tokio::test]
async fn a_keeper_carrying_a_source_reads_its_issues_but_refuses_its_issue_types_unsent() {
    let github = Responder::start().await;
    let sources = Sources::from_records([SourceRepository {
        repository: "up/source".to_owned(),
        also_code: false,
    }]);
    let host = host_with(&github, sources);
    let error = host
        .issue_types(&repo("up/source"), &credential("up/source"))
        .await
        .unwrap_err();
    assert_eq!(class_of(error), "read_unexpected");
    assert_eq!(sent(&github), Vec::<String>::new());
    script_mint(&github, "up/source");
    github.reply(200, "[]");
    let readable = host
        .issues_readable(&repo("up/source"), &credential("up/source"))
        .await
        .unwrap();
    assert_eq!(readable, IssuesReadable::Readable);
}
