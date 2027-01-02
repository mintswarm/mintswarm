//! `mintswarm-server tool file-tickets` against a stateful fake GitHub and a migrated Postgres,
//! the plane settings at `--config` naming it: the config and its kinds come from the
//! `.mintswarm/config.yaml` GitHub serves at the base commit; the decomposition artefact is read
//! from the parent and held to the approval record's digest; the children are created with their
//! type and labels, linked as sub-issues and given their blocked-by links, every write with the
//! token the keeper minted in process for issues write; each link added stores one plane
//! `link_changed` fact on the parent or the blocked issue, appended in one transaction of its
//! own after the tracker writes, taking no lock but `facts_head`, and finishing beside job-log
//! appends without deadlock; a re-run creates nothing and stores nothing; a parent of another
//! type, a digest mismatch and a digest-only record without `--artefact` write nothing; a write
//! failing part-way ends `partial` with exit 3 and a second run completes it; a failed append
//! exits 4 and keeps the links; and no secret leaks on any path.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]
#![cfg(feature = "pg-tests")]

mod support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_core::facts::{DEFAULT_LOCK_WAIT, PgFacts};
use mintswarm_core::job_log::{NewEvent, PgJobLog, Source};
use mintswarm_core::migrations;
use mintswarm_core::mint::MintSource;
use mintswarm_core::plane;
use mintswarm_core::queue::JOB_QUEUE_LOCK_KEY;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::{LinkKind, LinkOp, ProvenanceKind, ProvenanceSource};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_github::RetryPolicy;
use mintswarm_server::records::RecordArgs;
use mintswarm_server::tool::file_tickets::{
    self, FACT_NOT_RECORDED, FAILED, PARTIAL, PARTIAL_FACT_NOT_RECORDED, REFUSED, Request,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{
    Home, KEEPER_SLUG, assert_no_leak, pem_body, private_key, put_plane_config, windows,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const REPO: &str = "octo/widgets";
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const PARENT: u64 = 7;
const WAIT: u64 = 100;
const RECORD_ID: u64 = 9001;
const ARTEFACT: u64 = 3;
const PREFIX: &str = "mintswarm-server tool file-tickets: ";
const DATE: &str = "Thu, 10 Dec 2026 12:00:00 GMT";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn record_url() -> String {
    format!("https://github.com/{REPO}/issues/{PARENT}#issuecomment-{RECORD_ID}")
}

fn setup_text() -> String {
    format!(
        "project: widgets\n\
         repositories:\n  - {{ repo_key: widgets, repo: {REPO}, work_branch: main }}\n\
         trackers:\n  - {{ tracker_key: issues, repo: {REPO}, mapping: default }}\n\
         locations:\n  definitions: {{ repo: {REPO}, ref: main, path: \".mintswarm\" }}\n  \
         settings: {{ repo: {REPO}, ref: main, path: \".mintswarm\" }}\n\
         memories: {{ backend: github-branch, repo: {REPO}, branch: mem }}\n\
         decision_tracker: issues\n"
    )
}

fn section(key: &str) -> String {
    format!(
        "### {key}\n\n#### Problem\n\nIt is needed.\n\n#### Suggested approach\n\n- Do it.\n\n\
         #### Non-goals\n\n- Nothing else.\n\n#### Acceptance criteria\n\n1. It is done.\n\n"
    )
}

/// Two children: `a` on core, and `b` on docs after `a`; a round adds two sub-issue links and
/// one blocked-by link.
fn decomposition() -> String {
    format!(
        "---\nstatus: complete\nartefact: decomposition\nquestions: []\nreason: \"\"\nchildren:\n  \
         - {{key: a, kind: implementation, title: \"feat(core): A\", components: [core], depends_on: []}}\n  \
         - {{key: b, kind: implementation, title: \"docs: B\", components: [docs], depends_on: [a]}}\n\
         related: []\n---\n# Decomposition: An example\n\n## Children\n\n{}{}## Coverage\n\nNone.\n",
        section("a"),
        section("b")
    )
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The keeper's `decomposition approved` record binding `sha`, in a binding list naming
/// artefact [`ARTEFACT`] when `listed`.
fn record_body(sha: &str, listed: bool) -> String {
    let list = if listed {
        format!("<!-- mintswarm: bindings\ndecomposition {sha} {ARTEFACT}\n-->\n")
    } else {
        String::new()
    };
    format!(
        "<!-- mintswarm: decomposition approved -->\n<!-- mintswarm: steer -->\n\
         <!-- mintswarm: answer 9000 -->\n\n**Decomposition approved** by `maintainer` at \
         `2026-12-10T10:00:00Z`.\n\n- Package: https://github.com/{REPO}/issues/{PARENT}#issuecomment-8999\n\
         - Decomposition sha256: {sha}\n{list}\nNote: none.\n"
    )
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A request the fake received.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: String,
    body: String,
}

/// The fake GitHub's state: issues by number, each parent's sub-issues, each issue's blockers,
/// the parent's comments and artefact, and every request.
#[derive(Default)]
struct State {
    issues: BTreeMap<u64, Value>,
    subs: BTreeMap<u64, Vec<u64>>,
    blockers: BTreeMap<u64, Vec<u64>>,
    comments: Vec<Value>,
    artefact: String,
    /// The issue create that is refused with a 403, counted from 1 over every run.
    refuse_create: Option<usize>,
    creates: usize,
    seen: Vec<Seen>,
}

type Reply = (u16, String);

fn issue_json(
    number: u64,
    title: &str,
    body: &str,
    kind: &str,
    labels: &[String],
    login: &str,
) -> Value {
    json!({
        "id": number * 1000, "number": number, "title": title, "body": body, "state": "open",
        "html_url": format!("https://github.com/{REPO}/issues/{number}"),
        "repository_url": format!("https://api.github.com/repos/{REPO}"),
        "user": {"login": login, "id": 5, "type": if login.ends_with("[bot]") { "Bot" } else { "User" }},
        "labels": labels.iter().map(|name| json!({"name": name})).collect::<Vec<_>>(),
        "type": {"id": 1, "name": kind},
        "created_at": "2026-12-10T09:00:00Z", "updated_at": "2026-12-10T09:00:00Z",
    })
}

impl State {
    fn handle(&mut self, method: &str, full: &str, body: &str) -> Reply {
        let (path, query) = full.split_once('?').unwrap_or((full, ""));
        let repo = format!("/repos/{REPO}");
        if method == "GET" && path == format!("{repo}/installation") {
            return (200, r#"{"id": 4242}"#.to_owned());
        }
        if method == "POST" && path == "/app/installations/4242/access_tokens" {
            let asked: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let permissions = asked.get("permissions").cloned().unwrap_or(json!({}));
            return (
                201,
                json!({"token": KEEPER_TOKEN, "expires_at": "2099-01-01T00:00:00Z",
                       "permissions": permissions})
                .to_string(),
            );
        }
        let Some(rest) = path.strip_prefix(&repo) else {
            return (404, r#"{"message": "Not Found"}"#.to_owned());
        };
        let not_found = (404, r#"{"message": "Not Found"}"#.to_owned());
        if let Some(file) = rest.strip_prefix("/contents/") {
            return if file == ".mintswarm/config.yaml" {
                (
                    200,
                    json!({"type": "file", "encoding": "base64", "size": REPO_CONFIG.len(),
                           "name": "config.yaml", "path": file,
                           "content": base64(REPO_CONFIG.as_bytes())})
                    .to_string(),
                )
            } else {
                not_found
            };
        }
        if let Some(sha) = rest.strip_prefix("/git/trees/") {
            // The commit's tree holds the location, whose tree holds the config and no ceiling.
            let (path, mode, kind) = if sha == BASE {
                (".mintswarm", "040000", "tree")
            } else {
                ("config.yaml", "100644", "blob")
            };
            let entry = json!({"path": path, "mode": mode, "type": kind, "sha": "7".repeat(40)});
            let tree = json!({"sha": sha, "tree": [entry], "truncated": false});
            return (200, tree.to_string());
        }
        if rest == format!("/commits/{BASE}") {
            return (200, json!({"sha": BASE}).to_string());
        }
        if rest == "/issues" && method == "GET" {
            let creator = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("creator="))
                .map(|login| login.replace("%5B", "[").replace("%5D", "]"));
            let listed: Vec<&Value> = self
                .issues
                .values()
                .rev()
                .filter(|issue| {
                    creator
                        .as_deref()
                        .is_none_or(|login| issue["user"]["login"] == login)
                })
                .collect();
            return (200, json!(listed).to_string());
        }
        if rest == "/issues" && method == "POST" {
            self.creates += 1;
            if self.refuse_create == Some(self.creates) {
                return (
                    403,
                    r#"{"message": "Resource not accessible by integration"}"#.to_owned(),
                );
            }
            let sent: Value = serde_json::from_str(body).unwrap();
            let number = self.issues.keys().max().copied().unwrap_or(0) + 1;
            let labels: Vec<String> = sent["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|label| label.as_str().unwrap().to_owned())
                .collect();
            let issue = issue_json(
                number,
                sent["title"].as_str().unwrap(),
                sent["body"].as_str().unwrap(),
                sent["type"].as_str().unwrap(),
                &labels,
                &keeper_login(),
            );
            self.issues.insert(number, issue.clone());
            return (201, issue.to_string());
        }
        let Some(rest) = rest.strip_prefix("/issues/") else {
            return not_found;
        };
        let (number, leaf) = rest.split_once('/').unwrap_or((rest, ""));
        let Ok(number) = number.parse::<u64>() else {
            return not_found;
        };
        let by_id = |state: &State, id: u64| {
            state
                .issues
                .values()
                .find(|issue| issue["id"] == id)
                .and_then(|issue| issue["number"].as_u64())
        };
        match (method, leaf) {
            ("GET", "") => self
                .issues
                .get(&number)
                .map_or(not_found, |issue| (200, issue.to_string())),
            ("GET", "comments") if number == PARENT => (200, json!(self.comments).to_string()),
            ("GET", "comments") => (200, "[]".to_owned()),
            ("GET", leaf) if leaf == format!("artifacts/{ARTEFACT}") && number == PARENT => (
                200,
                json!({"artifact": {"name": "Decomposition 7 r1", "body": self.artefact}})
                    .to_string(),
            ),
            ("GET", "parent") => match self
                .subs
                .iter()
                .find(|(_, children)| children.contains(&number))
            {
                Some((parent, _)) => (200, self.issues[parent].to_string()),
                None => not_found,
            },
            ("GET", "sub_issues") => {
                let children: Vec<&Value> = self
                    .subs
                    .get(&number)
                    .map(|children| children.iter().map(|c| &self.issues[c]).collect())
                    .unwrap_or_default();
                (200, json!(children).to_string())
            }
            ("POST", "sub_issues") => {
                let sent: Value = serde_json::from_str(body).unwrap();
                let child = by_id(self, sent["sub_issue_id"].as_u64().unwrap()).unwrap();
                if self.subs.values().any(|children| children.contains(&child)) {
                    return (422, r#"{"message": "Validation Failed"}"#.to_owned());
                }
                self.subs.entry(number).or_default().push(child);
                (201, self.issues[&number].to_string())
            }
            ("GET", "dependencies/blocked_by") => {
                let listed: Vec<&Value> = self
                    .blockers
                    .get(&number)
                    .map(|found| found.iter().map(|b| &self.issues[b]).collect())
                    .unwrap_or_default();
                (200, json!(listed).to_string())
            }
            ("POST", "dependencies/blocked_by") => {
                let sent: Value = serde_json::from_str(body).unwrap();
                let blocker = by_id(self, sent["issue_id"].as_u64().unwrap()).unwrap();
                let list = self.blockers.entry(number).or_default();
                if list.contains(&blocker) {
                    return (422, r#"{"message": "Validation Failed"}"#.to_owned());
                }
                list.push(blocker);
                (201, self.issues[&number].to_string())
            }
            _ => not_found,
        }
    }
}

/// A fake GitHub on a local port, one connection a request, answering from [`State`].
struct FakeGitHub {
    base: String,
    state: Arc<Mutex<State>>,
}

impl FakeGitHub {
    async fn start(state: State) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(state));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some((method, path, headers, body)) = read_request(&mut stream).await else {
                    continue;
                };
                let (status, reply) = {
                    let mut state = shared.lock().unwrap();
                    state.seen.push(Seen {
                        method: method.clone(),
                        path: path.clone(),
                        authorization: headers
                            .iter()
                            .find(|(name, _)| name == "authorization")
                            .map(|(_, value)| value.clone())
                            .unwrap_or_default(),
                        body: body.clone(),
                    });
                    state.handle(&method, &path, &body)
                };
                let response = format!(
                    "HTTP/1.1 {status} Fake\r\nDate: {DATE}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self { base, state }
    }

    fn seen(&self) -> Vec<Seen> {
        self.state.lock().unwrap().seen.clone()
    }

    fn clear(&self) {
        self.state.lock().unwrap().seen.clear();
    }

    fn posts(&self, leaf: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| seen.method == "POST" && seen.path.ends_with(leaf))
            .collect()
    }
}

type Head = (String, String, Vec<(String, String)>, String);

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Head> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8(data[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let method = start.next()?.to_owned();
    let path = start.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some((
        method,
        path,
        headers,
        String::from_utf8_lossy(&body).into_owned(),
    ))
}

/// The fake with the parent typed `kind`, #100, the artefact holding `artefact` and the
/// keeper's record `record`.
fn state(kind: &str, artefact: &str, record: &str) -> State {
    let mut state = State::default();
    state.issues.insert(
        PARENT,
        issue_json(
            PARENT,
            "Plan: two children",
            "The plan.",
            kind,
            &[],
            "maintainer",
        ),
    );
    state.issues.insert(
        WAIT,
        issue_json(
            WAIT,
            "feat(core): before",
            "Earlier.",
            "Task",
            &[],
            "maintainer",
        ),
    );
    state.artefact = artefact.to_owned();
    state.comments.push(json!({
        "id": RECORD_ID, "html_url": record_url(),
        "user": {"login": keeper_login(), "id": 6, "type": "Bot"},
        "body": record, "created_at": "2026-12-10T10:01:00Z", "updated_at": "2026-12-10T10:01:00Z",
    }));
    state
}

fn approved() -> State {
    let text = decomposition();
    state("Plan", &text, &record_body(&sha256(&text), true))
}

struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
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

/// A case's world: the keeper's home, the fake GitHub, a migrated database and the plane
/// settings naming it.
struct World {
    home: Home,
    github: FakeGitHub,
    db: TestDatabase,
    settings: PathBuf,
}

impl World {
    async fn new(state: State) -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let home = Home::new();
        home.put_keeper();
        let url = format!("{:?}", connection_string(db.config()));
        let settings = put_plane_config(home.path(), REPO, &url);
        let github = FakeGitHub::start(state).await;
        Self {
            home,
            github,
            db,
            settings,
        }
    }

    /// A connection of the test's own to the database.
    async fn client(&self) -> Client {
        let (client, connection) = self
            .db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        client
    }

    fn request(&self, artefact: Option<u64>, lock_wait: Duration) -> Request {
        let setup = self.home.path().join("project-setup.yaml");
        std::fs::write(&setup, setup_text()).unwrap();
        Request {
            repo: REPO.to_owned(),
            records: RecordArgs {
                config: Some(self.settings.clone()),
                project_setup: None,
            },
            setup,
            base: BASE.to_owned(),
            issue: PARENT,
            record_url: record_url(),
            artefact,
            fact_lock_wait: lock_wait,
        }
    }

    async fn run(&self, artefact: Option<u64>, lock_wait: Duration) -> Outcome {
        run_on(&self.home, &self.github, &self.request(artefact, lock_wait)).await
    }

    /// The stored facts of issue `number`.
    async fn facts(&self, number: u64) -> Vec<Fact> {
        let pool = plane::open_pool(self.db.config()).expect("a pool");
        let (owner, name) = REPO.split_once('/').unwrap();
        let key = ItemKey::new("github.com", owner, name, number).unwrap();
        PgFacts::new(pool).item(&key).await.expect("the facts read")
    }
}

async fn run_on(home: &Home, github: &FakeGitHub, request: &Request) -> Outcome {
    let source = MintSource {
        api_base: github.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = file_tickets::run(
        request,
        &source,
        |_: &str| None::<OsString>,
        home.key_env(),
        |_| std::future::ready(()),
        &mut stdout,
        &mut stderr,
    )
    .await;
    let outcome = Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    };
    let pem = String::from_utf8_lossy(private_key()).into_owned();
    let mut needles = vec![KEEPER_TOKEN.to_owned(), pem.clone()];
    needles.extend(windows(&pem_body(private_key())));
    for (what, text) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
        assert_no_leak(what, text, &needles);
    }
    assert!(
        !outcome.stdout.lines().any(|line| line.starts_with("fact ")),
        "{}",
        outcome.stdout
    );
    outcome
}

/// The link kind, target and op of each `link_changed` in `facts`, checking each is `live`
/// from the `plane`.
fn links(facts: &[Fact]) -> Vec<(LinkKind, String, LinkOp)> {
    facts
        .iter()
        .map(|fact| match fact {
            Fact::LinkChanged(log) => {
                let provenance = &log.attributes.provenance;
                assert_eq!(provenance.kind, ProvenanceKind::Live);
                assert_eq!(provenance.source, ProvenanceSource::Plane);
                (
                    log.attributes.linked.kind,
                    log.attributes.target.to_string(),
                    log.attributes.op,
                )
            }
            other => panic!("not a link_changed: {other:?}"),
        })
        .collect()
}

async fn scalar(client: &Client, query: &str) -> i64 {
    client
        .query_one(query, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn fact_rows(client: &Client) -> i64 {
    scalar(client, "SELECT count(*) FROM mintswarm.facts").await
}

/// The number of transactions that wrote the stored facts.
async fn fact_transactions(client: &Client) -> i64 {
    scalar(
        client,
        "SELECT count(DISTINCT xmin::text) FROM mintswarm.facts",
    )
    .await
}

/// Opens a transaction on `holder` that takes `lock`.
async fn hold(holder: &Client, lock: &str) {
    holder.batch_execute("BEGIN").await.expect("a transaction");
    holder.batch_execute(lock).await.expect("the lock is taken");
}

/// Whether the row `select` reads is locked, probed with NOWAIT from `prober`.
async fn held(prober: &Client, select: &str) -> bool {
    prober.batch_execute("BEGIN").await.expect("a transaction");
    let probed = prober
        .query(&format!("{select} FOR UPDATE NOWAIT"), &[])
        .await;
    prober
        .batch_execute("ROLLBACK")
        .await
        .expect("the probe rolls back");
    match probed {
        Ok(_) => false,
        Err(error) if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) => true,
        Err(error) => panic!("the probe failed: {error}"),
    }
}

const FACTS_HEAD_ROW: &str = "SELECT feed_id FROM mintswarm.facts_head";
const JOB_LOG_HEAD_ROW: &str = "SELECT item_seq FROM mintswarm.job_log_head";

fn assert_failed(outcome: &Outcome, code: u8) {
    assert_eq!(outcome.code, code, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.starts_with(PREFIX) && outcome.stderr.matches('\n').count() == 1,
        "stderr {:?}",
        outcome.stderr
    );
}

fn assert_filed(outcome: &Outcome, state: &str) {
    let tickets: Vec<&str> = outcome
        .stdout
        .lines()
        .filter(|line| line.starts_with("ticket "))
        .collect();
    assert_eq!(
        tickets,
        [
            format!("ticket a #101 https://github.com/octo/widgets/issues/101 {state}"),
            format!("ticket b #102 https://github.com/octo/widgets/issues/102 {state}"),
        ]
    );
    assert!(
        outcome.stdout.ends_with("outcome: done\n"),
        "{}",
        outcome.stdout
    );
}

/// Asserts that the fake holds the round's two sub-issues and one blocked-by link.
fn assert_links_in_place(github: &FakeGitHub) {
    let state = github.state.lock().unwrap();
    assert_eq!(state.subs.get(&PARENT), Some(&vec![101, 102]));
    assert_eq!(state.blockers.get(&102), Some(&vec![101]));
    assert!(state.seen.iter().all(|seen| seen.method != "DELETE"));
}

#[tokio::test]
async fn files_tickets_stores_three_plane_link_facts() {
    let world = World::new(approved()).await;
    let outcome = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_filed(&outcome, "filed");
    let admin = world.client().await;
    assert_eq!(fact_rows(&admin).await, 3);
    let target = |n: u64| format!("github.com/{REPO}#{n}");
    assert_eq!(
        links(&world.facts(PARENT).await),
        [
            (LinkKind::SubIssue, target(101), LinkOp::Added),
            (LinkKind::SubIssue, target(102), LinkOp::Added),
        ]
    );
    assert_eq!(
        links(&world.facts(102).await),
        [(LinkKind::BlockedBy, target(101), LinkOp::Added)]
    );
    let github = &world.github;
    let creates = github.posts("/issues");
    assert_eq!(creates.len(), 2);
    let first: Value = serde_json::from_str(&creates[0].body).unwrap();
    assert_eq!(first["title"], "feat(core): A");
    assert_eq!(first["type"], "Task");
    assert_eq!(first["labels"], json!(["mintswarm", "component:core"]));
    let body = first["body"].as_str().unwrap();
    assert!(
        body.starts_with(&format!(
            "Child of #7, key `a`, after: none. The maintainer approved the decomposition \
             (https://github.com/{REPO}/issues/7#issuecomment-9000). Decomposition: \
             https://github.com/{REPO}/issues/7/artifacts/{ARTEFACT}\n\n## Problem\n"
        )),
        "{body}"
    );
    assert_eq!(github.posts("/sub_issues").len(), 2);
    assert_eq!(github.posts("/dependencies/blocked_by").len(), 1);
}

#[tokio::test]
async fn every_write_carries_the_keepers_minted_token() {
    let world = World::new(approved()).await;
    assert_eq!(world.run(None, DEFAULT_LOCK_WAIT).await.code, 0);
    let seen = world.github.seen();
    let mints: Vec<&Seen> = seen
        .iter()
        .filter(|s| s.path.ends_with("/access_tokens"))
        .collect();
    assert!(mints.iter().any(|mint| {
        serde_json::from_str::<Value>(&mint.body).unwrap()["permissions"]["issues"] == "write"
    }));
    let writes: Vec<&Seen> = seen
        .iter()
        .filter(|s| s.method == "POST" && !s.path.ends_with("/access_tokens"))
        .collect();
    assert_eq!(writes.len(), 5);
    for write in writes {
        assert!(
            write.authorization.contains(KEEPER_TOKEN),
            "{} {} without the keeper's token",
            write.method,
            write.path
        );
    }
}

#[tokio::test]
async fn a_rerun_creates_nothing_and_stores_no_fact() {
    let world = World::new(approved()).await;
    assert_eq!(world.run(None, DEFAULT_LOCK_WAIT).await.code, 0);
    let admin = world.client().await;
    assert_eq!(fact_rows(&admin).await, 3);
    world.github.clear();
    let again = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_eq!(again.code, 0, "stderr {:?}", again.stderr);
    assert_filed(&again, "found");
    let writes: Vec<Seen> = world
        .github
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST" && !s.path.ends_with("/access_tokens"))
        .collect();
    assert!(writes.is_empty(), "{writes:?}");
    assert_eq!(fact_rows(&admin).await, 3);
}

#[tokio::test]
async fn a_task_parent_is_refused_before_any_write() {
    let text = decomposition();
    let world = World::new(state("Task", &text, &record_body(&sha256(&text), true))).await;
    let outcome = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_failed(&outcome, FAILED);
    assert!(world.github.posts("/issues").is_empty());
    assert!(world.github.posts("/sub_issues").is_empty());
    assert_eq!(fact_rows(&world.client().await).await, 0);
}

#[tokio::test]
async fn a_digest_mismatch_is_refused_before_any_write() {
    let text = decomposition();
    let changed = text.replace("It is needed.", "It is wanted.");
    let world = World::new(state("Plan", &changed, &record_body(&sha256(&text), true))).await;
    let outcome = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_failed(&outcome, REFUSED);
    assert!(world.github.posts("/issues").is_empty());
}

#[tokio::test]
async fn a_digest_only_record_needs_the_artefact_number() {
    let text = decomposition();
    let world = World::new(state("Plan", &text, &record_body(&sha256(&text), false))).await;
    let without = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_failed(&without, REFUSED);
    assert!(world.github.posts("/issues").is_empty());
    let with = world.run(Some(ARTEFACT), DEFAULT_LOCK_WAIT).await;
    assert_eq!(with.code, 0, "stderr {:?}", with.stderr);
    assert_eq!(world.github.posts("/issues").len(), 2);
}

#[tokio::test]
async fn a_write_failing_part_way_ends_partial_and_a_second_run_completes() {
    let mut refused = approved();
    refused.refuse_create = Some(2);
    let world = World::new(refused).await;
    let first = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_eq!(first.code, PARTIAL, "stderr {:?}", first.stderr);
    assert!(first.stdout.contains("ticket a #101 "));
    assert!(!first.stdout.contains("ticket b "));
    assert!(
        first.stdout.ends_with("outcome: partial\n"),
        "{}",
        first.stdout
    );
    assert!(
        first.stderr.starts_with(PREFIX) && first.stderr.matches('\n').count() == 1,
        "{:?}",
        first.stderr
    );
    // The link the partial round added is recorded.
    let admin = world.client().await;
    assert_eq!(fact_rows(&admin).await, 1);
    world.github.clear();
    let second = world.run(None, DEFAULT_LOCK_WAIT).await;
    assert_eq!(second.code, 0, "stderr {:?}", second.stderr);
    assert!(
        second
            .stdout
            .contains("ticket a #101 https://github.com/octo/widgets/issues/101 found\n")
    );
    assert!(second.stdout.ends_with("outcome: done\n"));
    let creates = world.github.posts("/issues");
    assert_eq!(creates.len(), 1);
    let sent: Value = serde_json::from_str(&creates[0].body).unwrap();
    assert_eq!(sent["title"], "docs: B");
    assert_eq!(fact_rows(&admin).await, 3);
}

#[tokio::test]
async fn a_bad_record_url_is_refused_before_any_request() {
    let world = World::new(approved()).await;
    let mut bad = world.request(None, DEFAULT_LOCK_WAIT);
    bad.record_url = format!("https://github.com/{REPO}/issues/8#issuecomment-{RECORD_ID}");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let source = MintSource {
        api_base: world.github.base.clone(),
        retry: RetryPolicy::default(),
        tools: world.home.tools.clone(),
    };
    let code = file_tickets::run(
        &bad,
        &source,
        |_: &str| None::<OsString>,
        world.home.key_env(),
        |_| std::future::ready(()),
        &mut stdout,
        &mut stderr,
    )
    .await;
    assert_eq!(code, REFUSED);
    assert!(stdout.is_empty());
    assert!(world.github.seen().is_empty());
}

/// The pid of the one other backend of the test database waiting on a lock, polled for at most
/// 10 seconds.
async fn waiting_backend(prober: &Client) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rows = prober
            .query(
                "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .expect("the test database answers");
        if let [row] = rows.as_slice() {
            return row.get(0);
        }
        if Instant::now() >= deadline {
            let activity: Vec<String> = prober
                .query(
                    "SELECT format('%s %s %s %s %s', pid, datname, state, wait_event_type, \
                     wait_event) FROM pg_stat_activity",
                    &[],
                )
                .await
                .expect("the test database answers")
                .iter()
                .map(|row| row.get(0))
                .collect();
            panic!("no backend waited on a lock within 10 s: {activity:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_append_runs_alone_after_the_tracker_writes() {
    let world = World::new(approved()).await;
    let holder = world.client().await;
    let prober = world.client().await;
    hold(&holder, &format!("{FACTS_HEAD_ROW} FOR UPDATE")).await;
    // Longer than the whole hold, so the append waits until the lock is released.
    let tool = world.run(None, Duration::from_secs(30));
    let probe = async {
        let pid = waiting_backend(&prober).await;
        // Every tracker write was made before the append began.
        assert_eq!(world.github.posts("/issues").len(), 2);
        assert_eq!(world.github.posts("/sub_issues").len(), 2);
        assert_eq!(world.github.posts("/dependencies/blocked_by").len(), 1);
        let advisory: i64 = prober
            .query_one(
                "SELECT count(*) FROM pg_locks WHERE pid = $1 AND locktype = 'advisory'",
                &[&pid],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(advisory, 0);
        let others: Vec<String> = prober
            .query(
                "SELECT c.relname::text FROM pg_locks l \
                 JOIN pg_class c ON c.oid = l.relation \
                 LEFT JOIN pg_index i ON i.indexrelid = c.oid \
                 WHERE l.pid = $1 AND l.locktype = 'relation' AND l.granted \
                 AND c.relnamespace <> 'pg_catalog'::regnamespace \
                 AND COALESCE(i.indrelid, c.oid) NOT IN \
                 ('mintswarm.facts'::regclass, 'mintswarm.facts_head'::regclass)",
                &[&pid],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert!(others.is_empty(), "other relation locks: {others:?}");
        assert!(!held(&prober, JOB_LOG_HEAD_ROW).await);
        holder.batch_execute("COMMIT").await.expect("the hold ends");
    };
    let (outcome, ()) = tokio::join!(tool, probe);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(fact_rows(&prober).await, 3);
    assert_eq!(fact_transactions(&prober).await, 1);
}

#[tokio::test]
async fn the_append_needs_neither_the_queue_lock_nor_the_job_log_head() {
    let world = World::new(approved()).await;
    let holder = world.client().await;
    hold(
        &holder,
        &format!(
            "SELECT pg_advisory_xact_lock({JOB_QUEUE_LOCK_KEY}); {JOB_LOG_HEAD_ROW} FOR UPDATE"
        ),
    )
    .await;
    let outcome = tokio::time::timeout(Duration::from_secs(60), world.run(None, DEFAULT_LOCK_WAIT))
        .await
        .expect("the tool ends while both locks are held");
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let prober = world.client().await;
    assert!(held(&prober, JOB_LOG_HEAD_ROW).await);
    assert_eq!(fact_rows(&prober).await, 3);
    assert_eq!(fact_transactions(&prober).await, 1);
    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the hold ends");
}

/// A job-log event of a plane job that the queue does not hold.
fn plane_event(round: usize) -> NewEvent {
    NewEvent {
        job_id: Some(i64::try_from(round).unwrap() + 1),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: "k".into(),
        body: Vec::new(),
        runner_job: None,
    }
}

#[tokio::test]
async fn the_append_runs_with_job_log_appends_without_deadlock() {
    const RUNS: usize = 5;
    const ROUNDS: usize = 20;
    let world = World::new(approved()).await;
    let mut fakes = Vec::new();
    for _ in 0..RUNS {
        fakes.push(FakeGitHub::start(approved()).await);
    }
    let log = PgJobLog::new(plane::open_pool(world.db.config()).expect("a pool"));
    let locker = world.client().await;
    let admin = world.client().await;
    let logged_before = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log").await;
    let request = world.request(None, DEFAULT_LOCK_WAIT);
    let tools = async {
        for github in &fakes {
            let outcome = run_on(&world.home, github, &request).await;
            assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        }
    };
    let logs = async {
        for round in 0..ROUNDS {
            log.append(plane_event(round))
                .await
                .expect("the job log appends");
        }
    };
    // Both heads in the contract's order: facts_head, then job_log_head.
    let both = async {
        for _ in 0..ROUNDS {
            locker
                .batch_execute(&format!(
                    "BEGIN; {FACTS_HEAD_ROW} FOR UPDATE; SELECT pg_sleep(0.005); \
                     {JOB_LOG_HEAD_ROW} FOR UPDATE; COMMIT"
                ))
                .await
                .expect("both heads are locked and released");
        }
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(tools, logs, both)
    })
    .await
    .expect("every shape ends");
    assert_eq!(fact_rows(&admin).await, i64::try_from(3 * RUNS).unwrap());
    let logged = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log").await;
    assert_eq!(logged - logged_before, i64::try_from(ROUNDS).unwrap());
}

#[tokio::test]
async fn a_failed_append_exits_fact_not_recorded_and_keeps_the_links() {
    let world = World::new(approved()).await;
    let holder = world.client().await;
    hold(&holder, &format!("{FACTS_HEAD_ROW} FOR UPDATE")).await;
    let outcome = world.run(None, Duration::from_millis(100)).await;
    assert_eq!(
        outcome.code, FACT_NOT_RECORDED,
        "stderr {:?}",
        outcome.stderr
    );
    assert!(
        outcome.stderr.starts_with(PREFIX)
            && outcome.stderr.matches('\n').count() == 1
            && outcome
                .stderr
                .contains("3 of 3 link_changed facts were not recorded"),
        "stderr {:?}",
        outcome.stderr
    );
    assert_filed(&outcome, "filed");
    assert_links_in_place(&world.github);
    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the hold ends");
    assert_eq!(fact_rows(&holder).await, 0);
}

#[tokio::test]
async fn a_partial_round_with_a_failed_append_exits_partial_fact_not_recorded() {
    let mut refused = approved();
    refused.refuse_create = Some(2);
    let world = World::new(refused).await;
    let holder = world.client().await;
    hold(&holder, &format!("{FACTS_HEAD_ROW} FOR UPDATE")).await;
    let outcome = world.run(None, Duration::from_millis(100)).await;
    assert_eq!(
        outcome.code, PARTIAL_FACT_NOT_RECORDED,
        "stderr {:?}",
        outcome.stderr
    );
    assert!(
        outcome.stderr.starts_with(PREFIX)
            && outcome.stderr.matches('\n').count() == 1
            && outcome.stderr.contains("run it again")
            && outcome
                .stderr
                .contains("1 of 1 link_changed facts were not recorded"),
        "stderr {:?}",
        outcome.stderr
    );
    assert!(
        outcome.stdout.ends_with("outcome: partial\n"),
        "{}",
        outcome.stdout
    );
    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the hold ends");
    assert_eq!(fact_rows(&holder).await, 0);
}
