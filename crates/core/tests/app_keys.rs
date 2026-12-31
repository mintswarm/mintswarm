//! The token client [`app_token_client`] builds from an App's SecretStore entry, against a
//! scripted local server: it mints as the App id `apps.<role>.id`, sends nothing when built,
//! refuses bytes that do not sign an App JWT without showing them, and [`bot_login`] is the
//! slug and `[bot]`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_config::AppSettings;
use mintswarm_core::app_keys::{AppKeyError, app_token_client, bot_login};
use mintswarm_core::ext::{SecretEntry, SecretVersion};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Clock, Permissions, SecretBytes};
use serde_json::Value;
use uuid::Uuid;

/// The bee App's id, which its JWTs must be issued by.
const APP_ID: u64 = 8181;
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;
/// A value that is not a key, which no error may show.
const MARKER: &[u8] = b"not-a-pem-key-marker-0123456789";

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("app-keys")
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

/// The bee's `apps` entry, naming `bee-private-key`.
fn bee() -> AppSettings {
    AppSettings {
        slug: "acme-bee".to_owned(),
        id: APP_ID,
        private_key: Some(SecretRef("bee-private-key".to_owned())),
        client_secret: None,
        client_id: None,
        webhook_secret: None,
    }
}

fn entry(value: &[u8]) -> SecretEntry {
    SecretEntry {
        version: SecretVersion(Uuid::now_v7()),
        value: SecretBytes::new(value.to_vec()),
    }
}

/// The claims of the JWT a `Bearer` header `authorization` carries.
fn claims(authorization: &str) -> Value {
    let jwt = authorization
        .strip_prefix("Bearer ")
        .expect("a bearer header");
    let payload = jwt.split('.').nth(1).expect("a JWT payload");
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).expect("base64url"))
        .expect("JSON claims")
}

#[tokio::test]
async fn the_client_mints_as_the_app_id_and_sends_nothing_when_built() {
    let github = Responder::start().await;
    let client = app_token_client(
        &github.base,
        AppRole::Bee,
        &bee(),
        &entry(private_key()),
        Clock::from_fn(|| NOW),
        mintswarm_github::Sources::from_records([]),
    )
    .unwrap();
    assert!(github.requests().is_empty());

    github.reply(200, r#"{"id": 77}"#);
    github.reply(
        201,
        r#"{"token": "ghs_AppK3ysT0kenV4lue", "expires_at": "2027-01-15T09:00:00Z"}"#,
    );
    let token = client
        .token("acme", "widgets", &Permissions::read(["contents"]))
        .await
        .unwrap();
    assert_eq!(token.expose(), "ghs_AppK3ysT0kenV4lue");
    let requests = github.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/app/installations/77/access_tokens");
    let claims = claims(requests[1].header("authorization").expect("a bearer"));
    assert_eq!(claims["iss"], Value::from(APP_ID.to_string()));
    assert_eq!(claims["iat"], Value::from(NOW - 60));
}

#[test]
fn bytes_that_do_not_sign_are_refused_naming_the_entry_and_not_shown() {
    let error = app_token_client(
        "http://127.0.0.1:9",
        AppRole::Bee,
        &bee(),
        &entry(MARKER),
        Clock::from_fn(|| NOW),
        mintswarm_github::Sources::from_records([]),
    )
    .expect_err("refused");
    assert!(
        matches!(&error, AppKeyError::KeyCheck { role: AppRole::Bee, entry, .. } if entry.0 == "bee-private-key"),
        "{error:?}"
    );
    let shown = format!("{error} {error:?}");
    assert!(shown.contains("bee-private-key"), "{shown}");
    assert!(shown.contains("apps.bee"), "{shown}");
    assert!(
        !shown.contains(std::str::from_utf8(MARKER).unwrap()),
        "{shown}"
    );
}

#[test]
fn the_bot_login_is_the_slug_and_bot() {
    assert_eq!(bot_login(&bee()).0, "acme-bee[bot]");
}
