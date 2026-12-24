//! `mintswarm-server login-tokens` against a migrated database: a created token is printed once
//! as base64url of 32 bytes and stored only as its SHA-256, listed without its value or hash,
//! refused for a taken name, for a provider that is not a token provider and for an expiry past
//! the maximum, and revoked and removed by name; and the printed token logs in through the
//! plane's `AuthService`, whose session the next request after `revoke` or `remove` finds
//! UNAUTHENTICATED.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;

use mintswarm_config::{GitHubAdmission, ProviderKind, ProviderSettings};
use mintswarm_core::auth_service::{AuthServiceImpl, host_pool};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{SessionLimits, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{ClientKind, CompleteLoginRequest, GetSessionRequest};
use mintswarm_proto::common::v1::Secret;
use mintswarm_server::login_tokens::{
    DEFAULT_EXPIRES_IN_DAYS, FAILED, MAX_EXPIRES_IN_DAYS, REFUSED, Request, run,
};
use tokio_postgres::{Client, NoTls};
use tonic::Code;

/// The settings' providers: a token provider and a github one.
fn providers() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([
        (
            ProviderId("token".to_owned()),
            ProviderSettings {
                kind: ProviderKind::Token,
                session_limits: SessionLimits::default(),
            },
        ),
        (
            ProviderId("github".to_owned()),
            ProviderSettings {
                kind: ProviderKind::GitHub(GitHubAdmission {
                    organisations: vec!["acme".to_owned()],
                    logins: Vec::new(),
                    role: None,
                }),
                session_limits: SessionLimits::default(),
            },
        ),
    ])
}

async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    (db, admin)
}

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

async fn login_tokens(db: &TestDatabase, request: Request) -> Ran {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(
        &request,
        &providers(),
        db.config(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    Ran {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
    }
}

fn create(provider: &str, name: &str) -> Request {
    Request::Create {
        provider: provider.to_owned(),
        name: name.to_owned(),
        expires_in_days: DEFAULT_EXPIRES_IN_DAYS,
    }
}

/// Creates the token `name` of the token provider and gives the token it printed.
async fn created(db: &TestDatabase, name: &str) -> String {
    let ran = login_tokens(db, create("token", name)).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stderr.is_empty(), "{}", ran.stderr);
    let token = ran
        .stdout
        .strip_suffix('\n')
        .expect("the token ends its line");
    assert!(!token.contains('\n'), "the token is printed alone");
    token.to_owned()
}

/// The bytes of base64url text without padding; `None` when it is not that.
fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0_u32;
    let mut count = 0;
    let mut bytes = Vec::new();
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
    }
    // A canonical encoding leaves no set bits over.
    (bits & ((1 << count) - 1) == 0 && count < 6).then_some(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test]
async fn create_prints_the_token_once_and_list_shows_it_without_its_value() {
    let (db, admin) = setup().await;
    let token = created(&db, "ci").await;
    assert_eq!(base64url(&token).map(|bytes| bytes.len()), Some(32));

    let row = admin
        .query_one(
            "SELECT token_hash, provider, row_to_json(t)::text, \
             expires_at - created_at = interval '90 days' \
             FROM mintswarm.login_tokens t WHERE name = 'ci'",
            &[],
        )
        .await
        .expect("the token is stored");
    let hash: Vec<u8> = row.get(0);
    assert_eq!(hash, TokenHash::of(token.as_bytes()).0);
    assert_eq!(row.get::<_, String>(1), "token");
    assert!(!row.get::<_, String>(2).contains(&token));
    assert!(row.get::<_, bool>(3), "the default expiry is 90 days");

    let second = created(&db, "bot").await;
    assert_ne!(second, token);
    let listed = login_tokens(&db, Request::List).await;
    assert_eq!(listed.code, 0, "{}", listed.stderr);
    let lines: Vec<&str> = listed.stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("bot\ttoken\t"), "{}", lines[0]);
    assert!(lines[1].starts_with("ci\ttoken\t"), "{}", lines[1]);
    assert!(lines[1].ends_with("\tactive"), "{}", lines[1]);
    for secret in [&token, &second, &hex(&hash)] {
        assert!(
            !listed.stdout.contains(secret.as_str()),
            "a token or hash shows"
        );
    }
}

#[tokio::test]
async fn create_refuses_a_taken_name_and_a_provider_that_is_not_a_token_provider() {
    let (db, admin) = setup().await;
    let token = created(&db, "ci").await;
    let taken = login_tokens(&db, create("token", "ci")).await;
    assert_eq!(taken.code, FAILED);
    assert!(taken.stdout.is_empty());
    assert!(!taken.stderr.contains(&token));
    for provider in ["github", "missing"] {
        let refused = login_tokens(&db, create(provider, "other")).await;
        assert_eq!(refused.code, REFUSED, "{provider}");
        assert!(refused.stdout.is_empty());
    }
    let empty = login_tokens(&db, create("token", "")).await;
    assert_eq!(empty.code, REFUSED);
    let count: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.login_tokens", &[])
        .await
        .expect("the table counts")
        .get(0);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn create_takes_the_maximum_expiry_and_refuses_one_day_more() {
    let (db, admin) = setup().await;
    let at_most = |name: &str, expires_in_days: u32| Request::Create {
        provider: "token".to_owned(),
        name: name.to_owned(),
        expires_in_days,
    };
    let longest = login_tokens(&db, at_most("longest", MAX_EXPIRES_IN_DAYS)).await;
    assert_eq!(longest.code, 0, "{}", longest.stderr);
    let lasts: bool = admin
        .query_one(
            "SELECT expires_at - created_at = interval '36500 days' \
             FROM mintswarm.login_tokens WHERE name = 'longest'",
            &[],
        )
        .await
        .expect("the token is stored")
        .get(0);
    assert!(lasts, "the token lasts the maximum");
    for days in [0, MAX_EXPIRES_IN_DAYS + 1, u32::MAX] {
        let refused = login_tokens(&db, at_most("past", days)).await;
        assert_eq!(refused.code, REFUSED, "{days}");
        assert!(refused.stdout.is_empty());
    }
}

#[tokio::test]
async fn revoke_and_remove_take_a_known_name_and_refuse_an_unknown_one() {
    let (db, admin) = setup().await;
    created(&db, "ci").await;
    for request in [
        Request::Revoke {
            name: "missing".to_owned(),
        },
        Request::Remove {
            name: "missing".to_owned(),
        },
    ] {
        let ran = login_tokens(&db, request).await;
        assert_eq!(ran.code, FAILED);
        assert!(ran.stdout.is_empty());
    }
    let revoked = login_tokens(
        &db,
        Request::Revoke {
            name: "ci".to_owned(),
        },
    )
    .await;
    assert_eq!(revoked.code, 0, "{}", revoked.stderr);
    assert!(revoked.stdout.is_empty());
    let listed = login_tokens(&db, Request::List).await;
    assert!(listed.stdout.ends_with("\trevoked\n"), "{}", listed.stdout);
    let removed = login_tokens(
        &db,
        Request::Remove {
            name: "ci".to_owned(),
        },
    )
    .await;
    assert_eq!(removed.code, 0, "{}", removed.stderr);
    let count: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.login_tokens", &[])
        .await
        .expect("the table counts")
        .get(0);
    assert_eq!(count, 0);
}

/// Logs in with the static token `token` and gives the session token.
async fn log_in(service: &AuthServiceImpl, token: &str) -> String {
    let grant = service
        .complete_login(tonic::Request::new(CompleteLoginRequest {
            provider: "token".to_owned(),
            client_kind: ClientKind::Cli as i32,
            host: "ci-runner".to_owned(),
            credentials: Some(Credentials::Token(Secret {
                value: token.to_owned(),
            })),
        }))
        .await
        .expect("the printed token logs in")
        .into_inner()
        .session
        .expect("a login returns its session");
    grant.token.expect("the grant carries its token").value
}

async fn get_session(service: &AuthServiceImpl, session: &str) -> Result<(), tonic::Status> {
    let mut request = tonic::Request::new(GetSessionRequest {});
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {session}").parse().expect("valid metadata"),
    );
    service.get_session(request).await.map(drop)
}

#[tokio::test]
async fn the_printed_token_logs_in_and_revoke_or_remove_ends_its_session() {
    let (db, _admin) = setup().await;
    let pool = host_pool(db.config()).expect("the pool builds");
    let service = AuthServiceImpl::new(pool, &providers());

    let token = created(&db, "ci").await;
    let session = log_in(&service, &token).await;
    assert!(get_session(&service, &session).await.is_ok());
    let revoked = login_tokens(
        &db,
        Request::Revoke {
            name: "ci".to_owned(),
        },
    )
    .await;
    assert_eq!(revoked.code, 0, "{}", revoked.stderr);
    let refused = get_session(&service, &session)
        .await
        .expect_err("the revoked token's session ends");
    assert_eq!(refused.code(), Code::Unauthenticated);

    let token = created(&db, "bot").await;
    let session = log_in(&service, &token).await;
    assert!(get_session(&service, &session).await.is_ok());
    let removed = login_tokens(
        &db,
        Request::Remove {
            name: "bot".to_owned(),
        },
    )
    .await;
    assert_eq!(removed.code, 0, "{}", removed.stderr);
    let refused = get_session(&service, &session)
        .await
        .expect_err("the removed token's session ends");
    assert_eq!(refused.code(), Code::Unauthenticated);
}
