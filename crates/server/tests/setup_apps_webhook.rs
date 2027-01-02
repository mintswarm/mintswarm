//! `mintswarm-server setup apps webhook` against a Postgres of its own and the fake GitHub: each
//! App's hook set with its own JWT, `installation.webhook_url` and the webhook secret stored for
//! it, `--role` narrowing the run, the refusals before GitHub (an unset or loopback webhook URL,
//! a missing webhook secret, a sign-in App without a key), `--check`'s report and its read-only
//! run, and a GitHub refusal. Every run checks that no key, secret, JWT or configured URL reaches
//! stdout or stderr, and that the store's versions and the settings file's bytes are unchanged.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

mod support;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use mintswarm_config::{SecretStoreSettings, load_plane_config};
use mintswarm_core::auth_service::{host_pool, mint_login_token};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::test_fixtures::fake_github::{FakeApp, FakeGitHub, FakeHook};
use mintswarm_github::{KeyStoreEnv, Tools};
use mintswarm_server::setup_apps_webhook::{FAILED, REFUSED, Request, run};
use serde_json::Value;
use support::{
    ENVOY_APP_ID, ENVOY_CLIENT, ENVOY_SLUG, KEEPER_APP_ID, KEEPER_CLIENT, KEEPER_SLUG,
    assert_no_leak, pem_body, private_key, public_key, temp_dir, windows,
};
use tempfile::TempDir;
use tokio_postgres::NoTls;

/// The store's key: the base64 of 32 bytes.
const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
/// The keeper's and the envoy's forwarder URLs, capabilities no line may show.
const KEEPER_URL: &str = "https://hooks.example.test/smee-keeper-Q7xR2";
const ENVOY_URL: &str = "https://hooks.example.test/smee-envoy-Z9kP4";
/// A URL a hook may hold from before.
const OLD_URL: &str = "https://old.example.test/smee-stale-M3nB8";

fn lookup(name: &str) -> Option<OsString> {
    (name == "MINTSWARM_SECRET_STORE_KEY").then(|| OsString::from(KEY))
}

/// A second throwaway RSA key pair, the envoy's, so each App's JWT is checked against its own
/// key: the private key and its public key, in PEM.
fn envoy_keys() -> &'static (Vec<u8>, Vec<u8>) {
    static KEYS: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    KEYS.get_or_init(|| {
        let dir = temp_dir();
        let private = dir.path().join("envoy.pem");
        let public = dir.path().join("envoy.pub.pem");
        let run = |args: &[&std::ffi::OsStr]| {
            let status = Command::new("openssl")
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("openssl is needed on PATH to generate the test key, and is missing");
            assert!(status.success(), "openssl {args:?} failed");
        };
        run(&[
            "genrsa".as_ref(),
            "-out".as_ref(),
            private.as_os_str(),
            "2048".as_ref(),
        ]);
        run(&[
            "rsa".as_ref(),
            "-pubout".as_ref(),
            "-in".as_ref(),
            private.as_os_str(),
            "-out".as_ref(),
            public.as_os_str(),
        ]);
        (
            std::fs::read(&private).expect("the key is readable"),
            std::fs::read(&public).expect("the public key is readable"),
        )
    })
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

fn store_settings() -> SecretStoreSettings {
    load_plane_config(
        "listen: 127.0.0.1:8080\ndatabase:\n  url: postgres://db/m\n",
        lookup,
    )
    .expect("the settings load")
    .secret_store
}

/// How a test's world differs from the default one.
#[derive(Clone)]
struct Options {
    /// The keeper's and the envoy's `installation.webhook_url` entries, `None` to leave one out.
    keeper_url: Option<&'static str>,
    envoy_url: Option<&'static str>,
    /// Whether `apps.keeper` names its webhook secret.
    keeper_secret: bool,
    /// Whether `apps.sign-in` names its private key.
    envoy_key: bool,
    /// Whether the fake knows the keeper's real public key; otherwise it holds the envoy's, so
    /// the keeper's JWT is refused.
    keeper_registered: bool,
    /// The hooks the fake starts with.
    hooks: Vec<(u64, FakeHook)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            keeper_url: Some(KEEPER_URL),
            envoy_url: Some(ENVOY_URL),
            keeper_secret: true,
            envoy_key: true,
            keeper_registered: true,
            hooks: Vec::new(),
        }
    }
}

/// One test's world: its database with the Apps' entries stored, the fake GitHub and the
/// settings file.
struct World {
    db: TestDatabase,
    fake: FakeGitHub,
    _fake_dir: TempDir,
    _dir: TempDir,
    path: PathBuf,
    keeper_secret: String,
    envoy_secret: String,
}

/// What a run gave.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

impl World {
    async fn new(options: Options) -> Self {
        let db = pg::migrated_database(migrations::embedded())
            .await
            .expect("the embedded tree applies")
            .0;
        let keeper_secret = mint_login_token().expect("a webhook secret");
        let envoy_secret = mint_login_token().expect("a webhook secret");
        let entries = [
            (format!("{KEEPER_SLUG}-private-key"), private_key().to_vec()),
            (
                format!("{KEEPER_SLUG}-webhook-secret"),
                keeper_secret.as_bytes().to_vec(),
            ),
            (format!("{ENVOY_SLUG}-private-key"), envoy_keys().0.clone()),
            (
                format!("{ENVOY_SLUG}-webhook-secret"),
                envoy_secret.as_bytes().to_vec(),
            ),
        ];
        let store = PgSecretStore::open(
            &store_settings(),
            &Tools::default(),
            KeyStoreEnv::from_process(),
        )
        .await
        .expect("the store opens");
        let pool = host_pool(db.config()).expect("a pool");
        let tx = PgTx::begin(&pool).await.expect("a transaction");
        for (name, value) in &entries {
            store
                .write(&tx, &SecretRef(name.clone()), value)
                .await
                .expect("the entry is written");
        }
        tx.commit().await.expect("the entries commit");

        let fake_dir = temp_dir();
        let keeper_public = if options.keeper_registered {
            public_key().to_vec()
        } else {
            envoy_keys().1.clone()
        };
        let mut builder = FakeGitHub::builder(fake_dir.path(), "acme/widgets")
            .app(FakeApp {
                app_id: KEEPER_APP_ID,
                client_id: KEEPER_CLIENT.to_owned(),
                slug: KEEPER_SLUG.to_owned(),
                public_key_pem: Some(keeper_public),
                installation: None,
            })
            .app(FakeApp {
                app_id: ENVOY_APP_ID,
                client_id: ENVOY_CLIENT.to_owned(),
                slug: ENVOY_SLUG.to_owned(),
                public_key_pem: Some(envoy_keys().1.clone()),
                installation: None,
            });
        for (app_id, hook) in options.hooks.clone() {
            builder = builder.hook(app_id, hook);
        }
        let fake = builder.start().expect("the fake starts");

        let dir = TempDir::new().expect("a temporary directory");
        let path = dir.path().join("mintswarm.yaml");
        std::fs::write(&path, settings(&db, &fake, &options)).expect("the settings are written");
        Self {
            db,
            fake,
            _fake_dir: fake_dir,
            _dir: dir,
            path,
            keeper_secret,
            envoy_secret,
        }
    }

    /// Runs the command as `role` and `check` ask, checking that no secret or URL reaches its
    /// output and that neither the store nor the settings file changed.
    async fn run(&self, role: Option<AppRole>, check: bool) -> Ran {
        let versions = self.versions().await;
        let bytes = std::fs::read(&self.path).expect("the settings are readable");
        let request = Request {
            config: self.path.clone(),
            role,
            check,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run(
            &request,
            lookup,
            &Tools::default(),
            KeyStoreEnv::from_process(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        let ran = Ran {
            code,
            stdout: String::from_utf8(stdout).expect("UTF-8"),
            stderr: String::from_utf8(stderr).expect("UTF-8"),
        };
        self.assert_clean(&ran);
        assert_eq!(self.versions().await, versions, "the store changed");
        assert_eq!(
            std::fs::read(&self.path).expect("the settings are readable"),
            bytes,
            "the settings file changed"
        );
        ran
    }

    /// Every entry's name and version in the store, in order.
    async fn versions(&self) -> Vec<(String, String)> {
        let (client, connection) = self
            .db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        client
            .query(
                "SELECT name, version::text FROM mintswarm.secret_versions ORDER BY 1, 2",
                &[],
            )
            .await
            .expect("the versions read")
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
    }

    fn assert_clean(&self, ran: &Ran) {
        let mut needles: Vec<String> = [
            KEEPER_URL,
            ENVOY_URL,
            OLD_URL,
            "example.test",
            &self.keeper_secret,
            &self.envoy_secret,
        ]
        .iter()
        .map(|needle| (*needle).to_owned())
        .collect();
        for pem in [private_key(), envoy_keys().0.as_slice()] {
            needles.extend(windows(&pem_body(pem)).into_iter().step_by(8));
        }
        assert_no_leak("stdout", &ran.stdout, &needles);
        assert_no_leak("stderr", &ran.stderr, &needles);
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.fake.api_requests()
    }
}

/// The settings text for `db`, `fake` and `options`.
fn settings(db: &TestDatabase, fake: &FakeGitHub, options: &Options) -> String {
    let mut text = format!(
        "# the plane's settings\nlisten: 127.0.0.1:8080\ndatabase:\n  url: {}\ngithub:\n  api: {}\n  web: {}\n",
        Value::String(connection_string(db.config())),
        fake.api_base(),
        fake.web_base(),
    );
    let urls: Vec<String> = [("keeper", options.keeper_url), ("envoy", options.envoy_url)]
        .into_iter()
        .filter_map(|(segment, url)| url.map(|url| format!("    {segment}: {url}\n")))
        .collect();
    if !urls.is_empty() {
        text.push_str("installation:\n  webhook_url:\n");
        text.extend(urls);
    }
    text.push_str(&format!(
        "apps:\n  keeper:\n    slug: {KEEPER_SLUG}\n    id: {KEEPER_APP_ID}\n    private_key: {KEEPER_SLUG}-private-key\n"
    ));
    if options.keeper_secret {
        text.push_str(&format!(
            "    webhook_secret: {KEEPER_SLUG}-webhook-secret\n"
        ));
    }
    text.push_str(&format!(
        "  sign-in:\n    slug: {ENVOY_SLUG}\n    id: {ENVOY_APP_ID}\n    client_id: {ENVOY_CLIENT}\n    webhook_secret: {ENVOY_SLUG}-webhook-secret\n"
    ));
    if options.envoy_key {
        text.push_str(&format!("    private_key: {ENVOY_SLUG}-private-key\n"));
    }
    text
}

fn patch() -> (String, String) {
    ("PATCH".to_owned(), "/app/hook/config".to_owned())
}

fn get() -> (String, String) {
    ("GET".to_owned(), "/app/hook/config".to_owned())
}

/// The hook `setup apps webhook` sets: `url` and `secret`, `json` and the TLS check on.
fn set_hook(url: &str, secret: &str) -> FakeHook {
    FakeHook {
        url: url.to_owned(),
        content_type: "json".to_owned(),
        insecure_ssl: "0".to_owned(),
        secret: Some(secret.to_owned()),
    }
}

fn seeded(url: &str) -> FakeHook {
    FakeHook {
        url: url.to_owned(),
        secret: Some("an older secret".to_owned()),
        ..FakeHook::default()
    }
}

#[tokio::test]
async fn sets_each_apps_hook_with_its_own_jwt_url_and_stored_secret() {
    let world = World::new(Options::default()).await;
    let ran = world.run(None, false).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        world.fake.hook(KEEPER_APP_ID),
        Some(set_hook(KEEPER_URL, &world.keeper_secret))
    );
    assert_eq!(
        world.fake.hook(ENVOY_APP_ID),
        Some(set_hook(ENVOY_URL, &world.envoy_secret))
    );
    // Only the two writes: no App is created, no token minted.
    assert_eq!(world.requests(), [patch(), patch()]);
    assert_eq!(world.fake.minted(), 0);
    assert!(
        ran.stdout.contains("apps.bee is not set: skipping it"),
        "{}",
        ran.stdout
    );
    for (slug, segment, role) in [
        (KEEPER_SLUG, "keeper", "keeper"),
        (ENVOY_SLUG, "envoy", "sign-in"),
    ] {
        assert!(
            ran.stdout.contains(&format!(
                "{slug}: set the webhook from installation.webhook_url.{segment} and apps.{role}.webhook_secret"
            )),
            "{}",
            ran.stdout
        );
        assert!(
            ran.stdout.contains(&format!(
                "{slug}: GitHub's API cannot mark a webhook active, so tick Active under Webhook"
            )),
            "{}",
            ran.stdout
        );
    }
    assert!(ran.stderr.is_empty(), "{}", ran.stderr);
}

#[tokio::test]
async fn a_role_narrows_the_run_to_that_app() {
    let world = World::new(Options::default()).await;
    let ran = world.run(Some(AppRole::SignIn), false).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        world.fake.hook(ENVOY_APP_ID),
        Some(set_hook(ENVOY_URL, &world.envoy_secret))
    );
    assert_eq!(world.fake.hook(KEEPER_APP_ID), None);
    assert_eq!(world.requests(), [patch()]);
    assert!(!ran.stdout.contains(KEEPER_SLUG), "{}", ran.stdout);

    // A named role without an apps entry is refused.
    let ran = world.run(Some(AppRole::Bee), false).await;
    assert_eq!(ran.code, REFUSED);
    assert!(ran.stderr.contains("apps.bee is not set"), "{}", ran.stderr);
    assert_eq!(world.requests(), [patch()]);
}

#[tokio::test]
async fn an_unset_webhook_url_is_refused_before_github() {
    for (options, segment) in [
        (
            Options {
                keeper_url: None,
                ..Options::default()
            },
            "keeper",
        ),
        (
            Options {
                envoy_url: None,
                ..Options::default()
            },
            "envoy",
        ),
    ] {
        let world = World::new(options).await;
        for check in [false, true] {
            let ran = world.run(None, check).await;
            assert_eq!(ran.code, REFUSED, "{}", ran.stdout);
            assert!(
                ran.stderr
                    .contains(&format!("installation.webhook_url.{segment} is not set")),
                "{}",
                ran.stderr
            );
            assert!(
                ran.stderr
                    .contains("#forwarding-github-webhooks-to-a-local-plane"),
                "{}",
                ran.stderr
            );
            assert_eq!(world.requests(), []);
        }
        assert_eq!(world.fake.hook(KEEPER_APP_ID), None);
        assert_eq!(world.fake.hook(ENVOY_APP_ID), None);
    }
}

#[tokio::test]
async fn a_loopback_webhook_url_is_refused_before_github() {
    for (options, segment) in [
        (
            Options {
                keeper_url: Some("http://127.0.0.1:8080/github/webhook/keeper"),
                ..Options::default()
            },
            "keeper",
        ),
        (
            Options {
                envoy_url: Some("http://localhost:8080/github/webhook/envoy"),
                ..Options::default()
            },
            "envoy",
        ),
    ] {
        let world = World::new(options).await;
        for check in [false, true] {
            for role in [None, Some(AppRole::Keeper)] {
                let ran = world.run(role, check).await;
                assert_eq!(ran.code, REFUSED, "{}", ran.stdout);
                assert!(
                    ran.stderr
                        .contains(&format!("installation.webhook_url.{segment}")),
                    "{}",
                    ran.stderr
                );
                assert!(ran.stderr.contains("loopback"), "{}", ran.stderr);
                assert_eq!(world.requests(), []);
            }
        }
    }
}

#[tokio::test]
async fn a_role_without_a_webhook_secret_is_refused_before_github() {
    let world = World::new(Options {
        keeper_secret: false,
        ..Options::default()
    })
    .await;
    for role in [None, Some(AppRole::Keeper)] {
        let ran = world.run(role, false).await;
        assert_eq!(ran.code, REFUSED, "{}", ran.stdout);
        assert!(
            ran.stderr.contains("apps.keeper.webhook_secret is not set"),
            "{}",
            ran.stderr
        );
        assert!(ran.stderr.contains("secret set"), "{}", ran.stderr);
        assert_eq!(world.requests(), []);
    }

    // The check sends no secret, so it needs none; the hook set nowhere is reported.
    let ran = world.run(Some(AppRole::Keeper), true).await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(
        ran.stdout.contains(&format!(
            "{KEEPER_SLUG}: the webhook URL is not set, unlike installation.webhook_url.keeper"
        )),
        "{}",
        ran.stdout
    );
    assert_eq!(world.requests(), [get()]);
}

#[tokio::test]
async fn a_sign_in_app_without_a_private_key_is_skipped_or_refused_when_named() {
    let world = World::new(Options {
        envoy_key: false,
        ..Options::default()
    })
    .await;
    let ran = world.run(None, false).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.contains(&format!(
            "apps.sign-in.private_key is not set, so no JWT of {ENVOY_SLUG} can be signed: skipping it"
        )),
        "{}",
        ran.stdout
    );
    assert_eq!(world.requests(), [patch()]);
    assert_eq!(
        world.fake.hook(KEEPER_APP_ID),
        Some(set_hook(KEEPER_URL, &world.keeper_secret))
    );
    assert_eq!(world.fake.hook(ENVOY_APP_ID), None);

    for check in [false, true] {
        let ran = world.run(Some(AppRole::SignIn), check).await;
        assert_eq!(ran.code, REFUSED, "{}", ran.stdout);
        assert!(
            ran.stderr.contains("apps.sign-in.private_key is not set"),
            "{}",
            ran.stderr
        );
        assert_eq!(world.requests(), [patch()]);
    }
}

#[tokio::test]
async fn check_reports_the_url_match_and_the_unreported_active_state() {
    let world = World::new(Options {
        hooks: vec![
            (KEEPER_APP_ID, seeded(KEEPER_URL)),
            (ENVOY_APP_ID, seeded(OLD_URL)),
        ],
        ..Options::default()
    })
    .await;
    let ran = world.run(None, true).await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    for line in [
        format!("{KEEPER_SLUG}: the webhook URL matches installation.webhook_url.keeper"),
        format!("{ENVOY_SLUG}: the webhook URL differs from installation.webhook_url.envoy"),
    ] {
        assert!(ran.stdout.contains(&line), "{}", ran.stdout);
    }
    for slug in [KEEPER_SLUG, ENVOY_SLUG] {
        for line in [
            format!("{slug}: GitHub does not report whether the webhook is active"),
            format!("{slug}: GitHub masks the webhook secret, so it is not compared"),
        ] {
            assert!(ran.stdout.contains(&line), "{}", ran.stdout);
        }
    }
    assert_eq!(world.requests(), [get(), get()]);

    // Every App it reads matching, it exits 0.
    let ran = world.run(Some(AppRole::Keeper), true).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.requests(), [get(), get(), get()]);
}

#[tokio::test]
async fn check_writes_nothing_to_github_the_store_or_the_settings() {
    let hooks = vec![
        (KEEPER_APP_ID, seeded(OLD_URL)),
        (ENVOY_APP_ID, seeded(ENVOY_URL)),
    ];
    let world = World::new(Options {
        hooks: hooks.clone(),
        ..Options::default()
    })
    .await;
    for role in [None, Some(AppRole::Keeper), Some(AppRole::SignIn)] {
        // `run` checks the store's versions and the settings' bytes.
        world.run(role, true).await;
    }
    let requests = world.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(
        requests.iter().all(|request| *request == get()),
        "{requests:?}"
    );
    for (app_id, hook) in hooks {
        assert_eq!(world.fake.hook(app_id), Some(hook));
    }
}

#[tokio::test]
async fn a_github_refusal_fails_the_run_naming_the_endpoint() {
    let world = World::new(Options {
        keeper_registered: false,
        ..Options::default()
    })
    .await;
    let ran = world.run(None, false).await;
    assert_eq!(ran.code, FAILED, "{}", ran.stdout);
    assert!(
        ran.stderr.contains(&format!(
            "{KEEPER_SLUG}: PATCH /app/hook/config: refused with status 401"
        )),
        "{}",
        ran.stderr
    );
    // The run goes on to the next App.
    assert_eq!(world.requests(), [patch(), patch()]);
    assert_eq!(world.fake.hook(KEEPER_APP_ID), None);
    assert_eq!(
        world.fake.hook(ENVOY_APP_ID),
        Some(set_hook(ENVOY_URL, &world.envoy_secret))
    );

    let ran = world.run(Some(AppRole::Keeper), true).await;
    assert_eq!(ran.code, FAILED, "{}", ran.stdout);
    assert!(
        ran.stderr.contains(&format!(
            "{KEEPER_SLUG}: GET /app/hook/config: refused with status 401"
        )),
        "{}",
        ran.stderr
    );
}
