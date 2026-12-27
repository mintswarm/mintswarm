//! The fake plane's unary and blob RPCs: `Register`, `Authenticate`,
//! `StatBlobs`, `PutBlob` and `GetBlob`, the bearer check and the receive
//! checks, each called over loopback as the runner will call them. The
//! `Connect` stream's tests are in the `stream` submodule, which reuses these
//! helpers.
//!
//! The tests sign client assertions with the RFC 8032 test 1 key pair, so the
//! public key the plane verifies with is known independently of the library.
//! Times are relative to now and expired cases lie in the past, so no test
//! sleeps; a case that depends on the server's clock keeps well clear of its
//! boundary.

#![cfg(test)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use mintswarm_proto::check::Receive;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::plane::{
    CHUNK_BYTES, CLOCK_SKEW, DEV_RUNNER_ID, DevCalls, FakePlane, RunningFakePlane,
};
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::{
    ASSERTION_TYPE, AuthenticateRequest, AuthenticateResponse, BlobPurpose, ConnectRequest,
    ConnectResponse, GetBlobRequest, Hello, HelloAccepted, MemoryStoreLocation, ProjectLocation,
    ProjectRepository, PutBlobHeader, PutBlobRequest, PutBlobResponse, REPOSITORY_MISMATCH,
    RegisterRequest, RegisterResponse, Repository, RunnerMode, StatBlobsRequest, UPGRADE_REQUIRED,
    connect_request, connect_response, get_blob_response, hello_ack, put_blob_request,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tonic::codegen::tokio_stream;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt as _;

// A crate root's modules resolve next to it, so the path names the
// subdirectory, which Cargo does not build as a test target of its own.
#[path = "fake_plane/stream.rs"]
mod stream;

type Client = RunnerServiceClient<Channel>;

/// The seeded registration token.
const TOKEN: &str = "registration-token";

/// The RFC 8032 test 1 secret key, as a seed.
const SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";

/// The RFC 8032 test 1 public key.
const PUBLIC_KEY: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";

/// The PKCS#8 v1 prefix of an Ed25519 private key, before its 32-byte seed.
const PKCS8_PREFIX: &str = "302e020100300506032b657004220420";

/// The RFC 8032 test 2 public key: a valid key the test 1 seed did not sign with.
const OTHER_PUBLIC_KEY: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn repository() -> ProjectRepository {
    ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }
}

fn memory_store() -> MemoryStoreLocation {
    MemoryStoreLocation {
        remote: "git@github.com:o/memory.git".to_owned(),
        branch: "memory".to_owned(),
    }
}

fn definitions() -> ProjectLocation {
    ProjectLocation {
        remote: "git@github.com:o/definitions.git".to_owned(),
        git_ref: "main".to_owned(),
        path: ".mintswarm".to_owned(),
    }
}

fn settings() -> ProjectLocation {
    ProjectLocation {
        remote: "git@github.com:o/settings.git".to_owned(),
        git_ref: "mintswarm-settings".to_owned(),
        path: String::new(),
    }
}

/// A fake with [`TOKEN`] valid for an hour.
fn plane() -> FakePlane {
    FakePlane::new("acme", [repository()])
        .registration_token(TOKEN, SystemTime::now() + Duration::from_secs(3600))
}

async fn start(plane: FakePlane) -> (RunningFakePlane, Client) {
    let running = plane.start().await.unwrap();
    let channel = Endpoint::from_shared(running.url().to_owned())
        .unwrap()
        .connect()
        .await
        .unwrap();
    (running, RunnerServiceClient::new(channel))
}

fn register_request(token: &str, public_key: Vec<u8>) -> RegisterRequest {
    RegisterRequest {
        registration_token: Some(Secret {
            value: token.to_owned(),
        }),
        public_key,
        runner_version: "0.1.0".to_owned(),
        ..RegisterRequest::default()
    }
}

/// Registers the RFC 8032 test 1 public key and returns the receive-checked response.
async fn register(client: &mut Client) -> RegisterResponse {
    let response = client
        .register(register_request(TOKEN, hex(PUBLIC_KEY)))
        .await
        .unwrap()
        .into_inner();
    response.receive().unwrap()
}

/// Signs `claims` with the RFC 8032 test 1 key.
fn sign(claims: &Value) -> String {
    let der = hex(&format!("{PKCS8_PREFIX}{SEED}"));
    jsonwebtoken::encode(
        &Header::new(Algorithm::EdDSA),
        claims,
        &EncodingKey::from_ed_der(&der),
    )
    .unwrap()
}

/// A fresh `jti`, unique within the test binary.
fn jti() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("jti-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Valid claims for `runner_id` and `audience`, issued now and living five minutes.
fn claims(runner_id: &str, audience: &str) -> Value {
    let now = unix_now();
    json!({
        "iss": runner_id,
        "sub": runner_id,
        "aud": audience,
        "iat": now,
        "exp": now + 300,
        "jti": jti(),
    })
}

async fn authenticate(
    client: &mut Client,
    assertion: String,
) -> Result<AuthenticateResponse, Status> {
    client
        .authenticate(AuthenticateRequest {
            client_assertion_type: ASSERTION_TYPE.to_owned(),
            client_assertion: Some(Secret { value: assertion }),
        })
        .await
        .map(|response| response.into_inner().receive().unwrap())
}

/// Starts `plane`, registers and authenticates, and returns the access token.
async fn session(plane: FakePlane) -> (RunningFakePlane, Client, String) {
    let (running, mut client) = start(plane).await;
    let registered = register(&mut client).await;
    let assertion = sign(&claims(&registered.runner_id, &registered.audience));
    let response = authenticate(&mut client, assertion).await.unwrap();
    let token = response.access_token.unwrap().value;
    (running, client, token)
}

fn bearer<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

fn header(sha256: &str, size: u64) -> PutBlobRequest {
    PutBlobRequest {
        part: Some(put_blob_request::Part::Header(PutBlobHeader {
            sha256: sha256.to_owned(),
            size,
            media_type: "application/octet-stream".to_owned(),
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 1,
            purpose: BlobPurpose::Outbox.into(),
        })),
    }
}

fn chunk(bytes: &[u8]) -> PutBlobRequest {
    PutBlobRequest {
        part: Some(put_blob_request::Part::Chunk(bytes.to_vec())),
    }
}

async fn put_blob(
    client: &mut Client,
    token: &str,
    parts: Vec<PutBlobRequest>,
) -> Result<PutBlobResponse, Status> {
    client
        .put_blob(bearer(tokio_stream::iter(parts), token))
        .await
        .map(|response| response.into_inner().receive().unwrap())
}

/// Puts `bytes` in chunks of at most [`CHUNK_BYTES`].
async fn put(client: &mut Client, token: &str, bytes: &[u8]) -> Result<PutBlobResponse, Status> {
    let parts = std::iter::once(header(&sha256_hex(bytes), bytes.len() as u64))
        .chain(bytes.chunks(CHUNK_BYTES).map(chunk))
        .collect();
    put_blob(client, token, parts).await
}

fn get_blob_request(sha256: &str) -> GetBlobRequest {
    GetBlobRequest {
        sha256: sha256.to_owned(),
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 1,
        purpose: BlobPurpose::Outbox.into(),
    }
}

/// A well-formed sha256 of no stored blob.
const UNKNOWN_SHA256: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[tokio::test]
async fn register_with_a_valid_token_answers_runner_id_and_audience() {
    let (running, mut client) = start(plane()).await;
    assert!(running.url().starts_with("http://127.0.0.1:"));

    let response = register(&mut client).await;

    assert!(!response.runner_id.is_empty());
    assert_eq!(response.audience, running.audience());
    assert_eq!(response.project, "acme");
    assert_eq!(response.repositories, vec![repository()]);
}

#[tokio::test]
async fn register_answers_the_seeded_memory_store() {
    let (_running, mut client) = start(plane().memory_store(memory_store())).await;
    assert_eq!(
        register(&mut client).await.memory_store,
        Some(memory_store())
    );

    let (_running, mut client) = start(plane()).await;
    assert_eq!(register(&mut client).await.memory_store, None);
}

#[tokio::test]
async fn register_answers_the_seeded_locations() {
    let (_running, mut client) =
        start(plane().definitions(definitions()).settings(settings())).await;
    let response = register(&mut client).await;
    assert_eq!(response.definitions, Some(definitions()));
    assert_eq!(response.settings, Some(settings()));

    let (_running, mut client) = start(plane()).await;
    let response = register(&mut client).await;
    assert_eq!(response.definitions, None);
    assert_eq!(response.settings, None);
}

#[tokio::test]
async fn register_with_an_unknown_token_is_unauthenticated() {
    let (_running, mut client) = start(plane()).await;

    let status = client
        .register(register_request("unknown", hex(PUBLIC_KEY)))
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn register_with_an_expired_token_is_unauthenticated() {
    let expired = SystemTime::now() - Duration::from_secs(60);
    let (_running, mut client) = start(plane().registration_token("expired", expired)).await;

    let status = client
        .register(register_request("expired", hex(PUBLIC_KEY)))
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn register_with_a_foreign_remote_is_repository_mismatch() {
    let (_running, mut client) = start(plane()).await;
    let request = RegisterRequest {
        repositories: vec![Repository {
            repo_key: "app".to_owned(),
            remote: "git@github.com:o/other.git".to_owned(),
        }],
        ..register_request(TOKEN, hex(PUBLIC_KEY))
    };

    let status = client.register(request).await.unwrap_err();

    assert_eq!(status.code(), Code::FailedPrecondition);
    let info = status
        .get_details_error_info()
        .expect("an ErrorInfo detail");
    assert_eq!(info.reason, REPOSITORY_MISMATCH);
}

#[tokio::test]
async fn register_with_a_project_remote_is_accepted() {
    let (_running, mut client) = start(plane()).await;
    let request = RegisterRequest {
        repositories: vec![Repository {
            repo_key: "app".to_owned(),
            remote: repository().remote,
        }],
        ..register_request(TOKEN, hex(PUBLIC_KEY))
    };

    let response = client.register(request).await.unwrap().into_inner();

    assert_eq!(response.runner_id, "runner-1");
}

#[tokio::test]
async fn register_below_the_minimum_minor_is_upgrade_required() {
    let (_running, mut client) = start(plane().min_protocol_minor(2)).await;
    let request = RegisterRequest {
        protocol_minor: 1,
        ..register_request(TOKEN, hex(PUBLIC_KEY))
    };

    let status = client.register(request).await.unwrap_err();

    assert_eq!(status.code(), Code::FailedPrecondition);
    let info = status
        .get_details_error_info()
        .expect("an ErrorInfo detail");
    assert_eq!(info.reason, UPGRADE_REQUIRED);
}

#[tokio::test]
async fn authenticate_accepts_a_valid_assertion() {
    let (_running, mut client) = start(plane()).await;
    let registered = register(&mut client).await;
    let claims = claims(&registered.runner_id, &registered.audience);
    assert_eq!(
        claims["exp"].as_u64(),
        claims["iat"].as_u64().map(|iat| iat + 300)
    );

    let response = authenticate(&mut client, sign(&claims)).await.unwrap();

    assert!(!response.access_token.unwrap().value.is_empty());
    let expires_at = response.expires_at.unwrap();
    assert!(u64::try_from(expires_at.seconds).unwrap() > unix_now());
}

#[tokio::test]
async fn authenticate_rejects_an_empty_jti() {
    let (_running, mut client) = start(plane()).await;
    let registered = register(&mut client).await;
    let mut claims = claims(&registered.runner_id, &registered.audience);
    claims["jti"] = json!("");

    let status = authenticate(&mut client, sign(&claims)).await.unwrap_err();

    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn authenticate_rejects_a_reused_jti() {
    let (_running, mut client) = start(plane()).await;
    let registered = register(&mut client).await;
    let assertion = sign(&claims(&registered.runner_id, &registered.audience));
    authenticate(&mut client, assertion.clone()).await.unwrap();

    let status = authenticate(&mut client, assertion).await.unwrap_err();

    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn authenticate_rejects_a_wrong_aud() {
    let (_running, mut client) = start(plane()).await;
    let registered = register(&mut client).await;
    let assertion = sign(&claims(&registered.runner_id, "https://another.plane"));

    let status = authenticate(&mut client, assertion).await.unwrap_err();

    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn authenticate_rejects_another_key() {
    let (_running, mut client) = start(plane()).await;
    let registered = client
        .register(register_request(TOKEN, hex(OTHER_PUBLIC_KEY)))
        .await
        .unwrap()
        .into_inner();
    let assertion = sign(&claims(&registered.runner_id, &registered.audience));

    let status = authenticate(&mut client, assertion).await.unwrap_err();

    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn authenticate_rejects_bad_times() {
    let (_running, mut client) = start(plane()).await;
    let registered = register(&mut client).await;
    let now = unix_now();
    let future_iat = now + CLOCK_SKEW.as_secs() + 60;
    let rows = [
        ("outlives five minutes", now, now + 301),
        ("exp before iat", now, now - 10),
        ("iat in the future", future_iat, future_iat + 60),
    ];

    for (name, iat, exp) in rows {
        let mut claims = claims(&registered.runner_id, &registered.audience);
        claims["iat"] = json!(iat);
        claims["exp"] = json!(exp);

        let status = authenticate(&mut client, sign(&claims)).await.unwrap_err();

        assert_eq!(status.code(), Code::Unauthenticated, "{name}");
    }
}

#[tokio::test]
async fn authenticate_rejects_an_assertion_missing_a_claim() {
    let (_running, mut client) = start(plane()).await;
    let registered = register(&mut client).await;

    for claim in ["aud", "iat", "jti", "iss", "sub", "exp"] {
        let mut claims = claims(&registered.runner_id, &registered.audience);
        claims.as_object_mut().unwrap().remove(claim);

        let status = authenticate(&mut client, sign(&claims)).await.unwrap_err();

        assert_eq!(status.code(), Code::Unauthenticated, "without {claim}");
    }
}

#[tokio::test]
async fn put_blob_stores_and_stat_blobs_reports_it_present() {
    let (_running, mut client, token) = session(plane()).await;
    let bytes = b"a stored blob";
    let sha256 = sha256_hex(bytes);

    let stored = put(&mut client, &token, bytes).await.unwrap();
    assert_eq!(stored.sha256, sha256);
    assert_eq!(stored.size, bytes.len() as u64);

    let request = StatBlobsRequest {
        sha256: vec![sha256, UNKNOWN_SHA256.to_owned()],
    };
    let response = client
        .stat_blobs(bearer(request, &token))
        .await
        .unwrap()
        .into_inner()
        .receive()
        .unwrap();
    assert_eq!(response.missing, vec![UNKNOWN_SHA256.to_owned()]);
}

#[tokio::test]
async fn put_blob_with_a_wrong_sha256_is_data_loss() {
    let (_running, mut client, token) = session(plane()).await;
    let bytes = b"some bytes";

    let parts = vec![header(UNKNOWN_SHA256, bytes.len() as u64), chunk(bytes)];
    let status = put_blob(&mut client, &token, parts).await.unwrap_err();

    assert_eq!(status.code(), Code::DataLoss);
}

#[tokio::test]
async fn put_blob_over_max_blob_bytes_is_resource_exhausted() {
    let (_running, mut client, token) = session(plane().max_blob_bytes(1024)).await;
    let bytes = vec![7u8; 2048];
    let sha256 = sha256_hex(&bytes);

    let declared = vec![header(&sha256, 2048), chunk(&bytes)];
    let status = put_blob(&mut client, &token, declared).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted, "declared size");

    let undeclared = vec![header(&sha256, 1000), chunk(&bytes)];
    let status = put_blob(&mut client, &token, undeclared).await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted, "undeclared overrun");
}

#[tokio::test]
async fn get_blob_streams_a_stored_blob() {
    let (_running, mut client, token) = session(plane()).await;
    let bytes: Vec<u8> = (0..CHUNK_BYTES * 5 / 2).map(|i| (i % 251) as u8).collect();
    put(&mut client, &token, &bytes).await.unwrap();

    let mut stream = client
        .get_blob(bearer(get_blob_request(&sha256_hex(&bytes)), &token))
        .await
        .unwrap()
        .into_inner();

    let first = stream.message().await.unwrap().unwrap().receive().unwrap();
    let Some(get_blob_response::Part::Header(header)) = first.part else {
        panic!("the first part is not a header");
    };
    let mut received = Vec::new();
    while let Some(message) = stream.message().await.unwrap() {
        let Some(get_blob_response::Part::Chunk(chunk)) = message.receive().unwrap().part else {
            panic!("a later part is not a chunk");
        };
        assert!(chunk.len() <= CHUNK_BYTES);
        received.extend_from_slice(&chunk);
    }
    assert_eq!(header.size, received.len() as u64);
    assert_eq!(sha256_hex(&received), header.sha256);
    assert_eq!(received, bytes);
}

#[tokio::test]
async fn get_blob_of_an_unknown_sha256_is_not_found() {
    let (_running, mut client, token) = session(plane()).await;

    let status = client
        .get_blob(bearer(get_blob_request(UNKNOWN_SHA256), &token))
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::NotFound);
}

/// Calls `StatBlobs`, `PutBlob`, `GetBlob` and `Connect` with `token`, or with
/// no `authorization` header when it is `None`, and returns each call's code.
async fn bearer_codes(client: &mut Client, token: Option<&str>) -> Vec<(&'static str, Code)> {
    fn request<T>(message: T, token: Option<&str>) -> Request<T> {
        match token {
            Some(token) => bearer(message, token),
            None => Request::new(message),
        }
    }
    let stat = StatBlobsRequest {
        sha256: vec![UNKNOWN_SHA256.to_owned()],
    };
    let parts = tokio_stream::iter(vec![header(&sha256_hex(b""), 0)]);
    let connect = tokio_stream::iter(Vec::<ConnectRequest>::new());
    vec![
        (
            "StatBlobs",
            client
                .stat_blobs(request(stat, token))
                .await
                .unwrap_err()
                .code(),
        ),
        (
            "PutBlob",
            client
                .put_blob(request(parts, token))
                .await
                .unwrap_err()
                .code(),
        ),
        (
            "GetBlob",
            client
                .get_blob(request(get_blob_request(UNKNOWN_SHA256), token))
                .await
                .unwrap_err()
                .code(),
        ),
        (
            "Connect",
            client
                .connect(request(connect, token))
                .await
                .unwrap_err()
                .code(),
        ),
    ]
}

#[tokio::test]
async fn calls_without_a_valid_bearer_are_unauthenticated() {
    let (_running, mut client, expired) =
        session(plane().access_token_lifetime(Duration::ZERO)).await;

    for (case, token) in [
        ("no header", None),
        ("an unknown token", Some("fake-access-unknown")),
        ("an expired token", Some(expired.as_str())),
    ] {
        for (method, code) in bearer_codes(&mut client, token).await {
            assert_eq!(code, Code::Unauthenticated, "{method} with {case}");
        }
    }
}

#[tokio::test]
async fn requests_failing_the_receive_checks_are_failed_precondition() {
    let (_running, mut client, token) = session(plane()).await;

    let status = client
        .register(register_request(TOKEN, Vec::new()))
        .await
        .unwrap_err();
    assert_eq!(
        status.code(),
        Code::FailedPrecondition,
        "Register, empty public_key"
    );

    let stat = StatBlobsRequest {
        sha256: vec!["not-a-sha256".to_owned()],
    };
    let status = client.stat_blobs(bearer(stat, &token)).await.unwrap_err();
    assert_eq!(
        status.code(),
        Code::FailedPrecondition,
        "StatBlobs, malformed sha256"
    );

    let mut zero_epoch = header(&sha256_hex(b"x"), 1);
    if let Some(put_blob_request::Part::Header(header)) = &mut zero_epoch.part {
        header.lease_epoch = 0;
    }
    let status = put_blob(&mut client, &token, vec![zero_epoch, chunk(b"x")])
        .await
        .unwrap_err();
    assert_eq!(
        status.code(),
        Code::FailedPrecondition,
        "PutBlob, lease_epoch 0"
    );

    let mut unspecified = get_blob_request(UNKNOWN_SHA256);
    unspecified.purpose = BlobPurpose::Unspecified.into();
    let status = client
        .get_blob(bearer(unspecified, &token))
        .await
        .unwrap_err();
    assert_eq!(
        status.code(),
        Code::FailedPrecondition,
        "GetBlob, unspecified purpose"
    );
}

/// A seeded development plane: [`plane`] with its memory store and locations, in development
/// mode.
fn development_plane() -> FakePlane {
    plane()
        .memory_store(memory_store())
        .definitions(definitions())
        .settings(settings())
        .development()
}

/// Opens `Connect` with no `authorization` header and sends an observer
/// `Hello`; returns the first response, or the call's error.
async fn connect_without_bearer(client: &mut Client) -> Result<ConnectResponse, Status> {
    let hello = Hello {
        runner_version: "0.1.0".to_owned(),
        outbox_epoch: "epoch-dev".to_owned(),
        mode: RunnerMode::Observer.into(),
        ..Hello::default()
    };
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    sender
        .send(ConnectRequest {
            body: Some(connect_request::Body::Hello(hello)),
        })
        .unwrap();
    let outbound = tokio_stream::wrappers::UnboundedReceiverStream::new(receiver);
    let mut inbound = client.connect(outbound).await?.into_inner();
    let first = tokio::time::timeout(Duration::from_secs(10), inbound.message())
        .await
        .expect("the plane answers within 10 s")?
        .expect("a first message");
    drop(sender);
    Ok(first)
}

fn accepted(response: ConnectResponse) -> HelloAccepted {
    let response = response.receive().unwrap();
    let Some(connect_response::Body::HelloAck(ack)) = response.body else {
        panic!("the first message is not a HelloAck");
    };
    let Some(hello_ack::Result::Accepted(accepted)) = ack.result else {
        panic!("the Hello is not accepted");
    };
    accepted
}

#[tokio::test]
async fn a_development_plane_accepts_empty_authentication_and_a_connect_without_bearer() {
    let (running, mut client) = start(development_plane()).await;

    let registered = client
        .register(RegisterRequest::default())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(registered.runner_id, DEV_RUNNER_ID);
    assert_eq!(registered.project, "acme");
    assert_eq!(registered.repositories, vec![repository()]);
    assert_eq!(registered.memory_store, Some(memory_store()));
    assert_eq!(registered.definitions, Some(definitions()));
    assert_eq!(registered.settings, Some(settings()));

    let authenticated = client
        .authenticate(AuthenticateRequest::default())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(authenticated, AuthenticateResponse::default());
    assert_eq!(
        running.dev_calls(),
        DevCalls {
            register: 1,
            authenticate: 1
        }
    );

    let accepted = accepted(connect_without_bearer(&mut client).await.unwrap());
    assert!(!accepted.session_id.is_empty());
    assert_eq!(accepted.repositories, vec![repository()]);
    assert_eq!(accepted.memory_store, Some(memory_store()));
    assert_eq!(accepted.definitions, Some(definitions()));
    assert_eq!(accepted.settings, Some(settings()));
}

#[tokio::test]
async fn without_development_mode_empty_authentication_and_no_bearer_are_refused() {
    let (running, mut client) = start(plane().memory_store(memory_store())).await;

    let status = client
        .register(RegisterRequest::default())
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::FailedPrecondition, "Register");
    let status = client
        .authenticate(AuthenticateRequest::default())
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::FailedPrecondition, "Authenticate");
    let status = connect_without_bearer(&mut client).await.unwrap_err();
    assert_eq!(status.code(), Code::Unauthenticated, "Connect");
    assert_eq!(running.dev_calls(), DevCalls::default());
}

#[tokio::test]
async fn a_stopped_plane_starts_again_on_the_same_address() {
    let running = development_plane().start().await.unwrap();
    let url = running.url().to_owned();
    let addr = url.strip_prefix("http://").unwrap().parse().unwrap();
    running.stop().await;

    let restarted = development_plane().start_at(addr).await.unwrap();
    assert_eq!(restarted.url(), url);
    let channel = Endpoint::from_shared(url).unwrap().connect().await.unwrap();
    let mut client = RunnerServiceClient::new(channel);
    let accepted = accepted(connect_without_bearer(&mut client).await.unwrap());
    assert_eq!(accepted.memory_store, Some(memory_store()));
}
