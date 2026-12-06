//! The served-results log, design #848 §11: `.mintswarm/job/records/tracker-<stage>-r<round>.jsonl`
//! under the job's worktree, one JSON object per `msw-tracker` call, refused and failed calls
//! included, appended with one write in append mode.
//!
//! The keys, in this order: `v` (1), `at` (`YYYY-MM-DDTHH:MM:SSZ`), `stage`, `round`, `attempt`
//! (omitted outside an attempt), `argv` (the arguments after `msw-tracker`, lossily UTF-8),
//! `exit`, `corpus` (`{source, seq}`, or null when the corpus was not opened), `rows` (tracker,
//! number, type, state, `first_seq`, score, null for a view, and title) and, on every call that
//! parses as a `view`, `served`: the exact stdout, gzip-compressed with a default header (mtime
//! 0) and base64-encoded with the standard alphabet and padding.
//!
//! Under the runner, [`TrackerLog`] is the [`RequestSink`] of the attempt's tool directory and
//! writes each tracker request with the attempt's id, before the reply is written. A write that
//! fails there turns the reply into exit 5 with an empty stdout and one `msw-tracker:` line, as
//! in the CLI, so a stage never sees output the log does not hold.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use mintswarm_domain::time::format_utc_seconds;
use serde::Serialize;

use super::{Call, CorpusAt, Facts, Row};
use crate::exec::tools::wire::Tool;
use crate::exec::tools::{RequestRecord, RequestSink};

/// The log's directory, relative to the job's worktree.
pub const RECORDS_DIR: &str = ".mintswarm/job/records";

/// The version of the line format.
const VERSION: u32 = 1;

/// One line of the log, its keys in order.
#[derive(Serialize)]
struct Line<'a> {
    v: u32,
    at: String,
    stage: &'a str,
    round: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt: Option<&'a str>,
    argv: Vec<String>,
    exit: u8,
    corpus: Option<&'a CorpusAt>,
    rows: &'a [Row],
    #[serde(skip_serializing_if = "Option::is_none")]
    served: Option<String>,
}

/// The served-results log of one stage round of a job.
#[derive(Clone, Debug)]
pub struct TrackerLog {
    path: PathBuf,
    stage: String,
    round: u32,
    clock: fn() -> SystemTime,
}

/// `bytes` gzip-compressed and base64-encoded.
pub fn encode_served(bytes: &[u8]) -> io::Result<String> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes)?;
    Ok(STANDARD.encode(encoder.finish()?))
}

impl TrackerLog {
    /// The log of `stage` round `round` in the worktree `top`, its `at` read from `clock`.
    pub fn new(top: &Path, stage: &str, round: u32, clock: fn() -> SystemTime) -> TrackerLog {
        TrackerLog {
            path: top
                .join(RECORDS_DIR)
                .join(format!("tracker-{stage}-r{round}.jsonl")),
            stage: stage.to_owned(),
            round,
            clock,
        }
    }

    /// The log file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The message of a failed append: the log's path and `error`.
    pub fn unwritten(&self, error: &io::Error) -> String {
        format!(
            "cannot write the served-results log {}: {error}",
            self.path.display()
        )
    }

    /// Append the line of `call`, made with `argv` in `attempt`.
    pub fn append(&self, attempt: Option<&str>, argv: &[Vec<u8>], call: &Call) -> io::Result<()> {
        self.append_parts(attempt, argv, call.exit, &call.facts, &call.stdout)
    }

    /// Append the line of a call made with `argv` in `attempt`, which exited `exit` with
    /// `facts`, and printed `stdout`.
    pub fn append_parts(
        &self,
        attempt: Option<&str>,
        argv: &[Vec<u8>],
        exit: u8,
        facts: &Facts,
        stdout: &[u8],
    ) -> io::Result<()> {
        let secs = (self.clock)()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let served = if facts.view {
            Some(encode_served(stdout)?)
        } else {
            None
        };
        let line = Line {
            v: VERSION,
            at: format_utc_seconds(secs),
            stage: &self.stage,
            round: self.round,
            attempt,
            argv: argv
                .iter()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect(),
            exit,
            corpus: facts.corpus.as_ref(),
            rows: &facts.rows,
            served,
        };
        let mut bytes = serde_json::to_vec(&line).map_err(io::Error::other)?;
        bytes.push(b'\n');
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(&bytes)
    }
}

impl RequestSink for TrackerLog {
    fn record(&self, request: &RequestRecord) -> Result<(), String> {
        if request.tool != Tool::Tracker {
            return Ok(());
        }
        let facts = request.tracker.clone().unwrap_or_default();
        let stdout = request.stdout.as_deref().unwrap_or_default();
        self.append_parts(
            Some(&request.attempt),
            &request.argv,
            request.exit,
            &facts,
            stdout,
        )
        .map_err(|error| {
            let message = self.unwritten(&error);
            tracing::warn!(error = %message, "the served-results log was not written");
            message
        })
    }
}
