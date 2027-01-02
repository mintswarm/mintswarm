//! The HTTP edge's `/auth/` routes end to end, with `--features pg-tests`: a test database, a
//! scripted local GitHub, the edge's router on a listener of its own as `serve` merges it into
//! `listen`, and the API listener `serve::host` serves with the session cookie. It covers the
//! start route's `return_to` refusals and its authorise redirect on a non-default public origin,
//! every refused callback changing no session, a successful callback with its cookies, its
//! redirect to the stored `return_to` and the GitHub link it writes, a fresh sign-in returning
//! to its stored path with the session cookie kept and the window open, the CSRF header on a
//! cookie-carrying write, the `AuthService` RPCs reachable over HTTP, `GetLink` and `Unlink`
//! over HTTP, `BeginHostConfirm` over HTTP binding its code to the calling session,
//! `ListProviders` naming the provider's kind in HTTP JSON, a scan of every response for the
//! session token and the user tokens, the web device fallback with its credentialed
//! CORS, a refused foreign origin, the insecure-origin refusal and the `503` before the API
//! services resolve, and the oidc routes: their callback refusing each pre-session case as the
//! github callback does, a sign-in through a fake issuer, and an oidc fresh sign-in returning to
//! its stored path with the session cookie kept and the window open, and the proxy start route:
//! its refusal of a header from an untrusted peer and of a value the value rule refuses, a
//! trusted sign-in whose session the API listener admits only with the header, and a proxy
//! session's refused oidc fresh sign-in leaving it admitted. The edge and the API listener are
//! served with the connection's peer address, `127.0.0.1`. No real credential or network is
//! used.

#![cfg(feature = "pg-tests")]

use std::collections::BTreeMap;
use std::future::IntoFuture as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::{PlaneConfig, Trust, load_plane_config};
use mintswarm_core::auth_service::web::CookieNames;
use mintswarm_core::auth_service::{
    AuthServiceImpl, GitHubLinks, IssuerHttp, OidcLogin, system_clock,
};
use mintswarm_core::ext::PgSecretStore;
use mintswarm_core::intake::KeeperFilers;
use mintswarm_core::migrations;
use mintswarm_core::plane;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::oidc_issuer::{CLIENT_ID, ClientAuth, FakeIssuer, TokenSpec};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{MemoryWatchLog, ProjectAdmission, ProjectSenders, Retention, Senders};
use mintswarm_domain::auth::TokenHash;
use mintswarm_domain::hosting::GitHost;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::user_token;
use mintswarm_github::{RetryPolicy, SecretBytes, UserTokenClient};
use mintswarm_server::auth_edge::{self, Edge};
use mintswarm_server::serve::{ApiListener, api_services, github_login, host, proxy_providers};
use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind};
use mintswarm_transcode::AllowedOrigin;
use reqwest::header::{HeaderMap, SET_COOKIE};
use reqwest::{Method, redirect};
use tokio_postgres::{Client, NoTls};

/// The non-default public origin of the redirect tests.
const ORIGIN: &str = "https://plane.example.test:8443";
/// The web UI's origin, allowed with `--api-origin`.
const UI: &str = "http://localhost:5173";
/// The CSRF header.
const CSRF: &str = "x-mintswarm-csrf";
/// A device flow GitHub starts with a one-second interval, so the test waits only that long.
const DEVICE_CODE: &str = r#"{"device_code": "3584d83530557fdd1f46af8289938c8ef79f9dc5", "user_code": "WDJB-MJHT", "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 1}"#;
/// GitHub's answer to a poll before the person has authorised.
const PENDING: &str = r#"{"error": "authorization_pending"}"#;
/// How long a test waits for a listener.
const DEADLINE: Duration = Duration::from_secs(10);
/// The SecretStore's test key: the base64 of 32 zero bytes.
const STORE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// The access and refresh tokens of `access-token.json`.
fn fixture_tokens() -> [String; 2] {
    let body: serde_json::Value =
        serde_json::from_str(user_token::ACCESS_TOKEN).expect("the fixture parses");
    ["access_token", "refresh_token"].map(|key| {
        body[key]
            .as_str()
            .expect("the fixture holds the token")
            .to_owned()
    })
}

/// A served edge and API listener over one database and one scripted GitHub.
struct World {
    _db: TestDatabase,
    admin: Client,
    github: Responder,
    /// The oidc provider `sso`'s issuer, when the world serves one.
    issuer: Option<FakeIssuer>,
    /// The edge's listener, standing in for `listen`.
    edge: SocketAddr,
    /// The API listener.
    api: SocketAddr,
    names: CookieNames,
    receiver: Receiver,
    hosted: tokio::task::JoinHandle<Result<(), mintswarm_server::serve::ServeError>>,
}

/// The proxy providers of a proxy world: `proxy`, whose `X-Forwarded-User` is trusted from
/// the tests' own peer, and `elsewhere`, whose `X-Remote-User` is trusted only from an address
/// the tests never connect from.
const PROXIES: &str = "  proxy:\n    kind: proxy\n    header: X-Forwarded-User\n    trusted_proxies: [127.0.0.1]\n  elsewhere:\n    kind: proxy\n    header: X-Remote-User\n    trusted_proxies: [192.0.2.1]\n";

/// The settings of a plane on `origin`, serving one github provider admitting `octocat`, with
/// GitHub on `github`, with an oidc provider `sso` of `issuer` admitting the group `staff` as a
/// public client when `issuer` holds, and with [`PROXIES`] when `proxies` holds.
fn config(origin: &str, github: &str, issuer: Option<&str>, proxies: bool) -> PlaneConfig {
    let mut oidc = issuer.map_or_else(String::new, |issuer| {
        format!(
            "  sso:\n    kind: oidc\n    issuer: {issuer}\n    client_id: {CLIENT_ID}\n    admission:\n      claims:\n        groups: [staff]\n"
        )
    });
    if proxies {
        oidc.push_str(PROXIES);
    }
    load_plane_config(
        &format!(
            "listen: 127.0.0.1:0\ndatabase:\n  url: postgres://127.0.0.1:1/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\ninstallation:\n  public_origin: {origin}\nproviders:\n  github:\n    kind: github\n    admission:\n      logins: [octocat]\n{oidc}apps:\n  sign-in:\n    slug: acme\n    id: 103\n    client_id: Iv23liAcme\ngithub:\n  api: {github}\n  web: {github}\n"
        ),
        |_| None,
    )
    .expect("the settings load")
}

async fn queue_on(db: &TestDatabase) -> PgJobQueue {
    plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
        .expect("the pool settings are valid")
        .await
}

/// Serves a plane on `origin`, with the sign-in App's client secret when `secret` holds.
async fn world(origin: &str, secret: bool) -> World {
    world_on(origin, secret, None, false).await
}

/// Serves a plane on `origin` with the sign-in App's client secret and [`PROXIES`], and with an
/// oidc provider `sso` of a fake issuer when `oidc` holds.
async fn proxy_world(origin: &str, oidc: bool) -> World {
    let issuer = oidc.then(|| FakeIssuer::start(false, ClientAuth::Public));
    world_on(origin, true, issuer, true).await
}

/// Serves a plane on `origin` with the sign-in App's client secret, and an oidc provider `sso`
/// of a fake issuer, which the world holds.
async fn oidc_world(origin: &str) -> World {
    world_on(
        origin,
        true,
        Some(FakeIssuer::start(false, ClientAuth::Public)),
        false,
    )
    .await
}

/// Serves a plane on `origin`, with the sign-in App's client secret when `secret` holds, an
/// oidc provider of `issuer` when it holds, and [`PROXIES`] when `proxies` holds.
async fn world_on(origin: &str, secret: bool, issuer: Option<FakeIssuer>, proxies: bool) -> World {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let github = Responder::start().await;
    let config = config(
        origin,
        &github.base,
        issuer.as_ref().map(FakeIssuer::issuer),
        proxies,
    );
    let queue = queue_on(&db).await;
    let login = github_login(&config, None)
        .expect("the github login builds")
        .expect("a github provider is served")
        .on(&queue);
    let pool = queue.pool().clone();
    let mut services = api_services(
        queue,
        ProjectAdmission::default(),
        GitHost::default(),
        KeeperFilers::new(
            "http://127.0.0.1:9",
            RetryPolicy::default(),
            BTreeMap::new(),
        ),
        &config.providers,
        Some(login.clone()),
    );
    if issuer.is_some() {
        services.auth = AuthServiceImpl::serving_oidc(
            pool,
            &config.providers,
            Some(login),
            OidcLogin::new(IssuerHttp::new().expect("the client builds")),
            system_clock(),
        );
    }
    // `serve` reads the client secret from the SecretStore; here the client is built with it.
    let code_client = secret.then(|| {
        Arc::new(
            UserTokenClient::new(&github.base, &github.base, "Iv23liAcme")
                .expect("the client builds")
                .with_client_secret(SecretBytes::new(b"client-secret".to_vec())),
        )
    });
    let store = PgSecretStore::open(
        &mintswarm_config::SecretStoreSettings {
            key: mintswarm_config::KeySource::Given(mintswarm_config::Secret::new(STORE_KEY)),
        },
        &mintswarm_github::Tools::default(),
        Err(mintswarm_github::KeyStoreError::NoHome),
    )
    .await
    .expect("the test key opens the store");
    services.auth = services
        .auth
        .with_links(GitHubLinks::new(store, 103, code_client.clone()));
    let names = CookieNames::of(&config.installation);
    let origins = vec![UI.parse::<AllowedOrigin>().expect("an origin")];
    let proxies = proxy_providers(&config.providers);
    let edge = Edge::pending(&config.installation.public_origin, &origins, names)
        .with_proxies(proxies.clone());
    edge.serve(
        services
            .auth
            .web_sign_in(config.installation.clone(), code_client),
    );
    let edge_listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let edge_addr = edge_listener.local_addr().expect("bound");
    // Served with the peer address, as `serve` serves `listen`.
    tokio::spawn(
        axum::serve(
            edge_listener,
            auth_edge::router(edge).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .into_future(),
    );

    let secret = Secret::new(b"an auth edge test secret".to_vec()).expect("a secret");
    let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
    let api_listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let api = api_listener.local_addr().expect("bound");
    let senders = ProjectSenders::new(
        Senders::new(&Trust::default(), Vec::new()),
        ProjectRoutes::new(&[]).expect("no repository is shared"),
    );
    let hosted = tokio::spawn(host(
        Arc::new(MemoryWatchLog::new()),
        senders,
        deliveries,
        ApiListener::with_api(api_listener, async move { services })
            .with_origins(origins)
            .with_session_cookie(names.session)
            .with_proxy_headers(proxies.into_iter().map(|(_, proxy)| proxy).collect()),
        Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
        None,
        |_| {},
    ));
    World {
        _db: db,
        admin,
        github,
        issuer,
        edge: edge_addr,
        api,
        names,
        receiver,
        hosted,
    }
}

/// One answer: its status, headers and body.
#[derive(Debug)]
struct Reply {
    status: u16,
    headers: HeaderMap,
    body: String,
}

impl Reply {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }

    fn location(&self) -> &str {
        self.headers
            .get("location")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(str::to_owned)
            .collect()
    }

    /// The `Set-Cookie` of cookie `name`.
    fn set_cookie(&self, name: &str) -> Option<String> {
        self.set_cookies()
            .into_iter()
            .find(|cookie| cookie.starts_with(&format!("{name}=")))
    }

    /// The value cookie `name` is set to.
    fn cookie(&self, name: &str) -> Option<String> {
        let cookie = self.set_cookie(name)?;
        let value = cookie[name.len() + 1..].split(';').next()?.to_owned();
        (!value.is_empty()).then_some(value)
    }

    fn reason(&self) -> String {
        self.json()["details"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

async fn send(
    method: Method,
    url: String,
    headers: &[(&str, String)],
    body: Option<&str>,
) -> Reply {
    let client = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .build()
        .expect("the client builds");
    let mut request = client.request(method, url);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_owned());
    }
    let response = tokio::time::timeout(DEADLINE, request.send())
        .await
        .expect("answered in time")
        .expect("the request is answered");
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response.text().await.expect("the body reads");
    Reply {
        status,
        headers,
        body,
    }
}

/// Percent-encodes `text` for a query value.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// The query value `name` of `url`, percent-decoded.
fn query(url: &str, name: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    parsed
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

impl World {
    async fn edge_get(&self, path: &str, headers: &[(&str, String)]) -> Reply {
        send(
            Method::GET,
            format!("http://{}{path}", self.edge),
            headers,
            None,
        )
        .await
    }

    async fn edge_post(&self, path: &str, headers: &[(&str, String)]) -> Reply {
        send(
            Method::POST,
            format!("http://{}{path}", self.edge),
            headers,
            None,
        )
        .await
    }

    async fn api_call(&self, method: Method, path: &str, headers: &[(&str, String)]) -> Reply {
        let body = (method != Method::GET).then_some("{}");
        send(method, format!("http://{}{path}", self.api), headers, body).await
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the table counts its rows")
            .get(0)
    }

    fn token_requests(&self) -> usize {
        self.github
            .requests()
            .iter()
            .filter(|request| request.path == "/login/oauth/access_token")
            .count()
    }

    fn pre_cookie(&self, value: &str) -> (&'static str, String) {
        ("cookie", format!("{}={value}", self.names.pre_session))
    }

    fn session_cookie(&self, value: &str) -> (&'static str, String) {
        ("cookie", format!("{}={value}", self.names.session))
    }

    /// Starts a flow returning to `return_to`: the answer, the pre-session cookie and `state`.
    async fn start(&self, return_to: &str) -> (Reply, String, Option<String>) {
        let reply = self
            .edge_get(
                &format!("/auth/github/start?return_to={}", encode(return_to)),
                &[],
            )
            .await;
        assert_eq!(reply.status, 302, "{reply:?}");
        let cookie = reply
            .cookie(self.names.pre_session)
            .expect("the pre-session cookie is set");
        let state = query(reply.location(), "state");
        (reply, cookie, state)
    }

    /// Signs in through the redirect, returning to `/items/1`: the callback's answer and the
    /// session token.
    async fn sign_in(&self) -> (Reply, String) {
        self.sign_in_to("/items/1").await
    }

    /// Signs in through the redirect, returning to `return_to`.
    async fn sign_in_to(&self, return_to: &str) -> (Reply, String) {
        let (_, cookie, state) = self.start(return_to).await;
        let state = state.expect("the redirect carries a state");
        self.github.reply(200, user_token::ACCESS_TOKEN);
        self.github.reply(200, user_token::USER);
        let reply = self
            .edge_get(
                &format!(
                    "/auth/github/callback?code=the-code&state={}&return_to={}",
                    encode(&state),
                    encode("//evil.example")
                ),
                &[self.pre_cookie(&cookie)],
            )
            .await;
        assert_eq!(reply.status, 302, "{reply:?}");
        let token = reply
            .cookie(self.names.session)
            .expect("the session cookie is set");
        (reply, token)
    }

    async fn stop(self) {
        self.receiver.close_queue();
        tokio::time::timeout(DEADLINE, self.hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_refuses_a_foreign_return_to_and_redirects_to_github_on_the_public_origin() {
    let world = world(ORIGIN, true).await;
    for return_to in [
        "https://evil.example/x",
        "//evil.example",
        "/\\evil",
        "/javascript:alert(1)",
        "/a://evil",
        "/café",
    ] {
        let reply = world
            .edge_get(
                &format!("/auth/github/start?return_to={}", encode(return_to)),
                &[],
            )
            .await;
        assert_eq!(reply.status, 400, "{return_to}: {reply:?}");
        assert_eq!(reply.json()["code"], 3, "INVALID_ARGUMENT: {reply:?}");
        assert!(reply.set_cookies().is_empty(), "{reply:?}");
    }
    assert_eq!(world.count("pre_sessions").await, 0);

    let (reply, _, state) = world.start("/items/1").await;
    assert!(state.is_some());
    assert!(
        reply
            .location()
            .starts_with(&format!("{}/login/oauth/authorize?", world.github.base)),
        "{reply:?}"
    );
    assert_eq!(
        query(reply.location(), "redirect_uri").as_deref(),
        Some("https://plane.example.test:8443/auth/github/callback")
    );
    let cookie = reply
        .set_cookie("__Host-mintswarm_pre_session")
        .expect("the host-prefixed pre-session cookie on an https origin");
    assert!(!cookie.contains("Domain="), "{cookie}");
    for attribute in [
        "Path=/;",
        "Max-Age=600",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
    ] {
        assert!(cookie.contains(attribute), "{cookie}");
    }
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_callback_changes_no_session() {
    let world = world(ORIGIN, true).await;
    let (_, cookie, state) = world.start("/items/1").await;
    let state = state.expect("a state");
    let (_, _, other) = world.start("/").await;
    let other = other.expect("a state");
    let callback = |state: &str| {
        format!(
            "/auth/github/callback?code=the-code&state={}",
            encode(state)
        )
    };
    let doubled = (
        "cookie",
        format!(
            "{name}={cookie}; {name}={cookie}",
            name = world.names.pre_session
        ),
    );
    let refused: Vec<(String, Vec<(&str, String)>)> = vec![
        (callback(&state), vec![]),
        (callback(&state), vec![world.pre_cookie("a-foreign-cookie")]),
        (callback(&other), vec![world.pre_cookie(&cookie)]),
        (
            format!(
                "/auth/github/callback?error=access_denied&state={}",
                encode(&other)
            ),
            vec![world.pre_cookie(&cookie)],
        ),
        (
            "/auth/github/callback?error=access_denied".to_owned(),
            vec![world.pre_cookie(&cookie)],
        ),
        (callback(&state), vec![doubled]),
        (
            callback(&state),
            vec![("cookie", format!("__Secure-mintswarm_pre_session={cookie}"))],
        ),
    ];
    for (path, headers) in refused {
        let reply = world.edge_get(&path, &headers).await;
        assert_eq!(reply.status, 403, "{path}: {reply:?}");
        assert!(reply.set_cookie(world.names.session).is_none(), "{reply:?}");
    }
    assert_eq!(world.count("sessions").await, 0);
    assert_eq!(world.token_requests(), 0);
    let unused: i64 = world
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.pre_sessions WHERE used_at IS NULL",
            &[],
        )
        .await
        .expect("counts")
        .get(0);
    assert_eq!(unused, 2, "both live pre-sessions stay unused");

    // A used pre-session: a second callback after a sign-in.
    world.github.reply(200, user_token::ACCESS_TOKEN);
    world.github.reply(200, user_token::USER);
    let signed = world
        .edge_get(&callback(&state), &[world.pre_cookie(&cookie)])
        .await;
    assert_eq!(signed.status, 302, "{signed:?}");
    let again = world
        .edge_get(&callback(&state), &[world.pre_cookie(&cookie)])
        .await;
    assert_eq!(again.status, 403, "{again:?}");
    assert_eq!(again.reason(), "PRE_SESSION_INVALID");
    assert_eq!(world.count("sessions").await, 1);
    assert_eq!(world.token_requests(), 1);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_successful_callback_sets_the_session_cookie_and_returns_to_the_stored_path() {
    let world = world(ORIGIN, true).await;
    let (reply, token) = world.sign_in().await;
    assert_eq!(reply.location(), "https://plane.example.test:8443/items/1");
    let cleared = reply
        .set_cookie(world.names.pre_session)
        .expect("the pre-session cookie is cleared");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(cleared.contains("Path=/;"), "{cleared}");
    let session = reply
        .set_cookie("__Host-mintswarm_session")
        .expect("the host-prefixed session cookie on an https origin");
    for attribute in ["Path=/;", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(session.contains(attribute), "{session}");
    }
    let max_age: u64 = session
        .split("; ")
        .find_map(|part| part.strip_prefix("Max-Age="))
        .and_then(|age| age.parse().ok())
        .expect("a Max-Age");
    let fourteen_days = 14 * 24 * 60 * 60;
    assert!(
        (fourteen_days - 60..=fourteen_days).contains(&max_age),
        "{session}"
    );
    assert!(!token.is_empty());
    let used: i64 = world
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.pre_sessions WHERE used_at IS NOT NULL",
            &[],
        )
        .await
        .expect("counts")
        .get(0);
    assert_eq!(used, 1);
    assert_eq!(
        world.count("github_links").await,
        1,
        "the login writes the link"
    );
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_sign_in_returns_to_the_stored_path_keeping_the_session_cookie() {
    let world = world(ORIGIN, true).await;
    let (_, token) = world.sign_in().await;
    let sessions = world.count("sessions").await;
    let start = world
        .edge_get(
            &format!(
                "/auth/github/start?return_to={}&purpose=fresh_sign_in",
                encode("/settings/admin")
            ),
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(start.status, 302, "{start:?}");
    let cookie = start
        .cookie(world.names.pre_session)
        .expect("the pre-session cookie is set");
    let state = query(start.location(), "state").expect("the redirect carries a state");
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    world.github.reply(200, user_token::USER);
    let reply = world
        .edge_get(
            &format!(
                "/auth/github/callback?code=the-code&state={}",
                encode(&state)
            ),
            &[world.pre_cookie(&cookie)],
        )
        .await;
    assert_eq!(reply.status, 302, "{reply:?}");
    assert_eq!(
        reply.location(),
        "https://plane.example.test:8443/settings/admin"
    );
    let cleared = reply
        .set_cookie(world.names.pre_session)
        .expect("the pre-session cookie is cleared");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(
        reply.set_cookie(world.names.session).is_none(),
        "no session cookie is set: {reply:?}"
    );
    let current = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(current.status, 200, "{current:?}");
    assert_eq!(
        current.json()["session"]["adminWindow"]["open"],
        true,
        "{current:?}"
    );
    assert_eq!(world.count("sessions").await, sessions, "no session opens");
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_link_is_read_and_deleted_over_http() {
    let world = world(ORIGIN, true).await;
    let (_, token) = world.sign_in().await;
    let link = world
        .api_call(
            Method::GET,
            "/v1/auth/link",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(link.status, 200, "{link:?}");
    assert_eq!(
        link.json()["link"]["state"],
        "LINK_STATE_ACTIVE",
        "{link:?}"
    );
    assert_eq!(link.json()["link"]["login"], "octocat", "{link:?}");
    let entry: String = world
        .admin
        .query_one("SELECT token_ref FROM mintswarm.github_links", &[])
        .await
        .expect("one link")
        .get(0);
    let versions = |name: String| {
        let admin = &world.admin;
        async move {
            admin
                .query_one(
                    "SELECT count(*) FROM mintswarm.secret_versions WHERE name = $1",
                    &[&name],
                )
                .await
                .expect("counts")
                .get::<_, i64>(0)
        }
    };
    assert_eq!(versions(entry.clone()).await, 1);

    world.github.reply(204, "");
    let unlinked = world
        .api_call(
            Method::DELETE,
            "/v1/auth/link",
            &[world.session_cookie(&token), (CSRF, "1".to_owned())],
        )
        .await;
    assert_eq!(unlinked.status, 200, "{unlinked:?}");
    assert_eq!(world.count("github_links").await, 0);
    assert_eq!(versions(entry).await, 0);
    let revocations: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .filter(|request| request.method == "DELETE")
        .map(|request| request.path)
        .collect();
    assert_eq!(revocations, ["/applications/Iv23liAcme/grant"]);
    let gone = world
        .api_call(
            Method::GET,
            "/v1/auth/link",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(gone.status, 200, "{gone:?}");
    assert!(
        gone.json()
            .get("link")
            .is_none_or(serde_json::Value::is_null),
        "{gone:?}"
    );
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_percent_encoded_return_to_comes_back_as_written() {
    let world = world(ORIGIN, true).await;
    for return_to in ["/caf%C3%A9", "/search?q=a%26b"] {
        let (reply, _) = world.sign_in_to(return_to).await;
        assert_eq!(
            reply.location(),
            format!("https://plane.example.test:8443{return_to}"),
            "{reply:?}"
        );
    }
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_that_does_not_deserialise_is_a_json_refusal() {
    let world = world(ORIGIN, true).await;
    for path in [
        "/auth/github/start?return_to=%2Fa&return_to=%2Fb",
        "/auth/github/callback?state=a&state=b",
    ] {
        let reply = world.edge_get(path, &[]).await;
        assert_eq!(reply.status, 400, "{path}: {reply:?}");
        assert_eq!(reply.json()["code"], 3, "INVALID_ARGUMENT: {reply:?}");
        assert_eq!(reply.reason(), "QUERY_INVALID", "{reply:?}");
        assert!(reply.set_cookies().is_empty(), "{reply:?}");
    }
    assert_eq!(world.count("pre_sessions").await, 0);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cookie_carrying_write_needs_the_csrf_header() {
    let world = world(ORIGIN, true).await;
    let (_, token) = world.sign_in().await;
    let current = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(current.status, 200, "{current:?}");
    let id = current.json()["session"]["id"]
        .as_str()
        .expect("the session's id")
        .to_owned();
    let revoke = format!("/v1/auth/sessions/{id}/revoke");
    let refused = world
        .api_call(Method::POST, &revoke, &[world.session_cookie(&token)])
        .await;
    assert_eq!(refused.status, 403, "{refused:?}");
    assert_eq!(refused.reason(), "CSRF_HEADER_MISSING");
    let still = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(still.status, 200, "the session stays valid: {still:?}");

    let revoked = world
        .api_call(
            Method::POST,
            &revoke,
            &[world.session_cookie(&token), (CSRF, "1".to_owned())],
        )
        .await;
    assert_eq!(revoked.status, 200, "{revoked:?}");
    let gone = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(gone.status, 401, "{gone:?}");
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_annotated_auth_rpcs_are_reachable_over_http() {
    let world = world(ORIGIN, true).await;
    let document = world.api_call(Method::GET, "/openapi.json", &[]).await;
    assert_eq!(document.status, 200);
    let paths = document.json()["paths"].clone();
    let mut operations = Vec::new();
    for (path, item) in paths.as_object().expect("paths") {
        if !path.starts_with("/v1/auth/") {
            continue;
        }
        for method in item.as_object().expect("a path item").keys() {
            operations.push(format!("{} {path}", method.to_uppercase()));
        }
    }
    operations.sort();
    assert_eq!(
        operations,
        [
            "DELETE /v1/auth/link",
            "GET /v1/auth/accepted-state",
            "GET /v1/auth/link",
            "GET /v1/auth/providers",
            "GET /v1/auth/session",
            "GET /v1/auth/sessions",
            "POST /v1/auth/accepted-state/accept",
            "POST /v1/auth/host-confirmations",
            "POST /v1/auth/sessions/{session_id}/revoke",
        ]
    );
    for rpc in [
        "BeginLogin",
        "PollDeviceLogin",
        "CompleteLogin",
        "Logout",
        "BeginLink",
        "PollDeviceLink",
        "CompleteLink",
        "BeginFreshSignIn",
        "PollFreshSignIn",
        "CompleteFreshSignIn",
    ] {
        let reply = world
            .api_call(
                Method::POST,
                &format!("/mintswarm.auth.v1.AuthService/{rpc}"),
                &[],
            )
            .await;
        assert_eq!(reply.status, 404, "{rpc}: {reply:?}");
    }
    // The administration routes are served, not 404, and run the session check first, so
    // without a session they answer `UNAUTHENTICATED` as 401.
    for (method, path) in [
        (Method::GET, "/v1/auth/accepted-state?repository=o%2Fr"),
        (Method::POST, "/v1/auth/accepted-state/accept"),
    ] {
        let reply = world
            .api_call(method, path, &[(CSRF, "1".to_owned())])
            .await;
        assert_eq!(reply.status, 401, "{path}: {reply:?}");
    }
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn begin_host_confirm_over_http_binds_the_calling_session() {
    let world = world(ORIGIN, true).await;
    let (_, token) = world.sign_in().await;
    let headers = [world.session_cookie(&token), (CSRF, "1".to_owned())];
    let url = format!("http://{}/v1/auth/host-confirmations", world.api);
    let issued = send(
        Method::POST,
        url.clone(),
        &headers,
        Some(r#"{"purpose":"ACTION_KIND_PLANE_SETTINGS"}"#),
    )
    .await;
    assert_eq!(issued.status, 200, "{issued:?}");
    let answer = issued.json();
    let code = answer["code"].as_str().expect("the answer holds the code");
    assert!(answer["expiresAt"].is_string(), "{issued:?}");
    assert_eq!(world.count("host_confirmations").await, 1);
    let row = world
        .admin
        .query_one(
            "SELECT c.code_hash, c.session, s.id FROM mintswarm.host_confirmations c, \
             mintswarm.sessions s WHERE s.token_hash = $1::bytea",
            &[&TokenHash::of(token.as_bytes()).0.as_slice()],
        )
        .await
        .expect("the code and the signed-in session are read");
    assert_eq!(
        row.get::<_, Vec<u8>>(0),
        TokenHash::of(code.as_bytes()).0.to_vec()
    );
    assert_eq!(row.get::<_, String>(1), row.get::<_, String>(2));

    let refused = send(
        Method::POST,
        url,
        &headers,
        Some(r#"{"purpose":"ACTION_KIND_BRANCH_PROTECTION"}"#),
    )
    .await;
    assert_eq!(refused.status, 400, "{refused:?}");
    assert_eq!(world.count("host_confirmations").await, 1);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn list_providers_names_the_provider_kind_over_http() {
    let world = world(ORIGIN, true).await;
    let listed = world.api_call(Method::GET, "/v1/auth/providers", &[]).await;
    assert_eq!(listed.status, 200, "{listed:?}");
    assert_eq!(
        listed.json()["providers"],
        serde_json::json!([
            {"id": "github", "displayName": "github", "kind": "PROVIDER_KIND_GITHUB"}
        ]),
        "{listed:?}"
    );
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_response_carries_the_session_token() {
    let world = world(ORIGIN, true).await;
    let (signed, token) = world.sign_in().await;
    let mut replies = vec![signed];
    let cookie = world.session_cookie(&token);
    let csrf = (CSRF, "1".to_owned());
    replies.push(
        world
            .edge_get(
                "/auth/github/start?return_to=%2F",
                std::slice::from_ref(&cookie),
            )
            .await,
    );
    replies.push(
        world
            .edge_get("/auth/github/callback", std::slice::from_ref(&cookie))
            .await,
    );
    replies.push(
        world
            .edge_post("/auth/github/device/poll", &[cookie.clone(), csrf.clone()])
            .await,
    );
    for (method, path) in [
        (Method::GET, "/v1/auth/providers"),
        (Method::GET, "/v1/auth/session"),
        (Method::GET, "/v1/auth/sessions"),
        (Method::GET, "/v1/auth/link"),
        (Method::DELETE, "/v1/auth/link"),
    ] {
        replies.push(
            world
                .api_call(method, path, &[cookie.clone(), csrf.clone()])
                .await,
        );
    }
    let id = replies
        .iter()
        .find_map(|reply| reply.json()["session"]["id"].as_str().map(str::to_owned))
        .expect("GetSession answered the session");
    replies.push(
        world
            .api_call(
                Method::POST,
                &format!("/v1/auth/sessions/{id}/revoke"),
                &[cookie.clone(), csrf.clone()],
            )
            .await,
    );
    replies.push(world.edge_post("/auth/logout", &[cookie, csrf]).await);
    let mut setting = 0;
    let user_tokens = fixture_tokens();
    for reply in &replies {
        assert!(
            !reply.body.contains(&token),
            "a body holds the token: {reply:?}"
        );
        for user_token in &user_tokens {
            assert!(
                !reply.body.contains(user_token.as_str()),
                "a body holds a user token: {reply:?}"
            );
            for (name, value) in &reply.headers {
                assert!(
                    !value
                        .to_str()
                        .unwrap_or_default()
                        .contains(user_token.as_str()),
                    "a header holds a user token: {name}"
                );
            }
        }
        for (name, value) in &reply.headers {
            let value = value.to_str().unwrap_or_default();
            if name == SET_COOKIE && value.starts_with(&format!("{}={token}", world.names.session))
            {
                setting += 1;
                continue;
            }
            assert!(
                !value.contains(&token),
                "a header holds the token: {name}: {value}"
            );
        }
    }
    assert_eq!(setting, 1, "only the one Set-Cookie holds the token");
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loopback_plane_without_a_client_secret_signs_in_through_the_device_poll() {
    let world = world("http://127.0.0.1:8787", false).await;
    world.github.reply(200, DEVICE_CODE);
    let (reply, cookie, state) = world.start("/items/1").await;
    assert_eq!(state, None);
    assert_eq!(reply.location(), "http://127.0.0.1:8787/items/1");
    let pre_session = reply
        .set_cookie("mintswarm_pre_session")
        .expect("the unprefixed name on a loopback http origin");
    assert!(pre_session.contains("Path=/;"), "{pre_session}");
    assert_eq!(world.github.requests()[0].path, "/login/device/code");

    let csrf = (CSRF, "1".to_owned());
    let ui = ("origin", UI.to_owned());
    for cookies in [vec![], vec![world.pre_cookie("a-foreign-cookie")]] {
        let mut headers = cookies;
        headers.push(csrf.clone());
        let refused = world.edge_post("/auth/github/device/poll", &headers).await;
        assert_eq!(refused.status, 403, "{refused:?}");
        assert_eq!(refused.reason(), "PRE_SESSION_INVALID");
    }
    let no_csrf = world
        .edge_post("/auth/github/device/poll", &[world.pre_cookie(&cookie)])
        .await;
    assert_eq!(no_csrf.reason(), "CSRF_HEADER_MISSING");

    let preflight = send(
        Method::OPTIONS,
        format!("http://{}/auth/github/device/poll", world.edge),
        &[
            ui.clone(),
            ("access-control-request-method", "POST".to_owned()),
            ("access-control-request-headers", CSRF.to_owned()),
        ],
        None,
    )
    .await;
    assert_eq!(preflight.status, 204, "{preflight:?}");
    assert_eq!(
        preflight
            .headers
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap_or_default()),
        Some(UI)
    );
    assert_eq!(
        preflight
            .headers
            .get("access-control-allow-credentials")
            .map(|v| v.to_str().unwrap_or_default()),
        Some("true")
    );
    assert_eq!(
        preflight
            .headers
            .get("access-control-allow-headers")
            .map(|v| v.to_str().unwrap_or_default()),
        Some("x-mintswarm-csrf, content-type")
    );
    let foreign = send(
        Method::OPTIONS,
        format!("http://{}/auth/github/device/poll", world.edge),
        &[("origin", "https://evil.example".to_owned())],
        None,
    )
    .await;
    assert_eq!(foreign.status, 403, "{foreign:?}");

    let pending = world
        .edge_post(
            "/auth/github/device/poll",
            &[world.pre_cookie(&cookie), csrf.clone(), ui.clone()],
        )
        .await;
    assert_eq!(pending.status, 200, "{pending:?}");
    assert_eq!(pending.json()["state"], "pending");
    assert_eq!(pending.json()["userCode"], "WDJB-MJHT");
    assert_eq!(
        pending
            .headers
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap_or_default()),
        Some(UI)
    );
    let from_foreign = world
        .edge_post(
            "/auth/github/device/poll",
            &[
                world.pre_cookie(&cookie),
                csrf.clone(),
                ("origin", "https://evil.example".to_owned()),
            ],
        )
        .await;
    assert_eq!(from_foreign.status, 403, "{from_foreign:?}");
    assert_eq!(from_foreign.reason(), "ORIGIN_NOT_ALLOWED");

    tokio::time::sleep(Duration::from_millis(1100)).await;
    world.github.reply(200, PENDING);
    let still = world
        .edge_post(
            "/auth/github/device/poll",
            &[world.pre_cookie(&cookie), csrf.clone()],
        )
        .await;
    assert_eq!(still.json()["state"], "pending", "{still:?}");
    assert_eq!(world.count("sessions").await, 0);

    tokio::time::sleep(Duration::from_millis(1100)).await;
    world.github.reply(200, user_token::ACCESS_TOKEN);
    world.github.reply(200, user_token::USER);
    let signed = world
        .edge_post(
            "/auth/github/device/poll",
            &[world.pre_cookie(&cookie), csrf, ui],
        )
        .await;
    assert_eq!(signed.status, 200, "{signed:?}");
    assert_eq!(signed.json()["state"], "signed_in");
    let token = signed
        .cookie("mintswarm_session")
        .expect("the session cookie is set");
    assert!(!signed.body.contains(&token));
    assert_eq!(world.count("sessions").await, 1);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_is_refused_on_a_plain_http_origin_off_loopback() {
    let world = world("http://plane.example.test", true).await;
    let reply = world.edge_get("/auth/github/start", &[]).await;
    assert_eq!(reply.status, 400, "{reply:?}");
    assert_eq!(reply.json()["code"], 9, "FAILED_PRECONDITION: {reply:?}");
    assert_eq!(reply.reason(), "INSECURE_PUBLIC_ORIGIN");
    assert!(reply.set_cookies().is_empty());
    assert_eq!(world.count("pre_sessions").await, 0);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_edge_answers_503_until_the_api_services_resolve() {
    let names = CookieNames {
        session: "mintswarm_session",
        pre_session: "mintswarm_pre_session",
    };
    let edge = Edge::pending("http://127.0.0.1:8787", &[], names);
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let addr = listener.local_addr().expect("bound");
    tokio::spawn(axum::serve(listener, auth_edge::router(edge)).into_future());
    let reply = send(
        Method::GET,
        format!("http://{addr}/auth/github/start"),
        &[],
        None,
    )
    .await;
    assert_eq!(reply.status, 503, "{reply:?}");
}

/// One callback case: the query and headers sent to the github callback, then to the oidc one.
type RouteCase = (
    String,
    Vec<(&'static str, String)>,
    String,
    Vec<(&'static str, String)>,
);

/// A pre-session row the callback tests write as they need it.
struct PreRow<'a> {
    cookie: &'a str,
    purpose: &'a str,
    provider: &'a str,
    state: &'a str,
    /// How long before now it was created.
    age_secs: i64,
    used: bool,
    redirect_uri: Option<&'a str>,
}

impl PreRow<'_> {
    /// A live, unused browser `login` pre-session of `provider` with `state`.
    fn live<'a>(cookie: &'a str, provider: &'a str, state: &'a str) -> PreRow<'a> {
        PreRow {
            cookie,
            purpose: "login",
            provider,
            state,
            age_secs: 0,
            used: false,
            redirect_uri: None,
        }
    }
}

impl World {
    async fn insert_pre(&self, row: &PreRow<'_>) {
        use sha2::Digest as _;
        let hash = sha2::Sha256::digest(row.cookie.as_bytes()).to_vec();
        self.admin
            .execute(
                "INSERT INTO mintswarm.pre_sessions (cookie_hash, purpose, state, pkce_verifier, \
                 nonce, return_to, created_at, used_at, provider, redirect_uri) \
                 VALUES ($1, $2, $3, 'a-verifier', 'a-nonce', '/items/1', \
                 now() - make_interval(secs => $4::bigint), \
                 CASE WHEN $5 THEN now() END, $6, $7)",
                &[
                    &hash,
                    &row.purpose,
                    &row.state,
                    &row.age_secs,
                    &row.used,
                    &row.provider,
                    &row.redirect_uri,
                ],
            )
            .await
            .expect("the pre-session is written");
    }

    async fn unused_pre_sessions(&self) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.pre_sessions WHERE used_at IS NULL",
                &[],
            )
            .await
            .expect("counts")
            .get(0)
    }

    fn issuer(&self) -> &FakeIssuer {
        self.issuer
            .as_ref()
            .expect("the world serves an oidc provider")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_oidc_callback_refuses_what_the_github_callback_refuses() {
    let world = oidc_world(ORIGIN).await;
    for row in [
        PreRow::live("live-github", "github", "github-state"),
        PreRow::live("live-oidc", "sso", "oidc-state"),
        PreRow {
            used: true,
            ..PreRow::live("used", "github", "used-state")
        },
        PreRow {
            age_secs: 700,
            ..PreRow::live("expired", "github", "expired-state")
        },
        PreRow {
            purpose: "device_fallback",
            ..PreRow::live("fallback", "github", "fallback-state")
        },
        PreRow {
            redirect_uri: Some("http://127.0.0.1:49152/callback"),
            ..PreRow::live("loopback", "sso", "loopback-state")
        },
    ] {
        world.insert_pre(&row).await;
    }
    let unused = world.unused_pre_sessions().await;
    let doubled = (
        "cookie",
        format!(
            "{name}=live-github; {name}=live-github",
            name = world.names.pre_session
        ),
    );
    // Each case: its query and headers for each route; the github route's first.
    let same = |query: &str, headers: Vec<(&'static str, String)>| {
        (query.to_owned(), headers.clone(), query.to_owned(), headers)
    };
    let cases: Vec<(&str, RouteCase)> = vec![
        ("no cookie", same("code=c&state=github-state", vec![])),
        (
            "a cookie sent twice",
            same("code=c&state=github-state", vec![doubled]),
        ),
        (
            "an unknown cookie",
            same(
                "code=c&state=github-state",
                vec![world.pre_cookie("a-foreign-cookie")],
            ),
        ),
        (
            "a used pre-session",
            same("code=c&state=used-state", vec![world.pre_cookie("used")]),
        ),
        (
            "an expired pre-session",
            same(
                "code=c&state=expired-state",
                vec![world.pre_cookie("expired")],
            ),
        ),
        (
            "a device-fallback pre-session",
            same(
                "code=c&state=fallback-state",
                vec![world.pre_cookie("fallback")],
            ),
        ),
        (
            "a missing state",
            (
                "code=c".to_owned(),
                vec![world.pre_cookie("live-github")],
                "code=c".to_owned(),
                vec![world.pre_cookie("live-oidc")],
            ),
        ),
        (
            "a different state",
            (
                "code=c&state=other".to_owned(),
                vec![world.pre_cookie("live-github")],
                "code=c&state=other".to_owned(),
                vec![world.pre_cookie("live-oidc")],
            ),
        ),
        (
            "a loopback pre-session",
            same(
                "code=c&state=loopback-state",
                vec![world.pre_cookie("loopback")],
            ),
        ),
        (
            "a pre-session of the other route's kind",
            (
                "code=c&state=oidc-state".to_owned(),
                vec![world.pre_cookie("live-oidc")],
                "code=c&state=github-state".to_owned(),
                vec![world.pre_cookie("live-github")],
            ),
        ),
    ];
    for (case, (github_query, github_headers, oidc_query, oidc_headers)) in cases {
        let github = world
            .edge_get(
                &format!("/auth/github/callback?{github_query}"),
                &github_headers,
            )
            .await;
        let oidc = world
            .edge_get(&format!("/auth/oidc/callback?{oidc_query}"), &oidc_headers)
            .await;
        assert!(github.status >= 400, "{case}: {github:?}");
        assert_eq!(github.status, oidc.status, "{case}: {github:?} {oidc:?}");
        assert!(!github.reason().is_empty(), "{case}: {github:?}");
        assert_eq!(
            github.reason(),
            oidc.reason(),
            "{case}: {github:?} {oidc:?}"
        );
        for reply in [&github, &oidc] {
            assert!(
                reply.set_cookie(world.names.session).is_none(),
                "{case}: {reply:?}"
            );
        }
        assert_eq!(world.count("sessions").await, 0, "{case}");
        assert_eq!(world.unused_pre_sessions().await, unused, "{case}");
    }
    assert_eq!(world.token_requests(), 0);
    assert_eq!(world.issuer().token_requests(), 0);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oidc_callback_signs_in() {
    let world = oidc_world(ORIGIN).await;
    world.issuer().set_token(TokenSpec::of(
        "alice",
        serde_json::json!({"groups": ["staff"], "name": "Alice"}),
    ));
    let started = world
        .edge_get(
            &format!(
                "/auth/oidc/start?provider=sso&return_to={}",
                encode("/items/1")
            ),
            &[],
        )
        .await;
    assert_eq!(started.status, 302, "{started:?}");
    assert!(
        started.location().starts_with(world.issuer().issuer()),
        "{started:?}"
    );
    assert_eq!(
        query(started.location(), "redirect_uri").as_deref(),
        Some("https://plane.example.test:8443/auth/oidc/callback")
    );
    let cookie = started
        .cookie(world.names.pre_session)
        .expect("the pre-session cookie is set");
    // The browser at the issuer: its authorise endpoint redirects back with the code.
    let authorised = send(Method::GET, started.location().to_owned(), &[], None).await;
    assert_eq!(authorised.status, 302, "{authorised:?}");
    let code = query(authorised.location(), "code").expect("a code");
    let state = query(authorised.location(), "state").expect("a state");
    let reply = world
        .edge_get(
            &format!(
                "/auth/oidc/callback?code={}&state={}&return_to={}",
                encode(&code),
                encode(&state),
                encode("//evil.example")
            ),
            &[world.pre_cookie(&cookie)],
        )
        .await;
    assert_eq!(reply.status, 302, "{reply:?}");
    assert_eq!(reply.location(), "https://plane.example.test:8443/items/1");
    let cleared = reply
        .set_cookie(world.names.pre_session)
        .expect("the pre-session cookie is cleared");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    let session = reply
        .set_cookie("__Host-mintswarm_session")
        .expect("the host-prefixed session cookie on an https origin");
    for attribute in ["Path=/;", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(session.contains(attribute), "{session}");
    }
    assert!(reply.cookie(world.names.session).is_some(), "{reply:?}");
    assert_eq!(world.count("sessions").await, 1);
    assert_eq!(
        world.count("github_links").await,
        0,
        "an oidc login links nothing"
    );
    assert_eq!(world.unused_pre_sessions().await, 0);
    world.stop().await;
}

/// Signs `alice` in through the oidc routes: the session cookie's value.
async fn oidc_sign_in(world: &World) -> String {
    world.issuer().set_token(TokenSpec::of(
        "alice",
        serde_json::json!({"groups": ["staff"], "name": "Alice"}),
    ));
    let started = world.edge_get("/auth/oidc/start?provider=sso", &[]).await;
    assert_eq!(started.status, 302, "{started:?}");
    let cookie = started
        .cookie(world.names.pre_session)
        .expect("the pre-session cookie is set");
    let authorised = send(Method::GET, started.location().to_owned(), &[], None).await;
    let code = query(authorised.location(), "code").expect("a code");
    let state = query(authorised.location(), "state").expect("a state");
    let reply = world
        .edge_get(
            &format!(
                "/auth/oidc/callback?code={}&state={}",
                encode(&code),
                encode(&state)
            ),
            &[world.pre_cookie(&cookie)],
        )
        .await;
    assert_eq!(reply.status, 302, "{reply:?}");
    reply
        .cookie(world.names.session)
        .expect("the session cookie is set")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oidc_fresh_sign_in_returns_to_the_stored_path_keeping_the_session_cookie() {
    let world = oidc_world(ORIGIN).await;
    let token = oidc_sign_in(&world).await;
    let sessions = world.count("sessions").await;
    let started = world
        .edge_get(
            &format!(
                "/auth/oidc/start?provider=sso&purpose=fresh_sign_in&return_to={}",
                encode("/settings/admin")
            ),
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(started.status, 302, "{started:?}");
    assert_eq!(
        query(started.location(), "prompt").as_deref(),
        Some("login")
    );
    assert_eq!(query(started.location(), "max_age").as_deref(), Some("0"));
    let cookie = started
        .cookie(world.names.pre_session)
        .expect("the pre-session cookie is set");
    let auth_time = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    world.issuer().set_token(TokenSpec::of(
        "alice",
        serde_json::json!({"groups": ["staff"], "auth_time": auth_time}),
    ));
    let authorised = send(Method::GET, started.location().to_owned(), &[], None).await;
    let code = query(authorised.location(), "code").expect("a code");
    let state = query(authorised.location(), "state").expect("a state");
    let reply = world
        .edge_get(
            &format!(
                "/auth/oidc/callback?code={}&state={}",
                encode(&code),
                encode(&state)
            ),
            &[world.pre_cookie(&cookie)],
        )
        .await;
    assert_eq!(reply.status, 302, "{reply:?}");
    assert_eq!(
        reply.location(),
        "https://plane.example.test:8443/settings/admin"
    );
    let cleared = reply
        .set_cookie(world.names.pre_session)
        .expect("the pre-session cookie is cleared");
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert!(
        reply.set_cookie(world.names.session).is_none(),
        "no session cookie is set: {reply:?}"
    );
    let current = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(current.status, 200, "{current:?}");
    assert_eq!(
        current.json()["session"]["adminWindow"]["open"],
        true,
        "{current:?}"
    );
    let opener: Option<String> = world
        .admin
        .query_one(
            "SELECT admin_window_opener FROM mintswarm.sessions WHERE admin_window_at IS NOT NULL",
            &[],
        )
        .await
        .expect("one window is open")
        .get(0);
    assert_eq!(opener.as_deref(), Some("oidc_fresh_sign_in"));
    assert_eq!(world.count("sessions").await, sessions, "no session opens");
    world.stop().await;
}

/// The trusted header of the `proxy` provider with `value`.
fn forwarded_user(value: &str) -> (&'static str, String) {
    ("x-forwarded-user", value.to_owned())
}

impl World {
    /// Signs a browser in through the `proxy` provider as `subject`: the session token.
    async fn proxy_sign_in(&self, subject: &str) -> String {
        let reply = self
            .edge_get(
                "/auth/proxy/start?provider=proxy&return_to=/items",
                &[forwarded_user(subject)],
            )
            .await;
        assert_eq!(reply.status, 302, "{reply:?}");
        assert_eq!(reply.location(), format!("{ORIGIN}/items"));
        reply
            .cookie(self.names.session)
            .expect("the session cookie is set")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_proxy_start_refuses_an_untrusted_peer_and_an_unfit_value() {
    let world = proxy_world(ORIGIN, false).await;

    // `elsewhere` trusts only 192.0.2.1, so the tests' own peer is untrusted.
    let untrusted = world
        .edge_get(
            "/auth/proxy/start?provider=elsewhere",
            &[("x-remote-user", "mallory".to_owned())],
        )
        .await;
    assert_eq!(untrusted.status, 401, "{untrusted:?}");
    assert_eq!(untrusted.reason(), "PROXY_HEADER_MISSING");
    assert!(untrusted.cookie(world.names.session).is_none());

    let unfit = world
        .edge_get(
            "/auth/proxy/start?provider=proxy",
            &[forwarded_user("José")],
        )
        .await;
    assert_eq!(unfit.status, 401, "{unfit:?}");
    assert_eq!(unfit.reason(), "PROXY_HEADER_MISSING");
    assert_eq!(world.count("sessions").await, 0);
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trusted_proxy_start_signs_in_and_the_api_needs_the_header() {
    let world = proxy_world(ORIGIN, false).await;
    let token = world.proxy_sign_in("alice").await;
    assert_eq!(world.count("sessions").await, 1);

    let admitted = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token), forwarded_user("alice")],
        )
        .await;
    assert_eq!(admitted.status, 200, "{admitted:?}");
    assert_eq!(
        admitted.json()["session"]["provider"],
        "proxy",
        "{admitted:?}"
    );

    let ended = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token)],
        )
        .await;
    assert_eq!(ended.status, 401, "{ended:?}");
    world.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_sessions_refused_oidc_fresh_sign_in_leaves_it_admitted() {
    let world = proxy_world(ORIGIN, true).await;
    let token = world.proxy_sign_in("alice").await;

    // The session check of the start sees the trusted header, so it reaches the provider check.
    let refused = world
        .edge_get(
            "/auth/oidc/start?purpose=fresh_sign_in&provider=sso",
            &[world.session_cookie(&token), forwarded_user("alice")],
        )
        .await;
    assert_eq!(refused.status, 400, "{refused:?}");
    assert_eq!(refused.reason(), "PROVIDER_INVALID");

    let admitted = world
        .api_call(
            Method::GET,
            "/v1/auth/session",
            &[world.session_cookie(&token), forwarded_user("alice")],
        )
        .await;
    assert_eq!(
        admitted.status, 200,
        "the session stays valid: {admitted:?}"
    );
    world.stop().await;
}
