//! Applying a checked tree to one database: a dedicated connection holding the migration
//! lock, the plan against the ledger, and each pending file in version order. A transactional
//! file runs in one transaction with its ledger row. A file with the no-transaction header runs
//! statement by statement outside a transaction, and its ledger row is written after its last
//! statement succeeded.
//!
//! Under the lock, right after the plan, the code floor rule judges the pending files: a file
//! that cannot be split is refused, and so is a narrowing change in a file without a code-floor
//! header whose version is above the code floor cut-over, [`CODE_FLOOR_CUT_OVER`], when its
//! object existed before the pending set. Objects are compared and looked up by their names as
//! Postgres stores them, cut to 63 bytes, and a column or constraint counts by the relation or
//! type holding it. An object existed before the pending set when a pending statement brings it
//! into place without creating it, such as the new name of a rename or move; when a pending
//! statement may bring objects it does not name and no pending statement creates it; or when the
//! database's catalog holds it. A narrowing in a file with the header, in a file at or below the
//! cut-over, or of an object the pending set creates, is admitted. Each refusal is reported and
//! nothing runs.
//!
//! Each pending file's code-floor header is resolved through the hosting integration under the
//! lock, after the plan and the code floor rule and before the first file runs, and the
//! code floor goes into the file's ledger row. With strict mode on, a header that does not
//! resolve refuses the run there, before any file runs.
//!
//! When the code floors carry the descent gate, the gate checks the ledger's code floor rows as
//! the run read them under the lock, right after the plan and before the headers are resolved,
//! so a binary it refuses applies nothing, and no row another run applied can slip in between
//! the check and the files.
//!
//! The lock is taken by polling, so that no statement is open while a run waits: a waiting
//! `pg_advisory_lock` would hold a snapshot that a running `CREATE INDEX CONCURRENTLY` waits
//! for. Until the first file runs, a run writes nothing but the idempotent ledger bootstrap.
//! There is no way to skip a file, force one or mark one as applied.
//!
//! The connect, its startup exchange included, and every statement the runner sends itself wait
//! for their answer no longer than the job queue's answer limit, 30 s; a missing answer closes
//! the connection and stops the run. A migration file's own statements wait with no limit, since
//! an index build may rightly run for minutes: under `serve` losing the leader lock ends them, by
//! dropping the run, and under `mintswarm-server migrate` only the operator does.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::time::Duration;

use mintswarm_domain::hosting::MergeReads;
use tokio_postgres::{Client, Config};

use crate::limited::{AnswerLimit, LimitedClient, StatementError, Unanswered, answer_limit};
use crate::queue::LOCK_WAIT_DEFAULT;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

use super::catalog;
use super::descent::{self, DescentRefusal};
use super::floors::{self, CodeFloors, RecordedFloor, UnresolvedFloor};
use super::ledger::{self, Drift, KIND_MIGRATION, LedgerRow, lines};
use super::narrowing::{self, Narrowing, Notice, Object};
use super::sql::{self, LexError, Token};
use super::tree::{Migration, Report, TreeError, Warning, validate};

/// The session advisory lock key every run holds while it reads the ledger and applies files:
/// the ASCII bytes `mswmigra`. The leader lock and any other advisory lock must not reuse it.
pub const MIGRATION_LOCK_KEY: i64 = 0x6d73_776d_6967_7261;

/// The code floor cut-over: the migration version at or below which apply admits a headerless
/// narrowing change of an object created before the pending set, and above which it refuses
/// one. It is compared with a file's 14-digit version as a string.
pub const CODE_FLOOR_CUT_OVER: &str = "20261230183125";

/// Why the code floor rule refuses the pending files at apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NarrowingRefusal {
    /// A narrowing change, in a file without a code-floor header above the code floor cut-over,
    /// of an object that existed before the pending migrations.
    Headerless {
        /// The up file, relative to the tree root.
        file: String,
        /// The statement's first line, counted from 1.
        line: usize,
        /// The statement's text, comments removed and whitespace collapsed.
        statement: String,
        /// The narrowing.
        narrowing: Narrowing,
        /// The object it narrows, as the file names it.
        object: Object,
    },
    /// A pending file whose text cannot be split safely, so none of it is read.
    Unsplit {
        /// The up file, relative to the tree root.
        file: String,
        /// Why.
        error: LexError,
    },
}

impl fmt::Display for NarrowingRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Headerless {
                file,
                line,
                statement,
                narrowing,
                object,
            } => write!(
                f,
                "{file}:{line}: {statement}: narrows {object} ({narrowing}), which exists before the pending migrations, in a file above the code floor cut-over {CODE_FLOOR_CUT_OVER} without a code-floor header; the file needs the header '-- migrate: code-floor #N', N the merged change that stopped using it"
            ),
            Self::Unsplit { file, error } => write!(f, "{file}: {error}"),
        }
    }
}

impl std::error::Error for NarrowingRefusal {}

/// How long a run waits between tries for the migration lock.
const LOCK_RETRY: Duration = Duration::from_millis(100);

/// One file a run applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The schema.
    pub schema: String,
    /// The version.
    pub version: String,
    /// The name.
    pub name: String,
    /// The up file, relative to the tree root.
    pub file: String,
}

/// Something a run noticed and went on despite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyWarning {
    /// A warning of the tree check.
    Tree(Warning),
    /// The ledger records a migration whose version has no file on disk; its row is kept.
    Orphan {
        /// The recorded schema.
        schema: String,
        /// The recorded version.
        version: String,
        /// The recorded name.
        name: String,
    },
    /// An added check or foreign key in a pending file on a table that existed before the
    /// pending migrations, which old writers may break on but which needs no code-floor header.
    Advisory(Notice),
    /// A pending file's code-floor header did not resolve without strict mode; the file is
    /// recorded with its change and repository and no merge commit.
    CodeFloor(UnresolvedFloor),
}

impl fmt::Display for ApplyWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tree(warning) => write!(f, "{warning}"),
            Self::Orphan {
                schema,
                version,
                name,
            } => write!(
                f,
                "{schema} {version}_{name}: the ledger records this migration but no file has its version; its row is kept"
            ),
            Self::Advisory(notice) => write!(f, "{notice}"),
            Self::CodeFloor(floor) => write!(
                f,
                "{floor}; the migration is recorded with the change and no merge commit"
            ),
        }
    }
}

/// What a successful run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The files applied, in the order they ran; empty when nothing was pending.
    pub applied: Vec<Applied>,
    /// The warnings, also logged.
    pub warnings: Vec<ApplyWarning>,
}

/// Why a run stopped. Errors from other crates are kept as sources only.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ApplyError {
    /// The tree is refused by its check; nothing connected.
    #[error("the migration tree is refused, and nothing was applied:{}", lines(.errors))]
    Tree {
        /// Every error of the check.
        errors: Vec<TreeError>,
    },
    /// The dedicated connection could not be made.
    #[error("could not connect to the database to migrate it; nothing was applied")]
    Connect {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// The migration lock could not be taken.
    #[error("could not take the migration lock; nothing was applied")]
    Lock {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// The ledger could not be created or read.
    #[error("could not create or read the migration ledger; nothing was applied")]
    Ledger {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// The tree no longer matches the ledger.
    #[error(
        "the tree does not match the migration ledger, and nothing was applied:{}",
        lines(.drifts)
    )]
    Drift {
        /// Every drift, in version order.
        drifts: Vec<Drift>,
    },
    /// The code floor rule refuses the pending files.
    #[error(
        "the pending migrations are refused by the code floor rule, and nothing was applied:{}",
        lines(.refusals)
    )]
    Narrowing {
        /// Every refusal, in version and statement order.
        refusals: Vec<NarrowingRefusal>,
    },
    /// The database's catalog could not be read for the code floor rule.
    #[error("could not read the database catalog for the code floor rule; nothing was applied")]
    Catalog {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// With strict mode on, pending files' code-floor headers did not resolve to a merge
    /// commit.
    #[error(
        "the code-floor headers of the pending migrations cannot be resolved on {repository}, \
         and nothing was applied:{}",
        lines(.unresolved)
    )]
    CodeFloors {
        /// The plane source repository, `owner/name`.
        repository: String,
        /// Every file whose header did not resolve, in version order.
        unresolved: Vec<UnresolvedFloor>,
    },
    /// The descent gate refused this binary: it cannot show that the build commit descends from
    /// a code floor row's commit. Before applying, nothing was applied.
    #[error("this binary is refused by the descent gate: {0}")]
    Descent(Box<DescentRefusal>),
    /// A pending file's schema could not be created.
    #[error("the schema {schema:?} could not be created, and no file was applied")]
    Schema {
        /// The schema.
        schema: String,
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// A file failed and was rolled back. The files before it stay applied.
    #[error("{file}: the migration failed, nothing of it was applied, and the run stopped")]
    Failed {
        /// The up file, relative to the tree root.
        file: String,
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// A file holds its own transaction control, which may have ended the runner's
    /// transaction, so the file may not have run as one transaction with its ledger row. Its
    /// ledger row is not written, and the files before it stay applied.
    #[error(
        "{file}: the migration holds its own transaction control, which may have ended the \
         runner's transaction, so part of it may have been applied; no ledger row was written \
         for it, and the run stopped"
    )]
    Escaped {
        /// The up file, relative to the tree root.
        file: String,
        /// The client's error, when a statement of the file failed.
        source: Option<tokio_postgres::Error>,
    },
    /// A file's `COMMIT`, or the ledger insert after a no-transaction file, got no clear
    /// answer, so whether the file's ledger row was written is unknown. The files before it
    /// stay applied.
    #[error(
        "{file}: whether the migration and its ledger row were committed is unknown, and the \
         run stopped; the next run decides by its ledger row"
    )]
    OutcomeUnknown {
        /// The up file, relative to the tree root.
        file: String,
        /// The missing answer, with the client's error when the connection failed.
        source: Unanswered,
    },
    /// The connect or a statement the runner sent itself got no answer in time, so the run
    /// stopped and its connection is closed. The files before `file` stay applied; `file`
    /// itself is rolled back, or for a no-transaction file may be partly applied with no ledger
    /// row.
    #[error(
        "{}the database did not answer, and the run stopped with its connection closed",
        at_file(.file)
    )]
    Unanswered {
        /// The up file that was running, relative to the tree root; `None` before the first file
        /// or after the last.
        file: Option<String>,
        /// The missing answer.
        source: Unanswered,
    },
    /// A file with the no-transaction header stopped; the reason says how much of it ran. Its
    /// ledger row is not written, and the files before it stay applied.
    #[error("{file}: {reason}; no ledger row was written for it, and the run stopped")]
    OutsideTransaction {
        /// The up file, relative to the tree root.
        file: String,
        /// Where the file stopped.
        reason: OutsideFailure,
        /// The client's error, when a statement failed.
        source: Option<tokio_postgres::Error>,
    },
    /// Every file went through, but the migration lock could not be released; it goes with
    /// the session.
    #[error("the migrations were applied, but the migration lock could not be released")]
    Unlock {
        /// The client's error, or `None` when the session did not hold the lock.
        source: Option<tokio_postgres::Error>,
    },
}

/// `file` as the start of an error's text.
fn at_file(file: &Option<String>) -> String {
    file.as_ref()
        .map(|file| format!("{file}: "))
        .unwrap_or_default()
}

/// Where a file with the no-transaction header stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OutsideFailure {
    /// The file holds its own transaction control, or cannot be split; none of it ran.
    TransactionControl,
    /// A statement failed; the statements before it stay applied.
    Statement {
        /// The line of the failing statement, counted from 1.
        line: usize,
    },
    /// Every statement ran, but the session's search path could not be reset.
    Reset,
    /// Every statement ran, but the ledger refused the file's row.
    Record,
}

impl fmt::Display for OutsideFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TransactionControl => write!(
                f,
                "the migration runs outside a transaction but holds its own transaction control, \
                 so none of it was run"
            ),
            Self::Statement { line } => write!(
                f,
                "the statement at line {line} failed outside a transaction, so part of the \
                 migration may have been applied"
            ),
            Self::Reset => write!(
                f,
                "every statement of the migration ran, but the search path could not be reset"
            ),
            Self::Record => write!(
                f,
                "every statement of the migration ran, but its ledger row could not be written"
            ),
        }
    }
}

/// Applies the tree, given as `(path relative to the tree root, bytes)` pairs, to the database
/// `config` names.
///
/// The tree is checked first. A dedicated connection then takes the migration lock, polling
/// every 100 ms while another run holds it, creates the ledger if it is missing, and plans the
/// tree against it: an edited or renamed applied file stops the run before anything is written.
/// The code floor rule then judges the pending files, and a pending file that cannot be split,
/// or a narrowing change of an object that existed before the pending set in a file without a
/// code-floor header above [`CODE_FLOOR_CUT_OVER`], stops the run with
/// [`ApplyError::Narrowing`] before anything is written. The pending files' code-floor headers are then
/// resolved through `floors`, each change read once; with strict mode on, one that does not
/// resolve stops the run before any file runs, and otherwise it is a warning and its row keeps
/// no merge commit. When `floors` carry the descent gate, it runs before the headers are
/// resolved, over the ledger as read under the lock, and a refusal stops the run there with
/// [`ApplyError::Descent`], before any file runs. The pending files then run in version order,
/// and the first failure stops the run. A transactional file runs in one transaction with its
/// ledger row; a file with the no-transaction header runs statement by statement outside a
/// transaction, and its ledger row is written after it.
///
/// The connect and every statement but those of a file wait for their answer no longer than
/// 30 s; a file's own statements wait with no limit.
pub async fn apply<M: MergeReads>(
    config: &Config,
    tree: &[(&str, &[u8])],
    floors: &CodeFloors<M>,
) -> Result<Outcome, ApplyError> {
    let limit = AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT));
    apply_within(config, tree, limit, floors).await
}

/// [`apply`], with the connect and every statement but those of a file waiting at most `limit`.
pub(crate) async fn apply_within<M: MergeReads>(
    config: &Config,
    tree: &[(&str, &[u8])],
    limit: AnswerLimit,
    floors: &CodeFloors<M>,
) -> Result<Outcome, ApplyError> {
    let report = validate(tree).map_err(|errors| ApplyError::Tree { errors })?;
    let mut warnings: Vec<ApplyWarning> = report
        .warnings
        .iter()
        .cloned()
        .map(ApplyWarning::Tree)
        .collect();

    let client = LimitedClient::connect(config, limit.duration(), limit)
        .await
        .map_err(|error| match error {
            StatementError::Postgres(source) => ApplyError::Connect { source },
            StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
        })?;

    let result = match lock(&client).await {
        Err(StatementError::Postgres(source)) => Err(ApplyError::Lock { source }),
        Err(StatementError::Unanswered(source)) => {
            Err(ApplyError::Unanswered { file: None, source })
        }
        Ok(()) => {
            let (run, unlockable) = locked(&client, &report, tree, floors, &mut warnings).await;
            // A lost client sends nothing more, so no unlock is tried on it.
            let unlock = if unlockable && !client.is_lost() {
                Some(unlock(&client).await)
            } else {
                None
            };
            match (run, unlock) {
                (Ok(_), Some(Err(error))) => Err(error),
                (Err(error), Some(Err(unlock))) => {
                    tracing::warn!(
                        error = %unlock,
                        "after a failed migration run the lock could not be released; it goes with the session"
                    );
                    Err(error)
                }
                (run, _) => run,
            }
        }
    };
    // Never waits for the connection's task after a missing answer.
    client.finish().await;
    for warning in &warnings {
        tracing::warn!(%warning, "migration warning");
    }
    result.map(|applied| Outcome { applied, warnings })
}

/// Takes the migration lock, trying again every [`LOCK_RETRY`] while another session holds it.
/// No statement is open between tries.
pub(super) async fn lock(client: &LimitedClient) -> Result<(), StatementError> {
    loop {
        let taken: bool = client
            .query_one("SELECT pg_try_advisory_lock($1)", &[&MIGRATION_LOCK_KEY])
            .await?
            .try_get(0)?;
        if taken {
            return Ok(());
        }
        tokio::time::sleep(LOCK_RETRY).await;
    }
}

/// Why the migration lock could not be released.
pub(super) enum Release {
    /// The session did not hold the lock.
    NotHeld,
    /// The server refused the unlock, or the connection failed.
    Postgres(tokio_postgres::Error),
    /// The unlock got no answer in time.
    Unanswered(Unanswered),
}

/// Releases the migration lock. A `false` answer means the session did not hold it.
pub(super) async fn release(client: &LimitedClient) -> Result<(), Release> {
    let row = client
        .query_one("SELECT pg_advisory_unlock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .map_err(|error| match error {
            StatementError::Postgres(source) => Release::Postgres(source),
            StatementError::Unanswered(source) => Release::Unanswered(source),
        })?;
    match row.try_get::<_, bool>(0) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Release::NotHeld),
        Err(source) => Err(Release::Postgres(source)),
    }
}

/// Releases the migration lock after an up run.
async fn unlock(client: &LimitedClient) -> Result<(), ApplyError> {
    release(client).await.map_err(|error| match error {
        Release::NotHeld => ApplyError::Unlock { source: None },
        Release::Postgres(source) => ApplyError::Unlock {
            source: Some(source),
        },
        Release::Unanswered(source) => ApplyError::Unanswered { file: None, source },
    })
}

/// The part of a run under the lock. Gives the applied files or the error, and whether the
/// session can still release the lock: not after a failed `ROLLBACK`, which may leave the
/// transaction open, nor after a missing answer.
async fn locked<M: MergeReads>(
    client: &LimitedClient,
    report: &Report,
    tree: &[(&str, &[u8])],
    floors: &CodeFloors<M>,
    warnings: &mut Vec<ApplyWarning>,
) -> (Result<Vec<Applied>, ApplyError>, bool) {
    let (pending, rows) = match prepare(client, report, tree, warnings).await {
        Ok(prepared) => prepared,
        Err(error) => return (Err(error), true),
    };
    if let Err(error) = descent::gate_locked(client, floors, &rows).await {
        return (Err(error), true);
    }
    let migrations: Vec<&Migration> = pending.iter().map(|(migration, _)| *migration).collect();
    let (recorded, unresolved) = floors::resolve(floors, &migrations).await;
    if floors.strict() && !unresolved.is_empty() {
        return (
            Err(ApplyError::CodeFloors {
                repository: floors.repository().to_owned(),
                unresolved,
            }),
            true,
        );
    }
    warnings.extend(unresolved.into_iter().map(ApplyWarning::CodeFloor));
    if let Err(error) = create_schemas(client, &pending).await {
        return (Err(error), true);
    }
    let mut applied = Vec::new();
    for ((migration, bytes), floor) in pending.into_iter().zip(&recorded) {
        let write = LedgerWrite::Insert {
            schema: &migration.schema,
            version: &migration.version,
            name: &migration.name,
            sha256: ledger::digest(bytes),
            floor: floor.as_ref(),
        };
        let file = migration.up.as_str();
        let run = if migration.no_transaction {
            run_outside(client, &migration.schema, bytes, &write, accept_insert).await
        } else {
            run_file(client, &migration.schema, bytes, &write, accept_insert).await
        };
        match run {
            Ok(()) => applied.push(Applied {
                schema: migration.schema.clone(),
                version: migration.version.clone(),
                name: migration.name.clone(),
                file: migration.up.clone(),
            }),
            Err((failure, unlockable)) => return (Err(up_error(file, failure)), unlockable),
        }
    }
    (Ok(applied), true)
}

/// An insert is accepted whatever it counts, as before the runners were shared.
fn accept_insert(_rows: u64) -> Result<(), Infallible> {
    Ok(())
}

/// The error of an up file's failure, naming the up file.
fn up_error(file: &str, failure: FileFailure<Infallible>) -> ApplyError {
    let file = file.to_owned();
    match failure {
        FileFailure::Failed(source) => ApplyError::Failed { file, source },
        FileFailure::Escaped(source) => ApplyError::Escaped { file, source },
        FileFailure::OutcomeUnknown(source) => ApplyError::OutcomeUnknown { file, source },
        FileFailure::Unanswered(source) => ApplyError::Unanswered {
            file: Some(file),
            source,
        },
        FileFailure::Outside { reason, source } => ApplyError::OutsideTransaction {
            file,
            reason,
            source,
        },
        FileFailure::Refused(never) => match never {},
    }
}

/// The migration ledger write that goes with a file: in its transaction, or after it outside
/// one.
pub(super) enum LedgerWrite<'a> {
    /// Records an applied up file.
    Insert {
        /// The schema.
        schema: &'a str,
        /// The version.
        version: &'a str,
        /// The name.
        name: &'a str,
        /// The sha256 of the up file's bytes.
        sha256: Vec<u8>,
        /// The code floor the row records, when the file has a code-floor header.
        floor: Option<&'a RecordedFloor>,
    },
    /// Deletes the row of a reverted migration.
    Delete {
        /// The schema.
        schema: &'a str,
        /// The version.
        version: &'a str,
    },
}

impl LedgerWrite<'_> {
    /// Sends the write, and gives how many rows it affected.
    async fn send(&self, client: &LimitedClient) -> Result<u64, StatementError> {
        match self {
            Self::Insert {
                schema,
                version,
                name,
                sha256,
                floor,
            } => {
                let change = floor.map(|floor| floor.change);
                let commit = floor.and_then(|floor| floor.commit.as_deref());
                let source = floor.map(|floor| floor.repository.as_str());
                client
                    .execute(
                        &ledger::insert_statement(),
                        &[
                            schema,
                            version,
                            name,
                            &KIND_MIGRATION,
                            sha256,
                            &change,
                            &commit,
                            &source,
                        ],
                    )
                    .await
            }
            Self::Delete { schema, version } => {
                client
                    .execute(&ledger::delete_statement(), &[schema, version])
                    .await
            }
        }
    }
}

/// Why a file run with its migration ledger write stopped, whichever way it runs; each caller
/// names its own file and words it. `R` is why the caller refuses what the write affected.
pub(super) enum FileFailure<R> {
    /// The file or its write failed and was rolled back.
    Failed(tokio_postgres::Error),
    /// The file's own transaction control may have ended the runner's transaction; the write
    /// is not made.
    Escaped(Option<tokio_postgres::Error>),
    /// The `COMMIT`, or the write after a no-transaction file, got no clear answer.
    OutcomeUnknown(Unanswered),
    /// A statement the runner sent itself got no answer, and the connection is closed.
    Unanswered(Unanswered),
    /// A no-transaction file stopped; the reason says how much of it ran.
    Outside {
        /// Where the file stopped.
        reason: OutsideFailure,
        /// The client's error, when a statement failed.
        source: Option<tokio_postgres::Error>,
    },
    /// The caller refused what the write affected inside the file's transaction, which was
    /// rolled back.
    Refused(R),
}

/// Creates the ledger if it is missing, plans the tree against it and runs the code floor rule
/// over the pending files, before the descent gate, the header resolution or any file. Gives the
/// pending migrations with their bytes, in version order, and the ledger's rows as it read them.
///
/// The pending files are read once with [`narrowing::read_files`]. A file that cannot be split
/// is refused, whatever its version. A narrowing in a file without a code-floor header whose
/// version is above [`CODE_FLOOR_CUT_OVER`] is refused when its object, by its stored names,
/// existed before the pending set: by the pending places' reading, or else by the catalog. An
/// advisory whose table existed that way is a warning. Only those two cases look anything up, and
/// each distinct object once.
async fn prepare<'a>(
    client: &LimitedClient,
    report: &'a Report,
    tree: &[(&'a str, &'a [u8])],
    warnings: &mut Vec<ApplyWarning>,
) -> Result<Prepared<'a>, ApplyError> {
    let ledger_error = |error| match error {
        StatementError::Postgres(source) => ApplyError::Ledger { source },
        StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
    };
    ledger::bootstrap(client).await.map_err(ledger_error)?;
    let rows = ledger::read(client).await.map_err(ledger_error)?;
    let plan = ledger::plan(report, tree, &rows).map_err(|drifts| ApplyError::Drift { drifts })?;
    warnings.extend(plan.orphans.into_iter().map(|row| ApplyWarning::Orphan {
        schema: row.schema,
        version: row.version,
        name: row.name,
    }));
    let pending: Vec<(&Migration, &[u8])> = plan
        .pending
        .into_iter()
        .map(|migration| {
            let bytes = tree
                .iter()
                .find(|(path, _)| *path == migration.up)
                .map(|(_, bytes)| *bytes)
                .unwrap_or_default();
            (migration, bytes)
        })
        .collect();

    // The tree check refused every file that is not UTF-8.
    let texts: Vec<(&str, &str)> = pending
        .iter()
        .map(|(migration, bytes)| {
            (
                migration.up.as_str(),
                std::str::from_utf8(bytes).unwrap_or_default(),
            )
        })
        .collect();
    code_floor_rule(client, &pending, &texts, warnings).await?;
    Ok((pending, rows))
}

/// The code floor rule over the pending files and their texts, in version order, as
/// [`prepare`] describes it.
async fn code_floor_rule(
    client: &LimitedClient,
    pending: &[(&Migration, &[u8])],
    texts: &[(&str, &str)],
    warnings: &mut Vec<ApplyWarning>,
) -> Result<(), ApplyError> {
    let reading = narrowing::read_files(texts);
    let places = narrowing::pending_places(&reading);
    let mut refusals: Vec<NarrowingRefusal> = reading
        .unsplit
        .iter()
        .map(|(file, error)| NarrowingRefusal::Unsplit {
            file: file.clone(),
            error: error.clone(),
        })
        .collect();
    let mut looked_up: BTreeMap<Object, bool> = BTreeMap::new();
    let mut advisories = Vec::new();
    for read in &reading.statements {
        let above_cut_over = pending
            .iter()
            .find(|(migration, _)| migration.up == read.file)
            .is_some_and(|(migration, _)| {
                migration.code_floor.is_none() && migration.version.as_str() > CODE_FLOOR_CUT_OVER
            });
        if above_cut_over {
            for (narrowing, object) in &read.reading.narrowings {
                if existed(client, &places, &mut looked_up, object).await? {
                    refusals.push(NarrowingRefusal::Headerless {
                        file: read.file.clone(),
                        line: read.statement.line,
                        statement: read.statement.text.clone(),
                        narrowing: *narrowing,
                        object: object.clone(),
                    });
                }
            }
        }
        for (advisory, object) in &read.reading.advisories {
            if existed(client, &places, &mut looked_up, object).await? {
                advisories.push(Notice {
                    file: read.file.clone(),
                    line: read.statement.line,
                    statement: read.statement.text.clone(),
                    advisory: *advisory,
                    object: object.clone(),
                });
            }
        }
    }
    if !refusals.is_empty() {
        return Err(ApplyError::Narrowing { refusals });
    }
    warnings.extend(advisories.into_iter().map(ApplyWarning::Advisory));
    Ok(())
}

/// Whether `object` existed before the pending set, by its stored names: by the pending places'
/// reading, or else by the catalog, each distinct stored object looked up once.
async fn existed(
    client: &LimitedClient,
    places: &narrowing::Places,
    looked_up: &mut BTreeMap<Object, bool>,
    object: &Object,
) -> Result<bool, ApplyError> {
    let stored = object.stored();
    if places.existed_by_reading(&stored) {
        return Ok(true);
    }
    if let Some(existed) = looked_up.get(&stored) {
        return Ok(*existed);
    }
    let existed = catalog::existed(client, &stored)
        .await
        .map_err(|error| match error {
            StatementError::Postgres(source) => ApplyError::Catalog { source },
            StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
        })?;
    looked_up.insert(stored, existed);
    Ok(existed)
}

/// What [`prepare`] gives: the pending migrations with their bytes, and the ledger's rows.
type Prepared<'a> = (Vec<(&'a Migration, &'a [u8])>, Vec<LedgerRow>);

/// Creates each pending file's schema when it is missing, before the first file runs.
async fn create_schemas(
    client: &LimitedClient,
    pending: &[(&Migration, &[u8])],
) -> Result<(), ApplyError> {
    let mut done: Vec<&str> = Vec::new();
    for (migration, _) in pending {
        let schema = migration.schema.as_str();
        if done.contains(&schema) {
            continue;
        }
        client
            .batch_execute(&format!("CREATE SCHEMA IF NOT EXISTS {}", quoted(schema)))
            .await
            .map_err(|error| match error {
                StatementError::Postgres(source) => ApplyError::Schema {
                    schema: schema.to_owned(),
                    source,
                },
                StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
            })?;
        done.push(schema);
    }
    Ok(())
}

/// Runs one file and its migration ledger write in one transaction. `accept` refuses what the
/// write affected, which rolls the transaction back. On an error, gives it with whether the
/// session can still release the lock.
///
/// The transaction's id is read before and after the file: a file whose own transaction
/// control ended the runner's transaction gets no ledger write. The file's text waits for its
/// answer with no limit; every other statement waits the client's limit.
pub(super) async fn run_file<R>(
    client: &LimitedClient,
    schema: &str,
    bytes: &[u8],
    write: &LedgerWrite<'_>,
    accept: impl Fn(u64) -> Result<(), R>,
) -> Result<(), (FileFailure<R>, bool)> {
    // The tree check refused every file that is not UTF-8.
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    let lost = |source| (FileFailure::Unanswered(source), false);

    let txid = match open(client, schema).await {
        Ok(txid) => txid,
        Err(StatementError::Postgres(source)) => {
            return Err(abandon(client, FileFailure::Failed(source)).await);
        }
        Err(StatementError::Unanswered(source)) => return Err(lost(source)),
    };
    match client.batch_execute_unlimited(text).await {
        Ok(()) => {}
        Err(StatementError::Postgres(source)) => {
            let rolled_back = client.batch_execute("ROLLBACK").await.is_ok();
            let failure = if has_transaction_control(text) || committed(client, txid).await {
                FileFailure::Escaped(Some(source))
            } else {
                FileFailure::Failed(source)
            };
            return Err((failure, rolled_back));
        }
        Err(StatementError::Unanswered(source)) => return Err(lost(source)),
    }
    match current_txid(client).await {
        Ok(now) if now == txid => {}
        Ok(_) => return Err(abandon(client, FileFailure::Escaped(None)).await),
        Err(StatementError::Unanswered(source)) => return Err(lost(source)),
        Err(StatementError::Postgres(source)) if has_transaction_control(text) => {
            return Err(abandon(client, FileFailure::Escaped(Some(source))).await);
        }
        Err(StatementError::Postgres(source)) => {
            return Err(abandon(client, FileFailure::Failed(source)).await);
        }
    }
    match write.send(client).await {
        Ok(rows) => {
            if let Err(refusal) = accept(rows) {
                return Err(abandon(client, FileFailure::Refused(refusal)).await);
            }
        }
        Err(StatementError::Postgres(source)) => {
            return Err(abandon(client, FileFailure::Failed(source)).await);
        }
        Err(StatementError::Unanswered(source)) => return Err(lost(source)),
    }
    match client.commit().await {
        Ok(()) => Ok(()),
        // The server answered that it rolled back.
        Err(StatementError::Postgres(source)) => Err((FileFailure::Failed(source), true)),
        Err(StatementError::Unanswered(source)) => Err((FileFailure::OutcomeUnknown(source), true)),
    }
}

/// Runs one file with the no-transaction header: each statement on its own, outside a
/// transaction, in the file's schema, and then its migration ledger write, which commits by
/// itself. When `accept` refuses what the write affected, the file stops with
/// [`OutsideFailure::Record`]. On an error, gives it with whether the session can still release
/// the lock, which it can unless an answer is missing.
///
/// A file holding its own transaction control is refused before any statement runs. The file's
/// statements wait for their answer with no limit; every other statement waits the client's
/// limit.
pub(super) async fn run_outside<R>(
    client: &LimitedClient,
    schema: &str,
    bytes: &[u8],
    write: &LedgerWrite<'_>,
    accept: impl Fn(u64) -> Result<(), R>,
) -> Result<(), (FileFailure<R>, bool)> {
    // The tree check refused every file that is not UTF-8.
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    let outside = |reason, source| (FileFailure::Outside { reason, source }, true);
    let lost = |source| (FileFailure::Unanswered(source), false);
    let statements = match sql::split(text) {
        Ok(statements) if !has_transaction_control(text) => statements,
        _ => return Err(outside(OutsideFailure::TransactionControl, None)),
    };
    match client
        .batch_execute(&format!("SET search_path TO {}", quoted(schema)))
        .await
    {
        Ok(()) => {}
        Err(StatementError::Postgres(source)) => {
            return Err((FileFailure::Failed(source), true));
        }
        Err(StatementError::Unanswered(source)) => return Err(lost(source)),
    }
    for statement in &statements {
        let source_text = text.get(statement.span.clone()).unwrap_or_default();
        match client.batch_execute_unlimited(source_text).await {
            Ok(()) => {}
            Err(StatementError::Postgres(source)) => {
                let _ = client.batch_execute("RESET search_path").await;
                return Err(outside(
                    OutsideFailure::Statement {
                        line: statement.line,
                    },
                    Some(source),
                ));
            }
            Err(StatementError::Unanswered(source)) => return Err(lost(source)),
        }
    }
    match client.batch_execute("RESET search_path").await {
        Ok(()) => {}
        Err(StatementError::Postgres(source)) => {
            return Err(outside(OutsideFailure::Reset, Some(source)));
        }
        Err(StatementError::Unanswered(source)) => return Err(lost(source)),
    }
    match client.autocommit(write.send(client)).await {
        Ok(rows) => accept(rows).map_err(|_| outside(OutsideFailure::Record, None)),
        // The server answered that it rolled back.
        Err(StatementError::Postgres(source)) => Err(outside(OutsideFailure::Record, Some(source))),
        Err(StatementError::Unanswered(source)) => Err((FileFailure::OutcomeUnknown(source), true)),
    }
}

/// Opens the file's transaction in its schema and gives the transaction's id.
async fn open(client: &LimitedClient, schema: &str) -> Result<i64, StatementError> {
    client.batch_execute("BEGIN").await?;
    client
        .batch_execute(&format!("SET LOCAL search_path TO {}", quoted(schema)))
        .await?;
    current_txid(client).await
}

/// The id of the session's current transaction. Outside a transaction block, each call runs in
/// a transaction of its own and so gives a new id.
async fn current_txid(client: &LimitedClient) -> Result<i64, StatementError> {
    Ok(client
        .query_one("SELECT txid_current()", &[])
        .await?
        .try_get(0)?)
}

/// Whether the transaction `txid` committed, as far as the server can still tell.
async fn committed(client: &LimitedClient, txid: i64) -> bool {
    client
        .query_one("SELECT txid_status($1)", &[&txid])
        .await
        .ok()
        .and_then(|row| row.try_get::<_, Option<String>>(0).ok())
        .is_some_and(|status| status.as_deref() == Some("committed"))
}

/// Rolls the file's transaction back after `failure`, and gives it with whether the rollback
/// succeeded, and so whether the session can still release the lock.
async fn abandon<R>(client: &LimitedClient, failure: FileFailure<R>) -> (FileFailure<R>, bool) {
    let rolled_back = client.batch_execute("ROLLBACK").await.is_ok();
    (failure, rolled_back)
}

/// Whether a file holds a top-level statement that starts or ends a transaction, through which
/// it may leave the runner's transaction. A file that cannot be split counts as holding one.
fn has_transaction_control(text: &str) -> bool {
    let Ok(statements) = sql::split(text) else {
        return true;
    };
    statements.iter().any(|statement| {
        let word = |at: usize| match statement.tokens.get(at) {
            Some(Token::Word(word)) => Some(word.as_str()),
            _ => None,
        };
        match word(0) {
            Some("begin" | "start" | "commit" | "end" | "abort") => true,
            Some("rollback") => word(1) != Some("to"),
            Some("prepare") => word(1) == Some("transaction"),
            _ => false,
        }
    })
}

/// Whether a `COMMIT` error means the transaction was rolled back: a database error of
/// severity `ERROR` on a session that is still open. Anything else, a closed connection, an
/// I/O error, `FATAL`, `PANIC` or a missing reply, leaves the outcome unknown.
pub(crate) fn commit_rolled_back(client: &Client, error: &tokio_postgres::Error) -> bool {
    !client.is_closed()
        && error
            .as_db_error()
            .and_then(|db| db.parsed_severity())
            .is_some_and(|severity| severity == tokio_postgres::error::Severity::Error)
}

/// A schema name as a quoted identifier.
fn quoted(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
