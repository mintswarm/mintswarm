//! Shared test support: a scripted GitHub that serves a [`World`] by method and path and records
//! every request, a throwaway RSA key made with `openssl`, signed deliveries, a settable clock,
//! a capturing `tracing` subscriber and `oneshot` helpers over the board's router.
#![allow(
    dead_code,
    reason = "each test crate uses a different part of the shared support"
)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_board::Running;
use mintswarm_board::config::Config;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_github::Clock;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// The string put in every title, body, comment and login the fixtures hold.
pub const MARKER: &str = "MARKER-7f3a-untrusted";

/// A login holding [`MARKER`].
pub const MARKER_LOGIN: &str = "MARKER-7f3a-login";

/// Every listed issue's title: a Conventional Commits prefix, a name, then [`MARKER`] past the
/// cut, so the cut title shows and the marker never does.
pub const TITLE: &str = "feat(core): Read-only board service and then MARKER-7f3a-untrusted";

/// [`TITLE`] as the board shows it.
pub const TITLE_CUT: &str = "Read-only board service";

/// The board's repository.
pub const REPO: &str = "octo/board";

/// The installation the scripted GitHub names.
pub const INSTALLATION: u64 = 77;

/// The token mint, the one request that is not a GET.
pub const MINT: &str = "/app/installations/77/access_tokens";

/// The time the tests start at.
pub const NOW: u64 = 1_800_000_000;

/// The poll interval the tests use, long enough that no poll fires during a test.
pub const POLL_SECS: u64 = 3600;

/// The open labelled listing's key.
pub const OPEN_LISTING: &str = "GET /repos/octo/board/issues?state=open&labels=mintswarm";

/// `secs` as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn time(secs: u64) -> String {
    format_utc_seconds(secs)
}

// ---------------------------------------------------------------------------------------------
// The world the scripted GitHub serves.

/// An issue.
#[derive(Clone, Debug)]
pub struct Issue {
    pub number: u64,
    pub open: bool,
    /// Whether it carries the `mintswarm` label.
    pub labelled: bool,
    /// Further labels, such as `component:core`.
    pub labels: Vec<String>,
    pub person_assigned: bool,
    pub updated_at: u64,
    pub closed_at: Option<u64>,
    pub state: Option<String>,
    pub short_title: Option<String>,
    pub parent: Option<u64>,
    /// Its blockers in the board's repository; each one's state is its own issue's.
    pub blockers: Vec<u64>,
    /// Its sub-issue summary: `(total, completed)`.
    pub children: (u64, u64),
}

impl Issue {
    /// An open, labelled issue with no state, updated at [`NOW`].
    pub fn new(number: u64) -> Self {
        Self {
            number,
            open: true,
            labelled: true,
            labels: Vec::new(),
            person_assigned: false,
            updated_at: NOW,
            closed_at: None,
            state: None,
            short_title: None,
            parent: None,
            blockers: Vec::new(),
            children: (0, 0),
        }
    }

    #[must_use]
    pub fn state(mut self, state: &str) -> Self {
        self.state = Some(state.to_owned());
        self
    }

    #[must_use]
    pub fn unlabelled(mut self) -> Self {
        self.labelled = false;
        self
    }

    #[must_use]
    pub fn closed(mut self, at: u64) -> Self {
        self.open = false;
        self.closed_at = Some(at);
        self.updated_at = at;
        self
    }
}

/// A pull request.
#[derive(Clone, Debug)]
pub struct Pull {
    pub number: u64,
    pub head: String,
    pub open: bool,
    pub draft: bool,
    pub merged_at: Option<u64>,
    pub closed_at: Option<u64>,
    pub updated_at: u64,
    /// Its reviews' states, such as `APPROVED` or `PENDING`.
    pub reviews: Vec<String>,
    /// Its head's check runs.
    pub checks: Vec<Run>,
    /// GitHub's `mergeable`: `None` while it computes it.
    pub mergeable: Option<bool>,
}

impl Pull {
    /// An open pull request from `head`, updated at [`NOW`], with no reviews.
    pub fn new(number: u64, head: &str) -> Self {
        Self {
            number,
            head: head.to_owned(),
            open: true,
            draft: false,
            merged_at: None,
            closed_at: None,
            updated_at: NOW,
            reviews: Vec::new(),
            checks: Vec::new(),
            mergeable: Some(true),
        }
    }

    /// Its head commit: the number, zero-padded to 40 digits.
    pub fn sha(&self) -> String {
        format!("{:040}", self.number)
    }

    /// Check runs on its head by `github-actions`, named `check <n>` by their place: `done`
    /// completed with `conclusion` and `running` still in progress.
    #[must_use]
    pub fn runs(mut self, done: &[&str], running: usize) -> Self {
        self.checks = done
            .iter()
            .map(|conclusion| ("completed", Some(*conclusion)))
            .chain((0..running).map(|_| ("in_progress", None)))
            .enumerate()
            .map(|(at, (status, conclusion))| Run {
                name: format!("check {at}"),
                app: "github-actions".to_owned(),
                status: status.to_owned(),
                conclusion: conclusion.map(str::to_owned),
            })
            .collect();
        self
    }

    /// One more check run on its head, named `name` and made by [`KEEPER_APP`].
    #[must_use]
    pub fn keeper_run(mut self, name: &str, status: &str, conclusion: Option<&str>) -> Self {
        self.checks.push(Run {
            name: name.to_owned(),
            app: KEEPER_APP.to_owned(),
            status: status.to_owned(),
            conclusion: conclusion.map(str::to_owned),
        });
        self
    }

    #[must_use]
    pub fn closed(mut self, at: u64) -> Self {
        self.open = false;
        self.closed_at = Some(at);
        self.updated_at = at;
        self
    }

    #[must_use]
    pub fn merged(mut self, at: u64) -> Self {
        self = self.closed(at);
        self.merged_at = Some(at);
        self
    }

    #[must_use]
    pub fn reviews(mut self, states: &[&str]) -> Self {
        self.reviews = states.iter().map(|state| (*state).to_owned()).collect();
        self
    }
}

/// One check run on a pull request's head.
#[derive(Clone, Debug)]
pub struct Run {
    pub name: String,
    /// The slug of the App that made it.
    pub app: String,
    /// For example `completed` or `in_progress`.
    pub status: String,
    pub conclusion: Option<String>,
}

/// The keeper App's slug the test configs name.
pub const KEEPER_APP: &str = "mintswarm-dev-keeper";

/// The repository's default branch.
pub const DEFAULT_BRANCH: &str = "master";

/// The head commit of [`DEFAULT_BRANCH`].
pub const DEFAULT_HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

/// The smallest repository config the loader accepts, with the merge row trusting
/// [`KEEPER_APP`] and requiring `required`, and the components `core` and `docs` labelled
/// `component:{name}`.
pub fn repo_config(required: &[&str]) -> String {
    labelled_config(
        required,
        "    source: labels\n    label: \"component:{name}\"\n",
        &["core", "docs"],
    )
}

/// [`repo_config`] with the `tracker.components` block `components`, indented under it, and the
/// components `names`.
pub fn labelled_config(required: &[&str], components: &str, names: &[&str]) -> String {
    let required = required
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let names: String = names
        .iter()
        .map(|name| format!("  {name}:\n    paths: [\"{name}/**\"]\n"))
        .collect();
    format!(
        "tracker:
  ingest:
    trusted:
      authors: [alice]
  actions:
    approve_plan:          {{ people: issue_owner, apps: [] }}
    approve_design:        {{ people: issue_owner, apps: [] }}
    approve_decomposition: {{ people: issue_owner, apps: [] }}
    approve_pr:            {{ people: codeowners,  apps: [] }}
    merge:                 {{ people: none, apps: [{KEEPER_APP}], required_checks: [{required}] }}
  components:
{components}components:
{names}pipeline:
  plan:
    approval:
      mode: human
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    mode: human
    footprint: {{ lines_factor: 1.5 }}
"
    )
}

/// `bytes` in standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (at, byte)| {
            word | u32::from(*byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            if at <= chunk.len() {
                out.push(char::from(
                    ALPHABET[(word >> (18 - 6 * at) & 0x3f) as usize],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The repository as the scripted GitHub shows it.
#[derive(Clone, Debug, Default)]
pub struct World {
    pub issues: Vec<Issue>,
    pub pulls: Vec<Pull>,
    /// The text of `.mintswarm/config.yaml` at [`DEFAULT_HEAD`]; absent when `None`.
    pub config: Option<String>,
}

impl World {
    pub fn with(issues: Vec<Issue>, pulls: Vec<Pull>) -> Self {
        Self {
            issues,
            pulls,
            config: None,
        }
    }

    /// The world with `config` as its repository config.
    #[must_use]
    pub fn config(mut self, config: &str) -> Self {
        self.config = Some(config.to_owned());
        self
    }

    pub fn issue(&mut self, number: u64) -> &mut Issue {
        self.issues
            .iter_mut()
            .find(|issue| issue.number == number)
            .expect("the world has no such issue")
    }

    pub fn pull(&mut self, number: u64) -> &mut Pull {
        self.pulls
            .iter_mut()
            .find(|pull| pull.number == number)
            .expect("the world has no such pull request")
    }

    fn open_of(&self, number: u64) -> bool {
        self.issues
            .iter()
            .find(|issue| issue.number == number)
            .is_none_or(|issue| issue.open)
    }

    /// Every route the world answers, by `METHOD path?query` without `per_page`, `page` and
    /// `since`.
    fn routes(&self) -> HashMap<String, (u16, Value)> {
        let repo = format!("/repos/{REPO}");
        let mut routes = HashMap::new();
        routes.insert(
            format!("GET {repo}/installation"),
            (200, json!({"id": INSTALLATION})),
        );
        let merged = self
            .pulls
            .iter()
            .filter(|pull| pull.merged_at.is_some())
            .count();
        routes.insert(
            format!("GET /search/issues?q=repo:{REPO}+is:pr+is:merged"),
            (200, json!({"total_count": merged, "items": []})),
        );
        routes.insert(
            format!("POST {MINT}"),
            (
                201,
                json!({"token": "ghs_board_test_token", "expires_at": "2099-01-01T00:00:00Z"}),
            ),
        );
        routes.insert(
            format!("GET {repo}"),
            (
                200,
                json!({"full_name": REPO, "default_branch": DEFAULT_BRANCH}),
            ),
        );
        routes.insert(
            format!("GET {repo}/branches/{DEFAULT_BRANCH}"),
            (
                200,
                json!({"name": DEFAULT_BRANCH, "commit": {"sha": DEFAULT_HEAD}}),
            ),
        );
        if let Some(config) = &self.config {
            routes.insert(
                format!("GET {repo}/contents/.mintswarm/config.yaml?ref={DEFAULT_HEAD}"),
                (
                    200,
                    json!({"type": "file", "encoding": "base64", "size": config.len(),
                           "path": ".mintswarm/config.yaml", "content": base64(config.as_bytes())}),
                ),
            );
        }
        let listing = |filter: &dyn Fn(&Issue) -> bool| {
            Value::Array(
                self.issues
                    .iter()
                    .filter(|issue| filter(issue))
                    .map(|issue| self.issue_json(issue))
                    .collect(),
            )
        };
        routes.insert(
            format!("GET {repo}/issues?state=open&labels=mintswarm"),
            (200, listing(&|issue| issue.labelled && issue.open)),
        );
        routes.insert(
            format!("GET {repo}/issues?state=all&labels=mintswarm"),
            (200, listing(&|issue| issue.labelled)),
        );
        routes.insert(
            format!("GET {repo}/issues?state=all"),
            (200, listing(&|_| true)),
        );
        for (state, open) in [("open", true), ("closed", false)] {
            let pulls = self
                .pulls
                .iter()
                .filter(|pull| pull.open == open)
                .map(pull_json)
                .collect();
            routes.insert(
                format!("GET {repo}/pulls?state={state}&sort=updated&direction=desc"),
                (200, Value::Array(pulls)),
            );
        }
        for issue in &self.issues {
            let path = format!("GET {repo}/issues/{}", issue.number);
            let mut values = Vec::new();
            if let Some(state) = &issue.state {
                values.push(json!({
                    "issue_field_id": 11,
                    "issue_field_name": "msw-state",
                    "single_select_option": {"id": 1, "name": state},
                }));
            }
            if let Some(title) = &issue.short_title {
                values.push(json!({
                    "issue_field_id": 12,
                    "issue_field_name": "msw-short-title",
                    "value": title,
                }));
            }
            routes.insert(
                format!("{path}/issue-field-values"),
                (200, Value::Array(values)),
            );
            if let Some(parent) = issue.parent {
                routes.insert(
                    format!("{path}/parent"),
                    (
                        200,
                        json!({"number": parent, "title": MARKER, "body": MARKER,
                               "user": {"login": MARKER_LOGIN, "type": "User"}}),
                    ),
                );
            }
            let blockers = issue
                .blockers
                .iter()
                .map(|number| {
                    json!({
                        "number": number,
                        "state": if self.open_of(*number) { "open" } else { "closed" },
                        "title": MARKER,
                        "body": MARKER,
                        "repository_url": format!("https://api.github.com/repos/{REPO}"),
                        "user": {"login": MARKER_LOGIN, "type": "User"},
                    })
                })
                .collect();
            routes.insert(
                format!("{path}/dependencies/blocked_by"),
                (200, Value::Array(blockers)),
            );
        }
        for pull in &self.pulls {
            routes.insert(
                format!("GET {repo}/pulls/{}", pull.number),
                (
                    200,
                    json!({
                        "number": pull.number,
                        "html_url": format!("https://github.com/octo/board/pull/{}", pull.number),
                        "title": MARKER,
                        "state": if pull.open { "open" } else { "closed" },
                        "draft": pull.draft,
                        "base": {"ref": "master"},
                        "head": {"ref": pull.head, "sha": pull.sha(), "repo": null},
                        "labels": [],
                        "mergeable": pull.mergeable,
                        "mergeable_state": match pull.mergeable {
                            Some(true) => "clean",
                            Some(false) => "dirty",
                            None => "unknown",
                        },
                        "merged": pull.merged_at.is_some(),
                        "merge_commit_sha": null,
                        "changed_files": 1,
                    }),
                ),
            );
            let runs = pull
                .checks
                .iter()
                .enumerate()
                .map(|(at, run)| {
                    json!({"id": 5000 + at, "name": run.name, "status": run.status,
                           "conclusion": run.conclusion, "app": {"slug": run.app},
                           "check_suite": {"id": 77}})
                })
                .collect::<Vec<_>>();
            routes.insert(
                format!("GET {repo}/commits/{}/check-runs?filter=latest", pull.sha()),
                (200, json!({"total_count": runs.len(), "check_runs": runs})),
            );
            let reviews = pull
                .reviews
                .iter()
                .enumerate()
                .map(|(at, state)| {
                    json!({
                        "id": 1000 + at,
                        "user": {"login": MARKER_LOGIN, "type": "User"},
                        "state": state,
                        "body": MARKER,
                        "submitted_at": if state == "PENDING" { Value::Null } else { json!(time(NOW)) },
                        "commit_id": "0123456789abcdef0123456789abcdef01234567",
                        "html_url": "https://github.com/octo/board/pull/1#review",
                    })
                })
                .collect();
            routes.insert(
                format!("GET {repo}/pulls/{}/reviews", pull.number),
                (200, Value::Array(reviews)),
            );
        }
        routes
    }

    fn issue_json(&self, issue: &Issue) -> Value {
        let mut labels = issue
            .labels
            .iter()
            .map(|name| json!({"name": name}))
            .collect::<Vec<_>>();
        if issue.labelled {
            labels.push(json!({"name": "mintswarm"}));
        }
        let mut assignees = vec![json!({"login": "helper[bot]", "type": "Bot"})];
        if issue.person_assigned {
            assignees.push(json!({"login": MARKER_LOGIN, "type": "User"}));
        }
        json!({
            "number": issue.number,
            "state": if issue.open { "open" } else { "closed" },
            "title": TITLE,
            "body": MARKER,
            "labels": labels,
            "assignees": assignees,
            "user": {"login": MARKER_LOGIN, "type": "User"},
            "updated_at": time(issue.updated_at),
            "closed_at": issue.closed_at.map(time),
            "issue_dependencies_summary": {"total_blocked_by": issue.blockers.len()},
            "sub_issues_summary": {"total": issue.children.0, "completed": issue.children.1},
        })
    }
}

fn pull_json(pull: &Pull) -> Value {
    json!({
        "number": pull.number,
        "state": if pull.open { "open" } else { "closed" },
        "draft": pull.draft,
        "title": MARKER,
        "body": MARKER,
        "user": {"login": MARKER_LOGIN, "type": "User"},
        "head": {"ref": pull.head, "sha": pull.sha()},
        "merged_at": pull.merged_at.map(time),
        "closed_at": pull.closed_at.map(time),
        "updated_at": time(pull.updated_at),
    })
}

// ---------------------------------------------------------------------------------------------
// The scripted GitHub.

/// A request the scripted GitHub received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    /// The whole query, `per_page` and `page` included.
    pub query: String,
    /// The body, as UTF-8 text; empty for a GET.
    pub body: String,
}

impl Recorded {
    /// `METHOD path`, without the query.
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// A path held back until it is released.
struct Hold {
    gate: Arc<Semaphore>,
    arrived: Arc<Notify>,
}

#[derive(Default)]
struct Inner {
    routes: Mutex<HashMap<String, (u16, Value)>>,
    requests: Mutex<Vec<Recorded>>,
    holds: Mutex<HashMap<String, Hold>>,
}

/// A scripted GitHub on `127.0.0.1:0`, answering from a [`World`] by method and path, with the
/// query's `per_page`, `page` and `since` dropped, and recording every request.
#[derive(Clone)]
pub struct GitHub {
    pub base: String,
    inner: Arc<Inner>,
}

impl GitHub {
    pub async fn start(world: &World) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("cannot bind the scripted GitHub");
        let base = format!(
            "http://{}",
            listener
                .local_addr()
                .expect("the scripted GitHub has no address")
        );
        let inner = Arc::new(Inner::default());
        let state = Arc::clone(&inner);
        let router = Router::new().fallback(move |request: Request| {
            let inner = Arc::clone(&state);
            async move { answer(&inner, request).await }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let github = Self { base, inner };
        github.set_world(world);
        github
    }

    /// Serves `world` from now on.
    pub fn set_world(&self, world: &World) {
        *self.inner.routes.lock().expect("poisoned") = world.routes();
    }

    /// Answers `key` (`METHOD path?query`, as the routes are keyed) with `status` and `body`.
    pub fn set_route(&self, key: &str, status: u16, body: Value) {
        self.inner
            .routes
            .lock()
            .expect("poisoned")
            .insert(key.to_owned(), (status, body));
    }

    /// Holds back the answers to `key` until [`Held::release`].
    pub fn hold(&self, key: &str) -> Held {
        let gate = Arc::new(Semaphore::new(0));
        let arrived = Arc::new(Notify::new());
        self.inner.holds.lock().expect("poisoned").insert(
            key.to_owned(),
            Hold {
                gate: Arc::clone(&gate),
                arrived: Arc::clone(&arrived),
            },
        );
        Held { gate, arrived }
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<Recorded> {
        self.inner.requests.lock().expect("poisoned").clone()
    }

    /// The requests after the first `from`.
    pub fn requests_since(&self, from: usize) -> Vec<Recorded> {
        self.requests().split_off(from)
    }
}

/// A held path: its answers wait until it is released.
pub struct Held {
    gate: Arc<Semaphore>,
    arrived: Arc<Notify>,
}

impl Held {
    /// Waits until a request for the path has arrived.
    pub async fn arrived(&self) {
        self.arrived.notified().await;
    }

    /// Lets every request for the path through, now and later.
    pub fn release(&self) {
        self.gate.close();
    }
}

/// `METHOD path?query` with `per_page`, `page` and `since` dropped from the query.
fn key(method: &str, path: &str, query: &str) -> String {
    let kept = query
        .split('&')
        .filter(|pair| {
            !pair.is_empty()
                && !["per_page=", "page=", "since="]
                    .iter()
                    .any(|name| pair.starts_with(name))
        })
        .collect::<Vec<_>>();
    if kept.is_empty() {
        format!("{method} {path}")
    } else {
        format!("{method} {path}?{}", kept.join("&"))
    }
}

async fn answer(inner: &Inner, request: Request) -> Response {
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let key = key(&method, &path, &query);
    let body = to_bytes(request.into_body(), usize::MAX)
        .await
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    inner.requests.lock().expect("poisoned").push(Recorded {
        method,
        path,
        query,
        body,
    });
    let hold = inner
        .holds
        .lock()
        .expect("poisoned")
        .get(&key)
        .map(|hold| (Arc::clone(&hold.gate), Arc::clone(&hold.arrived)));
    if let Some((gate, arrived)) = hold {
        arrived.notify_one();
        // A closed gate lets the request through.
        let _ = gate.acquire().await;
    }
    let route = inner.routes.lock().expect("poisoned").get(&key).cloned();
    let (status, body) = route.unwrap_or((404, json!({"message": "Not Found"})));
    (
        StatusCode::from_u16(status).expect("a scripted status is valid"),
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

// ---------------------------------------------------------------------------------------------
// Keys, signatures and time.

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
pub fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = tempfile::Builder::new()
            .prefix("mintswarm-board-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("cannot create a temporary directory");
        let path = dir.path().join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&path)
            .arg("2048")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key, and is missing");
        assert!(status.success(), "openssl genrsa failed");
        std::fs::read(&path).expect("cannot read the private key")
    })
}

/// `sha256=<hex>`, the HMAC-SHA256 of `body` under `secret`.
pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes keys of any length");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("sha256={hex}")
}

/// A clock the test sets.
#[derive(Clone)]
pub struct TestClock(Arc<AtomicU64>);

impl TestClock {
    pub fn new(now: u64) -> Self {
        Self(Arc::new(AtomicU64::new(now)))
    }

    pub fn set(&self, now: u64) {
        self.0.store(now, Ordering::SeqCst);
    }

    pub fn clock(&self) -> Clock {
        let now = Arc::clone(&self.0);
        Clock::from_fn(move || now.load(Ordering::SeqCst))
    }
}

// ---------------------------------------------------------------------------------------------
// The board under test.

/// A board against a scripted GitHub.
pub struct Board {
    pub github: GitHub,
    pub clock: TestClock,
    pub running: Running,
    pub secret: Option<String>,
}

/// The configuration of a board against the scripted GitHub, polling every [`POLL_SECS`].
pub fn config(secret: Option<&str>) -> Config {
    let mut vars = vec![
        ("BOARD_REPO", REPO.as_bytes().to_vec()),
        ("BOARD_APP_ID", b"1".to_vec()),
        ("BOARD_APP_KEY", private_key().to_vec()),
        ("BOARD_POLL_SECS", POLL_SECS.to_string().into_bytes()),
    ];
    if let Some(secret) = secret {
        vars.push(("BOARD_WEBHOOK_SECRET", secret.as_bytes().to_vec()));
    }
    Config::from_vars(vars.into_iter().map(|(name, value)| {
        (
            OsString::from(name),
            OsString::from(String::from_utf8(value).expect("test values are UTF-8")),
        )
    }))
    .expect("the test configuration is valid")
}

impl Board {
    /// Starts a board serving `world`, with `secret` as its webhook secret, without waiting for
    /// its first refresh.
    pub async fn start(world: &World, secret: Option<&str>) -> Self {
        let github = GitHub::start(world).await;
        let clock = TestClock::new(NOW);
        let running = mintswarm_board::start(config(secret), &github.base, clock.clock())
            .expect("the board starts");
        Self {
            github,
            clock,
            running,
            secret: secret.map(str::to_owned),
        }
    }

    /// Starts a board serving `world` and waits for its first refresh.
    pub async fn ready(world: &World, secret: Option<&str>) -> Self {
        let board = Self::start(world, secret).await;
        board.running.handle.settled().await;
        board
    }

    /// Serves `world`, runs a full refresh at `now` and waits for it.
    pub async fn reconcile(&self, world: &World, now: u64) {
        self.github.set_world(world);
        self.clock.set(now);
        self.running.handle.reconcile_now();
        self.running.handle.settled().await;
    }

    /// `GET path`: the status, headers and body.
    pub async fn get(&self, path: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
        let request = Request::get(path)
            .body(Body::empty())
            .expect("a valid request");
        send(&self.running.router, request).await
    }

    /// The `/api/board` body as JSON.
    pub async fn view(&self) -> Value {
        let (status, _, body) = self.get("/api/board").await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).expect("the board is JSON")
    }

    /// Posts `body` to `/api/webhooks` as event `event`, signed with the board's secret.
    pub async fn deliver(&self, event: &str, body: &Value) -> (StatusCode, Vec<u8>) {
        let body = body.to_string().into_bytes();
        let signature = sign(
            self.secret
                .as_deref()
                .expect("the board has a webhook secret"),
            &body,
        );
        self.post_webhook(event, Some(&signature), body).await
    }

    /// Posts `body` to `/api/webhooks` as event `event` with `signature`, if any.
    pub async fn post_webhook(
        &self,
        event: &str,
        signature: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::post("/api/webhooks")
            .header("x-github-event", event)
            .header("x-github-delivery", "72d3162e-cc78-11e3-81ab-4c9367dc0958")
            .header("content-type", "application/json");
        if let Some(signature) = signature {
            request = request.header("x-hub-signature-256", signature);
        }
        let request = request.body(Body::from(body)).expect("a valid request");
        let (status, _, body) = send(&self.running.router, request).await;
        (status, body)
    }

    /// Delivers `event` and waits for the refresh it asks for.
    pub async fn deliver_settled(&self, event: &str, body: &Value) -> StatusCode {
        let (status, _) = self.deliver(event, body).await;
        self.running.handle.settled().await;
        status
    }
}

async fn send(router: &Router, request: Request) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers");
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the body reads");
    (status, headers, body.to_vec())
}

/// The item numbered `number` in `view`.
pub fn item(view: &Value, number: u64) -> Value {
    view["items"]
        .as_array()
        .expect("items is a list")
        .iter()
        .find(|item| item["number"] == number)
        .cloned()
        .unwrap_or_else(|| panic!("no item {number} in {view}"))
}

/// The numbers of `view`'s items.
pub fn numbers(view: &Value) -> Vec<u64> {
    view["items"]
        .as_array()
        .expect("items is a list")
        .iter()
        .map(|item| item["number"].as_u64().expect("a number"))
        .collect()
}

/// The events in `view` as `(kind, item)` pairs, oldest first.
pub fn kinds_of(view: &Value) -> Vec<(String, u64)> {
    view["events"]
        .as_array()
        .expect("events is a list")
        .iter()
        .map(|event| {
            (
                event["kind"].as_str().expect("a kind").to_owned(),
                event["item"].as_u64().expect("an item"),
            )
        })
        .collect()
}

/// The keys of `object`, sorted.
pub fn keys(object: &Value) -> Vec<String> {
    let mut keys = object
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    keys
}

/// `names` as sorted owned strings.
pub fn sorted(names: &[&str]) -> Vec<String> {
    let mut names = names
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

// ---------------------------------------------------------------------------------------------
// Deliveries.

fn repository() -> Value {
    json!({"full_name": REPO, "name": "board", "owner": {"login": "octo"}})
}

fn sender() -> Value {
    json!({"login": MARKER_LOGIN, "id": 5, "type": "User"})
}

fn issue_object(number: u64) -> Value {
    json!({
        "number": number,
        "title": MARKER,
        "body": MARKER,
        "html_url": format!("https://github.com/{REPO}/issues/{number}"),
        "user": {"login": MARKER_LOGIN, "type": "User"},
        "assignees": [{"login": MARKER_LOGIN, "type": "User"}],
    })
}

fn pull_object(number: u64) -> Value {
    json!({
        "number": number,
        "title": MARKER,
        "body": MARKER,
        "html_url": format!("https://github.com/{REPO}/pull/{number}"),
        "user": {"login": MARKER_LOGIN, "type": "User"},
    })
}

/// An `issues` delivery about `number`.
pub fn issues_delivery(action: &str, number: u64) -> Value {
    json!({"action": action, "issue": issue_object(number),
           "repository": repository(), "sender": sender()})
}

/// An `issue_comment` delivery on `number`.
pub fn comment_delivery(number: u64) -> Value {
    json!({"action": "created", "issue": issue_object(number),
           "comment": {"id": 9, "body": MARKER, "user": {"login": MARKER_LOGIN, "type": "User"}},
           "repository": repository(), "sender": sender()})
}

/// A `pull_request` delivery about `number`.
pub fn pull_delivery(action: &str, number: u64) -> Value {
    json!({"action": action, "pull_request": pull_object(number),
           "repository": repository(), "sender": sender()})
}

/// A `pull_request_review` delivery on `number`.
pub fn review_delivery(number: u64) -> Value {
    json!({"action": "submitted", "pull_request": pull_object(number),
           "review": {"id": 3, "state": "approved", "body": MARKER,
                      "user": {"login": MARKER_LOGIN, "type": "User"}},
           "repository": repository(), "sender": sender()})
}

/// A `sub_issues` delivery adding `child` to `parent`.
pub fn sub_issues_delivery(parent: u64, child: u64) -> Value {
    json!({"action": "sub_issue_added", "parent_issue": issue_object(parent),
           "sub_issue": issue_object(child), "repository": repository(), "sender": sender()})
}

/// An `issue_dependencies` delivery: `blocked` gains the blocker `blocking`.
pub fn dependency_delivery(blocked: u64, blocking: u64) -> Value {
    let mut blocking_issue = issue_object(blocking);
    blocking_issue["repository_url"] = json!(format!("https://api.github.com/repos/{REPO}"));
    json!({"action": "blocked_by_added", "blocked_issue": issue_object(blocked),
           "blocking_issue": blocking_issue, "repository": repository(), "sender": sender()})
}

// ---------------------------------------------------------------------------------------------
// A capturing subscriber.

/// A `tracing` subscriber that records every span and event, at every level, as one line each.
#[derive(Clone, Default)]
pub struct Capture {
    lines: Arc<Mutex<Vec<String>>>,
    next_id: Arc<AtomicU64>,
}

impl Capture {
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("poisoned").clone()
    }

    fn push(&self, line: String) {
        self.lines.lock().expect("poisoned").push(line);
    }
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push_str(&format!(" {}={value}", field.name()));
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut line = Line(format!("span {}", span.metadata().name()));
        span.record(&mut line);
        self.push(line.0);
        Id::from_u64(self.next_id.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        let mut line = Line(String::from("record"));
        values.record(&mut line);
        self.push(line.0);
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = Line(format!(
            "event {} {}",
            event.metadata().level(),
            event.metadata().target()
        ));
        event.record(&mut line);
        self.push(line.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}
