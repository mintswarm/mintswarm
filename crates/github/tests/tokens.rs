//! Installation tokens against a scripted local server: narrowed to the permissions asked for,
//! cached until five minutes before expiry, and never shown in `Debug`, `Display` or a log line.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use mintswarm_domain::ids::InstallationId;
use mintswarm_github::{
    AppConfig, Clock, Permissions, RetryPolicy, SourceRepository, Sources, TokenClient, TokenError,
    Workflows, plane_installation_permissions,
};
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::{FetchBinding, OpenPullRequestBinding, PushBinding};
use serde::Deserialize;
use support::{Capture, Fakes, Home, Responder};

const CLIENT_ID: &str = "Iv23liTokenTest";
const SERVICE: &str = "mintswarm-dev-bee";
const NOW: u64 = 1_800_000_000; // 2027-01-15T08:00:00Z
const EXPIRES_AT: &str = "2027-01-15T09:00:00Z";
const TOKEN: &str = "ghs_T0kenSecretValue0123456789abcdef";
const OTHER_TOKEN: &str = "ghs_0therSecretValue0123456789abcdef";

struct Setup {
    client: TokenClient,
    server: Responder,
    now: Arc<AtomicU64>,
    _fakes: Fakes,
    _home: Home,
}

/// The capturing subscriber, installed as the global default before any test in this binary
/// logs, so every callsite registers with it whichever thread hits it first. It records the
/// events of every test here.
fn capture() -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE.get_or_init(|| {
        let capture = Capture::default();
        tracing::subscriber::set_global_default(capture.clone())
            .expect("no other subscriber is installed in this test binary");
        capture
    })
}

async fn setup() -> Setup {
    setup_with(Sources::from_records([])).await
}

/// A client like [`setup`]'s, built with `sources`.
async fn setup_with(sources: Sources) -> Setup {
    capture();
    let fakes = Fakes::new(false);
    let home = Home::new();
    home.put_file_key(SERVICE, CLIENT_ID, &support::key_pair().private_pem);
    let config: PathBuf = home.put_app_config(CLIENT_ID, SERVICE);
    let server = Responder::start().await;
    let now = Arc::new(AtomicU64::new(NOW));
    let clock = {
        let now = Arc::clone(&now);
        Clock::from_fn(move || now.load(Ordering::SeqCst))
    };
    let client = TokenClient::new(
        server.base.clone(),
        config,
        fakes.tools.clone(),
        home.env.clone(),
        clock,
        sources,
    )
    .unwrap()
    // A single attempt per request, so each request takes one scripted reply.
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    });
    Setup {
        client,
        server,
        now,
        _fakes: fakes,
        _home: home,
    }
}

fn script_mint(server: &Responder, token: &str) {
    server.reply(200, r#"{"id": 4242, "account": {"login": "mintswarm"}}"#);
    server.reply(
        201,
        format!(
            r#"{{"token": "{token}", "expires_at": "{EXPIRES_AT}",
                "permissions": {{"contents": "read"}}, "repository_selection": "selected"}}"#
        ),
    );
}

fn contents_read() -> Permissions {
    Permissions::read(["contents"])
}

#[derive(Deserialize)]
struct Claims {
    iat: u64,
    exp: u64,
    iss: String,
}

#[tokio::test]
async fn a_read_token_asks_for_exactly_the_permissions_given() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    assert_eq!(token.expires_at(), NOW + 3600);

    let requests = setup.server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/repos/mintswarm/mintswarm/installation");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/app/installations/4242/access_tokens");
    let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repositories": ["mintswarm"], "permissions": {"contents": "read"}})
    );
    for request in &requests {
        assert_eq!(
            request.header("accept"),
            Some("application/vnd.github+json")
        );
        assert_eq!(request.header("x-github-api-version"), Some("2022-11-28"));
    }
}

#[tokio::test]
async fn a_decision_write_token_asks_for_exactly_its_set_on_one_repository() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &Permissions::decision_write())
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);

    let requests = setup.server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/repos/mintswarm/mintswarm/installation");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/app/installations/4242/access_tokens");
    let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "repositories": ["mintswarm"],
            "permissions": {"issues": "write", "metadata": "read", "pull_requests": "write"},
        })
    );
}

#[tokio::test]
async fn a_write_token_asks_for_issues_write_and_metadata_read_on_one_repository() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    script_mint(&setup.server, OTHER_TOKEN);
    let write = Permissions::write(["issues"]).and(Permissions::read(["metadata"]));
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &write)
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);

    let requests = setup.server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/app/installations/4242/access_tokens");
    let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "repositories": ["mintswarm"],
            "permissions": {"issues": "write", "metadata": "read"},
        })
    );

    // The same names at read level are another set, with a token of their own.
    let read = Permissions::read(["issues", "metadata"]);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &read)
        .await
        .unwrap();
    assert_eq!(token.expose(), OTHER_TOKEN);
    let requests = setup.server.requests();
    assert_eq!(requests.len(), 4);
    let body: serde_json::Value = serde_json::from_str(&requests[3].body).unwrap();
    assert_eq!(
        body["permissions"],
        serde_json::json!({"issues": "read", "metadata": "read"})
    );
}

#[tokio::test]
async fn the_requests_carry_a_jwt_that_verifies() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_exp = false;
    validation.set_issuer(&[CLIENT_ID]);
    let key = DecodingKey::from_rsa_pem(&support::key_pair().public_pem).unwrap();
    for request in setup.server.requests() {
        let jwt = request
            .header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap();
        let claims = jsonwebtoken::decode::<Claims>(jwt, &key, &validation)
            .unwrap()
            .claims;
        assert_eq!(claims.iss, CLIENT_ID);
        assert_eq!((claims.iat, claims.exp), (NOW - 60, NOW + 540));
    }
}

#[tokio::test]
async fn an_empty_permission_set_is_refused_before_any_request() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    let error = setup
        .client
        .token("mintswarm", "mintswarm", &Permissions::read([]))
        .await
        .unwrap_err();
    assert!(matches!(error, TokenError::NoPermissions), "{error}");
    assert!(setup.server.requests().is_empty());
}

#[tokio::test]
async fn invalid_permission_and_repository_names_are_refused_before_any_request() {
    let setup = setup().await;
    for (owner, repo, permission) in [
        ("mintswarm", "mintswarm", "Contents"),
        ("mintswarm", "mintswarm", "contents\":\"write"),
        ("mint/swarm", "mintswarm", "contents"),
        ("mintswarm", "..", "contents"),
    ] {
        let permissions = Permissions::read([permission]);
        let error = setup
            .client
            .token(owner, repo, &permissions)
            .await
            .unwrap_err();
        assert!(matches!(error, TokenError::InvalidName { .. }), "{error}");
    }
    assert!(setup.server.requests().is_empty());
}

#[tokio::test]
async fn a_token_is_reused_until_five_minutes_before_expiry() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    let first = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();

    setup.now.store(NOW + 60, Ordering::SeqCst);
    let second = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(second, first);
    assert_eq!(setup.server.requests().len(), 2);

    setup.now.store(NOW + 3600 - 240, Ordering::SeqCst);
    script_mint(&setup.server, OTHER_TOKEN);
    let third = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(third.expose(), OTHER_TOKEN);
    assert_eq!(setup.server.requests().len(), 4);
}

#[tokio::test]
async fn another_permission_set_gets_its_own_token() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    script_mint(&setup.server, OTHER_TOKEN);
    let contents = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    let issues = Permissions::read(["issues", "contents"]);
    let both = setup
        .client
        .token("mintswarm", "mintswarm", &issues)
        .await
        .unwrap();
    assert_eq!(contents.expose(), TOKEN);
    assert_eq!(both.expose(), OTHER_TOKEN);
    let requests = setup.server.requests();
    assert_eq!(requests.len(), 4);
    let body: serde_json::Value = serde_json::from_str(&requests[3].body).unwrap();
    assert_eq!(
        body["permissions"],
        serde_json::json!({"contents": "read", "issues": "read"})
    );
}

#[tokio::test]
async fn a_token_that_is_not_an_installation_token_is_refused() {
    let setup = setup().await;
    script_mint(&setup.server, "gho_notAnInstallationToken");
    let error = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap_err();
    assert!(matches!(error, TokenError::Response { .. }), "{error}");
    assert!(!format!("{error} {error:?}").contains("notAnInstallationToken"));
}

#[tokio::test]
async fn no_log_line_holds_the_token() {
    let capture = capture();
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);

    let lines = capture.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("minted an installation token")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("using the cached")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("unencrypted")),
        "{lines:#?}"
    );
    let jwt_prefix = "eyJ";
    for line in &lines {
        assert!(!line.contains(TOKEN), "{line}");
        assert!(!line.contains("T0kenSecret"), "{line}");
        assert!(!line.contains("0therSecret"), "{line}");
        assert!(!line.contains(jwt_prefix), "{line}");
        assert!(!line.contains("PRIVATE KEY"), "{line}");
    }
}

#[tokio::test]
async fn no_debug_or_display_shows_the_token() {
    let setup = setup().await;
    script_mint(&setup.server, TOKEN);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    for text in [
        format!("{token:?}"),
        format!("{token:#?}"),
        format!("{:?}", setup.client),
        format!("{:#?}", setup.client),
    ] {
        assert!(!text.contains(TOKEN), "{text}");
        assert!(!text.contains("T0kenSecret"), "{text}");
    }
    assert!(format!("{:?}", setup.client).contains("tokens: 1"));
}

#[tokio::test]
async fn an_error_response_is_reported_without_its_body() {
    let setup = setup().await;
    setup.server.reply(200, r#"{"id": 4242}"#);
    setup.server.reply(
        422,
        format!(r#"{{"message": "Validation failed {TOKEN}", "token": "{TOKEN}"}}"#),
    );
    let error = setup
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap_err();
    match &error {
        TokenError::Status { endpoint, status } => {
            assert_eq!(status.as_u16(), 422);
            assert_eq!(endpoint, "POST /app/installations/4242/access_tokens");
        }
        other => panic!("unexpected error: {other}"),
    }
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{error:#?}"),
    ] {
        assert!(!text.contains("ghs_"), "{text}");
        assert!(!text.contains("Validation failed"), "{text}");
    }
}

#[tokio::test]
async fn a_server_error_on_mint_is_retried() {
    let setup = setup().await;
    let client = setup.client.with_retry(RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    });
    setup.server.reply(500, "");
    setup.server.reply(200, r#"{"id": 4242}"#);
    setup.server.reply(502, "");
    setup.server.reply(
        201,
        format!(r#"{{"token": "{TOKEN}", "expires_at": "{EXPIRES_AT}"}}"#),
    );
    let token = client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    let requests: Vec<_> = setup
        .server
        .requests()
        .into_iter()
        .map(|request| (request.method, request.path))
        .collect();
    let lookup = (
        String::from("GET"),
        String::from("/repos/mintswarm/mintswarm/installation"),
    );
    let mint = (
        String::from("POST"),
        String::from("/app/installations/4242/access_tokens"),
    );
    assert_eq!(requests, [lookup.clone(), lookup, mint.clone(), mint]);
}

const APP_ID: u64 = 987_654;

/// A client acting as the App [`APP_ID`], with the test key given in memory: no App
/// configuration, key store or tools exist for it.
async fn setup_in_memory(key: &[u8]) -> (TokenClient, Responder) {
    capture();
    let server = Responder::start().await;
    let client = TokenClient::with_app_key(
        server.base.clone(),
        APP_ID,
        mintswarm_github::SecretBytes::new(key.to_vec()),
        Clock::from_fn(|| NOW),
        Sources::from_records([]),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    });
    (client, server)
}

#[tokio::test]
async fn an_in_memory_key_mints_by_the_installation_then_the_access_tokens() {
    let (client, server) = setup_in_memory(&support::key_pair().private_pem).await;
    script_mint(&server, TOKEN);
    let token = client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    assert_eq!(token.expires_at(), NOW + 3600);
    let requests: Vec<_> = server
        .requests()
        .into_iter()
        .map(|request| (request.method, request.path))
        .collect();
    assert_eq!(
        requests,
        [
            (
                String::from("GET"),
                String::from("/repos/mintswarm/mintswarm/installation"),
            ),
            (
                String::from("POST"),
                String::from("/app/installations/4242/access_tokens"),
            ),
        ]
    );
}

#[tokio::test]
async fn an_in_memory_key_signs_a_jwt_issued_by_the_app_id() {
    let (client, server) = setup_in_memory(&support::key_pair().private_pem).await;
    script_mint(&server, TOKEN);
    client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    let issuer = APP_ID.to_string();
    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_exp = false;
    validation.set_issuer(&[issuer.as_str()]);
    let key = DecodingKey::from_rsa_pem(&support::key_pair().public_pem).unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let jwt = request
            .header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap();
        let claims = jsonwebtoken::decode::<Claims>(jwt, &key, &validation)
            .unwrap()
            .claims;
        assert_eq!(claims.iss, issuer);
        assert_eq!((claims.iat, claims.exp), (NOW - 60, NOW + 540));
    }
}

#[tokio::test]
async fn an_in_memory_key_s_token_is_cached() {
    let (client, server) = setup_in_memory(&support::key_pair().private_pem).await;
    script_mint(&server, TOKEN);
    let first = client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    let second = client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(second, first);
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_malformed_in_memory_key_is_refused_before_any_request() {
    let (client, server) = setup_in_memory(b"-----BEGIN PRIVATE KEY-----\nnot a key\n").await;
    let error = client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap_err();
    assert!(matches!(error, TokenError::Jwt(_)), "{error}");
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn no_debug_of_an_in_memory_client_shows_the_key_or_the_token() {
    let private_pem = &support::key_pair().private_pem;
    let (client, server) = setup_in_memory(private_pem).await;
    script_mint(&server, TOKEN);
    client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    let pem = String::from_utf8_lossy(private_pem);
    let key_line = pem
        .lines()
        .find(|line| !line.starts_with("-----") && !line.is_empty())
        .unwrap();
    for text in [format!("{client:?}"), format!("{client:#?}")] {
        assert!(text.contains(&APP_ID.to_string()), "{text}");
        assert!(!text.contains("PRIVATE KEY"), "{text}");
        assert!(!text.contains(key_line), "{text}");
        assert!(!text.contains(TOKEN), "{text}");
        assert!(!text.contains("T0kenSecret"), "{text}");
    }
}

/// Scripts one access_tokens reply for `token` on the repositories `full_names`, or with no
/// `repositories` field when `full_names` is `None`.
fn script_installation_mint(server: &Responder, token: &str, full_names: Option<&[&str]>) {
    let repositories = full_names.map_or_else(String::new, |names| {
        let list: Vec<String> = names
            .iter()
            .map(|name| format!(r#"{{"full_name": "{name}"}}"#))
            .collect();
        format!(r#", "repositories": [{}]"#, list.join(", "))
    });
    server.reply(
        201,
        format!(r#"{{"token": "{token}", "expires_at": "{EXPIRES_AT}"{repositories}}}"#),
    );
}

const OURS: &[&str] = &["mintswarm/mintswarm"];

fn installation(id: i64) -> InstallationId {
    InstallationId(id)
}

fn contents_write() -> Permissions {
    Permissions::write(["contents"])
}

#[tokio::test]
async fn minting_for_an_installation_asks_for_exactly_the_one_repository_and_permissions() {
    let setup = setup().await;
    script_installation_mint(&setup.server, TOKEN, Some(OURS));
    let token = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_write(),
        )
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    assert_eq!(token.expires_at(), NOW + 3600);

    let requests = setup.server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/app/installations/4242/access_tokens");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repositories": ["mintswarm"], "permissions": {"contents": "write"}})
    );
}

#[tokio::test]
async fn an_installation_reply_for_another_repository_is_refused() {
    let capture = capture();
    let setup = setup().await;
    let id = installation(9191);
    for full_names in [
        Some(&["other/mintswarm"][..]),
        None,
        Some(&["mintswarm/mintswarm", "mintswarm/other"][..]),
        Some(&[][..]),
    ] {
        script_installation_mint(&setup.server, TOKEN, full_names);
        let error = setup
            .client
            .token_for_installation(&id, "mintswarm", "mintswarm", &contents_read())
            .await
            .unwrap_err();
        assert!(matches!(error, TokenError::Response { .. }), "{error}");
        for text in [
            error.to_string(),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            assert!(!text.contains(TOKEN), "{text}");
            assert!(!text.contains("T0kenSecret"), "{text}");
            assert!(!text.contains("other"), "{text}");
        }
    }
    let minted = capture.lines().into_iter().filter(|line| {
        line.contains("installation=9191") && line.contains("minted an installation token")
    });
    assert_eq!(minted.count(), 0);

    // The refused tokens were not cached: the next call mints again.
    script_installation_mint(&setup.server, OTHER_TOKEN, Some(OURS));
    let token = setup
        .client
        .token_for_installation(&id, "mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(token.expose(), OTHER_TOKEN);
    assert_eq!(setup.server.requests().len(), 5);
}

#[tokio::test]
async fn an_installation_reply_naming_the_repository_in_another_case_is_accepted() {
    let setup = setup().await;
    script_installation_mint(&setup.server, TOKEN, Some(&["mintswarm/mintswarm"]));
    let token = setup
        .client
        .token_for_installation(
            &installation(4242),
            "MintSwarm",
            "MintSwarm",
            &contents_read(),
        )
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    let requests = setup.server.requests();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body["repositories"], serde_json::json!(["MintSwarm"]));
}

#[tokio::test]
async fn an_installation_token_is_cached_per_installation() {
    let setup = setup().await;
    script_installation_mint(&setup.server, TOKEN, Some(OURS));
    script_installation_mint(&setup.server, OTHER_TOKEN, Some(OURS));
    let first = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    let again = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    assert_eq!(again, first);
    assert_eq!(setup.server.requests().len(), 1);

    let other = setup
        .client
        .token_for_installation(
            &installation(4343),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    assert_eq!(first.expose(), TOKEN);
    assert_eq!(other.expose(), OTHER_TOKEN);
    let requests = setup.server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/app/installations/4343/access_tokens");
}

#[tokio::test]
async fn installation_and_lookup_tokens_never_cross() {
    // An installation mint first, then the lookup path.
    let one = setup().await;
    script_installation_mint(&one.server, TOKEN, Some(OURS));
    script_mint(&one.server, OTHER_TOKEN);
    let by_installation = one
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    let by_lookup = one
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(by_installation.expose(), TOKEN);
    assert_eq!(by_lookup.expose(), OTHER_TOKEN);
    let paths: Vec<_> = one
        .server
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        [
            "/app/installations/4242/access_tokens",
            "/repos/mintswarm/mintswarm/installation",
            "/app/installations/4242/access_tokens",
        ]
    );

    // The lookup path first, then an installation mint.
    let two = setup().await;
    script_mint(&two.server, TOKEN);
    script_installation_mint(&two.server, OTHER_TOKEN, Some(OURS));
    let by_lookup = two
        .client
        .token("mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    let by_installation = two
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    assert_eq!(by_lookup.expose(), TOKEN);
    assert_eq!(by_installation.expose(), OTHER_TOKEN);
    assert_eq!(two.server.requests().len(), 3);
}

#[tokio::test]
async fn a_non_positive_installation_id_is_refused_before_any_request() {
    let setup = setup().await;
    for id in [0, -1, i64::MIN] {
        let error = setup
            .client
            .token_for_installation(
                &installation(id),
                "mintswarm",
                "mintswarm",
                &contents_read(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, TokenError::InvalidName { .. }), "{error}");
    }
    assert!(setup.server.requests().is_empty());
}

#[tokio::test]
async fn for_binding_adds_workflows_write_to_a_push_only_when_it_changes_workflows() {
    let rev = |c: char| c.to_string().repeat(40);
    let fetch = Binding::Fetch(FetchBinding {});
    let push = Binding::Push(PushBinding {
        branch: String::from("mintswarm/1389-token-mint"),
        commit: rev('a'),
        expected_remote_head: None,
        changes_bundle_sha256: "0".repeat(64),
        memory_change: None,
    });
    let open = Binding::OpenPullRequest(OpenPullRequestBinding {
        head_branch: String::from("mintswarm/1389-token-mint"),
        base_branch: String::from("master"),
        head_commit: rev('b'),
    });
    let cases = [
        (
            &fetch,
            Workflows::Unchanged,
            contents_read(),
            serde_json::json!({"contents": "read"}),
        ),
        (
            &fetch,
            Workflows::Changed,
            contents_read(),
            serde_json::json!({"contents": "read"}),
        ),
        (
            &push,
            Workflows::Unchanged,
            contents_write(),
            serde_json::json!({"contents": "write"}),
        ),
        (
            &push,
            Workflows::Changed,
            Permissions::write(["contents", "workflows"]),
            serde_json::json!({"contents": "write", "workflows": "write"}),
        ),
        (
            &open,
            Workflows::Unchanged,
            Permissions::write(["pull_requests"]),
            serde_json::json!({"pull_requests": "write"}),
        ),
        (
            &open,
            Workflows::Changed,
            Permissions::write(["pull_requests"]),
            serde_json::json!({"pull_requests": "write"}),
        ),
    ];

    let setup = setup().await;
    for (index, (binding, workflows, permissions, expected)) in cases.iter().enumerate() {
        assert_eq!(&Permissions::for_binding(binding, *workflows), permissions);
        script_installation_mint(&setup.server, TOKEN, Some(OURS));
        // A fresh installation per case, so no case is answered from another's cached token.
        setup
            .client
            .token_for_installation(
                &installation(4242 + i64::try_from(index).unwrap()),
                "mintswarm",
                "mintswarm",
                &Permissions::for_binding(binding, *workflows),
            )
            .await
            .unwrap();
        let requests = setup.server.requests();
        let body: serde_json::Value = serde_json::from_str(&requests[index].body).unwrap();
        assert_eq!(&body["permissions"], expected);
        let granted = body["permissions"].get("workflows").is_some();
        let pushes_a_change =
            matches!(binding, Binding::Push(_)) && *workflows == Workflows::Changed;
        assert_eq!(granted, pushes_a_change, "case {index}");
    }
}

#[tokio::test]
async fn no_log_line_or_debug_of_an_installation_mint_holds_the_token() {
    const SECRET: &str = "ghs_1nstallationSecret0123456789abcdef";
    let capture = capture();
    let setup = setup().await;
    script_installation_mint(&setup.server, SECRET, Some(OURS));
    let id = installation(7373);
    let token = setup
        .client
        .token_for_installation(&id, "mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    setup
        .client
        .token_for_installation(&id, "mintswarm", "mintswarm", &contents_read())
        .await
        .unwrap();
    assert_eq!(token.expose(), SECRET);

    let lines: Vec<_> = capture
        .lines()
        .into_iter()
        .filter(|line| line.contains("installation=7373"))
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("minted an installation token")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("using the cached")),
        "{lines:#?}"
    );
    for line in capture.lines() {
        assert!(!line.contains(SECRET), "{line}");
        assert!(!line.contains("1nstallationSecret"), "{line}");
        assert!(!line.contains("eyJ"), "{line}");
    }
    for text in [
        format!("{token:?}"),
        format!("{token:#?}"),
        format!("{:?}", setup.client),
        format!("{:#?}", setup.client),
    ] {
        assert!(!text.contains(SECRET), "{text}");
        assert!(!text.contains("1nstallationSecret"), "{text}");
    }
}

/// Scripts one access_tokens reply for `token` on our repository, granting `permissions`, a JSON
/// object, or with no `permissions` field when it is `None`.
fn script_granted_mint(server: &Responder, token: &str, permissions: Option<&str>) {
    let permissions = permissions.map_or_else(String::new, |object| {
        format!(r#", "permissions": {object}"#)
    });
    server.reply(
        201,
        format!(
            r#"{{"token": "{token}", "expires_at": "{EXPIRES_AT}",
                "repositories": [{{"full_name": "mintswarm/mintswarm"}}]{permissions}}}"#
        ),
    );
}

#[tokio::test]
async fn a_token_lists_the_permissions_github_granted_fresh_and_cached() {
    let setup = setup().await;
    script_granted_mint(
        &setup.server,
        TOKEN,
        Some(r#"{"contents": "write", "metadata": "read"}"#),
    );
    let fresh = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_write(),
        )
        .await
        .unwrap();
    assert_eq!(fresh.permissions(), ["contents: write", "metadata: read"]);
    let cached = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_write(),
        )
        .await
        .unwrap();
    assert_eq!(setup.server.requests().len(), 1);
    assert_eq!(cached.permissions(), ["contents: write", "metadata: read"]);
}

#[tokio::test]
async fn granted_permissions_keep_any_level_sorted_by_name() {
    let setup = setup().await;
    script_granted_mint(
        &setup.server,
        TOKEN,
        Some(r#"{"metadata": "read", "administration": "admin"}"#),
    );
    let token = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    assert_eq!(
        token.permissions(),
        ["administration: admin", "metadata: read"]
    );
}

#[tokio::test]
async fn a_reply_without_permissions_lists_none() {
    let setup = setup().await;
    script_granted_mint(&setup.server, TOKEN, None);
    let token = setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &contents_read(),
        )
        .await
        .unwrap();
    assert!(token.permissions().is_empty(), "{:?}", token.permissions());
    assert!(
        mintswarm_github::Token::new(String::from("ghs_x"), 0)
            .permissions()
            .is_empty()
    );
}

#[tokio::test]
async fn the_installation_lookup_returns_the_id_and_mints_nothing() {
    let setup = setup().await;
    setup.server.reply(200, r#"{"id": 4242}"#);
    let id = setup
        .client
        .installation("mintswarm", "mintswarm")
        .await
        .unwrap();
    assert_eq!(id, installation(4242));
    let requests = setup.server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/repos/mintswarm/mintswarm/installation");
    assert!(
        requests[0]
            .header("authorization")
            .is_some_and(|value| value.starts_with("Bearer "))
    );
    // The token cache is untouched: nothing was minted.
    assert!(format!("{:?}", setup.client).contains("tokens: 0"));
}

#[tokio::test]
async fn the_installation_lookup_refuses_invalid_names_before_any_request() {
    let setup = setup().await;
    for (owner, repo) in [("mint/swarm", "mintswarm"), ("mintswarm", "..")] {
        let error = setup.client.installation(owner, repo).await.unwrap_err();
        assert!(matches!(error, TokenError::InvalidName { .. }), "{error}");
    }
    assert!(setup.server.requests().is_empty());
}

#[tokio::test]
async fn the_installation_lookup_maps_a_404_to_a_status() {
    let setup = setup().await;
    setup.server.reply(404, r#"{"message": "Not Found"}"#);
    let error = setup
        .client
        .installation("mintswarm", "mintswarm")
        .await
        .unwrap_err();
    match &error {
        TokenError::Status { endpoint, status } => {
            assert_eq!(status.as_u16(), 404);
            assert_eq!(endpoint, "GET /repos/mintswarm/mintswarm/installation");
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// A client like [`setup`]'s, built by `TokenClient::new`, then limited to the plane set.
async fn setup_limited() -> Setup {
    let setup = setup().await;
    Setup {
        client: setup.client.with_limit(plane_installation_permissions()),
        ..setup
    }
}

#[tokio::test]
async fn a_client_limited_to_the_plane_set_refuses_what_lies_outside_it_before_any_request() {
    let setup = setup_limited().await;
    for permissions in [
        Permissions::write(["administration"]).and(Permissions::read(["metadata"])),
        Permissions::read(["administration"]),
        Permissions::write(["actions"]),
        // A name the set holds, asked for above its level.
        Permissions::write(["statuses"]),
    ] {
        let error = setup
            .client
            .token("mintswarm", "mintswarm", &permissions)
            .await
            .unwrap_err();
        assert!(matches!(error, TokenError::OutsideLimit { .. }), "{error}");
        let error = setup
            .client
            .token_for_installation(&installation(4242), "mintswarm", "mintswarm", &permissions)
            .await
            .unwrap_err();
        assert!(matches!(error, TokenError::OutsideLimit { .. }), "{error}");
    }
    assert!(setup.server.requests().is_empty());
    assert!(format!("{:?}", setup.client).contains("tokens: 0"));
}

#[tokio::test]
async fn a_client_limited_to_the_plane_set_mints_a_merge_token() {
    let setup = setup_limited().await;
    script_mint(&setup.server, TOKEN);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &Permissions::merge())
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    let requests = setup.server.requests();
    assert_eq!(requests.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        body["permissions"],
        serde_json::json!({"contents": "write", "metadata": "read", "pull_requests": "write"})
    );
}

/// Mints `permissions` with `client`, which `server` answers, and checks the set was asked for.
async fn mints(client: &TokenClient, server: &Responder, permissions: &Permissions) {
    let before = server.requests().len();
    script_mint(server, TOKEN);
    let token = client
        .token("mintswarm", "mintswarm", permissions)
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    let requests = server.requests();
    assert_eq!(requests.len(), before + 2);
    assert_eq!(
        requests[before + 1].path,
        "/app/installations/4242/access_tokens"
    );
}

#[tokio::test]
async fn clients_built_without_a_limit_mint_merge_contents_and_administration_tokens() {
    let setup = setup().await;
    // `TokenClient::new`, as the bee's client is built.
    let by_path = &setup.client;
    // `TokenClient::with_app_config`, as `mintswarm-server token` builds the keeper's.
    let config = AppConfig::load(&setup._home.put_app_config(CLIENT_ID, SERVICE)).unwrap();
    let by_config = TokenClient::with_app_config(
        setup.server.base.clone(),
        config,
        setup._fakes.tools.clone(),
        setup._home.env.clone(),
        Clock::from_fn(|| NOW),
        Sources::from_records([]),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    });
    for client in [by_path, &by_config] {
        assert!(format!("{client:?}").contains("limit: None"));
        for permissions in [
            Permissions::merge(),
            Permissions::write(["contents"]),
            Permissions::write(["administration"]).and(Permissions::read(["metadata"])),
        ] {
            mints(client, &setup.server, &permissions).await;
        }
    }
}

const INSTALLATION: &str = include_str!("fixtures/repo/installation.json");

#[tokio::test]
async fn the_installation_permission_read_returns_every_granted_permission_and_mints_nothing() {
    let setup = setup().await;
    setup.server.reply(200, INSTALLATION);
    let read = setup
        .client
        .installation_permissions("mintswarm", "mintswarm")
        .await
        .unwrap();
    assert_eq!(read.id, installation(4242));
    let granted: Vec<(&str, &str)> = read
        .permissions
        .iter()
        .map(|(name, level)| (name.as_str(), level.as_str()))
        .collect();
    assert_eq!(
        granted,
        [
            ("actions", "write"),
            ("checks", "write"),
            ("contents", "write"),
            ("issue_fields", "write"),
            ("issue_types", "write"),
            ("issues", "write"),
            ("members", "read"),
            ("metadata", "read"),
            ("pull_requests", "write"),
            ("statuses", "read"),
        ]
    );
    assert_eq!(read.level("issues"), Some("write"));
    assert_eq!(read.level("administration"), None);

    let requests = setup.server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/repos/mintswarm/mintswarm/installation");
    assert!(
        requests[0]
            .header("authorization")
            .is_some_and(|value| value.starts_with("Bearer "))
    );
    assert!(format!("{:?}", setup.client).contains("tokens: 0"));
}

#[tokio::test]
async fn an_installation_reply_without_permissions_is_refused() {
    let setup = setup().await;
    setup.server.reply(200, r#"{"id": 4242}"#);
    let error = setup
        .client
        .installation_permissions("mintswarm", "mintswarm")
        .await
        .unwrap_err();
    assert!(matches!(error, TokenError::Response { .. }), "{error}");
}

#[tokio::test]
async fn the_installation_permission_read_refuses_invalid_names_before_any_request() {
    let setup = setup().await;
    for (owner, repo) in [("mint/swarm", "mintswarm"), ("mintswarm", "..")] {
        let error = setup
            .client
            .installation_permissions(owner, repo)
            .await
            .unwrap_err();
        assert!(matches!(error, TokenError::InvalidName { .. }), "{error}");
    }
    assert!(setup.server.requests().is_empty());
}

/// `upstream/widgets` as a source, and `acme/code` as a source that is also a code repository.
fn sources() -> Sources {
    Sources::from_records([
        SourceRepository {
            repository: String::from("upstream/widgets"),
            also_code: false,
        },
        SourceRepository {
            repository: String::from("acme/code"),
            also_code: true,
        },
    ])
}

/// What `client` answers for `permissions` on `owner/repo`, through `token` and through
/// `token_for_installation`.
async fn both(
    client: &TokenClient,
    owner: &str,
    repo: &str,
    permissions: &Permissions,
) -> [Result<mintswarm_github::Token, TokenError>; 2] {
    [
        client.token(owner, repo, permissions).await,
        client
            .token_for_installation(&installation(4242), owner, repo, permissions)
            .await,
    ]
}

#[tokio::test]
async fn a_source_refuses_anything_beyond_issues_and_metadata_read_before_any_request() {
    let setup = setup_with(sources()).await;
    for (owner, repo) in [("upstream", "widgets"), ("UpStream", "Widgets")] {
        for (permissions, refused) in [
            (Permissions::write(["issues"]), "issues"),
            (
                Permissions::read(["contents", "issues", "metadata"]),
                "contents",
            ),
            (
                Permissions::write(["metadata"]).and(Permissions::read(["issues"])),
                "metadata",
            ),
        ] {
            for answer in both(&setup.client, owner, repo, &permissions).await {
                match answer {
                    Err(TokenError::SourceRead { repository, name }) => {
                        assert_eq!(repository, format!("{owner}/{repo}"));
                        assert_eq!(name, refused);
                    }
                    other => panic!("not refused as a source: {other:?}"),
                }
            }
        }
    }
    assert!(setup.server.requests().is_empty());
}

#[tokio::test]
async fn a_source_mints_issues_and_metadata_read() {
    let setup = setup_with(sources()).await;
    for permissions in [
        Permissions::read(["issues", "metadata"]),
        Permissions::read(["metadata"]),
    ] {
        script_mint(&setup.server, TOKEN);
        let token = setup
            .client
            .token("upstream", "widgets", &permissions)
            .await
            .unwrap();
        assert_eq!(token.expose(), TOKEN);
        script_installation_mint(&setup.server, TOKEN, Some(&["upstream/widgets"]));
        setup
            .client
            .token_for_installation(&installation(4242), "upstream", "widgets", &permissions)
            .await
            .unwrap();
    }
    let bodies: Vec<serde_json::Value> = setup
        .server
        .requests()
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect();
    assert_eq!(bodies.len(), 4);
    for (body, expected) in bodies.iter().zip([
        serde_json::json!({"issues": "read", "metadata": "read"}),
        serde_json::json!({"issues": "read", "metadata": "read"}),
        serde_json::json!({"metadata": "read"}),
        serde_json::json!({"metadata": "read"}),
    ]) {
        assert_eq!(body["permissions"], expected);
    }
}

#[tokio::test]
async fn another_repository_mints_issues_write_unchanged() {
    let setup = setup_with(sources()).await;
    script_mint(&setup.server, TOKEN);
    let token = setup
        .client
        .token("mintswarm", "mintswarm", &Permissions::write(["issues"]))
        .await
        .unwrap();
    assert_eq!(token.expose(), TOKEN);
    script_installation_mint(&setup.server, TOKEN, Some(OURS));
    setup
        .client
        .token_for_installation(
            &installation(4242),
            "mintswarm",
            "mintswarm",
            &Permissions::write(["issues"]),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_source_that_is_also_code_refuses_only_issues_write() {
    let setup = setup_with(sources()).await;
    for permissions in [
        Permissions::write(["issues"]),
        Permissions::write(["contents", "issues"]),
    ] {
        for answer in both(&setup.client, "acme", "code", &permissions).await {
            assert!(
                matches!(&answer, Err(TokenError::SourceRead { name, .. }) if name == "issues"),
                "{answer:?}"
            );
        }
    }
    assert!(setup.server.requests().is_empty());
    let landing = Permissions::merge().and(Permissions::read(["issues"]));
    script_mint(&setup.server, TOKEN);
    setup.client.token("acme", "code", &landing).await.unwrap();
    script_installation_mint(&setup.server, TOKEN, Some(&["acme/code"]));
    setup
        .client
        .token_for_installation(&installation(4242), "acme", "code", &landing)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_read_only_exemption_refuses_every_write_and_mints_a_read_set() {
    const REASON: &str = "the test holds no project records";
    let setup = setup_with(Sources::read_only_without_records(REASON)).await;
    assert!(format!("{:?}", setup.client).contains(REASON));
    for (owner, repo) in [("mintswarm", "mintswarm"), ("upstream", "widgets")] {
        for permissions in [
            Permissions::write(["issues"]),
            Permissions::merge(),
            Permissions::read(["contents"]).and(Permissions::write(["statuses"])),
        ] {
            for answer in both(&setup.client, owner, repo, &permissions).await {
                match answer {
                    Err(TokenError::ReadOnly { reason, .. }) => assert_eq!(reason, REASON),
                    other => panic!("not refused as read-only: {other:?}"),
                }
            }
        }
    }
    assert!(setup.server.requests().is_empty());
    let reads = Permissions::read(["contents", "issues", "pull_requests", "metadata"]);
    script_mint(&setup.server, TOKEN);
    setup
        .client
        .token("mintswarm", "mintswarm", &reads)
        .await
        .unwrap();
    script_installation_mint(&setup.server, TOKEN, Some(OURS));
    setup
        .client
        .token_for_installation(&installation(4242), "mintswarm", "mintswarm", &reads)
        .await
        .unwrap();
}

#[tokio::test]
async fn repeated_sources_fold_and_stay_code_only_when_every_entry_says_so() {
    let entry = |repository: &str, also_code| SourceRepository {
        repository: repository.to_owned(),
        also_code,
    };
    let setup = setup_with(Sources::from_records([
        entry("acme/shared", true),
        entry("ACME/Shared", false),
        entry("acme/both", true),
        entry("Acme/Both", true),
    ]))
    .await;
    let landing = Permissions::merge();
    let refused = setup
        .client
        .token("acme", "shared", &landing)
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, TokenError::SourceRead { name, .. } if name == "contents"),
        "{refused}"
    );
    assert!(setup.server.requests().is_empty());
    script_mint(&setup.server, TOKEN);
    setup.client.token("acme", "both", &landing).await.unwrap();
}
