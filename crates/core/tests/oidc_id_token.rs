//! The oidc login provider's issuer client against the fake issuer: the ID token's checks
//! (signature and key, the algorithm fixed by the key, issuer, audience, `azp`, expiry, nonce),
//! the JWKS refetch on a key rotation, the metadata checks, the HTTP client's timeout and size
//! cap, and a fresh sign-in's `prompt=login` and `max_age=0` on the authorise and device
//! authorisation requests.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use mintswarm_config::{ClaimRule, OidcSettings};
use mintswarm_core::auth_service::{ClientSecret, Issuer, IssuerHttp};
use mintswarm_core::ext::AuthError;
use mintswarm_core::testing::oidc_issuer::{
    CLIENT_ID, CLIENT_SECRET, ClientAuth, FakeIssuer, Signing, TokenSpec,
};
use mintswarm_domain::ids::ProviderId;
use serde_json::{Value, json};

const NONCE: &str = "the-request-nonce";

/// 2027-01-15T08:00:00Z.
fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn settings(issuer: &str) -> OidcSettings {
    OidcSettings {
        issuer: issuer.to_owned(),
        client_id: CLIENT_ID.to_owned(),
        client_secret: None,
        scopes: Vec::new(),
        admission: ClaimRule {
            claims: BTreeMap::from([("groups".to_owned(), vec!["engineers".to_owned()])]),
        },
    }
}

fn fake() -> FakeIssuer {
    let fake = FakeIssuer::start(false, ClientAuth::Basic);
    fake.set_now(now());
    fake
}

fn issuer_of(fake: &FakeIssuer) -> Issuer {
    Issuer::new(
        ProviderId("sso".to_owned()),
        settings(fake.issuer()),
        Some(ClientSecret::new(CLIENT_SECRET)),
        IssuerHttp::new().expect("the client builds"),
    )
}

/// The claims of a good token with `spec`'s changes, carrying [`NONCE`].
fn claims(fake: &FakeIssuer, spec: TokenSpec) -> Value {
    fake.claims_of(&spec, Some(NONCE))
}

fn good(fake: &FakeIssuer) -> Value {
    claims(
        fake,
        TokenSpec::of("alice", json!({"groups": ["engineers"]})),
    )
}

async fn verify(issuer: &Issuer, token: &str) -> Result<serde_json::Map<String, Value>, AuthError> {
    issuer.verify_id_token(token, Some(NONCE), now()).await
}

#[tokio::test]
async fn a_good_token_from_the_fake_on_loopback_http_is_accepted() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    let claims = verify(&issuer, &fake.sign(&good(&fake)))
        .await
        .expect("the token is accepted");
    assert_eq!(claims.get("sub"), Some(&json!("alice")));
    assert_eq!(claims.get("iss"), Some(&json!(fake.issuer())));
}

#[tokio::test]
async fn a_wrong_nonce_issuer_audience_or_azp_is_refused() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    let cases = [
        TokenSpec {
            nonce: Some(Some("another-nonce".to_owned())),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec {
            nonce: Some(None),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec {
            iss: Some("https://another-issuer.example.test".to_owned()),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec {
            aud: Some(json!("another-client")),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec {
            aud: Some(json!([CLIENT_ID, "another-client"])),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec {
            aud: Some(json!([CLIENT_ID, "another-client"])),
            azp: Some("another-client".to_owned()),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec {
            azp: Some("another-client".to_owned()),
            ..TokenSpec::of("alice", json!({}))
        },
        TokenSpec::of("", json!({})),
    ];
    for spec in cases {
        let token = fake.sign(&claims(&fake, spec.clone()));
        assert_eq!(
            verify(&issuer, &token).await,
            Err(AuthError::WrongCredentials),
            "{spec:?}"
        );
    }
    let several = TokenSpec {
        aud: Some(json!([CLIENT_ID, "another-client"])),
        azp: Some(CLIENT_ID.to_owned()),
        ..TokenSpec::of("alice", json!({}))
    };
    verify(&issuer, &fake.sign(&claims(&fake, several)))
        .await
        .expect("several audiences with azp naming the client are accepted");
}

#[tokio::test]
async fn an_expired_token_is_refused_past_the_leeway() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    let at = |exp: u64| {
        fake.sign(&claims(
            &fake,
            TokenSpec {
                exp: Some(exp),
                ..TokenSpec::of("alice", json!({}))
            },
        ))
    };
    let now_secs = 1_800_000_000;
    verify(&issuer, &at(now_secs - 30))
        .await
        .expect("an expiry within the leeway is accepted");
    assert_eq!(
        verify(&issuer, &at(now_secs - 61)).await,
        Err(AuthError::WrongCredentials)
    );
    let mut later = good(&fake);
    later["nbf"] = json!(now_secs + 120);
    assert_eq!(
        verify(&issuer, &fake.sign(&later)).await,
        Err(AuthError::WrongCredentials)
    );
}

#[tokio::test]
async fn a_token_of_another_key_hs256_none_or_a_mismatched_alg_is_refused() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    for signing in [
        Signing::ForeignKey,
        Signing::Hs256,
        Signing::None,
        Signing::MismatchedAlg,
    ] {
        let token = fake.sign_as(&good(&fake), signing);
        assert_eq!(
            verify(&issuer, &token).await,
            Err(AuthError::WrongCredentials),
            "{signing:?}"
        );
    }
    verify(&issuer, &fake.sign(&good(&fake)))
        .await
        .expect("the current key still verifies");
}

#[tokio::test]
async fn a_header_alg_the_key_type_does_not_verify_is_refused_before_the_signature() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    // The P-256 key verifies ES256 alone: a header naming RS256 under its kid is refused,
    // whatever the signature.
    let token = fake.sign_as(&good(&fake), Signing::MismatchedAlg);
    assert_eq!(
        verify(&issuer, &token).await,
        Err(AuthError::WrongCredentials)
    );
    // The symmetric key in the JWKS is never used, even when the token names it.
    let symmetric = {
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
        header.kid = Some("symmetric".to_owned());
        jsonwebtoken::encode(
            &header,
            &good(&fake),
            &jsonwebtoken::EncodingKey::from_secret(b"secret"),
        )
        .expect("the secret signs")
    };
    assert_eq!(
        verify(&issuer, &symmetric).await,
        Err(AuthError::WrongCredentials)
    );
}

#[tokio::test]
async fn a_rotated_key_is_accepted_once_the_jwks_is_read_again() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    verify(&issuer, &fake.sign(&good(&fake)))
        .await
        .expect("the first key verifies");
    assert_eq!(fake.jwks_reads(), 1);
    fake.rotate_key();
    verify(&issuer, &fake.sign(&good(&fake)))
        .await
        .expect("the rotated key verifies after one refetch");
    assert_eq!(fake.jwks_reads(), 2);
    verify(&issuer, &fake.sign(&good(&fake)))
        .await
        .expect("the rotated key is kept");
    assert_eq!(fake.jwks_reads(), 2);
}

#[tokio::test]
async fn a_metadata_issuer_mismatch_is_misconfigured() {
    let fake = fake();
    fake.set_metadata_issuer(&format!("{}/", fake.issuer()));
    let issuer = issuer_of(&fake);
    match issuer.metadata().await {
        Err(AuthError::Misconfigured(message)) => {
            assert!(message.contains("providers.sso.issuer"), "{message}");
        }
        other => panic!("a mismatched issuer is misconfigured: {other:?}"),
    }
}

#[tokio::test]
async fn an_http_jwks_uri_off_loopback_is_misconfigured() {
    let fake = fake();
    fake.set_endpoint("jwks_uri", "http://keys.example.test/jwks");
    let issuer = issuer_of(&fake);
    match issuer.metadata().await {
        Err(AuthError::Misconfigured(message)) => {
            assert!(message.contains("jwks_uri"), "{message}");
            assert!(message.contains("providers.sso.issuer"), "{message}");
        }
        other => panic!("an http jwks_uri off loopback is misconfigured: {other:?}"),
    }
    let other = FakeIssuer::start(false, ClientAuth::Basic);
    other.set_endpoint("token_endpoint", "https://id.example.test/token");
    issuer_of(&other)
        .metadata()
        .await
        .expect("an https endpoint on another host is accepted");
}

#[tokio::test]
async fn the_http_client_gives_up_on_a_slow_issuer() {
    let fake = fake();
    fake.stall(true);
    let issuer = Issuer::new(
        ProviderId("sso".to_owned()),
        settings(fake.issuer()),
        None,
        IssuerHttp::with_limits(Duration::from_millis(300), 64 * 1024).expect("the client builds"),
    );
    let started = std::time::Instant::now();
    assert!(matches!(
        issuer.metadata().await,
        Err(AuthError::Unavailable(_))
    ));
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the timeout holds"
    );
}

#[tokio::test]
async fn the_http_client_refuses_an_oversized_answer() {
    let fake = fake();
    fake.oversize(true);
    let issuer = Issuer::new(
        ProviderId("sso".to_owned()),
        settings(fake.issuer()),
        None,
        IssuerHttp::with_limits(Duration::from_secs(5), 64 * 1024).expect("the client builds"),
    );
    assert!(matches!(
        issuer.metadata().await,
        Err(AuthError::Unavailable(_))
    ));
    fake.oversize(false);
    issuer
        .metadata()
        .await
        .expect("a failed discovery is not kept, and a small answer is read");
}

/// `prompt` and `max_age` of a recorded request.
fn fresh_parameters(
    request: &std::collections::HashMap<String, String>,
) -> (Option<&str>, Option<&str>) {
    (
        request.get("prompt").map(String::as_str),
        request.get("max_age").map(String::as_str),
    )
}

#[tokio::test]
async fn a_fresh_authorise_url_asks_for_a_new_login_and_a_login_does_not() {
    let fake = fake();
    let issuer = issuer_of(&fake);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("the client builds");
    for fresh in [true, false] {
        let url = issuer
            .authorise_url(
                "http://127.0.0.1:49152/callback",
                "state",
                NONCE,
                "challenge",
                fresh,
            )
            .await
            .expect("the URL is built");
        let query: std::collections::HashMap<String, String> = reqwest::Url::parse(&url)
            .expect("a URL")
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let expected = if fresh {
            (Some("login"), Some("0"))
        } else {
            (None, None)
        };
        assert_eq!(fresh_parameters(&query), expected, "fresh {fresh}");
        client.get(&url).send().await.expect("the fake answers");
    }
    let recorded = fake.authorise_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(fresh_parameters(&recorded[0]), (Some("login"), Some("0")));
    assert_eq!(fresh_parameters(&recorded[1]), (None, None));
}

#[tokio::test]
async fn a_fresh_device_authorisation_asks_for_a_new_login_and_a_login_does_not() {
    let fake = FakeIssuer::start(true, ClientAuth::Basic);
    fake.set_now(now());
    let issuer = issuer_of(&fake);
    issuer
        .start_device(true)
        .await
        .expect("the fresh grant starts");
    issuer
        .start_device(false)
        .await
        .expect("the login grant starts");
    let recorded = fake.device_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(fresh_parameters(&recorded[0]), (Some("login"), Some("0")));
    assert_eq!(fresh_parameters(&recorded[1]), (None, None));
    assert!(recorded.iter().all(|form| form.contains_key("scope")));
}
