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
//! 3. **Pin, outside any lock.** [`pin_item`] reads every head and document through the host,
//!    compiles the pipeline definitions, builds the permission policy and puts the blobs, the
//!    program's and the policy's among them.
//! 4. **Write, under the lock.** [`PgPins::insert_with`] writes the pins, bases and rows only when
//!    the item has none, in one locked transaction of the job queue. The same transaction appends
//!    one `grant_dropped` event for each grant the policy leaves out ([`dropped_body`]), so a
//!    crash neither loses nor repeats one. The job then completes
//!    with no successors, and its `pipeline` edge releases `prepare`.
//!
//! A failure appends a plane job-log event `pin_failed`, whose body is JSON with the class, the
//! location, the document, the path and the errors of the pipeline definitions or of the policy's
//! sources ([`failure_body`]).
//!
//! - **Refused.** Pipeline definitions that do not compile or do not parse
//!   (`pipeline_invalid`) and definitions with imports (`pipeline_imports`) refuse the job
//!   ([`PinError::is_refused`]). A refused `pin` raises no escalation and is never retried or
//!   re-opened: it stays, blocking `prepare`, and the item stays `queued`, until a person cancels
//!   or deletes it. Nothing re-pins the item after a definitions fix.
//! - **Retried.** Every other failure, a policy that does not build included, fails the attempt as retryable: a transient one waits the
//!   host's `retry_after`, a permanent one [`PENDING_RETRY`]. An exhausted `pin` job is
//!   re-opened [`PENDING_RETRY`] later, so the item never escalates and stays `queued` until it
//!   can be pinned.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::queue::RetryClass;
use mintswarm_proto::job::queue::{AttemptFailure, Job, JobScope};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::{Done, HandlerFailure, HandlerFuture, PlaneJobHandler};
use crate::blob::BlobStore;
use crate::job_log::{JobEvents, NewEvent, PgJobLog, PgJobLogError, Source};
use crate::pins::{DroppedGrant, PgPins, PinError, PinHost, Pinned, pin_item};
use crate::state_sync::queue::PENDING_RETRY;

/// The kind of the job-log event a failed run appends.
pub const PIN_FAILED: &str = "pin_failed";

/// The kind of the job-log event a run appends for each grant its policy leaves out.
pub const GRANT_DROPPED: &str = "grant_dropped";

/// The handler of `pin`.
pub struct PinHandler<H, B> {
    host: Arc<H>,
    pins: PgPins,
    blobs: Arc<B>,
    log: PgJobLog,
    projects: Arc<HashMap<ProjectId, ProjectRecord>>,
    apps: Arc<[(String, AppRole)]>,
}

impl<H, B> Clone for PinHandler<H, B> {
    fn clone(&self) -> Self {
        Self {
            host: Arc::clone(&self.host),
            pins: self.pins.clone(),
            blobs: Arc::clone(&self.blobs),
            log: self.log.clone(),
            projects: Arc::clone(&self.projects),
            apps: Arc::clone(&self.apps),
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
    /// failures to `log`, and pins the items of `projects`, loading their settings with the
    /// plane's App slug-to-role pairs `apps`.
    pub fn new(
        host: Arc<H>,
        pins: PgPins,
        blobs: Arc<B>,
        log: PgJobLog,
        projects: impl IntoIterator<Item = ProjectRecord>,
        apps: Vec<(String, AppRole)>,
    ) -> Self {
        Self {
            host,
            pins,
            blobs,
            log,
            apps: apps.into(),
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
            Some(record) => pin_item(&*self.host, record, &self.apps, &*self.blobs).await,
        };
        match pinned {
            Ok(Pinned { pins, dropped }) => {
                let events = grant_events(job, project, issue, &dropped);
                let written = self
                    .pins
                    .insert_with(item, &pins, events.as_ref())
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
    /// the append's error, and the attempt fails all the same. An append whose commit got no
    /// answer may have stored the event, and its warning says so.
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
                "{}", append_warning(&append));
        }
    }
}

/// The warning of a `pin_failed` event whose append failed with `error`.
fn append_warning(error: &PgJobLogError) -> &'static str {
    if error.may_have_committed() {
        "the pin_failed event may be stored in the job log"
    } else {
        "the pin_failed event cannot be appended to the job log"
    }
}

/// The `grant_dropped` events of a run of `job` whose pin left out `dropped`, in their order;
/// `None` when it left out none.
fn grant_events(
    job: &Job,
    project: ProjectId,
    issue: IssueNumber,
    dropped: &[DroppedGrant],
) -> Option<JobEvents> {
    if dropped.is_empty() {
        return None;
    }
    let events = dropped.iter().map(|grant| {
        let body = dropped_body(grant).to_string().into_bytes();
        (GRANT_DROPPED.to_owned(), body)
    });
    Some(JobEvents {
        job_id: job.id.0.parse().ok()?,
        project_id: Some(project),
        issue: Some(issue),
        attempt: job.lease.as_ref().map(|lease| lease.attempt.clone()),
        lease_epoch: Some(job.lease_epoch.clone()),
        events: events.collect(),
    })
}

/// The body of a `grant_dropped` event: the grant's path under the settings location, its agent
/// and its effect, each null when it is not known, and `errors`, why the policy does not hold it,
/// each `{code, message}`.
pub fn dropped_body(grant: &DroppedGrant) -> Value {
    let errors: Vec<Value> = grant
        .errors
        .iter()
        .map(|error| json!({ "code": error.code(), "message": error.to_string() }))
        .collect();
    json!({
        "path": grant.path,
        "agent": grant.agent,
        "effect": grant.effect,
        "errors": errors,
    })
}

/// The body of a `pin_failed` event: the class, the location, the document and the path, each
/// null when the failure names none, and `errors`: the pipeline errors of a refused failure, the
/// errors of the permission policy and its sources, and null for every other cause. Each error is
/// `{code, file, agent, entry, call_path, message}`, with `agent`, `entry` and `call_path` null
/// when it names none: one per loader error, one `not_yaml` per document that does not parse, one
/// `imports` per document with imports, one per policy error that is not tolerated, under its own
/// code, one `stage_invalid` for a stage file that does not parse, and one `not_plain_file` per
/// entry that is none.
pub fn failure_body(error: &PinError) -> Value {
    json!({
        "class": error.class(),
        "location": error.location().map(|kind| match kind {
            mintswarm_config::LocationKind::Definitions => "definitions",
            mintswarm_config::LocationKind::Settings => "settings",
        }),
        "document": error.document(),
        "path": error.path(),
        "errors": source_errors(error),
    })
}

/// One entry of a body's `errors`.
fn error_entry(
    code: &str,
    file: String,
    agent: Option<String>,
    entry: Option<String>,
    call_path: Option<String>,
    message: String,
) -> Value {
    json!({
        "code": code,
        "file": file,
        "agent": agent,
        "entry": entry,
        "call_path": call_path,
        "message": message,
    })
}

/// The `errors` of a body, null for a failure that is not one of the pipeline definitions or of the
/// sources of the policy.
fn source_errors(error: &PinError) -> Value {
    let entries: Vec<Value> = match error {
        PinError::Pipeline(errors) => errors
            .iter()
            .map(|error| {
                error_entry(
                    error.code.as_str(),
                    error.file.to_string(),
                    None,
                    error.entry.as_ref().map(ToString::to_string),
                    (!error.call_path.0.is_empty()).then(|| error.call_path.to_string()),
                    error.message.clone(),
                )
            })
            .collect(),
        PinError::PipelineYaml { document, detail } => vec![error_entry(
            "not_yaml",
            document.clone(),
            None,
            None,
            None,
            detail.clone(),
        )],
        PinError::Imports { documents } => documents
            .iter()
            .map(|document| {
                error_entry(
                    "imports",
                    document.clone(),
                    None,
                    None,
                    None,
                    "imports are not fetched at pin yet".to_owned(),
                )
            })
            .collect(),
        PinError::Policy(errors) => errors
            .iter()
            .map(|error| {
                let (file, agent) = (error.file.clone(), error.agent.clone());
                error_entry(error.code(), file, agent, None, None, error.to_string())
            })
            .collect(),
        PinError::StageFile { path, detail } => vec![error_entry(
            error.class(),
            path.clone(),
            None,
            None,
            None,
            detail.clone(),
        )],
        PinError::NotPlainFile { entries, .. } => entries
            .iter()
            .map(|entry| {
                let file = String::from_utf8_lossy(&entry.path.0).into_owned();
                error_entry(error.class(), file, None, None, None, entry.to_string())
            })
            .collect(),
        _ => return Value::Null,
    };
    Value::Array(entries)
}

/// How a run that failed with `error` fails its attempt: refused for a refused cause
/// ([`PinError::is_refused`]), and otherwise retryable, waiting the host's wait when transient
/// and [`PENDING_RETRY`] when permanent.
pub fn failure(error: &PinError) -> AttemptFailure {
    if error.is_refused() {
        return AttemptFailure::refused(AttemptOutcomeKind::Failed);
    }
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
        Box::pin(async move { handler.pin(&job).await.map_err(HandlerFailure::from) })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}

#[cfg(test)]
mod tests {
    use super::append_warning;
    use crate::job_log::PgJobLogError;
    use crate::queue::Unanswered;

    #[test]
    fn an_unanswered_commit_warns_that_the_event_may_be_stored() {
        let unanswered = PgJobLogError::Unanswered(Unanswered::Commit(None));
        assert_eq!(
            append_warning(&unanswered),
            "the pin_failed event may be stored in the job log"
        );
        let refused = PgJobLogError::OutOfRange("issue");
        assert_eq!(
            append_warning(&refused),
            "the pin_failed event cannot be appended to the job log"
        );
    }
}
