//! `mintswarm-server setup apps` against a Postgres of its own and a scripted GitHub answering
//! with the fixtures under `crates/github/tests/fixtures/app-manifests/`, each `GET /apps/NAME`
//! answered with `documented-apps-slug-404.json` before the conversion: the loopback page and
//! redirect, a conversion with no webhook secret and the receiver that verifies against the secret
//! generated for it, the pasted address, the manifest's webhook with and without a URL, the Device
//! Flow check, the rerun, a bad state, a stop at the code and at the Device Flow prompt, an
//! unreachable and an unmigrated database, each of these with the keeper and the bee already set.
//! Each creation step's failure that `setup apps` runs
//! is shown with its report, compared with the model's render of the same report: a refused
//! manifest, a taken name, settings that cannot take the block, a held page address, a malformed
//! code that keeps the run waiting, a spent, refused and unanswered conversion each sent once,
//! differing permissions, and failed store and settings writes. `--recover` finishes an App with
//! a new key, with the entries a failed settings write left, and refuses a key GitHub refuses or
//! another App's; it sends the webhook secret only with the webhook URL set. Then the sign-in,
//! keeper and bee Apps in one run through the loopback pages and through pasted codes, a rerun
//! that creates only the missing roles, a stop on the keeper's page, a failed settings write on
//! the keeper's round that `--recover` finishes before it creates the bee, and the webhooks of
//! all three manifests. Every run checks that no code, state or secret reaches stdout, stderr or
//! the settings file.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

mod support;

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::{
    APP_SPECS, BEE_SPEC, KEEPER_SPEC, PlaneConfig, SIGN_IN_SPEC, app_name, load_plane_config,
};
use mintswarm_core::auth_service::host_pool;
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::app_creation::{Facts, Outcome, Report, State, Step};
use mintswarm_github::test_fixtures::app_manifests::{
    APP_200, APP_401, APPS_SLUG_200, APPS_SLUG_404, CONVERSION, CONVERSION_201_DIFFERS,
    CONVERSION_404, CONVERSION_422, CONVERSION_BEE, CONVERSION_KEEPER,
    CONVERSION_NO_WEBHOOK_SECRET, HOOK_CONFIG_200,
};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::user_token::DEVICE_CODE;
use mintswarm_github::{KeyStoreEnv, Tools};
use mintswarm_server::serve::webhook_secrets;
use mintswarm_server::setup_apps::{
    FAILED, HostEnv, PAGE_FILE, REFUSED, Recovery, Request as SetupRequest, run,
};
use mintswarm_server::webhooks::{Limits, Receiver, router};
use serde_json::Value;
use sha2::Sha256;
use tempfile::TempDir;
use tower::ServiceExt;

/// The store's key: the base64 of 32 bytes.
const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
/// The code GitHub's redirect carries in these tests.
const CODE: &str = "fixture-manifest-code-5e6f";
/// The fixtures' secrets.
const PEM: &str = "placeholder pem text for tests, not a private key: fixture-pem-7c1d";
const CLIENT_SECRET: &str = "fixture-client-s3cret-0a1b2c3d4e5f";
const WEBHOOK_SECRET: &str = "fixture-webhook-s3cret-9f8e7d6c";
/// The fixtures' App.
const SLUG: &str = "mintswarm-acme";
const CLIENT_ID: &str = "Iv23liFixtureClient";
/// The keeper's and the bee's fixtures: their secrets, ids and client ids.
const KEEPER_PEM: &str =
    "placeholder pem text for tests, not a private key: fixture-keeper-pem-4d5e";
const KEEPER_CLIENT_SECRET: &str = "fixture-keeper-client-s3cret-6b7c8d9e";
const KEEPER_WEBHOOK_SECRET: &str = "fixture-keeper-webhook-s3cret-1a2b3c";
const KEEPER_ID: u64 = 1_424_243;
const KEEPER_CLIENT_ID: &str = "Iv23liFixtureKeeper";
const BEE_PEM: &str = "placeholder pem text for tests, not a private key: fixture-bee-pem-5f6a";
const BEE_CLIENT_SECRET: &str = "fixture-bee-client-s3cret-7f8a9b0c";
const BEE_WEBHOOK_SECRET: &str = "fixture-bee-webhook-s3cret-2c3d4e";
const BEE_ID: u64 = 1_424_244;
/// Seeded keeper and bee blocks, so a run creates only the sign-in App.
const OTHERS_SET: &str = "apps:\n  keeper: { slug: seeded-keeper, id: 7, private_key: seeded-keeper-key }\n  bee: { slug: seeded-bee, id: 8, private_key: seeded-bee-key }\n";

/// Text written from several places and read while the command runs.
#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Shared {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("not poisoned")).into_owned()
    }
}

impl Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("not poisoned")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stdin the test feeds line by line; end of input once its sender is dropped.
struct Fed {
    lines: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Read for Fed {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            match self.lines.recv() {
                Ok(bytes) => self.pending = bytes,
                Err(_) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.pending.len());
        buffer[..count].copy_from_slice(&self.pending[..count]);
        self.pending.drain(..count);
        Ok(count)
    }
}

fn fed() -> (mpsc::Sender<Vec<u8>>, Fed) {
    let (sender, lines) = mpsc::channel();
    (
        sender,
        Fed {
            lines,
            pending: Vec::new(),
        },
    )
}

/// `config` as a libpq key-value connection string.
fn connection_string(config: &tokio_postgres::Config) -> String {
    use tokio_postgres::config::Host;
    let quote = |value: &str| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"));
    let mut parts = Vec::new();
    for host in config.get_hosts() {
        let host = match host {
            Host::Tcp(name) => name.clone(),
            Host::Unix(path) => path.display().to_string(),
        };
        parts.push(format!("host={}", quote(&host)));
    }
    for port in config.get_ports() {
        parts.push(format!("port={port}"));
    }
    if let Some(user) = config.get_user() {
        parts.push(format!("user={}", quote(user)));
    }
    if let Some(password) = config.get_password() {
        let password = std::str::from_utf8(password).expect("a UTF-8 password");
        parts.push(format!("password={}", quote(password)));
    }
    if let Some(dbname) = config.get_dbname() {
        parts.push(format!("dbname={}", quote(dbname)));
    }
    parts.join(" ")
}

fn lookup(name: &str) -> Option<OsString> {
    (name == "MINTSWARM_SECRET_STORE_KEY").then(|| OsString::from(KEY))
}

/// A settings file in a new directory, for a database at `url` and GitHub at `github`, with
/// `extra` appended.
fn settings(url: &str, github: &str, extra: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("mintswarm.yaml");
    let text = format!(
        "# the plane's settings\nlisten: 127.0.0.1:8080\ndatabase:\n  url: {}\ngithub:\n  api: {github}\n  web: {github}\n{extra}",
        Value::String(url.to_owned())
    );
    std::fs::write(&path, text).expect("the settings are written");
    (dir, path)
}

fn load(path: &Path) -> PlaneConfig {
    let text = std::fs::read_to_string(path).expect("the settings are readable");
    load_plane_config(&text, lookup).expect("the settings load")
}

/// What a run gave.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// The request of a run on `config` for the base name [`SLUG`], its page on a free port.
fn request(config: &Path) -> SetupRequest {
    SetupRequest {
        config: config.to_path_buf(),
        base_name: SLUG.to_owned(),
        owner: None,
        page_listen: "127.0.0.1:0".parse().expect("an address"),
        recovery: None,
    }
}

/// Runs `setup apps` on `config` while `drive` plays the operator and the browser, with stdout
/// and stderr as they are written and stdin's sender.
async fn run_with<F, Fut>(config: &Path, drive: F) -> Ran
where
    F: FnOnce(Shared, Shared, mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: Future<Output = ()>,
{
    run_request(&request(config), std::future::pending(), drive).await
}

/// [`run_with`], with the run stopped when `stop` resolves, as a signal stops the binary's.
async fn run_stopped_with<F, Fut>(config: &Path, stop: impl Future<Output = ()>, drive: F) -> Ran
where
    F: FnOnce(Shared, Shared, mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: Future<Output = ()>,
{
    run_request(&request(config), stop, drive).await
}

/// Runs `setup apps --recover` on `config` with `recovery`, as [`run_with`] runs it.
async fn recover_with<F, Fut>(config: &Path, recovery: Recovery, drive: F) -> Ran
where
    F: FnOnce(Shared, Shared, mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut request = request(config);
    request.recovery = Some(recovery);
    run_request(&request, std::future::pending(), drive).await
}

/// Runs `request`, stopped when `stop` resolves, while `drive` plays the operator.
async fn run_request<F, Fut>(
    request: &SetupRequest,
    stop: impl Future<Output = ()>,
    drive: F,
) -> Ran
where
    F: FnOnce(Shared, Shared, mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: Future<Output = ()>,
{
    let (sender, stdin) = fed();
    let (stdout, stderr) = (Shared::default(), Shared::default());
    let tools = Tools::default();
    let host = HostEnv {
        lookup,
        tools: &tools,
        env: KeyStoreEnv::from_process(),
    };
    let (mut out, mut err) = (stdout.clone(), stderr.clone());
    let command = run(request, host, stdin, &mut out, &mut err, stop);
    let driver = drive(stdout.clone(), stderr.clone(), sender);
    let (code, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(command, driver)
    })
    .await
    .expect("the run ends in time");
    Ran {
        code,
        stdout: stdout.text(),
        stderr: stderr.text(),
    }
}

/// Waits until `shared` holds `needle`, giving its text.
async fn wait_for(shared: &Shared, needle: &str) -> String {
    for _ in 0..1500 {
        let text = shared.text();
        if text.contains(needle) {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never saw {needle:?} in {}", shared.text());
}

/// The page URL the command printed.
fn page_url(stdout: &str) -> String {
    let start = stdout.find("open http://").expect("a page URL") + "open ".len();
    let rest = &stdout[start..];
    rest[..rest.find(' ').expect("the URL ends")].to_owned()
}

fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// The page's form action and manifest.
struct Page {
    action: String,
    manifest: Value,
    state: String,
    port: u16,
}

async fn fetch_page(url: &str) -> Page {
    let html = reqwest::get(url)
        .await
        .expect("the page answers")
        .text()
        .await
        .expect("the page has a body");
    let attribute = |name: &str| {
        let start = html.find(&format!("{name}=\"")).expect("the attribute") + name.len() + 2;
        unescape(&html[start..start + html[start..].find('"').expect("it ends")])
    };
    let action = attribute("action");
    let manifest = serde_json::from_str(&attribute("value")).expect("the manifest is JSON");
    let state = action
        .split_once("state=")
        .expect("the action carries the state")
        .1
        .to_owned();
    let port = url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse::<SocketAddr>()
        .expect("an address")
        .port();
    Page {
        action,
        manifest,
        state,
        port,
    }
}

/// GitHub's redirect to the page listener.
async fn redirect(port: u16, code: &str, state: &str) -> reqwest::StatusCode {
    reqwest::get(format!(
        "http://127.0.0.1:{port}/callback?code={code}&state={state}"
    ))
    .await
    .expect("the listener answers")
    .status()
}

/// The newest version of `name` in the store, as text.
async fn stored(db: &TestDatabase, name: &str) -> Option<String> {
    let config = load_store_config();
    let store = PgSecretStore::open(&config, &Tools::default(), KeyStoreEnv::from_process())
        .await
        .expect("the store opens");
    let pool = host_pool(db.config()).expect("a pool");
    let tx = PgTx::begin(&pool).await.expect("a transaction");
    let entry = store
        .read(&tx, &SecretRef(name.to_owned()))
        .await
        .expect("the entry reads");
    entry.map(|entry| String::from_utf8_lossy(entry.value.expose()).into_owned())
}

fn load_store_config() -> mintswarm_config::SecretStoreSettings {
    load_plane_config(
        "listen: 127.0.0.1:8080\ndatabase:\n  url: postgres://db/m\n",
        lookup,
    )
    .expect("the settings load")
    .secret_store
}

/// Asserts that no code, state or secret is in `texts`.
fn assert_clean(texts: &[&str], secrets: &[&str]) {
    for text in texts {
        for secret in [
            CODE,
            PEM,
            CLIENT_SECRET,
            WEBHOOK_SECRET,
            KEEPER_PEM,
            KEEPER_CLIENT_SECRET,
            KEEPER_WEBHOOK_SECRET,
            BEE_PEM,
            BEE_CLIENT_SECRET,
            BEE_WEBHOOK_SECRET,
        ]
        .iter()
        .chain(secrets)
        {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}

fn conversions(github: &Responder) -> usize {
    github
        .requests()
        .iter()
        .filter(|request| request.path.starts_with("/app-manifests/"))
        .count()
}

/// The `apps.sign-in` of the settings at `path`, checked to hold only references and ids.
fn assert_sign_in(path: &Path) {
    let config = load(path);
    let app = &config.apps[&AppRole::SignIn];
    assert_eq!(app.slug, SLUG);
    assert_eq!(app.id, 1_424_242);
    assert_eq!(app.client_id.as_deref(), Some(CLIENT_ID));
    assert_eq!(
        app.private_key,
        Some(SecretRef(format!("{SLUG}-private-key")))
    );
    assert_eq!(
        app.client_secret,
        Some(SecretRef(format!("{SLUG}-client-secret")))
    );
    assert_eq!(
        app.webhook_secret,
        Some(SecretRef(format!("{SLUG}-webhook-secret")))
    );
    let text = std::fs::read_to_string(path).expect("readable");
    assert!(text.starts_with("# the plane's settings\n"), "{text}");
}

async fn migrated() -> TestDatabase {
    pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0
}

/// Plays a loopback run: the page, the redirect, then one Enter for the Device Flow check.
async fn loopback(stdout: Shared, sender: mpsc::Sender<Vec<u8>>, dir: PathBuf) -> Page {
    let text = wait_for(&stdout, "open http://").await;
    assert!(dir.join(PAGE_FILE).exists(), "the page file is written");
    let page = fetch_page(&page_url(&text)).await;
    assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
    wait_for(&stdout, "press Enter once saved").await;
    assert!(!dir.join(PAGE_FILE).exists(), "the page file is removed");
    sender.send(b"\n".to_vec()).expect("stdin is open");
    page
}

#[tokio::test]
async fn a_loopback_redirect_stores_the_secrets_and_writes_only_references() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let seen = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&seen);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            let page = loopback(stdout, sender, dir).await;
            *kept.lock().expect("not poisoned") = Some(page);
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let page = seen.lock().expect("not poisoned").take().expect("the page");
    assert!(
        page.action
            .starts_with(&format!("{}/settings/apps/new?state=", github.base)),
        "{}",
        page.action
    );
    assert_eq!(page.manifest["name"], SLUG);
    assert_eq!(
        page.manifest["callback_urls"],
        serde_json::json!(["http://127.0.0.1:8080/auth/github/callback"])
    );
    assert_eq!(
        page.manifest["redirect_url"],
        format!("http://127.0.0.1:{}/callback", page.port)
    );
    assert_eq!(conversions(&github), 1);
    assert_eq!(
        stored(&db, &format!("{SLUG}-private-key")).await.as_deref(),
        Some(PEM)
    );
    assert_eq!(
        stored(&db, &format!("{SLUG}-client-secret"))
            .await
            .as_deref(),
        Some(CLIENT_SECRET)
    );
    assert_eq!(
        stored(&db, &format!("{SLUG}-webhook-secret"))
            .await
            .as_deref(),
        Some(WEBHOOK_SECRET)
    );
    assert_sign_in(&path);
    let file = std::fs::read_to_string(&path).expect("readable");
    assert_clean(&[&ran.stdout, &ran.stderr, &file], &[&page.state]);
    assert!(ran.stdout.contains("Device Flow is on"), "{}", ran.stdout);
}

fn signature(key: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256={hex}")
}

#[tokio::test]
async fn a_conversion_without_a_webhook_secret_stores_a_generated_one_the_receiver_verifies() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION_NO_WEBHOOK_SECRET);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            loopback(stdout, sender, dir).await;
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let generated = stored(&db, &format!("{SLUG}-webhook-secret"))
        .await
        .expect("a generated webhook secret");
    assert!(generated.len() >= 32, "a random secret");
    let config = load(&path);
    assert_eq!(
        config.apps[&AppRole::SignIn].webhook_secret,
        Some(SecretRef(format!("{SLUG}-webhook-secret")))
    );
    let file = std::fs::read_to_string(&path).expect("readable");
    assert_clean(&[&ran.stdout, &ran.stderr, &file], &[&generated]);

    let store = PgSecretStore::open(
        &config.secret_store,
        &Tools::default(),
        KeyStoreEnv::from_process(),
    )
    .await
    .expect("the store opens");
    let pool = host_pool(db.config()).expect("a pool");
    let tx = PgTx::begin(&pool).await.expect("a transaction");
    let secrets = webhook_secrets(&config, &store, &tx, None)
        .await
        .expect("the secrets read");
    let (receiver, _deliveries) = Receiver::channel(secrets, Limits::default());
    let body = br#"{"zen":"Keep it simple."}"#;
    let post = |key: &[u8]| {
        Request::post("/github/webhook/envoy")
            .header("x-github-event", "ping")
            .header("x-github-delivery", "d-1")
            .header("x-hub-signature-256", signature(key, body))
            .body(Body::from(body.to_vec()))
            .expect("a request")
    };
    let status = |request: Request<Body>| {
        let receiver = receiver.clone();
        async move {
            router(receiver)
                .oneshot(request)
                .await
                .expect("infallible")
                .status()
        }
    };
    assert_eq!(
        status(post(generated.as_bytes())).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        status(post(b"another secret")).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_pasted_address_gives_the_same_entries_and_one_conversion() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let state = Arc::new(Mutex::new(String::new()));
    let kept = Arc::clone(&state);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            wait_for(&stdout, "paste its address").await;
            let page = std::fs::read_to_string(dir.join(PAGE_FILE)).expect("the page file");
            let start = page.find("state=").expect("a state") + "state=".len();
            let state = page[start..start + page[start..].find('"').expect("ends")].to_owned();
            *kept.lock().expect("not poisoned") = state.clone();
            let port = page_url(&stdout.text())
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .parse::<SocketAddr>()
                .expect("an address")
                .port();
            let address = format!("http://127.0.0.1:{port}/callback?code={CODE}&state={state}\n");
            sender.send(address.into_bytes()).expect("stdin is open");
            wait_for(&stdout, "press Enter once saved").await;
            // A loopback redirect after the paste is never converted.
            let _ = reqwest::get(format!(
                "http://127.0.0.1:{port}/callback?code={CODE}&state={state}"
            ))
            .await;
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 1);
    assert_eq!(
        stored(&db, &format!("{SLUG}-private-key")).await.as_deref(),
        Some(PEM)
    );
    assert_eq!(
        stored(&db, &format!("{SLUG}-client-secret"))
            .await
            .as_deref(),
        Some(CLIENT_SECRET)
    );
    assert_eq!(
        stored(&db, &format!("{SLUG}-webhook-secret"))
            .await
            .as_deref(),
        Some(WEBHOOK_SECRET)
    );
    assert_sign_in(&path);
    let file = std::fs::read_to_string(&path).expect("readable");
    let state = state.lock().expect("not poisoned").clone();
    assert_clean(&[&ran.stdout, &ran.stderr, &file], &[&state]);
}

/// The manifest of a run whose settings end with `extra`, with what the run printed.
async fn manifest_of(extra: &str) -> (Value, Ran) {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(
        &connection_string(db.config()),
        &github.base,
        &format!("{OTHERS_SET}{extra}"),
    );
    let seen = Arc::new(Mutex::new(Value::Null));
    let kept = Arc::clone(&seen);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            let page = loopback(stdout, sender, dir).await;
            *kept.lock().expect("not poisoned") = page.manifest;
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let manifest = seen.lock().expect("not poisoned").clone();
    (manifest, ran)
}

#[tokio::test]
async fn without_a_webhook_url_the_hook_is_left_out_with_the_warning() {
    let (manifest, ran) = manifest_of("").await;
    assert!(manifest.get("hook_attributes").is_none(), "{manifest}");
    assert!(
        !manifest.to_string().contains("/github/webhook"),
        "{manifest}"
    );
    assert!(
        ran.stderr.contains("installation.webhook_url"),
        "{}",
        ran.stderr
    );
    let (manifest, ran) =
        manifest_of("installation:\n  webhook_url:\n    envoy: https://hooks.acme.test/envoy\n")
            .await;
    assert_eq!(
        manifest["hook_attributes"],
        serde_json::json!({"url": "https://hooks.acme.test/envoy", "active": true})
    );
    assert!(
        !ran.stderr.contains("no installation.webhook_url for envoy"),
        "{}",
        ran.stderr
    );
}

#[tokio::test]
async fn the_device_flow_check_waits_for_each_enter_after_a_loopback_redirect() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(400, r#"{"error":"device_flow_disabled"}"#);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, stderr, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            loopback(stdout.clone(), sender.clone(), dir).await;
            wait_for(&stderr, "Device Flow is not enabled").await;
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.contains("Device Flow is on"), "{}", ran.stdout);
    let devices = github
        .requests()
        .iter()
        .filter(|request| request.path == "/login/device/code")
        .count();
    assert_eq!(devices, 2);

    // A rerun that ends its input after one Enter leaves Device Flow unconfirmed.
    github.reply(400, r#"{"error":"device_flow_disabled"}"#);
    let ran = run_with(&path, |stdout, stderr, sender| async move {
        wait_for(&stdout, "press Enter once saved").await;
        sender.send(b"\n".to_vec()).expect("stdin is open");
        wait_for(&stderr, "Device Flow is not enabled").await;
        drop(sender);
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(
        ran.stderr.contains("run setup apps again"),
        "{}",
        ran.stderr
    );
}

#[tokio::test]
async fn a_rerun_with_the_app_set_only_checks_device_flow() {
    let github = Responder::start().await;
    github.reply(200, DEVICE_CODE);
    let extra = format!(
        "{OTHERS_SET}  sign-in:\n    slug: {SLUG}\n    id: 1424242\n    client_id: {CLIENT_ID}\n"
    );
    let (_dir, path) = settings("postgres://127.0.0.1:1/none", &github.base, &extra);
    let ran = run_with(&path, |stdout, _, sender| async move {
        wait_for(&stdout, "press Enter once saved").await;
        sender.send(b"\n".to_vec()).expect("stdin is open");
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 0);
    assert!(!ran.stdout.contains("to create"), "{}", ran.stdout);
}

#[tokio::test]
async fn a_bad_state_is_refused_and_the_command_keeps_waiting() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, _, sender| async move {
        let text = wait_for(&stdout, "open http://").await;
        let page = fetch_page(&page_url(&text)).await;
        assert_eq!(
            redirect(page.port, CODE, "not-the-state").await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
        wait_for(&stdout, "press Enter once saved").await;
        sender.send(b"\n".to_vec()).expect("stdin is open");
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 1);
}

#[tokio::test]
async fn a_stop_while_waiting_for_the_code_removes_the_page_file() {
    let db = migrated().await;
    let github = Responder::start().await;
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let stopped = async {
        let _ = stopped.await;
    };
    let page_file = dir.path().join(PAGE_FILE);
    let ran = run_stopped_with(&path, stopped, |stdout, _, _sender| {
        let page_file = page_file.clone();
        async move {
            wait_for(&stdout, "open http://").await;
            assert!(page_file.exists(), "the page file is written");
            stop.send(()).expect("the run waits");
        }
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(
        ran.stderr.contains(
            "mintswarm-server setup apps: redirect: failed: no redirect came from GitHub (stopped by a signal)\n"
        ),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr
            .contains("a private App cannot be seen without credentials"),
        "{}",
        ran.stderr
    );
    assert!(!page_file.exists(), "the page file is removed");
    assert_eq!(conversions(&github), 0);
    assert_eq!(github.requests().len(), 1, "only the name's read");
}

#[tokio::test]
async fn a_stop_at_the_device_flow_prompt_says_to_run_setup_apps_again() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let stopped = async {
        let _ = stopped.await;
    };
    let ran = run_stopped_with(&path, stopped, |stdout, stderr, sender| async move {
        let text = wait_for(&stdout, "open http://").await;
        let page = fetch_page(&page_url(&text)).await;
        assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
        wait_for(&stdout, "press Enter once saved").await;
        stop.send(()).expect("the run waits");
        // Stdin stays open until the stop is reported, so its end cannot race the stop.
        wait_for(&stderr, "stopped by a signal").await;
        drop(sender);
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(
        ran.stderr.contains(&format!(
            "stopped by a signal: {SLUG} is stored, but Device Flow is unconfirmed; run setup apps again to finish"
        )),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("page file"), "{}", ran.stderr);
    assert_sign_in(&path);
}

#[tokio::test]
async fn an_unreachable_database_is_refused_before_the_page() {
    let github = Responder::start().await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = closed.local_addr().expect("an address").port();
    drop(closed);
    let (dir, path) = settings(
        &format!("postgres://mintswarm@127.0.0.1:{port}/mintswarm"),
        &github.base,
        OTHERS_SET,
    );
    let ran = run_with(&path, |_, _, _sender| async {}).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    assert!(
        ran.stderr.contains("mintswarm-server setup apps: key-store: failed: the key store cannot be opened, migrated or written"),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr
            .contains("mintswarm-server setup apps: on GitHub: nothing was created\n"),
        "{}",
        ran.stderr
    );
    assert!(ran.stdout.contains("manifest: done: "), "{}", ran.stdout);
    assert!(!ran.stdout.contains("open http://"), "{}", ran.stdout);
    assert!(!dir.path().join(PAGE_FILE).exists());
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn an_unmigrated_database_is_migrated_before_the_page() {
    let db = pg::database().await.expect("a database");
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            let text = wait_for(&stdout, "open http://").await;
            let applied = text
                .lines()
                .find_map(|line| line.split_once("(applied ").map(|(_, rest)| rest))
                .and_then(|rest| rest.split(' ').next())
                .and_then(|count| count.parse::<usize>().ok())
                .expect("the migrations are reported");
            assert!(applied > 0, "{text}");
            loopback(stdout, sender, dir).await;
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        stored(&db, &format!("{SLUG}-private-key")).await.as_deref(),
        Some(PEM)
    );
    assert_sign_in(&path);
}

/// The lines `setup apps` writes on stderr for `step`'s failure with `outcome` from `facts`: the
/// model's render of the same report, each line after the command's prefix.
fn failure_lines(step: Step, outcome: Outcome, facts: Facts) -> String {
    Report::new(step, State::Failed(outcome), facts)
        .expect("a report")
        .lines()
        .iter()
        .map(|line| format!("mintswarm-server setup apps: {line}\n"))
        .collect()
}

/// The facts of [`SLUG`] on the scripted GitHub at `web`.
fn facts(web: &str) -> Facts {
    let mut facts = Facts::new(SLUG);
    facts.web = web.to_owned();
    facts
}

/// The recovery command a failure names for the settings at `path`.
fn recover_command(path: &Path, client_id: &str, key: bool) -> String {
    let mut command = format!(
        "mintswarm-server setup apps --config {} --base-name {SLUG} --recover --client-id {client_id}",
        path.display()
    );
    if key {
        command.push_str(" --key KEY_FILE");
    }
    command
}

/// Asserts that the settings at `path` hold no `apps.sign-in` and nothing of [`SLUG`] is stored.
async fn assert_nothing_stored(db: &TestDatabase, path: &Path) {
    assert!(!load(path).apps.contains_key(&AppRole::SignIn));
    for entry in ["private-key", "client-secret", "webhook-secret"] {
        assert_eq!(
            stored(db, &format!("{SLUG}-{entry}")).await,
            None,
            "{entry}"
        );
    }
}

#[tokio::test]
async fn a_manifest_github_would_refuse_is_refused_before_anything() {
    let github = Responder::start().await;
    let (dir, path) = settings("postgres://127.0.0.1:1/none", &github.base, OTHERS_SET);
    let mut request = request(&path);
    request.base_name = "m".repeat(35);
    let ran = run_request(&request, std::future::pending(), |_, _, _sender| async {}).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    let mut expected = Facts::new("m".repeat(35));
    expected.web = github.base.clone();
    expected.fields = vec!["name: longer than 34 characters".to_owned()];
    assert_eq!(
        ran.stderr,
        failure_lines(Step::Manifest, Outcome::Invalid, expected)
    );
    assert!(github.requests().is_empty());
    assert!(!dir.path().join(PAGE_FILE).exists());
    assert_clean(&[&ran.stdout, &ran.stderr], &[]);
}

#[tokio::test]
async fn a_public_app_holding_the_name_is_refused_before_the_page() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(200, APPS_SLUG_200);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |_, _, _sender| async {}).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    assert!(
        ran.stderr.ends_with(&failure_lines(
            Step::Name,
            Outcome::Taken,
            facts(&github.base)
        )),
        "{}",
        ran.stderr
    );
    let requests = github.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, format!("/apps/{SLUG}"));
    assert_eq!(requests[0].header("authorization"), None);
    assert!(!dir.path().join(PAGE_FILE).exists());
    assert!(!ran.stdout.contains("open http://"), "{}", ran.stdout);
    assert_nothing_stored(&db, &path).await;
    assert_clean(&[&ran.stdout, &ran.stderr], &[]);
}

#[tokio::test]
async fn settings_that_cannot_take_the_block_are_refused_before_the_page() {
    let db = migrated().await;
    let github = Responder::start().await;
    let (dir, path) = settings(&connection_string(db.config()), &github.base, "apps: {}\n");
    let ran = run_with(&path, |_, _, _sender| async {}).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    let mut expected = facts(&github.base);
    expected.detail = Some(
        "apps is not a block mapping; rewrite it as `apps:` with one entry per line".to_owned(),
    );
    assert!(
        ran.stderr.ends_with(&failure_lines(
            Step::Settings,
            Outcome::NotInsertable,
            expected
        )),
        "{}",
        ran.stderr
    );
    assert!(github.requests().is_empty());
    assert!(!dir.path().join(PAGE_FILE).exists());
}

#[tokio::test]
async fn a_held_page_address_is_refused_before_the_page() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let held = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let mut request = request(&path);
    request.page_listen = held.local_addr().expect("an address");
    let ran = run_request(&request, std::future::pending(), |_, _, _sender| async {}).await;
    drop(held);
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("mintswarm-server setup apps: page: failed: the page cannot be served (cannot listen on 127.0.0.1:"),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr
            .contains("mintswarm-server setup apps: on GitHub: nothing was created\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(conversions(&github), 0);
    assert!(!dir.path().join(PAGE_FILE).exists());
}

#[tokio::test]
async fn a_malformed_code_is_reported_and_the_run_keeps_waiting() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, stderr, sender| async move {
        let text = wait_for(&stdout, "open http://").await;
        let page = fetch_page(&page_url(&text)).await;
        assert_eq!(
            redirect(page.port, "bad%2Fcode", &page.state).await,
            StatusCode::BAD_REQUEST
        );
        wait_for(&stderr, "code: failed:").await;
        assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
        wait_for(&stdout, "press Enter once saved").await;
        sender.send(b"\n".to_vec()).expect("stdin is open");
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    // The page is still served, so the report says to paste the redirect again, not to delete.
    let mut waiting = facts(&github.base);
    waiting.page_url = Some("http://127.0.0.1/".to_owned());
    assert!(
        ran.stderr
            .contains(&failure_lines(Step::Code, Outcome::Malformed, waiting)),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr
            .contains("next: paste the address of GitHub's redirect again"),
        "{}",
        ran.stderr
    );
    assert_eq!(conversions(&github), 1);
    assert_sign_in(&path);
    assert_clean(&[&ran.stdout, &ran.stderr], &[]);
}

#[tokio::test]
async fn a_failed_conversion_is_sent_once_and_names_the_app_and_the_recovery() {
    for (status, body, outcome) in [
        (404, Some(CONVERSION_404), Outcome::Spent),
        (422, Some(CONVERSION_422), Outcome::Refused),
        (0, None, Outcome::Unreachable),
    ] {
        let db = migrated().await;
        let github = Responder::start().await;
        github.reply(404, APPS_SLUG_404);
        match body {
            Some(body) => github.reply(status, body),
            None => github.drop_connection(),
        }
        github.reply(201, CONVERSION);
        let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
        let ran = run_with(&path, |stdout, _, _sender| async move {
            let text = wait_for(&stdout, "open http://").await;
            let page = fetch_page(&page_url(&text)).await;
            assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
        })
        .await;
        assert_eq!(ran.code, FAILED, "{}", ran.stderr);
        assert_eq!(conversions(&github), 1, "{outcome:?}");
        let mut expected = facts(&github.base);
        expected.recover = Some(recover_command(&path, "CLIENT_ID", true));
        expected.status = (outcome == Outcome::Refused).then_some(status);
        assert!(
            ran.stderr
                .ends_with(&failure_lines(Step::Conversion, outcome, expected)),
            "{outcome:?}: {}",
            ran.stderr
        );
        assert_nothing_stored(&db, &path).await;
        let file = std::fs::read_to_string(&path).expect("readable");
        assert_clean(&[&ran.stdout, &ran.stderr, &file], &[]);
        assert!(!ran.stderr.contains("Validation Failed"), "{}", ran.stderr);
    }
}

#[tokio::test]
async fn differing_permissions_are_reported_and_the_run_goes_on() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION_201_DIFFERS);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            loopback(stdout, sender, dir).await;
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let line = ran
        .stderr
        .lines()
        .find(|line| line.contains("permissions: failed:"))
        .expect("the permissions report");
    for field in [
        "permission:pull_requests=none",
        "permission:organization_projects=none",
        "event:projects_v2_item=none",
    ] {
        assert!(line.contains(field), "{line}");
    }
    assert!(
        ran.stderr
            .contains("next: correct them on mintswarm-acme (id 1424242)'s settings page"),
        "{}",
        ran.stderr
    );
    assert_sign_in(&path);
}

#[tokio::test]
async fn grants_that_cannot_be_compared_keep_the_app_and_are_reported() {
    let db = migrated().await;
    let github = Responder::start().await;
    let mut conversion: serde_json::Value = serde_json::from_str(CONVERSION).expect("the fixture");
    conversion["permissions"] = serde_json::json!("all");
    github.reply(404, APPS_SLUG_404);
    github.reply(201, conversion.to_string());
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            loopback(stdout, sender, dir).await;
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stderr.contains(
            "permissions: failed: GitHub's answer lists mintswarm-acme (id 1424242)'s \
             permissions or events in a shape that cannot be compared with the manifest"
        ),
        "{}",
        ran.stderr
    );
    assert_sign_in(&path);
}

#[tokio::test]
async fn a_failed_store_write_names_what_exists_and_the_recovery() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION);
    let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let database = db.config().clone();
    let ran = run_with(&path, |stdout, _, sender| async move {
        let text = wait_for(&stdout, "open http://").await;
        let (client, connection) = database
            .connect(tokio_postgres::NoTls)
            .await
            .expect("the database connects");
        tokio::spawn(connection);
        client
            .batch_execute("ALTER TABLE mintswarm.secret_versions RENAME TO secret_versions_gone")
            .await
            .expect("the store's table is renamed");
        let page = fetch_page(&page_url(&text)).await;
        assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
        wait_for(&stdout, "key-store: waiting:").await;
        drop(sender);
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(
        ran.stdout.contains("next: press Enter to try again"),
        "{}",
        ran.stdout
    );
    let mut expected = facts(&github.base);
    expected.id = Some(1_424_242);
    expected.recover = Some(recover_command(&path, CLIENT_ID, true));
    assert!(
        ran.stderr.ends_with(&failure_lines(
            Step::KeyStore,
            Outcome::WriteFailed,
            expected
        )),
        "{}",
        ran.stderr
    );
    assert_eq!(conversions(&github), 1);
    assert!(!load(&path).apps.contains_key(&AppRole::SignIn));
    let file = std::fs::read_to_string(&path).expect("readable");
    assert_clean(&[&ran.stdout, &ran.stderr, &file], &[]);
}

/// [`CONVERSION`] with a real RSA key as its `pem`, which `GET /app`'s JWT can be signed with.
fn conversion_with_key() -> String {
    let mut body: Value = serde_json::from_str(CONVERSION).expect("the fixture is JSON");
    body["pem"] = Value::String(String::from_utf8_lossy(support::private_key()).into_owned());
    body.to_string()
}

/// The lines of the key's PEM, which no output may hold.
fn key_lines() -> Vec<String> {
    String::from_utf8_lossy(support::private_key())
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_failed_settings_write_is_finished_by_a_recovery_from_the_stored_entries() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(201, conversion_with_key());
    let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let original = std::fs::read_to_string(&path).expect("readable");
    let broken = format!("{original}apps: {{}}\n");
    let settings_path = path.clone();
    let ran = run_with(&path, |stdout, _, sender| async move {
        let text = wait_for(&stdout, "open http://").await;
        std::fs::write(&settings_path, &broken).expect("the settings are rewritten");
        let page = fetch_page(&page_url(&text)).await;
        assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
        wait_for(&stdout, "settings: waiting:").await;
        drop(sender);
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    let mut expected = facts(&github.base);
    expected.id = Some(1_424_242);
    expected.fields = vec![
        format!("{SLUG}-private-key"),
        format!("{SLUG}-client-secret"),
        format!("{SLUG}-webhook-secret"),
    ];
    expected.recover = Some(recover_command(&path, CLIENT_ID, false));
    assert!(
        ran.stderr.ends_with(&failure_lines(
            Step::Settings,
            Outcome::WriteFailed,
            expected
        )),
        "{}",
        ran.stderr
    );
    assert!(!ran.stderr.contains("by hand"), "{}", ran.stderr);
    assert_eq!(
        stored(&db, &format!("{SLUG}-client-secret"))
            .await
            .as_deref(),
        Some(CLIENT_SECRET)
    );
    let mut lines = key_lines();
    assert_clean(
        &[&ran.stdout, &ran.stderr],
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );

    // The settings are fixed, and the recovery writes only them, from the stored entries.
    std::fs::write(&path, &original).expect("the settings are restored");
    github.reply(200, APP_200);
    github.reply(200, DEVICE_CODE);
    let recovery = Recovery {
        client_id: CLIENT_ID.to_owned(),
        key: None,
    };
    let ran = recover_with(&path, recovery, |stdout, _, sender| async move {
        wait_for(&stdout, "press Enter once saved").await;
        sender.send(b"\n".to_vec()).expect("stdin is open");
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(!ran.stdout.contains("paste it here"), "{}", ran.stdout);
    assert!(ran.stdout.contains("app-key: done: "), "{}", ran.stdout);
    assert_sign_in(&path);
    assert_eq!(
        stored(&db, &format!("{SLUG}-webhook-secret"))
            .await
            .as_deref(),
        Some(WEBHOOK_SECRET)
    );
    let paths: Vec<_> = github
        .requests()
        .iter()
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect();
    assert!(
        paths.contains(&("GET".to_owned(), "/app".to_owned())),
        "{paths:?}"
    );
    assert!(
        !paths.iter().any(|(_, path)| path == "/app/hook/config"),
        "{paths:?}"
    );
    let file = std::fs::read_to_string(&path).expect("readable");
    lines.push(CODE.to_owned());
    assert_clean(
        &[&ran.stdout, &ran.stderr, &file],
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

/// A key file with the test key, in `dir`.
fn key_file(dir: &Path) -> PathBuf {
    let path = dir.join("downloaded.private-key.pem");
    std::fs::write(&path, support::private_key()).expect("the key is written");
    path
}

/// The client secret pasted at the recovery's prompt.
const NEW_CLIENT_SECRET: &str = "fixture-new-client-s3cret-4d5e";

/// Runs a recovery with a new key on settings with `extra`, pasting [`NEW_CLIENT_SECRET`] and
/// confirming Device Flow, against `github`.
async fn recover_new_key(
    db: &TestDatabase,
    github: &Responder,
    extra: &str,
) -> (Ran, PathBuf, TempDir) {
    let (dir, path) = settings(
        &connection_string(db.config()),
        &github.base,
        &format!("{OTHERS_SET}{extra}"),
    );
    let recovery = Recovery {
        client_id: CLIENT_ID.to_owned(),
        key: Some(key_file(dir.path())),
    };
    let ran = recover_with(&path, recovery, |stdout, _, sender| async move {
        wait_for(&stdout, "paste it here:").await;
        sender
            .send(format!("{NEW_CLIENT_SECRET}\n").into_bytes())
            .expect("stdin is open");
        wait_for(&stdout, "press Enter once saved").await;
        sender.send(b"\n".to_vec()).expect("stdin is open");
    })
    .await;
    (ran, path, dir)
}

#[tokio::test]
async fn a_recovery_with_a_new_key_stores_all_three_entries_and_then_the_settings() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(200, APP_200);
    github.reply(200, DEVICE_CODE);
    let (ran, path, _dir) = recover_new_key(&db, &github, "").await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        stored(&db, &format!("{SLUG}-private-key")).await.as_deref(),
        Some(String::from_utf8_lossy(support::private_key()).as_ref())
    );
    assert_eq!(
        stored(&db, &format!("{SLUG}-client-secret"))
            .await
            .as_deref(),
        Some(NEW_CLIENT_SECRET)
    );
    let generated = stored(&db, &format!("{SLUG}-webhook-secret"))
        .await
        .expect("a generated webhook secret");
    assert!(generated.len() >= 32, "a random secret");
    assert_sign_in(&path);
    let requests = github.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/app");
    assert!(
        requests[0]
            .header("authorization")
            .is_some_and(|value| value.starts_with("Bearer ")),
        "a JWT"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.path == "/app/hook/config"),
        "no webhook URL, so no PATCH"
    );
    assert!(ran.stdout.contains("permissions: done: "), "{}", ran.stdout);
    let file = std::fs::read_to_string(&path).expect("readable");
    let mut secrets = key_lines();
    secrets.push(NEW_CLIENT_SECRET.to_owned());
    secrets.push(generated);
    assert_clean(
        &[&ran.stdout, &ran.stderr, &file],
        &secrets.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn a_recovery_sends_the_webhook_secret_only_with_the_webhook_url() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(200, APP_200);
    github.reply(200, HOOK_CONFIG_200);
    github.reply(200, DEVICE_CODE);
    let (ran, path, _dir) = recover_new_key(
        &db,
        &github,
        "installation:\n  webhook_url:\n    envoy: https://hooks.acme.test/envoy\n",
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let generated = stored(&db, &format!("{SLUG}-webhook-secret"))
        .await
        .expect("a generated webhook secret");
    let patch = github
        .requests()
        .into_iter()
        .find(|request| request.path == "/app/hook/config")
        .expect("the PATCH");
    assert_eq!(patch.method, "PATCH");
    let body: Value = serde_json::from_str(&patch.body).expect("a JSON body");
    assert_eq!(body, serde_json::json!({ "secret": generated }));
    assert!(
        ran.stdout.contains("webhook-secret: done: "),
        "{}",
        ran.stdout
    );
    assert_sign_in(&path);
    let file = std::fs::read_to_string(&path).expect("readable");
    let mut secrets = key_lines();
    secrets.push(NEW_CLIENT_SECRET.to_owned());
    secrets.push(generated);
    assert_clean(
        &[&ran.stdout, &ran.stderr, &file],
        &secrets.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn a_recovery_stores_nothing_for_a_refused_key_or_another_app() {
    for (client_id, status, body, outcome) in [
        (CLIENT_ID, 401, APP_401, Outcome::Refused),
        ("Iv23liAnotherClient", 200, APP_200, Outcome::OtherApp),
    ] {
        let db = migrated().await;
        let github = Responder::start().await;
        github.reply(status, body);
        let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
        let recovery = Recovery {
            client_id: client_id.to_owned(),
            key: Some(key_file(dir.path())),
        };
        let ran = recover_with(&path, recovery, |_, _, _sender| async {}).await;
        assert_eq!(ran.code, REFUSED, "{outcome:?}: {}", ran.stderr);
        let mut expected = facts(&github.base);
        expected.rerun = Some(recover_command(&path, client_id, false));
        if outcome == Outcome::Refused {
            expected.status = Some(401);
        } else {
            expected.fields = vec![
                format!("slug:{SLUG}"),
                format!("client_id:{CLIENT_ID}"),
                "owner:acme".to_owned(),
            ];
        }
        assert!(
            ran.stderr
                .ends_with(&failure_lines(Step::AppKey, outcome, expected)),
            "{outcome:?}: {}",
            ran.stderr
        );
        assert_eq!(github.requests().len(), 1);
        assert_nothing_stored(&db, &path).await;
        let secrets = key_lines();
        assert_clean(
            &[&ran.stdout, &ran.stderr],
            &secrets.iter().map(String::as_str).collect::<Vec<_>>(),
        );
    }
}

#[tokio::test]
async fn a_recovery_without_a_key_is_refused() {
    let db = migrated().await;
    let github = Responder::start().await;
    let (_dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let recovery = Recovery {
        client_id: CLIENT_ID.to_owned(),
        key: None,
    };
    let ran = recover_with(&path, recovery, |_, _, _sender| async {}).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("app-key: failed: there is no usable key for mintswarm-acme"),
        "{}",
        ran.stderr
    );
    assert!(github.requests().is_empty());
    assert_nothing_stored(&db, &path).await;
}

#[tokio::test]
async fn a_recovery_with_every_apps_entry_set_is_refused() {
    let github = Responder::start().await;
    let extra = format!(
        "{OTHERS_SET}  sign-in:\n    slug: {SLUG}\n    id: 1424242\n    client_id: {CLIENT_ID}\n"
    );
    let (_dir, path) = settings("postgres://127.0.0.1:1/none", &github.base, &extra);
    let recovery = Recovery {
        client_id: CLIENT_ID.to_owned(),
        key: None,
    };
    let ran = recover_with(&path, recovery, |_, _, _sender| async {}).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr);
    assert!(
        ran.stderr.contains("every apps entry is set"),
        "{}",
        ran.stderr
    );
    assert!(github.requests().is_empty());
}

/// Waits for the form of the App `name`, gives the page file's text and the page as served, and
/// checks that the page names that App. Every round's page is served at the same address.
async fn page_of(stdout: &Shared, dir: &Path, name: &str) -> (String, Page) {
    let form = format!("form: waiting: GitHub's form creates {name} and");
    let text = wait_for(stdout, &form).await;
    let file = std::fs::read_to_string(dir.join(PAGE_FILE)).expect("the page file");
    let page = fetch_page(&page_url(&text)).await;
    assert_eq!(page.manifest["name"], name);
    (file, page)
}

/// Answers the page of the App `name` by its loopback redirect, giving the page.
async fn redirected(stdout: &Shared, dir: &Path, name: &str) -> Page {
    let (_, page) = page_of(stdout, dir, name).await;
    assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
    page
}

/// A GitHub that answers the three names' reads, the three conversions, then a device code.
async fn three_conversions() -> Responder {
    let github = Responder::start().await;
    for _ in APP_SPECS {
        github.reply(404, APPS_SLUG_404);
    }
    for conversion in [CONVERSION, CONVERSION_KEEPER, CONVERSION_BEE] {
        github.reply(201, conversion);
    }
    github.reply(200, DEVICE_CODE);
    github
}

/// The `default_permissions` of `permissions`, as a manifest holds them.
fn permissions_json(permissions: &[(&str, &str)]) -> Value {
    Value::Object(
        permissions
            .iter()
            .map(|(name, access)| ((*name).to_owned(), Value::from(*access)))
            .collect(),
    )
}

/// Asserts that the store holds the keeper's and the bee's private keys and webhook secrets,
/// and no client secret of either.
async fn assert_keeper_and_bee_stored(db: &TestDatabase) {
    for (role, pem, webhook) in [
        (AppRole::Keeper, KEEPER_PEM, KEEPER_WEBHOOK_SECRET),
        (AppRole::Bee, BEE_PEM, BEE_WEBHOOK_SECRET),
    ] {
        let slug = app_name(SLUG, role);
        assert_eq!(
            stored(db, &format!("{slug}-private-key")).await.as_deref(),
            Some(pem)
        );
        assert_eq!(
            stored(db, &format!("{slug}-webhook-secret"))
                .await
                .as_deref(),
            Some(webhook)
        );
        assert_eq!(stored(db, &format!("{slug}-client-secret")).await, None);
    }
}

/// Asserts that the settings at `path` hold `apps.<role>` of `role`, with id `id`, with only its
/// references, and no client id or client secret.
fn assert_role(path: &Path, role: AppRole, id: u64) {
    let config = load(path);
    let slug = app_name(SLUG, role);
    let app = &config.apps[&role];
    assert_eq!(app.slug, slug);
    assert_eq!(app.id, id);
    assert_eq!(
        app.private_key,
        Some(SecretRef(format!("{slug}-private-key")))
    );
    assert_eq!(
        app.webhook_secret,
        Some(SecretRef(format!("{slug}-webhook-secret")))
    );
    assert_eq!(app.client_secret, None);
    assert_eq!(app.client_id, None);
}

/// Asserts that the settings at `path` hold `apps.keeper` and `apps.bee` with only their
/// references and ids, and no client id or client secret.
fn assert_keeper_and_bee(path: &Path) {
    assert_role(path, AppRole::Keeper, KEEPER_ID);
    assert_role(path, AppRole::Bee, BEE_ID);
}

/// A run with no `apps` on settings ending with `extra`, each page answered by its loopback
/// redirect: the pages in creation order, what the run printed, the database and the settings.
async fn three_by_loopback(extra: &str) -> (Vec<Page>, Ran, TestDatabase, TempDir, PathBuf) {
    let db = migrated().await;
    let github = three_conversions().await;
    let (dir, path) = settings(&connection_string(db.config()), &github.base, extra);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            for spec in APP_SPECS {
                let page = redirected(&stdout, &dir, &app_name(SLUG, spec.role)).await;
                kept.lock().expect("not poisoned").push(page);
            }
            wait_for(&stdout, "press Enter once saved").await;
            assert!(!dir.join(PAGE_FILE).exists(), "the page file is removed");
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 3);
    let pages = std::mem::take(&mut *seen.lock().expect("not poisoned"));
    (pages, ran, db, dir, path)
}

#[tokio::test]
async fn a_loopback_run_creates_the_three_apps_and_writes_only_references() {
    let (pages, ran, db, _dir, path) = three_by_loopback("").await;
    assert_eq!(pages.len(), 3);
    for (spec, page) in APP_SPECS.iter().zip(&pages) {
        assert_eq!(page.manifest["name"], app_name(SLUG, spec.role));
        assert_eq!(
            page.manifest["default_permissions"],
            permissions_json(spec.default_permissions),
            "{:?}",
            spec.role
        );
        assert_eq!(
            page.manifest["default_events"],
            serde_json::json!(spec.events),
            "{:?}",
            spec.role
        );
        // A loopback origin without webhook URLs creates every App with its webhook inactive.
        assert!(
            page.manifest.get("hook_attributes").is_none(),
            "{}",
            page.manifest
        );
        // GitHub gave each App the permissions and events of its role's spec.
        let name = app_name(SLUG, spec.role);
        assert!(
            ran.stdout.contains(&format!(
                "permissions: done: {name} (id {}) has the manifest's permissions and events",
                match spec.role {
                    AppRole::SignIn => 1_424_242,
                    AppRole::Keeper => KEEPER_ID,
                    AppRole::Bee => BEE_ID,
                }
            )),
            "{}",
            ran.stdout
        );
    }
    assert_eq!(
        pages[1].manifest["default_events"].as_array().map(Vec::len),
        Some(15)
    );
    assert_eq!(pages[2].manifest["default_events"], serde_json::json!([]));
    assert_eq!(
        stored(&db, &format!("{SLUG}-private-key")).await.as_deref(),
        Some(PEM)
    );
    assert_eq!(
        stored(&db, &format!("{SLUG}-client-secret"))
            .await
            .as_deref(),
        Some(CLIENT_SECRET)
    );
    assert_keeper_and_bee_stored(&db).await;
    assert_sign_in(&path);
    assert_keeper_and_bee(&path);
    let file = std::fs::read_to_string(&path).expect("readable");
    let states: Vec<&str> = pages.iter().map(|page| page.state.as_str()).collect();
    assert_clean(&[&ran.stdout, &ran.stderr, &file], &states);
    assert!(ran.stdout.contains("Device Flow is on"), "{}", ran.stdout);
}

#[tokio::test]
async fn pasted_codes_create_the_three_apps_with_the_same_entries() {
    let db = migrated().await;
    let github = three_conversions().await;
    let (dir, path) = settings(&connection_string(db.config()), &github.base, "");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            for (index, spec) in APP_SPECS.iter().enumerate() {
                let (file, page) = page_of(&stdout, &dir, &app_name(SLUG, spec.role)).await;
                assert!(
                    file.contains(&page.state),
                    "the page file carries the state"
                );
                let line = if index == 0 {
                    format!(
                        "http://127.0.0.1:{}/callback?code={CODE}&state={}\n",
                        page.port, page.state
                    )
                } else {
                    format!("{CODE}\n")
                };
                kept.lock().expect("not poisoned").push(page.state);
                sender.send(line.into_bytes()).expect("stdin is open");
            }
            wait_for(&stdout, "press Enter once saved").await;
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 3);
    assert_eq!(
        stored(&db, &format!("{SLUG}-private-key")).await.as_deref(),
        Some(PEM)
    );
    assert_keeper_and_bee_stored(&db).await;
    assert_sign_in(&path);
    assert_keeper_and_bee(&path);
    let file = std::fs::read_to_string(&path).expect("readable");
    let states = seen.lock().expect("not poisoned").clone();
    let states: Vec<&str> = states.iter().map(String::as_str).collect();
    assert_clean(&[&ran.stdout, &ran.stderr, &file], &states);
}

#[tokio::test]
async fn a_rerun_with_only_the_sign_in_app_set_creates_the_keeper_and_the_bee() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION_KEEPER);
    github.reply(201, CONVERSION_BEE);
    github.reply(200, DEVICE_CODE);
    let extra = format!(
        "apps:\n  sign-in:\n    slug: {SLUG}\n    id: 1424242\n    client_id: {CLIENT_ID}\n"
    );
    let (dir, path) = settings(&connection_string(db.config()), &github.base, &extra);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            for role in [AppRole::Keeper, AppRole::Bee] {
                redirected(&stdout, &dir, &app_name(SLUG, role)).await;
            }
            wait_for(&stdout, "press Enter once saved").await;
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 2);
    assert!(
        ran.stdout
            .contains("apps.sign-in is set: creating nothing for it"),
        "{}",
        ran.stdout
    );
    assert!(
        !ran.stdout
            .contains(&format!("GitHub's form creates {SLUG} and")),
        "{}",
        ran.stdout
    );
    let names: Vec<String> = github
        .requests()
        .iter()
        .filter(|request| request.path.starts_with("/apps/"))
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(
        names,
        [
            format!("/apps/{}", app_name(SLUG, AppRole::Keeper)),
            format!("/apps/{}", app_name(SLUG, AppRole::Bee)),
        ]
    );
    assert!(ran.stdout.contains("Device Flow is on"), "{}", ran.stdout);
    assert_keeper_and_bee_stored(&db).await;
    assert_keeper_and_bee(&path);
    assert_eq!(
        load(&path).apps[&AppRole::SignIn].client_id.as_deref(),
        Some(CLIENT_ID)
    );
}

#[tokio::test]
async fn a_stop_on_the_keepers_page_keeps_the_sign_in_app_and_a_rerun_creates_the_rest() {
    let db = migrated().await;
    let github = Responder::start().await;
    for _ in APP_SPECS {
        github.reply(404, APPS_SLUG_404);
    }
    github.reply(201, CONVERSION);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, "");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let stopped = async {
        let _ = stopped.await;
    };
    let ran = run_stopped_with(&path, stopped, |stdout, stderr, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            redirected(&stdout, &dir, SLUG).await;
            page_of(&stdout, &dir, &app_name(SLUG, AppRole::Keeper)).await;
            stop.send(()).expect("the run waits");
            wait_for(&stderr, "stopped by a signal").await;
            drop(sender);
        }
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    let mut keeper = facts(&github.base);
    keeper.name = app_name(SLUG, AppRole::Keeper);
    keeper.detail = Some("stopped by a signal".to_owned());
    assert!(
        ran.stderr.ends_with(&format!(
            "{}mintswarm-server setup apps: this run wrote apps.sign-in; a rerun creates only \
             the Apps whose apps entry is not set\n",
            failure_lines(Step::Redirect, Outcome::NoRedirect, keeper)
        )),
        "{}",
        ran.stderr
    );
    assert!(
        !dir.path().join(PAGE_FILE).exists(),
        "the page file is removed"
    );
    assert_sign_in(&path);
    assert!(!load(&path).apps.contains_key(&AppRole::Keeper));
    assert_eq!(conversions(&github), 1);

    github.reply(404, APPS_SLUG_404);
    github.reply(404, APPS_SLUG_404);
    github.reply(201, CONVERSION_KEEPER);
    github.reply(201, CONVERSION_BEE);
    github.reply(200, DEVICE_CODE);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            for role in [AppRole::Keeper, AppRole::Bee] {
                redirected(&stdout, &dir, &app_name(SLUG, role)).await;
            }
            wait_for(&stdout, "press Enter once saved").await;
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(conversions(&github), 3);
    assert_sign_in(&path);
    assert_keeper_and_bee(&path);
}

/// [`CONVERSION_KEEPER`] with a real RSA key as its `pem`, which `GET /app`'s JWT can be signed
/// with.
fn keeper_conversion_with_key() -> String {
    let mut body: Value = serde_json::from_str(CONVERSION_KEEPER).expect("the fixture is JSON");
    body["pem"] = Value::String(String::from_utf8_lossy(support::private_key()).into_owned());
    body.to_string()
}

/// `GET /app`'s answer for the keeper's App: [`CONVERSION_KEEPER`] without its credentials.
fn keeper_app() -> String {
    let mut body: Value = serde_json::from_str(CONVERSION_KEEPER).expect("the fixture is JSON");
    let object = body.as_object_mut().expect("an object");
    for key in ["client_secret", "webhook_secret", "pem"] {
        object.remove(key);
    }
    body.to_string()
}

#[tokio::test]
async fn a_failed_settings_write_on_the_keepers_round_is_recovered_and_the_bee_created_after() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(404, APPS_SLUG_404);
    github.reply(404, APPS_SLUG_404);
    github.reply(201, keeper_conversion_with_key());
    let extra = format!(
        "apps:\n  sign-in:\n    slug: {SLUG}\n    id: 1424242\n    client_id: {CLIENT_ID}\n"
    );
    let (dir, path) = settings(&connection_string(db.config()), &github.base, &extra);
    let original = std::fs::read_to_string(&path).expect("readable");
    let broken = format!("{original}apps: {{}}\n");
    let settings_path = path.clone();
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            let (_, page) = page_of(&stdout, &dir, &app_name(SLUG, AppRole::Keeper)).await;
            std::fs::write(&settings_path, &broken).expect("the settings are rewritten");
            assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
            wait_for(&stdout, "settings: waiting:").await;
            drop(sender);
        }
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert_eq!(conversions(&github), 1);
    let keeper = app_name(SLUG, AppRole::Keeper);
    let mut expected = facts(&github.base);
    expected.name.clone_from(&keeper);
    expected.id = Some(KEEPER_ID);
    expected.fields = vec![
        format!("{keeper}-private-key"),
        format!("{keeper}-webhook-secret"),
    ];
    expected.recover = Some(recover_command(&path, KEEPER_CLIENT_ID, false));
    assert!(
        ran.stderr.ends_with(&failure_lines(
            Step::Settings,
            Outcome::WriteFailed,
            expected
        )),
        "{}",
        ran.stderr
    );
    assert_eq!(stored(&db, &format!("{keeper}-client-secret")).await, None);
    assert_eq!(
        stored(&db, &format!("{keeper}-webhook-secret"))
            .await
            .as_deref(),
        Some(KEEPER_WEBHOOK_SECRET)
    );
    assert!(
        !ran.stdout.contains(&format!(
            "GitHub's form creates {} and",
            app_name(SLUG, AppRole::Bee)
        )),
        "{}",
        ran.stdout
    );
    let mut lines = key_lines();
    assert_clean(
        &[&ran.stdout, &ran.stderr],
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );

    // The settings are fixed; the recovery finishes the keeper from its stored entries, asking
    // for no client secret, and the run then creates the bee.
    std::fs::write(&path, &original).expect("the settings are restored");
    github.reply(404, APPS_SLUG_404);
    github.reply(200, keeper_app());
    github.reply(201, CONVERSION_BEE);
    github.reply(200, DEVICE_CODE);
    let recovery = Recovery {
        client_id: KEEPER_CLIENT_ID.to_owned(),
        key: None,
    };
    let ran = recover_with(&path, recovery, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            redirected(&stdout, &dir, &app_name(SLUG, AppRole::Bee)).await;
            wait_for(&stdout, "press Enter once saved").await;
            sender.send(b"\n".to_vec()).expect("stdin is open");
        }
    })
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(!ran.stdout.contains("paste it here"), "{}", ran.stdout);
    assert!(
        ran.stdout.contains(&format!(
            "app-key: done: the key is one of {keeper} (id {KEEPER_ID})'s keys"
        )),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stdout.contains(&format!(
            "permissions: done: {keeper} (id {KEEPER_ID}) has the manifest's permissions and events"
        )),
        "{}",
        ran.stdout
    );
    assert_eq!(conversions(&github), 2);
    assert_role(&path, AppRole::Keeper, KEEPER_ID);
    assert_role(&path, AppRole::Bee, BEE_ID);
    assert_sign_in_kept(&path);
    assert_eq!(stored(&db, &format!("{keeper}-client-secret")).await, None);
    let file = std::fs::read_to_string(&path).expect("readable");
    lines.push(CODE.to_owned());
    assert_clean(
        &[&ran.stdout, &ran.stderr, &file],
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

/// Asserts that the settings at `path` still hold the seeded `apps.sign-in`.
fn assert_sign_in_kept(path: &Path) {
    let config = load(path);
    let app = &config.apps[&AppRole::SignIn];
    assert_eq!(app.slug, SLUG);
    assert_eq!(app.client_id.as_deref(), Some(CLIENT_ID));
}

#[tokio::test]
async fn on_an_https_origin_each_manifest_carries_its_own_webhook_path() {
    let (pages, _ran, _db, _dir, _path) =
        three_by_loopback("installation:\n  public_origin: https://plane.acme.test\n").await;
    for (spec, page) in APP_SPECS.iter().zip(&pages) {
        let segment = mintswarm_config::WEBHOOK_ROLES
            .iter()
            .find(|(role, _)| *role == spec.role)
            .map(|(_, segment)| *segment)
            .expect("a segment per role");
        assert_eq!(
            page.manifest["hook_attributes"],
            serde_json::json!({
                "url": format!("https://plane.acme.test/github/webhook/{segment}"),
                "active": true,
            }),
            "{:?}",
            spec.role
        );
    }
    assert_eq!(pages[0].manifest["name"], app_name(SLUG, SIGN_IN_SPEC.role));
    assert_eq!(pages[1].manifest["name"], app_name(SLUG, KEEPER_SPEC.role));
    assert_eq!(pages[2].manifest["name"], app_name(SLUG, BEE_SPEC.role));
}
