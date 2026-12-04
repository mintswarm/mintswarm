//! The fake plane: an in-process, in-memory `RunnerService` on a loopback port,
//! without TLS, against which runner-side code is tested without the real
//! plane (design §13, D14).
//!
//! [`FakePlane`] seeds the registration tokens, the project and its
//! repositories, and starts the server; [`RunningFakePlane`] gives its URL and
//! audience and stops it on drop. All state lives in memory: the registry
//! (registration tokens, runner keys and the `jti`s seen), the access tokens
//! and a content-addressed blob store bounded by `max_blob_bytes`.
//!
//! Every request is handled in this order:
//!
//! 1. the bearer token, for every method other than `Register` and
//!    `Authenticate`: `authorization: Bearer <token>` must name an access token
//!    whose expiry has not passed, or the call fails with `UNAUTHENTICATED`;
//! 2. the receive checks ([`Receive::receive`]) on each received message, a
//!    refused message failing with `FAILED_PRECONDITION` (design §11.3);
//! 3. the method's own rules.
//!
//! A token, registration or access, is valid only while the current time is
//! before its expiry, so an expiry equal to now has already passed.
//!
//! `Authenticate` checks the client assertion as design §9.2 states: an EdDSA
//! JWT signed by the key registered for its `sub`, with `iss` equal to `sub`,
//! `aud` equal to the plane's audience, an `exp` no more than [`CLOCK_SKEW`] in
//! the past and at most [`MAX_ASSERTION_LIFETIME`] after `iat`, an `iat` within
//! [`CLOCK_SKEW`] of now, and a non-empty `jti` the plane has not seen. Any failure is
//! `UNAUTHENTICATED`, and the `jti` is recorded only when every check passes.
//!
//! `Connect` checks the bearer token and then answers `UNIMPLEMENTED`; the
//! stream is a later change.
//!
//! # The fake's own status codes
//!
//! Where neither the protos nor design §11.3 name a code, the fake picks its
//! own. These bind neither core's service nor the contract:
//!
//! - `NOT_FOUND` for a `GetBlob` of a blob the plane does not hold;
//! - `FAILED_PRECONDITION` for a `PutBlob` stream that is empty, starts with a
//!   chunk or carries a second header;
//! - `DATA_LOSS` for a `PutBlob` whose byte count differs from its header's
//!   `size`, as for a sha256 mismatch;
//! - `FAILED_PRECONDITION` for a `Register` whose `public_key` is not 32 bytes.
//!
//! The fence and purpose of a blob call are receive-checked only: the fake
//! keeps no leases.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::net::Ipv4Addr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tonic::codegen::tokio_stream;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status, Streaming};

use crate::check::{Receive, ReceiveError};
use crate::common::v1::Secret;
use crate::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use crate::runner::v1::{
    AuthenticateRequest, AuthenticateResponse, ConnectRequest, ConnectResponse, GetBlobHeader,
    GetBlobRequest, GetBlobResponse, ProjectRepository, PutBlobRequest, PutBlobResponse,
    RegisterRequest, RegisterResponse, StatBlobsRequest, StatBlobsResponse, get_blob_response,
    put_blob_request,
};

/// The largest blob the fake stores unless the builder says otherwise: 64 MiB
/// (design §8.2).
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// The largest chunk `GetBlob` sends: 1 MiB (design §8.2).
pub const CHUNK_BYTES: usize = 1024 * 1024;

/// The only `client_assertion_type` `Authenticate` accepts (RFC 7523).
pub const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// The longest a client assertion may live, from its `iat` to its `exp`.
pub const MAX_ASSERTION_LIFETIME: Duration = Duration::from_secs(300);

/// The clock difference tolerated between the runner and the plane.
pub const CLOCK_SKEW: Duration = Duration::from_secs(60);

/// How long an access token lives unless the builder says otherwise: 60 minutes.
pub const DEFAULT_ACCESS_TOKEN_LIFETIME: Duration = Duration::from_secs(60 * 60);

/// The fake plane's settings, before it starts.
#[derive(Debug, Clone)]
pub struct FakePlane {
    project: String,
    repositories: Vec<ProjectRepository>,
    registration_tokens: HashMap<String, SystemTime>,
    audience: Option<String>,
    max_blob_bytes: u64,
    access_token_lifetime: Duration,
}

impl FakePlane {
    /// A fake plane for `project`, whose `Register` answers `repositories`.
    ///
    /// The runner's receive check refuses a `RegisterResponse` without
    /// repositories, so pass at least one for a fake that registers runners.
    pub fn new(
        project: impl Into<String>,
        repositories: impl IntoIterator<Item = ProjectRepository>,
    ) -> Self {
        Self {
            project: project.into(),
            repositories: repositories.into_iter().collect(),
            registration_tokens: HashMap::new(),
            audience: None,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            access_token_lifetime: DEFAULT_ACCESS_TOKEN_LIFETIME,
        }
    }

    /// Seeds the registration token `value`, valid until `expires_at`. A
    /// token registers any number of runners while it is valid.
    #[must_use]
    pub fn registration_token(mut self, value: impl Into<String>, expires_at: SystemTime) -> Self {
        self.registration_tokens.insert(value.into(), expires_at);
        self
    }

    /// Sets the audience `Register` answers and `Authenticate` checks `aud`
    /// against; by default it is the fake's URL.
    #[must_use]
    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    /// Sets the largest blob `PutBlob` stores, in bytes.
    #[must_use]
    pub fn max_blob_bytes(mut self, bytes: u64) -> Self {
        self.max_blob_bytes = bytes;
        self
    }

    /// Sets how long the access tokens `Authenticate` mints live; with
    /// [`Duration::ZERO`] they have expired at once.
    #[must_use]
    pub fn access_token_lifetime(mut self, lifetime: Duration) -> Self {
        self.access_token_lifetime = lifetime;
        self
    }

    /// Binds an ephemeral port on `127.0.0.1` and serves `RunnerService` there
    /// on the current tokio runtime until the returned handle is dropped.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the listener or reading its address.
    pub async fn start(self) -> std::io::Result<RunningFakePlane> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let audience = self.audience.unwrap_or_else(|| url.clone());
        let plane = Plane {
            project: self.project,
            repositories: self.repositories,
            audience: audience.clone(),
            max_blob_bytes: self.max_blob_bytes,
            access_token_lifetime: self.access_token_lifetime,
            state: Mutex::new(State {
                registration_tokens: self.registration_tokens,
                ..State::default()
            }),
        };
        let (shutdown, stopped) = oneshot::channel::<()>();
        let incoming = TcpIncoming::from(listener);
        tokio::spawn(async move {
            // The server ends only on shutdown or a listener failure, and a
            // fake has no one to report the latter to: its callers see their
            // calls fail.
            let _ = Server::builder()
                .add_service(RunnerServiceServer::new(plane))
                .serve_with_incoming_shutdown(incoming, async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(RunningFakePlane {
            url,
            audience,
            shutdown: Some(shutdown),
        })
    }
}

/// A started fake plane; dropping it shuts the server down.
#[derive(Debug)]
pub struct RunningFakePlane {
    url: String,
    audience: String,
    shutdown: Option<oneshot::Sender<()>>,
}

impl RunningFakePlane {
    /// The URL to connect to: `http://127.0.0.1:<port>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The audience `Register` answers and `Authenticate` checks `aud` against.
    pub fn audience(&self) -> &str {
        &self.audience
    }
}

impl Drop for RunningFakePlane {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            // The server may have stopped already, which leaves nothing to do.
            let _ = shutdown.send(());
        }
    }
}

/// The served fake: its fixed settings and its state.
struct Plane {
    project: String,
    repositories: Vec<ProjectRepository>,
    audience: String,
    max_blob_bytes: u64,
    access_token_lifetime: Duration,
    state: Mutex<State>,
}

/// Everything the fake remembers between calls.
#[derive(Default)]
struct State {
    /// Registration tokens by value, with their expiry.
    registration_tokens: HashMap<String, SystemTime>,
    /// Registered runners' Ed25519 public keys, by runner id.
    runners: HashMap<String, [u8; 32]>,
    /// The `jti`s of every accepted client assertion.
    jtis: HashSet<String>,
    /// Access tokens by value.
    access_tokens: HashMap<String, AccessToken>,
    /// Stored blobs by sha256.
    blobs: HashMap<String, Blob>,
    /// The number of runners registered, which numbers the next runner id.
    runner_count: u64,
    /// The number of access tokens minted, which numbers the next token.
    access_token_count: u64,
}

/// A minted access token.
struct AccessToken {
    runner_id: String,
    expires_at: SystemTime,
}

/// A stored blob.
struct Blob {
    media_type: String,
    bytes: Vec<u8>,
}

/// The claims `Authenticate` reads itself; `jsonwebtoken` checks `iss`, `sub`,
/// `aud` and `exp`. Every field is required, so a missing one fails the decode.
#[derive(Deserialize)]
struct Claims {
    iat: u64,
    exp: u64,
    jti: String,
}

/// The one claim read before the key is known.
#[derive(Deserialize)]
struct Subject {
    sub: String,
}

impl Plane {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runner id of the request's bearer access token.
    fn bearer<T>(&self, request: &Request<T>) -> Result<String, Status> {
        let token = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or_else(|| Status::unauthenticated("no bearer access token"))?;
        match self.lock().access_tokens.get(token) {
            Some(access) if SystemTime::now() < access.expires_at => Ok(access.runner_id.clone()),
            _ => Err(Status::unauthenticated("unknown or expired access token")),
        }
    }

    /// Checks a client assertion as design §9.2 states and returns its runner
    /// id, recording its `jti`.
    fn verify_assertion(&self, assertion: &str) -> Result<String, Status> {
        let refused = || Status::unauthenticated("the client assertion is refused");

        let mut peek = Validation::new(Algorithm::EdDSA);
        peek.insecure_disable_signature_validation();
        peek.validate_aud = false;
        peek.validate_exp = false;
        peek.set_required_spec_claims::<&str>(&[]);
        let sub = jsonwebtoken::decode::<Subject>(assertion, &DecodingKey::from_secret(&[]), &peek)
            .map_err(|_| refused())?
            .claims
            .sub;
        let key = self.lock().runners.get(&sub).copied().ok_or_else(refused)?;

        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.leeway = CLOCK_SKEW.as_secs();
        validation.set_audience(&[&self.audience]);
        validation.set_issuer(&[&sub]);
        validation.sub = Some(sub.clone());
        validation.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        let claims =
            jsonwebtoken::decode::<Claims>(assertion, &DecodingKey::from_ed_der(&key), &validation)
                .map_err(|_| refused())?
                .claims;

        let lifetime_ok = claims
            .exp
            .checked_sub(claims.iat)
            .is_some_and(|lifetime| lifetime <= MAX_ASSERTION_LIFETIME.as_secs());
        let iat_ok = unix_now().abs_diff(claims.iat) <= CLOCK_SKEW.as_secs();
        if !lifetime_ok || !iat_ok || claims.jti.is_empty() {
            return Err(refused());
        }
        if !self.lock().jtis.insert(claims.jti) {
            return Err(refused());
        }
        Ok(sub)
    }
}

#[tonic::async_trait]
impl RunnerService for Plane {
    async fn register(
        &self,
        request: Request<RegisterRequest>,
    ) -> Result<Response<RegisterResponse>, Status> {
        let request = received(request.into_inner())?;
        let key: [u8; 32] = request.public_key.as_slice().try_into().map_err(|_| {
            Status::failed_precondition("public_key is not a 32-byte Ed25519 public key")
        })?;
        let token = secret(&request.registration_token);
        let mut state = self.lock();
        let valid = state
            .registration_tokens
            .get(token)
            .is_some_and(|&expires_at| SystemTime::now() < expires_at);
        if !valid {
            return Err(Status::unauthenticated(
                "unknown or expired registration token",
            ));
        }
        state.runner_count += 1;
        let runner_id = format!("runner-{}", state.runner_count);
        state.runners.insert(runner_id.clone(), key);
        Ok(Response::new(RegisterResponse {
            runner_id,
            project: self.project.clone(),
            default_tags: Vec::new(),
            audience: self.audience.clone(),
            repositories: self.repositories.clone(),
        }))
    }

    async fn authenticate(
        &self,
        request: Request<AuthenticateRequest>,
    ) -> Result<Response<AuthenticateResponse>, Status> {
        let request = received(request.into_inner())?;
        if request.client_assertion_type != ASSERTION_TYPE {
            return Err(Status::unauthenticated(format!(
                "client_assertion_type is not {ASSERTION_TYPE}"
            )));
        }
        let runner_id = self.verify_assertion(secret(&request.client_assertion))?;
        let expires_at = SystemTime::now() + self.access_token_lifetime;
        let mut state = self.lock();
        state.access_token_count += 1;
        let token = format!("fake-access-{}", state.access_token_count);
        state.access_tokens.insert(
            token.clone(),
            AccessToken {
                runner_id,
                expires_at,
            },
        );
        Ok(Response::new(AuthenticateResponse {
            access_token: Some(Secret { value: token }),
            expires_at: Some(expires_at.into()),
        }))
    }

    type ConnectStream = tokio_stream::Empty<Result<ConnectResponse, Status>>;

    async fn connect(
        &self,
        request: Request<Streaming<ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        self.bearer(&request)?;
        Err(Status::unimplemented(
            "the fake plane does not serve Connect yet",
        ))
    }

    async fn stat_blobs(
        &self,
        request: Request<StatBlobsRequest>,
    ) -> Result<Response<StatBlobsResponse>, Status> {
        self.bearer(&request)?;
        let request = received(request.into_inner())?;
        let state = self.lock();
        let missing = request
            .sha256
            .into_iter()
            .filter(|sha256| !state.blobs.contains_key(sha256))
            .collect();
        Ok(Response::new(StatBlobsResponse { missing }))
    }

    async fn put_blob(
        &self,
        request: Request<Streaming<PutBlobRequest>>,
    ) -> Result<Response<PutBlobResponse>, Status> {
        use put_blob_request::Part;

        self.bearer(&request)?;
        let mut parts = request.into_inner();
        let header = match next_part(&mut parts).await? {
            Some(Part::Header(header)) => header,
            Some(Part::Chunk(_)) => {
                return Err(Status::failed_precondition(
                    "PutBlob starts with a chunk, not a header",
                ));
            }
            None => return Err(Status::failed_precondition("PutBlob sent no header")),
        };
        if header.size > self.max_blob_bytes {
            return Err(too_large(self.max_blob_bytes));
        }
        let mut hasher = Sha256::new();
        let mut bytes = Vec::new();
        while let Some(part) = next_part(&mut parts).await? {
            let chunk = match part {
                Part::Chunk(chunk) => chunk,
                Part::Header(_) => {
                    return Err(Status::failed_precondition("PutBlob sent a second header"));
                }
            };
            if (bytes.len() + chunk.len()) as u64 > self.max_blob_bytes {
                return Err(too_large(self.max_blob_bytes));
            }
            hasher.update(&chunk);
            bytes.extend_from_slice(&chunk);
        }
        let size = bytes.len() as u64;
        if size != header.size {
            return Err(Status::data_loss(format!(
                "PutBlob sent {size} bytes, not the {} its header declares",
                header.size
            )));
        }
        if lower_hex(&hasher.finalize()) != header.sha256 {
            return Err(Status::data_loss(
                "the blob's bytes do not hash to its header's sha256",
            ));
        }
        self.lock()
            .blobs
            .entry(header.sha256.clone())
            .or_insert(Blob {
                media_type: header.media_type,
                bytes,
            });
        Ok(Response::new(PutBlobResponse {
            sha256: header.sha256,
            size,
        }))
    }

    type GetBlobStream = tokio_stream::Iter<std::vec::IntoIter<Result<GetBlobResponse, Status>>>;

    async fn get_blob(
        &self,
        request: Request<GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        use get_blob_response::Part;

        self.bearer(&request)?;
        let request = received(request.into_inner())?;
        let state = self.lock();
        let blob = state
            .blobs
            .get(&request.sha256)
            .ok_or_else(|| Status::not_found("the plane holds no blob with that sha256"))?;
        let header = GetBlobHeader {
            sha256: request.sha256.clone(),
            size: blob.bytes.len() as u64,
            media_type: blob.media_type.clone(),
        };
        let parts: Vec<_> = std::iter::once(Part::Header(header))
            .chain(
                blob.bytes
                    .chunks(CHUNK_BYTES)
                    .map(|chunk| Part::Chunk(chunk.to_vec())),
            )
            .map(|part| Ok(GetBlobResponse { part: Some(part) }))
            .collect();
        Ok(Response::new(tokio_stream::iter(parts)))
    }
}

/// `message`, accepted by its receive check, or `FAILED_PRECONDITION`
/// (design §11.3).
fn received<M: Receive<Error = ReceiveError>>(message: M) -> Result<M, Status> {
    message
        .receive()
        .map_err(|error| Status::failed_precondition(error.to_string()))
}

/// The value of a received `Secret`, which the receive checks have found
/// present.
fn secret(secret: &Option<Secret>) -> &str {
    secret.as_ref().map_or("", |secret| secret.value.as_str())
}

/// The next part of a `PutBlob` stream, receive-checked, or `None` at its end.
async fn next_part(
    parts: &mut Streaming<PutBlobRequest>,
) -> Result<Option<put_blob_request::Part>, Status> {
    match parts.message().await? {
        // The receive check refuses a message without a part, so `part` is set.
        Some(message) => Ok(received(message)?.part),
        None => Ok(None),
    }
}

fn too_large(max_blob_bytes: u64) -> Status {
    Status::resource_exhausted(format!("the blob is larger than {max_blob_bytes} bytes"))
}

/// `bytes` as lowercase hex, the form of every sha256 in the protocol.
fn lower_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The current Unix time in whole seconds.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
