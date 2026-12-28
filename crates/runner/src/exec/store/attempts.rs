//! The attempts of design §12 and what each records: its row in `attempts`, from its start to its
//! outcome, its input manifest in `inputs` and its usage in `usage`.
//!
//! An attempt's row is written when it starts, given its process group once the group's leader
//! is spawned, and ended with its outcome, stored as the outcome kind's snake-case name, such as
//! `timed_out`. A row without `ended_at` is unfinished: after a restart, recovery reads those.

use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{BlobId, StoreError, sql};

/// The prefix of an outcome kind's protobuf name, before its snake-case name.
const OUTCOME_PREFIX: &str = "ATTEMPT_OUTCOME_KIND_";

/// An attempt as it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAttempt {
    /// The attempt's id.
    pub attempt_id: String,
    /// The job it belongs to.
    pub job_id: String,
    /// The step it runs.
    pub step: String,
    /// Its number within the step, from 1.
    pub n: u32,
    /// The harness's name, such as `claude`.
    pub harness: String,
    /// The model, when one is set.
    pub model: Option<String>,
    /// The effort, when one is set.
    pub effort: Option<String>,
    /// The lease epoch its events are fenced by; 0 for a standalone runner.
    pub lease_epoch: u64,
}

/// The process group an attempt's harness leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptGroup {
    /// The group's id, its leader's pid.
    pub pgid: i32,
    /// The boot the group was started in, when it could be read.
    pub boot_id: Option<String>,
    /// The leader's start time, when it could be read.
    pub leader_started: Option<String>,
}

/// How an attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptEnd {
    /// Its outcome.
    pub outcome: AttemptOutcomeKind,
    /// The harness session's id, when the harness told it.
    pub session_id: Option<String>,
    /// The sha256 of the captured document, when one was captured.
    pub output_sha256: Option<String>,
    /// The blob holding the harness's output, when it was kept.
    pub transcript_blob: Option<BlobId>,
}

/// One row of an attempt's input manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRow {
    /// The input's path, relative to the job's inputs directory.
    pub path: String,
    /// The lowercase hex sha256 of the bytes written.
    pub sha256: String,
    /// Where the bytes came from.
    pub source: String,
}

/// An attempt's row, as recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptRow {
    /// The attempt's id.
    pub attempt_id: String,
    /// The job it belongs to.
    pub job_id: Option<String>,
    /// The step it ran.
    pub step: Option<String>,
    /// Its number within the step.
    pub n: Option<i64>,
    /// The harness's name.
    pub harness: Option<String>,
    /// The model, when one was set.
    pub model: Option<String>,
    /// The effort, when one was set.
    pub effort: Option<String>,
    /// The lease epoch its events are fenced by.
    pub lease_epoch: Option<u64>,
    /// The harness session's id.
    pub session_id: Option<String>,
    /// Its process group's id.
    pub pgid: Option<i32>,
    /// The boot its group was started in.
    pub boot_id: Option<String>,
    /// Its group leader's start time.
    pub leader_started: Option<String>,
    /// When it started, in unix milliseconds.
    pub started_at: Option<i64>,
    /// When it ended, in unix milliseconds; `None` while it is unfinished.
    pub ended_at: Option<i64>,
    /// Its outcome, as the outcome kind's snake-case name.
    pub outcome: Option<String>,
    /// The sha256 of its captured document.
    pub output_sha256: Option<String>,
    /// The blob holding its harness's output.
    pub transcript_blob: Option<String>,
}

/// The snake-case name of `kind`, such as `timed_out`, as an attempt row stores it.
pub fn outcome_name(kind: AttemptOutcomeKind) -> String {
    let name = kind.as_str_name();
    name.strip_prefix(OUTCOME_PREFIX)
        .unwrap_or(name)
        .to_ascii_lowercase()
}

/// Writes the row of `attempt`, started at `now_ms`.
pub(super) fn start(
    conn: &Connection,
    now_ms: i64,
    attempt: &NewAttempt,
) -> Result<(), StoreError> {
    let lease_epoch = i64::try_from(attempt.lease_epoch).map_err(|_| StoreError::Value {
        column: "attempts.lease_epoch",
        value: attempt.lease_epoch.to_string(),
    })?;
    conn.execute(
        "INSERT INTO attempts \
         (attempt_id, job_id, step, n, harness, model, effort, started_at, lease_epoch) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            attempt.attempt_id,
            attempt.job_id,
            attempt.step,
            attempt.n,
            attempt.harness,
            attempt.model,
            attempt.effort,
            now_ms,
            lease_epoch
        ],
    )
    .map_err(sql("cannot record the attempt's start"))?;
    Ok(())
}

/// Records the process group of the attempt `attempt_id`.
pub(super) fn set_group(
    conn: &Connection,
    attempt_id: &str,
    group: &AttemptGroup,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE attempts SET pgid = ?2, boot_id = ?3, leader_started = ?4 WHERE attempt_id = ?1",
        params![attempt_id, group.pgid, group.boot_id, group.leader_started],
    )
    .map_err(sql("cannot record the attempt's process group"))?;
    Ok(())
}

/// Ends the row of the attempt `attempt_id` at `now_ms`.
pub(super) fn end(
    conn: &Connection,
    now_ms: i64,
    attempt_id: &str,
    end: &AttemptEnd,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE attempts SET outcome = ?2, ended_at = ?3, \
         session_id = COALESCE(?4, session_id), output_sha256 = ?5, transcript_blob = ?6 \
         WHERE attempt_id = ?1",
        params![
            attempt_id,
            outcome_name(end.outcome),
            now_ms,
            end.session_id,
            end.output_sha256,
            end.transcript_blob.as_ref().map(BlobId::as_str)
        ],
    )
    .map_err(sql("cannot record the attempt's outcome"))?;
    Ok(())
}

/// Writes the input manifest `rows` of the attempt `attempt_id` of `job_id`.
pub(super) fn record_inputs(
    conn: &Connection,
    job_id: &str,
    attempt_id: &str,
    rows: &[InputRow],
) -> Result<(), StoreError> {
    for row in rows {
        conn.execute(
            "INSERT INTO inputs (job_id, attempt_id, path, sha256, source) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![job_id, attempt_id, row.path, row.sha256, row.source],
        )
        .map_err(sql("cannot record the attempt's inputs"))?;
    }
    Ok(())
}

/// The input manifest of the attempt `attempt_id` of `job_id`, by path.
pub(super) fn inputs(
    conn: &Connection,
    job_id: &str,
    attempt_id: &str,
) -> Result<Vec<InputRow>, StoreError> {
    let context = "cannot read the attempt's inputs";
    let mut statement = conn
        .prepare(
            "SELECT path, sha256, source FROM inputs WHERE job_id = ?1 AND attempt_id = ?2 \
             ORDER BY path",
        )
        .map_err(sql(context))?;
    let rows = statement
        .query_map(params![job_id, attempt_id], |row| {
            Ok(InputRow {
                path: row.get(0)?,
                sha256: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                source: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            })
        })
        .map_err(sql(context))?;
    rows.collect::<Result<_, _>>().map_err(sql(context))
}

/// Writes usage row `seq` of the attempt `attempt_id`: `tokens` as a JSON object and `cost` in
/// US dollars, observed at `now_ms`.
pub(super) fn record_usage(
    conn: &Connection,
    now_ms: i64,
    attempt_id: &str,
    seq: u32,
    tokens: &Tokens,
    cost: f64,
) -> Result<(), StoreError> {
    let tokens = serde_json::json!({
        "input": tokens.input,
        "output": tokens.output,
        "cache_read": tokens.cache_read,
        "cache_creation": tokens.cache_creation,
    })
    .to_string();
    conn.execute(
        "INSERT INTO usage (attempt_id, seq, tokens, cost, observed_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![attempt_id, seq, tokens, cost, now_ms],
    )
    .map_err(sql("cannot record the attempt's usage"))?;
    Ok(())
}

/// The columns [`AttemptRow::from_row`] reads, in its order.
const COLUMNS: &str = "attempt_id, job_id, step, n, harness, model, effort, session_id, pgid, \
                       boot_id, leader_started, started_at, ended_at, outcome, output_sha256, \
                       transcript_blob, lease_epoch";

impl AttemptRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<AttemptRow> {
        Ok(AttemptRow {
            attempt_id: row.get(0)?,
            job_id: row.get(1)?,
            step: row.get(2)?,
            n: row.get(3)?,
            harness: row.get(4)?,
            model: row.get(5)?,
            effort: row.get(6)?,
            session_id: row.get(7)?,
            pgid: row.get(8)?,
            boot_id: row.get(9)?,
            leader_started: row.get(10)?,
            started_at: row.get(11)?,
            ended_at: row.get(12)?,
            outcome: row.get(13)?,
            output_sha256: row.get(14)?,
            transcript_blob: row.get(15)?,
            lease_epoch: row
                .get::<_, Option<i64>>(16)?
                .and_then(|epoch| u64::try_from(epoch).ok()),
        })
    }
}

/// The row of the attempt `attempt_id`, if there is one.
pub(super) fn attempt(
    conn: &Connection,
    attempt_id: &str,
) -> Result<Option<AttemptRow>, StoreError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM attempts WHERE attempt_id = ?1"),
        [attempt_id],
        AttemptRow::from_row,
    )
    .optional()
    .map_err(sql("cannot read the attempt"))
}

/// The rows without `ended_at`, by start time and id.
pub(super) fn unfinished(conn: &Connection) -> Result<Vec<AttemptRow>, StoreError> {
    let context = "cannot read the unfinished attempts";
    let mut statement = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM attempts WHERE ended_at IS NULL \
             ORDER BY started_at, attempt_id"
        ))
        .map_err(sql(context))?;
    let rows = statement
        .query_map([], AttemptRow::from_row)
        .map_err(sql(context))?;
    rows.collect::<Result<_, _>>().map_err(sql(context))
}
