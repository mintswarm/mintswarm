//! The manifest conversion client against a scripted local server standing in for GitHub's API:
//! both fixtures parsed, one request per call with no retry on a refusal, a malformed code
//! refused before any request, a transport failure, and no code or secret in any `Debug`, error
//! text or source chain.
#![cfg(test)]

mod support;

use std::error::Error as _;

use mintswarm_github::{
    CONVERSION_ENDPOINT, ConversionError, ConvertedApp, ManifestCode, convert_manifest,
};
use support::Responder;
use tokio::net::TcpListener;

const CONVERSION: &str = include_str!("fixtures/app-manifests/conversion.json");
const CONVERSION_NO_WEBHOOK_SECRET: &str =
    include_str!("fixtures/app-manifests/conversion-no-webhook-secret.json");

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
