//! The `mintswarm.runner.v1` code: its messages carry the design's fields,
//! the tonic client and server are exported, and no `Secret` prints its value.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::json;
use mintswarm_proto::runner::v1::{
    Assignment, AuthenticateRequest, AuthenticateResponse, BlobPurpose, ClaimResult,
    ConnectRequest, ConnectResponse, Credential, CredentialResponse, GetBlobHeader, GetBlobRequest,
    GetBlobResponse, Lease, MemoryStoreLocation, ProjectLocation, ProjectRepository, PutBlobHeader,
    PutBlobRequest, PutBlobResponse, Reauthenticate, RegisterRequest, RegisterResponse, Repository,
    StatBlobsRequest, StatBlobsResponse, StepJob, StepKind, assignment, connect_request,
    connect_response, credential_response, get_blob_response, put_blob_request,
    runner_service_client, runner_service_server,
};

/// A value no formatting should ever print.
const SENTINEL: &str = "sentinel-secret-7f3a";

fn secret() -> Option<Secret> {
    Some(Secret {
        value: SENTINEL.to_owned(),
    })
}

/// Writes `message` as proto3 JSON text through `mintswarm_proto::json`.
fn to_json<M: prost::Message + prost::Name>(message: &M) -> String {
    let mut written = Vec::new();
    json::serialize(message, &mut serde_json::Serializer::new(&mut written)).expect("serialises");
    String::from_utf8(written).expect("JSON is UTF-8")
}

fn register_request() -> RegisterRequest {
    RegisterRequest {
        registration_token: secret(),
        public_key: vec![7; 32],
        repositories: vec![Repository {
            repo_key: "mintswarm".to_owned(),
            remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
        }],
        host: "build-1".to_owned(),
        os: "linux".to_owned(),
        arch: "aarch64".to_owned(),
        tags: vec!["gpu".to_owned()],
        account: "subscription".to_owned(),
        workers_total: 2,
        runner_version: "0.1.0".to_owned(),
        protocol_minor: 0,
    }
}

fn authenticate_request() -> AuthenticateRequest {
    AuthenticateRequest {
        client_assertion_type: "urn:ietf:params:oauth:client-assertion-type:jwt-bearer".to_owned(),
        client_assertion: secret(),
    }
}

fn authenticate_response() -> AuthenticateResponse {
    AuthenticateResponse {
        access_token: secret(),
        expires_at: Some(mintswarm_proto::prost_types::Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
    }
}

fn timestamp() -> Option<mintswarm_proto::prost_types::Timestamp> {
    Some(mintswarm_proto::prost_types::Timestamp {
        seconds: 1_800_000_000,
        nanos: 0,
    })
}

/// A granted credential holding the sentinel token.
fn credential() -> Credential {
    Credential {
        token: secret(),
        expires_at: timestamp(),
        permissions: vec!["contents: write".to_owned()],
    }
}

/// A step assignment holding the sentinel API key.
fn assignment() -> Assignment {
    Assignment {
        work: Some(assignment::Work::Step(StepJob {
            job_id: "j1".to_owned(),
            attempt_id: "a1".to_owned(),
            step: StepKind::Prepare.into(),
            base: "ab".repeat(20),
            head: None,
            inputs: Vec::new(),
            parameters: None,
            tracker: None,
            sources: None,
        })),
        lease: Some(Lease {
            epoch: 1,
            expires_at: timestamp(),
        }),
        checkpoint: None,
        attempt_number: 1,
        api_key: secret(),
    }
}

/// Covers every message that contains a `Secret`, directly or nested. A
/// change that adds a `Secret` to another message must add that message here.
#[test]
fn secrets_are_redacted() {
    let secret = Secret {
        value: SENTINEL.to_owned(),
    };
    let register = register_request();
    let authenticate = authenticate_request();
    let authenticated = authenticate_response();
    let reauthenticate = Reauthenticate {
        access_token: Some(secret.clone()),
    };
    let connect = ConnectRequest {
        body: Some(connect_request::Body::Reauthenticate(
            reauthenticate.clone(),
        )),
    };
    let credential = credential();
    let credential_response = CredentialResponse {
        request_id: "c1".to_owned(),
        result: Some(credential_response::Result::Credential(credential.clone())),
    };
    let credential_envelope = ConnectResponse {
        body: Some(connect_response::Body::CredentialResponse(
            credential_response.clone(),
        )),
    };
    let assignment = assignment();
    let claim_result = ClaimResult {
        request_id: "r1".to_owned(),
        assignments: vec![assignment.clone()],
        result: None,
    };
    let claim_envelope = ConnectResponse {
        body: Some(connect_response::Body::ClaimResult(claim_result.clone())),
    };
    let json = [
        ("Secret", to_json(&secret)),
        ("RegisterRequest", to_json(&register)),
        ("AuthenticateRequest", to_json(&authenticate)),
        ("AuthenticateResponse", to_json(&authenticated)),
        ("Reauthenticate", to_json(&reauthenticate)),
        ("ConnectRequest", to_json(&connect)),
        ("Credential", to_json(&credential)),
        ("CredentialResponse", to_json(&credential_response)),
        ("ConnectResponse credential", to_json(&credential_envelope)),
        ("Assignment", to_json(&assignment)),
        ("ClaimResult", to_json(&claim_result)),
        ("ConnectResponse claim", to_json(&claim_envelope)),
    ];
    for (name, written) in json {
        assert!(
            !written.contains(SENTINEL),
            "{name} writes its secret: {written}"
        );
        assert!(
            written.contains("<redacted>"),
            "{name} does not write the redaction: {written}"
        );
    }
    let messages: [(&str, &dyn std::fmt::Debug); 12] = [
        ("Secret", &secret),
        ("RegisterRequest", &register),
        ("AuthenticateRequest", &authenticate),
        ("AuthenticateResponse", &authenticated),
        ("Reauthenticate", &reauthenticate),
        ("ConnectRequest", &connect),
        ("Credential", &credential),
        ("CredentialResponse", &credential_response),
        ("ConnectResponse credential", &credential_envelope),
        ("Assignment", &assignment),
        ("ClaimResult", &claim_result),
        ("ConnectResponse claim", &claim_envelope),
    ];
    for (name, message) in messages {
        for printed in [format!("{message:?}"), format!("{message:#?}")] {
            assert!(
                !printed.contains(SENTINEL),
                "{name} prints its secret: {printed}"
            );
            assert!(
                printed.contains("Secret(<redacted>)"),
                "{name} does not print the redaction: {printed}"
            );
        }
    }
}

/// A `Secret` is never read from JSON, in the proto3 object form, empty, or
/// as the redaction; a message whose `Secret` field is absent still parses.
#[test]
fn secret_is_never_read_from_json() {
    for written in [
        serde_json::json!({"value": "x"}),
        serde_json::json!({}),
        serde_json::json!("<redacted>"),
    ] {
        assert!(
            json::deserialize::<Secret, _>(written.clone()).is_err(),
            "{written}"
        );
    }

    let mut register = serde_json::json!({
        "registrationToken": {"value": "x"},
        "host": "build-1",
    });
    assert!(json::deserialize::<RegisterRequest, _>(register.clone()).is_err());

    if let Some(object) = register.as_object_mut() {
        object.remove("registrationToken");
    }
    let parsed: RegisterRequest = json::deserialize(register).expect("parses");
    assert_eq!(parsed.registration_token, None);
    assert_eq!(parsed.host, "build-1");
}

/// `Secret` is defined in `mintswarm.common.v1` only (design #634, B18): the
/// runner package defines none, and each runner field that holds a secret
/// is typed with the shared message.
#[test]
fn secret_lives_in_common_v1() {
    let files = [
        "mintswarm/runner/v1/artefact.proto",
        "mintswarm/runner/v1/data.proto",
        "mintswarm/runner/v1/runner.proto",
        "mintswarm/runner/v1/connect.proto",
        "mintswarm/runner/v1/events.proto",
        "mintswarm/runner/v1/steps.proto",
    ];
    let runner: Vec<_> = mintswarm_proto::descriptor_pool()
        .expect("the embedded descriptor set decodes")
        .file_descriptor_protos()
        .filter(|file| file.package() == "mintswarm.runner.v1")
        .collect();
    let names: BTreeSet<&str> = runner.iter().map(|file| file.name()).collect();
    assert_eq!(names, BTreeSet::from(files));
    for file in &runner {
        assert!(
            file.message_type
                .iter()
                .all(|message| message.name() != "Secret"),
            "{} defines a Secret",
            file.name()
        );
    }

    let field_type = |message: &str, field: &str| {
        runner
            .iter()
            .flat_map(|file| &file.message_type)
            .find(|candidate| candidate.name() == message)
            .and_then(|found| {
                found
                    .field
                    .iter()
                    .find(|candidate| candidate.name() == field)
            })
            .unwrap_or_else(|| panic!("no field {message}.{field}"))
            .type_name()
            .to_owned()
    };
    for (message, field) in [
        ("RegisterRequest", "registration_token"),
        ("AuthenticateRequest", "client_assertion"),
        ("AuthenticateResponse", "access_token"),
        ("Reauthenticate", "access_token"),
        ("Credential", "token"),
        ("Assignment", "api_key"),
    ] {
        assert_eq!(
            field_type(message, field),
            ".mintswarm.common.v1.Secret",
            "{message}.{field}"
        );
    }
}

/// Builds every message with full struct literals, so a field of design §8.2,
/// §9.1 or §9.2 that goes missing fails to compile.
#[test]
fn messages_carry_the_design_fields() {
    let requested = register_request();
    assert_eq!(requested.public_key.len(), 32);
    let [Repository { repo_key, remote }] = requested.repositories.as_slice() else {
        panic!("one store, got {:?}", requested.repositories);
    };
    assert_eq!(repo_key, "mintswarm");
    assert!(remote.ends_with(".git"));
    let registered = RegisterResponse {
        runner_id: "runner-1".to_owned(),
        project: "mintswarm".to_owned(),
        default_tags: vec!["linux".to_owned()],
        audience: "https://plane.example".to_owned(),
        repositories: vec![ProjectRepository {
            repo_key: "mintswarm".to_owned(),
            remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
            work_branch: "develop".to_owned(),
        }],
        memory_store: Some(MemoryStoreLocation {
            remote: "https://github.com/mintswarm/memory.git".to_owned(),
            branch: "memory".to_owned(),
        }),
        definitions: Some(ProjectLocation {
            remote: "https://github.com/mintswarm/mintswarm.git".to_owned(),
            git_ref: "develop".to_owned(),
            path: ".mintswarm".to_owned(),
        }),
        settings: Some(ProjectLocation {
            remote: "https://github.com/mintswarm/settings.git".to_owned(),
            git_ref: "mintswarm-settings".to_owned(),
            path: String::new(),
        }),
    };
    assert_eq!(registered.runner_id, "runner-1");
    let memory_store = registered.memory_store.as_ref().expect("a memory store");
    assert_eq!(memory_store.branch, "memory");
    let settings = registered.settings.as_ref().expect("a settings location");
    assert_eq!(settings.git_ref, "mintswarm-settings");
    let [
        ProjectRepository {
            repo_key,
            remote,
            work_branch,
        },
    ] = registered.repositories.as_slice()
    else {
        panic!("one repository, got {:?}", registered.repositories);
    };
    assert_eq!(
        (repo_key.as_str(), remote.as_str(), work_branch.as_str()),
        (
            "mintswarm",
            "https://github.com/mintswarm/mintswarm.git",
            "develop"
        )
    );
    assert!(authenticate_request().client_assertion.is_some());
    assert!(authenticate_response().expires_at.is_some());

    let digest = "a".repeat(64);
    let stat = StatBlobsRequest {
        sha256: vec![digest.clone()],
    };
    let missing = StatBlobsResponse {
        missing: stat.sha256.clone(),
    };
    assert_eq!(missing.missing, std::slice::from_ref(&digest));

    let put_header = PutBlobRequest {
        part: Some(put_blob_request::Part::Header(PutBlobHeader {
            sha256: digest.clone(),
            size: 3,
            media_type: "application/json".to_owned(),
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 4,
            purpose: BlobPurpose::Outbox.into(),
        })),
    };
    let put_chunk = PutBlobRequest {
        part: Some(put_blob_request::Part::Chunk(b"{}\n".to_vec())),
    };
    assert_ne!(put_header, put_chunk);
    let stored = PutBlobResponse {
        sha256: digest.clone(),
        size: 3,
    };
    assert_eq!(stored.size, 3);

    let get = GetBlobRequest {
        sha256: digest.clone(),
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 4,
        purpose: BlobPurpose::Checkpoint.into(),
    };
    assert_eq!(get.lease_epoch, 4);
    assert_eq!(get.purpose, i32::from(BlobPurpose::Checkpoint));
    let get_header = GetBlobResponse {
        part: Some(get_blob_response::Part::Header(GetBlobHeader {
            sha256: digest,
            size: 3,
            media_type: "application/json".to_owned(),
        })),
    };
    let get_chunk = GetBlobResponse {
        part: Some(get_blob_response::Part::Chunk(b"{}\n".to_vec())),
    };
    assert_ne!(get_header, get_chunk);
}

/// Names the generated tonic client, server and service trait from outside
/// the crate, so they are proven exported.
#[test]
fn client_and_server_are_exported() {
    let _ = std::mem::size_of::<
        runner_service_client::RunnerServiceClient<tonic::transport::Channel>,
    >();
    let server = runner_service_server::RunnerServiceServer::new(Unimplemented);
    let _ = server.max_decoding_message_size(2 * 1024 * 1024);
}

/// Calls the `Connect` stub with a request stream and binds its answer to a
/// response stream, so the generated client is proven bidirectional. Never
/// run: it only has to compile.
#[expect(
    dead_code,
    reason = "compile-only proof that the Connect client stub is bidirectional"
)]
async fn connect_is_bidirectional(
    client: &mut runner_service_client::RunnerServiceClient<tonic::transport::Channel>,
) {
    let requests = tonic::codegen::tokio_stream::iter(Vec::<ConnectRequest>::new());
    let _: Result<tonic::Response<tonic::Streaming<ConnectResponse>>, tonic::Status> =
        client.connect(requests).await;
}

/// A server that answers nothing; it only proves the trait can be
/// implemented outside the crate.
struct Unimplemented;

#[tonic::async_trait]
impl runner_service_server::RunnerService for Unimplemented {
    async fn register(
        &self,
        _: tonic::Request<RegisterRequest>,
    ) -> Result<tonic::Response<RegisterResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("register"))
    }

    async fn authenticate(
        &self,
        _: tonic::Request<AuthenticateRequest>,
    ) -> Result<tonic::Response<AuthenticateResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("authenticate"))
    }

    type ConnectStream = tonic::codegen::BoxStream<ConnectResponse>;

    async fn connect(
        &self,
        _: tonic::Request<tonic::Streaming<ConnectRequest>>,
    ) -> Result<tonic::Response<Self::ConnectStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("connect"))
    }

    async fn stat_blobs(
        &self,
        _: tonic::Request<StatBlobsRequest>,
    ) -> Result<tonic::Response<StatBlobsResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("stat_blobs"))
    }

    async fn put_blob(
        &self,
        _: tonic::Request<tonic::Streaming<PutBlobRequest>>,
    ) -> Result<tonic::Response<PutBlobResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("put_blob"))
    }

    type GetBlobStream = tonic::codegen::BoxStream<GetBlobResponse>;

    async fn get_blob(
        &self,
        _: tonic::Request<GetBlobRequest>,
    ) -> Result<tonic::Response<Self::GetBlobStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("get_blob"))
    }
}
