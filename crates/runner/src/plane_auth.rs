//! The runner's access tokens (design §9.2, §9.4): client assertions signed with the key `join`
//! stored, the `Authenticate` call that exchanges one for an access token, and the token's refresh.
//!
//! [`RunnerIdentity`] reads a joined runner directory and signs the assertions: `EdDSA` JWTs whose
//! `iss` and `sub` are the runner id and whose `aud` is the audience `Register` answered, living
//! [`ASSERTION_LIFETIME`] from the machine's wall time, each with a random `jti`.
//!
//! [`TokenSource`] holds the access token and refreshes it when a caller asks for it and less than
//! [`REFRESH_MARGIN`] remains, with no background task:
//!
//! - All callers share one refresh: whoever waited for one takes its outcome.
//! - A refresh that fails while the held token is still valid leaves the callers that token, with
//!   a warning logged. While a valid token is held, two refreshes start at least
//!   [`REFRESH_PAUSE`] apart.
//! - What remains of a token is the smaller of two measures: its expiry minus the wall time, and
//!   its lifetime at receipt minus the monotonic time since. A wall clock set back therefore never
//!   prolongs a token, and one set forward, or a suspension, is noticed.
//!
//! The token, the assertion and the private key appear in no log line, no `Debug` output and no
//! error. An [`AuthError`] keeps only the status code of a refusal, because the plane's message
//! could repeat what it was sent.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_config::RunnerConfig;
use mintswarm_proto::check::Receive;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::{ASSERTION_TYPE, AuthenticateRequest, AuthenticateResponse};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::Ed25519KeyPair;
use serde_json::json;
use tokio::sync::Mutex;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;
use tokio_rustls::rustls::pki_types::pem::{self, PemObject as _};
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::Channel;
use tonic::{Code, Request};

use crate::runner_dir::{self, RunnerDirError};

/// How long a client assertion lives, from its `iat` to its `exp`: the longest the plane accepts.
pub const ASSERTION_LIFETIME: Duration = Duration::from_secs(300);

/// A token with less than this left is refreshed.
pub const REFRESH_MARGIN: Duration = Duration::from_secs(20 * 60);

/// The shortest time between the starts of two refreshes while the held token is valid.
pub const REFRESH_PAUSE: Duration = Duration::from_secs(60);

/// The longest a refresh waits for the plane's answer to `Authenticate`, unless
/// [`TokenSource::with_timeout`] says otherwise.
pub const AUTHENTICATE_TIMEOUT: Duration = Duration::from_secs(10);

/// The JOSE header of every client assertion.
const ASSERTION_HEADER: &str = r#"{"alg":"EdDSA","typ":"JWT"}"#;

/// How many random bytes a `jti` encodes.
const JTI_BYTES: usize = 16;

/// The two clocks that measure what remains of a token.
pub trait Clock: Send + Sync + 'static {
    /// The wall time, which may be set back or forward.
    fn wall(&self) -> SystemTime;

    /// The monotonic time, which never goes back and may not count a suspension.
    fn monotonic(&self) -> Instant;
}

impl<C: Clock + ?Sized> Clock for Arc<C> {
    fn wall(&self) -> SystemTime {
        (**self).wall()
    }

    fn monotonic(&self) -> Instant {
        (**self).monotonic()
    }
}

/// The machine's own clocks.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn wall(&self) -> SystemTime {
        SystemTime::now()
    }

    fn monotonic(&self) -> Instant {
        Instant::now()
    }
}

/// Why a runner's identity could not be read. No variant holds any of the key file's text.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// The directory's `runner.yaml` could not be read.
    #[error(transparent)]
    RunnerDir(#[from] RunnerDirError),
    /// `runner.yaml` lacks a key that `join` writes from the plane's `Register`.
    #[error(
        "{yaml} has no {0}: this directory is not registered with a plane; join one with \
         `mintswarm-runner join <connection string>`",
        yaml = runner_dir::RUNNER_YAML
    )]
    NotRegistered(&'static str),
    /// The key file could not be read.
    #[error("cannot read the runner's key {}", .path.display())]
    KeyFile {
        /// The key file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The key file holds no Ed25519 key as PKCS#8 in PEM. It carries no source, because a PEM
    /// error quotes the line it fails on.
    #[error("the runner's key {} is not an Ed25519 key as PKCS#8 in PEM", .0.display())]
    Key(PathBuf),
}

/// Why no access token could be had. No variant holds a credential or the plane's status message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The system gave no random bytes for an assertion's `jti`.
    #[error("cannot draw the random id of a client assertion")]
    Random,
    /// `Authenticate` answered `UNAUTHENTICATED`.
    #[error(
        "the plane refused the runner's client assertion: it does not know the runner or its key, \
         or this machine's clock is wrong; check the clock"
    )]
    Refused,
    /// `Authenticate` failed with another status.
    #[error("Authenticate failed with {0:?}")]
    Failed(Code),
    /// The answer holds no access token, as a development plane's does.
    #[error(
        "the plane's answer to Authenticate holds no access token: a development plane gives \
         none, so connect to one from a bare runner directory, not a joined one"
    )]
    NoToken,
    /// The answer fails its receive check, or holds a value the runner cannot use.
    #[error("the plane's answer to Authenticate is malformed: {0}")]
    Malformed(String),
    /// The access token had no time left when it arrived.
    #[error(
        "the plane's access token had expired when it arrived: this machine's clock or the \
         plane's is wrong; check the clocks"
    )]
    AlreadyExpired,
    /// The plane did not answer within the timeout.
    #[error("the plane did not answer Authenticate within {} s", .0.as_secs_f64())]
    Timeout(Duration),
}

/// Who a joined runner is to its plane: its runner id, its audience and its private key. Its
/// `Debug` never shows the key.
pub struct RunnerIdentity {
    runner_id: String,
    audience: String,
    key: Ed25519KeyPair,
}

impl std::fmt::Debug for RunnerIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerIdentity")
            .field("runner_id", &self.runner_id)
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

impl RunnerIdentity {
    /// Read the identity [`crate::join::join`] wrote into the runner directory `dir`: `runner_id`
    /// and `audience` from `runner.yaml`, and the key from [`runner_dir::KEY_FILE`].
    pub fn read(dir: &Path) -> Result<RunnerIdentity, IdentityError> {
        let config = runner_dir::read_config(dir)?;
        let registered = |value: Option<&str>, key| {
            value
                .map(str::to_owned)
                .ok_or(IdentityError::NotRegistered(key))
        };
        let runner_id = registered(config.runner_id(), RunnerConfig::RUNNER_ID)?;
        let audience = registered(config.audience(), RunnerConfig::AUDIENCE)?;
        let path = dir.join(runner_dir::KEY_FILE);
        let der = match PrivatePkcs8KeyDer::from_pem_file(&path) {
            Ok(der) => der,
            Err(pem::Error::Io(source)) => return Err(IdentityError::KeyFile { path, source }),
            Err(_) => return Err(IdentityError::Key(path)),
        };
        let key = Ed25519KeyPair::from_pkcs8(der.secret_pkcs8_der())
            .map_err(|_| IdentityError::Key(path))?;
        Ok(RunnerIdentity {
            runner_id,
            audience,
            key,
        })
    }

    /// A new client assertion, stamped with the machine's wall time.
    fn assertion(&self) -> Result<Secret, AuthError> {
        let mut jti = [0; JTI_BYTES];
        SystemRandom::new()
            .fill(&mut jti)
            .map_err(|_| AuthError::Random)?;
        // A wall clock before 1970 gives 0, which the plane refuses like any other wrong time.
        let iat = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let claims = json!({
            "iss": self.runner_id,
            "sub": self.runner_id,
            "aud": self.audience,
            "iat": iat,
            "exp": iat + ASSERTION_LIFETIME.as_secs(),
            "jti": URL_SAFE_NO_PAD.encode(jti),
        });
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(ASSERTION_HEADER),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self.key.sign(signed.as_bytes());
        Ok(Secret {
            value: format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref())),
        })
    }
}

/// An access token. Its `Debug` never shows the token.
#[derive(Clone, Debug)]
pub struct AccessToken {
    secret: Secret,
    /// `Bearer <token>`, marked sensitive, so its `Debug` and HTTP/2's header table hide it.
    bearer: MetadataValue<Ascii>,
}

impl AccessToken {
    /// The bare token, as `Reauthenticate` carries it.
    pub fn secret(&self) -> &Secret {
        &self.secret
    }

    /// `Bearer <token>`, as the `authorization` metadata carries it, marked sensitive.
    pub fn bearer(&self) -> &MetadataValue<Ascii> {
        &self.bearer
    }
}

/// One reading of both clocks.
#[derive(Clone, Copy)]
struct Reading {
    monotonic: Instant,
    wall: SystemTime,
}

impl Reading {
    /// Reads the monotonic clock first: time that passes between the two readings then shortens
    /// what remains of a token and never lengthens it.
    fn take(clock: &dyn Clock) -> Reading {
        let monotonic = clock.monotonic();
        let wall = clock.wall();
        Reading { monotonic, wall }
    }
}

/// A received access token with what its remaining time is measured from.
struct Held {
    token: AccessToken,
    expires_at: SystemTime,
    /// The monotonic time at receipt.
    received: Instant,
    /// What remained at receipt.
    lifetime: Duration,
}

impl Held {
    /// Check the answer to an `Authenticate` sent after the reading `before` and ended before the
    /// reading `after`.
    ///
    /// The wall time at receipt is the later of `after`'s and `before`'s plus the monotonic time
    /// the call took: the first counts a suspension during the call, and the second undoes a wall
    /// clock set back during it.
    fn receive(
        answer: AuthenticateResponse,
        before: Reading,
        after: Reading,
    ) -> Result<Held, AuthError> {
        if answer
            .access_token
            .as_ref()
            .is_none_or(|token| token.value.is_empty())
        {
            return Err(AuthError::NoToken);
        }
        let answer = answer
            .receive()
            .map_err(|error| AuthError::Malformed(error.to_string()))?;
        let (Some(secret), Some(expires_at)) = (answer.access_token, answer.expires_at) else {
            return Err(AuthError::Malformed(
                "it lacks a token or its expiry".to_owned(),
            ));
        };
        let expires_at = SystemTime::try_from(expires_at)
            .map_err(|_| AuthError::Malformed("expires_at is not a valid time".to_owned()))?;
        let mut bearer: MetadataValue<Ascii> =
            format!("Bearer {}", secret.value).parse().map_err(|_| {
                AuthError::Malformed("access_token is not a valid header value".to_owned())
            })?;
        bearer.set_sensitive(true);

        let took = after.monotonic.saturating_duration_since(before.monotonic);
        let received_at = before
            .wall
            .checked_add(took)
            .map_or(after.wall, |wall| wall.max(after.wall));
        let lifetime = expires_at.duration_since(received_at).unwrap_or_default();
        if lifetime.is_zero() {
            return Err(AuthError::AlreadyExpired);
        }
        Ok(Held {
            token: AccessToken { secret, bearer },
            expires_at,
            received: after.monotonic,
            lifetime,
        })
    }

    /// What remains of the token at `now`, the smaller of the two measures; zero once it expired.
    fn left(&self, now: Reading) -> Duration {
        let by_wall = self.expires_at.duration_since(now.wall).unwrap_or_default();
        let age = now.monotonic.saturating_duration_since(self.received);
        by_wall.min(self.lifetime.saturating_sub(age))
    }

    /// Whether the token can still be used at `now`.
    fn is_valid(&self, now: Reading) -> bool {
        !self.left(now).is_zero()
    }
}

/// What the callers of a [`TokenSource`] share.
#[derive(Default)]
struct State {
    held: Option<Held>,
    /// When the last refresh started, whether or not it finished.
    started: Option<Instant>,
    /// Why the last finished refresh failed; `None` when it succeeded.
    failure: Option<AuthError>,
}

impl State {
    /// Whether the last refresh started less than [`REFRESH_PAUSE`] before `now`.
    fn is_paused(&self, now: Reading) -> bool {
        self.started
            .is_some_and(|started| now.monotonic.saturating_duration_since(started) < REFRESH_PAUSE)
    }
}

/// Serves a joined runner's access token, calling `Authenticate` when a new one is due; the
/// module docs give the rules. Its `Debug` shows the identity's and never a token.
pub struct TokenSource {
    identity: Arc<RunnerIdentity>,
    channel: Channel,
    clock: Box<dyn Clock>,
    timeout: Duration,
    /// Held across the `Authenticate` call, so that only one runs at a time.
    state: Mutex<State>,
    /// How many refreshes have finished. It is raised only under `state`'s lock and read before
    /// taking it, so a caller knows whether one finished while it waited.
    finished: AtomicU64,
}

impl std::fmt::Debug for TokenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSource")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl TokenSource {
    /// A source that holds no token yet. `channel` leads to the plane `identity` is registered
    /// with, and `clock` measures what remains of a token; assertions are always stamped with the
    /// machine's wall time.
    pub fn new(
        identity: impl Into<Arc<RunnerIdentity>>,
        channel: Channel,
        clock: impl Clock,
    ) -> TokenSource {
        TokenSource {
            identity: identity.into(),
            channel,
            clock: Box::new(clock),
            timeout: AUTHENTICATE_TIMEOUT,
            state: Mutex::default(),
            finished: AtomicU64::new(0),
        }
    }

    /// Wait at most `timeout` for an answer, in place of [`AUTHENTICATE_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> TokenSource {
        self.timeout = timeout;
        self
    }

    /// The current access token, refreshed first when it is due.
    ///
    /// It fails only when no valid token is left. The next call then tries again at once: pacing
    /// is the caller's. Dropping the future while it refreshes leaves the source usable.
    pub async fn token(&self) -> Result<AccessToken, AuthError> {
        let finished = self.finished.load(Ordering::Acquire);
        let mut state = self.state.lock().await;
        let before = Reading::take(&*self.clock);
        let shared = self.finished.load(Ordering::Acquire) != finished;
        if let Some(held) = &state.held
            && held.is_valid(before)
            && (held.left(before) >= REFRESH_MARGIN || shared || state.is_paused(before))
        {
            return Ok(held.token.clone());
        }
        if shared && let Some(error) = &state.failure {
            return Err(error.clone());
        }

        // Recorded before the call, so that the pause holds when this future is dropped in it.
        state.started = Some(before.monotonic);
        let answer = self.authenticate().await;
        let after = Reading::take(&*self.clock);
        let result = match answer.and_then(|answer| Held::receive(answer, before, after)) {
            Ok(held) => {
                let token = held.token.clone();
                state.held = Some(held);
                state.failure = None;
                Ok(token)
            }
            Err(error) => {
                state.failure = Some(error.clone());
                match &state.held {
                    Some(held) if held.is_valid(after) => {
                        tracing::warn!(
                            %error,
                            "cannot refresh the access token; using the held one while it is valid"
                        );
                        Ok(held.token.clone())
                    }
                    _ => Err(error),
                }
            }
        };
        self.finished.fetch_add(1, Ordering::Release);
        result
    }

    /// Set `request`'s `authorization` metadata to `Bearer` and the current access token, which
    /// [`TokenSource::token`] refreshes first when it is due.
    pub async fn authorise<T>(&self, request: &mut Request<T>) -> Result<(), AuthError> {
        let token = self.token().await?;
        request.metadata_mut().insert("authorization", token.bearer);
        Ok(())
    }

    /// Call `Authenticate` once with a new assertion, within the timeout.
    async fn authenticate(&self) -> Result<AuthenticateResponse, AuthError> {
        let request = AuthenticateRequest {
            client_assertion_type: ASSERTION_TYPE.to_owned(),
            client_assertion: Some(self.identity.assertion()?),
        };
        let mut client = RunnerServiceClient::new(self.channel.clone());
        match tokio::time::timeout(self.timeout, client.authenticate(request)).await {
            Ok(Ok(response)) => Ok(response.into_inner()),
            Ok(Err(status)) => Err(match status.code() {
                Code::Unauthenticated => AuthError::Refused,
                code => AuthError::Failed(code),
            }),
            Err(_) => Err(AuthError::Timeout(self.timeout)),
        }
    }
}
