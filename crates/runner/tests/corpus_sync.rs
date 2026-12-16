//! `mintswarm-runner tool corpus sync` against a scripted local GitHub: `corpus::dispatch` runs on
//! a blocking thread with an environment closure, a throwaway runner directory, a fake embedder
//! and the responder's address, so neither the caller's `MSW_TOKEN` nor a model plays any part.
//! The responder answers in order, so each test queues the exact replies the pass asks for, in
//! the read order `corpus::source::github` documents. The items and comments are the recorded
//! pages under `fixtures/corpus-sync/`: #180 a Task with two sub-issues and a blocked-by link,
//! #185 a merged pull request, #186 an open one and #170 a closed Design, with three comments.
//! Failures are checked by exit class, the stderr prefix and the rows, never by wording.

// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_runner::corpus::embed::{EmbedError, Embedder, ModelId, normalise};
use mintswarm_runner::corpus::store::{CorpusWriter, SourceKind};
use mintswarm_runner::corpus::vectors::DIMS;
use mintswarm_runner::tool::corpus;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_c0rpusSyncT0ken";
const REPO: &str = "/repos/acme/widgets";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const ITEMS: &str = include_str!("fixtures/corpus-sync/items.json");
const COMMENTS: &str = include_str!("fixtures/corpus-sync/comments.json");

/// The first listing's `Date`, and the cursor it gives.
const DATE: &str = "Mon, 01 Jan 2001 00:00:00 GMT";
const SINCE: &str = "2001-01-01T00:00:00Z";
/// A later listing's `Date`, within the authors cache's 24 hours.
const LATER: &str = "Mon, 01 Jan 2001 01:00:00 GMT";
/// A listing's `Date` two days on, when every cached permission has expired.
const EXPIRED: &str = "Wed, 03 Jan 2001 00:00:00 GMT";
/// The local clock by default, `2001-01-01T12:00:00Z`: within 24 hours of a full pass listed at
/// `DATE` or `LATER`, so a later pass is incremental.
const NOON: u64 = 978_350_400;

const SETUP: &str = "project: acme
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
  settings: { repo: acme/widgets, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: widgets
";

const CONFIG: &str = "tracker:
  kinds:
    source: issue_types
    design: { issue_type: Design }
    plan: { issue_type: Plan }
    implementation: { issue_type: Task }
  ingest:
    trusted:
      authors: [owner]
components:
  widgets: { paths: [\"src/**\"] }
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// The logins of the recorded items and comments, sorted, with whether each can write.
const LOGINS: [(&str, bool); 6] = [
    ("helper", true),
    ("maintainer", true),
    ("newcomer", false),
    ("outsider", false),
    ("owner", false),
    ("passer-by", false),
];

// --- the fake embedder --------------------------------------------------------------------------

/// What the fake embedders of one test share: the texts embedded by calls that succeeded, the
/// calls made, and the 1-based call that fails.
#[derive(Clone, Default)]
struct Embeds {
    texts: Arc<Mutex<Vec<String>>>,
    calls: Arc<Mutex<usize>>,
    fail_on: Arc<Mutex<Option<usize>>>,
}

impl Embeds {
    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.texts.lock().unwrap().clear();
    }

    fn fail_on(&self, call: Option<usize>) {
        *self.calls.lock().unwrap() = 0;
        *self.fail_on.lock().unwrap() = call;
    }
}

struct FakeEmbedder {
    model: ModelId,
    embeds: Embeds,
}

impl FakeEmbedder {
    fn vector(text: &str) -> Vec<f32> {
        let mut vector = vec![0.01_f32; DIMS];
        for (i, byte) in text.bytes().enumerate() {
            vector[(i * 31 + usize::from(byte)) % DIMS] += 1.0;
        }
        normalise(vector).unwrap()
    }
}

impl Embedder for FakeEmbedder {
    fn model(&self) -> &ModelId {
        &self.model
    }

    fn dims(&self) -> usize {
        DIMS
    }

    fn embed_documents(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        let call = {
            let mut calls = self.embeds.calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        if *self.embeds.fail_on.lock().unwrap() == Some(call) {
            return Err(EmbedError::Backend("scripted failure".to_owned()));
        }
        self.embeds
            .texts
            .lock()
            .unwrap()
            .extend(texts.iter().map(|text| (*text).to_owned()));
        Ok(texts
            .iter()
            .map(|text| FakeEmbedder::vector(text))
            .collect())
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(FakeEmbedder::vector(text))
    }
}

// --- the world ----------------------------------------------------------------------------------

/// A runner directory, the session's files beside it and a scripted GitHub.
struct World {
    runner: TempDir,
    session: TempDir,
    github: Responder,
    embeds: Embeds,
    /// Whether the embedder opens.
    model: bool,
    /// The local clock a sync sees, in seconds since the Unix epoch.
    clock: AtomicU64,
}

/// One run's exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

fn app_config(slug: &str) -> String {
    json!({
        "app_id": 1,
        "slug": slug,
        "client_id": "Iv1.fixture",
        "keychain_service": "mintswarm-fixture",
    })
    .to_string()
}

impl World {
    async fn new() -> World {
        let session = TempDir::new().unwrap();
        fs::write(session.path().join("project-setup.yaml"), SETUP).unwrap();
        fs::write(
            session.path().join("keeper-app.json"),
            app_config("acme-keeper"),
        )
        .unwrap();
        fs::write(session.path().join("bee-app.json"), app_config("acme-bee")).unwrap();
        World {
            runner: TempDir::new().unwrap(),
            session,
            github: Responder::start().await,
            embeds: Embeds::default(),
            model: true,
            clock: AtomicU64::new(NOON),
        }
    }

    fn dir(&self) -> &Path {
        self.runner.path()
    }

    async fn sync(&self, extra: &[&str]) -> Ran {
        self.sync_in(None, extra).await
    }

    /// The sync with the work directory as the runner directory and `worktree` as the
    /// `--worktree` the binary split off.
    async fn sync_in(&self, worktree: Option<PathBuf>, extra: &[&str]) -> Ran {
        let mut argv: Vec<OsString> = vec![
            "sync".into(),
            "--project-setup".into(),
            self.session.path().join("project-setup.yaml").into(),
        ];
        argv.extend(extra.iter().map(OsString::from));
        let env: HashMap<&'static str, OsString> = HashMap::from([
            ("MSW_TOKEN", OsString::from(TOKEN)),
            (
                "MSW_KEEPER_CONFIG",
                self.session.path().join("keeper-app.json").into(),
            ),
            (
                "MSW_APP_CONFIG",
                self.session.path().join("bee-app.json").into(),
            ),
        ]);
        let (api, embeds, model) = (self.github.base.clone(), self.embeds.clone(), self.model);
        let now = self.clock.load(Ordering::SeqCst);
        let cwd = self.session.path().to_owned();
        let work_dir = self.dir().to_owned();
        tokio::task::spawn_blocking(move || {
            let open = move |_: &Path| -> Result<Box<dyn Embedder>, String> {
                if !model {
                    return Err("no model".to_owned());
                }
                Ok(Box::new(FakeEmbedder {
                    model: ModelId {
                        name: "fake".to_owned(),
                        sha256: "00".to_owned(),
                    },
                    embeds: embeds.clone(),
                }))
            };
            let context = corpus::Context {
                cwd,
                work_dir,
                worktree,
                env: &|name| env.get(name).cloned(),
                api_base: &api,
                embedder: &open,
                now,
            };
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let code = corpus::dispatch(&argv, &context, &mut stdout, &mut stderr);
            Ran {
                code,
                stdout: String::from_utf8(stdout).unwrap(),
                stderr: String::from_utf8(stderr).unwrap(),
            }
        })
        .await
        .unwrap()
    }

    // --- replies ---------------------------------------------------------------------------------

    fn ok(&self, body: &Value) {
        self.github.reply(200, body.to_string());
    }

    fn refuse(&self) {
        self.github
            .reply(422, json!({ "message": "refused" }).to_string());
    }

    /// The branch head and `config.yaml` at it.
    fn config(&self) {
        self.ok(&json!({ "name": "main", "commit": { "sha": HEAD } }));
        let content = base64::engine::general_purpose::STANDARD.encode(CONFIG);
        self.ok(&json!({
            "type": "file",
            "encoding": "base64",
            "size": CONFIG.len(),
            "content": content,
        }));
    }

    fn items(&self, items: &Value, date: &str) {
        self.github
            .reply_with(200, &[("Date", date)], items.to_string());
    }

    fn comments(&self, comments: &Value, date: &str) {
        self.github
            .reply_with(200, &[("Date", date)], comments.to_string());
    }

    /// #180's edge reads: its parent #100, its sub-issues #181 and #182, and its blocked-by
    /// links, #175 here and #42 in another repository.
    fn edges_180(&self) {
        self.links_180(&issue(100, OWN), &[issue(181, OWN), issue(182, OWN)]);
        self.blocked_180();
    }

    /// #180's parent and sub-issues reads, answering `parent` and the page `subs`.
    fn links_180(&self, parent: &Value, subs: &[Value]) {
        self.ok(parent);
        self.ok(&json!(subs));
    }

    /// #180's blocked-by read: #175 here and #42 in another repository.
    fn blocked_180(&self) {
        self.ok(&json!([
            {
                "number": 175,
                "state": "closed",
                "repository_url": "https://api.github.com/repos/acme/widgets",
            },
            {
                "number": 42,
                "state": "open",
                "repository_url": "https://api.github.com/repos/acme-tools/gadgets",
            },
        ]));
    }

    fn permission(&self, can_write: bool) {
        let level = if can_write { "write" } else { "read" };
        self.ok(&json!({ "permission": level, "role_name": level }));
    }

    fn permissions(&self) {
        for (_, can_write) in LOGINS {
            self.permission(can_write);
        }
    }

    /// Every reply of a first sync over the recorded pages, listed at `date`.
    fn first_pass(&self, date: &str) {
        self.config();
        self.items(&recorded_items(), date);
        self.comments(&recorded_comments(), date);
        self.edges_180();
        self.permissions();
    }

    /// The replies of a later pass within the cache's 24 hours, listing `items` and `comments`.
    fn later_pass(&self, items: &Value, comments: &Value) {
        self.config();
        self.items(items, LATER);
        self.comments(comments, LATER);
        let lists_180 = items
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["number"] == 180);
        if lists_180 {
            self.edges_180();
        }
    }

    fn paths(&self) -> Vec<String> {
        self.github
            .requests()
            .into_iter()
            .map(|request| request.path)
            .collect()
    }

    /// The corpus, read-only.
    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.dir().join("corpus.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn seq(&self) -> i64 {
        self.db()
            .query_row("SELECT seq FROM meta", [], |row| row.get(0))
            .unwrap()
    }

    /// Every row of the tables a sync writes, as text, for comparison.
    fn dump(&self) -> Vec<String> {
        let db = self.db();
        let mut rows = Vec::new();
        for query in [
            "SELECT source, seq, trackers, model FROM meta",
            "SELECT tracker_key, number, role, type, state, title, milestone, labels, \
             author_trusted, url, first_seq, seq, deleted FROM items ORDER BY number",
            "SELECT * FROM edges ORDER BY number, kind, target_number",
            "SELECT * FROM documents ORDER BY number, part",
            "SELECT chunk_id, number, part, ordinal, text FROM chunks ORDER BY chunk_id",
            "SELECT * FROM authors ORDER BY login",
        ] {
            let mut statement = db.prepare(query).unwrap();
            let columns = statement.column_count();
            let table = statement
                .query_map([], |row| {
                    let mut text = String::new();
                    for i in 0..columns {
                        let value: rusqlite::types::Value = row.get(i)?;
                        text.push_str(&format!("{value:?}|"));
                    }
                    Ok(text)
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows.push(format!("-- {query}"));
            rows.extend(table);
        }
        rows
    }

    /// Each document's part and seq, by item.
    fn document_seqs(&self) -> Vec<(i64, String, i64, String)> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT number, part, seq, text_sha256 FROM documents ORDER BY number, part")
            .unwrap();
        statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// Every edge row as its item, kind and target, ordered.
    fn edges(&self) -> Vec<(i64, String, i64)> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT number, kind, target_number FROM edges ORDER BY number, kind, target_number")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// Runs a sync over the replies `script` queues, expecting exit 0 and `changes` changes.
    async fn sync_changing(&self, changes: i64, script: impl Fn(&World)) {
        let seq = self.seq();
        script(self);
        let ran = self.sync(&[]).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(self.seq(), seq + changes);
    }

    /// Runs the pass `script` queues once more and checks that it changes nothing at all.
    async fn sync_unchanged(&self, script: impl Fn(&World)) {
        let before = self.dump();
        self.sync_changing(0, script).await;
        assert_eq!(self.dump(), before);
    }

    /// Each chunk's id with its document, ascending.
    fn chunk_ids(&self) -> Vec<(i64, i64, String)> {
        let db = self.db();
        let mut statement = db
            .prepare("SELECT chunk_id, number, part FROM chunks ORDER BY chunk_id")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// The names of the corpus entries in the runner directory.
    fn corpus_entries(&self) -> Vec<String> {
        fs::read_dir(self.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("corpus"))
            .collect()
    }
}

fn recorded_items() -> Value {
    serde_json::from_str(ITEMS).unwrap()
}

fn recorded_comments() -> Value {
    serde_json::from_str(COMMENTS).unwrap()
}

/// This tracker's repository and another one.
const OWN: &str = "acme/widgets";
const OTHER: &str = "acme-tools/gadgets";

/// Issue `number` of `repository` as a parent or sub-issue reply names it.
fn issue(number: u64, repository: &str) -> Value {
    json!({
        "number": number,
        "repository_url": format!("https://api.github.com/repos/{repository}"),
    })
}

fn item_of(number: u64) -> Value {
    recorded_items()
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["number"] == number)
        .unwrap()
        .clone()
}

fn assert_failed(ran: &Ran) {
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("corpus sync: "), "{}", ran.stderr);
}

/// `path` with `%3A` decoded.
fn decoded(path: &str) -> String {
    path.replace("%3A", ":").replace("%3a", ":")
}

// --- criterion 1 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn sync_stores_the_recorded_items_and_prs() {
    let world = World::new().await;
    world.first_pass(DATE);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(!ran.stdout.is_empty());

    let db = world.db();
    let item = |number: i64| -> (Option<String>, String, bool) {
        db.query_row(
            "SELECT type, state, author_trusted FROM items WHERE number = ?1",
            [number],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    };
    let count: i64 = db
        .query_row("SELECT count(*) FROM items", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 4);
    assert_eq!(item(185), (Some("pr".into()), "merged".into(), true));
    assert_eq!(item(186), (Some("pr".into()), "open".into(), false));
    assert_eq!(
        item(180),
        (Some("implementation".into()), "open".into(), true)
    );
    assert_eq!(item(170), (Some("design".into()), "closed".into(), false));

    let mut edges = db
        .prepare("SELECT number, kind, target_number FROM edges ORDER BY number, kind")
        .unwrap();
    let edges: Vec<(i64, String, i64)> = edges
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        edges,
        [
            (180, "blocked_by".to_owned(), 175),
            (180, "parent".to_owned(), 100),
        ]
    );

    let parts: Vec<(i64, String)> = world
        .document_seqs()
        .into_iter()
        .map(|(number, part, _, _)| (number, part))
        .collect();
    assert_eq!(
        parts,
        [
            (170, "item".to_owned()),
            (180, "comment:9001".to_owned()),
            (180, "item".to_owned()),
            (185, "item".to_owned()),
            (186, "item".to_owned()),
        ]
    );
    let trackers: String = db
        .query_row("SELECT trackers FROM meta", [], |row| row.get(0))
        .unwrap();
    let trackers: Value = serde_json::from_str(&trackers).unwrap();
    assert_eq!(
        trackers,
        json!([{ "tracker_key": "widgets", "locator": "acme/widgets", "role": "tracking", "since": SINCE }])
    );
    assert_eq!(world.seq(), 9, "four items, five documents");
    let authors: i64 = db
        .query_row("SELECT count(*) FROM authors", [], |row| row.get(0))
        .unwrap();
    assert_eq!(authors, 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_synced_comment_stores_its_author_and_time() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let meta = |part: &str| -> (Option<String>, Option<String>) {
        world
            .db()
            .query_row(
                "SELECT author, created_at FROM documents WHERE number = 180 AND part = ?1",
                [part],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    assert_eq!(
        meta("comment:9001"),
        (
            Some("helper".to_owned()),
            Some("2026-11-26T09:31:00Z".to_owned())
        )
    );
    assert_eq!(meta("item"), (None, None));
}

// --- criterion 2 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_second_sync_rechunks_only_the_edited_document() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let (seq, before, chunks) = (world.seq(), world.document_seqs(), world.chunk_ids());
    world.embeds.clear();

    let mut items = recorded_items();
    for item in items.as_array_mut().unwrap() {
        if item["number"] == 180 {
            item["body"] = json!("M1 reads issues and pull requests as the runner App.");
        }
    }
    world.later_pass(&items, &recorded_comments());
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq + 1);

    let after = world.document_seqs();
    for (old, new) in before.iter().zip(&after) {
        let edited = old.0 == 180 && old.1 == "item";
        assert_eq!(old.2 != new.2, edited, "{old:?} {new:?}");
    }
    let chunks_after = world.chunk_ids();
    let unchanged = |chunks: &[(i64, i64, String)]| -> BTreeSet<(i64, i64, String)> {
        chunks
            .iter()
            .filter(|(_, number, part)| !(*number == 180 && part == "item"))
            .cloned()
            .collect()
    };
    assert_eq!(unchanged(&chunks), unchanged(&chunks_after));
    let old_180: BTreeSet<i64> = chunks
        .iter()
        .filter(|(_, number, part)| *number == 180 && part == "item")
        .map(|(id, ..)| *id)
        .collect();
    assert!(chunks_after.iter().all(|(id, ..)| !old_180.contains(id)));
    let embedded = world.embeds.texts();
    assert!(!embedded.is_empty());
    assert!(
        embedded.iter().all(|text| text.starts_with("#180 ")),
        "{embedded:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_edit_advances_meta_seq_by_one() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let seq = world.seq();

    let mut comment = recorded_comments()
        .as_array()
        .unwrap()
        .iter()
        .find(|comment| comment["id"] == 9001)
        .unwrap()
        .clone();
    comment["body"] = json!("The listing must keep pull requests.");
    world.later_pass(&json!([]), &json!([comment]));
    // #180 is not listed, so its item and comments since the cursor are read.
    world.ok(&item_of(180));
    world.ok(&json!([]));
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq + 1);
}

// --- criterion 3 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn edges_are_read_only_where_summaries_report_them() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let edge_reads: Vec<String> = world
        .paths()
        .into_iter()
        .filter(|path| {
            path.contains("/parent")
                || path.contains("/sub_issues")
                || path.contains("/dependencies/")
        })
        .map(|path| path.split('?').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        edge_reads,
        [
            format!("{REPO}/issues/180/parent"),
            format!("{REPO}/issues/180/sub_issues"),
            format!("{REPO}/issues/180/dependencies/blocked_by"),
        ]
    );
}

// --- criterion 4 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn an_unrelated_entry_exits_2_and_creates_no_corpus_entry() {
    let world = World::new().await;
    fs::write(world.dir().join("notes.txt"), "mine").unwrap();
    let ran = world.sync(&[]).await;
    assert_failed(&ran);
    assert!(world.corpus_entries().is_empty());
    assert!(world.github.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plane_fed_corpus_exits_2_and_is_left_alone() {
    let world = World::new().await;
    fs::write(world.dir().join("runner.yaml"), "{}\n").unwrap();
    drop(CorpusWriter::open(world.dir(), SourceKind::Plane).unwrap());
    let before = world.dump();
    for extra in [&[][..], &["--rebuild"][..]] {
        let ran = world.sync(extra).await;
        assert_failed(&ran);
        assert_eq!(world.dump(), before);
    }
    assert!(world.github.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn runner_yaml_beside_the_corpus_is_accepted() {
    let world = World::new().await;
    fs::write(world.dir().join("runner.yaml"), "{}\n").unwrap();
    world.first_pass(DATE);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), 9);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_cannot_open_exits_2_and_creates_no_corpus_entry() {
    let mut world = World::new().await;
    world.model = false;
    let ran = world.sync(&[]).await;
    assert_failed(&ran);
    assert!(world.corpus_entries().is_empty());
    assert!(world.github.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setup_without_a_tracking_tracker_exits_2() {
    let world = World::new().await;
    let setup = SETUP.replace(
        "- { tracker_key: widgets, repo: acme/widgets }",
        "- { tracker_key: widgets, repo: acme/widgets, role: source }",
    );
    fs::write(world.session.path().join("project-setup.yaml"), setup).unwrap();
    let ran = world.sync(&[]).await;
    assert_failed(&ran);
    assert!(world.corpus_entries().is_empty());
    assert!(world.github.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_arguments_exit_2_and_send_nothing() {
    let world = World::new().await;
    for extra in [
        &["--rebuild", "--rebuild"][..],
        &["--force"][..],
        &["--runner-dir"][..],
        &["--runner-dir", "."][..],
    ] {
        let ran = world.sync(extra).await;
        assert_failed(&ran);
    }
    let ran = world
        .sync_in(Some(world.session.path().to_owned()), &[])
        .await;
    assert_failed(&ran);
    assert!(ran.stderr.contains("--worktree"), "{}", ran.stderr);
    assert!(world.corpus_entries().is_empty());
    assert!(world.github.requests().is_empty());
}

// --- criterion 5 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_exits_2_and_leaves_the_corpus_as_it_was() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let before = world.dump();

    type Script = fn(&World);
    let cases: [(&str, Script); 6] = [
        ("/branches/main", |world| world.refuse()),
        ("/issues?state=all", |world| {
            world.config();
            world.refuse();
        }),
        ("/issues/comments?", |world| {
            world.config();
            world.items(&recorded_items(), LATER);
            world.refuse();
        }),
        ("/issues/180/parent", |world| {
            world.config();
            world.items(&recorded_items(), LATER);
            world.comments(&recorded_comments(), LATER);
            world.refuse();
        }),
        ("/issues/180", |world| {
            world.config();
            world.items(&json!([]), LATER);
            world.comments(&recorded_comments(), LATER);
            world.refuse();
        }),
        ("/collaborators/outsider/permission", |world| {
            world.config();
            world.items(&json!([item_of(186)]), EXPIRED);
            world.comments(&json!([]), EXPIRED);
            world.refuse();
        }),
    ];
    for (failing, script) in cases {
        script(&world);
        let ran = world.sync(&[]).await;
        assert_failed(&ran);
        let last = world.paths().pop().unwrap();
        assert!(
            last.starts_with(&format!("{REPO}{failing}")),
            "{failing}: {last}"
        );
        assert_eq!(world.dump(), before, "{failing}");
    }
}

// --- criterion 6 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_sync_resumes_from_meta_seq() {
    let whole = World::new().await;
    whole.first_pass(DATE);
    assert_eq!(whole.sync(&[]).await.code, 0);

    let world = World::new().await;
    world.embeds.fail_on(Some(3));
    world.first_pass(DATE);
    let ran = world.sync(&[]).await;
    assert_failed(&ran);
    let applied = world.seq();
    assert!(applied > 0 && applied < whole.seq(), "{applied}");
    let kept = world.chunk_ids();
    let embedded = world.embeds.texts();

    world.embeds.fail_on(None);
    world.embeds.clear();
    world.first_pass(DATE);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), whole.seq());
    assert_eq!(world.document_seqs(), whole.document_seqs());
    let after = world.chunk_ids();
    assert!(kept.iter().all(|chunk| after.contains(chunk)));
    let again = world.embeds.texts();
    assert!(embedded.iter().all(|text| !again.contains(text)));
}

// --- criterion 7 ----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_next_since_is_the_previous_listing_date() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let first = world.paths().len();

    world.later_pass(&json!([]), &json!([]));
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings: Vec<String> = world.paths()[first..]
        .iter()
        .filter(|path| path.contains("/issues?") || path.contains("/issues/comments?"))
        .map(|path| decoded(path))
        .collect();
    assert_eq!(listings.len(), 2, "{listings:?}");
    for listing in &listings {
        assert!(listing.contains(&format!("since={SINCE}")), "{listing}");
    }
    let trackers: String = world
        .db()
        .query_row("SELECT trackers FROM meta", [], |row| row.get(0))
        .unwrap();
    let trackers: Value = serde_json::from_str(&trackers).unwrap();
    assert_eq!(trackers[0]["since"], json!("2001-01-01T01:00:00Z"));
}

// --- parent and sub-issue links -------------------------------------------------------------------

/// The first pass, with #170 listed as a sub-issue of #180.
async fn with_170_under_180(world: &World) {
    world.config();
    world.items(&recorded_items(), DATE);
    world.comments(&recorded_comments(), DATE);
    world.links_180(
        &issue(100, OWN),
        &[issue(181, OWN), issue(182, OWN), issue(170, OWN)],
    );
    world.blocked_180();
    world.permissions();
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(world.edges().contains(&(170, "parent".to_owned(), 180)));
}

/// #180 alone, listed at `LATER` with `subs` sub-issues by its summary, and no comments.
fn listing_180(world: &World, subs: u64) {
    let mut item = item_of(180);
    item["sub_issues_summary"]["total"] = json!(subs);
    world.config();
    world.items(&json!([item]), LATER);
    world.comments(&json!([]), LATER);
}

#[tokio::test(flavor = "multi_thread")]
async fn links_into_another_repository_are_skipped() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);

    // #180's parent and a sub-issue numbered 170 are in another repository: #180 loses its
    // parent, and the stored #170 of this tracker gains none.
    let script = |world: &World| {
        listing_180(world, 3);
        world.links_180(
            &issue(185, OTHER),
            &[issue(181, OWN), issue(182, OWN), issue(170, OTHER)],
        );
        world.blocked_180();
    };
    world.sync_changing(1, script).await;
    assert_eq!(world.edges(), [(180, "blocked_by".to_owned(), 175)]);
    world.sync_unchanged(script).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parent_that_no_longer_lists_a_stored_child_clears_its_parent() {
    let world = World::new().await;
    with_170_under_180(&world).await;

    let script = |world: &World| {
        listing_180(world, 2);
        world.links_180(&issue(100, OWN), &[issue(181, OWN), issue(182, OWN)]);
        world.blocked_180();
    };
    world.sync_changing(1, script).await;
    assert_eq!(
        world.edges(),
        [
            (180, "blocked_by".to_owned(), 175),
            (180, "parent".to_owned(), 100),
        ]
    );
    world.sync_unchanged(script).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parent_whose_summary_reports_no_sub_issues_clears_its_stored_children() {
    let world = World::new().await;
    with_170_under_180(&world).await;

    // No parent or sub-issue read is made; #180 keeps its own stored parent.
    let script = |world: &World| {
        listing_180(world, 0);
        world.blocked_180();
    };
    world.sync_changing(1, script).await;
    assert_eq!(
        world.edges(),
        [
            (180, "blocked_by".to_owned(), 175),
            (180, "parent".to_owned(), 100),
        ]
    );
    world.sync_unchanged(script).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_child_newly_listed_by_a_parent_gains_its_parent() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);

    let script = |world: &World| {
        listing_180(world, 3);
        world.links_180(
            &issue(100, OWN),
            &[issue(181, OWN), issue(182, OWN), issue(170, OWN)],
        );
        world.blocked_180();
    };
    world.sync_changing(1, script).await;
    assert_eq!(
        world.edges(),
        [
            (170, "parent".to_owned(), 180),
            (180, "blocked_by".to_owned(), 175),
            (180, "parent".to_owned(), 100),
        ]
    );
    world.sync_unchanged(script).await;
}

// --- titles, trust and rebuilds --------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_retitled_item_rereads_and_rechunks_all_its_comments() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let before = world.document_seqs();
    world.embeds.clear();

    let mut retitled = item_of(180);
    retitled["title"] = json!("feat(runner): GitHub REST reads");
    let mut items = recorded_items();
    for item in items.as_array_mut().unwrap() {
        if item["number"] == 180 {
            *item = retitled.clone();
        }
    }
    let first = world.paths().len();
    let comments_180: Vec<Value> = recorded_comments()
        .as_array()
        .unwrap()
        .iter()
        .filter(|comment| comment["issue_url"].as_str().unwrap().ends_with("/180"))
        .cloned()
        .collect();
    // The listing names no comment of #180, so only the re-read brings 9001 in.
    let others: Vec<Value> = recorded_comments()
        .as_array()
        .unwrap()
        .iter()
        .filter(|comment| !comment["issue_url"].as_str().unwrap().ends_with("/180"))
        .cloned()
        .collect();
    world
        .sync_changing(3, |world| {
            world.later_pass(&items, &json!(others));
            world.ok(&retitled);
            world.ok(&json!(comments_180));
        })
        .await;
    let rereads: Vec<String> = world.paths()[first..]
        .iter()
        .filter(|path| path.starts_with(&format!("{REPO}/issues/180/comments")))
        .map(|path| decoded(path))
        .collect();
    assert_eq!(rereads.len(), 1, "{rereads:?}");
    assert!(!rereads[0].contains("since="), "{}", rereads[0]);

    let after = world.document_seqs();
    for (old, new) in before.iter().zip(&after) {
        assert_eq!(old.2 != new.2, old.0 == 180, "{old:?} {new:?}");
    }
    let embedded = world.embeds.texts();
    assert!(
        embedded
            .iter()
            .any(|text| text.contains("keep pull requests"))
    );
    world
        .sync_unchanged(|world| world.later_pass(&items, &json!(others)))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_whose_author_lost_trust_is_tombstoned() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);

    let comment = recorded_comments()
        .as_array()
        .unwrap()
        .iter()
        .find(|comment| comment["id"] == 9001)
        .unwrap()
        .clone();
    // Two days on every cached permission has expired: #180's orphan read, then helper, who
    // can no longer write, and maintainer, who still can.
    let script = |world: &World| {
        world.config();
        world.items(&json!([]), EXPIRED);
        world.comments(&json!([comment.clone()]), EXPIRED);
        world.ok(&item_of(180));
        world.ok(&json!([]));
    };
    world
        .sync_changing(1, |world| {
            script(world);
            world.permission(false);
            world.permission(true);
        })
        .await;
    let deleted: bool = world
        .db()
        .query_row(
            "SELECT deleted FROM documents WHERE number = 180 AND part = 'comment:9001'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(deleted);
    world.sync_unchanged(script).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_of_a_filled_corpus_lists_everything_again() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let before = world.dump();
    let first = world.paths().len();

    world.first_pass(DATE);
    let ran = world.sync(&["--rebuild"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.dump(), before);
    let listings: Vec<String> = world.paths()[first..]
        .iter()
        .filter(|path| path.contains("/issues?") || path.contains("/issues/comments?"))
        .map(|path| decoded(path))
        .collect();
    assert_eq!(listings.len(), 2, "{listings:?}");
    assert!(listings.iter().all(|path| !path.contains("since=")));
    // Listed again at the same `Date`, within the authors cache.
    world
        .sync_unchanged(|world| {
            world.config();
            world.items(&recorded_items(), DATE);
            world.comments(&recorded_comments(), DATE);
            world.edges_180();
        })
        .await;
}

// --- the settings location -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_config_is_read_at_the_settings_location() {
    let world = World::new().await;
    let setup = SETUP.replace(
        "settings: { repo: acme/widgets, ref: main, path: .mintswarm }",
        "settings: { repo: acme/widgets, ref: mintswarm-settings, path: factory }",
    );
    fs::write(world.session.path().join("project-setup.yaml"), setup).unwrap();
    world.first_pass(DATE);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let paths = world.paths();
    assert!(
        paths[0].starts_with(&format!("{REPO}/branches/mintswarm-settings")),
        "{}",
        paths[0]
    );
    assert!(
        paths[1].starts_with(&format!("{REPO}/contents/factory/config.yaml")),
        "{}",
        paths[1]
    );
}

// --- the full pass ---------------------------------------------------------------------------------

/// `2001-01-02T00:00:00Z`, 24 hours after the first pass's `full_pass_at`.
const DAY_LATER: u64 = 978_393_600;

impl World {
    fn set_clock(&self, now: u64) {
        self.clock.store(now, Ordering::SeqCst);
    }

    /// A 404, as for an item that no longer exists.
    fn not_found(&self) {
        self.github
            .reply(404, json!({ "message": "Not Found" }).to_string());
    }

    /// `meta.full_pass_at`.
    fn full_pass_at(&self) -> Option<String> {
        self.db()
            .query_row("SELECT full_pass_at FROM meta", [], |row| row.get(0))
            .unwrap()
    }

    /// The listing paths requested from the `from`th request on, decoded.
    fn listings(&self, from: usize) -> Vec<String> {
        self.paths()[from..]
            .iter()
            .filter(|path| path.contains("/issues?") || path.contains("/issues/comments?"))
            .map(|path| decoded(path))
            .collect()
    }

    /// Whether the document `number`/`part` of `tracker` is marked deleted.
    fn document_deleted(&self, tracker: &str, number: i64, part: &str) -> bool {
        self.db()
            .query_row(
                "SELECT deleted FROM documents WHERE tracker_key = ?1 AND number = ?2 AND part = ?3",
                (tracker, number, part),
                |row| row.get(0),
            )
            .unwrap()
    }

    /// The chunks of the document `number`/`part` of `tracker`.
    fn chunks_of(&self, tracker: &str, number: i64, part: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT count(*) FROM chunks WHERE tracker_key = ?1 AND number = ?2 AND part = ?3",
                (tracker, number, part),
                |row| row.get(0),
            )
            .unwrap()
    }

    /// How many `table` rows of `tracker` are marked deleted, and how many are not.
    fn deleted_and_live(&self, table: &str, tracker: &str) -> (i64, i64) {
        self.db()
            .query_row(
                &format!(
                    "SELECT coalesce(sum(deleted), 0), coalesce(sum(1 - deleted), 0) \
                     FROM {table} WHERE tracker_key = ?1"
                ),
                [tracker],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }
}

/// The recorded items without `number`.
fn items_without(number: u64) -> Value {
    let mut items = recorded_items();
    items
        .as_array_mut()
        .unwrap()
        .retain(|item| item["number"] != number);
    items
}

/// The recorded comments on item `number`, keeping those `keep` accepts.
fn comments_on(number: u64, keep: impl Fn(&Value) -> bool) -> Value {
    let suffix = format!("/issues/{number}");
    comments_where(|comment| {
        comment["issue_url"].as_str().unwrap().ends_with(&suffix) && keep(comment)
    })
}

/// The recorded comments, keeping those `keep` accepts.
fn comments_where(keep: impl Fn(&Value) -> bool) -> Value {
    let mut comments = recorded_comments();
    comments
        .as_array_mut()
        .unwrap()
        .retain(|comment| keep(comment));
    comments
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_tombstones_what_the_listings_no_longer_return() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let (seq, first) = (world.seq(), world.paths().len());

    world.later_pass(
        &items_without(186),
        &comments_where(|comment| comment["id"] != 9001),
    );
    world.ok(&item_of(180));
    world.ok(&comments_on(180, |comment| comment["id"] != 9001));
    world.not_found();
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings = world.listings(first);
    assert_eq!(listings.len(), 2, "{listings:?}");
    let confirmed: Vec<String> = world.paths()[first..]
        .iter()
        .filter(|path| path.ends_with("/issues/180") || path.ends_with("/issues/186"))
        .cloned()
        .collect();
    assert_eq!(
        confirmed,
        [format!("{REPO}/issues/180"), format!("{REPO}/issues/186")]
    );
    assert!(listings.iter().all(|path| !path.contains("since=")));
    assert_eq!(world.seq(), seq + 2);
    let seqs: HashMap<(i64, String), i64> = world
        .document_seqs()
        .into_iter()
        .map(|(number, part, seq, _)| ((number, part), seq))
        .collect();
    assert_eq!(seqs[&(180, "comment:9001".to_owned())], seq + 1);
    assert_eq!(seqs[&(186, "item".to_owned())], seq + 2);
    for (number, part) in [(180, "comment:9001"), (186, "item")] {
        assert!(world.document_deleted("widgets", number, part));
        assert_eq!(world.chunks_of("widgets", number, part), 0);
    }
    assert!(!world.document_deleted("widgets", 180, "item"));
    let deleted: Vec<i64> = {
        let db = world.db();
        let mut statement = db
            .prepare("SELECT number FROM items WHERE deleted = 1 ORDER BY number")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(deleted, [186]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_tombstones_every_document_of_a_gone_item_and_drops_edges_to_it() {
    let world = World::new().await;
    with_170_under_180(&world).await;
    let seq = world.seq();

    world.config();
    world.items(&items_without(180), LATER);
    world.comments(
        &comments_where(|comment| !comment["issue_url"].as_str().unwrap().ends_with("/180")),
        LATER,
    );
    world.not_found();
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq + 3);
    assert!(
        !world
            .edges()
            .iter()
            .any(|(number, kind, _)| *number == 170 && kind == "parent")
    );
    let seqs: HashMap<(i64, String), i64> = world
        .document_seqs()
        .into_iter()
        .map(|(number, part, seq, _)| ((number, part), seq))
        .collect();
    assert_eq!(seqs[&(180, "item".to_owned())], seq + 2);
    assert_eq!(seqs[&(180, "comment:9001".to_owned())], seq + 3);
    for part in ["item", "comment:9001"] {
        assert!(world.document_deleted("widgets", 180, part));
        assert_eq!(world.chunks_of("widgets", 180, part), 0);
    }
    let (item_seq, item_deleted): (i64, bool) = world
        .db()
        .query_row(
            "SELECT seq, deleted FROM items WHERE number = 170",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((item_seq, item_deleted), (seq + 1, false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_tracker_list_runs_a_full_pass_that_swaps_the_trackers() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let (seq, first) = (world.seq(), world.paths().len());

    let setup = SETUP
        .replace("tracker_key: widgets", "tracker_key: wodgets")
        .replace("decision_tracker: widgets", "decision_tracker: wodgets");
    fs::write(world.session.path().join("project-setup.yaml"), setup).unwrap();
    world.config();
    world.items(&recorded_items(), LATER);
    world.comments(&recorded_comments(), LATER);
    world.edges_180();
    world.permissions();
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings = world.listings(first);
    assert_eq!(listings.len(), 2, "{listings:?}");
    assert!(listings.iter().all(|path| !path.contains("since=")));
    assert_eq!(
        world.seq(),
        seq + 9 + 5,
        "four items, five documents, five tombstones"
    );
    assert_eq!(world.deleted_and_live("items", "wodgets"), (0, 4));
    assert_eq!(world.deleted_and_live("documents", "wodgets"), (0, 5));
    assert_eq!(world.deleted_and_live("items", "widgets"), (4, 0));
    assert_eq!(world.deleted_and_live("documents", "widgets"), (5, 0));
    let leftover: i64 = world
        .db()
        .query_row(
            "SELECT count(*) FROM chunks WHERE tracker_key = 'widgets'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftover, 0);
    let tombstoned: i64 = world
        .db()
        .query_row(
            "SELECT min(seq) FROM documents WHERE tracker_key = 'widgets'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        tombstoned,
        seq + 10,
        "the tombstones follow every change of wodgets"
    );
    let trackers: String = world
        .db()
        .query_row("SELECT trackers FROM meta", [], |row| row.get(0))
        .unwrap();
    let trackers: Value = serde_json::from_str(&trackers).unwrap();
    assert_eq!(
        trackers,
        json!([{ "tracker_key": "wodgets", "locator": "acme/widgets", "role": "tracking", "since": "2001-01-01T01:00:00Z" }])
    );
    assert_eq!(
        world.full_pass_at().as_deref(),
        Some("2001-01-01T01:00:00Z")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_older_than_24_hours_runs_a_full_pass() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    assert_eq!(world.full_pass_at().as_deref(), Some(SINCE));
    let first = world.paths().len();

    world.set_clock(DAY_LATER + 1);
    world.later_pass(&recorded_items(), &recorded_comments());
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings = world.listings(first);
    assert_eq!(listings.len(), 2, "{listings:?}");
    assert!(listings.iter().all(|path| !path.contains("since=")));
    assert_eq!(
        world.full_pass_at().as_deref(),
        Some("2001-01-01T01:00:00Z")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_within_24_hours_runs_an_incremental_pass() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let first = world.paths().len();

    world.set_clock(DAY_LATER);
    world.later_pass(&recorded_items(), &recorded_comments());
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings = world.listings(first);
    assert_eq!(listings.len(), 2, "{listings:?}");
    for listing in &listings {
        assert!(listing.contains(&format!("since={SINCE}")), "{listing}");
    }
    assert_eq!(world.full_pass_at().as_deref(), Some(SINCE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_that_finds_nothing_gone_changes_nothing() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    world
        .sync_changing(0, |world| {
            world.later_pass(&recorded_items(), &recorded_comments());
        })
        .await;
    let (seq, before) = (world.seq(), world.dump());
    assert_eq!(world.full_pass_at().as_deref(), Some(SINCE));

    world.later_pass(&recorded_items(), &recorded_comments());
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq);
    assert_eq!(world.dump(), before);
    assert_eq!(
        world.full_pass_at().as_deref(),
        Some("2001-01-01T01:00:00Z")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_advances_meta_seq_only_by_the_changed_documents() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let seq = world.seq();

    let mut items = recorded_items();
    for item in items.as_array_mut().unwrap() {
        if item["number"] == 180 {
            item["body"] = json!("M1 reads issues and pull requests as the runner App.");
        }
    }
    world.later_pass(&items, &recorded_comments());
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq + 1);
    let deleted: i64 = world
        .db()
        .query_row(
            "SELECT count(*) FROM documents WHERE deleted = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(deleted, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_keeps_an_unlisted_item_that_a_direct_read_still_returns() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let (seq, before) = (world.seq(), world.dump());

    world.later_pass(&items_without(186), &recorded_comments());
    world.ok(&item_of(186));
    world.ok(&json!([]));
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq);
    assert!(!world.document_deleted("widgets", 186, "item"));
    assert_eq!(world.dump()[2..], before[2..], "only meta.trackers moves");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_keeps_an_unlisted_comment_that_a_direct_read_still_returns() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let (seq, before) = (world.seq(), world.dump());

    world.later_pass(
        &recorded_items(),
        &comments_where(|comment| comment["id"] != 9001),
    );
    world.ok(&item_of(180));
    world.ok(&comments_on(180, |_| true));
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq);
    assert!(!world.document_deleted("widgets", 180, "comment:9001"));
    assert_eq!(world.dump()[2..], before[2..], "only meta.trackers moves");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_tombstones_an_unlisted_item_that_reads_back_in_another_repository() {
    let world = World::new().await;
    world.first_pass(DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let seq = world.seq();

    world.later_pass(&items_without(186), &recorded_comments());
    let mut moved = item_of(186);
    moved["html_url"] = json!(format!("https://github.com/{OTHER}/pull/7"));
    moved["number"] = json!(7);
    world.ok(&moved);
    world.ok(&json!([]));
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq + 1);
    assert!(world.document_deleted("widgets", 186, "item"));
}

// --- two trackers ----------------------------------------------------------------------------------

/// The source tracker's repository, and its API path.
const UP: &str = "acme-up/widgets";
const UP_REPO: &str = "/repos/acme-up/widgets";

/// A later listing's `Date` than `LATER`, and the cursor it gives.
const LATEST: &str = "Mon, 01 Jan 2001 02:00:00 GMT";

/// The steer marker, a known factory marker.
const STEER: &str = "<!-- mintswarm: steer -->";

/// `SETUP` with a source tracker `upstream` on `acme-up/widgets` after `widgets`.
fn two_tracker_setup() -> String {
    SETUP.replace(
        "  - { tracker_key: widgets, repo: acme/widgets }\n",
        "  - { tracker_key: widgets, repo: acme/widgets }\n  \
         - { tracker_key: upstream, repo: acme-up/widgets, role: source, target: widgets }\n",
    )
}

/// `value` with every `acme/widgets` moved to `acme-up/widgets`.
fn upstream(value: &Value) -> Value {
    serde_json::from_str(&value.to_string().replace("acme/widgets", UP)).unwrap()
}

/// A comment on `number` of `repository` with `id`, by `login` of `association`, saying `body`.
fn comment(
    repository: &str,
    number: u64,
    id: u64,
    login: &str,
    association: &str,
    body: &str,
) -> Value {
    json!({
        "id": id,
        "node_id": format!("IC_{id}"),
        "url": format!("https://api.github.com/repos/{repository}/issues/comments/{id}"),
        "html_url": format!("https://github.com/{repository}/issues/{number}#issuecomment-{id}"),
        "issue_url": format!("https://api.github.com/repos/{repository}/issues/{number}"),
        "user": { "login": login, "id": id, "type": "User" },
        "author_association": association,
        "body": body,
        "created_at": "2026-11-27T09:31:00Z",
        "updated_at": "2026-11-27T09:32:00Z",
    })
}

impl World {
    /// A world whose project setup lists `widgets` and the source `upstream`.
    async fn two_trackers() -> World {
        let world = World::new().await;
        fs::write(
            world.session.path().join("project-setup.yaml"),
            two_tracker_setup(),
        )
        .unwrap();
        world
    }

    /// #180's edge reads on the source tracker: its parent #100, its sub-issues #181 and #182,
    /// and its blocked-by links, #175 there and #42 in another repository.
    fn upstream_edges_180(&self) {
        self.links_180(&issue(100, UP), &[issue(181, UP), issue(182, UP)]);
        self.ok(&json!([
            {
                "number": 175,
                "state": "closed",
                "repository_url": format!("https://api.github.com/repos/{UP}"),
            },
            {
                "number": 42,
                "state": "open",
                "repository_url": "https://api.github.com/repos/acme-tools/gadgets",
            },
        ]));
    }

    /// The source tracker's reads, listing `items` and `comments` at `date`; it reads no
    /// permission.
    fn upstream_pass(&self, items: &Value, comments: &Value, date: &str) {
        self.items(items, date);
        self.comments(comments, date);
        let lists_180 = items
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["number"] == 180);
        if lists_180 {
            self.upstream_edges_180();
        }
    }

    /// Every reply of a first sync of both trackers over the recorded pages, `widgets` listed
    /// at `date` and `upstream` at `upstream_date`.
    fn first_two_tracker_pass(&self, date: &str, upstream_date: &str) {
        self.first_pass(date);
        self.upstream_pass(
            &upstream(&recorded_items()),
            &upstream(&recorded_comments()),
            upstream_date,
        );
    }

    /// The replies of a later pass of both trackers within the cache's 24 hours, over the
    /// recorded pages.
    fn later_two_tracker_pass(&self, upstream_date: &str) {
        self.later_pass(&recorded_items(), &recorded_comments());
        self.upstream_pass(
            &upstream(&recorded_items()),
            &upstream(&recorded_comments()),
            upstream_date,
        );
    }

    /// `meta.trackers`.
    fn meta_trackers(&self) -> Value {
        let trackers: String = self
            .db()
            .query_row("SELECT trackers FROM meta", [], |row| row.get(0))
            .unwrap();
        serde_json::from_str(&trackers).unwrap()
    }

    /// The text of the document `number`/`part` of `tracker`, its chunks joined.
    fn text_of(&self, tracker: &str, number: i64, part: &str) -> String {
        let db = self.db();
        let mut statement = db
            .prepare(
                "SELECT text FROM chunks WHERE tracker_key = ?1 AND number = ?2 AND part = ?3 \
                 ORDER BY ordinal",
            )
            .unwrap();
        statement
            .query_map((tracker, number, part), |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    }

    /// The live document parts of `tracker`, by number and part.
    fn live_parts(&self, tracker: &str) -> Vec<(i64, String)> {
        let db = self.db();
        let mut statement = db
            .prepare(
                "SELECT number, part FROM documents WHERE tracker_key = ?1 AND deleted = 0 \
                 ORDER BY number, part",
            )
            .unwrap();
        statement
            .query_map([tracker], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_trackers_are_synced_and_each_row_carries_its_key_and_role() {
    let world = World::two_trackers().await;
    world.first_two_tracker_pass(DATE, LATER);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.contains("widgets (acme/widgets)")
            && ran.stdout.contains("upstream (acme-up/widgets)"),
        "{}",
        ran.stdout
    );
    assert_eq!(world.seq(), 18, "four items and five documents on each");

    let rows = |query: &str| -> Vec<(String, i64, String)> {
        let db = world.db();
        let mut statement = db.prepare(query).unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let expected: Vec<(String, i64, String)> = [("upstream", "source"), ("widgets", "tracking")]
        .into_iter()
        .flat_map(|(key, role)| {
            [170, 180, 185, 186].map(|number| (key.to_owned(), number, role.to_owned()))
        })
        .collect();
    assert_eq!(
        rows("SELECT tracker_key, number, role FROM items ORDER BY tracker_key, number"),
        expected
    );
    let chunk_roles =
        rows("SELECT DISTINCT tracker_key, number, role FROM chunks ORDER BY tracker_key, number");
    assert_eq!(chunk_roles, expected);
    for tracker in ["widgets", "upstream"] {
        assert_eq!(
            world.live_parts(tracker),
            [
                (170, "item".to_owned()),
                (180, "comment:9001".to_owned()),
                (180, "item".to_owned()),
                (185, "item".to_owned()),
                (186, "item".to_owned()),
            ],
            "{tracker}"
        );
    }

    let reader = mintswarm_runner::corpus::store::CorpusReader::open(world.dir()).unwrap();
    let mut embedder = FakeEmbedder {
        model: ModelId {
            name: "fake".to_owned(),
            sha256: "00".to_owned(),
        },
        embeds: Embeds::default(),
    };
    let hits = reader
        .search(
            "REST reads with paging",
            &mintswarm_runner::corpus::lexical::Filters::default(),
            None,
            &mut embedder,
        )
        .unwrap();
    let found: BTreeSet<(String, u64)> = hits
        .iter()
        .map(|hit| (hit.tracker_key.as_str().to_owned(), hit.number.0))
        .collect();
    assert!(found.contains(&("widgets".to_owned(), 180)), "{found:?}");
    assert!(found.contains(&("upstream".to_owned(), 180)), "{found:?}");

    let edges = rows(
        "SELECT tracker_key, number, kind || ':' || target_tracker || '#' || target_number \
         FROM edges ORDER BY tracker_key, number, kind",
    );
    assert_eq!(
        edges,
        [
            (
                "upstream".to_owned(),
                180,
                "blocked_by:upstream#175".to_owned()
            ),
            ("upstream".to_owned(), 180, "parent:upstream#100".to_owned()),
            (
                "widgets".to_owned(),
                180,
                "blocked_by:widgets#175".to_owned()
            ),
            ("widgets".to_owned(), 180, "parent:widgets#100".to_owned()),
        ]
    );
    assert_eq!(
        world.meta_trackers(),
        json!([
            { "tracker_key": "widgets", "locator": "acme/widgets", "role": "tracking", "since": SINCE },
            { "tracker_key": "upstream", "locator": UP, "role": "source", "since": "2001-01-01T01:00:00Z" },
        ])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_without_an_installation_indexes_bodies_by_author_association() {
    let world = World::two_trackers().await;
    let mut items = upstream(&recorded_items());
    for item in items.as_array_mut().unwrap() {
        if item["number"] == 186 {
            item["body"] = json!("Reads the Date header of every reply.");
        }
        // owner is listed in trusted.authors, which a source ignores.
        if item["number"] == 170 {
            item["user"]["login"] = json!("owner");
            item["author_association"] = json!("NONE");
            item["body"] = json!("The sweep reads every open issue.");
        }
    }
    world.first_pass(DATE);
    world.upstream_pass(&items, &upstream(&recorded_comments()), DATE);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);

    let body = |number: i64, text: &str| world.text_of("upstream", number, "item").contains(text);
    assert!(body(180, "M1 reads issues as the runner App."), "MEMBER");
    assert!(body(185, "Closes #180."), "OWNER");
    assert!(!body(186, "Reads the Date header"), "CONTRIBUTOR");
    assert!(!body(170, "The sweep reads"), "NONE, listed");
    assert!(
        world
            .text_of("upstream", 186, "item")
            .contains("read the Date header")
    );
    let trusted: Vec<(i64, bool)> = {
        let db = world.db();
        let mut statement = db
            .prepare(
                "SELECT number, author_trusted FROM items WHERE tracker_key = 'upstream' \
                 ORDER BY number",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        trusted,
        [(170, false), (180, true), (185, true), (186, false)]
    );
    // COLLABORATOR 9001 is indexed; FIRST_TIME_CONTRIBUTOR 9002 and NONE 9003 are not.
    let comments: Vec<(i64, String)> = world
        .live_parts("upstream")
        .into_iter()
        .filter(|(_, part)| part.starts_with("comment:"))
        .collect();
    assert_eq!(comments, [(180, "comment:9001".to_owned())]);
    assert!(
        world
            .paths()
            .iter()
            .all(|path| !path.starts_with(&format!("{UP_REPO}/collaborators/"))),
        "{:?}",
        world.paths()
    );
    let rows: i64 = world
        .db()
        .query_row(
            "SELECT count(*) FROM authors WHERE tracker_key = 'upstream'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steer_marked_comment_on_a_source_is_never_indexed_as_a_factory_comment() {
    let world = World::two_trackers().await;
    let steer = format!("{STEER}\nThe maintainer chose the second option.");
    let keeper = "acme-keeper[bot]";
    let mut tracking = recorded_comments();
    tracking
        .as_array_mut()
        .unwrap()
        .push(comment(OWN, 180, 9101, keeper, "MEMBER", &steer));
    let mut source = upstream(&recorded_comments());
    let list = source.as_array_mut().unwrap();
    list.push(comment(UP, 180, 9101, keeper, "MEMBER", &steer));
    list.push(comment(UP, 180, 9102, "maintainer", "MEMBER", &steer));

    world.config();
    world.items(&recorded_items(), DATE);
    world.comments(&tracking, DATE);
    world.edges_180();
    // The keeper's login sorts first.
    world.permission(false);
    world.permissions();
    world.upstream_pass(&upstream(&recorded_items()), &source, DATE);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);

    assert!(
        world
            .live_parts("widgets")
            .contains(&(180, "comment:9101".to_owned()))
    );
    let upstream_comments: Vec<(i64, String)> = world
        .live_parts("upstream")
        .into_iter()
        .filter(|(_, part)| part.starts_with("comment:"))
        .collect();
    assert_eq!(
        upstream_comments,
        [
            (180, "comment:9001".to_owned()),
            (180, "comment:9102".to_owned())
        ]
    );
    let role: String = world
        .db()
        .query_row(
            "SELECT DISTINCT role FROM chunks WHERE tracker_key = 'upstream' AND number = 180 \
             AND part = 'comment:9102'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(role, "source");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_pass_over_two_trackers_tombstones_neither() {
    let world = World::two_trackers().await;
    world.first_two_tracker_pass(DATE, DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let (seq, first) = (world.seq(), world.paths().len());

    world.later_two_tracker_pass(LATEST);
    let ran = world.sync(&["--full"]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings = world.listings(first);
    assert_eq!(listings.len(), 4, "{listings:?}");
    assert!(listings.iter().all(|path| !path.contains("since=")));
    assert_eq!(world.seq(), seq);
    for tracker in ["widgets", "upstream"] {
        assert_eq!(world.deleted_and_live("documents", tracker), (0, 5));
        assert_eq!(world.deleted_and_live("items", tracker), (0, 4));
    }
    assert_eq!(
        world.full_pass_at().as_deref(),
        Some("2001-01-01T01:00:00Z"),
        "the first tracker's Date"
    );
    let trackers = world.meta_trackers();
    assert_eq!(trackers[0]["since"], json!("2001-01-01T01:00:00Z"));
    assert_eq!(trackers[1]["since"], json!("2001-01-01T02:00:00Z"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incremental_pass_lists_each_tracker_since_its_own_date() {
    let world = World::two_trackers().await;
    world.first_two_tracker_pass(DATE, LATER);
    assert_eq!(world.sync(&[]).await.code, 0);
    let first = world.paths().len();

    world.later_pass(&json!([]), &json!([]));
    world.upstream_pass(&json!([]), &json!([]), LATEST);
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let listings = world.listings(first);
    assert_eq!(listings.len(), 4, "{listings:?}");
    for listing in &listings[..2] {
        assert!(listing.starts_with(&format!("{REPO}/")), "{listing}");
        assert!(listing.contains(&format!("since={SINCE}")), "{listing}");
    }
    for listing in &listings[2..] {
        assert!(listing.starts_with(&format!("{UP_REPO}/")), "{listing}");
        assert!(listing.contains("since=2001-01-01T01:00:00Z"), "{listing}");
    }
    let trackers = world.meta_trackers();
    assert_eq!(trackers[0]["since"], json!("2001-01-01T01:00:00Z"));
    assert_eq!(trackers[1]["since"], json!("2001-01-01T02:00:00Z"));
    assert_eq!(world.full_pass_at().as_deref(), Some(SINCE));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_on_the_second_tracker_leaves_the_corpus_as_it_was() {
    let world = World::two_trackers().await;
    world.first_two_tracker_pass(DATE, DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let before = world.dump();

    type Script = fn(&World);
    let cases: [(&str, Script); 3] = [
        ("/issues?state=all", |world| world.refuse()),
        ("/issues/comments?", |world| {
            world.items(&upstream(&recorded_items()), LATER);
            world.refuse();
        }),
        ("/issues/180/parent", |world| {
            world.items(&upstream(&recorded_items()), LATER);
            world.comments(&upstream(&recorded_comments()), LATER);
            world.refuse();
        }),
    ];
    for (failing, script) in cases {
        let mut items = recorded_items();
        items[0]["body"] = json!("An edit the failed pass must not apply.");
        world.later_pass(&items, &recorded_comments());
        script(&world);
        let ran = world.sync(&[]).await;
        assert_failed(&ran);
        let last = world.paths().pop().unwrap();
        assert!(
            last.starts_with(&format!("{UP_REPO}{failing}")),
            "{failing}: {last}"
        );
        assert_eq!(world.dump(), before, "{failing}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tracker_dropped_from_the_setup_is_tombstoned_and_the_other_kept() {
    let world = World::two_trackers().await;
    world.first_two_tracker_pass(DATE, DATE);
    assert_eq!(world.sync(&[]).await.code, 0);
    let seq = world.seq();

    fs::write(world.session.path().join("project-setup.yaml"), SETUP).unwrap();
    world.later_pass(&recorded_items(), &recorded_comments());
    let ran = world.sync(&[]).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(world.seq(), seq + 5, "the five live documents of upstream");
    assert_eq!(world.deleted_and_live("documents", "upstream"), (5, 0));
    assert_eq!(world.deleted_and_live("items", "upstream"), (4, 0));
    assert_eq!(world.deleted_and_live("documents", "widgets"), (0, 5));
    assert_eq!(world.deleted_and_live("items", "widgets"), (0, 4));
    let leftover: i64 = world
        .db()
        .query_row(
            "SELECT count(*) FROM chunks WHERE tracker_key = 'upstream'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftover, 0);
    assert_eq!(
        world.meta_trackers(),
        json!([{ "tracker_key": "widgets", "locator": "acme/widgets", "role": "tracking", "since": "2001-01-01T01:00:00Z" }])
    );
}
