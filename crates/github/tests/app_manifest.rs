//! The manifest flow's GitHub calls against a scripted local server standing in for GitHub's API,
//! answering with the fixtures under `fixtures/app-manifests/`: the conversion's answers parsed
//! with their permissions and events, one request per call with no retry on a 404, a 422 or a
//! dropped connection, a malformed code refused before any request, a transport failure, the
//! public App read, the App's own read under a JWT its client id issues, and the webhook secret
//! write; and no code, key, JWT or secret in any `Debug`, error text or source chain.
#![cfg(test)]

mod support;

use std::error::Error as _;

use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use mintswarm_github::test_fixtures::app_manifests::{
    APP_200, APP_401, APPS_SLUG_200, APPS_SLUG_404, CONVERSION, CONVERSION_201_DIFFERS,
    CONVERSION_404, CONVERSION_422, CONVERSION_NO_WEBHOOK_SECRET, HOOK_CONFIG_200,
};
use mintswarm_github::{
    APP_ENDPOINT, AppCallError, CONVERSION_ENDPOINT, ConversionError, ConvertedApp,
    HOOK_CONFIG_ENDPOINT, ManifestCode, PublicApp, SecretBytes, authenticated_app,
    convert_manifest, public_app, set_webhook_secret,
};
use serde::Deserialize;
use support::Responder;
use tokio::net::TcpListener;

const CODE: &str = "fixture-manifest-code-5e6f";
const PEM: &str = "placeholder pem text for tests, not a private key: fixture-pem-7c1d";
const CLIENT_SECRET: &str = "fixture-client-s3cret-0a1b2c3d4e5f";
const WEBHOOK_SECRET: &str = "fixture-webhook-s3cret-9f8e7d6c";

fn code() -> ManifestCode {
    ManifestCode::new(CODE).expect("a plain code")
}

/// Every text an error shows: its `Display`, its `Debug` and each source's.
fn error_texts(error: &ConversionError) -> String {
    let mut text = format!("{error} {error:?}");
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(&format!(" {inner} {inner:?}"));
        source = inner.source();
    }
    text
}

fn assert_no_secret(text: &str) {
    for secret in [CODE, PEM, CLIENT_SECRET, WEBHOOK_SECRET] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[tokio::test]
async fn the_conversion_gives_the_app_and_its_secrets() {
    let github = Responder::start().await;
    github.reply(201, CONVERSION);
    let app = convert_manifest(&github.base, &code())
        .await
        .expect("the conversion succeeds");
    assert_eq!(app.id, 1_424_242);
    assert_eq!(app.slug, "mintswarm-acme");
    assert_eq!(app.client_id, "Iv23liFixtureClient");
    assert_eq!(app.owner.login, "acme");
    assert_eq!(app.owner.kind, "Organization");
    assert_eq!(app.pem.expose(), PEM.as_bytes());
    assert_eq!(app.client_secret.expose(), CLIENT_SECRET.as_bytes());
    assert_eq!(
        app.webhook_secret.as_ref().map(|s| s.expose().to_vec()),
        Some(WEBHOOK_SECRET.as_bytes().to_vec())
    );
    let requests = github.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(
        requests[0].path,
        format!("/app-manifests/{CODE}/conversions")
    );
    assert_eq!(requests[0].header("authorization"), None);
    assert_no_secret(&format!("{app:?}"));
}

#[tokio::test]
async fn a_null_webhook_secret_is_none() {
    let github = Responder::start().await;
    github.reply(201, CONVERSION_NO_WEBHOOK_SECRET);
    let app: ConvertedApp = convert_manifest(&github.base, &code())
        .await
        .expect("the conversion succeeds");
    assert!(app.webhook_secret.is_none());
    assert_eq!(app.client_secret.expose(), CLIENT_SECRET.as_bytes());
}

#[tokio::test]
async fn grants_of_another_shape_keep_the_converted_app() {
    let mut body: serde_json::Value = serde_json::from_str(CONVERSION).expect("the fixture");
    body["permissions"] = serde_json::json!("all");
    body["events"] = serde_json::json!({ "push": true });
    let github = Responder::start().await;
    github.reply(201, body.to_string());
    let app = convert_manifest(&github.base, &code())
        .await
        .expect("the conversion succeeds, the code being spent");
    assert!(app.grants.is_none());
    assert_eq!(app.client_secret.expose(), CLIENT_SECRET.as_bytes());
}

#[tokio::test]
async fn the_conversion_gives_the_permissions_and_events_github_created() {
    let github = Responder::start().await;
    github.reply(201, CONVERSION);
    let app = convert_manifest(&github.base, &code())
        .await
        .expect("the conversion succeeds");
    let grants = app.grants.expect("the grants read");
    assert_eq!(grants.permissions.len(), 11);
    assert_eq!(
        grants
            .permissions
            .get("organization_projects")
            .map(String::as_str),
        Some("write")
    );
    assert_eq!(grants.events.len(), 8);
    assert!(
        grants
            .events
            .iter()
            .any(|event| event == "projects_v2_item")
    );

    let github = Responder::start().await;
    github.reply(201, CONVERSION_201_DIFFERS);
    let app = convert_manifest(&github.base, &code())
        .await
        .expect("the conversion succeeds");
    let grants = app.grants.clone().expect("the grants read");
    assert_eq!(grants.permissions.len(), 5);
    assert!(!grants.permissions.contains_key("pull_requests"));
    assert!(
        !grants
            .events
            .iter()
            .any(|event| event == "projects_v2_item")
    );
    assert_no_secret(&format!("{app:?}"));
}

#[tokio::test]
async fn a_documented_refusal_is_not_retried() {
    for (status, body) in [(404, CONVERSION_404), (422, CONVERSION_422)] {
        let github = Responder::start().await;
        github.reply(status, body);
        github.reply(201, CONVERSION);
        let error = convert_manifest(&github.base, &code())
            .await
            .expect_err("the conversion is refused");
        assert!(
            matches!(error, ConversionError::Refused { status: s } if s == status),
            "{error:?}"
        );
        assert_eq!(github.requests().len(), 1);
        let text = error_texts(&error);
        assert!(!text.contains("Not Found"), "{text}");
        assert!(!text.contains("Validation Failed"), "{text}");
        assert_no_secret(&text);
    }
}

#[tokio::test]
async fn a_dropped_connection_is_a_transport_failure_sent_once() {
    let github = Responder::start().await;
    github.drop_connection();
    github.reply(201, CONVERSION);
    let error = convert_manifest(&github.base, &code())
        .await
        .expect_err("the connection drops");
    assert!(matches!(error, ConversionError::Transport), "{error:?}");
    assert_eq!(github.requests().len(), 1);
}

#[tokio::test]
async fn a_refusal_is_not_retried() {
    for status in [404, 422] {
        let github = Responder::start().await;
        github.reply(
            status,
            r#"{"message":"Not Found fixture-manifest-code-5e6f"}"#,
        );
        github.reply(201, CONVERSION);
        let error = convert_manifest(&github.base, &code())
            .await
            .expect_err("the conversion is refused");
        assert!(
            matches!(error, ConversionError::Refused { status: s } if s == status),
            "{error:?}"
        );
        assert_eq!(github.requests().len(), 1);
        let text = error_texts(&error);
        assert!(text.contains(CONVERSION_ENDPOINT), "{text}");
        assert!(!text.contains("Not Found"), "{text}");
        assert_no_secret(&text);
    }
}

#[tokio::test]
async fn a_malformed_answer_is_refused() {
    let github = Responder::start().await;
    github.reply(201, r#"{"id": 1, "slug": "x"}"#);
    let error = convert_manifest(&github.base, &code())
        .await
        .expect_err("the answer is malformed");
    assert!(matches!(error, ConversionError::Malformed), "{error:?}");
}

#[test]
fn a_malformed_code_is_refused_before_any_request() {
    for bad in ["a/b", "", "code with spaces", "x?y=1"] {
        assert!(ManifestCode::new(bad).is_none(), "{bad}");
    }
    let refusal = ConversionError::InvalidCode;
    assert!(!refusal.to_string().contains("a/b"));
}

#[tokio::test]
async fn a_closed_port_is_a_transport_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let base = format!("http://{}", listener.local_addr().expect("an address"));
    drop(listener);
    let error = convert_manifest(&base, &code())
        .await
        .expect_err("nothing listens");
    assert!(matches!(error, ConversionError::Transport), "{error:?}");
    let text = error_texts(&error);
    assert!(error.source().is_none(), "{text}");
    assert_no_secret(&text);
    assert!(!text.contains("127.0.0.1"), "{text}");
}

#[test]
fn nothing_secret_is_in_debug() {
    assert_no_secret(&format!("{:?}", code()));
}

#[tokio::test]
async fn the_public_app_read_tells_a_taken_slug_from_a_free_one() {
    for (status, body, expected) in [
        (200, APPS_SLUG_200, PublicApp::Taken),
        (404, APPS_SLUG_404, PublicApp::FreeOrPrivate),
        (
            500,
            r#"{"message":"Server Error"}"#,
            PublicApp::Unchecked { status: Some(500) },
        ),
    ] {
        let github = Responder::start().await;
        github.reply(status, body);
        github.reply(200, APPS_SLUG_200);
        assert_eq!(public_app(&github.base, "mintswarm-acme").await, expected);
        let requests = github.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/apps/mintswarm-acme");
        assert_eq!(requests[0].header("authorization"), None);
    }
    let github = Responder::start().await;
    github.drop_connection();
    assert_eq!(
        public_app(&github.base, "mintswarm-acme").await,
        PublicApp::Unchecked { status: None }
    );
    assert_eq!(github.requests().len(), 1);
    let github = Responder::start().await;
    assert_eq!(
        public_app(&github.base, "a/b").await,
        PublicApp::Unchecked { status: None }
    );
    assert!(github.requests().is_empty());
}

const APP_CLIENT_ID: &str = "Iv23liFixtureClient";

#[derive(Deserialize)]
struct Claims {
    iss: String,
}

fn key() -> SecretBytes {
    SecretBytes::new(support::key_pair().private_pem.clone())
}

/// The JWT of `authorization`, checked to be signed by the test key and issued by the client id.
fn assert_client_jwt(authorization: Option<&str>) -> String {
    let jwt = authorization
        .and_then(|value| value.strip_prefix("Bearer "))
        .expect("a bearer JWT");
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[APP_CLIENT_ID]);
    let decoding = DecodingKey::from_rsa_pem(&support::key_pair().public_pem).expect("a key");
    let claims = jsonwebtoken::decode::<Claims>(jwt, &decoding, &validation)
        .expect("the JWT verifies")
        .claims;
    assert_eq!(claims.iss, APP_CLIENT_ID);
    jwt.to_owned()
}

fn app_error_texts(error: &AppCallError) -> String {
    let mut text = format!("{error} {error:?}");
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(&format!(" {inner} {inner:?}"));
        source = inner.source();
    }
    text
}

#[tokio::test]
async fn the_app_read_under_its_jwt_gives_its_record() {
    let github = Responder::start().await;
    github.reply(200, APP_200);
    let app = authenticated_app(&github.base, APP_CLIENT_ID, &key())
        .await
        .expect("the App reads");
    assert_eq!(app.id, 1_424_242);
    assert_eq!(app.slug, "mintswarm-acme");
    assert_eq!(app.client_id, APP_CLIENT_ID);
    assert_eq!(app.owner.login, "acme");
    assert_eq!(app.permissions.len(), 11);
    assert_eq!(app.events.len(), 8);
    let requests = github.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", "/app")
    );
    assert_client_jwt(requests[0].header("authorization"));
}

#[tokio::test]
async fn a_refused_app_read_names_the_status_only_and_is_not_retried() {
    let github = Responder::start().await;
    github.reply(401, APP_401);
    github.reply(200, APP_200);
    let error = authenticated_app(&github.base, APP_CLIENT_ID, &key())
        .await
        .expect_err("the JWT is refused");
    assert!(
        matches!(
            error,
            AppCallError::Refused {
                endpoint: APP_ENDPOINT,
                status: 401
            }
        ),
        "{error:?}"
    );
    let requests = github.requests();
    assert_eq!(requests.len(), 1);
    let jwt = assert_client_jwt(requests[0].header("authorization"));
    let text = app_error_texts(&error);
    assert!(!text.contains("could not be decoded"), "{text}");
    assert!(!text.contains(&jwt), "{text}");
    assert!(!text.contains("PRIVATE KEY"), "{text}");

    let github = Responder::start().await;
    github.drop_connection();
    github.reply(200, APP_200);
    let error = authenticated_app(&github.base, APP_CLIENT_ID, &key())
        .await
        .expect_err("the connection drops");
    assert!(
        matches!(
            error,
            AppCallError::Transport {
                endpoint: APP_ENDPOINT
            }
        ),
        "{error:?}"
    );
    assert_eq!(github.requests().len(), 1);

    let github = Responder::start().await;
    github.reply(200, r#"{"id": 1}"#);
    let error = authenticated_app(&github.base, APP_CLIENT_ID, &key())
        .await
        .expect_err("the answer is malformed");
    assert!(matches!(error, AppCallError::Malformed { .. }), "{error:?}");
}

#[tokio::test]
async fn a_key_that_is_not_one_sends_nothing() {
    let github = Responder::start().await;
    let bad =
        SecretBytes::new(b"-----BEGIN PRIVATE KEY-----\nnot a key fixture-pem-7c1d\n".to_vec());
    let error = authenticated_app(&github.base, APP_CLIENT_ID, &bad)
        .await
        .expect_err("the key cannot sign");
    assert!(matches!(error, AppCallError::Key), "{error:?}");
    let error = set_webhook_secret(
        &github.base,
        APP_CLIENT_ID,
        &bad,
        &SecretBytes::new(WEBHOOK_SECRET.as_bytes().to_vec()),
    )
    .await
    .expect_err("the key cannot sign");
    assert!(matches!(error, AppCallError::Key), "{error:?}");
    assert!(github.requests().is_empty());
    assert_no_secret(&app_error_texts(&error));
}

#[tokio::test]
async fn the_webhook_secret_write_sends_only_the_secret_once() {
    let github = Responder::start().await;
    github.reply(200, HOOK_CONFIG_200);
    let secret = SecretBytes::new(WEBHOOK_SECRET.as_bytes().to_vec());
    set_webhook_secret(&github.base, APP_CLIENT_ID, &key(), &secret)
        .await
        .expect("the secret is set");
    let requests = github.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("PATCH", "/app/hook/config")
    );
    assert_client_jwt(requests[0].header("authorization"));
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).expect("a JSON body");
    assert_eq!(body, serde_json::json!({ "secret": WEBHOOK_SECRET }));

    for status in [401, 404, 422] {
        let github = Responder::start().await;
        github.reply(status, APP_401);
        github.reply(200, HOOK_CONFIG_200);
        let error = set_webhook_secret(&github.base, APP_CLIENT_ID, &key(), &secret)
            .await
            .expect_err("the write is refused");
        assert!(
            matches!(
                error,
                AppCallError::Refused { endpoint: HOOK_CONFIG_ENDPOINT, status: s } if s == status
            ),
            "{error:?}"
        );
        assert_eq!(github.requests().len(), 1);
        assert_no_secret(&app_error_texts(&error));
    }
}
