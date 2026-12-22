//! The runner's access-token client against the fake plane, and against a scripted plane that
//! counts the `Authenticate` calls, answers them as a test says and can hold an answer back: the
//! assertions, the bearer metadata, the refresh on a test clock with both of its readings, the
//! callers that share a refresh or are dropped in one, and the secrets kept out of every output.
//!
//! Each test joins its runner directory to its plane with `join::join`, so the client reads the
//! files a join writes. The tests run on the current-thread runtime, so a future polled once has
//! run up to its first wait.

#![cfg(test)]

use std::collections::VecDeque;
use std::fmt;
use std::future::{Future, poll_fn};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::plane::FakePlane;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use mintswarm_proto::runner::v1::{
    ASSERTION_TYPE, AuthenticateRequest, AuthenticateResponse, ConnectRequest, ConnectResponse,
    GetBlobRequest, GetBlobResponse, ProjectRepository, PutBlobRequest, PutBlobResponse,
    RegisterRequest, RegisterResponse, StatBlobsRequest, StatBlobsResponse,
};
use mintswarm_runner::join::{self, ConnectionString};
use mintswarm_runner::plane_auth::{
    AccessToken, AuthError, Clock, IdentityError, RunnerIdentity, SystemClock, TokenSource,
};
use mintswarm_runner::plane_channel::{self, Trust};
use mintswarm_runner::runner_dir;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::server::TcpIncoming;
use tonic::transport::{Channel, Server};
use tonic::{Code, Request, Response, Status, Streaming};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// The registration token of the joins.
const REGISTRATION: &str = "plane-auth-test-registration-token";

/// The audience the scripted plane answers.
const AUDIENCE: &str = "https://plane.test/scripted";

/// The longest a test waits for the scripted plane.
const WAIT: Duration = Duration::from_secs(10);

const MS: Duration = Duration::from_millis(1);

const fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

const fn minutes(count: u64) -> Duration {
    Duration::from_secs(60 * count)
}

/// A clock a test moves. Clones share the readings.
#[derive(Clone)]
struct TestClock(Arc<Mutex<(Instant, SystemTime)>>);

impl TestClock {
    fn new(wall: SystemTime) -> TestClock {
        TestClock(Arc::new(Mutex::new((Instant::now(), wall))))
    }

    /// Time passes: both readings move forward.
    fn advance(&self, by: Duration) {
        let mut readings = self.0.lock().unwrap();
        readings.0 += by;
        readings.1 += by;
    }

    /// The wall clock alone is set back.
    fn set_back(&self, by: Duration) {
        self.0.lock().unwrap().1 -= by;
    }

    /// The wall clock alone is set forward, as a suspension the monotonic clock misses looks too.
    fn set_forward(&self, by: Duration) {
        self.0.lock().unwrap().1 += by;
    }
}

impl Clock for TestClock {
    fn wall(&self) -> SystemTime {
        self.0.lock().unwrap().1
    }

    fn monotonic(&self) -> Instant {
        self.0.lock().unwrap().0
    }
}

type Answer = Result<AuthenticateResponse, Status>;

/// One scripted answer to `Authenticate`, made from the request.
struct Step {
    answer: Box<dyn FnOnce(&AuthenticateRequest) -> Answer + Send>,
    /// When set, the answer is held until the test sends on the other end.
    release: Option<oneshot::Receiver<()>>,
}

/// A plane that answers `Register` and `StatBlobs`, and `Authenticate` from a script. Clones
/// share everything.
#[derive(Clone, Default)]
struct Scripted {
    script: Arc<Mutex<VecDeque<Step>>>,
    requests: Arc<Mutex<Vec<AuthenticateRequest>>>,
    public_key: Arc<Mutex<Vec<u8>>>,
    /// The `authorization` metadata of each `StatBlobs`.
    bearers: Arc<Mutex<Vec<String>>>,
    arrived: watch::Sender<usize>,
}

impl Scripted {
    fn push(
        &self,
        release: Option<oneshot::Receiver<()>>,
        answer: impl FnOnce(&AuthenticateRequest) -> Answer + Send + 'static,
    ) {
        self.script.lock().unwrap().push_back(Step {
            answer: Box::new(answer),
            release,
        });
    }

    /// Answer the next call with `answer`.
    fn answer(&self, answer: Answer) {
        self.push(None, move |_| answer);
    }

    /// Answer the next call with `answer`, once the sender is used.
    fn hold(&self, answer: Answer) -> oneshot::Sender<()> {
        let (release, held) = oneshot::channel();
        self.push(Some(held), move |_| answer);
        release
    }

    /// How many `Authenticate` calls arrived.
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// Wait until `count` calls have arrived.
    async fn arrived(&self, count: usize) {
        let mut arrived = self.arrived.subscribe();
        tokio::time::timeout(WAIT, arrived.wait_for(|seen| *seen >= count))
            .await
            .expect("the call arrives in time")
            .unwrap();
    }

    /// The assertions received, in order.
    fn assertions(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.client_assertion.clone().unwrap().value)
            .collect()
    }
}

#[tonic::async_trait]
impl RunnerService for Scripted {
    async fn register(
        &self,
        request: Request<RegisterRequest>,
    ) -> Result<Response<RegisterResponse>, Status> {
        *self.public_key.lock().unwrap() = request.into_inner().public_key;
        Ok(Response::new(RegisterResponse {
            runner_id: "scripted-runner".to_owned(),
            project: "acme".to_owned(),
            audience: AUDIENCE.to_owned(),
            repositories: vec![repository()],
            ..RegisterResponse::default()
        }))
    }

    async fn authenticate(
        &self,
        request: Request<AuthenticateRequest>,
    ) -> Result<Response<AuthenticateResponse>, Status> {
        let request = request.into_inner();
        let step = self.script.lock().unwrap().pop_front();
        self.requests.lock().unwrap().push(request.clone());
        self.arrived.send_modify(|count| *count += 1);
        let Some(step) = step else {
            return Err(Status::internal("no answer is scripted for this call"));
        };
        if let Some(release) = step.release {
            let _ = release.await;
        }
        (step.answer)(&request).map(Response::new)
    }

    type ConnectStream = UnboundedReceiverStream<Result<ConnectResponse, Status>>;

    async fn connect(
        &self,
        _: Request<Streaming<ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        Err(Status::unimplemented("scripted"))
    }

    async fn stat_blobs(
        &self,
        request: Request<StatBlobsRequest>,
    ) -> Result<Response<StatBlobsResponse>, Status> {
        let bearer = request.metadata().get("authorization").unwrap();
        let bearer = bearer.to_str().unwrap().to_owned();
        self.bearers.lock().unwrap().push(bearer);
        Ok(Response::new(StatBlobsResponse::default()))
    }

    async fn put_blob(
        &self,
        _: Request<Streaming<PutBlobRequest>>,
    ) -> Result<Response<PutBlobResponse>, Status> {
        Err(Status::unimplemented("scripted"))
    }

    type GetBlobStream = UnboundedReceiverStream<Result<GetBlobResponse, Status>>;

    async fn get_blob(
        &self,
        _: Request<GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        Err(Status::unimplemented("scripted"))
    }
}

fn repository() -> ProjectRepository {
    ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@example.com:acme/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }
}

/// An answer with the token `value`, expiring at `expires_at`.
fn token(value: &str, expires_at: SystemTime) -> Answer {
    Ok(AuthenticateResponse {
        access_token: Some(Secret {
            value: value.to_owned(),
        }),
        expires_at: Some(expires_at.into()),
    })
}

fn unavailable() -> Answer {
    Err(Status::unavailable("scripted"))
}

/// A fresh, empty directory `runner` in a temporary directory.
fn empty_dir() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::create_dir(&dir).unwrap();
    (tmp, dir)
}

/// A runner directory joined to the plane at `url`.
async fn joined(url: &str) -> (TempDir, PathBuf) {
    let (tmp, dir) = empty_dir();
    let payload = json!({"url": url, "token": REGISTRATION}).to_string();
    let connection = format!("{}{}", join::PREFIX, URL_SAFE_NO_PAD.encode(payload));
    let connection = ConnectionString::decode(&connection).unwrap();
    join::join(&dir, &connection).await.unwrap();
    (tmp, dir)
}

async fn channel(url: &str) -> Channel {
    let connected = plane_channel::connect(url, Trust::WebRoots).await;
    connected.unwrap().channel
}

/// A scripted plane, a runner directory joined to it, and a token source on a test clock.
struct Fixture {
    plane: Scripted,
    clock: TestClock,
    source: TokenSource,
    dir: PathBuf,
    url: String,
    _tmp: TempDir,
}

impl Fixture {
    async fn new() -> Fixture {
        let plane = Scripted::default();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(
            Server::builder()
                .add_service(RunnerServiceServer::new(plane.clone()))
                .serve_with_incoming(TcpIncoming::from(listener)),
        );
        let (tmp, dir) = joined(&url).await;
        let clock = TestClock::new(SystemTime::now());
        let identity = RunnerIdentity::read(&dir).unwrap();
        let source = TokenSource::new(identity, channel(&url).await, clock.clone());
        Fixture {
            plane,
            clock,
            source,
            dir,
            url,
            _tmp: tmp,
        }
    }

    /// A fixture whose source holds the token `one`, received now and living for `lifetime`.
    async fn holding(lifetime: Duration) -> Fixture {
        let fixture = Fixture::new().await;
        fixture.script_token("one", lifetime);
        fixture.serves("one", 1).await;
        fixture
    }

    /// Answer the next call with the token `value`, living for `lifetime` from now.
    fn script_token(&self, value: &str, lifetime: Duration) {
        self.plane
            .answer(token(value, self.clock.wall() + lifetime));
    }

    /// Check that the source serves `value`, and that `calls` calls were made in all.
    #[track_caller]
    fn serves(&self, value: &str, calls: usize) -> impl Future<Output = ()> {
        let caller = std::panic::Location::caller();
        async move {
            let served = self.source.token().await.map(|token| text(&token));
            assert_eq!(served.as_deref(), Ok(value), "at {caller}");
            assert_eq!(self.plane.calls(), calls, "at {caller}");
        }
    }
}

fn text(token: &AccessToken) -> String {
    token.secret().value.clone()
}

/// Poll `future` once and return what it gave.
async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

/// Drive `future`, which a held answer keeps from finishing, until `count` calls have arrived.
async fn drive_until_arrived<F: Future>(future: Pin<&mut F>, plane: &Scripted, count: usize) {
    tokio::select! {
        biased;
        _ = future => panic!("the future finished although its answer is held"),
        () = plane.arrived(count) => {}
    }
}

/// The JSON of the `index`th part of the JWT `assertion`.
fn part(assertion: &str, index: usize) -> Value {
    let part = assertion.split('.').nth(index).unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
}

#[tokio::test]
async fn assertions_carry_the_registered_claims() {
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(41));
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 2).await;

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let public_key = fixture.plane.public_key.lock().unwrap().clone();
    let public_key = UnparsedPublicKey::new(&ED25519, public_key);
    let mut ids = Vec::new();
    for assertion in fixture.plane.assertions() {
        assert_eq!(part(&assertion, 0), json!({"alg": "EdDSA", "typ": "JWT"}));
        let claims = part(&assertion, 1);
        assert_eq!(claims["iss"], "scripted-runner");
        assert_eq!(claims["sub"], "scripted-runner");
        assert_eq!(claims["aud"], AUDIENCE);
        let iat = claims["iat"].as_u64().unwrap();
        assert_eq!(claims["exp"].as_u64().unwrap() - iat, 300);
        // Stamped with the machine's wall time, although the test clock moved 41 minutes.
        assert!(now.as_secs().abs_diff(iat) <= 30, "{iat}");
        let jti = claims["jti"].as_str().unwrap().to_owned();
        assert_eq!(URL_SAFE_NO_PAD.decode(&jti).unwrap().len(), 16);
        ids.push(jti);
        assert_eq!(claims.as_object().unwrap().len(), 6);

        let (signed, signature) = assertion.rsplit_once('.').unwrap();
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        public_key
            .verify(signed.as_bytes(), &signature)
            .expect("signed with the registered key");
    }
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    for request in fixture.plane.requests.lock().unwrap().iter() {
        assert_eq!(request.client_assertion_type, ASSERTION_TYPE);
    }
}

fn fake_plane() -> FakePlane {
    FakePlane::new("acme", [repository()])
        .registration_token(REGISTRATION, SystemTime::now() + minutes(24 * 60))
}

#[tokio::test]
async fn a_call_through_the_client_carries_the_bearer_token() {
    let plane = fake_plane().start().await.unwrap();
    let (_tmp, dir) = joined(plane.url()).await;
    let channel = channel(plane.url()).await;
    let identity = RunnerIdentity::read(&dir).unwrap();
    let source = TokenSource::new(identity, channel.clone(), SystemClock);
    let mut client = RunnerServiceClient::new(channel);
    let request = || {
        Request::new(StatBlobsRequest {
            sha256: vec!["ab".repeat(32)],
        })
    };

    let refused = client.stat_blobs(request()).await.unwrap_err();
    assert_eq!(refused.code(), Code::Unauthenticated);

    let mut authorised = request();
    source.authorise(&mut authorised).await.unwrap();
    assert_eq!(
        authorised.metadata().get("authorization").unwrap(),
        "Bearer fake-access-1"
    );
    let answer = client.stat_blobs(authorised).await.unwrap().into_inner();
    assert_eq!(answer.missing, vec!["ab".repeat(32)]);
}

#[tokio::test]
async fn the_bearer_is_marked_sensitive() {
    let fixture = Fixture::holding(minutes(60)).await;
    let token = fixture.source.token().await.unwrap();
    assert!(token.bearer().is_sensitive());
    assert_eq!(token.bearer(), "Bearer one");
}

#[tokio::test]
async fn a_token_is_refreshed_below_twenty_minutes_and_not_before() {
    let plane = fake_plane().frozen_clock().start().await.unwrap();
    let (_tmp, dir) = joined(plane.url()).await;
    let clock = TestClock::new(plane.now());
    let identity = RunnerIdentity::read(&dir).unwrap();
    let source = TokenSource::new(identity, channel(plane.url()).await, clock.clone());
    assert_eq!(text(&source.token().await.unwrap()), "fake-access-1");

    // Exactly 20 minutes remain.
    clock.advance(minutes(40));
    plane.advance(minutes(40)).await;
    assert_eq!(text(&source.token().await.unwrap()), "fake-access-1");

    clock.advance(MS);
    plane.advance(MS).await;
    assert_eq!(text(&source.token().await.unwrap()), "fake-access-2");
    assert_eq!(text(&source.token().await.unwrap()), "fake-access-2");
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_valid_token() {
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(41));
    fixture.plane.answer(unavailable());
    fixture.serves("one", 2).await;
    fixture.serves("one", 2).await;
    fixture.clock.advance(seconds(60) - MS);
    fixture.serves("one", 2).await;
    fixture.clock.advance(MS);
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 3).await;

    // The held token expires while the failing answer is on its way: the caller that made the
    // call and the one that waited for it both get the error.
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(50));
    let release = fixture.plane.hold(unavailable());
    let mut first = pin!(fixture.source.token());
    let mut second = pin!(fixture.source.token());
    drive_until_arrived(first.as_mut(), &fixture.plane, 2).await;
    assert!(poll_once(second.as_mut()).await.is_pending());
    fixture.clock.advance(minutes(10));
    release.send(()).unwrap();
    let failed = AuthError::Failed(Code::Unavailable);
    assert_eq!(first.await.unwrap_err(), failed);
    assert_eq!(second.await.unwrap_err(), failed);
    assert_eq!(fixture.plane.calls(), 2);

    // With no valid token left there is no pause: the next caller tries again at once.
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 3).await;
}

/// Let eight callers wait for the one held answer `answer`, and return what each got.
async fn eight_callers(fixture: &Fixture, answer: Answer) -> Vec<Result<String, AuthError>> {
    let calls = fixture.plane.calls();
    let release = fixture.plane.hold(answer);
    let mut callers: Vec<_> = (0..8).map(|_| Box::pin(fixture.source.token())).collect();
    for caller in &mut callers {
        assert!(poll_once(caller.as_mut()).await.is_pending());
    }
    drive_until_arrived(callers[0].as_mut(), &fixture.plane, calls + 1).await;
    release.send(()).unwrap();
    let mut results = Vec::new();
    for caller in callers {
        results.push(caller.await.map(|token| text(&token)));
    }
    assert_eq!(fixture.plane.calls(), calls + 1, "one call for all eight");
    results
}

#[tokio::test]
async fn concurrent_callers_share_one_refresh() {
    // No token is held, and the call fails: all get its error.
    let fixture = Fixture::new().await;
    let failed = Err(AuthError::Failed(Code::Unavailable));
    let results = eight_callers(&fixture, unavailable()).await;
    assert_eq!(results, vec![failed; 8]);

    // No token is held, and the call succeeds. The token is so short-lived that it is due at
    // once, and still no waiting caller refreshes it again.
    let answer = token("one", fixture.clock.wall() + minutes(10));
    let results = eight_callers(&fixture, answer).await;
    assert_eq!(results, vec![Ok("one".to_owned()); 8]);

    // A valid token is held, and the call fails: all get the held token.
    fixture.clock.advance(minutes(2));
    let results = eight_callers(&fixture, unavailable()).await;
    assert_eq!(results, vec![Ok("one".to_owned()); 8]);
}

#[tokio::test]
async fn a_waiter_takes_the_outcome_of_a_slow_refresh() {
    // The failing refresh takes a minute, so its pause is over when it ends: the waiting caller
    // gets the held token because it waited, and makes no call of its own.
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(41));
    let release = fixture.plane.hold(unavailable());
    let mut first = pin!(fixture.source.token());
    let mut second = pin!(fixture.source.token());
    drive_until_arrived(first.as_mut(), &fixture.plane, 2).await;
    assert!(poll_once(second.as_mut()).await.is_pending());
    fixture.clock.advance(minutes(1));
    release.send(()).unwrap();
    assert_eq!(text(&first.await.unwrap()), "one");
    assert_eq!(text(&second.await.unwrap()), "one");
    assert_eq!(fixture.plane.calls(), 2);
}

#[tokio::test]
async fn a_success_clears_the_failure_before_it() {
    let fixture = Fixture::new().await;
    fixture.plane.answer(unavailable());
    let error = fixture.source.token().await.unwrap_err();
    assert_eq!(error, AuthError::Failed(Code::Unavailable));

    // The next refresh succeeds, and its token expires before the waiting caller runs: that
    // caller refreshes, and does not get the error of the first refresh.
    let expires_at = fixture.clock.wall() + seconds(30);
    let release = fixture.plane.hold(token("one", expires_at));
    let mut first = pin!(fixture.source.token());
    let mut second = pin!(fixture.source.token());
    drive_until_arrived(first.as_mut(), &fixture.plane, 2).await;
    assert!(poll_once(second.as_mut()).await.is_pending());
    release.send(()).unwrap();
    assert_eq!(text(&first.await.unwrap()), "one");
    fixture.clock.advance(seconds(30));
    fixture.script_token("two", minutes(60));
    assert_eq!(text(&second.await.unwrap()), "two");
    assert_eq!(fixture.plane.calls(), 3);
}

#[tokio::test]
async fn a_dropped_caller_does_not_block_the_next() {
    // With a valid token held: both a waiting and a new caller get it without another call.
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(45));
    let _held = fixture.plane.hold(unavailable());
    let mut waiting = pin!(fixture.source.token());
    {
        let mut dropped = Box::pin(fixture.source.token());
        drive_until_arrived(dropped.as_mut(), &fixture.plane, 2).await;
        assert!(poll_once(waiting.as_mut()).await.is_pending());
    }
    assert_eq!(text(&waiting.await.unwrap()), "one");
    fixture.serves("one", 2).await;
    // The pause counts from the start of the dropped refresh.
    fixture.clock.advance(seconds(60) - MS);
    fixture.serves("one", 2).await;
    fixture.clock.advance(MS);
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 3).await;

    // The held token expires within the pause a dropped refresh began: the next caller refreshes.
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(60) - seconds(30));
    let _held = fixture.plane.hold(unavailable());
    {
        let mut dropped = Box::pin(fixture.source.token());
        drive_until_arrived(dropped.as_mut(), &fixture.plane, 2).await;
    }
    fixture.serves("one", 2).await;
    fixture.clock.advance(seconds(30));
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 3).await;

    // On the very first refresh: a waiting caller makes its own call. One that is dropped while it
    // waits changes nothing.
    let fixture = Fixture::new().await;
    let _held = fixture.plane.hold(unavailable());
    fixture.script_token("one", minutes(60));
    let mut waiting = pin!(fixture.source.token());
    {
        let mut dropped = Box::pin(fixture.source.token());
        drive_until_arrived(dropped.as_mut(), &fixture.plane, 1).await;
        let mut dropped_waiting = Box::pin(fixture.source.token());
        assert!(poll_once(dropped_waiting.as_mut()).await.is_pending());
        assert!(poll_once(waiting.as_mut()).await.is_pending());
    }
    assert_eq!(text(&waiting.await.unwrap()), "one");
    assert_eq!(fixture.plane.calls(), 2);
}

#[tokio::test]
async fn a_moved_wall_clock_never_prolongs_a_token() {
    // Set back at minute 30: the token is due after minute 40 all the same.
    for back in [minutes(10), minutes(60)] {
        let fixture = Fixture::holding(minutes(60)).await;
        fixture.clock.advance(minutes(30));
        fixture.clock.set_back(back);
        fixture.serves("one", 1).await;
        fixture.clock.advance(minutes(10));
        fixture.serves("one", 1).await;
        fixture.clock.advance(MS);
        fixture.script_token("two", minutes(60));
        fixture.serves("two", 2).await;
    }

    // Set back at minute 30, with the next call at minute 61, when the wall clock shows minute 1:
    // the token has expired, so a failed refresh gives the error.
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(30));
    fixture.clock.set_back(minutes(60));
    fixture.clock.advance(minutes(31));
    fixture.plane.answer(unavailable());
    let error = fixture.source.token().await.unwrap_err();
    assert_eq!(error, AuthError::Failed(Code::Unavailable));
    assert_eq!(fixture.plane.calls(), 2);

    // Set back by 30 minutes during the first call, which takes 5: of the 60 minutes the token was
    // given at the call's start, 55 remain at its receipt.
    let fixture = Fixture::new().await;
    let expires_at = fixture.clock.wall() + minutes(60);
    let release = fixture.plane.hold(token("one", expires_at));
    let mut first = pin!(fixture.source.token());
    drive_until_arrived(first.as_mut(), &fixture.plane, 1).await;
    fixture.clock.advance(minutes(5));
    fixture.clock.set_back(minutes(30));
    release.send(()).unwrap();
    assert_eq!(text(&first.await.unwrap()), "one");
    fixture.clock.advance(minutes(35));
    fixture.serves("one", 1).await;
    fixture.clock.advance(MS);
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 2).await;

    // Suspended for 30 minutes during the first call, unseen by the monotonic clock, and the wall
    // clock set back by as much afterwards: 30 minutes remained at the receipt.
    let fixture = Fixture::new().await;
    let expires_at = fixture.clock.wall() + minutes(60);
    let release = fixture.plane.hold(token("one", expires_at));
    let mut first = pin!(fixture.source.token());
    drive_until_arrived(first.as_mut(), &fixture.plane, 1).await;
    fixture.clock.set_forward(minutes(30));
    release.send(()).unwrap();
    assert_eq!(text(&first.await.unwrap()), "one");
    fixture.clock.set_back(minutes(30));
    fixture.clock.advance(minutes(10));
    fixture.serves("one", 1).await;
    fixture.clock.advance(MS);
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 2).await;

    // Set forward by 41 minutes: the next call refreshes.
    let fixture = Fixture::holding(minutes(60)).await;
    fixture.clock.advance(minutes(1));
    fixture.serves("one", 1).await;
    fixture.clock.set_forward(minutes(41));
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 2).await;

    // Set forward past the expiry within the pause: the pause never serves an expired token.
    fixture.clock.set_forward(minutes(60));
    fixture.script_token("three", minutes(60));
    fixture.serves("three", 3).await;
}

#[tokio::test]
async fn a_short_lived_token_is_refreshed_at_most_once_a_minute() {
    let fixture = Fixture::holding(minutes(10)).await;
    fixture.serves("one", 1).await;
    // The pause runs on the monotonic clock: setting the wall clock does not end it.
    fixture.clock.set_forward(minutes(2));
    fixture.serves("one", 1).await;
    fixture.clock.set_back(minutes(4));
    fixture.clock.advance(seconds(60) - MS);
    fixture.serves("one", 1).await;
    fixture.clock.advance(MS);
    fixture.script_token("two", minutes(10));
    fixture.serves("two", 2).await;

    let fixture = Fixture::holding(seconds(30)).await;
    fixture.clock.advance(seconds(30) - MS);
    fixture.serves("one", 1).await;
    fixture.clock.advance(MS);
    fixture.script_token("two", minutes(60));
    fixture.serves("two", 2).await;
}

#[tokio::test]
async fn unusable_answers_are_refused() {
    let fixture = Fixture::new().await;
    let refusal = async || fixture.source.token().await.unwrap_err();

    fixture.script_token("expired", Duration::ZERO);
    assert_eq!(refusal().await, AuthError::AlreadyExpired);

    // The development plane's answer.
    fixture.plane.answer(Ok(AuthenticateResponse::default()));
    let error = refusal().await;
    assert!(
        matches!(&error, AuthError::Malformed(why) if why.contains("access_token")),
        "{error:?}"
    );

    fixture.script_token("not\na header value", minutes(60));
    let error = refusal().await;
    assert!(matches!(&error, AuthError::Malformed(_)), "{error:?}");
    assert!(!format!("{error} {error:?}").contains("a header value\""));
    assert!(!format!("{error} {error:?}").contains("not\\na"));

    let mut answer = token("one", fixture.clock.wall());
    answer
        .as_mut()
        .unwrap()
        .expires_at
        .as_mut()
        .unwrap()
        .seconds = i64::MIN;
    fixture.plane.answer(answer);
    let error = refusal().await;
    assert!(
        matches!(&error, AuthError::Malformed(why) if why.contains("expires_at")),
        "{error:?}"
    );

    fixture.plane.answer(Err(Status::unauthenticated("no")));
    assert_eq!(refusal().await, AuthError::Refused);

    // After all of them, a good answer serves as ever.
    fixture.script_token("one", minutes(60));
    fixture.serves("one", 6).await;

    let identity = RunnerIdentity::read(&fixture.dir).unwrap();
    let timeout = Duration::from_millis(200);
    let source =
        TokenSource::new(identity, channel(&fixture.url).await, SystemClock).with_timeout(timeout);
    let _held = fixture.plane.hold(unavailable());
    let error = tokio::time::timeout(WAIT, source.token())
        .await
        .expect("the source gives up at its timeout")
        .unwrap_err();
    assert_eq!(error, AuthError::Timeout(timeout));
}

/// Every text of `error`: its `Display`, its `Debug` and those of its sources.
fn every_text(error: &(dyn std::error::Error + 'static)) -> String {
    let mut texts = String::new();
    let mut next = Some(error);
    while let Some(error) = next {
        texts.push_str(&format!("{error}\n{error:?}\n{error:#?}\n"));
        next = error.source();
    }
    texts
}

/// The base64 lines of the key file in `dir`.
fn key_lines(dir: &Path) -> Vec<String> {
    let pem = std::fs::read_to_string(dir.join(runner_dir::KEY_FILE)).unwrap();
    let lines: Vec<String> = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .map(str::to_owned)
        .collect();
    assert!(lines.len() >= 2, "a PKCS#8 v2 key fills more than a line");
    lines
}

#[tokio::test]
async fn an_unregistered_directory_or_a_bad_key_is_refused() {
    let (_tmp, bare) = empty_dir();
    runner_dir::claim(&bare).unwrap();
    let error = RunnerIdentity::read(&bare).unwrap_err();
    assert!(
        matches!(error, IdentityError::NotRegistered("runner_id")),
        "{error:?}"
    );
    assert!(error.to_string().contains("not registered with a plane"));

    let fixture = Fixture::new().await;
    let key = fixture.dir.join(runner_dir::KEY_FILE);
    let lines = key_lines(&fixture.dir);
    let body = lines.join("\n");
    let damaged = [
        // A section start that runs into the key, which a PEM error quotes.
        format!("-----BEGIN PRIVATE KEY{body}\n-----END PRIVATE KEY-----\n"),
        // No base64.
        format!("-----BEGIN PRIVATE KEY-----\n!{body}\n-----END PRIVATE KEY-----\n"),
        // No section end.
        format!("-----BEGIN PRIVATE KEY-----\n{body}\n"),
        // A key cut short.
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines[0]
        ),
        // No PEM.
        body.clone(),
    ];
    for text in damaged {
        std::fs::write(&key, &text).unwrap();
        let error = RunnerIdentity::read(&fixture.dir).unwrap_err();
        assert!(matches!(&error, IdentityError::Key(path) if *path == key));
        let texts = every_text(&error);
        for line in &lines {
            assert!(!texts.contains(line.as_str()), "{texts}");
            // A byte string, as the PEM errors print a line.
            let bytes = format!("{:?}", line.as_bytes());
            assert!(!texts.contains(bytes.trim_matches(['[', ']'])), "{texts}");
        }
    }

    std::fs::remove_file(&key).unwrap();
    let error = RunnerIdentity::read(&fixture.dir).unwrap_err();
    assert!(
        matches!(&error, IdentityError::KeyFile { path, source }
            if *path == key && source.kind() == std::io::ErrorKind::NotFound),
        "{error:?}"
    );
}

/// A subscriber that keeps every span and event at every level as a line of text.
#[derive(Clone, Default)]
struct Capture {
    lines: Arc<Mutex<Vec<String>>>,
}

impl Capture {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    fn push(&self, line: Line) -> u64 {
        let mut lines = self.lines.lock().unwrap();
        lines.push(line.0);
        lines.len() as u64
    }
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push_str(&format!(" {}={value}", field.name()));
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let metadata = span.metadata();
        let mut line = Line(format!("span {} {}", metadata.target(), metadata.name()));
        span.record(&mut line);
        Id::from_u64(self.push(line))
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        let mut line = Line("record".to_owned());
        values.record(&mut line);
        self.push(line);
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let metadata = event.metadata();
        let mut line = Line(format!("event {} {}", metadata.level(), metadata.target()));
        event.record(&mut line);
        self.push(line);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// The capturing subscriber as the global default, so that it sees the tasks tonic spawns too.
fn capture() -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE.get_or_init(|| {
        let capture = Capture::default();
        tracing::subscriber::set_global_default(capture.clone())
            .expect("no other subscriber is installed in this test binary");
        capture
    })
}

#[tokio::test]
async fn no_secret_reaches_a_log_a_debug_output_or_an_error() {
    const FIRST: &str = "first-access-token-value-7d1a";
    const SECOND: &str = "second-access-token-value-9c3e";
    /// A refusal that repeats the assertion it was sent.
    fn echo(code: Code) -> impl FnOnce(&AuthenticateRequest) -> Answer + Send + 'static {
        move |request| {
            let assertion = request.client_assertion.clone().unwrap().value;
            Err(Status::new(code, format!("refused: {assertion}")))
        }
    }
    let capture = capture();
    let fixture = Fixture::new().await;
    let mut outputs = Vec::new();

    // Refused and failed with no token held, then a token, then a failed refresh.
    for code in [Code::Unauthenticated, Code::Unavailable] {
        fixture.plane.push(None, echo(code));
        outputs.push(every_text(&fixture.source.token().await.unwrap_err()));
    }
    fixture.script_token(FIRST, minutes(60));
    fixture.serves(FIRST, 3).await;
    fixture.clock.advance(minutes(41));
    fixture.plane.push(None, echo(Code::Unavailable));
    fixture.serves(FIRST, 4).await;
    fixture.clock.advance(minutes(1));
    fixture.script_token(SECOND, minutes(60));

    let mut request = Request::new(StatBlobsRequest::default());
    fixture.source.authorise(&mut request).await.unwrap();
    outputs.push(format!("{request:?}\n{request:#?}"));
    let mut client = RunnerServiceClient::new(channel(&fixture.url).await);
    client.stat_blobs(request).await.unwrap();
    assert_eq!(
        *fixture.plane.bearers.lock().unwrap(),
        [format!("Bearer {SECOND}")]
    );

    let held = fixture.source.token().await.unwrap();
    outputs.push(format!("{held:?}\n{held:#?}"));
    let identity = RunnerIdentity::read(&fixture.dir).unwrap();
    outputs.push(format!("{identity:?}\n{identity:#?}"));
    assert!(outputs.last().unwrap().contains("scripted-runner"));
    outputs.push(format!("{:?}\n{:#?}", fixture.source, fixture.source));

    let lines = capture.lines();
    // What shows that the capture sees the source's own events and the transport's.
    let warning = lines.iter().find(|line| {
        line.starts_with("event WARN mintswarm_runner::plane_auth") && line.contains("Unavailable")
    });
    assert!(warning.is_some(), "the refresh warning is captured");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("event")
                && line.split(' ').nth(2).unwrap().starts_with("h2")),
        "the transport's events are captured"
    );

    let mut secrets = vec![FIRST.to_owned(), SECOND.to_owned()];
    secrets.extend(key_lines(&fixture.dir));
    let assertions = fixture.plane.assertions();
    assert_eq!(assertions.len(), 5);
    for assertion in assertions {
        // Not the header, which is the same in every assertion and no secret.
        secrets.extend(assertion.split('.').skip(1).map(str::to_owned));
    }
    for secret in secrets {
        for output in lines.iter().chain(&outputs) {
            assert!(!output.contains(&secret), "{secret} is in: {output}");
        }
    }
}
