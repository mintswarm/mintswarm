//! A stateful fake GitHub over a local bare repository, for tests that run several processes
//! against GitHub in an order no script can fix. It serves the REST calls of the memory chain and
//! the setup step, the commit and tree reads a changes bundle's object source makes, each App's
//! own hook configuration, the device flow on its web base, and git smart HTTP over TLS, each on
//! its own loopback listener, on a runtime thread of its own.
//!
//! Branches live only in the bare repository, read and written with `git`, so the git host and
//! the git data API see one truth. Installation tokens are minted only for a JWT signed by a key
//! a test registered, and a git request is served only with a token the fake minted. Only the
//! request forms GitHub documents are accepted; any other form is answered 422.
//!
//! The github tests reach it as `mintswarm_github::test_fixtures::fake_github`, through the
//! crate's own `test-fixtures` dev-dependency, and other crates' tests the same way.

mod api;
mod auth;
mod git;
mod web;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use jsonwebtoken::DecodingKey;
use serde_json::Value;
use tokio::sync::oneshot;

use crate::rulesets::Ruleset;

/// The largest request body the fake reads, a git pack included.
const BODY_LIMIT: usize = 64 * 1024 * 1024;

/// An App a test registers with the fake.
#[derive(Clone, Debug)]
pub struct FakeApp {
    /// The App's numeric id, one possible `iss` of its JWTs.
    pub app_id: u64,
    /// The App's client id, the other possible `iss` of its JWTs, and the `client_id` of its
    /// device flow.
    pub client_id: String,
    /// The App's slug.
    pub slug: String,
    /// The App's public key in PEM, which verifies its JWTs; an App without one mints nothing.
    pub public_key_pem: Option<Vec<u8>>,
    /// The App's installation on the fake's repository, if it is installed there.
    pub installation: Option<FakeInstallation>,
}

/// An App's installation on the fake's repository.
#[derive(Clone, Debug)]
pub struct FakeInstallation {
    /// The installation id.
    pub id: u64,
    /// What the installation grants, each permission by name with its level (`read`, `write`
    /// or `admin`).
    pub permissions: BTreeMap<String, String>,
}

/// An App's own webhook configuration, as `GET` and `PATCH /app/hook/config` serve it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeHook {
    /// The URL GitHub would post the App's webhooks to, empty when none is set.
    pub url: String,
    /// The payload's media type, `json` or `form`.
    pub content_type: String,
    /// `"0"` or `"1"`.
    pub insecure_ssl: String,
    /// The webhook secret, `None` when none is set; the API answers it masked.
    pub secret: Option<String>,
}

impl Default for FakeHook {
    /// A hook never configured: no URL, `json`, `"0"` and no secret.
    fn default() -> Self {
        Self {
            url: String::new(),
            content_type: "json".to_owned(),
            insecure_ssl: "0".to_owned(),
            secret: None,
        }
    }
}

/// A pull request opened through the fake's API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePull {
    /// Its number.
    pub number: u64,
    /// The head branch, without an owner.
    pub head: String,
    /// The base branch.
    pub base: String,
    /// Its title.
    pub title: String,
    /// Whether it is a draft.
    pub draft: bool,
}

/// What a [`FakeGitHub`] is started from: its directory, repository and registered Apps.
#[derive(Debug)]
pub struct FakeGitHubBuilder {
    dir: PathBuf,
    owner: String,
    repo: String,
    apps: Vec<FakeApp>,
    hooks: HashMap<u64, FakeHook>,
}

impl FakeGitHubBuilder {
    /// Seeds the hook configuration of the App `app_id`, which otherwise starts as
    /// [`FakeHook::default`].
    #[must_use]
    pub fn hook(mut self, app_id: u64, hook: FakeHook) -> Self {
        self.hooks.insert(app_id, hook);
        self
    }

    /// Registers `app`.
    #[must_use]
    pub fn app(mut self, app: FakeApp) -> Self {
        self.apps.push(app);
        self
    }

    /// Starts the fake: an empty bare repository at `repos/<owner>/<repo>.git`, a root and leaf
    /// certificate under `certs`, a home for its `git` children under `home`, all in the
    /// builder's directory, and its three listeners on `127.0.0.1`. It returns once the three
    /// ports are known.
    ///
    /// # Errors
    ///
    /// A directory, a `git` or `openssl` run, a listener or a registered public key that fails.
    pub fn start(self) -> io::Result<FakeGitHub> {
        let mut keys = Vec::with_capacity(self.apps.len());
        for app in &self.apps {
            keys.push(match &app.public_key_pem {
                Some(pem) => Some(DecodingKey::from_rsa_pem(pem).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "not an RSA public key")
                })?),
                None => None,
            });
        }
        let project_root = self.dir.join("repos");
        let git_dir = project_root
            .join(&self.owner)
            .join(format!("{}.git", self.repo));
        let certs = self.dir.join("certs");
        let home = self.dir.join("home");
        for dir in [&git_dir, &certs, &home] {
            std::fs::create_dir_all(dir)?;
        }
        let shared_git = GitEnv {
            home: home.clone(),
            git_dir: git_dir.clone(),
        };
        let init = shared_git
            .command()
            .args(["init", "--bare", "--quiet"])
            .arg(&git_dir)
            .output()?;
        if !init.status.success() {
            return Err(io::Error::other("git init --bare failed"));
        }
        git::generate_certificates(&certs)?;
        let tls = git::server_config(&certs)?;

        let bind = || -> io::Result<std::net::TcpListener> {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            listener.set_nonblocking(true)?;
            Ok(listener)
        };
        let (api, web, git) = (bind()?, bind()?, bind()?);
        let api_port = api.local_addr()?.port();
        let web_port = web.local_addr()?.port();
        let git_port = git.local_addr()?.port();

        let shared = Arc::new(Shared {
            owner: self.owner,
            repo: self.repo,
            apps: self.apps.into_iter().zip(keys).collect(),
            web_base: format!("http://127.0.0.1:{web_port}"),
            project_root,
            certs,
            git: shared_git,
            state: Mutex::new(State {
                hooks: self.hooks,
                ..State::default()
            }),
        });

        let (stop, stopped) = oneshot::channel::<()>();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let served = Arc::clone(&shared);
        let thread = std::thread::spawn(move || {
            runtime.block_on(async move {
                let routers = [
                    Router::new()
                        .fallback(api::handle)
                        .with_state(Arc::clone(&served)),
                    Router::new()
                        .fallback(web::handle)
                        .with_state(Arc::clone(&served)),
                ];
                for (listener, router) in [api, web].into_iter().zip(routers) {
                    if let Ok(listener) = tokio::net::TcpListener::from_std(listener) {
                        tokio::spawn(async move {
                            let _ = axum::serve(listener, router).await;
                        });
                    }
                }
                if let Ok(listener) = tokio::net::TcpListener::from_std(git) {
                    let router = Router::new()
                        .fallback(git::handle)
                        .with_state(Arc::clone(&served));
                    let listener = git::TlsListener::new(listener, tls);
                    tokio::spawn(async move {
                        let _ = axum::serve(listener, router).await;
                    });
                }
                let _ = stopped.await;
            });
            runtime.shutdown_timeout(Duration::from_secs(1));
        });
        Ok(FakeGitHub {
            shared,
            api_port,
            web_port,
            git_port,
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

/// A running fake GitHub. It stops when dropped; its directory stays, the caller's to remove.
#[derive(Debug)]
pub struct FakeGitHub {
    shared: Arc<Shared>,
    api_port: u16,
    web_port: u16,
    git_port: u16,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeGitHub {
    /// A builder for a fake serving `owner_repo` (`owner/repo`) from `dir`, an empty directory
    /// the caller owns and keeps while the fake runs.
    ///
    /// # Panics
    ///
    /// If `owner_repo` is not `owner/repo`.
    pub fn builder(dir: &Path, owner_repo: &str) -> FakeGitHubBuilder {
        let (owner, repo) = owner_repo
            .split_once('/')
            .filter(|(owner, repo)| !owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
            .expect("the fake's repository is owner/repo");
        FakeGitHubBuilder {
            dir: dir.to_owned(),
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            apps: Vec::new(),
            hooks: HashMap::new(),
        }
    }

    /// The REST API's base: `http://127.0.0.1:<port>`.
    pub fn api_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.api_port)
    }

    /// The web base the device flow is on: `http://127.0.0.1:<port>`.
    pub fn web_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.web_port)
    }

    /// The git host: `localhost:<port>`, served over TLS.
    pub fn git_host(&self) -> String {
        format!("localhost:{}", self.git_port)
    }

    /// The repository's git URL: `https://localhost:<port>/<owner>/<repo>.git`.
    pub fn repo_url(&self) -> String {
        format!(
            "https://{}/{}/{}.git",
            self.git_host(),
            self.shared.owner,
            self.shared.repo
        )
    }

    /// The generated root that signed the git host's certificate, in PEM.
    pub fn root(&self) -> PathBuf {
        self.shared.certs.join("root.pem")
    }

    /// The bare repository.
    pub fn git_dir(&self) -> PathBuf {
        self.shared.git.git_dir.clone()
    }

    /// The commit `branch` is at in the bare repository, if it exists.
    pub fn branch(&self, name: &str) -> Option<String> {
        self.shared
            .git
            .rev_parse_sync(&format!("refs/heads/{name}^{{commit}}"))
    }

    /// The tree of `branch`'s commit, if the branch exists.
    pub fn tree_of(&self, name: &str) -> Option<String> {
        self.shared
            .git
            .rev_parse_sync(&format!("refs/heads/{name}^{{tree}}"))
    }

    /// The rulesets created through the API, each with its id, in creation order.
    pub fn rulesets(&self) -> Vec<(u64, Ruleset)> {
        self.shared
            .state()
            .rulesets
            .iter()
            .map(|stored| (stored.id, stored.ruleset.clone()))
            .collect()
    }

    /// The pull requests opened through the API, in order.
    pub fn pulls(&self) -> Vec<FakePull> {
        self.shared.state().pulls.clone()
    }

    /// How many installation tokens the fake minted.
    pub fn minted(&self) -> usize {
        self.shared.state().minted
    }

    /// How many requests the API answered 201 for a commit, a ref, a ruleset or a pull request.
    pub fn writes(&self) -> usize {
        self.shared.state().writes
    }

    /// The hook configuration of the App `app_id`: the seeded or last written one, or `None`
    /// when it was neither seeded nor written.
    pub fn hook(&self, app_id: u64) -> Option<FakeHook> {
        self.shared.state().hooks.get(&app_id).cloned()
    }

    /// The method and path of every request the REST API received, in order.
    pub fn api_requests(&self) -> Vec<(String, String)> {
        self.shared.state().api_requests.clone()
    }

    /// How many git HTTP requests reached the git host's handler.
    pub fn git_requests(&self) -> usize {
        self.shared.state().git_requests
    }
}

impl Drop for FakeGitHub {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What the three listeners share: the repository, the registered Apps and the state.
struct Shared {
    owner: String,
    repo: String,
    /// Each registered App with its parsed public key, if it has one.
    apps: Vec<(FakeApp, Option<DecodingKey>)>,
    web_base: String,
    /// The directory `git http-backend` serves repositories from.
    project_root: PathBuf,
    certs: PathBuf,
    git: GitEnv,
    state: Mutex<State>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("owner", &self.owner)
            .field("repo", &self.repo)
            .field("web_base", &self.web_base)
            .field("git", &self.git)
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `owner/repo`.
    fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// Whether `owner` and `repo` name the fake's repository, as GitHub matches names.
    fn is_repo(&self, owner: &str, repo: &str) -> bool {
        owner.eq_ignore_ascii_case(&self.owner) && repo.eq_ignore_ascii_case(&self.repo)
    }

    /// The installation registered with id `id`, with the index of its App.
    fn installation(&self, id: u64) -> Option<(usize, &FakeInstallation)> {
        self.apps.iter().enumerate().find_map(|(index, (app, _))| {
            app.installation
                .as_ref()
                .filter(|installation| installation.id == id)
                .map(|installation| (index, installation))
        })
    }
}

/// The fake's mutable state. Branches are not here: they live in the bare repository.
#[derive(Debug, Default)]
struct State {
    /// Each installation token minted, by token.
    tokens: HashMap<String, auth::InstallationGrant>,
    /// Each user token the device flow granted, by token, with the index of its App.
    user_tokens: HashMap<String, usize>,
    /// Each device flow started, by device code.
    devices: HashMap<String, web::Device>,
    rulesets: Vec<StoredRuleset>,
    pulls: Vec<FakePull>,
    /// Each App's hook configuration, by App id, once seeded or written.
    hooks: HashMap<u64, FakeHook>,
    /// The method and path of every REST request, in order.
    api_requests: Vec<(String, String)>,
    /// The counter behind every generated token and code.
    serial: u64,
    minted: usize,
    writes: usize,
    git_requests: usize,
}

impl State {
    /// A new 36-digit hexadecimal string, distinct from every earlier one.
    fn fresh_hex(&mut self) -> String {
        use sha2::{Digest, Sha256};
        self.serial += 1;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let digest = Sha256::digest(format!("{}:{now}", self.serial));
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        hex[..36].to_owned()
    }
}

/// A ruleset as created: its id and its body as stored.
#[derive(Debug)]
struct StoredRuleset {
    id: u64,
    ruleset: Ruleset,
}

/// How the fake runs `git` on its bare repository: with no inherited environment but `PATH`, its
/// own home, and no system or global config.
#[derive(Debug)]
struct GitEnv {
    home: PathBuf,
    git_dir: PathBuf,
}

impl GitEnv {
    /// `git` with the fake's environment, not yet tied to the repository.
    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        command
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(std::process::Stdio::null());
        command
    }

    /// The asynchronous `git` with the fake's environment, run in the bare repository.
    fn tokio_command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::from(self.command());
        command.arg("--git-dir").arg(&self.git_dir);
        command
    }

    /// The object `revision` names, from a test thread.
    fn rev_parse_sync(&self, revision: &str) -> Option<String> {
        let output = self
            .command()
            .arg("--git-dir")
            .arg(&self.git_dir)
            .args(["rev-parse", "--verify", "--quiet", revision])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

/// A JSON response with `status`.
fn json(status: StatusCode, body: &Value) -> Response {
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

/// A refused request's response, boxed so that results carrying it stay small.
type Refused = Box<Response>;

/// An error response with `status` and GitHub's `message` body.
fn refuse(status: StatusCode, message: &str) -> Response {
    json(status, &serde_json::json!({ "message": message }))
}

/// `text` with each `%XX` decoded, and each `+` read as a space when `plus` is set, as a form
/// body or a query string holds it; `None` for an invalid escape or a result that is not UTF-8.
fn percent_decode(text: &str, plus: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' => {
                let hex = text.get(at + 1..at + 3)?;
                decoded.push(u8::from_str_radix(hex, 16).ok()?);
                at += 3;
            }
            b'+' if plus => {
                decoded.push(b' ');
                at += 1;
            }
            byte => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

/// The `key=value` pairs of a query string or form body, decoded; `None` if any does not decode.
fn pairs(text: &str) -> Option<Vec<(String, String)>> {
    text.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((percent_decode(key, true)?, percent_decode(value, true)?))
        })
        .collect()
}

/// Whether `text` is a full lowercase 40-digit hexadecimal object id.
fn is_sha(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The Unix time now.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
