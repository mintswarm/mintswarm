//! The small synchronous GitHub REST client the `xref-verify` task writes and reads with.
//!
//! The run sees only the [`Transport`] and [`Clock`] traits, so its tests drive it against an
//! in-memory GitHub and a clock that advances when slept on. [`ReqwestTransport`] is the
//! production transport: async `reqwest` on its own current-thread `tokio` runtime.
//!
//! [`Client`] spaces writes (every request but a `GET`) one second apart on the clock. It
//! retries a request GitHub refuses for a rate limit (a 403 or 429 with `retry-after`, or with
//! `x-ratelimit-remaining: 0`), and a `GET` that meets a 5xx or a transport error, at most
//! [`RETRIES`] times.

use std::cell::Cell;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The gap between two content-creating writes.
pub const WRITE_GAP: Duration = Duration::from_secs(1);

/// How many times a rate-limited request is retried before the run fails.
pub const RETRIES: usize = 3;

/// The wait before retrying a `GET` that met a 5xx or a transport error.
pub const TRANSIENT_WAIT: Duration = Duration::from_secs(5);

/// The wait after a rate-limit refusal that names no `retry-after`.
pub const LIMIT_WAIT: Duration = Duration::from_secs(60);

/// The size of one timeline page; a full page is refused rather than read partially.
pub const TIMELINE_PAGE: usize = 100;

/// An HTTP method the client uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    /// The method's name on the wire.
    pub fn name(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

/// One response: its status, its headers (names in lower case) and its JSON body (`null` when
/// empty).
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Response {
    /// The value of the header `name` (lower case), if present.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Sends one request to the GitHub REST API. `path` starts with `/` and is relative to the
/// API's base URL. An error is a failure to exchange the request at all; any status GitHub
/// answers with is a response.
pub trait Transport {
    fn request(&self, method: Method, path: &str, body: Option<&Value>)
    -> Result<Response, String>;
}

/// The time since a fixed start, and a way to wait.
pub trait Clock {
    fn now(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}

/// The system's monotonic clock.
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// A clock that starts now.
    pub fn new() -> Self {
        SystemClock {
            start: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The production transport: `reqwest` on a current-thread runtime with every driver on,
/// sending the token as a bearer token.
pub struct ReqwestTransport {
    base: String,
    token: String,
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl ReqwestTransport {
    /// A transport for the API at `base` (for example `https://api.github.com`).
    pub fn new(base: &str, token: String) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start the HTTP runtime: {e}"))?;
        let http = reqwest::Client::builder()
            .user_agent("mintswarm-xtask")
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(ReqwestTransport {
            base: base.trim_end_matches('/').to_owned(),
            token,
            http,
            runtime,
        })
    }
}

impl Transport for ReqwestTransport {
    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response, String> {
        let wire = match method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        };
        let url = format!("{}{path}", self.base);
        self.runtime.block_on(async {
            let mut request = self
                .http
                .request(wire, &url)
                .bearer_auth(&self.token)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
            if let Some(body) = body {
                request = request
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body.to_string());
            }
            let response = request
                .send()
                .await
                .map_err(|e| format!("{} {path}: {e}", method.name()))?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    let value = value.to_str().ok()?;
                    Some((name.as_str().to_ascii_lowercase(), value.to_owned()))
                })
                .collect();
            let bytes = response
                .bytes()
                .await
                .map_err(|e| format!("{} {path}: {e}", method.name()))?;
            let body = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes)
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
            };
            Ok(Response {
                status,
                headers,
                body,
            })
        })
    }
}

/// A created issue or pull request: its number and its web URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub number: u64,
    pub html_url: String,
}

/// The typed calls the run makes, over a transport and a clock.
pub struct Client<'a> {
    transport: &'a dyn Transport,
    clock: &'a dyn Clock,
    last_write: Cell<Option<Duration>>,
}

impl<'a> Client<'a> {
    /// A client that has made no write yet.
    pub fn new(transport: &'a dyn Transport, clock: &'a dyn Clock) -> Self {
        Client {
            transport,
            clock,
            last_write: Cell::new(None),
        }
    }

    /// The clock the client paces and retries on.
    pub fn clock(&self) -> &'a dyn Clock {
        self.clock
    }

    /// Waits until a content-creating write may go out.
    fn pace(&self) {
        if let Some(last) = self.last_write.get() {
            let next = last + WRITE_GAP;
            let now = self.clock.now();
            if now < next {
                self.clock.sleep(next - now);
            }
        }
        self.last_write.set(Some(self.clock.now()));
    }

    /// Sends one request and returns the body of a 2xx response. A write (any method but `GET`)
    /// is paced. A rate-limit refusal is retried, and so is a `GET` that meets a 5xx or a
    /// transport error, each at most [`RETRIES`] times.
    fn call(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut retries = 0;
        loop {
            if method != Method::Get {
                self.pace();
            }
            let wait = match self.transport.request(method, path, body) {
                Ok(response) if (200..300).contains(&response.status) => return Ok(response.body),
                Ok(response) => match limit_wait(&response) {
                    Some(wait) => (wait, "still rate-limited".to_owned()),
                    None if method == Method::Get && response.status >= 500 => {
                        (TRANSIENT_WAIT, format!("status {}", response.status))
                    }
                    None => {
                        let message = response
                            .body
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        return Err(format!(
                            "{} {path}: status {}: {message}",
                            method.name(),
                            response.status
                        ));
                    }
                },
                Err(error) if method == Method::Get => (TRANSIENT_WAIT, error),
                Err(error) => return Err(error),
            };
            let (wait, last) = wait;
            if retries == RETRIES {
                return Err(format!(
                    "{} {path}: {last} after {RETRIES} retries",
                    method.name()
                ));
            }
            retries += 1;
            self.clock.sleep(wait);
        }
    }

    /// The repository `full_name` (`owner/repo`).
    pub fn repository(&self, full_name: &str) -> Result<Value, String> {
        self.call(Method::Get, &format!("/repos/{full_name}"), None)
    }

    /// Opens an issue on `repo`.
    pub fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<Created, String> {
        let reply = self.call(
            Method::Post,
            &format!("/repos/{repo}/issues"),
            Some(&json!({"title": title, "body": body})),
        )?;
        created(&reply, "issue")
    }

    /// Closes the issue `number` on `repo`.
    pub fn close_issue(&self, repo: &str, number: u64) -> Result<(), String> {
        self.call(
            Method::Patch,
            &format!("/repos/{repo}/issues/{number}"),
            Some(&json!({"state": "closed"})),
        )
        .map(drop)
    }

    /// Comments `body` on the issue `number` of `repo`.
    pub fn comment(&self, repo: &str, number: u64, body: &str) -> Result<(), String> {
        self.call(
            Method::Post,
            &format!("/repos/{repo}/issues/{number}/comments"),
            Some(&json!({"body": body})),
        )
        .map(drop)
    }

    /// The commit the branch `branch` of `repo` points at.
    pub fn branch_head(&self, repo: &str, branch: &str) -> Result<String, String> {
        let reply = self.call(
            Method::Get,
            &format!("/repos/{repo}/git/ref/heads/{branch}"),
            None,
        )?;
        string_at(&reply, &["object", "sha"], "ref")
    }

    /// The tree of the commit `sha` of `repo`.
    pub fn commit_tree(&self, repo: &str, sha: &str) -> Result<String, String> {
        let reply = self.call(
            Method::Get,
            &format!("/repos/{repo}/git/commits/{sha}"),
            None,
        )?;
        string_at(&reply, &["tree", "sha"], "commit")
    }

    /// A tree on `base_tree` with the one file `path` holding `content`.
    pub fn create_tree(
        &self,
        repo: &str,
        base_tree: &str,
        path: &str,
        content: &str,
    ) -> Result<String, String> {
        let reply = self.call(
            Method::Post,
            &format!("/repos/{repo}/git/trees"),
            Some(&json!({
                "base_tree": base_tree,
                "tree": [{"path": path, "mode": "100644", "type": "blob", "content": content}],
            })),
        )?;
        string_at(&reply, &["sha"], "tree")
    }

    /// A commit of `tree` on `parent` with `message`.
    pub fn create_commit(
        &self,
        repo: &str,
        message: &str,
        tree: &str,
        parent: &str,
    ) -> Result<String, String> {
        let reply = self.call(
            Method::Post,
            &format!("/repos/{repo}/git/commits"),
            Some(&json!({"message": message, "tree": tree, "parents": [parent]})),
        )?;
        string_at(&reply, &["sha"], "commit")
    }

    /// Creates the branch `branch` of `repo` at `sha`.
    pub fn create_branch(&self, repo: &str, branch: &str, sha: &str) -> Result<(), String> {
        self.call(
            Method::Post,
            &format!("/repos/{repo}/git/refs"),
            Some(&json!({"ref": format!("refs/heads/{branch}"), "sha": sha})),
        )
        .map(drop)
    }

    /// Deletes the branch `branch` of `repo`.
    pub fn delete_branch(&self, repo: &str, branch: &str) -> Result<(), String> {
        self.call(
            Method::Delete,
            &format!("/repos/{repo}/git/refs/heads/{branch}"),
            None,
        )
        .map(drop)
    }

    /// Opens a pull request on `repo` from its branch `head` into its branch `base`.
    pub fn create_pull(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        head: &str,
        base: &str,
    ) -> Result<Created, String> {
        let reply = self.call(
            Method::Post,
            &format!("/repos/{repo}/pulls"),
            Some(&json!({"title": title, "body": body, "head": head, "base": base})),
        )?;
        created(&reply, "pull request")
    }

    /// Closes the pull request `number` on `repo`.
    pub fn close_pull(&self, repo: &str, number: u64) -> Result<(), String> {
        self.call(
            Method::Patch,
            &format!("/repos/{repo}/pulls/{number}"),
            Some(&json!({"state": "closed"})),
        )
        .map(drop)
    }

    /// The timeline events of the issue `number` of `repo`, from one page.
    pub fn timeline(&self, repo: &str, number: u64) -> Result<Vec<Value>, String> {
        let path = format!("/repos/{repo}/issues/{number}/timeline?per_page={TIMELINE_PAGE}");
        let reply = self.call(Method::Get, &path, None)?;
        let Value::Array(events) = reply else {
            return Err(format!("GET {path}: the timeline is not a list"));
        };
        if events.len() >= TIMELINE_PAGE {
            return Err(format!(
                "GET {path}: the timeline fills a page of {TIMELINE_PAGE}; it is not read partially"
            ));
        }
        Ok(events)
    }
}

/// How long to wait before retrying a rate-limit refusal, or `None` when `response` is not one.
fn limit_wait(response: &Response) -> Option<Duration> {
    if response.status != 403 && response.status != 429 {
        return None;
    }
    if let Some(seconds) = response.header("retry-after") {
        return Some(
            seconds
                .trim()
                .parse()
                .map(Duration::from_secs)
                .unwrap_or(LIMIT_WAIT),
        );
    }
    (response.header("x-ratelimit-remaining") == Some("0")).then_some(LIMIT_WAIT)
}

/// The number and web URL of a created issue or pull request.
fn created(reply: &Value, what: &str) -> Result<Created, String> {
    let number = reply
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the created {what} has no number"))?;
    let html_url = string_at(reply, &["html_url"], what)?;
    Ok(Created { number, html_url })
}

/// The string at `keys` in `reply`.
fn string_at(reply: &Value, keys: &[&str], what: &str) -> Result<String, String> {
    keys.iter()
        .try_fold(reply, |value, key| value.get(key))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("the {what} reply has no {}", keys.join(".")))
}
