//! `mintswarm-server setup apps webhook [--role R] [--check]`: sets each App's own webhook, its
//! URL and secret, without recreating the App, or with `--check` only reads it back.
//!
//! [`run`] acts on the App `--role` names, or on every role with an `apps` entry, in
//! [`WEBHOOK_ROLES`] order, printing a line for each role it skips because it has none. It goes
//! in this order, every check before any request, so a refusal contacts GitHub not at all:
//!
//! 1. **The settings**: the file loads with the overrides of `serve`. A loopback
//!    `installation.webhook_url` entry is refused there, naming its key.
//! 2. **The roles and their settings**, each a refusal with [`REFUSED`]: a named role without an
//!    `apps` entry, no role left, a sign-in App without `private_key` when `--role sign-in` names
//!    it (else it is skipped with a line naming `apps.sign-in.private_key`), a role without a
//!    webhook URL, naming `installation.webhook_url.<segment>` and the forwarding instructions,
//!    and, for a write only, a role without `webhook_secret`, naming `apps.<role>.webhook_secret`
//!    and `secret set`.
//! 3. **The store reads**: the store of secrets opens from `secret_store` as `secret set` opens
//!    it, and each App's key, and for a write its webhook secret, are read in one transaction
//!    that is rolled back. No migration runs and nothing is written. An entry with no version,
//!    an empty entry, or a key that does not sign an App JWT is refused, naming its settings key.
//! 4. **GitHub**, one call per App, signed with that App's own JWT, `app_id_jwt(apps.<role>.id)`:
//!    - a write sends `PATCH /app/hook/config` with the URL and the stored secret, then prints
//!      that the hook was set and the one manual step: GitHub's API cannot mark a webhook active
//!      (R22), so **Active** is ticked in the App's settings;
//!    - `--check` sends `GET /app/hook/config` and prints whether the hook's URL matches,
//!      differs from or is not set against the role's webhook URL, that GitHub does not report
//!      whether the hook is active, and that its secret is masked. It writes nothing anywhere.
//!
//!    A GitHub failure names the endpoint's template and the status, and the run goes on to the
//!    next App.
//!
//! No line holds a URL, a secret, a key or a JWT: a forwarder's channel URL is a capability, so
//! the lines name the settings keys instead. The exit code is 0 when every App was set, or
//! matched under `--check`, [`FAILED`] for a GitHub failure or a mismatch, and [`REFUSED`] for a
//! refusal before GitHub.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use mintswarm_config::{
    AppSettings, FORWARDING_INSTRUCTIONS, PlaneConfig, WEBHOOK_ROLES, load_plane_config,
};
use mintswarm_core::auth_service::host_pool;
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::plane;
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::{
    KeyStoreEnv, KeyStoreError, SecretBytes, Token, Tools, app_id_jwt, read_hook_config,
    update_hook_config,
};

use crate::serve::chain;

/// The exit code of a refusal before any request to GitHub.
pub const REFUSED: u8 = 2;
/// The exit code of a GitHub failure or, under `--check`, a hook that does not match.
pub const FAILED: u8 = 1;

/// The command's name in its lines.
const COMMAND: &str = "setup apps webhook";

/// What `setup apps webhook` is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The plane's settings file, only read.
    pub config: PathBuf,
    /// The one App role to act on, or `None` for every role with an `apps` entry.
    pub role: Option<AppRole>,
    /// Whether to only read each App's hook and compare it, writing nothing.
    pub check: bool,
}

/// One App the run acts on, once its settings are checked.
struct Target<'a> {
    role: AppRole,
    segment: &'static str,
    app: &'a AppSettings,
    url: &'a str,
    private_key: &'a SecretRef,
    webhook_secret: Option<&'a SecretRef>,
}

/// One App ready for GitHub: its JWT and, for a write, its webhook secret.
struct Ready<'a> {
    target: Target<'a>,
    jwt: Token,
    secret: Option<SecretBytes>,
}

/// Runs `setup apps webhook` for `request`, as the module doc describes, with the settings'
/// overrides read through `lookup` and the store of secrets' key through `tools` in `env`.
pub async fn run<L>(
    request: &Request,
    lookup: L,
    tools: &Tools,
    env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> u8
where
    L: Fn(&str) -> Option<OsString>,
{
    let path = request.config.display().to_string();
    let text = match fs::read_to_string(&request.config) {
        Ok(text) => text,
        Err(error) => return refuse(stderr, &format!("cannot read {path}: {error}")),
    };
    let config = match load_plane_config(&text, &lookup) {
        Ok(config) => config,
        Err(error) => return refuse(stderr, &format!("cannot load {path}: {error}")),
    };
    let targets = match targets(&config, request, stdout) {
        Ok(targets) => targets,
        Err(line) => return refuse(stderr, &line),
    };
    let ready = match read_secrets(&config, targets, request.check, tools, env).await {
        Ok(ready) => ready,
        Err(line) => return refuse(stderr, &line),
    };
    let api = config.github.api.as_str();
    let mut failed = false;
    for app in &ready {
        let ok = match &app.secret {
            Some(secret) => set(api, app, secret, stdout, stderr).await,
            None => check(api, app, stdout, stderr).await,
        };
        failed |= !ok;
    }
    if failed { FAILED } else { 0 }
}

/// The Apps to act on, each checked as step 2 of the module doc says, with a line on `stdout`
/// for each role skipped; the refusal's line otherwise.
fn targets<'a>(
    config: &'a PlaneConfig,
    request: &Request,
    stdout: &mut (dyn Write + Send),
) -> Result<Vec<Target<'a>>, String> {
    let roles: Vec<(AppRole, &'static str)> = match request.role {
        Some(role) => WEBHOOK_ROLES
            .iter()
            .copied()
            .filter(|(known, _)| *known == role)
            .collect(),
        None => WEBHOOK_ROLES.to_vec(),
    };
    let mut targets = Vec::new();
    for (role, segment) in roles {
        let named = request.role.is_some();
        let Some(app) = config.apps.get(&role) else {
            if named {
                return Err(format!(
                    "apps.{role} is not set; add the App's entry to the settings first"
                ));
            }
            say(stdout, &format!("apps.{role} is not set: skipping it"));
            continue;
        };
        let Some(private_key) = &app.private_key else {
            let line = format!(
                "apps.{role}.private_key is not set, so no JWT of {} can be signed",
                app.slug
            );
            if named {
                return Err(format!(
                    "{line}; load its key with secret set and name it there"
                ));
            }
            say(stdout, &format!("{line}: skipping it"));
            continue;
        };
        let Some(url) = config.installation.webhook_url(role) else {
            return Err(format!(
                "installation.webhook_url.{segment} is not set, and the public origin derives \
                 no webhook URL for {}; set it as {FORWARDING_INSTRUCTIONS} says",
                app.slug
            ));
        };
        let webhook_secret = app.webhook_secret.as_ref();
        if !request.check && webhook_secret.is_none() {
            return Err(format!(
                "apps.{role}.webhook_secret is not set; store the App's webhook secret with \
                 secret set and name its entry there"
            ));
        }
        targets.push(Target {
            role,
            segment,
            app,
            url,
            private_key,
            webhook_secret,
        });
    }
    if targets.is_empty() {
        return Err("no App to act on: no role has an apps entry with a private_key".to_owned());
    }
    Ok(targets)
}

/// Opens the store of secrets and reads each target's key, and for a write its webhook secret,
/// in one transaction that is rolled back, and signs each App's JWT; the refusal's line
/// otherwise.
async fn read_secrets<'a>(
    config: &PlaneConfig,
    targets: Vec<Target<'a>>,
    check: bool,
    tools: &Tools,
    env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<Vec<Ready<'a>>, String> {
    let store = PgSecretStore::open(&config.secret_store, tools, env)
        .await
        .map_err(|error| {
            format!(
                "the store of secrets cannot be opened from secret_store.key: {}",
                chain(&error)
            )
        })?;
    let database = plane::database_config(&config.database).map_err(|error| chain(&error))?;
    let pool = host_pool(&database).map_err(|error| chain(&error))?;
    let tx = PgTx::begin(&pool)
        .await
        .map_err(|error| format!("cannot reach the database: {}", chain(&error)))?;
    let now = now();
    let mut ready = Vec::with_capacity(targets.len());
    for target in targets {
        let role = target.role;
        let key_path = format!("apps.{role}.private_key");
        let key = read(&store, &tx, target.private_key, &key_path).await?;
        let jwt = app_id_jwt(target.app.id, &key, now)
            .map_err(|_| format!("{key_path} does not hold a key that signs an App JWT"))?;
        drop(key);
        let secret = match (check, target.webhook_secret) {
            (false, Some(name)) => {
                let key = format!("apps.{role}.webhook_secret");
                Some(read(&store, &tx, name, &key).await?)
            }
            _ => None,
        };
        ready.push(Ready {
            target,
            jwt,
            secret,
        });
    }
    // Only read: rolling back ends the transaction, and a failure to do so writes nothing either.
    let _ = tx.rollback().await;
    Ok(ready)
}

/// The newest version of the entry `name`, which the settings key `key` names, in `tx`; the
/// refusal's line when it has no version, is empty or cannot be read.
async fn read(
    store: &PgSecretStore,
    tx: &PgTx,
    name: &SecretRef,
    key: &str,
) -> Result<SecretBytes, String> {
    match store.read(tx, name).await {
        Ok(Some(entry)) if !entry.value.is_empty() => Ok(entry.value),
        Ok(Some(_)) => Err(format!("{key} names {}, which is empty", name.0)),
        Ok(None) => Err(format!("{key} names {}, which has no version", name.0)),
        Err(error) => Err(format!("{key} names {}: {}", name.0, chain(&error))),
    }
}

/// Sets `app`'s hook to its URL and `secret`, and prints the manual step; whether it was set.
async fn set(
    api: &str,
    app: &Ready<'_>,
    secret: &SecretBytes,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> bool {
    let Target {
        role,
        segment,
        app: settings,
        url,
        ..
    } = &app.target;
    let slug = &settings.slug;
    match update_hook_config(api, &app.jwt, url, secret).await {
        Ok(_) => {
            say(
                stdout,
                &format!(
                    "{slug}: set the webhook from installation.webhook_url.{segment} and \
                     apps.{role}.webhook_secret"
                ),
            );
            say(
                stdout,
                &format!(
                    "{slug}: GitHub's API cannot mark a webhook active, so tick Active under \
                     Webhook in the App's settings on GitHub (General); the App is not recreated"
                ),
            );
            true
        }
        Err(error) => {
            tell(stderr, &format!("{slug}: {error}"));
            false
        }
    }
}

/// Reads `app`'s hook and prints how it compares with its URL; whether it matches.
async fn check(
    api: &str,
    app: &Ready<'_>,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> bool {
    let Target {
        segment,
        app: settings,
        url,
        ..
    } = &app.target;
    let slug = &settings.slug;
    let hook = match read_hook_config(api, &app.jwt).await {
        Ok(hook) => hook,
        Err(error) => {
            tell(stderr, &format!("{slug}: {error}"));
            return false;
        }
    };
    let key = format!("installation.webhook_url.{segment}");
    let (line, matches) = if hook.url.is_empty() {
        (
            format!("{slug}: the webhook URL is not set, unlike {key}"),
            false,
        )
    } else if hook.url == *url {
        (format!("{slug}: the webhook URL matches {key}"), true)
    } else {
        (format!("{slug}: the webhook URL differs from {key}"), false)
    };
    say(stdout, &line);
    say(
        stdout,
        &format!(
            "{slug}: GitHub does not report whether the webhook is active; see Active under \
             Webhook in the App's settings"
        ),
    );
    say(
        stdout,
        &format!(
            "{slug}: GitHub masks the webhook secret, so it is not compared; setup apps webhook \
             sets it again"
        ),
    );
    matches
}

/// The Unix time now.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Writes `line` to `stdout`.
fn say(stdout: &mut (dyn Write + Send), line: &str) {
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Writes `line` as the command's line to `stderr`.
fn tell(stderr: &mut (dyn Write + Send), line: &str) {
    let line = format!("mintswarm-server {COMMAND}: {line}").replace(['\n', '\r'], " ");
    let _ = writeln!(stderr, "{line}");
}

/// Writes `line` as the command's line to `stderr` and gives [`REFUSED`].
fn refuse(stderr: &mut (dyn Write + Send), line: &str) -> u8 {
    tell(stderr, line);
    REFUSED
}
