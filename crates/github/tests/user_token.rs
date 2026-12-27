//! The envoy's user-token client against scripted local servers standing in for GitHub's web
//! host and its API: the device flow's start, single poll and wait loop with every OAuth error
//! class, the code exchange with and without a verifier or an expiry, refresh with its refusal
//! and its timeout, `GET /user`, the person's own membership, grant revocation with client
//! credentials, and redaction of every type's output and of the module's logs.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    Clock, DeviceAuthorisation, DevicePoll, Exhausted, Failure, GitHubUser, GrantRevocation,
    NEVER_EXPIRES, OwnMembership, PollSleep, REFRESH_TIMEOUT, RetryPolicy, SecretBytes, Token,
    UserTokenClient, UserTokenError, UserTokens,
};
use support::{Capture, Request, Responder};
use tokio::net::TcpListener;

const DEVICE_CODE: &str = include_str!("fixtures/user-token/device-code.json");
const ACCESS_TOKEN: &str = include_str!("fixtures/user-token/access-token.json");
const ACCESS_TOKEN_NO_EXPIRY: &str =
    include_str!("fixtures/user-token/access-token-no-expiry.json");
const REFRESHED_TOKEN: &str = include_str!("fixtures/user-token/refreshed-token.json");
const USER: &str = include_str!("fixtures/user-token/user.json");
const ACTIVE: &str = include_str!("fixtures/cla/org-membership-active.json");
const PENDING: &str = include_str!("fixtures/cla/org-membership-pending.json");

const CLIENT_ID: &str = "Iv23liEnv0yClient";
const CLIENT_SECRET: &str = "envoy-s3cret-V4lue";
/// `CLIENT_ID:CLIENT_SECRET` in base64, as HTTP Basic credentials carry it.
const BASIC: &str = "Basic SXYyM2xpRW52MHlDbGllbnQ6ZW52b3ktczNjcmV0LVY0bHVl";
/// The fixed time of the tests' clock.
const NOW: u64 = 1_800_000_000;

/// The device code in the device-code fixture.
const FIXTURE_DEVICE_CODE: &str = "3584d83530557fdd1f46af8289938c8ef79f9dc5";
const FIXTURE_ACCESS: &str = "ghu_16C7e42F292c6912E7710c838347Ae178B4a";
const FIXTURE_REFRESH: &str =
    "ghr_1B4a2e77838347a7E420ce178F2E7c6912E169246c34E1ccbF66C46812d16D5B1A9Dc86A1498";

fn oauth_error(code: &str) -> String {
    format!(
        r#"{{"error":"{code}","error_description":"described","error_uri":"https://docs.github.com"}}"#
    )
}

/// A settable clock at [`NOW`].
fn clock() -> (Clock, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(NOW));
    let read = Arc::clone(&now);
    (Clock::from_fn(move || read.load(Ordering::SeqCst)), now)
}

/// A sleep that records each wait and returns at once.
fn recording_sleep() -> (PollSleep, Arc<Mutex<Vec<Duration>>>) {
    let waits = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&waits);
    let sleep = PollSleep::from_fn(move |wait| {
        recorded.lock().unwrap().push(wait);
        std::future::ready(())
    });
    (sleep, waits)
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

/// A client with both bases on `web` and `api`, no secret, the fixed clock and a recording
/// sleep. Every client the tests build comes from here, after the capture is installed.
fn client_on(web: &str, api: &str) -> UserTokenClient {
    capture();
    UserTokenClient::new(web, api, CLIENT_ID)
        .unwrap()
        .with_clock(clock().0)
        .with_sleep(recording_sleep().0)
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn client(responder: &Responder) -> UserTokenClient {
    client_on(&responder.base, &responder.base)
}

fn with_secret(client: UserTokenClient) -> UserTokenClient {
    client.with_client_secret(SecretBytes::new(CLIENT_SECRET.as_bytes().to_vec()))
}

/// The fields of a form body, percent-decoded, in order.
fn form(request: &Request) -> Vec<(String, String)> {
    fn decode(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => out.push(b' '),
                b'%' => {
                    out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                    i += 2;
                }
                byte => out.push(byte),
            }
            i += 1;
        }
        String::from_utf8(out).unwrap()
    }
    request
        .body
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap();
            (decode(name), decode(value))
        })
        .collect()
}

fn field(request: &Request, name: &str) -> Option<String> {
    form(request)
        .into_iter()
        .find(|(field, _)| field == name)
        .map(|(_, value)| value)
}

fn names(request: &Request) -> Vec<String> {
    form(request).into_iter().map(|(name, _)| name).collect()
}

/// A device authorisation started against `responder` by `client`.
async fn started(responder: &Responder, client: &UserTokenClient) -> DeviceAuthorisation {
    responder.reply(200, DEVICE_CODE);
    client.start_device().await.unwrap()
}

#[tokio::test]
async fn device_start_returns_code_url_and_interval() {
    let responder = Responder::start().await;
    let device = started(&responder, &client(&responder)).await;
    assert_eq!(device.user_code, "WDJB-MJHT");
    assert_eq!(device.verification_uri, "https://github.com/login/device");
    assert_eq!(device.interval, Duration::from_secs(5));
    assert_eq!(device.expires_at, NOW + 900);
    assert_eq!(device.device_code.expose(), FIXTURE_DEVICE_CODE);
    assert_eq!(device.device_code.expires_at(), NOW + 900);
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/login/device/code");
    assert_eq!(requests[0].header("accept"), Some("application/json"));
    assert_eq!(
        form(&requests[0]),
        vec![("client_id".to_owned(), CLIENT_ID.to_owned())]
    );
}

#[tokio::test]
async fn poll_pending_slow_down_and_granted() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let device = started(&responder, &client).await;
    responder.reply(200, oauth_error("authorization_pending"));
    responder.reply(
        200,
        r#"{"error":"slow_down","error_description":"slow","interval":10}"#,
    );
    responder.reply(200, oauth_error("slow_down"));
    responder.reply(200, ACCESS_TOKEN);
    assert!(matches!(
        client.poll_device(&device).await.unwrap(),
        DevicePoll::Pending
    ));
    assert!(matches!(
        client.poll_device(&device).await.unwrap(),
        DevicePoll::SlowDown { interval: Some(interval) } if interval == Duration::from_secs(10)
    ));
    assert!(matches!(
        client.poll_device(&device).await.unwrap(),
        DevicePoll::SlowDown { interval: None }
    ));
    let DevicePoll::Granted(tokens) = client.poll_device(&device).await.unwrap() else {
        panic!("not granted");
    };
    assert_eq!(tokens.access().expose(), FIXTURE_ACCESS);
    let requests = responder.requests();
    for poll in &requests[1..] {
        assert_eq!(poll.path, "/login/oauth/access_token");
        assert_eq!(field(poll, "client_id").as_deref(), Some(CLIENT_ID));
        assert_eq!(
            field(poll, "device_code").as_deref(),
            Some(FIXTURE_DEVICE_CODE)
        );
        assert_eq!(
            field(poll, "grant_type").as_deref(),
            Some("urn:ietf:params:oauth:grant-type:device_code")
        );
    }
}

/// Whether an error is of the class a case expects.
type IsClass = fn(&UserTokenError) -> bool;

#[tokio::test]
async fn poll_error_classes() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let device = started(&responder, &client).await;
    let cases: [(u16, &str, IsClass); 6] = [
        (200, "expired_token", |e| {
            matches!(e, UserTokenError::DeviceExpired)
        }),
        (200, "access_denied", |e| {
            matches!(e, UserTokenError::AccessDenied)
        }),
        (400, "device_flow_disabled", |e| {
            matches!(e, UserTokenError::DeviceFlowDisabled)
        }),
        (200, "incorrect_client_credentials", |e| {
            matches!(e, UserTokenError::IncorrectClientCredentials)
        }),
        (200, "incorrect_device_code", |e| {
            matches!(e, UserTokenError::IncorrectDeviceCode)
        }),
        (
            200,
            "unsupported_grant_type",
            |e| matches!(e, UserTokenError::Refused { code } if code == "unsupported_grant_type"),
        ),
    ];
    for (status, code, is_class) in cases {
        responder.reply(status, oauth_error(code));
        let error = client.poll_device(&device).await.unwrap_err();
        assert!(is_class(&error), "{code} gave {error:?}");
    }
}

#[tokio::test]
async fn device_flow_disabled_at_start_is_its_own_class() {
    let responder = Responder::start().await;
    responder.reply(400, oauth_error("device_flow_disabled"));
    let error = client(&responder).start_device().await.unwrap_err();
    assert!(
        matches!(error, UserTokenError::DeviceFlowDisabled),
        "{error:?}"
    );
}

#[tokio::test]
async fn wait_follows_interval_and_slow_down() {
    let responder = Responder::start().await;
    let (sleep, waits) = recording_sleep();
    let client = client(&responder).with_sleep(sleep);
    let device = started(&responder, &client).await;
    responder.reply(200, oauth_error("slow_down"));
    responder.reply(200, oauth_error("authorization_pending"));
    responder.reply(200, ACCESS_TOKEN);
    let tokens = client.wait_for_device(&device).await.unwrap();
    assert_eq!(tokens.access().expose(), FIXTURE_ACCESS);
    let seconds: Vec<u64> = waits
        .lock()
        .unwrap()
        .iter()
        .map(Duration::as_secs)
        .collect();
    assert_eq!(seconds, [5, 10, 10]);
    assert_eq!(responder.requests().len(), 4);
}

#[tokio::test]
async fn wait_takes_the_interval_github_names() {
    let responder = Responder::start().await;
    let (sleep, waits) = recording_sleep();
    let client = client(&responder).with_sleep(sleep);
    let device = started(&responder, &client).await;
    responder.reply(200, r#"{"error":"slow_down","interval":17}"#);
    responder.reply(200, ACCESS_TOKEN);
    client.wait_for_device(&device).await.unwrap();
    let seconds: Vec<u64> = waits
        .lock()
        .unwrap()
        .iter()
        .map(Duration::as_secs)
        .collect();
    assert_eq!(seconds, [5, 17]);
}

#[tokio::test]
async fn wait_ends_on_a_declined_authorisation() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let device = started(&responder, &client).await;
    responder.reply(200, oauth_error("authorization_pending"));
    responder.reply(200, oauth_error("access_denied"));
    let error = client.wait_for_device(&device).await.unwrap_err();
    assert!(matches!(error, UserTokenError::AccessDenied), "{error:?}");
}

#[tokio::test]
async fn wait_stops_at_expiry() {
    let responder = Responder::start().await;
    let (clock, now) = clock();
    let client = client(&responder).with_clock(clock);
    let device = started(&responder, &client).await;
    now.store(device.expires_at, Ordering::SeqCst);
    let error = client.wait_for_device(&device).await.unwrap_err();
    assert!(matches!(error, UserTokenError::DeviceExpired), "{error:?}");
    assert_eq!(responder.requests().len(), 1, "no poll after the expiry");
}

#[tokio::test]
async fn wait_stops_when_the_code_expires_during_a_sleep() {
    let responder = Responder::start().await;
    let (clock, now) = clock();
    let expiry = NOW + 900;
    let sleep = PollSleep::from_fn(move |_| {
        now.store(expiry, Ordering::SeqCst);
        std::future::ready(())
    });
    let client = client(&responder).with_clock(clock).with_sleep(sleep);
    let device = started(&responder, &client).await;
    let error = client.wait_for_device(&device).await.unwrap_err();
    assert!(matches!(error, UserTokenError::DeviceExpired), "{error:?}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn device_flow_needs_only_the_client_id() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let device = started(&responder, &client).await;
    responder.reply(200, oauth_error("authorization_pending"));
    responder.reply(200, ACCESS_TOKEN);
    client.wait_for_device(&device).await.unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(request.header("authorization"), None);
        assert!(!names(request).contains(&"client_secret".to_owned()));
    }
    assert_eq!(names(&requests[0]), ["client_id"]);
    for poll in &requests[1..] {
        assert_eq!(names(poll), ["client_id", "device_code", "grant_type"]);
    }
}

#[tokio::test]
async fn web_and_api_bases_are_separate() {
    let web = Responder::start().await;
    let api = Responder::start().await;
    let client = with_secret(client_on(&web.base, &api.base));
    web.reply(200, DEVICE_CODE);
    client.start_device().await.unwrap();
    api.reply(200, USER);
    let access = Token::new(FIXTURE_ACCESS.to_owned(), 0);
    client.user(&access).await.unwrap();
    api.reply(204, "");
    client.revoke_grant(&access).await.unwrap();
    let web_paths: Vec<String> = web.requests().into_iter().map(|r| r.path).collect();
    let api_paths: Vec<String> = api.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(web_paths, ["/login/device/code"]);
    assert_eq!(
        api_paths,
        ["/user", format!("/applications/{CLIENT_ID}/grant").as_str()]
    );
}

#[tokio::test]
async fn exchange_sends_secret_and_verifier() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    responder.reply(200, ACCESS_TOKEN);
    let code = SecretBytes::new(b"c0de-from-redirect".to_vec());
    let verifier = SecretBytes::new(b"v3rifier-abcdefghijklmnopqrstuvwxyz-0123456789".to_vec());
    let tokens = client
        .exchange_code(&code, Some(&verifier), Some("https://plane.example/link"))
        .await
        .unwrap();
    assert_eq!(tokens.access().expose(), FIXTURE_ACCESS);
    assert_eq!(tokens.access_expires_at(), Some(NOW + 28_800));
    assert_eq!(tokens.access().expires_at(), NOW + 28_800);
    let refresh = tokens.refresh().unwrap();
    assert_eq!(refresh.expose(), FIXTURE_REFRESH);
    assert_eq!(refresh.expires_at(), NOW + 15_897_600);
    let request = &responder.requests()[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/login/oauth/access_token");
    assert_eq!(field(request, "client_id").as_deref(), Some(CLIENT_ID));
    assert_eq!(
        field(request, "client_secret").as_deref(),
        Some(CLIENT_SECRET)
    );
    assert_eq!(
        field(request, "code").as_deref(),
        Some("c0de-from-redirect")
    );
    assert_eq!(
        field(request, "code_verifier").as_deref(),
        Some("v3rifier-abcdefghijklmnopqrstuvwxyz-0123456789")
    );
    assert_eq!(
        field(request, "redirect_uri").as_deref(),
        Some("https://plane.example/link")
    );
}

#[tokio::test]
async fn exchange_without_verifier_omits_it() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    responder.reply(200, ACCESS_TOKEN);
    let code = SecretBytes::new(b"c0de".to_vec());
    client.exchange_code(&code, None, None).await.unwrap();
    let request = &responder.requests()[0];
    assert_eq!(names(request), ["client_id", "client_secret", "code"]);
}

#[tokio::test]
async fn exchange_without_expiry_has_no_refresh_token() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    responder.reply(200, ACCESS_TOKEN_NO_EXPIRY);
    let code = SecretBytes::new(b"c0de".to_vec());
    let tokens = client.exchange_code(&code, None, None).await.unwrap();
    assert_eq!(tokens.access_expires_at(), None);
    assert!(tokens.refresh().is_none());
    assert_eq!(tokens.access().expires_at(), NEVER_EXPIRES);
}

#[tokio::test]
async fn a_refused_exchange_is_refused() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    responder.reply(200, oauth_error("bad_verification_code"));
    let code = SecretBytes::new(b"c0de".to_vec());
    let error = client.exchange_code(&code, None, None).await.unwrap_err();
    assert!(
        matches!(&error, UserTokenError::Refused { code } if code == "bad_verification_code"),
        "{error:?}"
    );
}

#[tokio::test]
async fn exchange_and_revocation_without_secret_send_nothing() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let code = SecretBytes::new(b"c0de".to_vec());
    let token = Token::new(FIXTURE_REFRESH.to_owned(), 0);
    assert!(matches!(
        client.exchange_code(&code, None, None).await,
        Err(UserTokenError::NoClientSecret)
    ));
    assert!(matches!(
        client.revoke_grant(&token).await,
        Err(UserTokenError::NoClientSecret)
    ));
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn refresh_returns_new_pair() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    responder.reply(200, REFRESHED_TOKEN);
    let old = Token::new(FIXTURE_REFRESH.to_owned(), NOW + 100);
    let tokens = client.refresh(&old).await.unwrap();
    assert_eq!(
        tokens.access().expose(),
        "ghu_R3fr3sh3dE42F292c6912E7710c838347Ae1"
    );
    assert_eq!(tokens.access_expires_at(), Some(NOW + 28_800));
    let refresh = tokens.refresh().unwrap();
    assert_ne!(refresh.expose(), FIXTURE_REFRESH);
    assert_eq!(refresh.expires_at(), NOW + 15_897_600);
    let request = &responder.requests()[0];
    assert_eq!(request.path, "/login/oauth/access_token");
    assert_eq!(
        field(request, "grant_type").as_deref(),
        Some("refresh_token")
    );
    assert_eq!(
        field(request, "refresh_token").as_deref(),
        Some(FIXTURE_REFRESH)
    );
    assert_eq!(field(request, "client_id").as_deref(), Some(CLIENT_ID));
    assert_eq!(
        field(request, "client_secret").as_deref(),
        Some(CLIENT_SECRET)
    );
}

#[tokio::test]
async fn refresh_without_secret_omits_it() {
    // A device-flow pair refreshes without the client secret.
    let responder = Responder::start().await;
    responder.reply(200, REFRESHED_TOKEN);
    let old = Token::new(FIXTURE_REFRESH.to_owned(), NOW + 100);
    let tokens = client(&responder).refresh(&old).await.unwrap();
    assert_eq!(
        tokens.access().expose(),
        "ghu_R3fr3sh3dE42F292c6912E7710c838347Ae1"
    );
    let request = &responder.requests()[0];
    assert_eq!(names(request), ["client_id", "grant_type", "refresh_token"]);
    assert_eq!(
        field(request, "refresh_token").as_deref(),
        Some(FIXTURE_REFRESH)
    );
}

#[tokio::test]
async fn refused_refresh_is_refused() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    responder.reply(200, oauth_error("bad_refresh_token"));
    let old = Token::new(FIXTURE_REFRESH.to_owned(), 0);
    let error = client.refresh(&old).await.unwrap_err();
    assert!(
        matches!(&error, UserTokenError::Refused { code } if code == "bad_refresh_token"),
        "{error:?}"
    );
    assert_eq!(responder.requests().len(), 1, "a refresh is sent once");
}

#[tokio::test]
async fn stalled_refresh_times_out() {
    // A listener that accepts connections and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let client =
        with_secret(client_on(&base, &base)).with_refresh_timeout(Duration::from_millis(200));
    let old = Token::new(FIXTURE_REFRESH.to_owned(), 0);
    let error = client.refresh(&old).await.unwrap_err();
    assert!(matches!(error, UserTokenError::Timeout { .. }), "{error:?}");
}

#[test]
fn refresh_timeout_defaults_to_ten_seconds() {
    assert_eq!(REFRESH_TIMEOUT, Duration::from_secs(10));
    let client =
        UserTokenClient::new("http://127.0.0.1:9", "http://127.0.0.1:9", CLIENT_ID).unwrap();
    assert_eq!(client.refresh_timeout(), REFRESH_TIMEOUT);
    let shorter = client.with_refresh_timeout(Duration::from_millis(200));
    assert_eq!(shorter.refresh_timeout(), Duration::from_millis(200));
}

#[tokio::test]
async fn user_returns_id_and_login() {
    let responder = Responder::start().await;
    responder.reply(200, USER);
    let access = Token::new(FIXTURE_ACCESS.to_owned(), 0);
    let user = client(&responder).user(&access).await.unwrap();
    assert_eq!(
        user,
        GitHubUser {
            id: 583_231,
            login: Login("octocat".to_owned()),
        }
    );
    let request = &responder.requests()[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/user");
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {FIXTURE_ACCESS}").as_str())
    );
}

#[tokio::test]
async fn a_refused_user_token_is_unauthorised() {
    let responder = Responder::start().await;
    responder.reply(401, r#"{"message":"Bad credentials"}"#);
    let access = Token::new(FIXTURE_ACCESS.to_owned(), 0);
    let error = client(&responder).user(&access).await.unwrap_err();
    assert!(
        matches!(error, UserTokenError::Unauthorised { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn own_membership_once_reads_once_and_is_cut_off_at_the_refresh_timeout() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let access = Token::new(FIXTURE_ACCESS.to_owned(), 0);
    responder.reply(200, ACTIVE);
    assert_eq!(
        client.own_membership_once(&access, "acme").await.unwrap(),
        OwnMembership::Member
    );
    responder.reply(404, r#"{"message":"Not Found"}"#);
    assert_eq!(
        client.own_membership_once(&access, "acme").await.unwrap(),
        OwnMembership::NotMember
    );
    // The client retries its other reads twice; this one is sent once.
    responder.reply(502, "");
    responder.reply(200, ACTIVE);
    assert!(client.own_membership_once(&access, "acme").await.is_err());
    assert_eq!(responder.requests().len(), 3);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let stalled = client_on(&base, &base).with_refresh_timeout(Duration::from_millis(200));
    let started = std::time::Instant::now();
    assert!(stalled.own_membership_once(&access, "acme").await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn own_membership_states() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let access = Token::new(FIXTURE_ACCESS.to_owned(), 0);
    responder.reply(200, ACTIVE);
    assert_eq!(
        client.own_membership(&access, "acme").await.unwrap(),
        OwnMembership::Member
    );
    responder.reply(200, PENDING);
    assert_eq!(
        client.own_membership(&access, "acme").await.unwrap(),
        OwnMembership::NotMember
    );
    responder.reply(404, r#"{"message":"Not Found"}"#);
    assert_eq!(
        client.own_membership(&access, "acme").await.unwrap(),
        OwnMembership::NotMember
    );
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let error = client.own_membership(&access, "acme").await.unwrap_err();
    assert!(
        matches!(error, UserTokenError::Forbidden { .. }),
        "{error:?}"
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(request.path, "/user/memberships/orgs/acme");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {FIXTURE_ACCESS}").as_str())
        );
    }
    let error = client
        .own_membership(&access, "acme/../x")
        .await
        .unwrap_err();
    assert!(
        matches!(error, UserTokenError::InvalidName { .. }),
        "{error:?}"
    );
    assert_eq!(
        responder.requests().len(),
        4,
        "an invalid name sends nothing"
    );
}

#[tokio::test]
async fn revoke_grant_uses_client_credentials() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    let access = Token::new(FIXTURE_ACCESS.to_owned(), 0);
    responder.reply(204, "");
    responder.reply(404, r#"{"message":"Not Found"}"#);
    responder.reply(401, r#"{"message":"Bad credentials"}"#);
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    assert_eq!(
        client.revoke_grant(&access).await.unwrap(),
        GrantRevocation::Revoked
    );
    assert_eq!(
        client.revoke_grant(&access).await.unwrap(),
        GrantRevocation::NotFound
    );
    let error = client.revoke_grant(&access).await.unwrap_err();
    assert!(
        matches!(error, UserTokenError::IncorrectClientCredentials),
        "{error:?}"
    );
    let error = client.revoke_grant(&access).await.unwrap_err();
    assert!(
        matches!(error, UserTokenError::ValidationFailed { .. }),
        "{error:?}"
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 4, "each revocation is sent once");
    for request in &requests {
        assert_eq!(request.method, "DELETE");
        assert_eq!(request.path, format!("/applications/{CLIENT_ID}/grant"));
        assert_eq!(request.header("authorization"), Some(BASIC));
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body, serde_json::json!({ "access_token": FIXTURE_ACCESS }));
    }
}

/// Every secret value a test hands the client or GitHub sends it.
const MARKERS: [&str; 6] = [
    CLIENT_SECRET,
    FIXTURE_DEVICE_CODE,
    FIXTURE_ACCESS,
    FIXTURE_REFRESH,
    "c0de-from-redirect",
    "v3rifier-m4rker",
];

fn assert_hidden(text: &str) {
    for marker in MARKERS {
        assert!(!text.contains(marker), "{text} shows {marker}");
    }
}

fn assert_debug_hidden(value: &impl std::fmt::Debug) {
    assert_hidden(&format!("{value:?}"));
    assert_hidden(&format!("{value:#?}"));
}

#[tokio::test]
async fn no_output_shows_a_secret() {
    let responder = Responder::start().await;
    let client = with_secret(client(&responder));
    assert_debug_hidden(&client);
    let device = started(&responder, &client).await;
    assert_debug_hidden(&device);
    responder.reply(200, oauth_error("authorization_pending"));
    responder.reply(200, oauth_error("slow_down"));
    responder.reply(200, ACCESS_TOKEN);
    for _ in 0..3 {
        let poll = client.poll_device(&device).await.unwrap();
        assert_debug_hidden(&poll);
    }
    responder.reply(200, ACCESS_TOKEN);
    let tokens: UserTokens = client
        .exchange_code(
            &SecretBytes::new(b"c0de-from-redirect".to_vec()),
            Some(&SecretBytes::new(b"v3rifier-m4rker".to_vec())),
            None,
        )
        .await
        .unwrap();
    assert_debug_hidden(&tokens);
    responder.reply(200, USER);
    assert_debug_hidden(&client.user(tokens.access()).await.unwrap());
    responder.reply(200, ACTIVE);
    assert_debug_hidden(
        &client
            .own_membership(tokens.access(), "acme")
            .await
            .unwrap(),
    );
    responder.reply(204, "");
    assert_debug_hidden(&client.revoke_grant(tokens.access()).await.unwrap());
    responder.reply(401, r#"{"message":"Bad credentials"}"#);
    let error = client.revoke_grant(tokens.access()).await.unwrap_err();
    assert_debug_hidden(&error);
    let endpoint = || "POST /login/oauth/access_token".to_owned();
    let errors = [
        UserTokenError::DeviceExpired,
        UserTokenError::AccessDenied,
        UserTokenError::DeviceFlowDisabled,
        UserTokenError::IncorrectClientCredentials,
        UserTokenError::IncorrectDeviceCode,
        UserTokenError::Refused {
            code: "bad_refresh_token".to_owned(),
        },
        UserTokenError::Timeout {
            endpoint: endpoint(),
        },
        UserTokenError::Unauthorised {
            endpoint: endpoint(),
        },
        UserTokenError::Forbidden {
            endpoint: endpoint(),
        },
        UserTokenError::NoClientSecret,
        UserTokenError::InvalidName {
            value: "a/b".to_owned(),
        },
        UserTokenError::Transport {
            endpoint: endpoint(),
        },
        UserTokenError::Unexpected {
            endpoint: endpoint(),
            status: 500,
        },
        UserTokenError::ValidationFailed {
            endpoint: endpoint(),
        },
        UserTokenError::Exhausted(Exhausted {
            endpoint: "GET /user".to_owned(),
            attempts: 2,
            last: Failure::Timeout,
        }),
    ];
    for error in &errors {
        assert_debug_hidden(error);
        assert_hidden(&error.to_string());
    }
    let lines = capture().lines();
    assert!(!lines.is_empty(), "the client logs its calls");
    for line in &lines {
        assert_hidden(line);
    }
}

#[test]
fn the_authorise_url_carries_the_redirect_state_and_challenge() {
    let client = client_on("https://ghe.example.test:8443/", "https://api.example.test");
    assert!(!client.has_client_secret());
    assert!(
        with_secret(client_on(
            "https://ghe.example.test",
            "https://api.example.test"
        ))
        .has_client_secret()
    );
    let redirect = "https://plane.example.test:8443/auth/github/callback";
    let url = client
        .authorise_url(redirect, "state value&x", "challenge-abc")
        .expect("a URL");
    let parsed = reqwest::Url::parse(&url).expect("parses");
    assert_eq!(parsed.scheme(), "https");
    assert_eq!(parsed.host_str(), Some("ghe.example.test"));
    assert_eq!(parsed.port(), Some(8443));
    assert_eq!(parsed.path(), "/login/oauth/authorize");
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("client_id", CLIENT_ID),
            ("redirect_uri", redirect),
            ("state", "state value&x"),
            ("code_challenge", "challenge-abc"),
            ("code_challenge_method", "S256"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
    );
}
