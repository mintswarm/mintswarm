//! The job tools service: `JobToolsService` of `job_tools.proto`, served on the runner
//! directory's `run/tools.sock` for the job MCP, the session MCP and `tool job-agent`.
//!
//! [`JobTools`] answers the ten methods; `DecidePermission` and `RequestPermission` answer
//! `UNIMPLEMENTED` until the permission interception (#1870) builds them, and `AssessMemory` until
//! the memory assessment step (#2730) does. `BindStage` does not read its request's `components`
//! yet; the memory index (#2736) will. `SaveMemory` and `Recall` read the binding from the
//! metadata `x-mintswarm-job` and `x-mintswarm-step` ([`binding`]): each value must be visible
//! ASCII and one path component under the [`RepoKey`] rules, and a call carries both keys or
//! neither; anything else is `INVALID_ARGUMENT`. A bound call whose job has no record, an
//! unreadable one, or no such step bound is `FAILED_PRECONDITION`. A record file that cannot be
//! read, written or removed because of a file error is `INTERNAL` in every method. A bound
//! `Recall` reads the memory store at the job's memory pin, an unbound one at the store's head
//! after a fetch. `SaveMemory` checks the binding, takes the provenance (the job, the step and
//! the job's pin for a bound call, `session` for an unbound one) and saves the memory through
//! [`save`](crate::memory::save::save): a memory the output check refuses is answered `refused`
//! with its reason and the failed rule, a saved one `accepted` with its path, and every save
//! error, a store not on the configured git host and a failed push or pull request included, is
//! `UNAVAILABLE` with the error's own message. A save with no scope is `INVALID_ARGUMENT`.
//! `ProjectFacts` reads each repository's `owner/name` from its remote on the git host of the
//! service's [`PullRequestHost`]. `BindStage` pins a
//! job's first binding to the store's head through [`JobRecords::bind`], and `EndJob` removes the
//! job's record. `ReportPush` maps its `owner_name` to the repo key of the repository whose
//! remote names it, as `ProjectFacts` reads them ([`report_repo_key`]), sends the report on the
//! session's `Connect` stream as `HeadPushed` and answers OK once the plane records it:
//! `NOT_FOUND` when no repository matches, and `UNAVAILABLE`, with the plane's detail, when the
//! session is not connected or the plane did not record it. Every memory store error is `UNAVAILABLE` with the error's own message, which
//! never holds a token.
//!
//! [`ToolsServer`] binds the socket, removing a stale socket left by a killed daemon, sets its
//! mode to 0600, serves the service until it is shut down, and removes the socket when it stops.
//!
//! Every blocking task the service starts holds a clone of the daemon's store, whose lock owns
//! the runner directory, so the lock outlives the handlers' file and git work; the save's
//! commit and bundle task and its push task each hold one too.

use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use local::memory_scope::Scope as WireScope;
use local::{
    AssessMemoryRequest, AssessMemoryResponse, BindStageRequest, BindStageResponse,
    DecidePermissionRequest, DecidePermissionResponse, EndJobRequest, EndJobResponse,
    MemoryAccepted, MemoryRefusalReason, MemoryRefused, MemoryScope, PlaneConnectionState,
    ProjectFactsRequest, ProjectFactsResponse, RecallMatch, RecallRequest, RecallResponse,
    ReportPushRequest, ReportPushResponse, RequestPermissionRequest, RequestPermissionResponse,
    SaveMemoryRequest, SaveMemoryResponse, StatusRequest, StatusResponse, save_memory_response,
};
use mintswarm_domain::hosting::{GitHost, RemoteRepository};
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::memory::{Provenance, Scope};
use mintswarm_proto::runner::local::v1 as local;
use mintswarm_proto::runner::local::v1::job_tools_service_server::{
    JobToolsService, JobToolsServiceServer,
};
use mintswarm_rules::memory::check::Reason;
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

use super::job_records::{BindError, JobRecord, JobRecords, RecordError};
use super::session::{Facts, PushedHead, Session, SessionState};
use crate::exec::store::Store;
use crate::memory::save::{self, NewMemory, PullRequestHost, Saved};
use crate::memory::store::{StoreClone, StoreCloneError, StoredMemory};

/// The metadata key of a bound call's job.
pub const JOB_KEY: &str = "x-mintswarm-job";

/// The metadata key of a bound call's step.
pub const STEP_KEY: &str = "x-mintswarm-step";

/// The matches a `Recall` with a limit of 0 returns.
pub const DEFAULT_LIMIT: u32 = 5;

/// The most matches a `Recall` may ask for.
pub const MAX_LIMIT: u32 = 20;

/// A call's binding, from its metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    /// Neither key is present.
    Unbound,
    /// Both keys are present and valid.
    Bound {
        /// The job.
        job: RepoKey,
        /// The step.
        step: RepoKey,
    },
}

/// The binding `request`'s metadata names.
///
/// # Errors
///
/// `INVALID_ARGUMENT` for a value that is not visible ASCII or not one path component under the
/// [`RepoKey`] rules, and for a job without a step or a step without a job.
pub fn binding<T>(request: &Request<T>) -> Result<Binding, Status> {
    let job = metadata_key(request, JOB_KEY)?;
    let step = metadata_key(request, STEP_KEY)?;
    match (job, step) {
        (None, None) => Ok(Binding::Unbound),
        (Some(job), Some(step)) => Ok(Binding::Bound { job, step }),
        (Some(_), None) => Err(Status::invalid_argument(format!(
            "{JOB_KEY} without {STEP_KEY}"
        ))),
        (None, Some(_)) => Err(Status::invalid_argument(format!(
            "{STEP_KEY} without {JOB_KEY}"
        ))),
    }
}

/// The metadata `key` of `request` as a [`RepoKey`], `None` when it is absent.
fn metadata_key<T>(request: &Request<T>, key: &str) -> Result<Option<RepoKey>, Status> {
    let Some(value) = request.metadata().get(key) else {
        return Ok(None);
    };
    let text = value
        .to_str()
        .map_err(|_| Status::invalid_argument(format!("{key} is not visible ASCII")))?;
    path_component(key, text).map(Some)
}

/// `text`, the value of `what`, as a [`RepoKey`].
fn path_component(what: &str, text: &str) -> Result<RepoKey, Status> {
    RepoKey::new(text).map_err(|error| Status::invalid_argument(format!("{what}: {error}")))
}

/// The answer to `ProjectFacts` from `facts`: each repository's key, `owner/name` and work
/// branch. `owner_name` is empty for a remote that names no `owner/name` on the git host `git`.
///
/// # Errors
///
/// `UNAVAILABLE` until the facts come from a `HelloAccepted`.
pub fn project_facts(facts: Option<&Facts>, git: &GitHost) -> Result<ProjectFactsResponse, Status> {
    let facts = facts
        .filter(|facts| facts.session_id.is_some())
        .ok_or_else(|| Status::unavailable("the runner has no HelloAccepted from the plane yet"))?;
    Ok(ProjectFactsResponse {
        repositories: facts
            .repositories
            .iter()
            .map(|repository| local::ProjectRepository {
                repo_key: repository.repo_key.clone(),
                owner_name: RemoteRepository::parse(&repository.remote, git)
                    .map(|remote| remote.repository)
                    .unwrap_or_default(),
                work_branch: repository.work_branch.clone(),
            })
            .collect(),
    })
}

/// The repo key of the repository in `facts` whose remote names `owner_name` on the git host
/// `git`, as [`project_facts`] reads it, compared without regard to ASCII case.
///
/// # Errors
///
/// `UNAVAILABLE` until the facts come from a `HelloAccepted`, and `NOT_FOUND` when no
/// repository matches.
pub fn report_repo_key(
    facts: Option<&Facts>,
    git: &GitHost,
    owner_name: &str,
) -> Result<String, Status> {
    project_facts(facts, git)?
        .repositories
        .into_iter()
        .find(|repository| {
            !repository.owner_name.is_empty()
                && repository.owner_name.eq_ignore_ascii_case(owner_name)
        })
        .map(|repository| repository.repo_key)
        .ok_or_else(|| {
            Status::not_found(format!(
                "no repository of the project is {owner_name} on the git host"
            ))
        })
}

/// The memory scope `scope` names.
///
/// # Errors
///
/// `INVALID_ARGUMENT` for a scope with none of its fields set.
pub fn scope_from_wire(scope: &MemoryScope) -> Result<Scope, Status> {
    match &scope.scope {
        Some(WireScope::Project(_)) => Ok(Scope::Project),
        Some(WireScope::Stage(stage)) => Ok(Scope::Stage(stage.step.clone())),
        Some(WireScope::Component(component)) => Ok(Scope::Component(component.name.clone())),
        None => Err(Status::invalid_argument(
            "a scope has none of its fields set",
        )),
    }
}

/// `scope` as the proto writes it.
pub fn scope_to_wire(scope: &Scope) -> MemoryScope {
    MemoryScope {
        scope: Some(match scope {
            Scope::Project => WireScope::Project(local::ProjectScope {}),
            Scope::Stage(step) => WireScope::Stage(local::StageScope { step: step.clone() }),
            Scope::Component(name) => {
                WireScope::Component(local::ComponentScope { name: name.clone() })
            }
        }),
    }
}

/// A stored memory as a `Recall` match.
fn recall_match(stored: StoredMemory) -> RecallMatch {
    RecallMatch {
        path: stored.path,
        title: stored.memory.title,
        applies_when: stored.memory.applies_when.unwrap_or_default(),
        scope: Some(scope_to_wire(&stored.memory.scope)),
        text: stored.text,
        sha256: stored.sha256,
    }
}

/// The memory a `SaveMemory` request asks to save.
///
/// # Errors
///
/// `INVALID_ARGUMENT` for a request with no scope, or a scope with none of its fields set.
fn new_memory(request: SaveMemoryRequest) -> Result<NewMemory, Status> {
    let scope = request
        .scope
        .as_ref()
        .ok_or_else(|| Status::invalid_argument("a save has no scope"))
        .and_then(scope_from_wire)?;
    Ok(NewMemory {
        title: request.title,
        applies_when: Some(request.applies_when),
        scope,
        paths: request.paths,
        evidence: request.evidence,
        body: request.body,
    })
}

/// A save's outcome as the answer to `SaveMemory`.
fn save_response(saved: Saved) -> SaveMemoryResponse {
    let outcome = match saved {
        Saved::Accepted { path } => {
            save_memory_response::Outcome::Accepted(MemoryAccepted { path })
        }
        Saved::Refused(refusal) => {
            let reason = match refusal.reason {
                Reason::Format => MemoryRefusalReason::Format,
                Reason::Scope => MemoryRefusalReason::Scope,
                Reason::Secret => MemoryRefusalReason::Secret,
            };
            save_memory_response::Outcome::Refused(MemoryRefused {
                reason: reason.into(),
                detail: refusal.to_string(),
            })
        }
    };
    SaveMemoryResponse {
        outcome: Some(outcome),
    }
}

/// A memory store error as a status: `UNAVAILABLE` with the error's own message.
fn store_unavailable(error: &StoreCloneError) -> Status {
    Status::unavailable(error.to_string())
}

/// A job record error as a status: `FAILED_PRECONDITION` for an unreadable record, and
/// `INTERNAL` for a record file that cannot be read, written or removed because of a file error.
fn record_status(error: &RecordError) -> Status {
    match error {
        RecordError::Unreadable { .. } => Status::failed_precondition(error.to_string()),
        RecordError::Io { .. } | RecordError::Join(_) | RecordError::NotDirectory(_) => {
            Status::internal(error.to_string())
        }
    }
}

/// The job tools service.
#[derive(Clone)]
pub struct JobTools {
    session: Arc<Session>,
    clone: Arc<StoreClone>,
    records: JobRecords,
    held: Arc<Mutex<Store>>,
    host: PullRequestHost,
}

impl std::fmt::Debug for JobTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobTools")
            .field("records", &self.records)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl JobTools {
    /// The service over `session`, the memory store's `clone` and the job `records`; `held` is
    /// the daemon's store, a clone of which every blocking task holds, and `host` is where the
    /// saves open their pull requests.
    pub fn new(
        session: Arc<Session>,
        clone: Arc<StoreClone>,
        records: JobRecords,
        held: Arc<Mutex<Store>>,
        host: PullRequestHost,
    ) -> JobTools {
        JobTools {
            session,
            clone,
            records,
            held,
            host,
        }
    }

    /// The record of a bound call's `job`, which must have `step` bound.
    ///
    /// # Errors
    ///
    /// `FAILED_PRECONDITION` when the job has no record, an unreadable one, or no such step.
    async fn bound_record(&self, job: &RepoKey, step: &RepoKey) -> Result<JobRecord, Status> {
        let record = self
            .records
            .get(job)
            .await
            .map_err(|error| record_status(&error))?
            .ok_or_else(|| Status::failed_precondition(format!("the job {job} has no record")))?;
        if !record.has_step(step) {
            return Err(Status::failed_precondition(format!(
                "the job {job} has not bound the step {step}"
            )));
        }
        Ok(record)
    }

    /// The revision a call with `binding` reads at: the job's memory pin, or the store's head.
    async fn revision(&self, binding: &Binding) -> Result<RevId, Status> {
        match binding {
            Binding::Bound { job, step } => Ok(self.bound_record(job, step).await?.pin()),
            Binding::Unbound => self
                .clone
                .head(&self.session)
                .await
                .map_err(|error| store_unavailable(&error)),
        }
    }
}

#[tonic::async_trait]
impl JobToolsService for JobTools {
    async fn save_memory(
        &self,
        request: Request<SaveMemoryRequest>,
    ) -> Result<Response<SaveMemoryResponse>, Status> {
        let provenance = match binding(&request)? {
            Binding::Bound { job, step } => {
                let record = self.bound_record(&job, &step).await?;
                Provenance::Job {
                    job: job.to_string(),
                    step: step.to_string(),
                    pin: record.pin().0,
                }
            }
            Binding::Unbound => Provenance::Session,
        };
        let memory = new_memory(request.into_inner())?;
        let saved = save::save(
            &self.clone,
            &self.session,
            &self.host,
            &self.held,
            memory,
            provenance,
            SystemTime::now(),
        )
        .await
        .map_err(|error| Status::unavailable(error.to_string()))?;
        Ok(Response::new(save_response(saved)))
    }

    async fn recall(
        &self,
        request: Request<RecallRequest>,
    ) -> Result<Response<RecallResponse>, Status> {
        let binding = binding(&request)?;
        let request = request.into_inner();
        let limit = match request.limit {
            0 => DEFAULT_LIMIT,
            limit if limit > MAX_LIMIT => {
                return Err(Status::invalid_argument(format!(
                    "the limit {limit} is above {MAX_LIMIT}"
                )));
            }
            limit => limit,
        };
        let scopes = request
            .scopes
            .iter()
            .map(scope_from_wire)
            .collect::<Result<Vec<_>, _>>()?;
        let rev = self.revision(&binding).await?;
        let clone = Arc::clone(&self.clone);
        let held = Arc::clone(&self.held);
        let query = request.query;
        let found = tokio::task::spawn_blocking(move || {
            let _held = held;
            clone.recall(&rev, &query, &scopes, limit as usize)
        })
        .await
        .map_err(|error| Status::unavailable(format!("the recall task did not finish: {error}")))?
        .map_err(|error| store_unavailable(&error))?;
        Ok(Response::new(RecallResponse {
            matches: found.into_iter().map(recall_match).collect(),
        }))
    }

    async fn bind_stage(
        &self,
        request: Request<BindStageRequest>,
    ) -> Result<Response<BindStageResponse>, Status> {
        let request = request.into_inner();
        let job = path_component("job_id", &request.job_id)?;
        let step = path_component("step", &request.step)?;
        let pin = self
            .records
            .bind(&job, &step, self.clone.head(&self.session))
            .await
            .map_err(|error| match error {
                BindError::Pin(error) => store_unavailable(&error),
                BindError::Record(error) => record_status(&error),
            })?;
        Ok(Response::new(BindStageResponse { pin: pin.0 }))
    }

    async fn end_job(
        &self,
        request: Request<EndJobRequest>,
    ) -> Result<Response<EndJobResponse>, Status> {
        let job = path_component("job_id", &request.into_inner().job_id)?;
        self.records
            .end(&job)
            .await
            .map_err(|error| record_status(&error))?;
        Ok(Response::new(EndJobResponse {}))
    }

    async fn project_facts(
        &self,
        _request: Request<ProjectFactsRequest>,
    ) -> Result<Response<ProjectFactsResponse>, Status> {
        project_facts(self.session.facts().as_ref(), self.host.git_host()).map(Response::new)
    }

    async fn status(
        &self,
        _request: Request<StatusRequest>,
    ) -> Result<Response<StatusResponse>, Status> {
        let connection = match self.session.state() {
            SessionState::Connected => PlaneConnectionState::Connected,
            _ => PlaneConnectionState::Disconnected,
        };
        Ok(Response::new(StatusResponse {
            runner_version: env!("CARGO_PKG_VERSION").to_owned(),
            plane_connection: connection.into(),
        }))
    }

    async fn report_push(
        &self,
        request: Request<ReportPushRequest>,
    ) -> Result<Response<ReportPushResponse>, Status> {
        let request = request.into_inner();
        let repo_key = report_repo_key(
            self.session.facts().as_ref(),
            self.host.git_host(),
            &request.owner_name,
        )?;
        self.session
            .report_head(PushedHead {
                repo_key,
                branch: request.branch,
                previous_head: request.previous_head,
                head: request.head,
                shape_kept: request.shape_kept,
            })
            .await
            .map_err(|error| Status::unavailable(error.to_string()))?;
        Ok(Response::new(ReportPushResponse {}))
    }

    async fn decide_permission(
        &self,
        _: Request<DecidePermissionRequest>,
    ) -> Result<Response<DecidePermissionResponse>, Status> {
        Err(Status::unimplemented("DecidePermission is not built yet"))
    }

    async fn request_permission(
        &self,
        _: Request<RequestPermissionRequest>,
    ) -> Result<Response<RequestPermissionResponse>, Status> {
        Err(Status::unimplemented("RequestPermission is not built yet"))
    }

    async fn assess_memory(
        &self,
        _: Request<AssessMemoryRequest>,
    ) -> Result<Response<AssessMemoryResponse>, Status> {
        Err(Status::unimplemented(
            "AssessMemory is not built yet; #2730 builds it",
        ))
    }
}

/// What stops the job tools socket from being served.
#[derive(Debug, thiserror::Error)]
pub enum SocketError {
    /// Something other than a socket is at the socket's path; it is left as it is.
    #[error("{0} is not a socket; it is left in place")]
    NotSocket(PathBuf),
    /// A file operation on the socket failed.
    #[error("{what} {path}")]
    Io {
        /// What was done.
        what: &'static str,
        /// The socket's path.
        path: PathBuf,
        /// The error.
        #[source]
        source: std::io::Error,
    },
}

/// The served job tools socket: its serve task, which ends on [`ToolsServer::shutdown`] or is
/// aborted on drop, and the socket's path, removed when it stops.
#[derive(Debug)]
pub struct ToolsServer {
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), tonic::transport::Error>>>,
    removed: bool,
}

impl ToolsServer {
    /// Binds the socket at `path` on the current tokio runtime with mode 0600, after removing a
    /// socket a killed daemon left there.
    ///
    /// # Errors
    ///
    /// [`SocketError::NotSocket`] when a directory, a symbolic link or any other entry that is
    /// not a socket is at `path`, and [`SocketError::Io`] when the socket cannot be removed,
    /// bound or given its mode.
    pub fn bind(path: &Path) -> Result<UnixListener, SocketError> {
        let io = |what| {
            move |source| SocketError::Io {
                what,
                path: path.to_owned(),
                source,
            }
        };
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                std::fs::remove_file(path).map_err(io("cannot remove the stale socket"))?;
            }
            Ok(_) => return Err(SocketError::NotSocket(path.to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("cannot read")(error)),
        }
        let listener = UnixListener::bind(path).map_err(io("cannot bind"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(io("cannot set the mode of"))?;
        Ok(listener)
    }

    /// Serves `service` on `listener`, bound at `path`, in a task on the current runtime.
    pub fn serve(path: &Path, listener: UnixListener, service: JobTools) -> ToolsServer {
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(
            Server::builder()
                .add_service(JobToolsServiceServer::new(service))
                .serve_with_incoming_shutdown(UnixListenerStream::new(listener), async {
                    let _ = stopped.await;
                }),
        );
        ToolsServer {
            path: path.to_owned(),
            stop: Some(stop),
            task: Some(task),
            removed: false,
        }
    }

    /// The socket's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stops serving: signals a graceful shutdown and waits at most `grace` for the serve task to
    /// end, aborting it after that, which stops accepting. The socket is removed in both cases.
    pub async fn shutdown(&mut self, grace: Duration) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            task.abort();
        }
        self.remove_socket();
    }

    /// Removes the socket, once.
    fn remove_socket(&mut self) {
        if self.removed {
            return;
        }
        self.removed = true;
        // A socket that is already gone, or cannot be removed, leaves nothing to do; the next
        // start removes a stale one.
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for ToolsServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.stop = None;
        self.remove_socket();
    }
}

#[cfg(test)]
mod tests;
