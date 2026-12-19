//! `msw-tracker` over fixture corpora written in each test with `CorpusWriter::apply` and
//! `finish_pass`, from items whose documents and chunks the domain model builds. The CLI,
//! `msw_tracker::run`, runs in-process over the corpus of a throwaway work directory, for a
//! throwaway job worktree whose `.mintswarm/job/inputs/attempt.json` names the stage and round,
//! or for no job, with a fake embedder, so no model plays any part. The built binary serves
//! views, which need no embedder, from another working directory. Failures are checked by
//! exit class and by the one `msw-tracker: ` line, never by wording. The served-results log is
//! read back line by line, and a view's `served` is decompressed and compared with the stdout.
//!
//! End to end: the built `msw-tracker` client, copied into an attempt's tool directory, answers
//! with only that directory on `PATH`, and the `TrackerLog` sink logs each call with the attempt.

// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::hash_map::DefaultHasher;
use std::ffi::OsString;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::corpus::{
    CommentFacts, Document, DocumentKey, FactoryLogins, ItemFacts, ItemState, ItemType, Part,
    Status, documents,
};
use mintswarm_domain::ids::{IssueNumber, RepoKey, RevId, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};
use mintswarm_runner::corpus::apply::{Change, CommentMeta, Edge, EdgeKind, ItemRecord};
use mintswarm_runner::corpus::embed::{EmbedError, Embedder, ModelId, normalise};
use mintswarm_runner::corpus::store::{CorpusWriter, SourceKind};
use mintswarm_runner::corpus::trackers::SyncedTracker;
use mintswarm_runner::corpus::vectors::DIMS;
use mintswarm_runner::exec::git::{GitStore, store_path};
use mintswarm_runner::exec::tools::{RequestSink, ToolDir, TrackerJob};
use mintswarm_runner::tool::msw_tracker::format::VIEW_CAP;
use mintswarm_runner::tool::msw_tracker::log::TrackerLog;
use mintswarm_runner::tool::{corpus, msw_tracker};
use serde_json::Value;
use tempfile::TempDir;

const TRACKER: &str = "widgets";
const LOCATOR: &str = "acme/widgets";
const ATTEMPT_JSON: &str = ".mintswarm/job/inputs/attempt.json";
const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const LOG: &str = ".mintswarm/job/records/tracker-plan-r2.jsonl";
const CLIENT: &str = env!("CARGO_BIN_EXE_msw-tracker");

fn key(text: &str) -> TrackerKey {
    TrackerKey::new(text).unwrap()
}

fn clock() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

// --- the fake embedder --------------------------------------------------------------------------

/// Each word of a text adds ±1 at a place its hash picks, plus a small constant, normalised.
struct FakeEmbedder {
    model: ModelId,
}

impl FakeEmbedder {
    fn new() -> FakeEmbedder {
        FakeEmbedder {
            model: ModelId {
                name: "fake".to_owned(),
                sha256: "00".to_owned(),
            },
        }
    }

    fn vector(text: &str) -> Vec<f32> {
        let mut vector = vec![0.0_f32; DIMS];
        vector[0] += 0.01;
        for word in text.split_whitespace() {
            let mut hasher = DefaultHasher::new();
            word.to_lowercase().hash(&mut hasher);
            let hash = hasher.finish();
            let sign = if hash & 1 == 0 { 1.0 } else { -1.0 };
            vector[((hash >> 1) % DIMS as u64) as usize] += sign;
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
        Ok(texts
            .iter()
            .map(|text| FakeEmbedder::vector(text))
            .collect())
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(FakeEmbedder::vector(text))
    }
}

fn fake(_: &Path) -> Result<Box<dyn Embedder>, String> {
    Ok(Box::new(FakeEmbedder::new()))
}

// --- fixture items ------------------------------------------------------------------------------

/// One fixture item of the tracker `widgets`.
#[derive(Clone)]
struct Item {
    number: u64,
    title: String,
    body: String,
    item_type: Option<ItemType>,
    state: ItemState,
    trusted: bool,
    labels: Vec<String>,
    milestone: Option<String>,
    parent: Option<u64>,
    blocked_by: Vec<u64>,
    comments: Vec<(u64, String)>,
    artefact: Option<String>,
}

fn item(number: u64, title: &str) -> Item {
    Item {
        number,
        title: title.to_owned(),
        body: String::new(),
        item_type: Some(ItemType::Implementation),
        state: ItemState::Open,
        trusted: true,
        labels: Vec::new(),
        milestone: None,
        parent: None,
        blocked_by: Vec::new(),
        comments: Vec::new(),
        artefact: None,
    }
}

impl Item {
    fn body(mut self, body: &str) -> Item {
        self.body = body.to_owned();
        self
    }

    fn typed(mut self, item_type: Option<ItemType>) -> Item {
        self.item_type = item_type;
        self
    }

    fn untrusted(mut self) -> Item {
        self.trusted = false;
        self
    }

    fn parent(mut self, parent: u64) -> Item {
        self.parent = Some(parent);
        self
    }

    fn comment(mut self, id: u64, body: &str) -> Item {
        self.comments.push((id, body.to_owned()));
        self
    }

    fn facts(&self) -> ItemFacts {
        ItemFacts {
            tracker_key: key(TRACKER),
            role: TrackerRole::Tracking,
            number: IssueNumber(self.number),
            title: self.title.clone(),
            body: self.body.clone(),
            status: Status::new(self.item_type, self.state).unwrap(),
            labels: self.labels.clone(),
            milestone: self.milestone.clone(),
            author: Login("owner".to_owned()),
            author_trusted: self.trusted,
            url: format!("https://github.com/{LOCATOR}/issues/{}", self.number),
            created_at: "2026-12-01T00:00:00Z".to_owned(),
            closed_at: None,
            parent: self.parent.map(IssueNumber),
            blocked_by: self.blocked_by.iter().copied().map(IssueNumber).collect(),
            decision_state: None,
        }
    }

    fn comment_facts(&self) -> Vec<CommentFacts> {
        self.comments
            .iter()
            .map(|(id, body)| CommentFacts {
                id: *id,
                author: Login("maintainer".to_owned()),
                author_is_bot: false,
                author_trusted: true,
                body: body.clone(),
                created_at: format!("2026-12-02T00:00:{:02}Z", id % 60),
            })
            .collect()
    }

    /// The item's changes, numbered from `seq + 1`: its fields and edges, then its documents,
    /// each comment with its author and time.
    fn changes(&self, seq: &mut i64) -> Vec<Change> {
        let facts = self.facts();
        let comment_facts = self.comment_facts();
        let mut docs = documents(&facts, &comment_facts, &FactoryLogins::default());
        if let Some(text) = &self.artefact {
            docs.push(Document {
                key: DocumentKey {
                    tracker_key: key(TRACKER),
                    number: IssueNumber(self.number),
                    part: Part::Artefact(ArtefactKind::Plan),
                },
                text: text.clone(),
                fields: docs[0].fields.clone(),
                marks: docs[0].marks,
            });
        }
        let edge = |kind, number| Edge {
            kind,
            target_tracker: key(TRACKER),
            target_number: IssueNumber(number),
        };
        let mut edges: Vec<Edge> = self
            .blocked_by
            .iter()
            .map(|number| edge(EdgeKind::BlockedBy, *number))
            .collect();
        edges.extend(
            self.parent
                .iter()
                .map(|number| edge(EdgeKind::Parent, *number)),
        );
        *seq += 1;
        let mut changes = vec![Change::Item {
            seq: *seq,
            item: ItemRecord {
                tracker_key: key(TRACKER),
                number: IssueNumber(self.number),
                fields: docs[0].fields.clone(),
                url: facts.url.clone(),
                author_trusted: self.trusted,
                edges,
            },
        }];
        for document in docs {
            let comment = match document.key.part {
                Part::Comment(id) => {
                    comment_facts
                        .iter()
                        .find(|comment| comment.id == id)
                        .map(|comment| CommentMeta {
                            author: comment.author.0.clone(),
                            created_at: comment.created_at.clone(),
                        })
                }
                _ => None,
            };
            *seq += 1;
            changes.push(Change::Upsert {
                seq: *seq,
                document,
                comment,
            });
        }
        changes
    }
}

/// Apply `items` to the corpus in `dir` and record `widgets` as its one tracking tracker.
fn fill(dir: &Path, items: &[Item]) {
    let mut writer = CorpusWriter::open(dir, SourceKind::GitHub).unwrap();
    let mut embedder = FakeEmbedder::new();
    let mut seq = writer.seq().unwrap();
    for item in items {
        for change in item.changes(&mut seq) {
            writer.apply(&change, &mut embedder).unwrap();
        }
    }
    writer
        .finish_pass(
            &[SyncedTracker {
                tracker_key: key(TRACKER),
                locator: LOCATOR.to_owned(),
                role: TrackerRole::Tracking,
                since: None,
            }],
            &[],
            None,
        )
        .unwrap();
}

/// Tombstone the item document of `number`.
fn delete(dir: &Path, number: u64) {
    let mut writer = CorpusWriter::open(dir, SourceKind::GitHub).unwrap();
    let seq = writer.seq().unwrap() + 1;
    let change = Change::Tombstone {
        seq,
        key: DocumentKey {
            tracker_key: key(TRACKER),
            number: IssueNumber(number),
            part: Part::Item,
        },
    };
    writer.apply(&change, &mut FakeEmbedder::new()).unwrap();
}

// --- the world ----------------------------------------------------------------------------------

/// A work directory with `runner.yaml`, and a job worktree whose `attempt.json` names the stage
/// `plan` and round 2.
struct World {
    runner: TempDir,
    worktree: TempDir,
}

/// One run's exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Ran {
    /// Whether stderr is exactly one `msw-tracker: ` line.
    fn one_error_line(&self) -> bool {
        self.stderr.starts_with("msw-tracker: ")
            && self.stderr.ends_with('\n')
            && self.stderr.lines().count() == 1
    }
}

impl World {
    fn new() -> World {
        let runner = TempDir::new().unwrap();
        fs::write(
            runner.path().join("runner.yaml"),
            "embedding_model_dir: models/fake\n",
        )
        .unwrap();
        let world = World {
            runner,
            worktree: TempDir::new().unwrap(),
        };
        world.attempt(&serde_json::json!({"stage": "plan", "round": 2}).to_string());
        world
    }

    /// Writes `text` as the worktree's `attempt.json`.
    fn attempt(&self, text: &str) {
        let path = self.worktree.path().join(ATTEMPT_JSON);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
    }

    fn with(items: &[Item]) -> World {
        let world = World::new();
        fill(world.dir(), items);
        world
    }

    fn dir(&self) -> &Path {
        self.runner.path()
    }

    /// Run `tool tracker` with `args` for the job, logging under its stage and round.
    fn run(&self, args: &[&str]) -> Ran {
        run_in(self.dir(), Some(self.worktree.path()), args)
    }

    /// Run `tool tracker` with `args` for no job.
    fn run_unlogged(&self, args: &[&str]) -> Ran {
        run_in(self.dir(), None, args)
    }

    /// The served-results log's lines, as written.
    fn raw_log(&self) -> Vec<String> {
        match fs::read_to_string(self.worktree.path().join(LOG)) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// The served-results log's lines.
    fn log(&self) -> Vec<Value> {
        self.raw_log()
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// `tool tracker` with `args` over the corpus of `work_dir`, for the job whose worktree is
/// `worktree`, or for no job.
fn run_in(work_dir: &Path, worktree: Option<&Path>, args: &[&str]) -> Ran {
    let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    let context = msw_tracker::Context {
        work_dir: work_dir.to_owned(),
        worktree: worktree.map(Path::to_owned),
        embedder: &fake,
        clock,
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = msw_tracker::run(&argv, &context, &mut stdout, &mut stderr);
    Ran {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

/// The cells of each data row of a search table.
fn table(stdout: &str) -> Vec<Vec<String>> {
    stdout
        .lines()
        .filter(|line| {
            line.starts_with("| ") && !line.starts_with("| Rank ") && !line.starts_with("| ---")
        })
        .map(|line| {
            let inner = line.strip_prefix("| ").unwrap().strip_suffix(" |").unwrap();
            // split on unescaped ` | `
            let mut cells = Vec::new();
            let mut cell = String::new();
            let mut chars = inner.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    cell.push(c);
                    if let Some(next) = chars.next() {
                        cell.push(next);
                    }
                } else if c == '|' && cell.ends_with(' ') && chars.peek() == Some(&' ') {
                    cell.pop();
                    chars.next();
                    cells.push(std::mem::take(&mut cell));
                } else {
                    cell.push(c);
                }
            }
            cells.push(cell);
            cells
        })
        .collect()
}

/// `served` decoded and decompressed.
fn served(line: &Value) -> Vec<u8> {
    let compressed = base64::engine::general_purpose::STANDARD
        .decode(line["served"].as_str().unwrap())
        .unwrap();
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(compressed.as_slice())
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn fixture() -> Vec<Item> {
    vec![
        item(1, "Apples in the corpus").body("Apples grow on trees and keep for weeks."),
        item(2, "Pears and apples").body("A pear is not an apple, but both are fruit."),
        item(3, "Unrelated plums").body("Plums only."),
        item(4, "Apple ideas").typed(Some(ItemType::Idea)),
    ]
}

// --- criterion 1: search ------------------------------------------------------------------------

#[test]
fn search_prints_ranked_rows() {
    let world = World::with(&fixture());
    let ran = world.run(&["search", "apples"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stderr.is_empty());
    assert!(
        ran.stdout
            .starts_with("| Rank | Tracker | Number | Type | State | Score | Title | Snippet |\n")
    );
    let rows = table(&ran.stdout);
    assert!(rows.len() >= 2, "{}", ran.stdout);
    let mut last = f64::INFINITY;
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.len(), 8, "{row:?}");
        assert_eq!(row[0], (index + 1).to_string());
        assert_eq!(row[1], TRACKER);
        assert_eq!(row[4], "open");
        let score: f64 = row[5].parse().unwrap();
        assert_eq!(row[5].split('.').nth(1).unwrap().len(), 4, "{}", row[5]);
        assert!(score <= last);
        last = score;
    }
    let numbers: Vec<&str> = rows.iter().map(|row| row[2].as_str()).collect();
    // the lexical matches lead; semantic neighbours may follow
    let mut lead = numbers[..2].to_vec();
    lead.sort_unstable();
    assert_eq!(lead, ["1", "2"], "{numbers:?}");
    let idea = rows.iter().find(|row| row[2] == "4").unwrap();
    assert_eq!(idea[3], "idea, ungroomed");
    let first = rows.iter().find(|row| row[2] == "1").unwrap();
    assert_eq!(first[3], "implementation");
    assert_eq!(first[6], "Apples in the corpus");

    // the limit and the filters
    let ran = world.run(&["search", "apples", "--limit", "1", "--type", "idea"]);
    let rows = table(&ran.stdout);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][2], "4");
    let ran = world.run(&["search", "apples", "--state", "closed"]);
    assert_eq!(ran.code, 0);
    assert!(table(&ran.stdout).is_empty());
}

#[test]
fn a_long_snippet_is_cut_to_200_characters() {
    let long = format!(
        "Apples {}",
        "and more words about the orchard | ".repeat(40)
    );
    let world = World::with(&[item(1, "Orchard").body(&long)]);
    let ran = world.run(&["search", "orchard"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let rows = table(&ran.stdout);
    let snippet = &rows[0][7];
    assert!(
        snippet.chars().count() <= 200,
        "{}",
        snippet.chars().count()
    );
    assert!(snippet.ends_with('…'));
    assert!(snippet.starts_with("Apples and more words"));
}

#[test]
fn a_title_only_item_has_an_empty_snippet() {
    let world = World::with(&[item(1, "Stranger apples")
        .body("Untrusted body text about apples.")
        .untrusted()]);
    let ran = world.run(&["search", "apples"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let rows = table(&ran.stdout);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][6], "Stranger apples");
    assert_eq!(rows[0][7], "");
    assert!(!ran.stdout.contains("Untrusted body"));
}

#[test]
fn a_title_hit_snippets_the_first_body_chunk() {
    let world =
        World::with(&[item(1, "Quinces").body("First paragraph here.\n\n# Later\n\nMore.")]);
    let ran = world.run(&["search", "quinces"]);
    let rows = table(&ran.stdout);
    assert_eq!(rows[0][7], "First paragraph here.");
}

#[test]
fn a_comment_hit_snippets_the_comment() {
    let world = World::with(&[
        item(1, "Gates").body("Gate selection."),
        item(2, "Other").comment(21, "The zucchini comment is here."),
    ]);
    let ran = world.run(&["search", "zucchini"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let rows = table(&ran.stdout);
    assert_eq!(rows[0][2], "2");
    assert_eq!(rows[0][7], "The zucchini comment is here.");
}

#[test]
fn nothing_matching_prints_one_line() {
    let world = World::with(&fixture());
    let ran = world.run(&["search", "   "]);
    assert_eq!(ran.code, 0);
    assert_eq!(ran.stdout, "No items match.\n");
}

#[test]
fn the_type_cell_matches_the_seed() {
    let world = World::with(&[
        item(1, "Child").body("Body.").parent(4),
        item(4, "Apple ideas").typed(Some(ItemType::Idea)),
    ]);
    let context = corpus::Context {
        cwd: world.worktree.path().to_owned(),
        work_dir: world.dir().to_owned(),
        worktree: Some(world.worktree.path().to_owned()),
        env: &|_| None,
        api_base: "http://127.0.0.1:9",
        embedder: &fake,
        now: 0,
    };
    let argv: Vec<OsString> = ["seed", "--issue", "1", "--stage", "plan", "--round", "2"]
        .iter()
        .map(OsString::from)
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(corpus::dispatch(&argv, &context, &mut out, &mut err), 0);
    let seed = fs::read_to_string(
        world
            .worktree
            .path()
            .join(".mintswarm/job/inputs/tracker.md"),
    )
    .unwrap();
    let seed_cell = seed
        .lines()
        .find(|line| line.starts_with("| 4 |"))
        .unwrap()
        .split(" | ")
        .nth(1)
        .unwrap()
        .to_owned();
    let rows = table(&world.run(&["search", "apple ideas"]).stdout);
    let row = rows.iter().find(|row| row[2] == "4").unwrap();
    assert_eq!(row[3], seed_cell);
}

// --- criterion 2: view --------------------------------------------------------------------------

#[test]
fn view_prints_header_title_body_and_comments() {
    let mut seven = item(7, "Seven | sevens")
        .body("The body of seven.\n\n## Detail\n\nDetailed text.")
        .parent(1)
        .comment(12, "First comment.")
        .comment(15, "Second comment.");
    seven.labels = vec!["corpus".to_owned(), "runner".to_owned()];
    seven.milestone = Some("M1".to_owned());
    seven.blocked_by = vec![3, 2];
    seven.artefact = Some("The approved plan text.".to_owned());
    let world = World::with(&[item(1, "Parent"), seven]);
    let ran = world.run(&["view", "7"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let expected = format!(
        "Tracker: widgets (tracking)\n\
         Number: 7\n\
         Type: implementation\n\
         State: open\n\
         Author: trusted\n\
         Milestone: M1\n\
         Parent: widgets#1\n\
         Blocked by: widgets#2, widgets#3\n\
         Labels: corpus, runner\n\
         URL: https://github.com/{LOCATOR}/issues/7\n\
         \n\
         # Seven | sevens\n\
         \n\
         The body of seven.\n\
         \n\
         Detail\n\
         \n\
         Detailed text.\n\
         \n\
         ## Comment 12 by maintainer at 2026-12-02T00:00:12Z\n\
         \n\
         First comment.\n\
         \n\
         ## Comment 15 by maintainer at 2026-12-02T00:00:15Z\n\
         \n\
         Second comment.\n\
         \n\
         ## Artefact plan\n\
         \n\
         The approved plan text.\n"
    );
    assert_eq!(ran.stdout, expected);

    let ran = world.run(&["view", "1", "--tracker", TRACKER]);
    assert_eq!(ran.code, 0);
    assert!(
        ran.stdout
            .contains("Parent: none\nBlocked by: none\nLabels: none\n")
    );
    assert!(ran.stdout.ends_with("\n# Parent\n"));
}

#[test]
fn view_shows_an_untrusted_item_by_title_alone() {
    let world = World::with(&[item(5, "Stranger").body("Hidden body.").untrusted()]);
    let ran = world.run(&["view", "5"]);
    assert_eq!(ran.code, 0);
    assert!(ran.stdout.contains("Author: not trusted\n"));
    assert!(ran.stdout.ends_with("\n# Stranger\n"));
}

#[test]
fn view_over_40_kb_is_cut_with_a_note() {
    let body: String = (0..1200)
        .map(|n| format!("Paragraph {n} of a very long body.\n\n"))
        .collect();
    let world = World::with(&[item(9, "Long").body(&body).comment(91, "Tail comment.")]);
    let ran = world.run(&["view", "9"]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.len() <= VIEW_CAP, "{}", ran.stdout.len());
    let (kept, note) = ran.stdout.trim_end().rsplit_once('\n').unwrap();
    assert!(note.contains(&format!("{} of", kept.len() + 1)), "{note}");
    assert!(note.contains("the title and body"), "{note}");
    assert!(!ran.stdout.contains("Tail comment."));
}

// --- criterion 3: exits -------------------------------------------------------------------------

#[test]
fn an_unknown_or_deleted_item_exits_3() {
    let world = World::with(&fixture());
    delete(world.dir(), 2);
    for args in [
        &["view", "99"][..],
        &["view", "2"],
        &["view", "1", "--tracker", "elsewhere"],
    ] {
        let ran = world.run(args);
        assert_eq!(ran.code, 3, "{args:?}");
        assert!(ran.stdout.is_empty());
        assert!(ran.one_error_line(), "{:?}", ran.stderr);
    }
}

#[test]
fn usage_errors_exit_2() {
    let world = World::with(&fixture());
    for args in [
        &[][..],
        &["search"],
        &["search", "a", "--limit", "51"],
        &["search", "a", "--tracker", "elsewhere"],
        &["view", "x"],
    ] {
        let ran = world.run(args);
        assert_eq!(ran.code, 2, "{args:?}");
        assert!(ran.stdout.is_empty());
        assert!(ran.one_error_line(), "{:?}", ran.stderr);
    }
}

#[test]
fn a_missing_corpus_exits_4() {
    // the work directory holds no corpus
    let world = World::new();
    for args in [&["search", "apples"][..], &["view", "1"]] {
        let ran = world.run(args);
        assert_eq!(ran.code, 4, "{args:?}");
        assert!(ran.one_error_line(), "{:?}", ran.stderr);
        let unlogged = world.run_unlogged(args);
        assert_eq!(unlogged.code, 4, "{args:?}");
        assert!(unlogged.one_error_line(), "{:?}", unlogged.stderr);
    }
    assert_eq!(world.log().len(), 2);
}

#[test]
fn a_worktree_without_a_valid_attempt_exits_4_and_writes_nothing() {
    let world = World::with(&fixture());
    // no attempt.json at all: exit 4, or 2 for a usage error
    let bare = TempDir::new().unwrap();
    let ran = run_in(world.dir(), Some(bare.path()), &["view", "1"]);
    assert_eq!(ran.code, 4);
    assert!(ran.stdout.is_empty());
    assert!(ran.one_error_line(), "{:?}", ran.stderr);
    assert_eq!(run_in(world.dir(), Some(bare.path()), &["view"]).code, 2);
    assert_eq!(fs::read_dir(bare.path()).unwrap().count(), 0);
    // an attempt.json that does not name a stage and a positive round
    for text in [
        "not json",
        r#"{"stage": "plan"}"#,
        r#"{"stage": "Plan", "round": 2}"#,
        r#"{"stage": "plan", "round": 0}"#,
    ] {
        world.attempt(text);
        let ran = world.run(&["view", "1"]);
        assert_eq!(ran.code, 4, "{text}");
        assert!(ran.one_error_line(), "{:?}", ran.stderr);
    }
    assert!(world.raw_log().is_empty());
}

#[test]
fn a_call_for_no_job_is_served_the_same_and_writes_nothing() {
    let world = World::with(&fixture());
    let calls: [&[&str]; 4] = [
        &["search", "apples", "--limit", "2"],
        &["search"],
        &["view", "99"],
        &["view", "1"],
    ];
    for args in calls {
        let unlogged = world.run_unlogged(args);
        let logged = world.run(args);
        assert_eq!(unlogged.code, logged.code, "{args:?}");
        assert_eq!(unlogged.stdout, logged.stdout, "{args:?}");
        assert_eq!(unlogged.stderr, logged.stderr, "{args:?}");
    }
    // only the logged calls wrote, and nothing was written for a job in the work directory
    assert_eq!(world.log().len(), calls.len());
    assert!(!world.dir().join(".mintswarm").exists());
}

#[test]
fn the_binary_serves_the_work_directory_from_any_working_directory() {
    let world = World::with(&fixture());
    let elsewhere = TempDir::new().unwrap();
    let expected = world.run_unlogged(&["view", "1"]);
    assert_eq!(expected.code, 0);
    let work_dir = world.dir().to_str().unwrap();
    let joined = format!("--work-dir={work_dir}");
    for global in [vec!["--work-dir", work_dir], vec![joined.as_str()]] {
        let out = Command::new(BIN)
            .current_dir(elsewhere.path())
            .args(&global)
            .args(["tool", "tracker", "view", "1"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected.stdout);
    }
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    // the work directory is the current directory when --work-dir is not given
    let out = Command::new(BIN)
        .current_dir(world.dir())
        .args(["tool", "tracker", "view", "1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected.stdout);
    // with --worktree, the call is logged in that job's served-results log
    let out = Command::new(BIN)
        .current_dir(elsewhere.path())
        .args(["--work-dir", work_dir, "tool", "tracker", "--worktree"])
        .arg(world.worktree.path())
        .args(["view", "1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected.stdout);
    assert_eq!(world.log().len(), 1);
    assert_eq!(world.log()[0]["stage"], "plan");
    // the tool is `tracker`; the old name is no tool
    let out = Command::new(BIN)
        .current_dir(world.dir())
        .args(["tool", "msw-tracker", "view", "1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

#[test]
fn an_embedder_that_does_not_open_exits_4() {
    let world = World::with(&fixture());
    let context = msw_tracker::Context {
        work_dir: world.dir().to_owned(),
        worktree: Some(world.worktree.path().to_owned()),
        embedder: &|_| Err("no model".to_owned()),
        clock,
    };
    let argv = [OsString::from("search"), OsString::from("apples")];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(msw_tracker::run(&argv, &context, &mut out, &mut err), 4);
    // a view needs no embedder
    let argv = [OsString::from("view"), OsString::from("1")];
    assert_eq!(msw_tracker::run(&argv, &context, &mut out, &mut err), 0);
}

// --- criterion 4: the served-results log --------------------------------------------------------

#[test]
fn every_call_appends_one_line() {
    let world = World::with(&fixture());
    let calls: [(&[&str], u8); 4] = [
        (&["search", "apples", "--limit", "2"], 0),
        (&["search"], 2),
        (&["view", "99"], 3),
        (&["view", "1"], 0),
    ];
    for (args, exit) in calls {
        assert_eq!(world.run(args).code, exit, "{args:?}");
    }
    let lines = world.log();
    let raw = world.raw_log();
    assert_eq!(lines.len(), calls.len());
    for ((line, raw), (args, exit)) in lines.iter().zip(&raw).zip(calls) {
        let mut expected = vec![
            "v", "at", "stage", "round", "argv", "exit", "corpus", "rows",
        ];
        if args.first() == Some(&"view") {
            expected.push("served");
        }
        let mut keys: Vec<&str> = line
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let mut sorted = expected.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted, "{args:?}");
        // the keys as written, in order
        let places: Vec<usize> = expected
            .iter()
            .map(|key| raw.find(&format!("\"{key}\":")).unwrap())
            .collect();
        assert!(places.is_sorted(), "{raw}");
        assert_eq!(line["v"], 1);
        assert_eq!(line["at"], "2027-01-15T08:00:00Z");
        assert_eq!(line["stage"], "plan");
        assert_eq!(line["round"], 2);
        assert_eq!(line["exit"], exit);
        let argv: Vec<&str> = line["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert_eq!(argv, args);
    }
    let search = &lines[0];
    assert_eq!(search["corpus"]["source"], "github");
    assert!(search["corpus"]["seq"].as_i64().unwrap() > 0);
    let rows = search["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let row_keys = [
        "tracker",
        "number",
        "type",
        "state",
        "first_seq",
        "score",
        "title",
    ];
    let mut keys: Vec<&str> = rows[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut sorted = row_keys;
    sorted.sort_unstable();
    assert_eq!(keys, sorted);
    let places: Vec<usize> = row_keys
        .iter()
        .map(|key| raw[0].find(&format!("\"{key}\":")).unwrap())
        .collect();
    assert!(places.is_sorted(), "{}", raw[0]);
    assert!(rows[0]["score"].is_f64());
    assert_eq!(lines[1]["corpus"], Value::Null);
    assert!(lines[1]["rows"].as_array().unwrap().is_empty());
    let view = &lines[3]["rows"][0];
    assert_eq!(view["number"], 1);
    assert_eq!(view["first_seq"], 1);
    assert_eq!(view["score"], Value::Null);
    assert_eq!(view["type"], "implementation");
}

#[test]
fn the_view_entry_decompresses_to_the_stdout() {
    let body: String = (0..1200)
        .map(|n| format!("Paragraph {n} of a very long body.\n\n"))
        .collect();
    let world = World::with(&[
        item(1, "Short").body("Short body."),
        item(9, "Long").body(&body),
    ]);
    let short = world.run(&["view", "1"]);
    let long = world.run(&["view", "9"]);
    let missing = world.run(&["view", "5"]);
    let lines = world.log();
    assert_eq!(served(&lines[0]), short.stdout.as_bytes());
    assert_eq!(served(&lines[1]), long.stdout.as_bytes());
    assert!(long.stdout.len() <= VIEW_CAP);
    assert_eq!(served(&lines[2]), missing.stdout.as_bytes());
    assert!(missing.stdout.is_empty());
}

// --- criterion 6: under the runner --------------------------------------------------------------

/// An attempt's tool directory serving `world`'s corpus to `log`, and the directory of its
/// store.
fn tool_dir(world: &World, log: TrackerLog, attempt: &str) -> (ToolDir, TempDir) {
    let state = TempDir::new().unwrap();
    let path = store_path(state.path(), &RepoKey::new("repo").unwrap());
    let probe = ProbeResult {
        id: "tool.git".to_owned(),
        source: String::new(),
        // 2026-11-26T00:00:00Z.
        observed_at: Some(Timestamp {
            seconds: 1_795_651_200,
            nanos: 0,
        }),
        result: Some(probe_result::Result::Unknown(probe_result::Unknown {})),
    };
    let store = GitStore::create(&path, &probe).unwrap();
    let missing = RevId("0".repeat(40));
    let tools = ToolDir::create(
        attempt,
        Path::new(CLIENT).parent().unwrap(),
        Arc::new(store),
        missing.clone(),
        missing,
        TrackerJob {
            corpus_dir: world.dir().to_owned(),
            embedder: Box::new(fake),
        },
        Arc::new(log) as Arc<dyn RequestSink>,
    )
    .unwrap();
    (tools, state)
}

/// `msw-tracker args`, found on a `PATH` of only the tool directory, run from elsewhere.
fn run_client(tools: &ToolDir, args: &[&str]) -> std::process::Output {
    let elsewhere = TempDir::new().unwrap();
    Command::new("msw-tracker")
        .env_clear()
        .env("PATH", tools.path())
        .current_dir(elsewhere.path())
        .args(args)
        .output()
        .expect("msw-tracker runs from PATH")
}

#[test]
fn the_tracker_client_on_path_is_answered_and_logged() {
    let world = World::with(&fixture());
    let log = TrackerLog::new(world.worktree.path(), "plan", 2, clock);
    let attempt = format!("tracker{}", std::process::id());
    let (tools, _state) = tool_dir(&world, log, &attempt);
    let run = |args: &[&str]| run_client(&tools, args);
    let search = run(&["search", "apples"]);
    assert_eq!(String::from_utf8_lossy(&search.stderr), "");
    assert_eq!(search.status.code(), Some(0));
    let search_out = String::from_utf8(search.stdout).unwrap();
    assert!(table(&search_out).len() >= 2, "{search_out}");
    // the embedder is kept for the attempt: a second search works the same
    assert_eq!(run(&["search", "pears"]).status.code(), Some(0));
    let view = run(&["view", "1"]);
    assert_eq!(view.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&view.stdout).contains("# Apples in the corpus\n"));
    let unknown = run(&["view", "99"]);
    assert_eq!(unknown.status.code(), Some(3));

    let lines = world.log();
    assert_eq!(lines.len(), 4);
    for line in &lines {
        assert_eq!(line["attempt"], attempt.as_str());
    }
    assert_eq!(served(&lines[2]), view.stdout);
    assert_eq!(lines[3]["exit"], 3);
    tools.close().unwrap();
}

#[test]
fn under_the_runner_an_unwritten_log_withholds_the_output() {
    let world = World::with(&fixture());
    // a file where the records directory goes: no line can be appended
    let records = world.worktree.path().join(".mintswarm/job/records");
    fs::write(&records, "").unwrap();
    let log = TrackerLog::new(world.worktree.path(), "plan", 2, clock);
    let attempt = format!("unlogged{}", std::process::id());
    let (tools, _state) = tool_dir(&world, log, &attempt);
    for args in [&["view", "1"][..], &["search", "apples"]] {
        let ran = run_client(&tools, args);
        assert_eq!(ran.status.code(), Some(5), "{args:?}");
        assert!(ran.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8(ran.stderr).unwrap();
        assert!(stderr.starts_with("msw-tracker: "), "{stderr}");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
    }
    tools.close().unwrap();
}
