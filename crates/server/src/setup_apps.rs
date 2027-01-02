//! `mintswarm-server setup apps`: creates the installation's sign-in, keeper and bee Apps through
//! GitHub's manifest flow, stores their secrets in the SecretStore, writes only their references
//! into the plane's settings, and walks the operator through the sign-in App's settings a
//! manifest cannot hold. With `--recover` it first finishes an App that exists on GitHub without
//! stored credentials or settings ([`recover`]).
//!
//! The roles are taken in [`APP_SPECS`] order, sign-in, keeper, bee, and only those without an
//! `apps` entry are created: a rerun creates the roles a stopped run left, and with none left it
//! only checks Device Flow. Every line [`run`] writes about a creation step is that step's report
//! from [`mintswarm_github::app_creation`], the one model the dogfood script prints too through
//! `setup app-report` ([`report`]): done and waiting reports on stdout, failed ones on stderr,
//! each line after the command's `mintswarm-server setup apps: `. [`run`] goes in this order:
//!
//! 1. **The settings**, loaded; it refuses `apps.sign-in` without its `client_id`, and names each
//!    role whose `apps` entry is set. With every role set it skips to the walk-through. These
//!    refusals, and a bad `--owner`, are plain lines.
//! 2. **The checks before the page**, each a refusal with [`REFUSED`], for every missing role: the
//!    `manifest` step runs [`check_manifest`] on the manifest the role's spec gives; the
//!    `key-store` step opens the SecretStore, applies the embedded migrations as `migrate` does,
//!    and writes a probe version of every missing role's entries in one transaction that it rolls
//!    back; the `settings` step inserts a placeholder block for each missing role into the
//!    settings text, writing nothing; and the `name` step reads `GET /apps/NAME` with no
//!    credential, where a 200 means a public App holds the name.
//! 3. With `--recover`, **the recovery** of the first missing role's App ([`recover`]), whose
//!    writes are those of step 2.6; the roles after it are then created as below.
//! 4. **One round per role still missing**, each written before the next starts, on the address
//!    the first page listener was bound to:
//!    1. **the page** step binds the page listener and writes the page, which posts the role's
//!       manifest to GitHub with a fresh random state, served at `GET /` and written to
//!       [`PAGE_FILE`], mode 0600, beside the settings file, removed when the code phase ends
//!       and on every exit, a stop by [`run`]'s `stop` (SIGINT or SIGTERM in the binary) among
//!       them. Without the role's webhook URL the manifest has no `hook_attributes`, and the
//!       command prints `installation.webhook_url`'s warning once;
//!    2. **the form and the redirect**, both waiting: the code comes from `GET /callback` with
//!       exactly one `code` and the `state`, on a loopback Host, or pasted at the prompt as the
//!       redirect address or the bare code. The first valid one wins and the listener is shut
//!       down. A callback or a pasted address with the right state but a code that is not of
//!       GitHub's form gives the `code` step's failed report, and the run keeps waiting;
//!    3. **the conversion**, once with [`convert_manifest`]: the code is dropped after its one
//!       call, whatever the answer, and a failure names the App, GitHub's status, and the
//!       recovery;
//!    4. **the writes**, one path that [`recover`] shares: the private key and the webhook
//!       secret, a random one when GitHub sent none, with the sign-in App's client secret, in one
//!       transaction; the keeper's and the bee's client secrets are dropped, never stored or
//!       shown. Then an `apps.<role>` block of the slug, the id, the sign-in App's client id and
//!       the references, inserted into the settings text, read again for each try, with every
//!       other line kept. Each write is retried [`WRITE_RETRIES`] times a second apart and then
//!       on each Enter, the values kept in memory meanwhile. At the end of input a failed
//!       settings write gives the `--recover` command with the App's client id, which finishes
//!       it from the stored entries;
//!    5. **the permissions** step compares what GitHub created with the role's spec, and a
//!       difference is reported but does not change the exit code.
//! 5. **The walk-through**: the steps that turn on expiring user tokens and Device Flow on the
//!    sign-in App's settings page, then a device-code request on each Enter until one succeeds.
//!
//! Stdin is read by one thread for the whole command, whose lines every phase takes from one
//! channel. The code, the state, the pasted lines and the secrets are never written to stdout,
//! stderr or an error: a refused line is reported only as "not a redirect address or code" or
//! "state does not match". Exit codes are [`REFUSED`] before anything is created and [`FAILED`]
//! after, once an `apps` block of this run is written included. A stop renders the `stopped`
//! report of the step the run is at, or, in the walk-through, says to run the command again to
//! finish Device Flow. Once this run has written an `apps` block, a failed or stopped step's
//! report is followed by a line naming the blocks written and saying that a rerun creates the
//! rest.

mod recover;
pub mod report;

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
use axum::extract::{RawQuery, State as AxumState};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Html;
use axum::routing::get;
use mintswarm_config::{
    APP_SPECS, AppSpec, PlaneConfig, app_name, check_manifest, load_plane_config, manifest,
    parse_yaml,
};
use mintswarm_core::auth_service::web::CALLBACK_PATH;
use mintswarm_core::auth_service::{Pool, host_pool, mint_login_token};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore, SecretStoreError};
use mintswarm_core::{plane, plane_source};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::app_creation::{Facts, Outcome, Report, State, Step, differences};
use mintswarm_github::{
    ConversionError, Grants, KeyStoreEnv, KeyStoreError, ManifestCode, PublicApp, SecretBytes,
    Tools, UserTokenClient, UserTokenError, convert_manifest, public_app, valid_slug,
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

/// How many times a failed write is retried before the command waits for Enter.
pub const WRITE_RETRIES: usize = 3;

/// How long the command waits between two writes.
const WRITE_WAIT: Duration = Duration::from_secs(1);

/// How long the page listener is given to stop once the code is in.
const LISTENER_STOP: Duration = Duration::from_secs(2);

/// The command's name in its lines.
const COMMAND: &str = "setup apps";

/// The value of the probe versions, which are never committed.
const PROBE: &[u8] = b"setup apps probe";

/// What a stop by a signal adds to its step's report.
const BY_SIGNAL: &str = "stopped by a signal";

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
    /// With `--recover`, the App to finish instead of creating one.
    pub recovery: Option<Recovery>,
}

/// What `--recover` is given: the App's client id, and the private key downloaded from its
/// settings page, or `None` to use the stored one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovery {
    /// The App's client id, from its settings page.
    pub client_id: String,
    /// A private key file downloaded from the App's settings page.
    pub key: Option<PathBuf>,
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
/// until it ends or `stop` resolves. A stop drops the run, the page file with it, renders the
/// `stopped` report of the step the [`Phase`] names, and exits with that step's code:
/// [`REFUSED`] before anything is created and [`FAILED`] after, the rerun's Device Flow
/// walk-through included.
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
    let name = app_name(&request.base_name, AppRole::SignIn);
    let phase = Mutex::new(Phase::At {
        step: Step::Manifest,
        facts: Box::new(base_facts(request, &name, None)),
        code: REFUSED,
        written: Vec::new(),
    });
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
            let (lines, code) = stopped(phase);
            for line in lines {
                tell(stderr, &line);
            }
            code
        }
    }
}

/// How far a run of [`run`] has gone, which a stop's report is chosen from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// At `step`, with the facts its report is written from and the exit code of a stop there.
    At {
        /// The step.
        step: Step,
        /// Its facts.
        facts: Box<Facts>,
        /// The exit code of a stop at it.
        code: u8,
        /// The roles whose `apps` block this run has written, in order.
        written: Vec<AppRole>,
    },
    /// In the Device Flow walk-through of the stored App `slug`.
    Walk(String),
}

/// The facts every report of the App `name` starts from: its owner and GitHub's web address.
fn base_facts(request: &Request, name: &str, config: Option<&PlaneConfig>) -> Facts {
    let mut facts = Facts::new(name);
    facts.owner.clone_from(&request.owner);
    if let Some(config) = config {
        config
            .github
            .web
            .trim_end_matches('/')
            .clone_into(&mut facts.web);
    }
    facts
}

/// Sets `phase` to `next`.
fn reach(phase: &Mutex<Phase>, next: Phase) {
    *phase.lock().unwrap_or_else(PoisonError::into_inner) = next;
}

/// Sets `phase` to `step` with `facts`, after this run wrote the blocks of `written`, whose stop
/// exits with `code`, or [`FAILED`] once a block is written.
fn at(phase: &Mutex<Phase>, step: Step, facts: &Facts, code: u8, written: &[AppRole]) {
    reach(
        phase,
        Phase::At {
            step,
            facts: Box::new(facts.clone()),
            code: settled(code, written),
            written: written.to_vec(),
        },
    );
}

/// `code`, or [`FAILED`] once this run has written the block of any of `written`.
fn settled(code: u8, written: &[AppRole]) -> u8 {
    if written.is_empty() { code } else { FAILED }
}

/// The lines and exit code of a stop in `phase`.
fn stopped(phase: Phase) -> (Vec<String>, u8) {
    match phase {
        Phase::At {
            step,
            mut facts,
            code,
            written,
        } => {
            facts.detail = Some(BY_SIGNAL.to_owned());
            let mut lines = report_lines(step, State::Failed(step.stopped()), *facts);
            lines.extend(rest(&written));
            (lines, code)
        }
        Phase::Walk(slug) => (vec![format!("{BY_SIGNAL}: {}", unconfirmed(&slug))], FAILED),
    }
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

/// The line that follows a failed or stopped step's report once this run has written the blocks
/// of `written`: which, and what a rerun creates. `None` while none is written.
fn rest(written: &[AppRole]) -> Option<String> {
    (!written.is_empty()).then(|| {
        format!(
            "this run wrote {}; a rerun creates only the Apps whose apps entry is not set",
            keys_of(written)
        )
    })
}

/// The lines of `step`'s report in `state` from `facts`, or, should the facts not make one, a
/// line naming what is missing.
fn report_lines(step: Step, state: State, facts: Facts) -> Vec<String> {
    match Report::new(step, state, facts) {
        Ok(report) => report.lines(),
        Err(error) => vec![format!("{step}: {}: {error}", state.id())],
    }
}

/// Shows `step`'s report in `state`: on stdout when done or waiting, on stderr when failed.
pub(crate) fn show(
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
    step: Step,
    state: State,
    facts: &Facts,
) {
    let failed = matches!(state, State::Failed(_));
    for line in report_lines(step, state, facts.clone()) {
        if failed {
            tell(stderr, &line);
        } else {
            say(stdout, &line);
        }
    }
}

/// Shows `step`'s failed report with `outcome` on stderr and gives `code`.
pub(crate) fn fail(
    stderr: &mut (dyn Write + Send),
    step: Step,
    outcome: Outcome,
    facts: &Facts,
    code: u8,
) -> u8 {
    for line in report_lines(step, State::Failed(outcome), facts.clone()) {
        tell(stderr, &line);
    }
    code
}

/// `facts` with `detail`.
pub(crate) fn with_detail(facts: &Facts, detail: impl Into<String>) -> Facts {
    let mut facts = facts.clone();
    facts.detail = Some(detail.into());
    facts
}

/// The `setup apps --recover` command that finishes the App of `request`, with its client id
/// `client_id`, or a placeholder when it is unknown, and with `key`, a `--key` placeholder for a
/// private key to download.
fn recover_command(request: &Request, client_id: Option<&str>, key: bool) -> String {
    let mut command = format!(
        "mintswarm-server setup apps --config {} --base-name {}",
        request.config.display(),
        request.base_name
    );
    if let Some(owner) = &request.owner {
        command.push_str(&format!(" --owner {owner}"));
    }
    command.push_str(&format!(
        " --recover --client-id {}",
        client_id.unwrap_or("CLIENT_ID")
    ));
    if key {
        command.push_str(" --key KEY_FILE");
    }
    command
}

/// The specs of the roles `setup apps` creates, in [`APP_SPECS`] order.
static SPECS: [AppSpec; 3] = APP_SPECS;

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
    let mut missing: Vec<&'static AppSpec> = Vec::new();
    for spec in &SPECS {
        if config.apps.contains_key(&spec.role) {
            say(
                stdout,
                &format!("apps.{} is set: creating nothing for it", spec.role),
            );
        } else {
            missing.push(spec);
        }
    }
    let Some(&first) = missing.first() else {
        if request.recovery.is_some() {
            return refuse(
                stderr,
                "every apps entry is set: --recover finishes only an App whose settings are not \
                 written; run setup apps without --recover to check Device Flow",
                REFUSED,
            );
        }
        let Some(app) = set_sign_in(&config) else {
            return refuse(stderr, "apps.sign-in holds no client_id", REFUSED);
        };
        say(stdout, &format!("checking Device Flow on {}", app.slug));
        reach(phase, Phase::Walk(app.slug.clone()));
        return walk_through(
            &config,
            &app,
            request.owner.as_deref(),
            &mut lines,
            stdout,
            stderr,
        )
        .await;
    };
    let mut out = Out {
        request,
        config: &config,
        spec: first,
        name: app_name(&request.base_name, first.role),
        written: Vec::new(),
        bound: None,
        stdout,
        stderr,
        phase,
    };
    // A recovery finishes the first missing role's App, and the rest are created after it.
    let creating = if request.recovery.is_some() {
        &missing[1..]
    } else {
        &missing[..]
    };
    let Some(store) = checks(&mut out, &missing, creating, &text, host).await else {
        return REFUSED;
    };
    let mut sign_in = set_sign_in(&config);
    if let Some(recovery) = &request.recovery {
        out.take_up(first);
        match recover::run(&mut out, recovery, &store, &mut lines).await {
            Ok(Some(app)) => sign_in = Some(app),
            Ok(None) => {}
            Err(code) => return code,
        }
    }
    create(&mut out, creating, &store, sign_in, &mut lines).await
}

/// What every step of a run writes with: the request, the settings, the App at hand, what this
/// run has written, stdout, stderr and the phase a stop reads.
pub(crate) struct Out<'a> {
    request: &'a Request,
    config: &'a PlaneConfig,
    /// The spec of the App at hand.
    spec: &'static AppSpec,
    /// Its name.
    name: String,
    /// The roles whose `apps` block this run has written, in order.
    written: Vec<AppRole>,
    /// The address the first page listener was bound to, where every later one listens.
    bound: Option<SocketAddr>,
    stdout: &'a mut (dyn Write + Send),
    stderr: &'a mut (dyn Write + Send),
    phase: &'a Mutex<Phase>,
}

impl Out<'_> {
    /// Takes up the App of `spec`.
    fn take_up(&mut self, spec: &'static AppSpec) {
        self.spec = spec;
        self.name = app_name(&self.request.base_name, spec.role);
    }

    /// The facts every report of the App at hand starts from.
    fn facts(&self) -> Facts {
        base_facts(self.request, &self.name, Some(self.config))
    }

    /// Shows `step`'s report in `state` from `facts`.
    fn show(&mut self, step: Step, state: State, facts: &Facts) {
        show(self.stdout, self.stderr, step, state, facts);
    }

    /// Shows `step`'s failure with `outcome` from `facts`, then what this run has written, and
    /// gives `code`, or [`FAILED`] once a block is written.
    fn fail(&mut self, step: Step, outcome: Outcome, facts: &Facts, code: u8) -> u8 {
        let code = fail(
            self.stderr,
            step,
            outcome,
            facts,
            settled(code, &self.written),
        );
        if let Some(line) = rest(&self.written) {
            tell(self.stderr, &line);
        }
        code
    }

    /// Sets the phase to `step` with `facts`, whose stop exits with `code`, or [`FAILED`] once a
    /// block is written.
    fn at(&self, step: Step, facts: &Facts, code: u8) {
        at(self.phase, step, facts, code, &self.written);
    }
}

/// The SecretStore and a pool on its database, once the `key-store` step has passed.
pub(crate) struct Store {
    store: PgSecretStore,
    pool: Pool,
}

/// Step 2 of the module doc for the Apps of `missing`, of which `creating` are to be created:
/// the store once every check has passed, or `None` after a refusal, which it reports.
async fn checks<L>(
    out: &mut Out<'_>,
    missing: &[&'static AppSpec],
    creating: &[&'static AppSpec],
    text: &str,
    host: HostEnv<'_, L>,
) -> Option<Store> {
    let request = out.request;
    let config = out.config;
    let callback = format!("{}{CALLBACK_PATH}", config.installation.public_origin);
    let planned = format!("http://127.0.0.1:{}/callback", request.page_listen.port());
    for &spec in creating {
        out.take_up(spec);
        let facts = out.facts();
        out.at(Step::Manifest, &facts, REFUSED);
        let checked = manifest(
            spec,
            &request.base_name,
            &config.installation,
            &planned,
            &callback,
        );
        let refused = check_manifest(&checked, spec);
        if !refused.is_empty() {
            let mut facts = facts;
            facts.fields = refused;
            out.fail(Step::Manifest, Outcome::Invalid, &facts, REFUSED);
            return None;
        }
        out.show(Step::Manifest, State::Done, &facts);
    }
    let entries: Vec<Entries> = missing
        .iter()
        .map(|spec| Entries::of(&app_name(&request.base_name, spec.role), spec.role))
        .collect();
    let store = open_store(out, host, &entries).await?;
    let mut edited = text.to_owned();
    for &spec in missing {
        out.take_up(spec);
        let facts = out.facts();
        out.at(Step::Settings, &facts, REFUSED);
        let placeholder = AppBlock {
            role: spec.role,
            slug: out.name.clone(),
            id: 1,
            client_id: (spec.role == AppRole::SignIn).then(|| "placeholder".to_owned()),
            entries: Entries::of(&out.name, spec.role),
        };
        match insert_app(&edited, &placeholder) {
            Ok(next) => edited = next,
            Err(error) => {
                let facts = with_detail(&facts, error.to_string());
                out.fail(Step::Settings, Outcome::NotInsertable, &facts, REFUSED);
                return None;
            }
        }
        out.show(Step::Settings, State::Done, &facts);
    }
    for &spec in creating {
        out.take_up(spec);
        let facts = out.facts();
        out.at(Step::Name, &facts, REFUSED);
        match public_app(&config.github.api, &out.name).await {
            PublicApp::Taken => {
                out.fail(Step::Name, Outcome::Taken, &facts, REFUSED);
                return None;
            }
            PublicApp::FreeOrPrivate => {
                let mut free = facts.clone();
                free.status = Some(404);
                out.show(Step::Name, State::Waiting, &free);
            }
            PublicApp::Unchecked { status } => {
                let mut unchecked = facts.clone();
                unchecked.status = status;
                out.show(Step::Name, State::Waiting, &unchecked);
            }
        }
    }
    Some(store)
}

/// The `key-store` step before anything is created: opens the store, applies the migrations and
/// writes a probe version of each of `entries` in a transaction it rolls back. Reports done, or
/// the failure, which gives `None`.
async fn open_store<L>(
    out: &mut Out<'_>,
    host: HostEnv<'_, L>,
    entries: &[Entries],
) -> Option<Store> {
    let facts = out.facts();
    out.at(Step::KeyStore, &facts, REFUSED);
    let failed = |out: &mut Out<'_>, detail: String| {
        out.fail(
            Step::KeyStore,
            Outcome::Unavailable,
            &with_detail(&facts, detail),
            REFUSED,
        );
        None
    };
    let store = match PgSecretStore::open(&out.config.secret_store, host.tools, host.env).await {
        Ok(store) => store,
        Err(error) => {
            return failed(
                out,
                format!("secret_store.key does not open it: {}", chain(&error)),
            );
        }
    };
    let database = match plane::database_config(&out.config.database) {
        Ok(database) => database,
        Err(error) => return failed(out, chain(&error)),
    };
    let floors = match plane_source::code_floors(out.config, false) {
        Ok(floors) => floors.with_gate(crate::build_commit()),
        Err(error) => {
            return failed(
                out,
                format!(
                    "cannot build the plane source repository's reader: {}",
                    chain(&error)
                ),
            );
        }
    };
    let applied = match plane::migrate(&database, &floors).await {
        Ok(outcome) => outcome.applied.len(),
        Err(error) => {
            return failed(
                out,
                format!("cannot apply the migrations: {}", chain(&error)),
            );
        }
    };
    let pool = match host_pool(&database) {
        Ok(pool) => pool,
        Err(error) => return failed(out, chain(&error)),
    };
    let probed = match PgTx::begin(&pool).await {
        Ok(tx) => probe(tx, &store, entries).await,
        Err(error) => Err(error.into()),
    };
    if let Err(error) = probed {
        return failed(out, format!("cannot write: {}", chain(&*error)));
    }
    out.show(
        Step::KeyStore,
        State::Done,
        &with_detail(&facts, format!("applied {applied} migration(s)")),
    );
    Some(Store { store, pool })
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

    /// The entries' names, as a report lists what is stored.
    fn names(&self) -> Vec<String> {
        self.all().iter().map(|entry| entry.0.clone()).collect()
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
pub(crate) struct Created {
    slug: String,
    client_id: String,
}

/// The stored App, as the shared write path takes it: what the settings block needs, the
/// entries it writes, and the permissions and events GitHub gave it.
pub(crate) struct Stored {
    /// The App's slug.
    pub(crate) slug: String,
    /// The App's id.
    pub(crate) id: u64,
    /// The App's client id, which only the sign-in App's block holds, and the `--recover`
    /// command names for every App.
    pub(crate) client_id: String,
    /// The entries to write, each with its value: all of the role's at creation, the changed
    /// ones in a recovery.
    pub(crate) values: Vec<(SecretRef, SecretBytes)>,
    /// The permissions and events GitHub gave the App, `None` when its answer listed them in a
    /// shape that cannot be compared.
    pub(crate) grants: Option<Grants>,
}

/// Step 4 of the module doc for each of `creating`, then step 5, with `sign_in` the sign-in App
/// when it is already stored.
async fn create(
    out: &mut Out<'_>,
    creating: &[&'static AppSpec],
    store: &Store,
    mut sign_in: Option<Created>,
    lines: &mut Lines,
) -> u8 {
    let config = out.config;
    if creating
        .iter()
        .any(|spec| config.installation.webhook_url(spec.role).is_none())
        && let Some(warning) = config.installation.webhook_warning()
    {
        tell(out.stderr, &warning);
    }
    for &spec in creating {
        out.take_up(spec);
        match one_round(out, store, lines).await {
            Ok(Some(app)) => sign_in = Some(app),
            Ok(None) => {}
            Err(code) => return code,
        }
    }
    let Some(app) = sign_in else {
        return refuse(
            out.stderr,
            "apps.sign-in holds no client_id, so Device Flow cannot be checked",
            FAILED,
        );
    };
    reach(out.phase, Phase::Walk(app.slug.clone()));
    walk_through(
        config,
        &app,
        out.request.owner.as_deref(),
        lines,
        out.stdout,
        out.stderr,
    )
    .await
}

/// Steps 4.1 to 4.5 of the module doc for the App at hand: the sign-in App once it is stored,
/// `None` for the keeper and the bee, or the exit code of a failure, which it reports.
async fn one_round(
    out: &mut Out<'_>,
    store: &Store,
    lines: &mut Lines,
) -> Result<Option<Created>, u8> {
    let request = out.request;
    let config = out.config;
    let facts = out.facts();
    let code = page_and_code(out, lines).await?;
    let mut converting = facts.clone();
    converting.recover = Some(recover_command(request, None, true));
    out.at(Step::Conversion, &converting, FAILED);
    let converted = match convert_manifest(&config.github.api, &code).await {
        Ok(converted) => converted,
        Err(error) => {
            drop(code);
            let (outcome, status) = match error {
                ConversionError::Refused { status: 404 } => (Outcome::Spent, None),
                ConversionError::Refused { status } => (Outcome::Refused, Some(status)),
                ConversionError::Transport => (Outcome::Unreachable, None),
                ConversionError::Malformed | ConversionError::InvalidCode => {
                    (Outcome::MalformedAnswer, None)
                }
            };
            converting.status = status;
            return Err(out.fail(Step::Conversion, outcome, &converting, FAILED));
        }
    };
    drop(code);
    let mut made = facts.clone();
    made.id = Some(converted.id);
    made.recover = Some(recover_command(request, None, true));
    out.show(Step::Conversion, State::Done, &made);
    let webhook_secret = match converted.webhook_secret.clone() {
        Some(secret) => secret,
        None => match mint_login_token() {
            Ok(secret) => SecretBytes::new(secret.into_bytes()),
            Err(_) => {
                let facts = with_detail(&made, "no webhook secret could be made");
                return Err(out.fail(Step::KeyStore, Outcome::WriteFailed, &facts, FAILED));
            }
        },
    };
    let entries = Entries::of(&converted.slug, out.spec.role);
    let mut values = vec![(entries.private_key.clone(), converted.pem.clone())];
    // The keeper's and the bee's client secrets are dropped with `converted`, never stored.
    if let Some(client_secret) = &entries.client_secret {
        values.push((client_secret.clone(), converted.client_secret.clone()));
    }
    values.push((entries.webhook_secret, webhook_secret));
    let stored = Stored {
        slug: converted.slug.clone(),
        id: converted.id,
        client_id: converted.client_id.clone(),
        values,
        grants: converted.grants.clone(),
    };
    drop(converted);
    finish(out, store, stored, lines).await
}

/// Steps 4.1 and 4.2 of the module doc: the page, the form and the redirect, giving the code, or
/// the exit code of a failure, which it reports. The first page listener is bound to
/// `page_listen`, and every later one to the address that first bind gave.
async fn page_and_code(out: &mut Out<'_>, lines: &mut Lines) -> Result<ManifestCode, u8> {
    let request = out.request;
    let config = out.config;
    let facts = out.facts();
    out.at(Step::Page, &facts, REFUSED);
    let not_served = |out: &mut Out<'_>, detail: String| {
        let facts = with_detail(&facts, detail);
        Err(out.fail(Step::Page, Outcome::NotServed, &facts, REFUSED))
    };
    let address = out.bound.unwrap_or(request.page_listen);
    let listener = match TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            return not_served(out, format!("cannot listen on {address}: {error}"));
        }
    };
    let bound = listener.local_addr().unwrap_or(address);
    out.bound = Some(bound);
    let port = bound.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let callback = format!("{}{CALLBACK_PATH}", config.installation.public_origin);
    let manifest = manifest(
        out.spec,
        &request.base_name,
        &config.installation,
        &redirect,
        &callback,
    );
    let Ok(state) = mint_login_token() else {
        return not_served(out, "no random state could be made".to_owned());
    };
    let web = facts.web.clone();
    let action = match &request.owner {
        Some(owner) => format!("{web}/organizations/{owner}/settings/apps/new?state={state}"),
        None => format!("{web}/settings/apps/new?state={state}"),
    };
    let page = page_html(&out.name, &action, &manifest.to_string());
    let directory = match request.config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let page_file = match PageFile::write(&directory.join(PAGE_FILE), &page) {
        Ok(file) => file,
        Err(error) => return not_served(out, format!("cannot write the page file: {error}")),
    };
    let page_address = if bound.ip().is_unspecified() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    } else {
        bound
    };
    let mut shown = facts.clone();
    shown.page_url = Some(format!("http://{page_address}/"));
    shown.page_file = Some(page_file.0.display().to_string());
    out.show(Step::Page, State::Done, &shown);
    out.show(Step::Form, State::Waiting, &shown);
    out.show(Step::Redirect, State::Waiting, &facts);
    out.at(Step::Redirect, &facts, FAILED);
    // The page is still served, so a malformed code's report says to paste the redirect again.
    let code = code_phase(listener, state, port, page, lines, out.stderr, &shown).await;
    drop(page_file);
    let Some(code) = code else {
        let facts = with_detail(&facts, "the page listener stopped");
        return Err(out.fail(Step::Redirect, Outcome::NoRedirect, &facts, FAILED));
    };
    out.show(Step::Redirect, State::Done, &facts);
    out.show(Step::Code, State::Done, &facts);
    Ok(code)
}

/// Step 4.4 and on, the path creation and recovery share: writes `stored`'s values in one retried
/// transaction, then the App's `apps.<role>` block into the settings file, read again for each
/// try; then compares the App's permissions and events with its role's spec. Gives the sign-in
/// App for the walk-through, `None` for the keeper and the bee, or the exit code of a failure,
/// which it reports.
pub(crate) async fn finish(
    out: &mut Out<'_>,
    store: &Store,
    stored: Stored,
    lines: &mut Lines,
) -> Result<Option<Created>, u8> {
    let request = out.request;
    let spec = out.spec;
    let mut facts = out.facts();
    stored.slug.clone_into(&mut facts.name);
    facts.id = Some(stored.id);
    let entries = Entries::of(&stored.slug, spec.role);
    if !stored.values.is_empty() {
        let mut storing = facts.clone();
        storing.recover = Some(recover_command(request, Some(&stored.client_id), true));
        out.at(Step::KeyStore, &storing, FAILED);
        let (pool, secrets, values) = (&store.pool, &store.store, &stored.values);
        let (stdout, stderr) = (&mut *out.stdout, &mut *out.stderr);
        let written = write_with_retries(
            move || async move {
                let tx = PgTx::begin(pool).await.map_err(SecretStoreError::Tx)?;
                write_secrets(tx, secrets, values).await
            },
            lines,
            |error| {
                let facts = with_detail(&storing, chain(error));
                show(stdout, stderr, Step::KeyStore, State::Waiting, &facts);
            },
            WRITE_WAIT,
        )
        .await;
        if !written {
            return Err(out.fail(Step::KeyStore, Outcome::WriteFailed, &storing, FAILED));
        }
    }
    drop(stored.values);
    out.show(Step::KeyStore, State::Done, &facts);
    let sign_in = spec.role == AppRole::SignIn;
    let block = AppBlock {
        role: spec.role,
        slug: stored.slug.clone(),
        id: stored.id,
        client_id: sign_in.then(|| stored.client_id.clone()),
        entries: entries.clone(),
    };
    let mut writing = facts.clone();
    writing.fields = entries.names();
    writing.recover = Some(recover_command(request, Some(&stored.client_id), false));
    out.at(Step::Settings, &writing, FAILED);
    let settings = &request.config;
    let (stdout, stderr) = (&mut *out.stdout, &mut *out.stderr);
    let written = write_with_retries(
        || {
            let result = write_settings(settings, &block);
            std::future::ready(result)
        },
        lines,
        |error| {
            let facts = with_detail(&writing, error.to_string());
            show(stdout, stderr, Step::Settings, State::Waiting, &facts);
        },
        WRITE_WAIT,
    )
    .await;
    if !written {
        return Err(out.fail(Step::Settings, Outcome::WriteFailed, &writing, FAILED));
    }
    out.show(Step::Settings, State::Done, &facts);
    out.written.push(spec.role);
    out.at(Step::Permissions, &facts, FAILED);
    match &stored.grants {
        None => out.show(
            Step::Permissions,
            State::Failed(Outcome::Uncompared),
            &facts,
        ),
        Some(grants) => {
            let differ = differences(
                spec.default_permissions,
                spec.events,
                &grants.permissions,
                &grants.events,
            );
            if differ.is_empty() {
                out.show(Step::Permissions, State::Done, &facts);
            } else {
                let mut facts = facts.clone();
                facts.fields = differ;
                out.show(Step::Permissions, State::Failed(Outcome::Differ), &facts);
            }
        }
    }
    Ok(sign_in.then_some(Created {
        slug: stored.slug,
        client_id: stored.client_id,
    }))
}

/// Why one try of the settings write failed.
#[derive(Debug, thiserror::Error)]
enum SettingsError {
    /// The settings file cannot be read.
    #[error("cannot read the settings: {0}")]
    Read(io::Error),
    /// The block cannot be inserted.
    #[error(transparent)]
    Insert(#[from] InsertError),
    /// The edited settings cannot be written.
    #[error("cannot write: {0}")]
    Write(io::Error),
}

/// Reads the settings at `path`, inserts `block` and writes them back, every other line kept.
fn write_settings(path: &Path, block: &AppBlock) -> Result<(), SettingsError> {
    let text = fs::read_to_string(path).map_err(SettingsError::Read)?;
    let edited = insert_app(&text, block)?;
    replace(path, &edited).map_err(SettingsError::Write)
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
    malformed: mpsc::UnboundedSender<()>,
    taken: AtomicBool,
}

/// Serves the page on `listener` and takes the code from its `/callback` or from a pasted line,
/// whichever brings a valid one first; then shuts the listener down. A redirect or a pasted
/// address with the state but a code not of GitHub's form gives the `code` step's failed report
/// from `facts`, and the phase keeps waiting. `None` when the listener stopped before a code came.
async fn code_phase(
    listener: TcpListener,
    state: String,
    port: u16,
    page: String,
    lines: &mut Lines,
    stderr: &mut (dyn Write + Send),
    facts: &Facts,
) -> Option<ManifestCode> {
    let (codes, mut received) = mpsc::unbounded_channel();
    let (malformed, mut bad_codes) = mpsc::unbounded_channel();
    let shared = Arc::new(Page {
        state: state.clone(),
        port,
        page,
        codes,
        malformed,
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
            Some(()) = bad_codes.recv() => {
                fail(stderr, Step::Code, Outcome::Malformed, facts, FAILED);
            }
            line = lines.next(), if !lines.ended => {
                let Some(line) = line else {
                    continue;
                };
                match pasted(&line, &state) {
                    Pasted::Code(code) => break Some(code),
                    Pasted::Blank => {}
                    Pasted::NotCode => tell(stderr, "not a redirect address or code"),
                    Pasted::Mismatch => tell(stderr, "state does not match"),
                    Pasted::Malformed => {
                        fail(stderr, Step::Code, Outcome::Malformed, facts, FAILED);
                    }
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
async fn serve_page(AxumState(page): AxumState<Arc<Page>>) -> Html<String> {
    Html(page.page.clone())
}

/// `GET /callback`: GitHub's redirect, with exactly one `code` and the page's `state`, on a
/// loopback Host of the listener's port. The first valid one goes to the code phase; one with
/// the state but a malformed code is reported there.
async fn callback(
    AxumState(page): AxumState<Arc<Page>>,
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
        let _ = page.malformed.send(());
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
    /// A redirect address with the state, whose code is not of GitHub's form.
    Malformed,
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
    ManifestCode::new(code).map_or(Pasted::Malformed, Pasted::Code)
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

/// Writes each of `values` as a new version of its entry in `tx`, and commits.
async fn write_secrets(
    tx: PgTx,
    store: &PgSecretStore,
    values: &[(SecretRef, SecretBytes)],
) -> Result<(), SecretStoreError> {
    for (entry, value) in values {
        store.write(&tx, entry, value.expose()).await?;
    }
    tx.commit().await.map_err(SecretStoreError::Tx)
}

/// Runs `attempt` until it succeeds: up to [`WRITE_RETRIES`] more times, `wait` apart, and then
/// once more on each line `lines` gives, with `failed` told why before each wait for a line.
/// False at end of input. A write that may have committed is simply written again, which adds a
/// newer version of the same value.
pub(crate) async fn write_with_retries<F, Fut, E>(
    mut attempt: F,
    lines: &mut Lines,
    mut failed: impl FnMut(&E),
    wait: Duration,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), E>>,
    E: Error + 'static,
{
    loop {
        let mut tries = 0;
        let error = loop {
            match attempt().await {
                Ok(()) => return true,
                Err(error) if tries == WRITE_RETRIES => break error,
                Err(_) => {
                    tries += 1;
                    tokio::time::sleep(wait).await;
                }
            }
        };
        failed(&error);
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

/// Step 5: the settings steps for the sign-in App `app`, then a device-code request on each line
/// until one succeeds.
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

    use mintswarm_domain::project::AppRole;
    use tokio::sync::mpsc;

    use mintswarm_github::app_creation::{Facts, Step};

    use super::{
        AppBlock, Entries, FAILED, Input, InsertError, Lines, Pasted, Phase, REFUSED,
        code_and_state, insert_app, pasted, same, stopped, write_with_retries,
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
            |_: &Down| stderr.push(b'x'),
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
        let mut failures = 0;
        let value = "kept-value-0123";
        let stored = write_with_retries(
            || {
                tries.set(tries.get() + 1);
                let _kept = value;
                std::future::ready(Err::<(), _>(Down))
            },
            &mut lines,
            |_: &Down| failures += 1,
            Duration::ZERO,
        )
        .await;
        assert!(!stored);
        // Four tries, then four more after the one Enter, each four told once.
        assert_eq!(tries.get(), 8);
        assert_eq!(failures, 2);
    }

    #[test]
    fn a_stop_gives_the_stopped_report_of_its_step() {
        let at = |step, code| Phase::At {
            step,
            facts: Box::new(Facts::new("mintswarm-acme")),
            code,
            written: Vec::new(),
        };
        let (lines, code) = stopped(at(Step::Manifest, REFUSED));
        assert_eq!(code, REFUSED);
        assert_eq!(
            lines[0],
            "manifest: failed: stopped before GitHub's form was shown (stopped by a signal)"
        );
        assert_eq!(lines[1], "on GitHub: nothing was created");
        let (lines, code) = stopped(at(Step::Redirect, FAILED));
        assert_eq!(code, FAILED);
        assert_eq!(
            lines[0],
            "redirect: failed: no redirect came from GitHub (stopped by a signal)"
        );
        assert_eq!(lines.len(), 4, "{lines:?}");
        let (lines, code) = stopped(Phase::At {
            step: Step::Page,
            facts: Box::new(Facts::new("mintswarm-acme-keeper")),
            code: FAILED,
            written: vec![AppRole::SignIn],
        });
        assert_eq!(code, FAILED);
        assert_eq!(
            lines.last().map(String::as_str),
            Some(
                "this run wrote apps.sign-in; a rerun creates only the Apps whose apps entry is \
                 not set"
            )
        );
        let (lines, code) = stopped(Phase::Walk("mintswarm-acme".to_owned()));
        assert_eq!(code, FAILED);
        assert_eq!(
            lines,
            [
                "stopped by a signal: mintswarm-acme is stored, but Device Flow is unconfirmed; run setup apps again to finish"
            ]
        );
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
        assert!(matches!(
            pasted(
                "http://127.0.0.1:8765/callback?code=a%2Fb&state=st4te",
                state
            ),
            Pasted::Malformed
        ));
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
}
