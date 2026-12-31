//! The RepoRole cache's [`KeeperRoleReader`] against a scripted local server: the keeper's
//! token asks for metadata read only, each permission reply maps to its role, a 404 is no
//! access, and a 403 is an error, never a role.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};

use mintswarm_core::auth_service::repo_roles::{KeeperRoleReader, RoleReadError, RoleReader};
use mintswarm_domain::ids::GitHubUserId;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Clock, RetryPolicy, SecretBytes, TokenClient};
use serde_json::Value;

/// The keeper App's id.
const APP_ID: u64 = 4242;
/// The keeper App's installation on `acme/widgets`.
const INSTALLATION: u64 = 77;
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;
/// The minted token, which no error may show.
const TOKEN: &str = "ghs_r0leR34dT0kenV4lue";
/// The permission read of `octocat` on `acme/widgets`, in the case the settings name it.
const PERMISSION_PATH: &str = "/repos/Acme/Widgets/collaborators/octocat/permission";

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("repo-role-reader")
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

/// A reader of `acme/widgets` on `github`, minting with the keeper's test key at [`NOW`].
fn reader(github: &Responder) -> KeeperRoleReader {
    let tokens = Arc::new(
        TokenClient::with_app_key(
            github.base.clone(),
            APP_ID,
            SecretBytes::new(private_key().to_vec()),
            Clock::from_fn(|| NOW),
            mintswarm_github::Sources::from_records([]),
        )
        .unwrap()
        .with_retry(single_attempt()),
    );
    KeeperRoleReader::new(&github.base, tokens, ["Acme/Widgets".to_owned()])
        .unwrap()
        .with_retry(single_attempt())
}

/// Scripts one mint on `github`: the installation lookup, then the access token.
fn script_mint(github: &Responder) {
    github.reply(200, format!(r#"{{"id": {INSTALLATION}}}"#));
    github.reply(
        201,
        format!(r#"{{"token": "{TOKEN}", "expires_at": "2027-01-15T09:00:00Z"}}"#),
    );
}

/// The GitHub numeric user id of `octocat`.
const OCTOCAT_ID: i64 = 583_231;

/// A permission reply with `permission` and `role_name` about the user `id`.
fn permission_of(permission: &str, role_name: &str, id: i64) -> String {
    format!(
        r#"{{"permission": "{permission}", "role_name": "{role_name}", "user": {{"login": "octocat", "id": {id}}}}}"#
    )
}

/// A permission reply with `permission` and `role_name` about `octocat`.
fn permission(permission: &str, role_name: &str) -> String {
    permission_of(permission, role_name, OCTOCAT_ID)
}

fn octocat() -> Login {
    Login("octocat".to_owned())
}

fn octocat_id() -> GitHubUserId {
    GitHubUserId(OCTOCAT_ID)
}

#[tokio::test]
async fn the_keepers_token_asks_only_for_metadata_read() {
    let github = Responder::start().await;
    script_mint(&github);
    github.reply(200, permission("write", "write"));
    let reader = reader(&github);
    assert_eq!(reader.served(), vec!["acme/widgets".to_owned()]);
    let role = reader
        .read_role("acme/widgets", &octocat(), &octocat_id())
        .await
        .unwrap();
    assert_eq!(role, RepoRole::Write);

    let requests = github.requests();
    let sent: Vec<String> = requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        sent,
        [
            "GET /repos/Acme/Widgets/installation".to_owned(),
            format!("POST /app/installations/{INSTALLATION}/access_tokens"),
            format!("GET {PERMISSION_PATH}"),
        ]
    );
    let body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        body.get("permissions"),
        Some(&serde_json::json!({"metadata": "read"})),
        "{body}"
    );
    assert_eq!(
        requests[2].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn permission_replies_map_to_their_roles_and_a_404_to_no_access() {
    let github = Responder::start().await;
    script_mint(&github);
    github.reply(200, permission("write", "write"));
    github.reply(200, permission("write", "triage"));
    github.reply(200, permission("read", "read"));
    github.reply(200, permission("none", ""));
    github.reply(404, mintswarm_github::test_fixtures::reads::PERMISSION_NONE);
    let reader = reader(&github);
    for expected in [
        RepoRole::Write,
        RepoRole::Triage,
        RepoRole::Read,
        RepoRole::NoAccess,
        RepoRole::NoAccess,
    ] {
        let role = reader
            .read_role("ACME/widgets", &octocat(), &octocat_id())
            .await
            .unwrap();
        assert_eq!(role, expected);
    }
}

#[tokio::test]
async fn a_login_that_names_another_user_now_gives_no_access() {
    let github = Responder::start().await;
    script_mint(&github);
    // The old login now belongs to another account, which can write.
    github.reply(200, permission_of("write", "write", 9_000_001));
    // A reply that names no user id is not taken as the session's user either.
    github.reply(
        200,
        r#"{"permission": "admin", "role_name": "admin", "user": {"login": "octocat"}}"#,
    );
    github.reply(200, permission("write", "write"));
    let reader = reader(&github);
    for expected in [RepoRole::NoAccess, RepoRole::NoAccess, RepoRole::Write] {
        let role = reader
            .read_role("acme/widgets", &octocat(), &octocat_id())
            .await
            .unwrap();
        assert_eq!(role, expected);
    }
}

#[tokio::test]
async fn a_403_is_an_error_and_shows_no_token() {
    let github = Responder::start().await;
    script_mint(&github);
    github.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let reader = reader(&github);
    let error = reader
        .read_role("acme/widgets", &octocat(), &octocat_id())
        .await
        .expect_err("a 403 is no role");
    assert!(matches!(error, RoleReadError::Read(_)), "{error:?}");
    assert!(!format!("{error:?}").contains(TOKEN));
    assert!(!format!("{reader:?}").contains(TOKEN));
}

#[tokio::test]
async fn a_repository_not_served_is_refused_before_any_request() {
    let github = Responder::start().await;
    let reader = reader(&github);
    let error = reader
        .read_role("acme/gadgets", &octocat(), &octocat_id())
        .await
        .expect_err("not served");
    assert!(matches!(error, RoleReadError::NotServed), "{error:?}");
    assert!(github.requests().is_empty());
}
