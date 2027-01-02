//! Reverting a database to a named version: the pure planner, which decides every refusal
//! before anything runs, and the run, which reverts the applied migrations above that version
//! in reverse chain order under the migration lock.
//!
//! The named version must have a migration ledger row and stays applied. There is no "N steps
//! back" and no force. A migration ledger row above it that has a code floor, or that is a
//! baseline, refuses the run, as does any drift of the tree or a row above it that no file has.
//! A migration with no down file stays applied, with a warning, and a migration that adds an
//! irreversible enum value is reverted only in part, with a warning given before the first down
//! file runs.
//!
//! A transactional down file runs in one transaction with the delete of its migration ledger
//! row. A down file with the no-transaction header runs statement by statement outside a
//! transaction, and its row is deleted after its last statement succeeded. A delete that does
//! not affect exactly one row stops the run: inside the transaction it is rolled back with the
//! file. The first failure stops the run and names the down file.

use std::collections::BTreeSet;
use std::fmt;

use tokio_postgres::Config;

use super::apply::{FileFailure, LedgerWrite, OutsideFailure, Release, lock, release};
use super::apply::{run_file, run_outside};
use super::ledger::{self, Drift, KIND_BASELINE, KIND_MIGRATION, LedgerRow, lines};
use super::tree::{Down, Migration, Report, SCHEMA, TreeError, validate};
use crate::limited::{AnswerLimit, LimitedClient, StatementError, Unanswered, answer_limit};
use crate::queue::LOCK_WAIT_DEFAULT;

/// What a down run would revert, decided before anything runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownPlan<'tree> {
    /// The migrations to revert, each with its down file, highest version first.
    pub reverts: Vec<(&'tree Migration, &'tree Down)>,
    /// The warnings, given before the first down file runs.
    pub warnings: Vec<DownWarning>,
}

/// Something a down run noticed and went on despite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownWarning {
    /// An applied migration above the target has no down file, so it stays applied.
    MissingDown {
        /// The up file, relative to the tree root.
        file: String,
    },
    /// A migration in the range adds an enum value, which Postgres cannot drop, so its revert
    /// is partial.
    PartialEnum {
        /// The up file, relative to the tree root.
        file: String,
        /// The schema of the enum type.
        schema: String,
        /// The enum type.
        type_name: String,
        /// The value that stays.
        value: String,
    },
    /// The migration ledger records a migration at or below the target whose version has no
    /// file; its row is kept.
    Orphan {
        /// The recorded schema.
        schema: String,
        /// The recorded version.
        version: String,
        /// The recorded name.
        name: String,
    },
}

impl fmt::Display for DownWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDown { file } => write!(
                f,
                "{file}: the migration has no down file, so it stays applied"
            ),
            Self::PartialEnum {
                file,
                schema,
                type_name,
                value,
            } => write!(
                f,
                "{file}: the migration adds the enum value {schema}.{type_name}.{value}, which \
                 Postgres cannot drop, so its revert is partial and the value stays"
            ),
            Self::Orphan {
                schema,
                version,
                name,
            } => write!(
                f,
                "{schema} {version}_{name}: the migration ledger records this migration but no \
                 file has its version; its row is kept"
            ),
        }
    }
}

/// What a down run reports as it goes, in order: every warning first, then each down file just
/// before it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownEvent {
    /// A warning of the plan, given before the first down file runs.
    Warning(DownWarning),
    /// A down file is about to run.
    Reverting {
        /// The down file, relative to the tree root.
        file: String,
    },
}

/// What a successful down run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DownOutcome {
    /// The migrations reverted, in the order they were: highest version first.
    pub reverted: Vec<Migration>,
    /// The warnings, also logged.
    pub warnings: Vec<DownWarning>,
}

/// Why a down run stopped. Errors from other crates are kept as sources only.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DownError {
    /// The tree is refused by its check; nothing connected.
    #[error("the migration tree is refused, and nothing was reverted:{}", lines(.errors))]
    Tree {
        /// Every error of the check.
        errors: Vec<TreeError>,
    },
    /// The target version has no migration ledger row.
    #[error(
        "the migration ledger has no row for version {version} of schema {SCHEMA}, so there is \
         nothing to revert to, and nothing was reverted"
    )]
    NoTarget {
        /// The target version.
        version: String,
    },
    /// Migration ledger rows above the target have a code floor or are baselines.
    #[error(
        "the migrations above the target cross a code floor or a baseline, which down never \
         reverts, and nothing was reverted; rebuild the database instead:{}",
        crossed(.rows)
    )]
    Crossing {
        /// Every crossed row, in version order.
        rows: Vec<LedgerRow>,
    },
    /// The tree no longer matches the migration ledger.
    #[error(
        "the tree does not match the migration ledger, and nothing was reverted:{}",
        lines(.drifts)
    )]
    Drift {
        /// Every drift, in version order.
        drifts: Vec<Drift>,
    },
    /// Migration ledger rows above the target have no file, so they cannot be reverted.
    #[error(
        "the migration ledger records migrations above the target that no file has, so they \
         cannot be reverted, and nothing was reverted:{}",
        orphaned(.rows)
    )]
    Orphans {
        /// Every orphan row above the target, in version order.
        rows: Vec<LedgerRow>,
    },
    /// The dedicated connection could not be made.
    #[error("could not connect to the database to revert it; nothing was reverted")]
    Connect {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// The migration lock could not be taken.
    #[error("could not take the migration lock; nothing was reverted")]
    Lock {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// The migration ledger could not be read.
    #[error("could not read the migration ledger; nothing was reverted")]
    Ledger {
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// A down file failed and was rolled back. The reverts before it stay done.
    #[error(
        "{file}: the down file failed, nothing of it was run, its migration ledger row is kept, \
         and the run stopped"
    )]
    Failed {
        /// The down file, relative to the tree root.
        file: String,
        /// The client's error.
        source: tokio_postgres::Error,
    },
    /// A down file holds its own transaction control, which may have ended the runner's
    /// transaction. Its migration ledger row is kept.
    #[error(
        "{file}: the down file holds its own transaction control, which may have ended the \
         runner's transaction, so part of the revert may have run; its migration ledger row is \
         kept, and the run stopped"
    )]
    Escaped {
        /// The down file, relative to the tree root.
        file: String,
        /// The client's error, when a statement of the file failed.
        source: Option<tokio_postgres::Error>,
    },
    /// The delete of a transactional down file's migration ledger row did not affect exactly
    /// one row, so the revert was rolled back with it.
    #[error(
        "{file}: deleting the migration ledger row affected {rows} rows instead of one, so the \
         revert was rolled back; its migration ledger row is kept, and the run stopped"
    )]
    RowCount {
        /// The down file, relative to the tree root.
        file: String,
        /// The rows the delete affected.
        rows: u64,
    },
    /// A down file's `COMMIT`, or the delete after a no-transaction down file, got no clear
    /// answer.
    #[error(
        "{file}: whether the revert and the deletion of its migration ledger row were committed \
         is unknown, and the run stopped; the migration ledger row shows whether the migration \
         is still applied"
    )]
    OutcomeUnknown {
        /// The down file, relative to the tree root.
        file: String,
        /// The missing answer, with the client's error when the connection failed.
        source: Unanswered,
    },
    /// The connect or a statement the runner sent itself got no answer in time, so the run
    /// stopped and its connection is closed.
    #[error(
        "{}the database did not answer, and the run stopped with its connection closed",
        at_file(.file)
    )]
    Unanswered {
        /// The down file that was running, relative to the tree root; `None` before the first
        /// file or after the last.
        file: Option<String>,
        /// The missing answer.
        source: Unanswered,
    },
    /// A down file with the no-transaction header stopped; the reason says how much of it ran.
    #[error("{file}: {}", revert_reason(.reason))]
    OutsideTransaction {
        /// The down file, relative to the tree root.
        file: String,
        /// Where the file stopped.
        reason: OutsideFailure,
        /// The client's error, when a statement failed.
        source: Option<tokio_postgres::Error>,
    },
    /// Every down file went through, but the migration lock could not be released; it goes
    /// with the session.
    #[error("the migrations were reverted, but the migration lock could not be released")]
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

/// Where a no-transaction down file stopped, worded for a revert.
fn revert_reason(reason: &OutsideFailure) -> String {
    let stopped = match reason {
        OutsideFailure::TransactionControl => {
            "the down file runs outside a transaction but holds its own transaction control, so \
             none of it was run"
                .to_owned()
        }
        OutsideFailure::Statement { line } => format!(
            "the statement at line {line} failed outside a transaction, so the revert may be \
             partly applied"
        ),
        OutsideFailure::Reset => {
            "every statement of the down file ran, but the search path could not be reset"
                .to_owned()
        }
        OutsideFailure::Record => "every statement of the down file ran, but its migration \
                                   ledger row could not be deleted"
            .to_owned(),
    };
    format!("{stopped}; its migration ledger row is kept, and the run stopped")
}

/// Each crossed row on a line of its own, with what it holds.
fn crossed(rows: &[LedgerRow]) -> String {
    rows.iter()
        .map(|row| {
            let holds = if row.kind == KIND_BASELINE {
                "is a baseline"
            } else {
                "has a code floor"
            };
            format!("\n{} {}_{}: {holds}", row.schema, row.version, row.name)
        })
        .collect()
}

/// Each orphan row on a line of its own.
fn orphaned(rows: &[LedgerRow]) -> String {
    rows.iter()
        .map(|row| format!("\n{} {}_{}", row.schema, row.version, row.name))
        .collect()
}

/// Whether down refuses to revert across a migration ledger row: it has a code floor or is a
/// baseline.
fn crosses(row: &LedgerRow) -> bool {
    row.floor_change.is_some()
        || row.floor_commit.is_some()
        || row.floor_source.is_some()
        || row.kind == KIND_BASELINE
}

/// Plans reverting a checked tree's database, whose migration ledger holds `rows`, to the
/// version `to`, which stays applied. It reads and writes nothing.
///
/// `tree` holds the bytes `report` was checked from. The checks run in this order, each
/// refusing before anything runs: `to` must have a row of schema [`SCHEMA`]; no row above it
/// may have a code floor or be a baseline; the tree must not drift from the rows (rows at or
/// below `to` that are not migrations are left out); and no row above `to` may lack a file.
/// Gives the migrations to revert, highest version first, with the warnings: a migration with
/// no down file stays applied, one with an irreversible-enum header is reverted only in part,
/// and an orphan row at or below `to` is kept.
pub fn down_plan<'tree>(
    report: &'tree Report,
    tree: &[(&str, &[u8])],
    rows: &[LedgerRow],
    to: &str,
) -> Result<DownPlan<'tree>, DownError> {
    let rows: Vec<&LedgerRow> = rows.iter().filter(|row| row.schema == SCHEMA).collect();
    if !rows.iter().any(|row| row.version == to) {
        return Err(DownError::NoTarget {
            version: to.to_owned(),
        });
    }
    let above = |row: &LedgerRow| row.version.as_str() > to;
    let crossing: Vec<LedgerRow> = rows
        .iter()
        .filter(|row| above(row) && crosses(row))
        .map(|row| (*row).clone())
        .collect();
    if !crossing.is_empty() {
        return Err(DownError::Crossing { rows: crossing });
    }

    // Every row above the target is reverted or refused, so it is checked whatever its kind.
    let checked: Vec<LedgerRow> = rows
        .iter()
        .filter(|row| above(row) || row.kind == KIND_MIGRATION)
        .map(|row| (*row).clone())
        .collect();
    let plan =
        ledger::plan(report, tree, &checked).map_err(|drifts| DownError::Drift { drifts })?;
    let (orphans, kept): (Vec<LedgerRow>, Vec<LedgerRow>) =
        plan.orphans.into_iter().partition(|row| above(row));
    if !orphans.is_empty() {
        return Err(DownError::Orphans { rows: orphans });
    }

    let mut warnings: Vec<DownWarning> = kept
        .into_iter()
        .map(|row| DownWarning::Orphan {
            schema: row.schema,
            version: row.version,
            name: row.name,
        })
        .collect();
    let applied: BTreeSet<&str> = checked
        .iter()
        .filter(|row| above(row))
        .map(|row| row.version.as_str())
        .collect();
    let mut reverts = Vec::new();
    for migration in report.migrations.iter().rev().filter(|migration| {
        migration.schema == SCHEMA && applied.contains(migration.version.as_str())
    }) {
        let Some(down) = &migration.down else {
            warnings.push(DownWarning::MissingDown {
                file: migration.up.clone(),
            });
            continue;
        };
        if let Some(declared) = &migration.irreversible_enum {
            warnings.push(DownWarning::PartialEnum {
                file: migration.up.clone(),
                schema: declared.schema.clone(),
                type_name: declared.type_name.clone(),
                value: declared.value.clone(),
            });
        }
        reverts.push((migration, down));
    }
    Ok(DownPlan { reverts, warnings })
}

/// Reverts the database `config` names to the version `to`, with the tree given as `(path
/// relative to the tree root, bytes)` pairs.
///
/// The tree is checked first. A dedicated connection then takes the migration lock, polling
/// while another run holds it, reads the migration ledger, which it never creates, and plans
/// the revert with [`down_plan`], which refuses before anything runs. Every warning goes to the
/// log and to `on_event` before the first down file runs, and each down file is announced to
/// `on_event` just before it runs, highest version first. The first failure stops the run.
///
/// The connect and every statement but those of a file wait for their answer no longer than
/// 30 s; a file's own statements wait with no limit.
pub async fn down(
    config: &Config,
    tree: &[(&str, &[u8])],
    to: &str,
    on_event: impl FnMut(&DownEvent),
) -> Result<DownOutcome, DownError> {
    let limit = AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT));
    down_within(config, tree, to, limit, on_event).await
}

/// [`down`], with the connect and every statement but those of a file waiting at most `limit`.
pub(crate) async fn down_within(
    config: &Config,
    tree: &[(&str, &[u8])],
    to: &str,
    limit: AnswerLimit,
    mut on_event: impl FnMut(&DownEvent),
) -> Result<DownOutcome, DownError> {
    let report = validate(tree).map_err(|errors| DownError::Tree { errors })?;
    let client = LimitedClient::connect(config, limit.duration(), limit)
        .await
        .map_err(|error| match error {
            StatementError::Postgres(source) => DownError::Connect { source },
            StatementError::Unanswered(source) => DownError::Unanswered { file: None, source },
        })?;

    let mut warnings = Vec::new();
    let result = match lock(&client).await {
        Err(StatementError::Postgres(source)) => Err(DownError::Lock { source }),
        Err(StatementError::Unanswered(source)) => {
            Err(DownError::Unanswered { file: None, source })
        }
        Ok(()) => {
            let (run, unlockable) =
                locked(&client, &report, tree, to, &mut warnings, &mut on_event).await;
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
                        "after a failed down run the migration lock could not be released; it goes with the session"
                    );
                    Err(error)
                }
                (run, _) => run,
            }
        }
    };
    // Never waits for the connection's task after a missing answer.
    client.finish().await;
    result.map(|reverted| DownOutcome { reverted, warnings })
}

/// Releases the migration lock after a down run.
async fn unlock(client: &LimitedClient) -> Result<(), DownError> {
    release(client).await.map_err(|error| match error {
        Release::NotHeld => DownError::Unlock { source: None },
        Release::Postgres(source) => DownError::Unlock {
            source: Some(source),
        },
        Release::Unanswered(source) => DownError::Unanswered { file: None, source },
    })
}

/// The part of a down run under the lock. Gives the reverted migrations or the error, and
/// whether the session can still release the lock: not after a failed `ROLLBACK`, which may
/// leave the transaction open, nor after a missing answer.
async fn locked(
    client: &LimitedClient,
    report: &Report,
    tree: &[(&str, &[u8])],
    to: &str,
    warnings: &mut Vec<DownWarning>,
    on_event: &mut impl FnMut(&DownEvent),
) -> (Result<Vec<Migration>, DownError>, bool) {
    let rows = match ledger::read(client).await {
        Ok(rows) => rows,
        Err(StatementError::Postgres(source)) => return (Err(DownError::Ledger { source }), true),
        Err(StatementError::Unanswered(source)) => {
            return (Err(DownError::Unanswered { file: None, source }), true);
        }
    };
    let plan = match down_plan(report, tree, &rows, to) {
        Ok(plan) => plan,
        Err(error) => return (Err(error), true),
    };
    for warning in &plan.warnings {
        tracing::warn!(%warning, "migration warning");
        on_event(&DownEvent::Warning(warning.clone()));
    }
    warnings.extend(plan.warnings);

    let mut reverted = Vec::new();
    for (migration, down) in plan.reverts {
        on_event(&DownEvent::Reverting {
            file: down.file.clone(),
        });
        let bytes = tree
            .iter()
            .find(|(path, _)| *path == down.file)
            .map(|(_, bytes)| *bytes)
            .unwrap_or_default();
        let write = LedgerWrite::Delete {
            schema: &migration.schema,
            version: &migration.version,
        };
        let run = if down.no_transaction {
            run_outside(client, &migration.schema, bytes, &write, exactly_one).await
        } else {
            run_file(client, &migration.schema, bytes, &write, exactly_one).await
        };
        match run {
            Ok(()) => reverted.push(migration.clone()),
            Err((failure, unlockable)) => {
                return (Err(down_error(&down.file, failure)), unlockable);
            }
        }
    }
    (Ok(reverted), true)
}

/// Accepts a delete of exactly one migration ledger row, and refuses any other count.
fn exactly_one(rows: u64) -> Result<(), u64> {
    if rows == 1 { Ok(()) } else { Err(rows) }
}

/// The error of a down file's failure, naming the down file.
fn down_error(file: &str, failure: FileFailure<u64>) -> DownError {
    let file = file.to_owned();
    match failure {
        FileFailure::Failed(source) => DownError::Failed { file, source },
        FileFailure::Escaped(source) => DownError::Escaped { file, source },
        FileFailure::OutcomeUnknown(source) => DownError::OutcomeUnknown { file, source },
        FileFailure::Unanswered(source) => DownError::Unanswered {
            file: Some(file),
            source,
        },
        FileFailure::Outside { reason, source } => DownError::OutsideTransaction {
            file,
            reason,
            source,
        },
        FileFailure::Refused(rows) => DownError::RowCount { file, rows },
    }
}
