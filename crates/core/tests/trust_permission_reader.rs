//! The collaborator permission cache's [`InstallationPermissionReader`] against a scripted local
//! server: it mints metadata read from the tracker's own installation, by its id, a 404 is no
//! access, a 500 and a refused mint are errors, and a tracker without an installation sends
//! nothing.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};

use mintswarm_core::trust_permissions::{
    InstallationPermissionReader, PermissionReadError, TrackerPermissionReader,
};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, MappingName, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Clock, RetryPolicy, SecretBytes, TokenClient};
use serde_json::Value;

/// The App's id.
const APP_ID: u64 = 4242;
/// The App's installation the tracker names.
const INSTALLATION: i64 = 77;
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;
/// The minted token, which no error may show.
const TOKEN: &str = "ghs_trustPermissi0nT0kenV4lue";
/// The tracker's locator.
const LOCATOR: &str = "Acme/Issues";
/// The permission read of `octocat` on the tracker.
const PERMISSION_PATH: &str = "/repos/Acme/Issues/collaborators/octocat/permission";

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("trust-permission-reader")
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

/// A reader on `github`, minting with the test key at [`NOW`].
fn reader(github: &Responder) -> InstallationPermissionReader {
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
    InstallationPermissionReader::new(&github.base, tokens).with_retry(single_attempt())
}

/// The tracker `issues` on [`LOCATOR`], naming `installation`.
fn tracker(installation: Option<i64>) -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new("issues").unwrap(),
        kind: Host::Github,
        locator: LOCATOR.to_owned(),
        field_account: None,
        installation_id: installation.map(InstallationId),
        role: TrackerRole::Tracking,
        mapping: MappingName::new("default").unwrap(),
        target: None,
    }
}

/// Scripts one mint on `github`: the access token, for the tracker's repository.
fn script_mint(github: &Responder) {
    github.reply(
        201,
        format!(
            r#"{{"token": "{TOKEN}", "expires_at": "2027-01-15T09:00:00Z",
                "repositories": [{{"full_name": "{LOCATOR}"}}]}}"#
        ),
    );
}

fn octocat() -> Login {
    Login("octocat".to_owned())
}

#[tokio::test]
async fn the_tracker_installation_mints_metadata_read_by_id() {
    let github = Responder::start().await;
    script_mint(&github);
    github.reply(
        200,
        r#"{"permission": "write", "role_name": "write", "user": {"login": "octocat", "id": 1}}"#,
    );
    let permission = reader(&github)
        .read_permission(&tracker(Some(INSTALLATION)), &octocat())
        .await
        .unwrap();
    assert_eq!(permission, RepoRole::Write);

    let requests = github.requests();
    let sent: Vec<String> = requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        sent,
        [
            format!("POST /app/installations/{INSTALLATION}/access_tokens"),
            format!("GET {PERMISSION_PATH}"),
        ]
    );
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body.get("permissions"),
        Some(&serde_json::json!({"metadata": "read"})),
        "{body}"
    );
    assert_eq!(
        body.get("repositories"),
        Some(&serde_json::json!(["Issues"])),
        "{body}"
    );
    assert_eq!(
        requests[1].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_404_is_no_access() {
    let github = Responder::start().await;
    script_mint(&github);
    github.reply(404, mintswarm_github::test_fixtures::reads::PERMISSION_NONE);
    let permission = reader(&github)
        .read_permission(&tracker(Some(INSTALLATION)), &octocat())
        .await
        .unwrap();
    assert_eq!(permission, RepoRole::NoAccess);
}

#[tokio::test]
async fn a_500_is_a_read_error() {
    let github = Responder::start().await;
    script_mint(&github);
    github.reply(500, r#"{"message": "Server Error"}"#);
    let reader = reader(&github);
    let error = reader
        .read_permission(&tracker(Some(INSTALLATION)), &octocat())
        .await
        .expect_err("a 500 is no permission");
    assert!(matches!(error, PermissionReadError::Read(_)), "{error:?}");
    assert!(!format!("{error:?}").contains(TOKEN));
    assert!(!format!("{error}").contains(TOKEN));
    assert!(!format!("{reader:?}").contains(TOKEN));
}

#[tokio::test]
async fn a_tracker_without_an_installation_sends_nothing() {
    let github = Responder::start().await;
    let error = reader(&github)
        .read_permission(&tracker(None), &octocat())
        .await
        .expect_err("no installation");
    assert!(
        matches!(error, PermissionReadError::NoInstallation),
        "{error:?}"
    );
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn a_refused_mint_is_a_token_error() {
    let github = Responder::start().await;
    github.reply(404, r#"{"message": "Not Found"}"#);
    let error = reader(&github)
        .read_permission(&tracker(Some(INSTALLATION)), &octocat())
        .await
        .expect_err("a refused mint");
    assert!(matches!(error, PermissionReadError::Token(_)), "{error:?}");
    assert_eq!(github.requests().len(), 1);
}
