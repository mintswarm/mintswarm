//! `mintswarm-server setup apps`: creates the installation's sign-in, keeper and bee Apps through
//! GitHub's manifest flow, stores their secrets in the SecretStore, writes only their references
//! into the plane's settings, and walks the operator through the sign-in App's settings a
//! manifest cannot hold.
//!
//! The roles are taken in [`APP_SPECS`] order, sign-in, keeper, bee, and only those without an
//! `apps` entry are created: a rerun creates the roles a stopped run left, and with none left it
//! only checks Device Flow. [`run`] goes in this order:
//!
//! 1. **Checks before anything is made**, each a refusal with [`REFUSED`]: it loads the settings,
//!    refuses `apps.sign-in` without its `client_id`, and names each role whose `apps` entry is
//!    set. With every role set it skips to the walk-through. Otherwise it checks each missing
//!    App's name, [`app_name`] of the base name, opens the SecretStore, applies the embedded
//!    migrations as `migrate` does, writes a probe version of every missing role's entries in one
//!    transaction that it rolls back, and binds the page listener.
//! 2. **One round per missing role**, each written before the next starts, on the same page
//!    listener address:
//!    1. **the manifest**, from the role's spec, redirecting to the page listener's `/callback`,
//!       with `public_origin` and the HTTP edge's callback path as the sign-in App's callback URL.
//!       Without the role's webhook URL it has no `hook_attributes`, and the command prints
//!       `installation.webhook_url`'s warning once;
//!    2. **the page**, which posts the manifest to GitHub with a fresh random state, served at
//!       `GET /` and written to [`PAGE_FILE`], mode 0600, beside the settings file, removed when
//!       the code phase ends and on every exit, a stop by [`run`]'s `stop` (SIGINT or SIGTERM in
//!       the binary) among them;
//!    3. **the code**, from `GET /callback` with exactly one `code` and the `state`, on a loopback
//!       Host, or pasted at the prompt as the redirect address or the bare code: the first valid
//!       one wins, the listener is shut down, and the code is converted once with
//!       [`convert_manifest`];
//!    4. **the writes**: the private key and the webhook secret, a random one when GitHub sent
//!       none, with the sign-in App's client secret, in one transaction, retried
//!       [`WRITE_RETRIES`] times a second apart and then on each Enter, the values kept in memory
//!       meanwhile; the keeper's and the bee's client secrets are dropped, never stored or shown.
//!       Then an `apps.<role>` block of the slug, the id, the sign-in App's client id and the
//!       references, inserted into the settings text with every other line kept. A failed
//!       settings write stops the run, printing the block to add by hand before a rerun.
//! 3. **The walk-through**: the steps that turn on expiring user tokens and Device Flow on the
//!    sign-in App's settings page, then a device-code request on each Enter until one succeeds.
//!
//! Stdin is read by one thread for the whole command, whose lines every phase takes from one
//! channel. The code, the state, the pasted lines and the secrets are never written to stdout,
//! stderr or an error: a refused line is reported only as "not a redirect address or code" or
//! "state does not match". Exit codes are [`REFUSED`] before anything is created and [`FAILED`]
//! after. A stop's line gives the advice that end of input gives in the same phase: after a
//! conversion, to delete that App when its secrets are not stored; once an `apps` block is
//! written, which ones are and to run the command again to create the rest; and once every
//! block is written, to run the command again to finish Device Flow.

use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::future::{Future, IntoFuture};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Html;
use axum::routing::get;
use mintswarm_config::{
    APP_SPECS, AppSpec, PlaneConfig, app_name, load_plane_config, manifest, parse_yaml,
};
use mintswarm_core::auth_service::web::CALLBACK_PATH;
use mintswarm_core::auth_service::{Pool, host_pool, mint_login_token};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore, SecretStoreError};
use mintswarm_core::{plane, plane_source};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::{
    KeyStoreEnv, KeyStoreError, ManifestCode, SecretBytes, Tools, UserTokenClient, UserTokenError,
    convert_manifest, valid_slug,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use crate::serve::chain;
use crate::setup::{flow_scalar, is_content, lines, replace};

/// The exit code of a refusal before anything is created.
pub const REFUSED: u8 = 2;
/// The exit code of a failure once the App may exist.
pub const FAILED: u8 = 1;

/// The page file's name, in the settings file's directory.
pub const PAGE_FILE: &str = "setup-apps-page.html";

/// The page listener's address by default.
pub const DEFAULT_PAGE_LISTEN: &str = "127.0.0.1:8765";

/// How many times a failed store write is retried before the command waits for Enter.
pub const WRITE_RETRIES: usize = 3;

/// How long the command waits between two store writes.
const WRITE_WAIT: Duration = Duration::from_secs(1);

/// How long the page listener is given to stop once the code is in.
const LISTENER_STOP: Duration = Duration::from_secs(2);

/// The command's name in its lines.
const COMMAND: &str = "setup apps";

/// The value of the probe versions, which are never committed.
const PROBE: &[u8] = b"setup apps probe";

/// What `setup apps` is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The plane's settings file, read and, once the App is stored, rewritten.
    pub config: PathBuf,
    /// The installation's base name, such as `mintswarm-acme`, which the App names come from.
    pub base_name: String,
    /// The organisation that owns the App, or `None` for the signed-in person.
    pub owner: Option<String>,
    /// Where the page listener listens.
    pub page_listen: SocketAddr,
}

/// What the host gives the command: the environment's overrides of the settings, the key-store
/// tools and the key-store environment the SecretStore's key is read with.
pub struct HostEnv<'a, L> {
    /// Reads an environment variable.
    pub lookup: L,
    /// The key-store tools.
    pub tools: &'a Tools,
    /// The key-store environment.
    pub env: Result<KeyStoreEnv, KeyStoreError>,
}

/// One item from stdin.
enum Input {
    Line(String),
    End,
}

/// The lines of stdin, read by one thread for the whole command.
pub(crate) struct Lines {
    queue: mpsc::UnboundedReceiver<Input>,
    ended: bool,
}

impl Lines {
    /// Starts the thread that reads `stdin` line by line.
    fn read(stdin: impl Read + Send + 'static) -> Self {
        let (sender, queue) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdin).lines() {
                let Ok(line) = line else {
                    break;
                };
                if sender.send(Input::Line(line)).is_err() {
                    return;
                }
            }
            let _ = sender.send(Input::End);
        });
        Self {
            queue,
            ended: false,
        }
    }

    /// The next line, or `None` at end of input.
    async fn next(&mut self) -> Option<String> {
        if self.ended {
            return None;
        }
        match self.queue.recv().await {
            Some(Input::Line(line)) => Some(line),
            Some(Input::End) | None => {
                self.ended = true;
                None
            }
        }
    }
}

/// Runs `setup apps` for `request`, as the module doc describes, with stdin read from `stdin`,
/// until it ends or `stop` resolves. A stop drops the run, the page file with it, and exits with
/// [`REFUSED`] before anything is created and [`FAILED`] after, the rerun's Device Flow
/// walk-through included, its line from the [`Phase`] the run reached.
pub async fn run<L>(
    request: &Request,
    host: HostEnv<'_, L>,
    stdin: impl Read + Send + 'static,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
    stop: impl Future<Output = ()>,
) -> u8
where
    L: Fn(&str) -> Option<OsString>,
{
    let phase = Mutex::new(Phase::Checks);
    let ended = {
        let steps = steps(request, host, stdin, stdout, &mut *stderr, &phase);
        tokio::select! {
            code = steps => Some(code),
            () = stop => None,
        }
    };
    match ended {
        Some(code) => code,
        None => {
            let phase = phase.into_inner().unwrap_or_else(PoisonError::into_inner);
            let (line, code) = stopped(&phase);
            refuse(stderr, &line, code)
        }
    }
}

/// How far a run of [`run`] has gone, which a stop's line is chosen from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// The checks before anything is made.
    Checks,
    /// A page file is written and its code is not converted yet: the text is [`rest`] of the
    /// blocks written so far.
    Shown(String),
    /// GitHub may hold an App, or a block is written: the advice the end-of-input exit of the
    /// phase gives.
    Created(String),
}

/// Sets `phase` to `next`.
fn reach(phase: &Mutex<Phase>, next: Phase) {
    *phase.lock().unwrap_or_else(PoisonError::into_inner) = next;
}

/// The line and exit code of a stop in `phase`.
fn stopped(phase: &Phase) -> (String, u8) {
    match phase {
        Phase::Checks => (
            "stopped by a signal; no App was created".to_owned(),
            REFUSED,
        ),
        Phase::Shown(rest) => (
            format!("stopped by a signal; the page file is removed{rest}"),
            FAILED,
        ),
        Phase::Created(advice) => (format!("stopped by a signal: {advice}"), FAILED),
    }
}

/// The advice once the conversion is made and the secrets are not stored.
fn unstored(delete: &str) -> String {
    format!("the secrets were not stored and cannot be recovered; {delete}")
}

/// The advice once every `apps` block is written and Device Flow is not confirmed on `slug`.
fn unconfirmed(slug: &str) -> String {
    format!("{slug} is stored, but Device Flow is unconfirmed; run setup apps again to finish")
}

/// The `apps` keys of `roles`, such as `apps.sign-in and apps.keeper`.
fn keys_of(roles: &[AppRole]) -> String {
    let keys: Vec<String> = roles.iter().map(|role| format!("apps.{role}")).collect();
    match keys.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, others)) => format!("{} and {last}", others.join(", ")),
    }
}

/// Which `apps` entries this run has written, or that it has written none.
fn so_far(written: &[AppRole]) -> String {
    if written.is_empty() {
        "this run wrote no apps entry".to_owned()
    } else {
        format!("this run wrote {}", keys_of(written))
    }
}

/// What a stop or end of input adds once this run has written a block: which, and to run the
/// command again to create the rest. Empty while none is written.
fn rest(written: &[AppRole]) -> String {
    if written.is_empty() {
        String::new()
    } else {
        format!(
            "; {}; run setup apps again to create the rest",
            so_far(written)
        )
    }
}

/// The sign-in App `config` names with its client id, as the walk-through needs it.
fn set_sign_in(config: &PlaneConfig) -> Option<Created> {
    let app = config.apps.get(&AppRole::SignIn)?;
    Some(Created {
        slug: app.slug.clone(),
        client_id: app.client_id.clone()?,
    })
}

/// The steps of [`run`], which keep `phase` as they go.
async fn steps<L>(
    request: &Request,
    host: HostEnv<'_, L>,
    stdin: impl Read + Send + 'static,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
    phase: &Mutex<Phase>,
) -> u8
where
    L: Fn(&str) -> Option<OsString>,
{
    let path = request.config.display().to_string();
    let text = match fs::read_to_string(&request.config) {
        Ok(text) => text,
        Err(error) => return refuse(stderr, &format!("cannot read {path}: {error}"), REFUSED),
    };
    let config = match load_plane_config(&text, &host.lookup) {
        Ok(config) => config,
        Err(error) => return refuse(stderr, &format!("cannot load {path}: {error}"), REFUSED),
    };
    if let Some(owner) = &request.owner
        && !valid_slug(owner)
    {
        return refuse(stderr, "--owner is not an account name", REFUSED);
    }
    let mut lines = Lines::read(stdin);
    if config
        .apps
        .get(&AppRole::SignIn)
        .is_some_and(|app| app.client_id.is_none())
    {
        return refuse(
            stderr,
            "apps.sign-in is set without a client_id; give it the App's client id, or remove \
             apps.sign-in to create a new App",
            REFUSED,
        );
    }
    let mut rounds = Vec::new();
    for spec in &APP_SPECS {
        if config.apps.contains_key(&spec.role) {
            say(
                stdout,
                &format!("apps.{} is set: creating nothing for it", spec.role),
            );
        } else {
            rounds.push(Round {
                spec,
                name: app_name(&request.base_name, spec.role),
            });
        }
    }
    if rounds.is_empty()
        && let Some(app) = set_sign_in(&config)
    {
        say(stdout, &format!("checking Device Flow on {}", app.slug));
        reach(phase, Phase::Created(unconfirmed(&app.slug)));
        return walk_through(
            &config,
            &app,
            request.owner.as_deref(),
            &mut lines,
            stdout,
            stderr,
        )
        .await;
    }
    for round in &rounds {
        if !valid_slug(&round.name) {
            return refuse(
                stderr,
                &format!(
                    "the App name {} is not made of letters, digits and -",
                    round.name
                ),
                REFUSED,
            );
        }
    }
    let Some(prepared) = prepare(request, &config, &rounds, host, stdout, stderr).await else {
        return REFUSED;
    };
    create(
        request, &config, &text, &rounds, prepared, &mut lines, stdout, stderr, phase,
    )
    .await
}

/// One App `setup apps` creates: its role's spec and its name.
struct Round<'a> {
    spec: &'a AppSpec,
    name: String,
}

/// What the checks give the creation: the store, its database and the bound page listener.
struct Prepared {
    store: PgSecretStore,
    database: plane::Config,
    listener: TcpListener,
}

/// The checks of step 1 after the settings: the store, the migrations, the probe write of every
/// round's entries and the page listener. `None` after a refusal, which it reports.
async fn prepare<L>(
    request: &Request,
    config: &PlaneConfig,
    rounds: &[Round<'_>],
    host: HostEnv<'_, L>,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Option<Prepared> {
    const NONE: &str = "no App was created";
    let fail = |stderr: &mut (dyn Write + Send), what: String| {
        refuse(stderr, &format!("{what}; {NONE}"), REFUSED);
        None
    };
    let store = match PgSecretStore::open(&config.secret_store, host.tools, host.env).await {
        Ok(store) => store,
        Err(error) => {
            return fail(
                stderr,
                format!(
                    "the SecretStore cannot be opened from secret_store.key: {}",
                    chain(&error)
                ),
            );
        }
    };
    let database = match plane::database_config(&config.database) {
        Ok(database) => database,
        Err(error) => return fail(stderr, chain(&error)),
    };
    let floors = match plane_source::code_floors(config, false) {
        Ok(floors) => floors.with_gate(crate::build_commit()),
        Err(error) => {
            return fail(
                stderr,
                format!(
                    "cannot build the plane source repository's reader: {}",
                    chain(&error)
                ),
            );
        }
    };
    match plane::migrate(&database, &floors).await {
        Ok(outcome) => say(
            stdout,
            &format!("applied {} migration(s)", outcome.applied.len()),
        ),
        Err(error) => {
            return fail(
                stderr,
                format!("cannot apply the migrations: {}", chain(&error)),
            );
        }
    }
    let pool = match host_pool(&database) {
        Ok(pool) => pool,
        Err(error) => return fail(stderr, chain(&error)),
    };
    let entries: Vec<Entries> = rounds
        .iter()
        .map(|round| Entries::of(&round.name, round.spec.role))
        .collect();
    let probed = match PgTx::begin(&pool).await {
        Ok(tx) => probe(tx, &store, &entries).await,
        Err(error) => Err(error.into()),
    };
    if let Err(error) = probed {
        return fail(
            stderr,
            format!("the SecretStore cannot be written: {}", chain(&*error)),
        );
    }
    let listener = match TcpListener::bind(request.page_listen).await {
        Ok(listener) => listener,
        Err(error) => {
            return fail(
                stderr,
                format!("cannot listen on {}: {error}", request.page_listen),
            );
        }
    };
    Some(Prepared {
        store,
        database,
        listener,
    })
}

/// The SecretStore entries of the App `slug` that plays `role`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entries {
    /// `<slug>-private-key`.
    pub private_key: SecretRef,
    /// `<slug>-client-secret`, for the sign-in App alone: the keeper and the bee use none.
    pub client_secret: Option<SecretRef>,
    /// `<slug>-webhook-secret`.
    pub webhook_secret: SecretRef,
}

impl Entries {
    /// The entries of the App `slug` that plays `role`.
    pub fn of(slug: &str, role: AppRole) -> Self {
        Self {
            private_key: SecretRef(format!("{slug}-private-key")),
            client_secret: (role == AppRole::SignIn)
                .then(|| SecretRef(format!("{slug}-client-secret"))),
            webhook_secret: SecretRef(format!("{slug}-webhook-secret")),
        }
    }

    fn all(&self) -> Vec<&SecretRef> {
        let mut all = vec![&self.private_key];
        all.extend(&self.client_secret);
        all.push(&self.webhook_secret);
        all
    }
}

/// Writes a probe version of each of `entries` in `tx` and rolls it back.
async fn probe(
    tx: PgTx,
    store: &PgSecretStore,
    entries: &[Entries],
) -> Result<(), Box<dyn Error + Send + Sync>> {
    for entry in entries.iter().flat_map(Entries::all) {
        store.write(&tx, entry, PROBE).await?;
    }
    tx.rollback().await?;
    Ok(())
}

/// The sign-in App, as the walk-through needs it.
struct Created {
    slug: String,
    client_id: String,
}

/// What every round shares.
struct Shared<'a> {
    request: &'a Request,
    config: &'a PlaneConfig,
    store: &'a PgSecretStore,
    pool: Option<Pool>,
    /// The address the first bind gave, where every round's page listener listens.
    bound: SocketAddr,
}

/// Step 2 for each of `rounds`, then step 3, once the checks have passed.
#[allow(
    clippy::too_many_arguments,
    reason = "one call site, which passes each phase's inputs"
)]
async fn create(
    request: &Request,
    config: &PlaneConfig,
    text: &str,
    rounds: &[Round<'_>],
    prepared: Prepared,
    lines: &mut Lines,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
    phase: &Mutex<Phase>,
) -> u8 {
    let Prepared {
        store,
        database,
        listener,
    } = prepared;
    if rounds
        .iter()
        .any(|round| config.installation.webhook_url(round.spec.role).is_none())
        && let Some(warning) = config.installation.webhook_warning()
    {
        tell(stderr, &warning);
    }
    let pool = match host_pool(&database) {
        Ok(pool) => Some(pool),
        Err(error) => {
            tell(stderr, &chain(&error));
            None
        }
    };
    let shared = Shared {
        request,
        config,
        store: &store,
        pool,
        bound: listener.local_addr().unwrap_or(request.page_listen),
    };
    let mut text = text.to_owned();
    let mut written = Vec::new();
    let mut sign_in = set_sign_in(config);
    let mut listener = Some(listener);
    for (index, round) in rounds.iter().enumerate() {
        let listener = match listener.take() {
            Some(listener) => listener,
            None => match TcpListener::bind(shared.bound).await {
                Ok(listener) => listener,
                Err(error) => {
                    return refuse(
                        stderr,
                        &format!(
                            "cannot listen on {} again: {error}{}",
                            shared.bound,
                            rest(&written)
                        ),
                        FAILED,
                    );
                }
            },
        };
        let block = match one_round(
            &shared, round, listener, &written, lines, stdout, stderr, phase,
        )
        .await
        {
            Ok(block) => block,
            Err(code) => return code,
        };
        let edited = insert_app(&text, &block)
            .map_err(|error| error.to_string())
            .and_then(|edited| {
                replace(&request.config, &edited)
                    .map(|()| edited)
                    .map_err(|error| format!("cannot write: {error}"))
            });
        text = match edited {
            Ok(edited) => edited,
            Err(error) => {
                let remaining: Vec<AppRole> = rounds[index + 1..]
                    .iter()
                    .map(|round| round.spec.role)
                    .collect();
                return failed_write(
                    stdout,
                    stderr,
                    &error,
                    &request.config,
                    &block,
                    &written,
                    &remaining,
                );
            }
        };
        say(
            stdout,
            &format!("wrote apps.{} to {}", block.role, request.config.display()),
        );
        written.push(block.role);
        if let Some(client_id) = &block.client_id {
            sign_in = Some(Created {
                slug: block.slug.clone(),
                client_id: client_id.clone(),
            });
        }
        reach(
            phase,
            Phase::Created(format!(
                "{}; run setup apps again to create the rest",
                so_far(&written)
            )),
        );
    }
    let Some(app) = sign_in else {
        return refuse(
            stderr,
            "apps.sign-in holds no client_id, so Device Flow cannot be checked",
            FAILED,
        );
    };
    reach(phase, Phase::Created(unconfirmed(&app.slug)));
    walk_through(
        config,
        &app,
        request.owner.as_deref(),
        lines,
        stdout,
        stderr,
    )
    .await
}

/// The manifest, page, code and store writes of `round`, on `listener`, with `written` the
/// blocks this run wrote before it: the `apps` block to insert, or the exit code once the round
/// has stopped, which it reports.
#[allow(
    clippy::too_many_arguments,
    reason = "one call site, which passes each phase's inputs"
)]
async fn one_round(
    shared: &Shared<'_>,
    round: &Round<'_>,
    listener: TcpListener,
    written: &[AppRole],
    lines: &mut Lines,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
    phase: &Mutex<Phase>,
) -> Result<AppBlock, u8> {
    let Shared {
        request,
        config,
        store,
        ref pool,
        bound,
    } = *shared;
    let (spec, name) = (round.spec, round.name.as_str());
    let web = config.github.web.trim_end_matches('/');
    let owner = request.owner.as_deref();
    let rest = rest(written);
    let nothing = if written.is_empty() {
        "; no App was created".to_owned()
    } else {
        rest.clone()
    };
    let port = bound.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let callback = format!("{}{CALLBACK_PATH}", config.installation.public_origin);
    let manifest = manifest(
        spec,
        &request.base_name,
        &config.installation,
        &redirect,
        &callback,
    );
    let code = if written.is_empty() { REFUSED } else { FAILED };
    let Ok(state) = mint_login_token() else {
        return Err(refuse(
            stderr,
            &format!("no random state could be made{nothing}"),
            code,
        ));
    };
    let action = match owner {
        Some(owner) => format!("{web}/organizations/{owner}/settings/apps/new?state={state}"),
        None => format!("{web}/settings/apps/new?state={state}"),
    };
    let page = page_html(name, &action, &manifest.to_string());
    let directory = match request.config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let page_file = match PageFile::write(&directory.join(PAGE_FILE), &page) {
        Ok(file) => file,
        Err(error) => {
            return Err(refuse(
                stderr,
                &format!("cannot write the page file: {error}{nothing}"),
                code,
            ));
        }
    };
    reach(phase, Phase::Shown(rest.clone()));
    let page_address = if bound.ip().is_unspecified() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    } else {
        bound
    };
    say(
        stdout,
        &format!(
            "to create {name} on GitHub, open http://{page_address}/ in a browser on this host"
        ),
    );
    say(
        stdout,
        &format!(
            "from another machine, open {} there, with `ssh -L {port}:127.0.0.1:{port} <this host>` for GitHub's redirect",
            page_file.0.display()
        ),
    );
    say(
        stdout,
        "when GitHub's redirect cannot load, paste its address here, or the code it carries:",
    );
    let code = code_phase(listener, state, port, page, lines, stderr).await;
    drop(page_file);
    let Some(code) = code else {
        return Err(refuse(
            stderr,
            &format!("the page listener stopped; no code was received{rest}"),
            FAILED,
        ));
    };
    let delete = |slug: &str| {
        format!(
            "delete the App at {} before running setup apps again",
            settings_url(web, owner, slug)
        )
    };
    reach(
        phase,
        Phase::Created(format!("if GitHub created {name}, {}{rest}", delete(name))),
    );
    let converted = match convert_manifest(&config.github.api, &code).await {
        Ok(converted) => converted,
        Err(error) => {
            return Err(refuse(
                stderr,
                &format!(
                    "the conversion failed: {error}; if GitHub created {name}, {}{rest}",
                    delete(name)
                ),
                FAILED,
            ));
        }
    };
    drop(code);
    reach(
        phase,
        Phase::Created(format!("{}{rest}", unstored(&delete(&converted.slug)))),
    );
    let webhook_secret = match converted.webhook_secret.clone() {
        Some(secret) => secret,
        None => match mint_login_token() {
            Ok(secret) => SecretBytes::new(secret.into_bytes()),
            Err(_) => {
                return Err(refuse(
                    stderr,
                    &format!(
                        "no webhook secret could be made, so nothing was stored; {}{rest}",
                        delete(&converted.slug)
                    ),
                    FAILED,
                ));
            }
        },
    };
    let entries = Entries::of(&converted.slug, spec.role);
    let mut values = vec![(&entries.private_key, &converted.pem)];
    // The keeper's and the bee's client secrets are dropped with `converted`, never stored.
    if let Some(client_secret) = &entries.client_secret {
        values.push((client_secret, &converted.client_secret));
    }
    values.push((&entries.webhook_secret, &webhook_secret));
    let values = values.as_slice();
    let stored = write_with_retries(
        move || async move {
            let Some(pool) = pool else {
                return Err(WriteError::NoPool);
            };
            let tx = PgTx::begin(pool).await.map_err(SecretStoreError::Tx)?;
            write_secrets(tx, store, values).await?;
            Ok(())
        },
        lines,
        stderr,
        WRITE_WAIT,
    )
    .await;
    if !stored {
        return Err(refuse(
            stderr,
            &format!("end of input: {}{rest}", unstored(&delete(&converted.slug))),
            FAILED,
        ));
    }
    let names: Vec<&str> = entries.all().iter().map(|entry| entry.0.as_str()).collect();
    say(stdout, &format!("stored {}", names.join(", ")));
    Ok(AppBlock {
        role: spec.role,
        slug: converted.slug.clone(),
        id: converted.id,
        client_id: (spec.role == AppRole::SignIn).then(|| converted.client_id.clone()),
        entries,
    })
}

/// Reports a settings write of `block` that failed with `error`, in `path`, after this run wrote
/// `written`, with `remaining` still to create: the error and the block on stdout to add by
/// hand before a rerun, which would otherwise create `block`'s App again. Gives [`FAILED`].
fn failed_write(
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
    error: &str,
    path: &Path,
    block: &AppBlock,
    written: &[AppRole],
    remaining: &[AppRole],
) -> u8 {
    let rerun = if remaining.is_empty() {
        "running setup apps again".to_owned()
    } else {
        format!("running setup apps again for {}", keys_of(remaining))
    };
    tell(
        stderr,
        &format!(
            "{error}; add this under apps: in {} by hand; {}; add it before {rerun}, or the rerun \
             creates {} again",
            path.display(),
            so_far(written),
            block.slug
        ),
    );
    let _ = stdout.write_all(block.yaml("  ").as_bytes());
    let _ = stdout.flush();
    FAILED
}

/// The page file, removed when dropped.
struct PageFile(PathBuf);

impl PageFile {
    /// Writes `page` to a new file at `path`, mode 0600, in place of any file there.
    fn write(path: &Path, page: &str) -> io::Result<Self> {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let guard = Self(path.to_path_buf());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(page.as_bytes())?;
        Ok(guard)
    }
}

impl Drop for PageFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The page that posts `manifest` to `action`, for the App `name`, every value HTML-escaped.
fn page_html(name: &str, action: &str, manifest: &str) -> String {
    let (name, action, manifest) = (escape(name), escape(action), escape(manifest));
    format!(
        "<!doctype html>\n<meta charset=\"utf-8\">\n<title>Create the {name} GitHub App</title>\n\
         <form id=\"f\" method=\"post\" action=\"{action}\">\n\
         <input type=\"hidden\" name=\"manifest\" value=\"{manifest}\">\n\
         <p>Sending the manifest to GitHub. If nothing happens, press the button.</p>\n\
         <button type=\"submit\">Create {name} on GitHub</button>\n</form>\n\
         <script>document.getElementById(\"f\").submit();</script>\n"
    )
}

/// `text` with `&`, `<`, `>`, `"` and `'` escaped for HTML.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// The App's settings page on `web`: under the organisation `owner`, or the person's own.
fn settings_url(web: &str, owner: Option<&str>, slug: &str) -> String {
    match owner {
        Some(owner) => format!("{web}/organizations/{owner}/settings/apps/{slug}"),
        None => format!("{web}/settings/apps/{slug}"),
    }
}

/// What the page listener's handlers share.
struct Page {
    state: String,
    port: u16,
    page: String,
    codes: mpsc::UnboundedSender<ManifestCode>,
    taken: AtomicBool,
}

/// Serves the page on `listener` and takes the code from its `/callback` or from a pasted line,
/// whichever brings a valid one first; then shuts the listener down. `None` when the listener
/// stopped before a code came.
async fn code_phase(
    listener: TcpListener,
    state: String,
    port: u16,
    page: String,
    lines: &mut Lines,
    stderr: &mut (dyn Write + Send),
) -> Option<ManifestCode> {
    let (codes, mut received) = mpsc::unbounded_channel();
    let shared = Arc::new(Page {
        state: state.clone(),
        port,
        page,
        codes,
        taken: AtomicBool::new(false),
    });
    let router = Router::new()
        .route("/", get(serve_page))
        .route("/callback", get(callback))
        .with_state(shared);
    let (shutdown, stopped) = oneshot::channel::<()>();
    let mut server = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .into_future(),
    );
    let code = loop {
        tokio::select! {
            code = received.recv() => break code,
            line = lines.next(), if !lines.ended => {
                let Some(line) = line else {
                    continue;
                };
                match pasted(&line, &state) {
                    Pasted::Code(code) => break Some(code),
                    Pasted::Blank => {}
                    Pasted::NotCode => tell(stderr, "not a redirect address or code"),
                    Pasted::Mismatch => tell(stderr, "state does not match"),
                };
            }
            _ = &mut server => return None,
        }
    };
    let _ = shutdown.send(());
    // Open browser connections may hold the graceful stop; the listener goes all the same.
    if tokio::time::timeout(LISTENER_STOP, &mut server)
        .await
        .is_err()
    {
        server.abort();
        // Awaited so that the listener is closed before the next round binds its address.
        let _ = server.await;
    }
    code
}

/// `GET /`: the page.
async fn serve_page(State(page): State<Arc<Page>>) -> Html<String> {
    Html(page.page.clone())
}

/// `GET /callback`: GitHub's redirect, with exactly one `code` and the page's `state`, on a
/// loopback Host of the listener's port. The first valid one goes to the code phase.
async fn callback(
    State(page): State<Arc<Page>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> (StatusCode, Html<&'static str>) {
    let refused = |text| (StatusCode::BAD_REQUEST, Html(text));
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let port = page.port;
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return refused("This page answers only on 127.0.0.1 or localhost.");
    }
    let Some((code, state)) = query.as_deref().and_then(code_and_state) else {
        return refused("The redirect does not carry one code and one state.");
    };
    if !same(state, &page.state) {
        return refused("The state does not match.");
    }
    let Some(code) = ManifestCode::new(code) else {
        return refused("The code is not of the form GitHub issues.");
    };
    if page.taken.swap(true, Ordering::SeqCst) {
        return (
            StatusCode::GONE,
            Html("A code was received already; go back to the terminal."),
        );
    }
    let _ = page.codes.send(code);
    (
        StatusCode::OK,
        Html("GitHub created the App. You can close this page and go back to the terminal."),
    )
}

/// What a pasted line holds.
enum Pasted {
    Code(ManifestCode),
    Blank,
    NotCode,
    Mismatch,
}

/// The pasted `line`: the full redirect address, whose state must be `state`, or a bare code.
fn pasted(line: &str, state: &str) -> Pasted {
    let line = line.trim();
    if line.is_empty() {
        return Pasted::Blank;
    }
    let Some(rest) = line
        .strip_prefix("http://")
        .or_else(|| line.strip_prefix("https://"))
    else {
        return ManifestCode::new(line).map_or(Pasted::NotCode, Pasted::Code);
    };
    let query = rest.split_once('?').map_or("", |(_, query)| query);
    let query = query.split_once('#').map_or(query, |(query, _)| query);
    let Some((code, given)) = code_and_state(query) else {
        return Pasted::NotCode;
    };
    if !same(given, state) {
        return Pasted::Mismatch;
    }
    ManifestCode::new(code).map_or(Pasted::NotCode, Pasted::Code)
}

/// The one `code` and the one `state` of `query`, or `None` when either is missing or repeated.
fn code_and_state(query: &str) -> Option<(&str, &str)> {
    let (mut code, mut state) = (None, None);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let slot = match key {
            "code" => &mut code,
            "state" => &mut state,
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some((code?, state?))
}

/// Whether `given` is `expected`, compared in time that does not depend on where they differ.
fn same(given: &str, expected: &str) -> bool {
    let (given, expected) = (given.as_bytes(), expected.as_bytes());
    if given.len() != expected.len() {
        return false;
    }
    given
        .iter()
        .zip(expected)
        .fold(0_u8, |differs, (a, b)| differs | (a ^ b))
        == 0
}

/// Why one try of the store write failed.
#[derive(Debug, thiserror::Error)]
enum WriteError {
    /// The pool on the store's database could not be built.
    #[error("no pool on the plane's database")]
    NoPool,
    /// The transaction failed.
    #[error(transparent)]
    Store(#[from] SecretStoreError),
}

/// Writes each of `values` as a new version of its entry in `tx`, and commits.
async fn write_secrets(
    tx: PgTx,
    store: &PgSecretStore,
    values: &[(&SecretRef, &SecretBytes)],
) -> Result<(), SecretStoreError> {
    for (entry, value) in values {
        store.write(&tx, entry, value.expose()).await?;
    }
    tx.commit().await.map_err(SecretStoreError::Tx)
}

/// Runs `attempt` until it succeeds: up to [`WRITE_RETRIES`] more times, `wait` apart, and then
/// once more on each line `lines` gives, saying on `stderr` why it failed. False at end of input.
/// A write that may have committed is simply written again, which adds a newer version of the
/// same value.
pub(crate) async fn write_with_retries<F, Fut, E>(
    mut attempt: F,
    lines: &mut Lines,
    stderr: &mut (dyn Write + Send),
    wait: Duration,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), E>>,
    E: Error + 'static,
{
    loop {
        let mut failed = 0;
        let error = loop {
            match attempt().await {
                Ok(()) => return true,
                Err(error) if failed == WRITE_RETRIES => break error,
                Err(_) => {
                    failed += 1;
                    tokio::time::sleep(wait).await;
                }
            }
        };
        tell(
            stderr,
            &format!(
                "the SecretStore write failed: {}; the values are kept, press Enter to try again",
                chain(&error)
            ),
        );
        if lines.next().await.is_none() {
            return false;
        }
    }
}

/// The `apps.<role>` block `setup apps` writes for one App.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppBlock {
    /// The role the App plays, whose name is the block's key under `apps`.
    pub role: AppRole,
    /// The App's slug.
    pub slug: String,
    /// The App's id.
    pub id: u64,
    /// The App's client id, for the sign-in App alone.
    pub client_id: Option<String>,
    /// The entries of its secrets.
    pub entries: Entries,
}

impl AppBlock {
    /// The block's lines under an `apps:` mapping indented by `indent`.
    fn yaml(&self, indent: &str) -> String {
        let child = format!("{indent}{indent}");
        let mut yaml = format!(
            "{indent}{}:\n{child}slug: {}\n{child}id: {}\n",
            self.role,
            flow_scalar(&self.slug),
            self.id,
        );
        if let Some(client_id) = &self.client_id {
            yaml.push_str(&format!("{child}client_id: {}\n", flow_scalar(client_id)));
        }
        yaml.push_str(&format!(
            "{child}private_key: {}\n",
            flow_scalar(&self.entries.private_key.0)
        ));
        if let Some(client_secret) = &self.entries.client_secret {
            yaml.push_str(&format!(
                "{child}client_secret: {}\n",
                flow_scalar(&client_secret.0)
            ));
        }
        yaml.push_str(&format!(
            "{child}webhook_secret: {}\n",
            flow_scalar(&self.entries.webhook_secret.0)
        ));
        yaml
    }

    /// The block as the settings read it back.
    fn value(&self) -> Value {
        let mut value = json!({
            "slug": self.slug,
            "id": self.id,
            "private_key": self.entries.private_key.0,
            "webhook_secret": self.entries.webhook_secret.0,
        });
        if let Some(client_id) = &self.client_id {
            value["client_id"] = json!(client_id);
        }
        if let Some(client_secret) = &self.entries.client_secret {
            value["client_secret"] = json!(client_secret.0);
        }
        value
    }
}

/// Why an `apps` block could not be inserted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InsertError {
    /// `apps` is written in flow style, or with a value on its own line.
    #[error("apps is not a block mapping; rewrite it as `apps:` with one entry per line")]
    NotBlock,
    /// The settings name `apps` more than once at the top level.
    #[error("apps appears more than once")]
    Repeated,
    /// The edited text does not read back as the original with only the block added.
    #[error(
        "the edited settings do not read back as the original with only the new apps entry added"
    )]
    Mismatch,
}

/// What follows `apps:` on its line, when the line is that key at column 0.
fn apps_rest(content: &str) -> Option<&str> {
    let rest = content.strip_prefix("apps")?.strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

/// `text` with `block` added as the last entry of its block-style top-level `apps` mapping, or a
/// new `apps:` at its end when it has none, every other line's bytes kept. The result is checked
/// by reading it back: it must parse as the original with only `apps.<role>` of the block added.
pub fn insert_app(text: &str, block: &AppBlock) -> Result<String, InsertError> {
    let lines = lines(text);
    let mut found = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| apps_rest(line.content).map(|rest| (i, rest)));
    let edited = match found.next() {
        None => {
            let mut edited = text.to_owned();
            if !edited.is_empty() && !edited.ends_with('\n') {
                edited.push('\n');
            }
            edited.push_str("apps:\n");
            edited.push_str(&block.yaml("  "));
            edited
        }
        Some((start, rest)) => {
            if found.next().is_some() {
                return Err(InsertError::Repeated);
            }
            if is_content(rest) {
                return Err(InsertError::NotBlock);
            }
            let size = lines[start + 1..]
                .iter()
                .take_while(|line| {
                    !is_content(line.content) || line.content.starts_with([' ', '\t'])
                })
                .count();
            let body = &lines[start + 1..start + 1 + size];
            let (after, indent) = match (
                body.iter().position(|line| is_content(line.content)),
                body.iter().rposition(|line| is_content(line.content)),
            ) {
                (Some(first), Some(last)) => {
                    let content = body[first].content;
                    let width = content.len() - content.trim_start_matches([' ', '\t']).len();
                    (start + 1 + last, content[..width].to_owned())
                }
                _ => (start, "  ".to_owned()),
            };
            let entry = block.yaml(&indent);
            let mut edited = String::with_capacity(text.len() + entry.len() + 1);
            for (i, line) in lines.iter().enumerate() {
                edited.push_str(line.content);
                edited.push_str(line.ending);
                if i == after {
                    if line.ending.is_empty() {
                        edited.push('\n');
                    }
                    edited.push_str(&entry);
                }
            }
            edited
        }
    };
    check_insertion(text, &edited, block)?;
    Ok(edited)
}

/// Whether `edited` reads back as `original` with only `apps.<role>` set to `block`.
fn check_insertion(original: &str, edited: &str, block: &AppBlock) -> Result<(), InsertError> {
    let mut expected = if original.trim().is_empty() {
        json!({})
    } else {
        parse_yaml(original).map_err(|_| InsertError::Mismatch)?
    };
    let root = expected.as_object_mut().ok_or(InsertError::Mismatch)?;
    let apps = root.entry("apps").or_insert_with(|| json!({}));
    if apps.is_null() {
        *apps = json!({});
    }
    let apps = apps.as_object_mut().ok_or(InsertError::Mismatch)?;
    let key = block.role.as_str();
    if apps.contains_key(key) {
        return Err(InsertError::Mismatch);
    }
    apps.insert(key.to_owned(), block.value());
    let read = parse_yaml(edited).map_err(|_| InsertError::Mismatch)?;
    if read == expected {
        Ok(())
    } else {
        Err(InsertError::Mismatch)
    }
}

/// Step 3: the settings steps for the sign-in App `app`, then a device-code request on each line until one
/// succeeds.
async fn walk_through(
    config: &PlaneConfig,
    app: &Created,
    owner: Option<&str>,
    lines: &mut Lines,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> u8 {
    let web = config.github.web.trim_end_matches('/');
    say(
        stdout,
        &format!(
            "now turn on expiring user tokens and Device Flow for {}, which a manifest cannot:",
            app.slug
        ),
    );
    say(
        stdout,
        &format!("  1. open {}", settings_url(web, owner, &app.slug)),
    );
    say(
        stdout,
        "  2. under Identifying and authorizing users, tick Expire user authorization tokens and Enable Device Flow",
    );
    say(stdout, "  3. save the changes");
    let client = match UserTokenClient::new(web, &config.github.api, &app.client_id) {
        Ok(client) => client,
        Err(error) => {
            return refuse(
                stderr,
                &format!("cannot build the device-code client: {}", chain(&error)),
                FAILED,
            );
        }
    };
    loop {
        say(stdout, "press Enter once saved, to check Device Flow");
        if lines.next().await.is_none() {
            return refuse(
                stderr,
                &format!("end of input: {}", unconfirmed(&app.slug)),
                FAILED,
            );
        }
        match client.start_device().await {
            // The device code is never shown, and expires.
            Ok(_) => {
                say(stdout, &format!("Device Flow is on for {}", app.slug));
                return 0;
            }
            Err(UserTokenError::DeviceFlowDisabled) => tell(
                stderr,
                &format!("Device Flow is not enabled on {} yet", app.slug),
            ),
            Err(error) => tell(stderr, &format!("the device-code request failed: {error}")),
        };
    }
}

/// Writes `line` and LF to `stdout`; a failed write cannot be reported anywhere better.
fn say(stdout: &mut (dyn Write + Send), line: &str) {
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Writes `line` as the command's line to `stderr`.
fn tell(stderr: &mut (dyn Write + Send), line: &str) {
    let line = format!("mintswarm-server {COMMAND}: {line}").replace(['\n', '\r'], " ");
    let _ = writeln!(stderr, "{line}");
}

/// Writes `line` as the command's line to `stderr` and gives `code`.
fn refuse(stderr: &mut (dyn Write + Send), line: &str, code: u8) -> u8 {
    tell(stderr, line);
    code
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use std::path::Path;

    use mintswarm_domain::project::AppRole;
    use tokio::sync::mpsc;

    use super::{
        AppBlock, Entries, FAILED, Input, InsertError, Lines, Pasted, Phase, REFUSED,
        code_and_state, failed_write, insert_app, pasted, rest, same, stopped, unstored,
        write_with_retries,
    };

    #[derive(Debug, thiserror::Error)]
    #[error("the store is down")]
    struct Down;

    /// Lines that give `items`, then end of input.
    fn scripted(items: &[&str]) -> Lines {
        let (sender, queue) = mpsc::unbounded_channel();
        for item in items {
            sender
                .send(Input::Line((*item).to_owned()))
                .expect("the queue is open");
        }
        sender.send(Input::End).expect("the queue is open");
        Lines {
            queue,
            ended: false,
        }
    }

    #[tokio::test]
    async fn a_write_that_fails_twice_commits_on_the_third_try_with_no_enter() {
        let tries = Cell::new(0);
        let mut lines = scripted(&[]);
        let mut stderr = Vec::new();
        let stored = write_with_retries(
            || {
                tries.set(tries.get() + 1);
                let result = if tries.get() <= 2 { Err(Down) } else { Ok(()) };
                std::future::ready(result)
            },
            &mut lines,
            &mut stderr,
            Duration::ZERO,
        )
        .await;
        assert!(stored);
        assert_eq!(tries.get(), 3);
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
    }

    #[tokio::test]
    async fn a_write_that_always_fails_retries_on_enter_and_gives_up_at_end_of_input() {
        let tries = Cell::new(0);
        let mut lines = scripted(&[""]);
        let mut stderr = Vec::new();
        let value = "kept-value-0123";
        let stored = write_with_retries(
            || {
                tries.set(tries.get() + 1);
                let _kept = value;
                std::future::ready(Err::<(), _>(Down))
            },
            &mut lines,
            &mut stderr,
            Duration::ZERO,
        )
        .await;
        assert!(!stored);
        // Four tries, then four more after the one Enter.
        assert_eq!(tries.get(), 8);
        let text = String::from_utf8_lossy(&stderr);
        assert_eq!(
            text.matches("press Enter to try again").count(),
            2,
            "{text}"
        );
        assert!(!text.contains(value), "{text}");
    }

    #[test]
    fn a_stop_gives_the_advice_of_its_phase() {
        assert_eq!(stopped(&Phase::Checks).1, REFUSED);
        let (line, code) = stopped(&Phase::Shown(rest(&[])));
        assert_eq!(code, FAILED);
        assert!(line.contains("the page file is removed"), "{line}");
        assert!(!line.contains("run setup apps again"), "{line}");
        let (line, _) = stopped(&Phase::Shown(rest(&[AppRole::SignIn])));
        assert!(
            line.ends_with(
                "the page file is removed; this run wrote apps.sign-in; run setup apps again to \
                 create the rest"
            ),
            "{line}"
        );
        let delete = "delete the App at https://github.test/settings/apps/acme";
        let (line, code) = stopped(&Phase::Created(unstored(delete)));
        assert_eq!(code, FAILED);
        assert!(line.contains("the secrets were not stored"), "{line}");
        assert!(line.contains(delete), "{line}");
        assert!(!line.contains("page file"), "{line}");
    }

    #[test]
    fn a_query_has_one_code_and_one_state() {
        assert_eq!(code_and_state("code=c&state=s"), Some(("c", "s")));
        assert_eq!(code_and_state("state=s&x=1&code=c"), Some(("c", "s")));
        assert_eq!(code_and_state("code=c&code=d&state=s"), None);
        assert_eq!(code_and_state("code=c"), None);
    }

    #[test]
    fn a_pasted_line_is_an_address_with_the_state_or_a_bare_code() {
        let state = "st4te";
        assert!(matches!(
            pasted("http://127.0.0.1:8765/callback?code=abc&state=st4te", state),
            Pasted::Code(_)
        ));
        assert!(matches!(
            pasted("http://127.0.0.1:8765/callback?code=abc&state=other", state),
            Pasted::Mismatch
        ));
        assert!(matches!(pasted("  abc-1.2_x ", state), Pasted::Code(_)));
        assert!(matches!(pasted("not a code", state), Pasted::NotCode));
        assert!(matches!(pasted("   ", state), Pasted::Blank));
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "ab"));
    }

    fn block() -> AppBlock {
        AppBlock {
            role: AppRole::SignIn,
            slug: "mintswarm-acme".to_owned(),
            id: 42,
            client_id: Some("Iv1abc".to_owned()),
            entries: Entries::of("mintswarm-acme", AppRole::SignIn),
        }
    }

    fn keeper() -> AppBlock {
        AppBlock {
            role: AppRole::Keeper,
            slug: "mintswarm-acme-keeper".to_owned(),
            id: 43,
            client_id: None,
            entries: Entries::of("mintswarm-acme-keeper", AppRole::Keeper),
        }
    }

    #[test]
    fn the_block_goes_under_an_existing_apps_mapping_and_keeps_every_line() {
        let text = "listen: 127.0.0.1:8080 # the plane\napps:\n    bee: { slug: b, id: 1, private_key: k }\n# a comment\nsecret_store: {}\n";
        let edited = insert_app(text, &block()).expect("the block is inserted");
        assert!(edited.starts_with(
            "listen: 127.0.0.1:8080 # the plane\napps:\n    bee: { slug: b, id: 1, private_key: k }\n    sign-in:\n        slug: mintswarm-acme\n"
        ), "{edited}");
        assert!(
            edited.ends_with("# a comment\nsecret_store: {}\n"),
            "{edited}"
        );
    }

    #[test]
    fn without_apps_a_new_mapping_is_appended() {
        let edited = insert_app("listen: 127.0.0.1:8080", &block()).expect("inserted");
        assert!(
            edited.starts_with(
                "listen: 127.0.0.1:8080\napps:\n  sign-in:\n    slug: mintswarm-acme\n"
            ),
            "{edited}"
        );
        let edited = insert_app("apps:\nlisten: 1\n", &block()).expect("inserted");
        assert!(edited.starts_with("apps:\n  sign-in:\n"), "{edited}");
    }

    #[test]
    fn a_flow_style_apps_is_refused() {
        assert_eq!(
            insert_app("apps: {}\n", &block()),
            Err(InsertError::NotBlock)
        );
    }

    #[test]
    fn a_keeper_block_holds_no_client_id_or_client_secret() {
        let text = "apps:\n  sign-in: { slug: s, id: 1, client_id: c }\n";
        let edited = insert_app(text, &keeper()).expect("inserted");
        assert_eq!(
            edited,
            "apps:\n  sign-in: { slug: s, id: 1, client_id: c }\n  keeper:\n    slug: \
             mintswarm-acme-keeper\n    id: 43\n    private_key: \
             mintswarm-acme-keeper-private-key\n    webhook_secret: \
             mintswarm-acme-keeper-webhook-secret\n"
        );
        assert_eq!(
            insert_app(&edited, &keeper()),
            Err(InsertError::Mismatch),
            "a second keeper block"
        );
    }

    #[test]
    fn a_failed_write_names_what_is_written_and_prints_the_block() {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = failed_write(
            &mut stdout,
            &mut stderr,
            "apps is not a block mapping",
            Path::new("/etc/mintswarm.yaml"),
            &keeper(),
            &[AppRole::SignIn],
            &[AppRole::Bee],
        );
        assert_eq!(code, FAILED);
        let (stdout, stderr) = (
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr),
        );
        assert!(
            stderr.contains("add this under apps: in /etc/mintswarm.yaml by hand"),
            "{stderr}"
        );
        assert!(stderr.contains("this run wrote apps.sign-in;"), "{stderr}");
        assert!(
            stderr.contains("add it before running setup apps again for apps.bee"),
            "{stderr}"
        );
        assert!(stdout.starts_with("  keeper:\n"), "{stdout}");
        assert!(
            stdout.contains("private_key: mintswarm-acme-keeper-private-key"),
            "{stdout}"
        );

        let mut stderr = Vec::new();
        failed_write(
            &mut Vec::new(),
            &mut stderr,
            "cannot write",
            Path::new("/etc/mintswarm.yaml"),
            &block(),
            &[],
            &[AppRole::Keeper, AppRole::Bee],
        );
        let stderr = String::from_utf8_lossy(&stderr);
        assert!(stderr.contains("this run wrote no apps entry"), "{stderr}");
        assert!(stderr.contains("for apps.keeper and apps.bee"), "{stderr}");
    }
}
