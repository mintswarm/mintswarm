//! The relaxed development `RunnerService`: one project, no registry, no database, no writes;
//! see the parent module's "The development service".

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::plane::CredentialRequest as DomainCredentialRequest;
use mintswarm_domain::project::ProjectRecord;
use mintswarm_proto::check::Receive as _;
use mintswarm_proto::runner::v1::runner_service_server::RunnerService;
use mintswarm_proto::runner::v1::{
    AuthenticateRequest, AuthenticateResponse, ClaimResult, ConnectRequest, ConnectResponse,
    CredentialRequest, GetBlobRequest, GetBlobResponse, HeartbeatAck, HelloAccepted, HelloAck,
    MemoryStoreLocation, NoWork, ProjectRepository, PutBlobRequest, PutBlobResponse,
    Reauthenticated, RegisterRequest, RegisterResponse, SessionLimits, SessionTimings,
    StatBlobsRequest, StatBlobsResponse, claim_result, connect_request, connect_response,
    hello_ack,
};
use tokio::sync::mpsc::{self, UnboundedSender};
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::codegen::tokio_stream::{self, StreamExt as _};
use tonic::{Request, Response, Status, Streaming};
use uuid::Uuid;

use super::credential::{BeeTokens, answer};
use super::{memory_store_location, project_repositories};
use crate::blob::DEFAULT_MAX_BLOB_BYTES;
use crate::runner_link::{
    DEFAULT_MAX_IN_FLIGHT_BYTES, DEFAULT_MAX_IN_FLIGHT_EVENTS, DEFAULT_MAX_MESSAGE_BYTES,
};

/// The audience a development `Register` answers with.
pub const DEVELOPMENT_AUDIENCE: &str = "mintswarm-development";

/// The prefix of the unrecorded runner ids a development `Register` answers with.
pub const DEVELOPMENT_RUNNER_PREFIX: &str = "dev-";

/// How often the runner heartbeats, in seconds, until the plane has a source for it.
pub const HEARTBEAT_SECONDS: u32 = 10;

/// The lease a claim would grant, in seconds, until the plane has a source for it.
pub const LEASE_SECONDS: u32 = 60;

/// How often the runner sends its metrics, in seconds, until the plane has a source for it.
pub const METRICS_SECONDS: u32 = 30;

/// How long a claim would wait for work, in seconds; a development claim gets `NoWork` at once.
pub const CLAIM_WAIT_SECONDS: u32 = 30;

/// How far after now a `Reauthenticate` is answered to expire: ten years.
pub const REAUTHENTICATED_LIFETIME: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

/// The relaxed development `RunnerService` of one project; see the parent module's "The
/// development service". It holds no database handle, so it writes no runner row.
#[derive(Clone, Debug)]
pub struct DevelopmentRunnerService(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    record: ProjectRecord,
    tokens: BeeTokens,
    repositories: Vec<ProjectRepository>,
    memory_store: MemoryStoreLocation,
}

impl DevelopmentRunnerService {
    /// The service of the project `record`, minting credentials with `tokens`.
    pub fn new(record: ProjectRecord, tokens: BeeTokens) -> Self {
        let repositories = project_repositories(&record);
        let memory_store = memory_store_location(&record);
        Self(Arc::new(Inner {
            record,
            tokens,
            repositories,
            memory_store,
        }))
    }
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
            accepted: false,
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
    accepted: bool,
}

impl Session {
    /// Answers each received message until the runner closes the stream, sends `Goodbye` or
    /// sends a message the plane refuses.
    async fn run(mut self, mut inbound: Streaming<ConnectRequest>) {
        while let Some(message) = inbound.next().await {
            let Ok(message) = message else {
                // The runner closed the stream or the connection broke.
                break;
            };
            if !self.on_message(message) {
                break;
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
        if !self.accepted {
            return match body {
                Body::Hello(_) => {
                    self.accepted = true;
                    self.send(connect_response::Body::HelloAck(self.hello_accepted()));
                    true
                }
                _ => self.refuse("the first message on the stream is not Hello"),
            };
        }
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
            Body::CredentialRequest(request) => self.on_credential(&request),
            Body::Events(_) | Body::Capabilities(_) | Body::Telemetry(_) | Body::CancelClaim(_) => {
                true
            }
        }
    }

    /// Answers `request` from its own task, so a slow mint holds up no other message.
    fn on_credential(&self, request: &CredentialRequest) -> bool {
        let checked = match DomainCredentialRequest::try_from(request) {
            Ok(checked) => checked,
            Err(error) => return self.refuse(error.to_string()),
        };
        let inner = Arc::clone(&self.inner);
        let out = self.out.clone();
        let request_id = request.request_id.clone();
        tokio::spawn(async move {
            let response = answer(&inner.record, &request_id, &checked, &inner.tokens).await;
            let body = connect_response::Body::CredentialResponse(response);
            // A stream that ended has nothing left to answer.
            let _ = out.send(Ok(ConnectResponse { body: Some(body) }));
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
            })),
        }
    }
}
