//! The reads of the engine's state in a caller's [`LockedTx`], beside the writes' `_in` forms: the
//! owner row, a run, its frames, their counters, its revisions, its results, the latest reader of
//! a revision and its work item's resources, each by the statement of the public read of the same
//! name, and the two the engine's writer adds, a work item's active run with its fence and the
//! resources that interaction jobs own. Each sees what the transaction wrote.

use mintswarm_domain::ids::{IssueNumber, JobId, LeaseEpoch, ProjectId};

use super::{
    Counter, FrameId, FrameRow, KeyColumns, OwnerKey, OwnerRow, PgRuns, PgRunsError, ResourceRow,
    ResultRow, RevisionRow, RunFence, RunId, RunRow, bigint, counter_row, frame_row, get, job_key,
    owner_row, resource_row, result_row, revision_row, run_row, sql, subject_kind,
    unsigned,
};
use crate::queue::LockedTx;

impl PgRuns {
    /// [`PgRuns::owner`] in the caller's `tx`.
    pub(crate) async fn owner_in(
        tx: &LockedTx,
        key: &OwnerKey,
    ) -> Result<Option<OwnerRow>, PgRunsError> {
        let key = KeyColumns::owner(key)?;
        let row = tx.query_opt(sql::OWNER, &key.params()).await?;
        row.as_ref().map(owner_row).transpose()
    }

    /// [`PgRuns::run`] in the caller's `tx`.
    pub(crate) async fn run_in(tx: &LockedTx, run: RunId) -> Result<Option<RunRow>, PgRunsError> {
        let row = tx.query_opt(sql::RUN, &[&run.0]).await?;
        row.as_ref().map(run_row).transpose()
    }

    /// [`PgRuns::frames`] in the caller's `tx`.
    pub(crate) async fn frames_in(tx: &LockedTx, run: RunId) -> Result<Vec<FrameRow>, PgRunsError> {
        let rows = tx.query(sql::FRAMES, &[&run.0]).await?;
        rows.iter().map(frame_row).collect()
    }

    /// [`PgRuns::counters`] in the caller's `tx`.
    pub(crate) async fn counters_in(
        tx: &LockedTx,
        frame: FrameId,
    ) -> Result<Vec<Counter>, PgRunsError> {
        let rows = tx.query(sql::COUNTERS, &[&frame.0]).await?;
        rows.iter().map(counter_row).collect()
    }

    /// [`PgRuns::revisions`] in the caller's `tx`.
    pub(crate) async fn revisions_in(
        tx: &LockedTx,
        run: RunId,
    ) -> Result<Vec<RevisionRow>, PgRunsError> {
        let rows = tx.query(sql::REVISIONS, &[&run.0]).await?;
        rows.iter().map(revision_row).collect()
    }

    /// [`PgRuns::results`] in the caller's `tx`.
    pub(crate) async fn results_in(
        tx: &LockedTx,
        run: RunId,
    ) -> Result<Vec<ResultRow>, PgRunsError> {
        let rows = tx.query(sql::RESULTS, &[&run.0]).await?;
        rows.iter().map(result_row).collect()
    }

    /// [`PgRuns::latest_reader`] in the caller's `tx`.
    pub(crate) async fn latest_reader_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        sha256: &str,
    ) -> Result<Option<ResultRow>, PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        let row = tx
            .query_opt(sql::LATEST_READER, &[&project.0, &number, &sha256])
            .await?;
        row.as_ref().map(result_row).transpose()
    }

    /// [`PgRuns::resources`] in the caller's `tx`.
    pub(crate) async fn resources_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
    ) -> Result<Vec<ResourceRow>, PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        let rows = tx.query(sql::RESOURCES, &[&project.0, &number]).await?;
        rows.iter()
            .map(|row| resource_row(row, project, issue))
            .collect()
    }

    /// The active run of the work item of `project` and `issue`, with its fence: the key and
    /// epoch of the owner row that names it; `None` when the item has no active run.
    pub(crate) async fn active_run_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
    ) -> Result<Option<(RunRow, RunFence)>, PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        let Some(row) = tx
            .query_opt(sql::ACTIVE_RUN, &[&project.0, &number])
            .await?
        else {
            return Ok(None);
        };
        let run = run_row(&row)?;
        let kind: String = get(&row, 16)?;
        let subject: i64 = get(&row, 17)?;
        let epoch: i64 = get(&row, 19)?;
        let fence = RunFence {
            owner: OwnerKey {
                project: project.clone(),
                kind: subject_kind(&kind)?,
                number: unsigned(subject, "subject number")?,
                group: get(&row, 18)?,
            },
            run: run.id,
            epoch: LeaseEpoch(unsigned(epoch, "lease epoch")?),
        };
        Ok(Some((run, fence)))
    }

    /// The resources of the work item of `project` and `issue` whose owner is one of the
    /// interaction jobs `jobs`, by id.
    pub(crate) async fn dangling_owners_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        jobs: &[JobId],
    ) -> Result<Vec<ResourceRow>, PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        let keys = jobs
            .iter()
            .map(|job| job_key(job, "interaction job"))
            .collect::<Result<Vec<_>, _>>()?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let rows = tx
            .query(sql::DANGLING_OWNERS, &[&project.0, &number, &keys])
            .await?;
        rows.iter()
            .map(|row| resource_row(row, project, issue))
            .collect()
    }
}
