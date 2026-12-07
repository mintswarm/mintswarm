//! `msw-tracker`, the read tool through which stages search and view the tracker corpus, design
//! #848 §11, and `mintswarm-runner [--work-dir DIR] tool tracker [--worktree W]`, the same CLI
//! over the corpus of the runner's work directory DIR, from any session or worker.
//!
//! One pipeline serves both the tool mode and the per-attempt server of [`crate::exec::tools`]:
//! [`args::parse`], then the corpus opened read-only with one read snapshot held for every read,
//! then the search or the view through [`format`]. [`call`] returns the exit code, the bytes for
//! stdout and stderr and the facts the served-results log records ([`Facts`]), so the log line
//! is built from the exact bytes returned. The tool reads only the corpus file and the model
//! files; it makes no network call.
//!
//! Exits:
//!
//! | Exit | When |
//! | --- | --- |
//! | 0 | success |
//! | 2 | a usage error; a search `--tracker` that `meta.trackers` does not list; a view with no `--tracker` when `meta.trackers` lists more than one tracking tracker |
//! | 3 | a view of an item the corpus does not hold, holds deleted, or holds on no such tracker |
//! | 4 | a set-up error: no corpus, another schema version, an unreadable stored value, no tracking tracker, an embedder that does not open or whose model is not the corpus's; with `--worktree`, a missing or invalid `attempt.json` |
//! | 5 | an unexpected failure: the query embedding, or the served-results log write |
//!
//! Every failure is one `msw-tracker: <message>` line on stderr.
//!
//! [`run`] is the CLI. It serves the call from the work directory's corpus. A call made for a job
//! names the job's worktree with `--worktree`: it reads `stage` and `round` from the worktree's
//! `.mintswarm/job/inputs/attempt.json`, which `tool corpus seed` writes, makes the call, appends
//! the log line to the worktree's served-results log through [`log::TrackerLog`] and only then
//! writes stdout and stderr. A call without `--worktree` is made for no job: it is served the same
//! way and nothing is written.

pub mod args;
pub mod format;
pub mod log;

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use serde::Serialize;

use crate::corpus::apply::EdgeKind;
use crate::corpus::embed::Embedder;
use crate::corpus::lexical::Filters;
use crate::corpus::rebuild::{artefact_texts, chunk_text, item_texts};
use crate::corpus::source::StoredView;
use crate::corpus::store::{CorpusError, CorpusReader};
use crate::corpus::stored::StoredItem;
use crate::corpus::trackers::SyncedTracker;
use crate::tool::corpus::OpenEmbedder;
use crate::tool::corpus::seed::{ATTEMPT_JSON, marks, stage_name};
use args::Request;
use format::{SearchRow, ViewComment, ViewItem};
use log::TrackerLog;

/// A call that fails: its exit code and the message written after `msw-tracker: `.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fail {
    /// The exit code.
    pub exit: u8,
    /// The message, on one line, without the prefix and the newline.
    pub message: String,
}

impl Fail {
    fn new(exit: u8, message: impl Into<String>) -> Fail {
        let message: String = message.into();
        Fail {
            exit,
            message: message.replace(['\r', '\n'], " "),
        }
    }

    /// Exit 2 with the usage line.
    pub fn usage() -> Fail {
        Fail::new(2, args::USAGE)
    }

    /// Exit 4, a set-up error.
    pub fn setup(message: impl Into<String>) -> Fail {
        Fail::new(4, message)
    }

    /// Exit 5: the call's served-results log line, `message` says why, was not written, so its
    /// output is withheld.
    pub fn unrecorded(message: &str) -> Fail {
        Fail::new(5, message)
    }

    /// The whole line written to stderr: `msw-tracker: <message>` and a newline.
    pub fn line(&self) -> Vec<u8> {
        format!("msw-tracker: {}\n", self.message).into_bytes()
    }
}

/// `error` and its sources, each after a `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// A corpus error as a set-up error, but an embedding failure as an unexpected one.
fn corpus(error: CorpusError) -> Fail {
    match error {
        CorpusError::Embed { .. } => Fail::new(5, chain(&error)),
        _ => Fail::setup(chain(&error)),
    }
}

/// The embedder of a corpus directory, opened on the first search that needs it and kept.
pub struct LazyEmbedder<'a> {
    open: OpenEmbedder<'a>,
    opened: Option<Box<dyn Embedder>>,
}

impl<'a> LazyEmbedder<'a> {
    /// An embedder that `open` opens when first needed.
    pub fn new(open: OpenEmbedder<'a>) -> LazyEmbedder<'a> {
        LazyEmbedder { open, opened: None }
    }

    /// The embedder of `dir`, opened now unless it already is; a failure to open is a set-up
    /// error.
    fn get(&mut self, dir: &Path) -> Result<&mut dyn Embedder, Fail> {
        if self.opened.is_none() {
            self.opened = Some((self.open)(dir).map_err(Fail::setup)?);
        }
        match self.opened.as_mut() {
            Some(embedder) => Ok(embedder.as_mut()),
            None => Err(Fail::setup("the embedder did not open")),
        }
    }
}

/// The corpus a call read: its source kind and `meta.seq` in the call's snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CorpusAt {
    /// `meta.source`.
    pub source: String,
    /// `meta.seq`.
    pub seq: i64,
}

/// One row a call served.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    /// The item's tracker.
    pub tracker: String,
    /// The item's number.
    pub number: u64,
    /// The item's type, `None` when it has none.
    #[serde(rename = "type")]
    pub item_type: Option<String>,
    /// The item's state.
    pub state: String,
    /// The sequence number at which the item first appeared.
    pub first_seq: i64,
    /// The fused score of a search row; `None` for a view.
    pub score: Option<f64>,
    /// The item's title.
    pub title: String,
}

/// What the served-results log records of a call beyond its arguments, exit and stdout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The corpus read, `None` when it was not opened.
    pub corpus: Option<CorpusAt>,
    /// The rows served.
    pub rows: Vec<Row>,
    /// Whether the call parsed as a `view`, whose stdout the log keeps.
    pub view: bool,
}

/// One call's result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    /// The exit code.
    pub exit: u8,
    /// The bytes for stdout.
    pub stdout: Vec<u8>,
    /// The bytes for stderr.
    pub stderr: Vec<u8>,
    /// What the log records.
    pub facts: Facts,
}

/// Run `argv`, the arguments after `msw-tracker`, over the corpus in `corpus_dir`.
pub fn call(argv: &[Vec<u8>], corpus_dir: &Path, embedder: &mut LazyEmbedder<'_>) -> Call {
    let mut facts = Facts::default();
    match serve(argv, corpus_dir, embedder, &mut facts) {
        Ok(stdout) => Call {
            exit: 0,
            stdout,
            stderr: Vec::new(),
            facts,
        },
        Err(fail) => Call {
            exit: fail.exit,
            stdout: Vec::new(),
            stderr: fail.line(),
            facts,
        },
    }
}

/// The call's stdout, filling `facts` as it goes.
fn serve(
    argv: &[Vec<u8>],
    dir: &Path,
    embedder: &mut LazyEmbedder<'_>,
    facts: &mut Facts,
) -> Result<Vec<u8>, Fail> {
    let request = args::parse(argv)?;
    facts.view = request.is_view();
    let reader = CorpusReader::open(dir).map_err(corpus)?;
    let _snapshot = reader.snapshot().map_err(corpus)?;
    facts.corpus = Some(CorpusAt {
        source: reader.source().map_err(corpus)?,
        seq: reader.seq().map_err(corpus)?,
    });
    let trackers = reader.trackers().map_err(corpus)?;
    match request {
        Request::Search {
            query,
            filters,
            limit,
        } => {
            if let Some(tracker) = &filters.tracker
                && !trackers.iter().any(|known| known.tracker_key == *tracker)
            {
                return Err(Fail::new(2, format!("the corpus has no tracker {tracker}")));
            }
            search(&reader, embedder.get(dir)?, &query, &filters, limit, facts)
        }
        Request::View { number, tracker } => {
            let tracker = match tracker {
                Some(tracker) => tracker,
                None => home(&trackers)?,
            };
            view(&reader, &tracker, &number, facts)
        }
    }
}

/// The key of the corpus's one tracking tracker.
fn home(trackers: &[SyncedTracker]) -> Result<TrackerKey, Fail> {
    let tracking: Vec<&SyncedTracker> = trackers
        .iter()
        .filter(|tracker| tracker.role == TrackerRole::Tracking)
        .collect();
    match tracking.as_slice() {
        [] if trackers.is_empty() => Err(Fail::setup(
            "the corpus records no trackers in meta.trackers; run tool corpus sync",
        )),
        [] => Err(Fail::setup("meta.trackers records no tracking tracker")),
        [home] => Ok(home.tracker_key.clone()),
        several => {
            let keys: Vec<&str> = several
                .iter()
                .map(|tracker| tracker.tracker_key.as_str())
                .collect();
            Err(Fail::new(
                2,
                format!(
                    "meta.trackers records more than one tracking tracker ({}); give --tracker",
                    keys.join(", ")
                ),
            ))
        }
    }
}

/// The log row of a stored item.
fn row(stored: &StoredItem, first_seq: i64, score: Option<f64>) -> Row {
    let record = &stored.record;
    Row {
        tracker: record.tracker_key.to_string(),
        number: record.number.0,
        item_type: record
            .fields
            .item_type
            .map(|item_type| item_type.to_string()),
        state: record.fields.state.to_string(),
        first_seq,
        score,
        title: record.fields.title.clone(),
    }
}

/// The type cell of a stored item.
fn type_cell(stored: &StoredItem) -> String {
    let fields = &stored.record.fields;
    format::type_cell(fields.item_type, &marks(fields.item_type, fields.role))
}

/// The search table of `query` under `filters`, at most `limit` rows.
fn search(
    reader: &CorpusReader,
    embedder: &mut dyn Embedder,
    query: &str,
    filters: &Filters,
    limit: usize,
    facts: &mut Facts,
) -> Result<Vec<u8>, Fail> {
    let hits = reader
        .search(query, filters, Some(limit), embedder)
        .map_err(corpus)?;
    let mut rows = Vec::new();
    for hit in hits {
        let Some(stored) = reader.item(&hit.tracker_key, &hit.number).map_err(corpus)? else {
            continue;
        };
        let first_seq = reader
            .first_seq(&hit.tracker_key, &hit.number)
            .map_err(corpus)?
            .unwrap_or_default();
        let snippet = snippet_text(reader, &stored, hit.chunk_id)?;
        facts.rows.push(row(&stored, first_seq, Some(hit.score)));
        let fields = &stored.record.fields;
        rows.push(SearchRow {
            rank: rows.len() + 1,
            tracker: hit.tracker_key.to_string(),
            number: hit.number.0,
            type_cell: type_cell(&stored),
            state: fields.state.to_string(),
            score: hit.score,
            title: fields.title.clone(),
            snippet,
        });
    }
    Ok(format::search(&rows).into_bytes())
}

/// The text a search row's snippet is cut from: its best chunk's text, or for the title chunk
/// the item's first body chunk's, and empty when it has none, as for an item indexed by title
/// alone.
fn snippet_text(reader: &CorpusReader, stored: &StoredItem, chunk_id: i64) -> Result<String, Fail> {
    let record = &stored.record;
    let title = &record.fields.title;
    let Some(best) = reader.chunk(chunk_id).map_err(corpus)? else {
        return Ok(String::new());
    };
    let is_title =
        best.chunk.part == mintswarm_domain::corpus::Part::Item && best.chunk.ordinal == 0;
    if !is_title {
        return Ok(chunk_text(&record.number, title, &best.chunk));
    }
    let chunks = reader
        .item_chunks(&record.tracker_key, &record.number)
        .map_err(corpus)?;
    Ok(chunks
        .iter()
        .find(|chunk| chunk.part == mintswarm_domain::corpus::Part::Item && chunk.ordinal > 0)
        .map(|chunk| chunk_text(&record.number, title, chunk))
        .unwrap_or_default())
}

fn view(
    reader: &CorpusReader,
    tracker: &TrackerKey,
    number: &IssueNumber,
    facts: &mut Facts,
) -> Result<Vec<u8>, Fail> {
    let stored = match reader.item(tracker, number).map_err(corpus)? {
        Some(stored) if !stored.deleted => stored,
        _ => {
            return Err(Fail::new(
                3,
                format!("unknown item: {tracker}#{}", number.0),
            ));
        }
    };
    let first_seq = reader
        .first_seq(tracker, number)
        .map_err(corpus)?
        .unwrap_or_default();
    let record = &stored.record;
    let fields = &record.fields;
    let chunks = reader.item_chunks(tracker, number).map_err(corpus)?;
    let texts = item_texts(number, &fields.title, &chunks);
    let meta = reader.comment_meta(tracker, number).map_err(corpus)?;
    let edge = |kind: EdgeKind| {
        record
            .edges
            .iter()
            .filter(move |edge| edge.kind == kind)
            .map(|edge| format!("{}#{}", edge.target_tracker, edge.target_number.0))
    };
    let item = ViewItem {
        tracker: tracker.to_string(),
        role: fields.role.to_string(),
        number: number.0,
        type_cell: type_cell(&stored),
        state: fields.state.to_string(),
        author_trusted: record.author_trusted,
        milestone: fields.milestone.clone(),
        parent: edge(EdgeKind::Parent).next(),
        blocked_by: edge(EdgeKind::BlockedBy).collect(),
        labels: fields.labels.clone(),
        url: record.url.clone(),
        title: fields.title.clone(),
        body: texts.body,
        comments: texts
            .comments
            .into_iter()
            .map(|(id, text)| {
                let meta = meta.get(&id).cloned().unwrap_or_default();
                ViewComment {
                    id,
                    author: meta.author,
                    created_at: meta.created_at,
                    text,
                }
            })
            .collect(),
        artefacts: artefact_texts(number, &fields.title, &chunks)
            .into_iter()
            .map(|(kind, text)| (kind.as_str().to_owned(), text))
            .collect(),
    };
    facts.rows.push(row(&stored, first_seq, None));
    Ok(format::view(&item).into_bytes())
}

/// What `mintswarm-runner tool tracker` reads from its environment.
pub struct Context<'a> {
    /// The work directory, the runner directory whose corpus the call reads.
    pub work_dir: PathBuf,
    /// The job's worktree `--worktree` names, whose served-results log records the call; `None`
    /// for a call made for no job, which is not logged.
    pub worktree: Option<PathBuf>,
    /// Opens the embedder of the corpus directory: `corpus::embed::model_dir::open` in the
    /// binary.
    pub embedder: OpenEmbedder<'a>,
    /// The clock the log's `at` reads.
    pub clock: fn() -> SystemTime,
}

/// The attempt a logged call serves: its stage and round.
struct Attempt {
    stage: String,
    round: u32,
}

/// The attempt `worktree`'s `.mintswarm/job/inputs/attempt.json` names.
fn attempt(worktree: &Path) -> Result<Attempt, Fail> {
    let path = worktree.join(ATTEMPT_JSON);
    let invalid = || {
        Fail::setup(format!(
            "{} is not a readable attempt identity; run tool corpus seed",
            path.display()
        ))
    };
    let text = std::fs::read_to_string(&path).map_err(|_| invalid())?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    let stage = value
        .get("stage")
        .and_then(serde_json::Value::as_str)
        .filter(|stage| stage_name(stage))
        .ok_or_else(invalid)?;
    let round = value
        .get("round")
        .and_then(serde_json::Value::as_u64)
        .and_then(|round| u32::try_from(round).ok())
        .filter(|round| *round > 0)
        .ok_or_else(invalid)?;
    Ok(Attempt {
        stage: stage.to_owned(),
        round,
    })
}

/// `mintswarm-runner tool tracker`: the call over the work directory's corpus, logged in the
/// served-results log of the job `--worktree` names before its output is written, or not logged
/// without one. Returns the exit code.
pub fn run(
    argv: &[OsString],
    context: &Context<'_>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let argv: Vec<Vec<u8>> = argv.iter().cloned().map(OsString::into_vec).collect();
    let job = match &context.worktree {
        Some(worktree) => match attempt(worktree) {
            Ok(attempt) => Some((worktree, attempt)),
            Err(fail) => {
                // a usage error is reported as one, logged or not
                let fail = args::parse(&argv).err().unwrap_or(fail);
                let _ = stderr.write_all(&fail.line());
                return fail.exit;
            }
        },
        None => None,
    };
    let mut embedder = LazyEmbedder::new(context.embedder);
    let call = call(&argv, &context.work_dir, &mut embedder);
    if let Some((worktree, attempt)) = job {
        let log = TrackerLog::new(worktree, &attempt.stage, attempt.round, context.clock);
        if let Err(error) = log.append(None, &argv, &call) {
            let fail = Fail::unrecorded(&log.unwritten(&error));
            let _ = stderr.write_all(&fail.line());
            return fail.exit;
        }
    }
    let written = stdout
        .write_all(&call.stdout)
        .and_then(|()| stdout.flush())
        .and_then(|()| stderr.write_all(&call.stderr))
        .and_then(|()| stderr.flush());
    // stdout or stderr closed early: exit 1, as a shell tool dying of the broken pipe would
    match written {
        Ok(()) => call.exit,
        Err(_) => 1,
    }
}
