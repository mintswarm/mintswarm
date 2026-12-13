//! The `priority_read` handler: reads the priority of a project's open work-item jobs at their
//! read points and resolves each job's effective level (#323, design §5, §6.4 and §6.5 of #298).
//!
//! A `priority_read` job is a per-project service job, keyed `priority_read:<project>`
//! ([`priority_read_key`]), planned by [`plan_priority_read`] when the project loads and
//! repeating [`PRIORITY_READ_INTERVAL`] after each run. Every `reconcile` of a row in the
//! project's repository coalesces it with the mark `issue:<n>` ([`issue_mark`]), so an issue
//! change is read at once. Its payload carries `config_sha256`, the sha256 of the mapping the
//! last run resolved, and the marks.
//!
//! A pass ([`PriorityReads::pass`]):
//!
//! 1. **Snapshot, without a lock.** The project's open work-item jobs and its edges in the
//!    project's repository. A project with none ends here.
//! 2. **Resolve once.** The `priority` role at the work branch's head, one
//!    [`Resolved`](crate::field_maps::Resolved) for every read of the pass. With no role, or
//!    `source: off`, every job becomes `medium` with source `off`, and nothing is read or
//!    reported.
//! 3. **Read, outside the lock.** The due issues: those with a job never read or read more
//!    than [`PRIORITY_READ_DUE`] ago, those marked, and, when the mapping changed
//!    ([`Previous::changed`]), those [`due_on_change`] names. Each issue is read once, through
//!    the tracker's ETag-conditional client, with the database clock taken just before its
//!    request; an unset issue whose parent chain in the project's repository has no stored
//!    level also has those parents read. A mapping that does not resolve reads nothing: its
//!    readings are `Unresolved`, at the clock taken before the resolve.
//! 4. **Recompute and write, under the lock.** [`PgPriority::apply`]: the stored values are
//!    re-resolved when the mapping changed, each reading applies only when newer than the job's
//!    stored read, the effective levels rise to their fixpoint, and the changed jobs are written
//!    with one `priority_changed` event each.
//!
//! [`PriorityReads::read_item`] is the same pass restricted to one issue, with no change check:
//! the call for admission at ingest and immediately before phase-2 admission.
//!
//! The run completes to repeat after [`PRIORITY_READ_INTERVAL`], carrying the pass's sha256, or
//! the previous one when the mapping did not resolve, and dropping the marks it read. A job of a
//! project it does not serve, or a store error, fails the attempt; an exhausted job is re-opened
//! [`PENDING_RETRY`] later.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, TrackerKey};
use mintswarm_domain::priority::Priority;
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::role::PriorityRole;
use mintswarm_domain::tracker::Fields;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Carry, Coalesced, Job, JobQueue, JobScope, NewJob, NewJobScope, ServiceScope,
    Successors,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use serde_json::{Map, Value, json};

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::blob::BlobStore;
use crate::field_maps::{
    FieldMapsContext, FieldReading, ObservingJob, OperatorWarnings, PgFieldMaps,
    read_resolved_observed, resolve,
};
use crate::pins::{PgPins, PinHost};
use crate::priority::{
    Applied, ItemReading, ParentReading, Pass, PgPriority, PgPriorityError, Previous, Reading,
    Snapshot, due_on_change,
};
use crate::queue::{LockedTx, PgJobQueue, PgJobQueueError};
use crate::state_sync::Served;
use crate::state_sync::queue::PENDING_RETRY;

/// How long after a run its project's `priority_read` runs again.
///
/// With [`PRIORITY_READ_DUE`], the longest gap between two reads of one open job is
/// `PRIORITY_READ_DUE + d(j) + PRIORITY_READ_INTERVAL + L + d(j+1)`: the due window, the
/// duration of the last run that may skip the job, this interval, the queue's take latency and
/// the duration of the run that reads it. It stays under 10 minutes while
/// `d(j) + d(j+1) + L` stays under 4 minutes.
pub const PRIORITY_READ_INTERVAL: Duration = Duration::from_secs(4 * 60);

/// How long after its last read an open job is due for another.
///
/// With [`PRIORITY_READ_INTERVAL`], the longest gap between two reads of one open job is
/// `PRIORITY_READ_DUE + d(j) + PRIORITY_READ_INTERVAL + L + d(j+1)`, which stays under 10
/// minutes while `d(j) + d(j+1) + L` stays under 4 minutes.
pub const PRIORITY_READ_DUE: Duration = Duration::from_secs(2 * 60);

/// The payload key of the sha256 of the mapping the last run resolved.
pub const CONFIG_SHA256: &str = "config_sha256";

/// The coalesce key of `project`'s one `priority_read` job: `priority_read:<project>`.
pub fn priority_read_key(project: &ProjectId) -> String {
    format!("priority_read:{}", project.0)
}

/// The payload key that marks `issue` for the next run: `issue:<n>`.
pub fn issue_mark(issue: &IssueNumber) -> String {
    format!("issue:{}", issue.0)
}

/// The issues a payload marks.
pub fn marked_issues(payload: &Value) -> BTreeSet<IssueNumber> {
    payload
        .as_object()
        .into_iter()
        .flat_map(|payload| payload.keys())
        .filter_map(|key| key.strip_prefix("issue:")?.parse().ok().map(IssueNumber))
        .collect()
}

/// The [`Previous`] a payload carries: its `config_sha256`, if any.
pub fn carried(payload: &Value) -> Previous {
    Previous::Carried(
        payload
            .get(CONFIG_SHA256)
            .and_then(Value::as_str)
            .map(str::to_owned),
    )
}

/// `project`'s `priority_read` job, ready at once, with `payload`.
pub fn priority_read_job(project: &ProjectId, payload: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: project.clone(),
            issue: None,
        }),
        kind: Kind::Job(JobKind::PriorityRead),
        executor: Executor::Plane,
        requirements: Value::Object(Map::new()),
        payload,
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(priority_read_key(project)),
    }
}

/// Coalesces `project`'s `priority_read` job, ready at once: when the project loads. A run
/// already in progress runs once more after it.
pub async fn plan_priority_read(
    queue: &PgJobQueue,
    project: &ProjectId,
) -> Result<Coalesced, PgJobQueueError> {
    queue
        .coalesce(priority_read_job(project, Value::Object(Map::new())))
        .await
}

/// Marks `issue` on `project`'s `priority_read` in the caller's locked transaction `tx`, as
/// [`PgPriority::mark_in`] does: no write when a waiting job already holds the mark. Gives
/// whether it wrote.
pub(crate) async fn mark_issue_in(
    tx: &LockedTx,
    project: &ProjectId,
    issue: &IssueNumber,
) -> Result<bool, PgJobQueueError> {
    PgPriority::mark_in(
        tx,
        priority_read_job(project, Value::Object(Map::new())),
        &issue_mark(issue),
    )
    .await
}

/// What a pass reads of one project: its record, the tracker whose field it reads, its
/// repository, and the tracker's field client.
pub struct PriorityProject<F> {
    /// The project's record.
    pub record: ProjectRecord,
    /// The tracker whose `priority` role is read, by its key in the record.
    pub tracker: TrackerKey,
    /// The repository whose issues the project tracks, `owner/name`, in any case.
    pub repository: String,
    /// The tracker's field reads, shared across runs so their ETag cache outlives each.
    pub fields: Arc<F>,
}

/// What one pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassOutcome {
    /// The sha256 to carry to the next run: the pass's mapping, `None` with no role, or the
    /// previous one when the mapping did not resolve.
    pub sha256: Option<String>,
    /// How many issues the pass read, parents included.
    pub read: usize,
    /// What the locked recompute wrote.
    pub applied: Applied,
}

/// The priority reads of the plane: the store, the field maps and what resolving a role reads
/// through.
pub struct PriorityReads<H, B, W> {
    store: PgPriority,
    maps: PgFieldMaps,
    pins: PgPins,
    host: Arc<H>,
    blobs: Arc<B>,
    warnings: Arc<W>,
}

impl<H, B, W> Clone for PriorityReads<H, B, W> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            maps: self.maps.clone(),
            pins: self.pins.clone(),
            host: Arc::clone(&self.host),
            blobs: Arc::clone(&self.blobs),
            warnings: Arc::clone(&self.warnings),
        }
    }
}

impl<H, B, W> std::fmt::Debug for PriorityReads<H, B, W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PriorityReads")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl<H: PinHost, B: BlobStore, W: OperatorWarnings> PriorityReads<H, B, W> {
    /// The reads that write `store`, record each read in `maps`, resolve the role through
    /// `pins`, `host` and `blobs`, and warn of new findings through `warnings`.
    pub fn new(
        store: PgPriority,
        maps: PgFieldMaps,
        pins: PgPins,
        host: Arc<H>,
        blobs: Arc<B>,
        warnings: Arc<W>,
    ) -> Self {
        Self {
            store,
            maps,
            pins,
            host,
            blobs,
            warnings,
        }
    }

    /// Reads `issue` of `project` now and recomputes the project's levels: the pass restricted
    /// to that one read, with no change check ([`Previous::Skip`]). The call for admission at
    /// ingest and immediately before phase-2 admission. An issue with no open job reads nothing.
    pub async fn read_item<F: Fields>(
        &self,
        project: &PriorityProject<F>,
        issue: &IssueNumber,
    ) -> Result<Applied, PgPriorityError> {
        Ok(self
            .pass(project, &Previous::Skip, &BTreeSet::new(), Some(issue))
            .await?
            .applied)
    }

    /// One pass over `project`, see the module documentation: `previous` decides whether the
    /// mapping changed, `marks` are issues to read whatever their last read, and `only`, when
    /// set, restricts the reads to one issue, read whatever its last read.
    pub async fn pass<F: Fields>(
        &self,
        project: &PriorityProject<F>,
        previous: &Previous,
        marks: &BTreeSet<IssueNumber>,
        only: Option<&IssueNumber>,
    ) -> Result<PassOutcome, PgPriorityError> {
        let id = project.record.id();
        let snapshot = self
            .store
            .snapshot(id, &project.repository, PRIORITY_READ_DUE)
            .await?;
        let kept = match previous {
            Previous::Skip => None,
            Previous::Carried(sha256) => sha256.clone(),
        };
        let Some(first) = snapshot
            .jobs
            .iter()
            .find(|job| only.is_none_or(|only| job.issue == *only))
        else {
            return Ok(PassOutcome {
                sha256: kept,
                ..PassOutcome::default()
            });
        };
        let item = first.item.clone();
        let resolve_at = self.store.clock().await?;
        let context = FieldMapsContext {
            maps: &self.maps,
            pins: &self.pins,
            host: &*self.host,
            blobs: &*self.blobs,
            warnings: &*self.warnings,
            record: &project.record,
            tracker: &project.tracker,
        };
        let resolved = resolve::<PriorityRole, H, B>(
            &self.maps,
            &self.pins,
            &*self.host,
            &*self.blobs,
            &project.record,
            &project.tracker,
            &item,
        )
        .await;
        let mut readings = BTreeMap::new();
        let mut parents = BTreeMap::new();
        let mut read = 0;
        let (map, reresolve, sha256) = match resolved {
            Ok(None) => {
                for issue in issues(&snapshot, only) {
                    readings.insert(
                        issue,
                        Reading {
                            at: resolve_at,
                            reading: ItemReading::Off,
                        },
                    );
                }
                (None, false, None)
            }
            Ok(Some(resolved)) => {
                let changed = previous.changed(&resolved.sha256);
                for issue in due(&snapshot, marks, changed, only) {
                    let Some(job) = snapshot.jobs.iter().find(|job| job.issue == issue) else {
                        continue;
                    };
                    let observing = ObservingJob {
                        id: JobId(job.job.to_string()),
                        project: id.clone(),
                        issue: issue.clone(),
                    };
                    let at = self.store.clock().await?;
                    let (reading, answer) = read_resolved_observed(
                        &context,
                        &resolved,
                        &*project.fields,
                        &observing,
                        issue.clone(),
                        job.own,
                    )
                    .await;
                    read += 1;
                    if reading == FieldReading::Unset {
                        read += self
                            .read_parents(
                                &context,
                                &resolved,
                                project,
                                &snapshot,
                                &observing,
                                &mut parents,
                            )
                            .await;
                    }
                    readings.insert(
                        issue,
                        Reading {
                            at,
                            reading: ItemReading::Field {
                                reading,
                                read: answer,
                            },
                        },
                    );
                }
                let pass = Pass {
                    map: Some(&resolved.map),
                    reresolve: changed,
                    readings: &readings,
                    parents: &parents,
                };
                let applied = self
                    .store
                    .apply(id, &project.repository, &pass)
                    .await?;
                return Ok(PassOutcome {
                    sha256: Some(resolved.sha256.clone()),
                    read,
                    applied,
                });
            }
            Err(error) => {
                tracing::warn!(target: "priority", project = %id.0, %error,
                    "the priority role's mapping cannot be resolved, so nothing is read and \
                     only jobs with no level take one");
                for issue in due(&snapshot, marks, false, only) {
                    let last_good = snapshot
                        .jobs
                        .iter()
                        .find(|job| job.issue == issue)
                        .and_then(|job| job.own);
                    readings.insert(
                        issue,
                        Reading {
                            at: resolve_at,
                            reading: ItemReading::Field {
                                reading: FieldReading::Unresolved { last_good },
                                read: None,
                            },
                        },
                    );
                }
                (None, false, kept)
            }
        };
        let pass = Pass {
            map,
            reresolve,
            readings: &readings,
            parents: &parents,
        };
        let applied = self.store.apply(id, &project.repository, &pass).await?;
        Ok(PassOutcome {
            sha256,
            read,
            applied,
        })
    }

    /// Reads the parents of `observing`'s issue that the parent rule needs: up the chain in the
    /// project's repository while a parent has no open job and reads unset. Gives how many it
    /// read.
    async fn read_parents<F: Fields>(
        &self,
        context: &FieldMapsContext<'_, H, B, W>,
        resolved: &crate::field_maps::Resolved<Priority>,
        project: &PriorityProject<F>,
        snapshot: &Snapshot,
        observing: &ObservingJob,
        parents: &mut BTreeMap<IssueNumber, ParentReading>,
    ) -> usize {
        let mut read = 0;
        let mut visited = BTreeSet::from([observing.issue.clone()]);
        let mut current = observing.issue.clone();
        while let Some(parent) = snapshot.links.parent.get(&current).cloned() {
            if !visited.insert(parent.clone())
                || snapshot.jobs.iter().any(|job| job.issue == parent)
            {
                break;
            }
            let reading = match parents.get(&parent) {
                Some(reading) => *reading,
                None => {
                    let (reading, _) = read_resolved_observed(
                        context,
                        resolved,
                        &*project.fields,
                        &ObservingJob {
                            issue: parent.clone(),
                            ..observing.clone()
                        },
                        parent.clone(),
                        None,
                    )
                    .await;
                    read += 1;
                    let reading = ParentReading::of(&reading);
                    parents.insert(parent.clone(), reading);
                    reading
                }
            };
            if reading != ParentReading::Unset {
                break;
            }
            current = parent;
        }
        read
    }
}

/// Every issue with an open job, or `only` when it has one.
fn issues(snapshot: &Snapshot, only: Option<&IssueNumber>) -> BTreeSet<IssueNumber> {
    snapshot
        .jobs
        .iter()
        .map(|job| job.issue.clone())
        .filter(|issue| only.is_none_or(|only| issue == only))
        .collect()
}

/// The issues a pass reads: `only` alone when set; otherwise the due ones, the marked ones
/// with an open job, and, when the mapping `changed`, those a stored value cannot re-resolve.
fn due(
    snapshot: &Snapshot,
    marks: &BTreeSet<IssueNumber>,
    changed: bool,
    only: Option<&IssueNumber>,
) -> BTreeSet<IssueNumber> {
    let open = issues(snapshot, only);
    if only.is_some() {
        return open;
    }
    let mut due: BTreeSet<IssueNumber> = snapshot.due.clone();
    due.extend(marks.iter().filter(|issue| open.contains(*issue)).cloned());
    if changed {
        due.extend(due_on_change(&snapshot.jobs, &snapshot.links));
    }
    due
}

/// Runs `priority_read` jobs for each project it serves.
pub struct PriorityReadHandler<H, B, W, F> {
    reads: PriorityReads<H, B, W>,
    projects: Served<PriorityProject<F>>,
}

impl<H, B, W, F> std::fmt::Debug for PriorityReadHandler<H, B, W, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PriorityReadHandler")
            .field("projects", &self.projects.projects())
            .finish_non_exhaustive()
    }
}

impl<H, B, W, F> PriorityReadHandler<H, B, W, F> {
    /// The handler of the projects `projects` holds when each job runs, reading through
    /// `reads`.
    pub fn shared(reads: PriorityReads<H, B, W>, projects: Served<PriorityProject<F>>) -> Self {
        Self { reads, projects }
    }
}

impl<H, B, W, F> PlaneJobHandler for PriorityReadHandler<H, B, W, F>
where
    H: PinHost + 'static,
    B: BlobStore + 'static,
    W: OperatorWarnings + 'static,
    F: Fields + 'static,
{
    /// Runs one pass with the payload's sha256 and marks, and completes to repeat after
    /// [`PRIORITY_READ_INTERVAL`], carrying the pass's sha256 and none of the marks it took.
    fn run(&self, job: Job) -> HandlerFuture {
        let reads = self.reads.clone();
        let project = match &job.scope {
            JobScope::Service(ServiceScope {
                project,
                issue: None,
            }) => self.projects.get(project),
            _ => None,
        };
        Box::pin(async move {
            let Some(project) = project else {
                return Err(AttemptFailure::failed());
            };
            let previous = carried(&job.payload);
            let marks = marked_issues(&job.payload);
            let outcome = reads
                .pass(&project, &previous, &marks, None)
                .await
                .map_err(|error| {
                    tracing::warn!(target: "priority", project = %project.record.id().0,
                        %error, "the priority read pass failed");
                    AttemptFailure::failed()
                })?;
            let base = outcome.sha256.as_ref().map_or_else(
                || Value::Object(Map::new()),
                |sha256| json!({ CONFIG_SHA256: sha256 }),
            );
            Ok(Done {
                usage: json!({
                    "read": outcome.read,
                    "written": outcome.applied.written,
                    "events": outcome.applied.events.len(),
                }),
                successors: Successors {
                    repeat_after: Some(PRIORITY_READ_INTERVAL),
                    carry: Some(Carry {
                        taken: job.payload,
                        base,
                    }),
                    ..Successors::default()
                },
            })
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}
