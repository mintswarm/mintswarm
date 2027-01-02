//! The descent gate: the fail-closed check that refuses a binary whose build commit it cannot
//! show descends, on the plane source repository, from the `floor_commit` of every code floor
//! row of the migration ledger.
//!
//! The gate is on for [`CodeFloors`] built [`with_gate`](CodeFloors::with_gate). It reads the
//! ledger's code floor rows, the rows with `floor_change` set, and with none it passes without a
//! build commit and without a read. With any, it refuses a binary without a build commit and a
//! row recorded on another repository than the configured one. It then re-resolves each row whose
//! `floor_commit` is empty through the change's merge commit, writes the commit back to the row
//! under the migration lock, and refuses a row that still does not resolve. Last, it asks whether
//! the build commit descends from each distinct `floor_commit`, and refuses on "does not descend"
//! and on a failed read. Each check stops at its first refusal, so it spends no read after one.
//!
//! Every answer is kept in the floors' memo, so one start asks each change and each commit once,
//! whatever number of checks it runs.
//!
//! [`apply`](super::apply) runs the gate under the migration lock, over the rows it has just read
//! there and before any file runs, so no row another run applies can slip in between the check
//! and the files. [`descend`] runs it on a connection of its own, for `serve`'s check before it
//! uses the database and its check after applying.
//!
//! Lock order: `apply` holds the migration lock and then takes the memo; [`descend`] never holds
//! the memo while it waits for the migration lock, so the two never wait on each other.

use std::fmt;

use mintswarm_config::SOURCE_TOKEN_ENV;
use mintswarm_domain::hosting::{Ancestry, MergeCommit, MergeReads, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};
use tokio_postgres::Config;

use super::apply::{self, ApplyError};
use super::floors::{CodeFloors, Memo, UnresolvedReason};
use super::ledger::{self, LedgerRow};
use crate::limited::{AnswerLimit, LimitedClient, StatementError, answer_limit};
use crate::queue::LOCK_WAIT_DEFAULT;

#[cfg(test)]
mod gate_test;

/// Why the descent gate refused a code floor row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescentReason {
    /// The binary has no build commit, so no descent can be shown.
    NoBuildCommit,
    /// The row was recorded on another repository than the configured source repository.
    OtherRepository,
    /// The row's `floor_commit` is empty, and its change still does not resolve to a merge
    /// commit.
    Unresolved(UnresolvedReason),
    /// The build commit does not descend from the row's commit.
    DoesNotDescend,
    /// The ancestry read failed.
    Ancestry(RepoReadError),
}

impl DescentReason {
    /// Whether the read behind the refusal hit the source repository's rate limit.
    fn is_rate_limited(&self) -> bool {
        match self {
            Self::Unresolved(UnresolvedReason::Read(error)) | Self::Ancestry(error) => {
                error.is_rate_limited()
            }
            _ => false,
        }
    }
}

/// A code floor row the descent gate refused, with the build commit and the source repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DescentRefusal {
    /// The row's schema.
    pub schema: String,
    /// The row's version.
    pub version: String,
    /// The row's `floor_change`.
    pub change: i64,
    /// The row's `floor_commit`, or the commit its change resolved to; `None` when it has none.
    pub commit: Option<String>,
    /// The row's `floor_source`, `owner/name`.
    pub source: String,
    /// The binary's build commit, `None` when it has none.
    pub build: Option<RevId>,
    /// The configured source repository, `owner/name`, the gate reads.
    pub repository: String,
    /// Why the row was refused.
    pub reason: DescentReason,
}

impl fmt::Display for DescentRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let commit = self.commit.as_deref().unwrap_or("no commit yet");
        write!(
            f,
            "the code floor of {} {} (change #{} on {}, commit {commit}) ",
            self.schema, self.version, self.change, self.source
        )?;
        match &self.reason {
            DescentReason::NoBuildCommit => {
                f.write_str("cannot be checked, because this binary has no build commit")?;
            }
            DescentReason::OtherRepository => write!(
                f,
                "was recorded on {}, not on the configured source repository",
                self.source
            )?,
            DescentReason::Unresolved(reason) => {
                write!(f, "has no commit, and its change {reason}")?
            }
            DescentReason::DoesNotDescend => {
                f.write_str("is not an ancestor of this binary's build commit")?;
            }
            DescentReason::Ancestry(error) => {
                write!(f, "could not be checked, the ancestry read failed: {error}")?;
            }
        }
        match &self.build {
            Some(build) => write!(f, "; the build commit is {}", build.0)?,
            // The reason already says that there is none.
            None if self.reason == DescentReason::NoBuildCommit => {}
            None => f.write_str("; no build commit")?,
        }
        write!(
            f,
            ", on the source repository {}; the way out is a binary whose build commit descends \
             from the code floor's commit, or restored access to {}",
            self.repository, self.repository
        )?;
        if self.reason == DescentReason::OtherRepository {
            write!(f, ", or source_repository.repo set to {}", self.source)?;
        }
        if self.reason.is_rate_limited() {
            write!(
                f,
                "; the source repository's rate limit was hit; set {SOURCE_TOKEN_ENV} or \
                 source_repository.token to lift it"
            )?;
        }
        Ok(())
    }
}

/// A code floor row with its commit, as the ancestry check reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FloorRow {
    pub(crate) schema: String,
    pub(crate) version: String,
    pub(crate) change: i64,
    pub(crate) commit: String,
    pub(crate) source: String,
}

/// The code floor rows with their commits, and the rows whose commit was re-resolved, to write
/// back.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub(crate) rows: Vec<FloorRow>,
    pub(crate) writes: Vec<FloorRow>,
}

/// The refusal of `row` for `reason`.
fn refusal<M: MergeReads>(
    floors: &CodeFloors<M>,
    row: &LedgerRow,
    change: i64,
    commit: Option<String>,
    reason: DescentReason,
) -> Box<DescentRefusal> {
    Box::new(DescentRefusal {
        schema: row.schema.clone(),
        version: row.version.clone(),
        change,
        commit,
        source: row.floor_source.clone().unwrap_or_default(),
        build: floors.build().cloned(),
        repository: floors.repository().to_owned(),
        reason,
    })
}

/// Gives the code floor rows of `rows` with their commits, re-resolving each empty
/// `floor_commit` through the change's merge commit, asked once per change through `memo`. With
/// no code floor row it gives nothing and reads nothing. It refuses the first row it cannot pass:
/// any row when the binary has no build commit, a row recorded on another repository, and a row
/// whose change does not resolve.
pub(crate) async fn resolve_rows<M: MergeReads>(
    floors: &CodeFloors<M>,
    memo: &mut Memo,
    rows: &[LedgerRow],
) -> Result<Resolved, Box<DescentRefusal>> {
    let mut resolved = Resolved::default();
    for row in rows {
        let Some(change) = row.floor_change else {
            continue;
        };
        if floors.build().is_none() {
            return Err(refusal(
                floors,
                row,
                change,
                row.floor_commit.clone(),
                DescentReason::NoBuildCommit,
            ));
        }
        if row.floor_source.as_deref() != Some(floors.repository()) {
            return Err(refusal(
                floors,
                row,
                change,
                row.floor_commit.clone(),
                DescentReason::OtherRepository,
            ));
        }
        let floor = |commit: String| FloorRow {
            schema: row.schema.clone(),
            version: row.version.clone(),
            change,
            commit,
            source: floors.repository().to_owned(),
        };
        if let Some(commit) = &row.floor_commit {
            resolved.rows.push(floor(commit.clone()));
            continue;
        }
        let read = match memo.merges.get(&change) {
            Some(read) => read.clone(),
            None => {
                let read = floors
                    .reads()
                    .merge_commit(PrNumber(change.unsigned_abs()))
                    .await;
                memo.merges.insert(change, read.clone());
                read
            }
        };
        let reason = match read {
            Ok(MergeCommit::Merged(commit)) => {
                resolved.rows.push(floor(commit.0.clone()));
                resolved.writes.push(floor(commit.0));
                continue;
            }
            Ok(MergeCommit::NotMerged) => UnresolvedReason::NotMerged,
            Err(error) => UnresolvedReason::Read(error),
        };
        return Err(refusal(
            floors,
            row,
            change,
            None,
            DescentReason::Unresolved(reason),
        ));
    }
    Ok(resolved)
}

/// Checks that the build commit descends from the commit of each of `rows`, asked once per
/// distinct commit through `memo`, and refuses the first row it does not, or whose read fails.
pub(crate) async fn check_ancestry<M: MergeReads>(
    floors: &CodeFloors<M>,
    memo: &mut Memo,
    rows: &[FloorRow],
) -> Result<(), Box<DescentRefusal>> {
    let Some(build) = floors.build() else {
        return Ok(());
    };
    for row in rows {
        let read = match memo.ancestry.get(&row.commit) {
            Some(read) => read.clone(),
            None => {
                let read = floors
                    .reads()
                    .ancestry(build, &RevId(row.commit.clone()))
                    .await;
                memo.ancestry.insert(row.commit.clone(), read.clone());
                read
            }
        };
        let reason = match read {
            Ok(Ancestry::Descends) => continue,
            Ok(Ancestry::DoesNotDescend) => DescentReason::DoesNotDescend,
            Err(error) => DescentReason::Ancestry(error),
        };
        return Err(Box::new(DescentRefusal {
            schema: row.schema.clone(),
            version: row.version.clone(),
            change: row.change,
            commit: Some(row.commit.clone()),
            source: row.source.clone(),
            build: Some(build.clone()),
            repository: floors.repository().to_owned(),
            reason,
        }));
    }
    Ok(())
}

/// The error of a ledger statement the gate sent.
fn ledger_error(error: StatementError) -> ApplyError {
    match error {
        StatementError::Postgres(source) => ApplyError::Ledger { source },
        StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
    }
}

/// Writes each re-resolved commit back to its row, on a client that holds the migration lock.
async fn write_back(client: &LimitedClient, writes: &[FloorRow]) -> Result<(), ApplyError> {
    for write in writes {
        client
            .execute(
                &ledger::update_floor_statement(),
                &[&write.schema, &write.version, &write.commit, &write.change],
            )
            .await
            .map_err(ledger_error)?;
    }
    Ok(())
}

/// The gate over `rows`, the ledger as `client` read it under the migration lock, which it
/// still holds: the rows are resolved, the re-resolved commits written back on `client`, and
/// the ancestry checked, with the memo held throughout. Passes at once when the gate is off.
pub(super) async fn gate_locked<M: MergeReads>(
    client: &LimitedClient,
    floors: &CodeFloors<M>,
    rows: &[LedgerRow],
) -> Result<(), ApplyError> {
    if !floors.gated() {
        return Ok(());
    }
    let mut memo = floors.memo.lock().await;
    let resolved = resolve_rows(floors, &mut memo, rows)
        .await
        .map_err(ApplyError::Descent)?;
    write_back(client, &resolved.writes).await?;
    check_ancestry(floors, &mut memo, &resolved.rows)
        .await
        .map_err(ApplyError::Descent)
}

/// Runs the descent gate of `floors` on the database of `config`, on a connection of its own,
/// and passes at once when the gate is off.
///
/// It reads the migration ledger in one snapshot, a missing ledger giving no rows, and resolves
/// the code floor rows. When a row's commit was re-resolved, it takes the migration lock, writes
/// the commit back, and releases the lock. It then checks the ancestry. Every read of the source
/// repository goes through the floors' memo, which it never holds while it waits for the
/// migration lock. The connect and every statement wait for their answer no longer than 30 s.
///
/// A connect, lock or ledger failure, or a missing answer, is [`ApplyError::Connect`],
/// [`ApplyError::Lock`], [`ApplyError::Ledger`] or [`ApplyError::Unanswered`], and a refusal is
/// [`ApplyError::Descent`].
pub async fn descend<M: MergeReads>(
    config: &Config,
    floors: &CodeFloors<M>,
) -> Result<(), ApplyError> {
    if !floors.gated() {
        return Ok(());
    }
    let limit = AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT));
    let client = LimitedClient::connect(config, limit.duration(), limit)
        .await
        .map_err(|error| match error {
            StatementError::Postgres(source) => ApplyError::Connect { source },
            StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
        })?;
    let result = descend_on(&client, floors).await;
    client.finish().await;
    result
}

/// [`descend`] on its connection.
async fn descend_on<M: MergeReads>(
    client: &LimitedClient,
    floors: &CodeFloors<M>,
) -> Result<(), ApplyError> {
    let rows = ledger::read(client).await.map_err(ledger_error)?;
    let resolved = {
        let mut memo = floors.memo.lock().await;
        resolve_rows(floors, &mut memo, &rows)
            .await
            .map_err(ApplyError::Descent)?
    };
    if !resolved.writes.is_empty() {
        apply::lock(client).await.map_err(|error| match error {
            StatementError::Postgres(source) => ApplyError::Lock { source },
            StatementError::Unanswered(source) => ApplyError::Unanswered { file: None, source },
        })?;
        let written = write_back(client, &resolved.writes).await;
        // A lost client sends nothing more; its session, and the lock with it, ends with it.
        if !client.is_lost() && apply::release(client).await.is_err() {
            tracing::warn!(
                "after the descent gate's write-back the migration lock could not be released; \
                 it goes with the session, which ends now"
            );
        }
        written?;
    }
    let mut memo = floors.memo.lock().await;
    check_ancestry(floors, &mut memo, &resolved.rows)
        .await
        .map_err(ApplyError::Descent)
}
