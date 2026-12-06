//! `mintswarm-runner tool corpus seed` over fixture corpora written in each test with
//! `CorpusWriter::apply` and `finish_pass`, from items whose documents and chunks the domain model
//! builds. `corpus::dispatch` runs in a throwaway worktree with a fake embedder injected through
//! the context, so no model plays any part. Failures are checked by exit class and by what was
//! written, never by wording. The rebuild of an item's text from its chunks is checked on chunks
//! the domain model cut.

// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::hash_map::DefaultHasher;
use std::ffi::OsString;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use mintswarm_domain::corpus::{
    CommentFacts, FactoryLogins, ItemFacts, ItemState, ItemType, Part, Status, documents,
};
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::source_ref::{RepoLocator, references};
use mintswarm_domain::tracker::Login;
use mintswarm_runner::corpus::apply::{Change, Edge, EdgeKind, ItemRecord};
use mintswarm_runner::corpus::embed::{EmbedError, Embedder, ModelId, normalise};
use mintswarm_runner::corpus::rebuild::item_texts;
use mintswarm_runner::corpus::store::{CorpusReader, CorpusWriter, SourceKind};
use mintswarm_runner::corpus::stored::StoredChunk;
use mintswarm_runner::corpus::trackers::SyncedTracker;
use mintswarm_runner::corpus::vectors::DIMS;
use mintswarm_runner::tool::corpus;
use serde_json::Value;
use tempfile::TempDir;

const TRACKER: &str = "widgets";
const LOCATOR: &str = "acme/widgets";
const RUNNER: &str = "/opt/mintswarm/bin/mintswarm-runner";
const TRACKER_MD: &str = ".mintswarm/job/inputs/tracker.md";
const CORPUS_JSON: &str = ".mintswarm/job/corpus.json";

fn key(text: &str) -> TrackerKey {
    TrackerKey::new(text).unwrap()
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

// --- fixture items ------------------------------------------------------------------------------

/// One fixture item of the tracker `widgets`.
#[derive(Clone)]
struct Item {
    number: u64,
    title: String,
    body: String,
    item_type: Option<ItemType>,
    state: ItemState,
    milestone: Option<String>,
    parent: Option<u64>,
    blocked_by: Vec<u64>,
    comments: Vec<(u64, String)>,
}

fn item(number: u64, title: &str) -> Item {
    Item {
        number,
        title: title.to_owned(),
        body: String::new(),
        item_type: Some(ItemType::Implementation),
        state: ItemState::Open,
        milestone: None,
        parent: None,
        blocked_by: Vec::new(),
        comments: Vec::new(),
    }
}

impl Item {
    fn body(mut self, body: &str) -> Item {
        self.body = body.to_owned();
        self
    }

    fn closed(mut self) -> Item {
        self.state = ItemState::Closed;
        self
    }

    fn milestone(mut self, milestone: &str) -> Item {
        self.milestone = Some(milestone.to_owned());
        self
    }

    fn parent(mut self, parent: u64) -> Item {
        self.parent = Some(parent);
        self
    }

    fn blocked_by(mut self, numbers: &[u64]) -> Item {
        self.blocked_by = numbers.to_vec();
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
            labels: Vec::new(),
            milestone: self.milestone.clone(),
            author: Login("owner".to_owned()),
            author_trusted: true,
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
                created_at: "2026-12-02T00:00:00Z".to_owned(),
            })
            .collect()
    }

    /// The item's changes: its fields and edges, then its documents.
    fn changes(&self) -> Vec<Change> {
        let facts = self.facts();
        let docs = documents(&facts, &self.comment_facts(), &FactoryLogins::default());
        let edge = |kind, number| Edge {
            kind,
            target_tracker: key(TRACKER),
            target_number: IssueNumber(number),
        };
        let mut edges: Vec<Edge> = self
            .parent
            .iter()
            .map(|number| edge(EdgeKind::Parent, *number))
            .collect();
        edges.extend(
            self.blocked_by
                .iter()
                .map(|number| edge(EdgeKind::BlockedBy, *number)),
        );
        let mut changes = vec![Change::Item {
            seq: 0,
            item: ItemRecord {
                tracker_key: key(TRACKER),
                number: IssueNumber(self.number),
                fields: docs[0].fields.clone(),
                url: facts.url.clone(),
                author_trusted: true,
                edges,
            },
        }];
        changes.extend(docs.into_iter().map(|document| Change::Upsert {
            seq: 0,
            document,
            comment: None,
        }));
        changes
    }
}

/// `change` renumbered as `seq`.
fn numbered(change: Change, seq: i64) -> Change {
    match change {
        Change::Item { item, .. } => Change::Item { seq, item },
        Change::Upsert {
            document, comment, ..
        } => Change::Upsert {
            seq,
            document,
            comment,
        },
        Change::Tombstone { key, .. } => Change::Tombstone { seq, key },
    }
}

fn synced(tracker_key: &str, locator: &str, role: TrackerRole) -> SyncedTracker {
    SyncedTracker {
        tracker_key: key(tracker_key),
        locator: locator.to_owned(),
        role,
        since: None,
    }
}

/// Apply `items` to the corpus in `dir`, numbering from its `meta.seq`, and return the new seq.
fn add(dir: &Path, items: &[Item]) -> i64 {
    let mut writer = CorpusWriter::open(dir, SourceKind::GitHub).unwrap();
    let mut embedder = FakeEmbedder::new();
    let mut seq = writer.seq().unwrap();
    for change in items.iter().flat_map(Item::changes) {
        seq += 1;
        writer.apply(&numbered(change, seq), &mut embedder).unwrap();
    }
    seq
}

/// Tombstone the item document of `number`.
fn delete(dir: &Path, number: u64) {
    let mut writer = CorpusWriter::open(dir, SourceKind::GitHub).unwrap();
    let seq = writer.seq().unwrap() + 1;
    let change = Change::Tombstone {
        seq,
        key: mintswarm_domain::corpus::DocumentKey {
            tracker_key: key(TRACKER),
            number: IssueNumber(number),
            part: Part::Item,
        },
    };
    writer.apply(&change, &mut FakeEmbedder::new()).unwrap();
}

/// Record `trackers` in `meta.trackers`.
fn set_trackers(dir: &Path, trackers: &[SyncedTracker]) {
    let mut writer = CorpusWriter::open(dir, SourceKind::GitHub).unwrap();
    writer.finish_pass(trackers, &[], None).unwrap();
}

// --- the world ----------------------------------------------------------------------------------

/// A runner directory with `runner.yaml`, and a job worktree the tool runs in.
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

impl World {
    fn new() -> World {
        let runner = TempDir::new().unwrap();
        fs::write(
            runner.path().join("runner.yaml"),
            "embedding_model_dir: models/fake\n",
        )
        .unwrap();
        World {
            runner,
            worktree: TempDir::new().unwrap(),
        }
    }

    /// A world whose corpus holds `items`, with `widgets` as its one tracker.
    fn with(items: &[Item]) -> World {
        let world = World::new();
        add(world.dir(), items);
        set_trackers(
            world.dir(),
            &[synced(TRACKER, LOCATOR, TrackerRole::Tracking)],
        );
        world
    }

    fn dir(&self) -> &Path {
        self.runner.path()
    }

    fn seq(&self) -> i64 {
        CorpusReader::open(self.dir()).unwrap().seq().unwrap()
    }

    fn run_with(&self, argv: &[OsString], open: corpus::OpenEmbedder<'_>) -> Ran {
        let context = corpus::Context {
            cwd: self.worktree.path().to_owned(),
            runner_binary: PathBuf::from(RUNNER),
            env: &|_| None,
            api_base: "http://127.0.0.1:9",
            embedder: open,
            now: 0,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = corpus::dispatch(argv, &context, &mut stdout, &mut stderr);
        Ran {
            code,
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
        }
    }

    fn seed_args(&self, issue: u64) -> Vec<OsString> {
        [
            "seed",
            "--issue",
            &issue.to_string(),
            "--runner-dir",
            self.dir().to_str().unwrap(),
            "--stage",
            "plan",
            "--round",
            "2",
        ]
        .iter()
        .map(OsString::from)
        .collect()
    }

    fn seed(&self, issue: u64) -> Ran {
        self.run_with(&self.seed_args(issue), &|_| {
            Ok(Box::new(FakeEmbedder::new()))
        })
    }

    fn tracker_md(&self) -> String {
        fs::read_to_string(self.worktree.path().join(TRACKER_MD)).unwrap()
    }

    /// Whether the tool wrote nothing: no `.mintswarm` in the worktree at all.
    fn wrote_nothing(&self) -> bool {
        !self.worktree.path().join(".mintswarm").exists()
    }
}

/// The first cell of each table row of `tracker_md`.
fn rows(tracker_md: &str) -> Vec<String> {
    tracker_md
        .lines()
        .filter(|line| {
            line.starts_with("| ") && !line.starts_with("| # ") && !line.starts_with("| ---")
        })
        .map(|line| {
            line.split(" | ")
                .next()
                .unwrap()
                .trim_start_matches("| ")
                .to_owned()
        })
        .collect()
}

fn numbers(cells: &[&str]) -> Vec<String> {
    cells.iter().map(|cell| (*cell).to_owned()).collect()
}

// --- acceptance criteria ------------------------------------------------------------------------

/// Issue 10 with parent 1, sub-issues 11 and 12, blocked by 5 (closed), blocking 30, a body
/// mention of 7 and a comment mention of 8; siblings 13 (open) and 14 (closed) under 1;
/// milestone items 15 and 16; and open items 20 and 21, and closed 22, that only search finds.
fn reference_world() -> World {
    let words = "sprocket calibration";
    World::with(&[
        item(1, "Parent design"),
        item(5, "Blocking groundwork").closed(),
        item(7, "Mentioned in the body"),
        item(8, "Mentioned in a comment"),
        item(10, "Sprocket calibration seed")
            .body("Calibrate each sprocket; see #7.\n\nMore detail follows.")
            .parent(1)
            .blocked_by(&[5])
            .milestone("M1")
            .comment(900, "This also touches #8."),
        item(11, "First sub-issue").parent(10),
        item(12, "Second sub-issue").parent(10),
        item(13, "Open sibling").parent(1),
        item(14, "Closed sibling").parent(1).closed(),
        item(15, "Milestone work").milestone("M1"),
        item(16, "More milestone work").milestone("M1"),
        item(20, &format!("Open {words} tool")),
        item(21, &format!("{words} notes")).body(words),
        item(22, &format!("Closed {words}")).closed(),
        item(30, "Waits on the seed").blocked_by(&[10]),
    ])
}

#[test]
fn seed_lists_references_before_neighbours_and_search() {
    let world = reference_world();
    let ran = world.seed(10);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(!ran.stdout.is_empty());
    let cells = rows(&world.tracker_md());
    assert_eq!(
        cells[..10],
        numbers(&["1", "11", "12", "5", "30", "7", "8", "13", "15", "16"])[..],
        "{cells:?}"
    );
    let search = &cells[10..];
    assert!(search.contains(&"20".to_owned()), "{cells:?}");
    assert!(search.contains(&"21".to_owned()), "{cells:?}");
    for absent in ["10", "14", "22"] {
        assert!(!cells.contains(&absent.to_owned()), "{absent} in {cells:?}");
    }
    let mut unique = cells.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), cells.len());
    assert!(cells.len() <= 20);
    assert!(world.tracker_md().contains("\nRows left out: 0;"));
}

#[test]
fn a_closed_reference_is_kept_and_a_closed_sibling_left_out() {
    let world = reference_world();
    assert_eq!(world.seed(10).code, 0);
    let md = world.tracker_md();
    assert!(
        md.contains("| 5 | implementation | closed | Blocking groundwork |"),
        "{md}"
    );
    assert!(!md.contains("Closed sibling"), "{md}");
}

#[test]
fn twenty_five_milestone_items_give_twenty_rows_and_no_search_row() {
    let mut items = vec![item(50, "Big milestone gear").milestone("Big")];
    items.extend((51..=75).map(|number| item(number, &format!("Part {number}")).milestone("Big")));
    items.push(item(80, "Big milestone gear search only"));
    let world = World::with(&items);
    let ran = world.seed(50);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let cells = rows(&world.tracker_md());
    let expected: Vec<String> = (51..=70).map(|number: u64| number.to_string()).collect();
    assert_eq!(cells, expected);
    assert!(world.tracker_md().contains("\nRows left out: 5;"));
}

#[test]
fn the_seed_records_its_seq_and_is_byte_stable() {
    let world = reference_world();
    let seq = world.seq();
    assert_eq!(world.seed(10).code, 0);
    let first = world.tracker_md();
    assert!(
        first.contains(&format!("at seq {seq} for issue 10.")),
        "{first}"
    );
    assert_eq!(world.seed(10).code, 0);
    assert_eq!(world.tracker_md(), first);
    add(world.dir(), &[item(40, "Unrelated")]);
    assert_eq!(world.seed(10).code, 0);
    assert!(
        world
            .tracker_md()
            .contains(&format!("at seq {} for issue 10.", seq + 2))
    );
}

#[test]
fn the_seed_reads_one_snapshot() {
    let world = reference_world();
    let seq = world.seq();
    let dir = world.dir().to_owned();
    let open = |_: &Path| -> Result<Box<dyn Embedder>, String> {
        let before = CorpusReader::open(&dir).unwrap().seq().unwrap();
        add(
            &dir,
            &[item(99, "Sprocket calibration sprocket calibration")],
        );
        let after = CorpusReader::open(&dir).unwrap().seq().unwrap();
        assert!(after > before);
        Ok(Box::new(FakeEmbedder::new()))
    };
    let ran = world.run_with(&world.seed_args(10), &open);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let md = world.tracker_md();
    assert!(md.contains(&format!("at seq {seq} for issue 10.")), "{md}");
    assert!(!rows(&md).contains(&"99".to_owned()), "{md}");
    let now = world.seq();
    assert!(now > seq);
    assert_eq!(world.seed(10).code, 0);
    let md = world.tracker_md();
    assert!(md.contains(&format!("at seq {now} for issue 10.")), "{md}");
    assert!(rows(&md)[10..].contains(&"99".to_owned()), "{md}");
}

#[test]
fn an_outside_reference_is_not_in_the_corpus() {
    let world = World::with(&[item(10, "Cross references")
        .body("See other/repo#3 and https://github.com/else/where/issues/4 for context.")]);
    assert_eq!(world.seed(10).code, 0);
    let md = world.tracker_md();
    assert!(
        md.contains("| other/repo#3 | - | not in the corpus |  |"),
        "{md}"
    );
    assert!(
        md.contains("| else/where#4 | - | not in the corpus |  |"),
        "{md}"
    );
}

#[test]
fn a_deleted_reference_is_not_in_the_corpus() {
    let world = World::with(&[
        item(6, "Gone soon"),
        item(10, "Refers to a deleted item").body("Follows #6."),
    ]);
    delete(world.dir(), 6);
    assert_eq!(world.seed(10).code, 0);
    let md = world.tracker_md();
    assert!(md.contains("| 6 | - | not in the corpus |  |"), "{md}");
    assert!(!md.contains("Gone soon"), "{md}");
}

#[test]
fn corpus_json_names_the_directory_and_the_binary() {
    let world = World::with(&[item(10, "Corpus handover")]);
    assert_eq!(world.seed(10).code, 0);
    let text = fs::read_to_string(world.worktree.path().join(CORPUS_JSON)).unwrap();
    assert!(text.ends_with('\n'));
    let json: Value = serde_json::from_str(&text).unwrap();
    let canonical = fs::canonicalize(world.dir()).unwrap();
    assert_eq!(json["corpus_dir"], canonical.to_str().unwrap());
    assert_eq!(json["runner"], RUNNER);
    assert_eq!(json["stage"], "plan");
    assert_eq!(json["round"], 2);
}

#[test]
fn a_relative_runner_dir_resolves_against_the_worktree() {
    let world = World::with(&[item(10, "Relative directory")]);
    let link = world.worktree.path().join("runner-link");
    std::os::unix::fs::symlink(world.dir(), &link).unwrap();
    let mut argv = world.seed_args(10);
    argv[4] = OsString::from("runner-link");
    let ran = world.run_with(&argv, &|_| Ok(Box::new(FakeEmbedder::new())));
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let text = fs::read_to_string(world.worktree.path().join(CORPUS_JSON)).unwrap();
    let json: Value = serde_json::from_str(&text).unwrap();
    let canonical = fs::canonicalize(world.dir()).unwrap();
    assert_eq!(json["corpus_dir"], canonical.to_str().unwrap());
}

#[test]
fn no_corpus_exits_4_and_writes_nothing() {
    let world = World::new();
    let ran = world.seed(10);
    assert_eq!(ran.code, 4);
    assert!(ran.stderr.starts_with("corpus seed: "));
    assert!(world.wrote_nothing());
}

#[test]
fn a_corrupt_corpus_exits_4_and_writes_nothing() {
    let world = World::new();
    fs::write(
        world.dir().join("corpus.sqlite"),
        "not a database, only bytes",
    )
    .unwrap();
    assert_eq!(world.seed(10).code, 4);
    assert!(world.wrote_nothing());
}

// --- other exits --------------------------------------------------------------------------------

#[test]
fn an_unknown_issue_exits_3_and_writes_nothing() {
    let world = World::with(&[item(10, "Known")]);
    assert_eq!(world.seed(11).code, 3);
    assert!(world.wrote_nothing());
}

#[test]
fn a_deleted_issue_exits_3_and_writes_nothing() {
    let world = World::with(&[item(10, "Deleted")]);
    delete(world.dir(), 10);
    assert_eq!(world.seed(10).code, 3);
    assert!(world.wrote_nothing());
}

#[test]
fn unset_trackers_exit_4() {
    let world = World::new();
    add(world.dir(), &[item(10, "No trackers")]);
    assert_eq!(world.seed(10).code, 4);
    assert!(world.wrote_nothing());
}

#[test]
fn an_embedder_that_fails_to_open_exits_4_and_writes_nothing() {
    let world = World::with(&[item(10, "No model")]);
    let ran = world.run_with(&world.seed_args(10), &|_| Err("no model".to_owned()));
    assert_eq!(ran.code, 4);
    assert!(world.wrote_nothing());
}

#[test]
fn two_tracking_trackers_exit_2() {
    let world = World::with(&[item(10, "Two trackers")]);
    set_trackers(
        world.dir(),
        &[
            synced(TRACKER, LOCATOR, TrackerRole::Tracking),
            synced("gadgets", "acme/gadgets", TrackerRole::Tracking),
        ],
    );
    assert_eq!(world.seed(10).code, 2);
    assert!(world.wrote_nothing());
}

#[test]
fn a_source_tracker_beside_the_tracking_one_adds_the_tracker_column() {
    let world = World::with(&[item(10, "Upstream").body("Upstream is upstream/widgets#4.")]);
    set_trackers(
        world.dir(),
        &[
            synced(TRACKER, LOCATOR, TrackerRole::Tracking),
            synced("upstream", "upstream/widgets", TrackerRole::Source),
        ],
    );
    assert_eq!(world.seed(10).code, 0);
    let md = world.tracker_md();
    assert!(
        md.contains("| Tracker | # | Type | State | Title |"),
        "{md}"
    );
    assert!(
        md.contains("| upstream | 4 | - | not in the corpus |  |"),
        "{md}"
    );
}

#[test]
fn bad_arguments_exit_2() {
    let world = World::with(&[item(10, "Arguments")]);
    let dir = world.dir().to_str().unwrap().to_owned();
    let cases: Vec<Vec<&str>> = vec![
        vec!["seed"],
        vec![
            "seed",
            "--issue",
            "10",
            "--runner-dir",
            &dir,
            "--stage",
            "plan",
        ],
        vec![
            "seed",
            "--issue",
            "0",
            "--runner-dir",
            &dir,
            "--stage",
            "plan",
            "--round",
            "1",
        ],
        vec![
            "seed",
            "--issue",
            "x",
            "--runner-dir",
            &dir,
            "--stage",
            "plan",
            "--round",
            "1",
        ],
        vec![
            "seed",
            "--issue",
            "10",
            "--runner-dir",
            &dir,
            "--stage",
            "Plan",
            "--round",
            "1",
        ],
        vec![
            "seed",
            "--issue",
            "10",
            "--runner-dir",
            &dir,
            "--stage",
            "plan",
            "--round",
            "0",
        ],
        vec![
            "seed",
            "--issue",
            "10",
            "--runner-dir",
            "",
            "--stage",
            "plan",
            "--round",
            "1",
        ],
        vec![
            "seed",
            "--issue",
            "10",
            "--issue",
            "10",
            "--runner-dir",
            &dir,
            "--stage",
            "plan",
            "--round",
            "1",
        ],
        vec![
            "seed",
            "--issue",
            "10",
            "--runner-dir",
            &dir,
            "--stage",
            "plan",
            "--round",
            "1",
            "--extra",
        ],
        vec!["seeds"],
    ];
    for case in cases {
        let argv: Vec<OsString> = case.iter().map(OsString::from).collect();
        let ran = world.run_with(&argv, &|_| Ok(Box::new(FakeEmbedder::new())));
        assert_eq!(ran.code, 2, "{case:?}");
        assert!(world.wrote_nothing(), "{case:?}");
    }
}

// --- the rebuild --------------------------------------------------------------------------------

/// The chunks the domain model cuts `item`'s documents into, as the store gives them back.
fn stored_chunks(item: &Item) -> Vec<StoredChunk> {
    let mut chunks: Vec<StoredChunk> = documents(
        &item.facts(),
        &item.comment_facts(),
        &FactoryLogins::default(),
    )
    .into_iter()
    .flat_map(|document| {
        let part = document.key.part;
        document
            .chunks()
            .into_iter()
            .enumerate()
            .map(move |(ordinal, text)| StoredChunk {
                part,
                ordinal: i64::try_from(ordinal).unwrap(),
                text,
            })
    })
    .collect();
    chunks.sort_by(|a, b| (a.part, a.ordinal).cmp(&(b.part, b.ordinal)));
    chunks
}

fn mentioned(text: &str) -> Vec<u64> {
    let home = RepoLocator::parse(LOCATOR).unwrap();
    let mut out: Vec<u64> = references(text, &home)
        .into_iter()
        .map(|reference| reference.item.number)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[test]
fn the_rebuilt_body_holds_every_mention_headings_included() {
    let long = "word ".repeat(400);
    let body = format!(
        "First paragraph names #3.\nStill the first.\n\nSecond paragraph.\n\n\
         # Heading about #4\n\nUnder it, #5.\n\n{long}\n\n{long} and #6.\n\n\
         ## Sub-heading #7\n\n```\n#8 in a fence\n```\n"
    );
    let comment = format!("{long}\n\n{long} with #9.");
    let fixture = item(10, "Rebuild title")
        .body(&body)
        .comment(41, &comment)
        .comment(7, "Mentions #11.");
    let chunks = stored_chunks(&fixture);
    assert!(chunks.len() > 5);
    let texts = item_texts(&IssueNumber(10), "Rebuild title", &chunks);
    assert_eq!(mentioned(&texts.body), mentioned(&body));
    assert_eq!(mentioned(&texts.body), vec![3, 4, 5, 6, 7]);
    assert_eq!(
        texts.first_paragraph,
        "First paragraph names #3.\nStill the first."
    );
    let ids: Vec<u64> = texts.comments.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, vec![7, 41]);
    assert_eq!(texts.comments[1].1, comment);
    assert_eq!(texts.comments[0].1, "Mentions #11.");
}

#[test]
fn a_title_only_item_rebuilds_to_an_empty_body() {
    let fixture = item(10, "Title only");
    let texts = item_texts(&IssueNumber(10), "Title only", &stored_chunks(&fixture));
    assert_eq!(texts.body, "");
    assert_eq!(texts.first_paragraph, "");
    assert!(texts.comments.is_empty());
}

#[test]
fn a_chunk_under_another_title_is_used_whole() {
    let fixture = item(10, "Old title").body("Mentions #12.");
    let texts = item_texts(&IssueNumber(10), "New title", &stored_chunks(&fixture));
    assert!(texts.body.contains("#10 Old title"));
    assert_eq!(mentioned(&texts.body), vec![10, 12]);
}
