//! `mintswarm-server setup apps` against a Postgres of its own and a scripted GitHub: the
//! sign-in App's loopback page and redirect, a conversion with no webhook secret and the receiver
//! that verifies against the secret generated for it, the pasted address, the manifest's webhook
//! with and without a URL, the Device Flow check, the rerun, a bad state, a stop at the code and
//! at the Device Flow prompt, an unreachable and an unmigrated database; then the sign-in, keeper
//! and bee Apps in one run through the loopback pages and through pasted codes, a rerun that
//! creates only the missing roles, a stop on the keeper's page, a failed settings write on the
//! keeper's round and the webhooks of all three manifests. Every run checks that no code, state
//! or secret reaches stdout, stderr or the settings file.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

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
use mintswarm_github::test_fixtures::app_manifests::{
    CONVERSION, CONVERSION_BEE, CONVERSION_KEEPER, CONVERSION_NO_WEBHOOK_SECRET,
};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::user_token::DEVICE_CODE;
use mintswarm_github::{KeyStoreEnv, Tools};
use mintswarm_server::serve::webhook_secrets;
use mintswarm_server::setup_apps::{
    FAILED, HostEnv, PAGE_FILE, REFUSED, Request as SetupRequest, run,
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
/// The keeper's and the bee's fixtures: their secrets and ids.
const KEEPER_PEM: &str =
    "placeholder pem text for tests, not a private key: fixture-keeper-pem-4d5e";
const KEEPER_CLIENT_SECRET: &str = "fixture-keeper-client-s3cret-6b7c8d9e";
const KEEPER_WEBHOOK_SECRET: &str = "fixture-keeper-webhook-s3cret-1a2b3c";
const KEEPER_ID: u64 = 1_424_243;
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

/// Runs `setup apps` on `config` while `drive` plays the operator and the browser, with stdout
/// and stderr as they are written and stdin's sender.
async fn run_with<F, Fut>(config: &Path, drive: F) -> Ran
where
    F: FnOnce(Shared, Shared, mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: Future<Output = ()>,
{
    run_stopped_with(config, std::future::pending(), drive).await
}

/// [`run_with`], with the run stopped when `stop` resolves, as a signal stops the binary's.
async fn run_stopped_with<F, Fut>(config: &Path, stop: impl Future<Output = ()>, drive: F) -> Ran
where
    F: FnOnce(Shared, Shared, mpsc::Sender<Vec<u8>>) -> Fut,
    Fut: Future<Output = ()>,
{
    let (sender, stdin) = fed();
    let (stdout, stderr) = (Shared::default(), Shared::default());
    let request = SetupRequest {
        config: config.to_path_buf(),
        base_name: SLUG.to_owned(),
        owner: None,
        page_listen: "127.0.0.1:0".parse().expect("an address"),
    };
    let tools = Tools::default();
    let host = HostEnv {
        lookup,
        tools: &tools,
        env: KeyStoreEnv::from_process(),
    };
    let (mut out, mut err) = (stdout.clone(), stderr.clone());
    let command = run(&request, host, stdin, &mut out, &mut err, stop);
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
    assert!(ran.stderr.contains("stopped by a signal"), "{}", ran.stderr);
    assert!(!page_file.exists(), "the page file is removed");
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn a_stop_at_the_device_flow_prompt_says_to_run_setup_apps_again() {
    let db = migrated().await;
    let github = Responder::start().await;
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
    assert!(ran.stderr.contains("no App was created"), "{}", ran.stderr);
    assert!(!ran.stdout.contains("open http://"), "{}", ran.stdout);
    assert!(!dir.path().join(PAGE_FILE).exists());
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn an_unmigrated_database_is_migrated_before_the_page() {
    let db = pg::database().await.expect("a database");
    let github = Responder::start().await;
    github.reply(201, CONVERSION);
    github.reply(200, DEVICE_CODE);
    let (dir, path) = settings(&connection_string(db.config()), &github.base, OTHERS_SET);
    let ran = run_with(&path, |stdout, _, sender| {
        let dir = dir.path().to_path_buf();
        async move {
            let text = wait_for(&stdout, "open http://").await;
            let applied = text
                .lines()
                .find_map(|line| line.strip_prefix("applied "))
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

/// Waits for the page of the App `name`, gives the page file's text and the page as served, and
/// checks that the page names that App.
async fn page_of(stdout: &Shared, dir: &Path, name: &str) -> (String, Page) {
    let heading = format!("to create {name} on GitHub, open http://");
    let text = wait_for(stdout, &heading).await;
    let line = text
        .lines()
        .find(|line| line.starts_with(&heading))
        .expect("the page line");
    let file = std::fs::read_to_string(dir.join(PAGE_FILE)).expect("the page file");
    let page = fetch_page(&page_url(line)).await;
    assert_eq!(page.manifest["name"], name);
    (file, page)
}

/// Answers the page of the App `name` by its loopback redirect, giving the page.
async fn redirected(stdout: &Shared, dir: &Path, name: &str) -> Page {
    let (_, page) = page_of(stdout, dir, name).await;
    assert_eq!(redirect(page.port, CODE, &page.state).await, StatusCode::OK);
    page
}

/// A GitHub that answers the three conversions, then a device code.
async fn three_conversions() -> Responder {
    let github = Responder::start().await;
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

/// Asserts that the settings at `path` hold `apps.keeper` and `apps.bee` with only their
/// references and ids, and no client id or client secret.
fn assert_keeper_and_bee(path: &Path) {
    let config = load(path);
    for (role, id) in [(AppRole::Keeper, KEEPER_ID), (AppRole::Bee, BEE_ID)] {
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
        !ran.stdout.contains(&format!("to create {SLUG} on GitHub")),
        "{}",
        ran.stdout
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
    assert!(
        ran.stderr.contains(
            "stopped by a signal; the page file is removed; this run wrote apps.sign-in; run \
             setup apps again to create the rest"
        ),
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

#[tokio::test]
async fn a_failed_settings_write_on_the_keepers_round_prints_its_block_and_stops() {
    let db = migrated().await;
    let github = Responder::start().await;
    github.reply(201, CONVERSION_KEEPER);
    let extra =
        format!("apps: {{ sign-in: {{ slug: {SLUG}, id: 1424242, client_id: {CLIENT_ID} }} }}\n");
    let (dir, path) = settings(&connection_string(db.config()), &github.base, &extra);
    let before = std::fs::read_to_string(&path).expect("readable");
    let seen = Arc::new(Mutex::new(String::new()));
    let kept = Arc::clone(&seen);
    let ran = run_with(&path, |stdout, _, _sender| {
        let dir = dir.path().to_path_buf();
        async move {
            let page = redirected(&stdout, &dir, &app_name(SLUG, AppRole::Keeper)).await;
            *kept.lock().expect("not poisoned") = page.state;
        }
    })
    .await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert_eq!(conversions(&github), 1);
    assert!(
        ran.stderr.contains(&format!(
            "add this under apps: in {} by hand",
            path.display()
        )),
        "{}",
        ran.stderr
    );
    assert!(
        ran.stderr
            .contains("add it before running setup apps again for apps.bee"),
        "{}",
        ran.stderr
    );
    let keeper = app_name(SLUG, AppRole::Keeper);
    assert!(ran.stdout.contains("  keeper:\n"), "{}", ran.stdout);
    assert!(
        ran.stdout
            .contains(&format!("private_key: {keeper}-private-key")),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stdout
            .contains(&format!("webhook_secret: {keeper}-webhook-secret")),
        "{}",
        ran.stdout
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("readable"),
        before,
        "the settings are unchanged"
    );
    assert_eq!(
        stored(&db, &format!("{keeper}-private-key"))
            .await
            .as_deref(),
        Some(KEEPER_PEM)
    );
    assert!(
        !ran.stdout
            .contains(&format!("to create {} on", app_name(SLUG, AppRole::Bee))),
        "{}",
        ran.stdout
    );
    assert!(
        !github
            .requests()
            .iter()
            .any(|request| request.path == "/login/device/code")
    );
    let state = seen.lock().expect("not poisoned").clone();
    assert_clean(&[&ran.stdout, &ran.stderr, &before], &[&state]);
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
