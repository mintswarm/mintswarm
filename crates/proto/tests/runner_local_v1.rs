//! The `mintswarm.runner.local.v1` code: `JobToolsService` has exactly the
//! design's seven unary methods, its messages carry the design's fields, the
//! package imports nothing, the binding metadata is documented, and the tonic
//! client and server are exported.
//!
//! The protos are read from the embedded descriptor set, through
//! `mintswarm_proto::descriptor_pool` and `mintswarm_proto::leading_comment`.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_proto::runner::local::v1::{
    BindStageRequest, BindStageResponse, ComponentScope, EndJobRequest, EndJobResponse,
    MemoryRefusalReason, MemoryRefused, MemoryScope, PlaneConnectionState, ProjectFactsRequest,
    ProjectFactsResponse, ProjectRepository, ProjectScope, RecallMatch, RecallRequest,
    RecallResponse, ReportPushRequest, ReportPushResponse, SaveMemoryRequest, SaveMemoryResponse,
    StageScope, StatusRequest, StatusResponse, job_tools_service_client, job_tools_service_server,
    memory_scope, save_memory_response,
};
use prost::Message;
use prost_reflect::{DescriptorPool, FileDescriptor, Kind, MessageDescriptor};

/// The package.
const PACKAGE: &str = "mintswarm.runner.local.v1";

/// The package's file, by its name in the descriptor set.
const JOB_TOOLS_PROTO: &str = "mintswarm/runner/local/v1/job_tools.proto";

/// The service's seven methods.
const METHODS: [&str; 7] = [
    "SaveMemory",
    "Recall",
    "BindStage",
    "EndJob",
    "ProjectFacts",
    "Status",
    "ReportPush",
];

#[test]
fn service_has_exactly_seven_unary_methods() {
    let file = file(JOB_TOOLS_PROTO);
    assert_eq!(file.package_name(), PACKAGE);
    let services: Vec<_> = file.services().collect();
    assert_eq!(services.len(), 1, "the file declares exactly one service");
    let service = &services[0];
    assert_eq!(service.name(), "JobToolsService");
    let names: BTreeSet<String> = service
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    assert_eq!(names, METHODS.iter().map(|&m| m.to_owned()).collect());
    for method in service.methods() {
        assert!(
            !method.is_client_streaming() && !method.is_server_streaming(),
            "{} streams",
            method.name()
        );
    }
}

#[test]
fn package_is_self_contained() {
    assert_eq!(
        file(JOB_TOOLS_PROTO).dependencies().count(),
        0,
        "job_tools.proto imports another file"
    );
    assert!(
        pool()
            .get_message_by_name(&format!("{PACKAGE}.Secret"))
            .is_none(),
        "the package defines a Secret"
    );
}

#[test]
fn save_memory_request_and_answer() {
    let request = message(&format!("{PACKAGE}.SaveMemoryRequest"));
    assert_eq!(
        field_names(&request),
        names(&[
            "title",
            "applies_when",
            "body",
            "scope",
            "paths",
            "evidence"
        ])
    );
    assert!(field(&request, "paths").is_list(), "paths is repeated");
    let evidence = field(&request, "evidence");
    assert!(
        evidence.field_descriptor_proto().proto3_optional(),
        "evidence is proto3 optional"
    );
    assert_message_kind(&request, "scope", "MemoryScope");

    // The scope's oneof: project, stage with its step, component with its name.
    assert_oneof(
        &format!("{PACKAGE}.MemoryScope"),
        "scope",
        &["project", "stage", "component"],
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.ProjectScope"))),
        names(&[])
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.StageScope"))),
        names(&["step"])
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.ComponentScope"))),
        names(&["name"])
    );

    // The answer: accepted with a path, or refused with a reason and detail.
    assert_oneof(
        &format!("{PACKAGE}.SaveMemoryResponse"),
        "outcome",
        &["accepted", "refused"],
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.MemoryAccepted"))),
        names(&["path"])
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.MemoryRefused"))),
        names(&["reason", "detail"])
    );
    let reasons: BTreeSet<String> = pool()
        .get_enum_by_name(&format!("{PACKAGE}.MemoryRefusalReason"))
        .expect("MemoryRefusalReason is defined")
        .values()
        .map(|value| value.name().to_owned())
        .collect();
    assert_eq!(
        reasons,
        names(&[
            "MEMORY_REFUSAL_REASON_UNSPECIFIED",
            "MEMORY_REFUSAL_REASON_FORMAT",
            "MEMORY_REFUSAL_REASON_SCOPE",
            "MEMORY_REFUSAL_REASON_SECRET",
        ])
    );

    let answer = SaveMemoryResponse {
        outcome: Some(save_memory_response::Outcome::Refused(MemoryRefused {
            reason: MemoryRefusalReason::Secret.into(),
            detail: "the body holds a token".to_owned(),
        })),
    };
    let back = SaveMemoryResponse::decode(answer.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, answer);
    let Some(save_memory_response::Outcome::Refused(refused)) = back.outcome else {
        panic!("the answer is refused");
    };
    assert_eq!(refused.reason(), MemoryRefusalReason::Secret);

    let request = SaveMemoryRequest {
        title: "Gates run in CI".to_owned(),
        applies_when: "a stage wants to run the gates".to_owned(),
        body: "Run the targeted tests only.".to_owned(),
        scope: Some(MemoryScope {
            scope: Some(memory_scope::Scope::Component(ComponentScope {
                name: "api".to_owned(),
            })),
        }),
        paths: vec!["crates/proto/**".to_owned()],
        evidence: None,
    };
    let back = SaveMemoryRequest::decode(request.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, request);
    assert_eq!(back.evidence, None);
}

#[test]
fn recall_request_and_match() {
    let matched = message(&format!("{PACKAGE}.RecallMatch"));
    assert_eq!(
        field_names(&matched),
        names(&["path", "title", "applies_when", "scope", "text", "sha256"])
    );
    assert_message_kind(&matched, "scope", "MemoryScope");

    let request = message(&format!("{PACKAGE}.RecallRequest"));
    assert_eq!(field_names(&request), names(&["query", "scopes", "limit"]));
    assert!(field(&request, "scopes").is_list(), "scopes is repeated");
    assert_message_kind(&request, "scopes", "MemoryScope");
    assert_eq!(field(&request, "limit").kind(), Kind::Uint32);
    assert_says(
        &comment(&format!("{PACKAGE}.RecallRequest.limit")),
        "`INVALID_ARGUMENT`",
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.RecallResponse"))),
        names(&["matches"])
    );

    let request = RecallRequest {
        query: "gates".to_owned(),
        scopes: vec![
            MemoryScope {
                scope: Some(memory_scope::Scope::Project(ProjectScope {})),
            },
            MemoryScope {
                scope: Some(memory_scope::Scope::Stage(StageScope {
                    step: "implement".to_owned(),
                })),
            },
        ],
        limit: 5,
    };
    let back = RecallRequest::decode(request.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, request);
    assert_eq!(back.scopes.len(), 2);

    let RecallMatch {
        path,
        title,
        applies_when,
        scope,
        text,
        sha256,
    } = RecallMatch::default();
    let _: (String, String, String, Option<MemoryScope>, String, String) =
        (path, title, applies_when, scope, text, sha256);
}

#[test]
fn other_methods_carry_the_design_fields() {
    let BindStageRequest { job_id, step } = BindStageRequest::default();
    let _: (String, String) = (job_id, step);
    let BindStageResponse { pin } = BindStageResponse::default();
    let _: String = pin;
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.BindStageRequest"))),
        names(&["job_id", "step"])
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.BindStageResponse"))),
        names(&["pin"])
    );

    let EndJobRequest { job_id } = EndJobRequest::default();
    let _: String = job_id;
    let EndJobResponse {} = EndJobResponse::default();
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.EndJobResponse"))),
        names(&[])
    );

    let ProjectFactsRequest {} = ProjectFactsRequest::default();
    let ProjectFactsResponse { repositories } = ProjectFactsResponse::default();
    let _: Vec<ProjectRepository> = repositories;
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.ProjectRepository"))),
        names(&["repo_key", "owner_name", "work_branch"])
    );
    assert_says(
        &comment(&format!("{PACKAGE}.ProjectRepository.owner_name")),
        "`owner/name`",
    );
    assert_says(
        &comment(&format!("{PACKAGE}.JobToolsService.ProjectFacts")),
        "`UNAVAILABLE`",
    );

    let StatusRequest {} = StatusRequest::default();
    let status = StatusResponse {
        runner_version: "0.1.0".to_owned(),
        plane_connection: PlaneConnectionState::Connected.into(),
    };
    let back = StatusResponse::decode(status.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back.plane_connection(), PlaneConnectionState::Connected);
    assert_eq!(back.runner_version, "0.1.0");
    let states: BTreeSet<String> = pool()
        .get_enum_by_name(&format!("{PACKAGE}.PlaneConnectionState"))
        .expect("PlaneConnectionState is defined")
        .values()
        .map(|value| value.name().to_owned())
        .collect();
    assert_eq!(
        states,
        names(&[
            "PLANE_CONNECTION_STATE_UNSPECIFIED",
            "PLANE_CONNECTION_STATE_CONNECTED",
            "PLANE_CONNECTION_STATE_DISCONNECTED",
        ])
    );
}

#[test]
fn report_push_carries_the_pushed_head() {
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.ReportPushRequest"))),
        names(&[
            "owner_name",
            "branch",
            "previous_head",
            "head",
            "shape_kept"
        ])
    );
    assert_eq!(
        field(
            &message(&format!("{PACKAGE}.ReportPushRequest")),
            "shape_kept"
        )
        .kind(),
        Kind::Bool
    );
    assert_eq!(
        field_names(&message(&format!("{PACKAGE}.ReportPushResponse"))),
        names(&[])
    );
    let service = comment(&format!("{PACKAGE}.JobToolsService.ReportPush"));
    assert_says(&service, "`NOT_FOUND`");
    assert_says(&service, "`UNAVAILABLE`");

    let request = ReportPushRequest {
        owner_name: "mintswarm/mintswarm".to_owned(),
        branch: "mintswarm/641-approval-shape".to_owned(),
        previous_head: "a".repeat(40),
        head: "b".repeat(40),
        shape_kept: true,
    };
    let back = ReportPushRequest::decode(request.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, request);
    let ReportPushResponse {} = ReportPushResponse::default();
}

#[test]
fn binding_metadata_is_documented() {
    let service = comment(&format!("{PACKAGE}.JobToolsService"));
    for phrase in [
        "`x-mintswarm-job",
        "`x-mintswarm-step",
        "`RepoKey`",
        "applies to `SaveMemory` and `Recall` only",
        "`BindStage`, `EndJob`, `ProjectFacts`, `Status` and `ReportPush` ignore it",
        "step without a job",
        "`INVALID_ARGUMENT`",
        "`FAILED_PRECONDITION`",
        "`run/tools.sock`",
    ] {
        assert_says(&service, phrase);
    }
}

#[test]
fn every_element_is_commented() {
    let file = file(JOB_TOOLS_PROTO);
    for message in file.messages() {
        let _ = comment(message.full_name());
        for field in message.fields() {
            let _ = comment(field.full_name());
        }
        for oneof in message.oneofs() {
            if !oneof.is_synthetic() {
                let _ = comment(oneof.full_name());
            }
        }
    }
    for enumeration in file.enums() {
        let _ = comment(enumeration.full_name());
        for value in enumeration.values() {
            let _ = comment(&format!("{PACKAGE}.{}", value.name()));
        }
    }
    for method in METHODS {
        let _ = comment(&format!("{PACKAGE}.JobToolsService.{method}"));
    }
}

/// Names the generated tonic client, server and service trait from outside
/// the crate, so they are proven exported.
#[test]
fn client_and_server_are_exported() {
    let _ = std::mem::size_of::<
        job_tools_service_client::JobToolsServiceClient<tonic::transport::Channel>,
    >();
    let server = job_tools_service_server::JobToolsServiceServer::new(Unimplemented);
    let _ = server.max_decoding_message_size(1024 * 1024);
}

/// A server that answers nothing. It implements exactly the seven unary RPCs, so
/// a missing or extra RPC, or a streaming one, fails to compile.
struct Unimplemented;

#[tonic::async_trait]
impl job_tools_service_server::JobToolsService for Unimplemented {
    async fn save_memory(
        &self,
        _: tonic::Request<SaveMemoryRequest>,
    ) -> Result<tonic::Response<SaveMemoryResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("save_memory"))
    }

    async fn recall(
        &self,
        _: tonic::Request<RecallRequest>,
    ) -> Result<tonic::Response<RecallResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("recall"))
    }

    async fn bind_stage(
        &self,
        _: tonic::Request<BindStageRequest>,
    ) -> Result<tonic::Response<BindStageResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("bind_stage"))
    }

    async fn end_job(
        &self,
        _: tonic::Request<EndJobRequest>,
    ) -> Result<tonic::Response<EndJobResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("end_job"))
    }

    async fn project_facts(
        &self,
        _: tonic::Request<ProjectFactsRequest>,
    ) -> Result<tonic::Response<ProjectFactsResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("project_facts"))
    }

    async fn status(
        &self,
        _: tonic::Request<StatusRequest>,
    ) -> Result<tonic::Response<StatusResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("status"))
    }

    async fn report_push(
        &self,
        _: tonic::Request<ReportPushRequest>,
    ) -> Result<tonic::Response<ReportPushResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("report_push"))
    }
}

/// The embedded descriptor set.
fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The file named `name`.
fn file(name: &str) -> FileDescriptor {
    pool()
        .get_file_by_name(name)
        .unwrap_or_else(|| panic!("the descriptor set holds {name}"))
}

/// The message named `full_name`.
fn message(full_name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(full_name)
        .unwrap_or_else(|| panic!("the descriptor set defines {full_name}"))
}

/// The field named `name` of `message`.
fn field(message: &MessageDescriptor, name: &str) -> prost_reflect::FieldDescriptor {
    message
        .get_field_by_name(name)
        .unwrap_or_else(|| panic!("{} has no field {name}", message.full_name()))
}

/// The names of `message`'s fields.
fn field_names(message: &MessageDescriptor) -> BTreeSet<String> {
    message
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
}

/// `names` as an owned set.
fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// Asserts that `message`'s field `name` holds the package's message `type_name`.
fn assert_message_kind(message: &MessageDescriptor, name: &str, type_name: &str) {
    let Kind::Message(held) = field(message, name).kind() else {
        panic!("{}.{name} is not a message", message.full_name());
    };
    assert_eq!(held.full_name(), format!("{PACKAGE}.{type_name}"));
}

/// Asserts that the message named `full_name` has exactly one oneof, `oneof`,
/// whose cases are exactly `cases`.
fn assert_oneof(full_name: &str, oneof: &str, cases: &[&str]) {
    let message = message(full_name);
    let oneofs: Vec<_> = message.oneofs().collect();
    assert_eq!(oneofs.len(), 1, "{full_name} has exactly one oneof");
    assert_eq!(oneofs[0].name(), oneof);
    let held: BTreeSet<String> = oneofs[0]
        .fields()
        .map(|field| field.name().to_owned())
        .collect();
    assert_eq!(held, names(cases), "the cases of {full_name}.{oneof}");
    assert_eq!(field_names(&message), names(cases));
}

/// The leading comment of the element named `full_name`.
fn comment(full_name: &str) -> String {
    mintswarm_proto::leading_comment(full_name)
        .unwrap_or_else(|| panic!("`{full_name}` has no leading comment"))
}

fn assert_says(comment: &str, phrase: &str) {
    assert!(
        comment.contains(phrase),
        "the comment does not say `{phrase}`: {comment}"
    );
}
