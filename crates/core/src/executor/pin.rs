//! The `pin` handler: pins a work item's commits and reads its definitions and settings at them,
//! the item's entry job ahead of `prepare` (design #892 §5.4).
//!
//! A run, for the job's work item:
//!
//! 1. **Pinned already.** When [`PgPins::get`] finds pins, the job completes at once: a retry
//!    after a crash between the write and the completion, and config pushed since, change
//!    nothing.
//! 2. **Project.** The item's project, and its record among those the handler was built with.
//!    With none, the run fails as `unknown_project`.
//! 3. **Pin, outside any lock.** [`pin_item`] reads every head and document through the host
//!    and puts the blobs.
//! 4. **Write, under the lock.** [`PgPins::insert`] writes the pins, bases and rows only when
//!    the item has none, in one locked transaction of the job queue. The job then completes
//!    with no successors, and its `pipeline` edge releases `prepare`.
//!
//! A failure appends a plane job-log event `pin_failed`, whose body is JSON with the class, the
//! location, the document and the path, and fails the attempt as retryable, never refused: a
//! transient failure waits the host's `retry_after`, a permanent one [`PENDING_RETRY`]. An
//! exhausted `pin` job is re-opened [`PENDING_RETRY`] later, so the item never escalates and
//! stays `queued` until it can be pinned.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::queue::RetryClass;
use mintswarm_proto::job::queue::{AttemptFailure, Job, JobScope};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::blob::BlobStore;
use crate::job_log::{NewEvent, PgJobLog, Source};
use crate::pins::{PgPins, PinError, PinHost, pin_item};
use crate::state_sync::queue::PENDING_RETRY;

/// The kind of the job-log event a failed run appends.
pub const PIN_FAILED: &str = "pin_failed";

/// The handler of `pin`.
pub struct PinHandler<H, B> {
    host: Arc<H>,
    pins: PgPins,
    blobs: Arc<B>,
    log: PgJobLog,
    projects: Arc<HashMap<ProjectId, ProjectRecord>>,
}

impl<H, B> Clone for PinHandler<H, B> {
    fn clone(&self) -> Self {
        Self {
            host: Arc::clone(&self.host),
            pins: self.pins.clone(),
            blobs: Arc::clone(&self.blobs),
            log: self.log.clone(),
            projects: Arc::clone(&self.projects),
        }
    }
}

impl<H, B> std::fmt::Debug for PinHandler<H, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinHandler")
            .field("pins", &self.pins)
            .field("projects", &self.projects.len())
            .finish_non_exhaustive()
    }
}

impl<H: PinHost + 'static, B: BlobStore + 'static> PinHandler<H, B> {
    /// The handler that reads through `host`, stores pins in `pins` and blobs in `blobs`, logs
    /// failures to `log`, and pins the items of `projects`.
    pub fn new(
        host: Arc<H>,
        pins: PgPins,
        blobs: Arc<B>,
        log: PgJobLog,
        projects: impl IntoIterator<Item = ProjectRecord>,
    ) -> Self {
        Self {
            host,
            pins,
            blobs,
            log,
            projects: Arc::new(
                projects
                    .into_iter()
                    .map(|record| (record.id().clone(), record))
                    .collect(),
            ),
        }
    }

    /// Runs the `pin` job `job`; see the module documentation.
    async fn pin(&self, job: &Job) -> Result<Done, AttemptFailure> {
        let JobScope::Item(item) = &job.scope else {
            return Err(AttemptFailure::failed());
        };
        if self
            .pins
            .get(item)
            .await
            .map_err(|_| AttemptFailure::failed())?
            .is_some()
        {
            return Ok(Done {
                usage: json!({ "written": false }),
                ..Done::default()
            });
        }
        let Some((project, issue)) = self
            .pins
            .project_of(item)
            .await
            .map_err(|_| AttemptFailure::failed())?
        else {
            // The item is gone, and the job with it.
            return Err(AttemptFailure::failed());
        };
        let pinned = match self.projects.get(&project) {
            None => Err(PinError::UnknownProject),
            Some(record) => pin_item(&*self.host, record, &*self.blobs).await,
        };
        match pinned {
            Ok(pins) => {
                let written = self
                    .pins
                    .insert(item, &pins)
                    .await
                    .map_err(|_| AttemptFailure::failed())?;
                Ok(Done {
                    usage: json!({ "written": written }),
                    ..Done::default()
                })
            }
            Err(error) => {
                self.log_failure(job, project, issue, &error).await;
                Err(failure(&error))
            }
        }
    }

    /// Appends the `pin_failed` event of `error`. A failed append loses the event but not the
    /// failure: it is reported as a `tracing` warning naming the job, the pin failure's class and
    /// the append's error, and the attempt fails all the same.
    async fn log_failure(
        &self,
        job: &Job,
        project: ProjectId,
        issue: IssueNumber,
        error: &PinError,
    ) {
        let Ok(job_id) = job.id.0.parse::<i64>() else {
            return;
        };
        let event = NewEvent {
            job_id: Some(job_id),
            project_id: Some(project),
            issue: Some(issue),
            attempt: job.lease.as_ref().map(|lease| lease.attempt.clone()),
            lease_epoch: Some(job.lease_epoch.clone()),
            source: Source::Plane { runner: None },
            at: None,
            kind: PIN_FAILED.to_owned(),
            body: failure_body(error).to_string().into_bytes(),
            runner_job: None,
        };
        if let Err(append) = self.log.append(event).await {
            tracing::warn!(target: "pin", job = %job.id.0, class = error.class(), error = %append,
                "the pin_failed event cannot be appended to the job log");
        }
    }
}

/// The body of a `pin_failed` event: the class, the location, the document and the path, each
/// null when the failure names none.
pub fn failure_body(error: &PinError) -> Value {
    json!({
        "class": error.class(),
        "location": error.location().map(|kind| match kind {
            mintswarm_config::LocationKind::Definitions => "definitions",
            mintswarm_config::LocationKind::Settings => "settings",
        }),
        "document": error.document(),
        "path": error.path(),
    })
}

/// How a run that failed with `error` fails its attempt: retryable, waiting the host's wait
/// when transient and [`PENDING_RETRY`] when permanent.
pub fn failure(error: &PinError) -> AttemptFailure {
    let retry_after: Option<Duration> = if error.is_transient() {
        error.retry_after()
    } else {
        Some(PENDING_RETRY)
    };
    AttemptFailure {
        outcome: AttemptOutcomeKind::Failed,
        retry_after,
        class: RetryClass::Retryable,
    }
}

impl<H: PinHost + 'static, B: BlobStore + 'static> PlaneJobHandler for PinHandler<H, B> {
    fn run(&self, job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move { handler.pin(&job).await })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}
