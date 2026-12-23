//! The loader: a run's state as the engine reads it, read in the writer's locked transaction.
//!
//! [`load_in`] reads the run, its frames with their counters, its revisions, its results and its
//! closing value, the work item's resources and its live jobs with their edges, every open
//! interaction included, and, for a run that a rematch started, the run it ended
//! ([`load_previous_in`]). It seeds the revision ids, by run and key, of the run, of every run of
//! its lineage and of its opening run, so that a result's revisions read back whichever run they
//! are of.

use std::collections::HashMap;

use mintswarm_domain::engine::{PreviousRun, RevisionRef, RunState};
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::Job;
use mintswarm_proto::job::v1::InteractionKind;
use serde_json::Value;

use super::WriterError;
use super::convert::{
    RevisionIds, closing_of, frame_of, live_job, resource_of, result_of, revision_of, run_id,
};
use crate::queue::{ItemJobs, LockedTx, PgJobQueue};
use crate::runs::{self, PgRuns, RunRow};

/// A run's state as the engine reads it, with what the writer reads beside it.
#[derive(Debug, Clone)]
pub(crate) struct Loaded {
    /// The state.
    pub(crate) state: RunState,
    /// The run a recovery run originates from, which `origin_run` reads.
    pub(crate) opening: Option<PreviousRun>,
    /// The revision ids the write knows.
    pub(crate) ids: RevisionIds,
    /// The work item's live jobs, by id, as stored.
    pub(crate) jobs: HashMap<JobId, Job>,
    /// The work item's live jobs and edges, as read.
    pub(crate) item: ItemJobs,
}

/// Loads the state of the run `run` of the work item of `project` and `issue`, whose live jobs
/// are `item`.
pub(crate) async fn load_in(
    tx: &LockedTx,
    run: &RunRow,
    item: ItemJobs,
    project: &ProjectId,
    issue: &IssueNumber,
) -> Result<Loaded, WriterError> {
    let id = run_id(run.id);
    let mut ids = RevisionIds::default();
    for earlier in run.run.lineage.iter().chain(run.run.origin.iter()) {
        seed_in(tx, *earlier, &mut ids).await?;
    }
    let (frames, revisions) = frames_and_revisions_in(tx, run.id, &mut ids).await?;
    let results = PgRuns::results_in(tx, run.id)
        .await?
        .iter()
        .map(|row| result_of(row, &id, &ids))
        .collect::<Result<Vec<_>, _>>()?;
    let resources = PgRuns::resources_in(tx, project, issue)
        .await?
        .iter()
        .map(resource_of)
        .collect();
    let closing = run
        .closing
        .as_ref()
        .filter(|value| !value.is_null())
        .map(closing_of)
        .transpose()?;
    let interactions: Vec<JobId> = item
        .jobs
        .iter()
        .filter(|job| matches!(job.kind, Kind::Interaction(_)))
        .map(|job| job.id.clone())
        .collect();
    let runs = PgJobQueue::interaction_runs_in(tx, &interactions).await?;
    let mut jobs = Vec::new();
    for job in &item.jobs {
        let subject = match job.kind {
            Kind::Interaction(InteractionKind::Escalation) => {
                PgJobQueue::escalation_subject_in(tx, &job.id).await?
            }
            _ => None,
        };
        jobs.push(live_job(
            job,
            &id,
            runs.get(&job.id),
            &item.edges,
            subject.as_ref(),
        )?);
    }
    let previous = match run.run.lineage.last() {
        Some(rematched) => Some(load_previous_in(tx, *rematched, &mut ids).await?),
        None => None,
    };
    let opening = match run.run.origin {
        Some(origin) => Some(load_previous_in(tx, origin, &mut ids).await?),
        None => None,
    };
    let state = RunState {
        run: id,
        closing,
        frames,
        revisions,
        resources,
        results,
        jobs,
        previous,
    };
    Ok(Loaded {
        state,
        opening,
        ids,
        jobs: item
            .jobs
            .iter()
            .map(|job| (job.id.clone(), job.clone()))
            .collect(),
        item,
    })
}

/// The frames of `run` with their counters, and its revisions, whose ids go into `ids`.
async fn frames_and_revisions_in(
    tx: &LockedTx,
    run: runs::RunId,
    ids: &mut RevisionIds,
) -> Result<
    (
        Vec<mintswarm_domain::engine::Frame>,
        Vec<mintswarm_domain::engine::Revision>,
    ),
    WriterError,
> {
    let mut frames = Vec::new();
    for row in PgRuns::frames_in(tx, run).await? {
        let counters = PgRuns::counters_in(tx, row.id).await?;
        frames.push(frame_of(&row, &counters)?);
    }
    let revisions = seed_in(tx, run, ids).await?;
    Ok((frames, revisions))
}

/// Puts the ids of the revisions of `run` into `ids`, and gives them.
async fn seed_in(
    tx: &LockedTx,
    run: runs::RunId,
    ids: &mut RevisionIds,
) -> Result<Vec<mintswarm_domain::engine::Revision>, WriterError> {
    let mut revisions = Vec::new();
    for row in PgRuns::revisions_in(tx, run).await? {
        let revision = revision_of(&row)?;
        ids.insert(
            RevisionRef {
                run: run_id(run),
                key: revision.key.clone(),
            },
            row.id,
        );
        revisions.push(revision);
    }
    Ok(revisions)
}

/// What `previous_run` reads of the run `rematched` that a rematch ended: its frames, revisions
/// and results. Its revisions' ids go into `ids`, beside those the caller has, so that a result
/// of a later run reads them back by run and key. The entry's writer reads it for the first call
/// of a run that a rematch started.
pub(crate) async fn load_previous_in(
    tx: &LockedTx,
    rematched: runs::RunId,
    ids: &mut RevisionIds,
) -> Result<PreviousRun, WriterError> {
    let id = run_id(rematched);
    let (frames, revisions) = frames_and_revisions_in(tx, rematched, ids).await?;
    let results = PgRuns::results_in(tx, rematched)
        .await?
        .iter()
        .map(|row| result_of(row, &id, ids))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PreviousRun {
        run: id,
        frames,
        revisions,
        results,
    })
}

/// The payload of the live job `job`, as stored.
pub(crate) fn payload<'l>(loaded: &'l Loaded, job: &JobId) -> Option<&'l Value> {
    loaded.jobs.get(job).map(|job| &job.payload)
}
