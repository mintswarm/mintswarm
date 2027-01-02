//! The relaxed development `RunnerService`: one project, no registry, and no writes but the
//! pushed heads runners report and the `Telemetry` samples they send. A `MemoryAssessed` is
//! answered `recorded: false`, since the development service records no memory assessment. Its `RegisterResponse` and `HelloAccepted` both carry the
//! project's repositories, memory store, and definitions and settings locations; see the parent
//! module's "The development service".

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::ProjectRecord;
use mintswarm_github::Workflows;
use mintswarm_proto::check::Receive as _;
use mintswarm_proto::otlp;
use mintswarm_proto::runner::v1::runner_service_server::RunnerService;
use mintswarm_proto::runner::v1::{
    AuthenticateRequest, AuthenticateResponse, ClaimResult, ConnectRequest, ConnectResponse,
    CredentialRequest, GetBlobRequest, GetBlobResponse, HeadPushed, HeadRecorded, HeartbeatAck,
    HelloAccepted, HelloAck, MemoryAssessmentRecorded, MemoryStoreLocation, NoWork,
    ProjectLocation, ProjectRepository, PutBlobRequest, PutBlobResponse, Reauthenticated,
    RegisterRequest, RegisterResponse, SessionLimits, SessionTimings, StatBlobsRequest,
    StatBlobsResponse, claim_result, connect_request, connect_response, hello_ack,
};
use mintswarm_proto::runner::v1::{CredentialFence, PushBinding, Telemetry};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::watch;
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::codegen::tokio_stream::{self, StreamExt as _};
use tonic::{Request, Response, Status, Streaming};
use uuid::Uuid;

use super::credential::{BeeTokens, PushCheck, Refusal, answer, sealed};
use super::{memory_store_location, project_location, project_repositories};
use crate::blob::DEFAULT_MAX_BLOB_BYTES;
use crate::keeper::shape::{HeadShape, HeadShapes};
use crate::runner_link::{
    DEFAULT_MAX_IN_FLIGHT_BYTES, DEFAULT_MAX_IN_FLIGHT_EVENTS, DEFAULT_MAX_MESSAGE_BYTES,
};
use crate::telemetry_sink::{RunnerSample, TelemetrySink};

/// The audience a development `Register` answers with.
pub const DEVELOPMENT_AUDIENCE: &str = "mintswarm-development";

/// The prefix of the unrecorded runner ids a development `Register` answers with, and that a
/// development stream's `Telemetry` samples are stored under.
pub const DEVELOPMENT_RUNNER_PREFIX: &str = "dev-";

/// How often the runner heartbeats, in seconds, until the plane has a source for it.
pub const HEARTBEAT_SECONDS: u32 = 10;

/// The lease a claim would grant, in seconds, until the plane has a source for it.
pub const LEASE_SECONDS: u32 = 60;

/// How often the runner sends its metrics, in seconds, until the plane has a source for it.
pub const METRICS_SECONDS: u32 = 30;

/// How long a claim would wait for work, in seconds; a development claim gets `NoWork` at once.
pub const CLAIM_WAIT_SECONDS: u32 = 30;

/// The `detail` of the `MemoryAssessmentRecorded` a development stream answers every
/// `MemoryAssessed` with: it writes nothing.
pub const MEMORY_ASSESSMENT_UNRECORDED: &str =
    "the development service records no memory assessment";

/// How far after now a `Reauthenticate` is answered to expire: ten years.
pub const REAUTHENTICATED_LIFETIME: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

/// The development service's push check: a fenced push to a code repository or a location reads
/// no bundle and is found to change nothing, so it is minted as an unfenced push is,
/// `contents: write` and never `workflows`. Only this module can build one, so no other service
/// can choose it.
///
/// Code outside the module can name it and call it through [`PushCheck`]:
///
/// ```
/// use mintswarm_core::runner_service::credential::{PushCheck, Refusal};
/// use mintswarm_core::runner_service::development::Unchecked;
/// use mintswarm_domain::ids::ProjectId;
/// use mintswarm_github::Workflows;
/// use mintswarm_proto::runner::v1::{CredentialFence, PushBinding};
///
/// async fn ask<P: PushCheck>(pushes: &P, push: &PushBinding) -> Result<Workflows, Refusal> {
///     let project = ProjectId("acme".to_owned());
///     pushes
///         .workflows(&project, &CredentialFence::default(), push, "acme", "widgets")
///         .await
/// }
///
/// async fn ask_unchecked(pushes: &Unchecked, push: &PushBinding) -> Result<Workflows, Refusal> {
///     ask(pushes, push).await
/// }
/// ```
///
/// but cannot build one:
///
/// ```compile_fail,E0423
/// use mintswarm_core::runner_service::credential::{PushCheck, Refusal};
/// use mintswarm_core::runner_service::development::Unchecked;
/// use mintswarm_domain::ids::ProjectId;
/// use mintswarm_github::Workflows;
/// use mintswarm_proto::runner::v1::{CredentialFence, PushBinding};
///
/// async fn ask<P: PushCheck>(pushes: &P, push: &PushBinding) -> Result<Workflows, Refusal> {
///     let project = ProjectId("acme".to_owned());
///     pushes
///         .workflows(&project, &CredentialFence::default(), push, "acme", "widgets")
///         .await
/// }
///
/// async fn ask_unchecked(pushes: &Unchecked, push: &PushBinding) -> Result<Workflows, Refusal> {
///     ask(pushes, push).await
/// }
///
/// let _ = Unchecked(());
/// ```
#[derive(Debug)]
pub struct Unchecked(());

impl sealed::Sealed for Unchecked {}

impl PushCheck for Unchecked {
    fn workflows(
        &self,
        _project: &ProjectId,
        _fence: &CredentialFence,
        _push: &PushBinding,
        _owner: &str,
        _name: &str,
    ) -> impl Future<Output = Result<Workflows, Refusal>> + Send {
        std::future::ready(Ok(Workflows::Unchanged))
    }
}

/// The relaxed development `RunnerService` of one project; see the parent module's "The
/// development service". It writes no runner row; the only writes are the reported pushed
/// heads, to its [`HeadShapes`] store, and the `Telemetry` samples, to its [`TelemetrySink`],
/// under a `dev-` id minted for each stream when its `Hello` is accepted.
///
/// Its stop signal is a `watch` of `bool`: once it holds `true`, or its sender is dropped, every
/// open `Connect` stream ends with `UNAVAILABLE` and every credential mint still running is
/// dropped unanswered. [`super::serve_grpc`] takes [`stopped`] of the same signal as its
/// shutdown, so the server then stops once its connections have closed.
#[derive(Clone, Debug)]
pub struct DevelopmentRunnerService(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    record: ProjectRecord,
    tokens: BeeTokens,
    pushes: Unchecked,
    repositories: Vec<ProjectRepository>,
    memory_store: MemoryStoreLocation,
    definitions: ProjectLocation,
    settings: ProjectLocation,
    head_shapes: Arc<dyn HeadShapes>,
    telemetry: Arc<dyn TelemetrySink>,
    stop: watch::Receiver<bool>,
}

impl DevelopmentRunnerService {
    /// The service of the project `record`, whose remotes are on the git host `git`, minting
    /// credentials with `tokens`, recording reported pushed heads in `head_shapes` and storing
    /// `Telemetry` samples in `telemetry`, which stops its streams when `stop` holds `true` or its
    /// sender is dropped.
    pub fn new(
        record: ProjectRecord,
        git: &GitHost,
        tokens: BeeTokens,
        head_shapes: Arc<dyn HeadShapes>,
        telemetry: Arc<dyn TelemetrySink>,
        stop: watch::Receiver<bool>,
    ) -> Self {
        let repositories = project_repositories(&record, git);
        let memory_store = memory_store_location(&record, git);
        let definitions = project_location(&record, record.definitions(), git);
        let settings = project_location(&record, record.settings(), git);
        Self(Arc::new(Inner {
            record,
            tokens,
            pushes: Unchecked(()),
            repositories,
            memory_store,
            definitions,
            settings,
            head_shapes,
            telemetry,
            stop,
        }))
    }
}

/// Resolves once `stop` holds `true` or its sender is dropped: the development service's stop.
pub async fn stopped(mut stop: watch::Receiver<bool>) {
    // A dropped sender stops the service too.
    let _ = stop.wait_for(|stopping| *stopping).await;
}

/// The response stream of a development `Connect`.
pub type Responses = UnboundedReceiverStream<Result<ConnectResponse, Status>>;

#[tonic::async_trait]
impl RunnerService for DevelopmentRunnerService {
    async fn register(
        &self,
        _request: Request<RegisterRequest>,
    ) -> Result<Response<RegisterResponse>, Status> {
        Ok(Response::new(RegisterResponse {
            runner_id: format!("{DEVELOPMENT_RUNNER_PREFIX}{}", Uuid::now_v7()),
            project: self.0.record.id().0.clone(),
            default_tags: Vec::new(),
            audience: DEVELOPMENT_AUDIENCE.to_owned(),
            repositories: self.0.repositories.clone(),
            memory_store: Some(self.0.memory_store.clone()),
            definitions: Some(self.0.definitions.clone()),
            settings: Some(self.0.settings.clone()),
        }))
    }

    async fn authenticate(
        &self,
        _request: Request<AuthenticateRequest>,
    ) -> Result<Response<AuthenticateResponse>, Status> {
        Ok(Response::new(AuthenticateResponse::default()))
    }

    type ConnectStream = Responses;

    async fn connect(
        &self,
        request: Request<Streaming<ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        let (out, responses) = mpsc::unbounded_channel();
        let session = Session {
            inner: Arc::clone(&self.0),
            out,
            runner_id: None,
        };
        tokio::spawn(session.run(request.into_inner()));
        Ok(Response::new(UnboundedReceiverStream::new(responses)))
    }

    async fn stat_blobs(
        &self,
        _request: Request<StatBlobsRequest>,
    ) -> Result<Response<StatBlobsResponse>, Status> {
        Err(blobs_unimplemented())
    }

    async fn put_blob(
        &self,
        _request: Request<Streaming<PutBlobRequest>>,
    ) -> Result<Response<PutBlobResponse>, Status> {
        Err(blobs_unimplemented())
    }

    type GetBlobStream = tokio_stream::Empty<Result<GetBlobResponse, Status>>;

    async fn get_blob(
        &self,
        _request: Request<GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        Err(blobs_unimplemented())
    }
}

fn blobs_unimplemented() -> Status {
    Status::unimplemented("the development plane stores no blobs")
}

/// One `Connect` stream.
struct Session {
    inner: Arc<Inner>,
    out: UnboundedSender<Result<ConnectResponse, Status>>,
    /// The `dev-` id minted when the stream's `Hello` was accepted; `None` before.
    runner_id: Option<String>,
}

impl Session {
    /// Answers each received message until the runner closes the stream, sends `Goodbye` or
    /// sends a message the plane refuses, or until the service stops, which ends the stream
    /// with `UNAVAILABLE`.
    async fn run(mut self, mut inbound: Streaming<ConnectRequest>) {
        let stop = stopped(self.inner.stop.clone());
        tokio::pin!(stop);
        loop {
            tokio::select! {
                () = &mut stop => {
                    let _ = self
                        .out
                        .send(Err(Status::unavailable("the plane is shutting down")));
                    break;
                }
                message = inbound.next() => match message {
                    Some(Ok(message)) => {
                        if !self.on_message(message) {
                            break;
                        }
                    }
                    // The runner closed the stream or the connection broke.
                    Some(Err(_)) | None => break,
                },
            }
        }
    }

    fn send(&self, body: connect_response::Body) {
        // A runner that stopped reading has closed its stream; the inbound side ends it.
        let _ = self.out.send(Ok(ConnectResponse { body: Some(body) }));
    }

    /// Ends the stream with `FAILED_PRECONDITION`.
    fn refuse(&self, detail: impl Into<String>) -> bool {
        let _ = self.out.send(Err(Status::failed_precondition(detail)));
        false
    }

    /// Answers `message`; `false` when the stream ends.
    fn on_message(&mut self, message: ConnectRequest) -> bool {
        use connect_request::Body;

        let message = match message.receive() {
            Ok(message) => message,
            Err(error) => return self.refuse(error.to_string()),
        };
        // The receive check refuses an envelope without a body.
        let Some(body) = message.body else {
            return true;
        };
        let Some(runner_id) = self.runner_id.clone() else {
            return match body {
                Body::Hello(_) => {
                    self.runner_id = Some(format!("{DEVELOPMENT_RUNNER_PREFIX}{}", Uuid::now_v7()));
                    self.send(connect_response::Body::HelloAck(self.hello_accepted()));
                    true
                }
                _ => self.refuse("the first message on the stream is not Hello"),
            };
        };
        match body {
            Body::Hello(_) => self.refuse("a second Hello on the stream"),
            Body::Heartbeat(_) => {
                self.send(connect_response::Body::HeartbeatAck(HeartbeatAck {
                    leases: Vec::new(),
                    plane_time: Some(SystemTime::now().into()),
                    resend_capabilities: false,
                }));
                true
            }
            Body::Claim(claim) => {
                self.send(connect_response::Body::ClaimResult(ClaimResult {
                    request_id: claim.request_id,
                    assignments: Vec::new(),
                    result: Some(claim_result::Result::NoWork(NoWork {})),
                }));
                true
            }
            Body::Reauthenticate(_) => {
                self.send(connect_response::Body::Reauthenticated(Reauthenticated {
                    expires_at: Some((SystemTime::now() + REAUTHENTICATED_LIFETIME).into()),
                }));
                true
            }
            Body::Goodbye(_) => false,
            Body::CredentialRequest(request) => self.on_credential(request),
            Body::HeadPushed(pushed) => self.on_head_pushed(pushed),
            Body::Telemetry(telemetry) => self.on_telemetry(runner_id, &telemetry),
            Body::MemoryAssessed(assessed) => {
                self.send(connect_response::Body::MemoryAssessmentRecorded(
                    MemoryAssessmentRecorded {
                        request_id: assessed.request_id,
                        recorded: false,
                        detail: MEMORY_ASSESSMENT_UNRECORDED.to_owned(),
                        record_id: String::new(),
                    },
                ));
                true
            }
            Body::Events(_)
            | Body::Capabilities(_)
            | Body::CancelClaim(_)
            | Body::PermissionRequest(_)
            | Body::QuestionSetRequest(_) => true,
        }
    }

    /// Answers `request` from its own task, so a slow mint holds up no other message; a stop
    /// drops the mint unanswered.
    fn on_credential(&self, request: CredentialRequest) -> bool {
        let inner = Arc::clone(&self.inner);
        let out = self.out.clone();
        let stop = stopped(inner.stop.clone());
        tokio::spawn(async move {
            let answered = answer(&inner.record, &request, &inner.tokens, &inner.pushes);
            let response = tokio::select! {
                response = answered => response,
                () = stop => return,
            };
            let body = connect_response::Body::CredentialResponse(response);
            // A stream that ended has nothing left to answer.
            let _ = out.send(Ok(ConnectResponse { body: Some(body) }));
        });
        true
    }

    /// Records `pushed` from its own task and answers it with `HeadRecorded`: `recorded` once
    /// the row is written, and not, with a detail, for a repo key the project record does not
    /// name or a write that fails. A stop drops the write unanswered.
    fn on_head_pushed(&self, pushed: HeadPushed) -> bool {
        let inner = Arc::clone(&self.inner);
        let out = self.out.clone();
        let stop = stopped(inner.stop.clone());
        tokio::spawn(async move {
            let request_id = pushed.request_id.clone();
            let written = tokio::select! {
                written = record_head(&inner, pushed) => written,
                () = stop => return,
            };
            let (recorded, detail) = match written {
                Ok(()) => (true, String::new()),
                Err(detail) => (false, detail),
            };
            let body = connect_response::Body::HeadRecorded(HeadRecorded {
                request_id,
                recorded,
                detail,
            });
            // A stream that ended has nothing left to answer.
            let _ = out.send(Ok(ConnectResponse { body: Some(body) }));
        });
        true
    }

    /// Stores `telemetry` as one sample of `runner_id` from its own task, and answers nothing. A
    /// failed write is logged and the stream goes on; a stop drops the write.
    fn on_telemetry(&self, runner_id: String, telemetry: &Telemetry) -> bool {
        // The receive check refuses a `Telemetry` without its metrics.
        let Some(metrics) = telemetry.metrics.as_ref() else {
            return true;
        };
        let sample = otlp::metrics_sample(metrics);
        let inner = Arc::clone(&self.inner);
        let stop = stopped(inner.stop.clone());
        tokio::spawn(async move {
            let written = inner.telemetry.write(RunnerSample {
                runner_id: runner_id.clone(),
                bytes: sample.bytes,
                latest_point: sample.latest_point,
            });
            let written = tokio::select! {
                written = written => written,
                () = stop => return,
            };
            if let Err(error) = written {
                tracing::warn!(runner_id, %error, "a Telemetry sample was not stored");
            }
        });
        true
    }

    /// The `HelloAck` every development `Hello` gets.
    fn hello_accepted(&self) -> HelloAck {
        HelloAck {
            result: Some(hello_ack::Result::Accepted(HelloAccepted {
                session_id: Uuid::now_v7().to_string(),
                protocol_minor: 0,
                features: Vec::new(),
                acked_seq: 0,
                limits: Some(SessionLimits {
                    max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
                    max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
                    max_in_flight_events: DEFAULT_MAX_IN_FLIGHT_EVENTS,
                    max_in_flight_bytes: DEFAULT_MAX_IN_FLIGHT_BYTES,
                    claim_wait_seconds: CLAIM_WAIT_SECONDS,
                }),
                timings: Some(SessionTimings {
                    heartbeat_seconds: HEARTBEAT_SECONDS,
                    lease_seconds: LEASE_SECONDS,
                    metrics_seconds: METRICS_SECONDS,
                }),
                held_attempts: Vec::new(),
                pending_directives: Vec::new(),
                repositories: self.inner.repositories.clone(),
                memory_store: Some(self.inner.memory_store.clone()),
                definitions: Some(self.inner.definitions.clone()),
                settings: Some(self.inner.settings.clone()),
            })),
        }
    }
}

/// Writes `pushed` as a row of the service's head shapes store, under the repository the
/// project record names for its repo key; why not, when it cannot.
async fn record_head(inner: &Inner, pushed: HeadPushed) -> Result<(), String> {
    let repository = inner
        .record
        .repositories()
        .iter()
        .find(|repository| repository.repo_key.as_str() == pushed.repo_key)
        .map(|repository| repository.repository.clone())
        .ok_or_else(|| format!("the project has no repository keyed {}", pushed.repo_key))?;
    inner
        .head_shapes
        .record(HeadShape {
            repository,
            branch: pushed.branch,
            head: pushed.head,
            previous_head: pushed.previous_head,
            shape_kept: pushed.shape_kept,
        })
        .await
        .map_err(|error| error.to_string())
}
