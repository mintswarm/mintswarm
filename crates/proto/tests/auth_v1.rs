//! The `mintswarm.auth.v1` contract (design #634, §5 and §13): its value
//! sets, field shapes and HTTP annotations, checked against the embedded
//! descriptor set through `mintswarm_proto::descriptor_pool`; the redaction
//! of every `Secret` it holds; and the exported tonic client and server.

#![cfg(test)]

use std::collections::BTreeSet;
use std::path::Path;

use mintswarm_proto::auth::v1::{
    BeginFreshSignInResponse, BeginLinkResponse, BeginLoginResponse, CompleteFreshSignInRequest,
    CompleteLinkRequest, CompleteLoginRequest, CompleteLoginResponse, DeviceChallenge,
    GetSessionRequest, LoopbackRedirect, PollDeviceLinkRequest, PollDeviceLoginRequest,
    PollDeviceLoginResponse, PollFreshSignInRequest, SessionGrant, auth_service_client,
    auth_service_server, begin_fresh_sign_in_response, begin_link_response, begin_login_response,
    complete_login_request, poll_device_login_response,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::json;
use mintswarm_proto::prost_types::{
    DescriptorProto, Duration, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorSet,
    Timestamp,
};
use prost_reflect::{DescriptorPool, Kind, MessageDescriptor};

/// A value no formatting should ever print.
const SENTINEL: &str = "sentinel-secret-5c1d";

/// The full name of the shared `Secret`.
const SECRET: &str = ".mintswarm.common.v1.Secret";

/// Every `mintswarm.auth.v1` message that holds a `Secret`, directly or
/// nested. A change that adds a `Secret` to another message must add that
/// message here and to `secrets_are_redacted`.
const SECRET_HOLDERS: [&str; 14] = [
    "DeviceChallenge",
    "BeginLoginResponse",
    "BeginLinkResponse",
    "PollDeviceLoginRequest",
    "PollDeviceLoginResponse",
    "PollDeviceLinkRequest",
    "LoopbackRedirect",
    "SessionGrant",
    "CompleteLoginRequest",
    "CompleteLoginResponse",
    "CompleteLinkRequest",
    "BeginFreshSignInResponse",
    "PollFreshSignInRequest",
    "CompleteFreshSignInRequest",
];

/// The 19 RPCs of `AuthService`.
const RPCS: [&str; 19] = [
    "ListProviders",
    "BeginLogin",
    "PollDeviceLogin",
    "CompleteLogin",
    "GetSession",
    "ListSessions",
    "RevokeSession",
    "Logout",
    "BeginLink",
    "PollDeviceLink",
    "CompleteLink",
    "Unlink",
    "GetLink",
    "BeginFreshSignIn",
    "PollFreshSignIn",
    "CompleteFreshSignIn",
    "BeginHostConfirm",
    "GetAcceptedState",
    "AcceptOwners",
];

/// The RPCs that carry a `google.api.http` annotation (design #634, §13).
const ANNOTATED: [&str; 9] = [
    "ListProviders",
    "GetSession",
    "ListSessions",
    "RevokeSession",
    "GetLink",
    "Unlink",
    "BeginHostConfirm",
    "GetAcceptedState",
    "AcceptOwners",
];

/// The embedded descriptor set.
fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// Every file of the embedded descriptor set, as `prost_types` descriptors.
fn compiled() -> FileDescriptorSet {
    FileDescriptorSet {
        file: pool().file_descriptor_protos().cloned().collect(),
    }
}

/// The descriptor of the `mintswarm.auth.v1` message `name`.
fn message(name: &str) -> DescriptorProto {
    compiled()
        .file
        .into_iter()
        .filter(|file| file.package() == "mintswarm.auth.v1")
        .flat_map(|file| file.message_type)
        .find(|candidate| candidate.name() == name)
        .unwrap_or_else(|| panic!("mintswarm.auth.v1 defines {name}"))
}

/// The field `field` of the `mintswarm.auth.v1` message `name`.
fn field(name: &str, field: &str) -> FieldDescriptorProto {
    message(name)
        .field
        .into_iter()
        .find(|candidate| candidate.name() == field)
        .unwrap_or_else(|| panic!("no field {name}.{field}"))
}

/// The descriptor of the `mintswarm.auth.v1` enum `name`.
fn enumeration(name: &str) -> EnumDescriptorProto {
    compiled()
        .file
        .into_iter()
        .filter(|file| file.package() == "mintswarm.auth.v1")
        .flat_map(|file| file.enum_type)
        .find(|candidate| candidate.name() == name)
        .unwrap_or_else(|| panic!("mintswarm.auth.v1 defines {name}"))
}

/// Asserts that the enum `name` has `<prefix>_UNSPECIFIED = 0` and exactly
/// the values `<prefix>_<VALUE>` for each lowercase `value` besides it.
fn assert_values(name: &str, prefix: &str, values: &[&str]) {
    let descriptor = enumeration(name);
    let zero = descriptor
        .value
        .iter()
        .find(|value| value.number() == 0)
        .unwrap_or_else(|| panic!("{name} has no zero value"));
    assert_eq!(zero.name(), format!("{prefix}_UNSPECIFIED"));

    let found: BTreeSet<String> = descriptor
        .value
        .iter()
        .filter(|value| value.number() != 0)
        .map(|value| value.name().to_owned())
        .collect();
    let expected: BTreeSet<String> = values
        .iter()
        .map(|value| format!("{prefix}_{}", value.to_ascii_uppercase()))
        .collect();
    assert_eq!(found, expected, "{name}");
}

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

/// One redaction case: a message's name with its `Debug` output, both forms,
/// and its JSON.
struct Case {
    name: &'static str,
    printed: [String; 2],
    written: String,
}

fn case<M: prost::Message + prost::Name + std::fmt::Debug>(
    name: &'static str,
    message: &M,
) -> Case {
    Case {
        name,
        printed: [format!("{message:?}"), format!("{message:#?}")],
        written: to_json(message),
    }
}

fn challenge() -> DeviceChallenge {
    DeviceChallenge {
        user_code: "ABCD-1234".to_owned(),
        verification_url: "https://github.com/login/device".to_owned(),
        interval: Some(Duration {
            seconds: 5,
            nanos: 0,
        }),
        expires_at: Some(Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
        handle: secret(),
        description: "mintswarm login from the mintswarm CLI on host laptop, started 2027-01-15T08:00:00.000Z"
            .to_owned(),
    }
}

fn redirect() -> LoopbackRedirect {
    LoopbackRedirect {
        code: secret(),
        state: "state-1".to_owned(),
    }
}

fn grant() -> SessionGrant {
    SessionGrant {
        session_id: "session-1".to_owned(),
        token: secret(),
        expires_at: Some(Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
        idle_limit: Some(Duration {
            seconds: 86_400,
            nanos: 0,
        }),
    }
}

/// Every message of `SECRET_HOLDERS` prints and writes `Secret(<redacted>)`
/// or `{"value":"<redacted>"}`, never the value; `CompleteLoginRequest` in
/// both credentials cases.
#[test]
fn secrets_are_redacted() {
    let cases = [
        case("DeviceChallenge", &challenge()),
        case(
            "BeginLoginResponse",
            &BeginLoginResponse {
                start: Some(begin_login_response::Start::Device(challenge())),
            },
        ),
        case(
            "BeginLinkResponse",
            &BeginLinkResponse {
                start: Some(begin_link_response::Start::Device(challenge())),
            },
        ),
        case(
            "PollDeviceLoginRequest",
            &PollDeviceLoginRequest { handle: secret() },
        ),
        case(
            "PollDeviceLoginResponse",
            &PollDeviceLoginResponse {
                result: Some(poll_device_login_response::Result::Session(grant())),
            },
        ),
        case(
            "PollDeviceLinkRequest",
            &PollDeviceLinkRequest { handle: secret() },
        ),
        case("LoopbackRedirect", &redirect()),
        case("SessionGrant", &grant()),
        case(
            "CompleteLoginRequest",
            &CompleteLoginRequest {
                provider: "token".to_owned(),
                client_kind: mintswarm_proto::auth::v1::ClientKind::Cli.into(),
                host: "laptop".to_owned(),
                credentials: Some(complete_login_request::Credentials::Token(Secret {
                    value: SENTINEL.to_owned(),
                })),
            },
        ),
        case(
            "CompleteLoginRequest",
            &CompleteLoginRequest {
                provider: "oidc".to_owned(),
                client_kind: mintswarm_proto::auth::v1::ClientKind::ConsoleMcp.into(),
                host: "laptop".to_owned(),
                credentials: Some(complete_login_request::Credentials::Redirect(redirect())),
            },
        ),
        case(
            "CompleteLoginResponse",
            &CompleteLoginResponse {
                session: Some(grant()),
            },
        ),
        case(
            "CompleteLinkRequest",
            &CompleteLinkRequest {
                redirect: Some(redirect()),
            },
        ),
        case(
            "BeginFreshSignInResponse",
            &BeginFreshSignInResponse {
                start: Some(begin_fresh_sign_in_response::Start::Device(challenge())),
            },
        ),
        case(
            "PollFreshSignInRequest",
            &PollFreshSignInRequest { handle: secret() },
        ),
        case(
            "CompleteFreshSignInRequest",
            &CompleteFreshSignInRequest {
                provider: "github".to_owned(),
                redirect: Some(redirect()),
            },
        ),
    ];

    let covered: BTreeSet<&str> = cases.iter().map(|case| case.name).collect();
    assert_eq!(covered, BTreeSet::from(SECRET_HOLDERS));

    for Case {
        name,
        printed,
        written,
    } in &cases
    {
        for printed in printed {
            assert!(
                !printed.contains(SENTINEL),
                "{name} prints its secret: {printed}"
            );
            assert!(
                printed.contains("Secret(<redacted>)"),
                "{name} does not print the redaction: {printed}"
            );
        }
        assert!(
            !written.contains(SENTINEL),
            "{name} writes its secret: {written}"
        );
        assert!(
            written.contains(r#"{"value":"<redacted>"}"#),
            "{name} does not write the redaction: {written}"
        );
    }
}

/// Whether `message` reaches a `Secret` through its fields, at any depth.
fn reaches_secret(message: &MessageDescriptor, seen: &mut BTreeSet<String>) -> bool {
    if format!(".{}", message.full_name()) == SECRET {
        return true;
    }
    if !seen.insert(message.full_name().to_owned()) {
        return false;
    }
    message.fields().any(|field| match field.kind() {
        Kind::Message(inner) => reaches_secret(&inner, seen),
        _ => false,
    })
}

/// A walk over the package's descriptors finds exactly `SECRET_HOLDERS`, so
/// the redaction test covers every message that holds a `Secret`.
#[test]
fn every_secret_holder_is_covered() {
    let holders: BTreeSet<String> = pool()
        .all_messages()
        .filter(|message| message.package_name() == "mintswarm.auth.v1")
        .filter(|message| reaches_secret(message, &mut BTreeSet::new()))
        .map(|message| message.name().to_owned())
        .collect();
    let expected: BTreeSet<String> = SECRET_HOLDERS.iter().map(|&name| name.to_owned()).collect();
    assert_eq!(holders, expected);
}

/// No JSON that holds a `Secret` is read; a message without one parses.
#[test]
fn secret_is_never_read_from_json() {
    assert!(
        json::deserialize::<CompleteLoginRequest, _>(serde_json::json!({
            "provider": "token",
            "clientKind": "CLIENT_KIND_CLI",
            "token": {"value": "x"},
        }))
        .is_err()
    );
    assert!(
        json::deserialize::<PollDeviceLoginRequest, _>(serde_json::json!({
            "handle": {"value": "x"},
        }))
        .is_err()
    );
    assert!(
        json::deserialize::<PollDeviceLinkRequest, _>(serde_json::json!({
            "handle": {"value": "x"},
        }))
        .is_err()
    );
    assert!(
        json::deserialize::<CompleteLinkRequest, _>(serde_json::json!({
            "redirect": {"code": {"value": "x"}, "state": "state-1"},
        }))
        .is_err()
    );

    let _: GetSessionRequest = json::deserialize(serde_json::json!({})).expect("parses");
    let parsed: CompleteLoginRequest = json::deserialize(serde_json::json!({
        "provider": "github",
        "clientKind": "CLIENT_KIND_CLI",
        "host": "laptop",
    }))
    .expect("parses");
    assert_eq!(parsed.credentials, None);
    assert_eq!(parsed.provider, "github");
}

#[test]
fn availability_state_values() {
    assert_values(
        "AvailabilityState",
        "AVAILABILITY_STATE",
        &["act", "confirm", "open_on_github", "hidden"],
    );
}

#[test]
fn availability_reason_values() {
    assert_values(
        "AvailabilityReason",
        "AVAILABILITY_REASON",
        &[
            "no_link",
            "link_broken",
            "insufficient_role",
            "not_trusted",
            "app_permission_missing",
            "endpoint_refuses_user_token",
            "non_interactive_session",
            "acting_disabled",
            "github_refused",
        ],
    );
}

/// The detail of a refused write (design #634, §9, A4) holds exactly the
/// action, the reason and the fallback URL.
#[test]
fn action_refusal_has_its_fields() {
    use mintswarm_proto::prost_types::field_descriptor_proto::{Label, Type};

    let fields: Vec<(String, i32, Type, Label, String)> = message("ActionRefusal")
        .field
        .iter()
        .map(|field| {
            (
                field.name().to_owned(),
                field.number(),
                field.r#type(),
                field.label(),
                field.type_name().to_owned(),
            )
        })
        .collect();
    let expected = [
        (
            "action",
            1,
            Type::Enum,
            Label::Optional,
            ".mintswarm.auth.v1.ActionKind",
        ),
        (
            "reason",
            2,
            Type::Enum,
            Label::Optional,
            ".mintswarm.auth.v1.AvailabilityReason",
        ),
        ("url", 3, Type::String, Label::Optional, ""),
    ]
    .map(|(name, number, kind, label, type_name)| {
        (name.to_owned(), number, kind, label, type_name.to_owned())
    });
    assert_eq!(fields, expected);
}

#[test]
fn action_kind_values() {
    assert_values(
        "ActionKind",
        "ACTION_KIND",
        &[
            "comment",
            "edit_comment",
            "react",
            "update_artefact",
            "add_label",
            "remove_label",
            "set_field",
            "review",
            "approve_design",
            "approve_plan",
            "approve_decomposition",
            "settings_write",
            "branch_protection",
            "rulesets",
            "repository_settings",
            "issue_types",
            "issue_fields",
            "merge",
            "accept_owners",
            "runner_registration_token",
            "login_token",
            "revoke_any_session",
            "plane_settings",
        ],
    );
}

#[test]
fn accepted_branch_values() {
    assert_values(
        "AcceptedBranch",
        "ACCEPTED_BRANCH",
        &["default", "settings"],
    );
}

#[test]
fn ownership_changes_values() {
    assert_values(
        "OwnershipChanges",
        "OWNERSHIP_CHANGES",
        &["github", "reviewed"],
    );
}

#[test]
fn branch_rule_kind_values() {
    assert_values(
        "BranchRuleKind",
        "BRANCH_RULE_KIND",
        &["code_owner_review", "dismiss_stale_approvals"],
    );
}

/// A branch rule is either read from GitHub or stated by the operator.
#[test]
fn rule_source_values() {
    assert_values("RuleSource", "RULE_SOURCE", &["github", "operator"]);
}

/// `Session.admin_window` says whether the window is open, and when it
/// closes (design #634, §13).
#[test]
fn session_has_an_admin_window() {
    use mintswarm_proto::prost_types::field_descriptor_proto::Type;

    assert_eq!(
        field("Session", "admin_window").type_name(),
        ".mintswarm.auth.v1.AdminWindow"
    );
    assert_eq!(field("AdminWindow", "open").r#type(), Type::Bool);
    assert_eq!(
        field("AdminWindow", "purpose").type_name(),
        ".mintswarm.auth.v1.ActionKind"
    );
    assert_eq!(
        field("AdminWindow", "closes_at").type_name(),
        ".google.protobuf.Timestamp"
    );
}

/// A host confirmation names its purpose as an `ActionKind`, and its
/// one-time code is a plain string, not a `Secret`, so the HTTP JSON route
/// returns it.
#[test]
fn host_confirmation_takes_a_purpose_and_returns_a_code() {
    use mintswarm_proto::prost_types::field_descriptor_proto::Type;

    assert_eq!(
        field("BeginHostConfirmRequest", "purpose").type_name(),
        ".mintswarm.auth.v1.ActionKind"
    );
    let code = field("BeginHostConfirmResponse", "code");
    assert_eq!(code.r#type(), Type::String);
    assert_ne!(code.type_name(), SECRET);
    assert_eq!(
        field("BeginHostConfirmResponse", "expires_at").type_name(),
        ".google.protobuf.Timestamp"
    );
}

/// Each branch of `GetAcceptedState` marks its rules as read from GitHub or
/// stated by the operator, and carries the caller's `accept_owners`
/// availability.
#[test]
fn accepted_state_marks_rules_and_carries_availability() {
    assert_eq!(
        field("GetAcceptedStateResponse", "branches").type_name(),
        ".mintswarm.auth.v1.AcceptedBranchState"
    );
    assert_eq!(
        field("AcceptedBranchState", "rules").type_name(),
        ".mintswarm.auth.v1.BranchRule"
    );
    assert_eq!(
        field("BranchRule", "source").type_name(),
        ".mintswarm.auth.v1.RuleSource"
    );
    assert_eq!(
        field("AcceptedBranchState", "accept_owners").type_name(),
        ".mintswarm.auth.v1.ActionAvailability"
    );
    assert_eq!(
        field("PendingChange", "diff").type_name(),
        ".mintswarm.watch.v1.UntrustedText"
    );
}

/// `AcceptedBranchState.code_owner_review_warning` is field 9, a bool, so
/// the plane warns installation administrators of a branch whose rules, read
/// from GitHub, do not require Code Owners review.
#[test]
fn accepted_state_carries_the_code_owner_review_warning() {
    use mintswarm_proto::prost_types::field_descriptor_proto::Type;

    let warning = field("AcceptedBranchState", "code_owner_review_warning");
    assert_eq!(warning.number(), 9);
    assert_eq!(warning.r#type(), Type::Bool);
}

/// `AcceptedBranchState.provider_conflict` is field 10, a `ProviderConflict`
/// of the accepted commit (field 1, a string) and the refused provider ids
/// (field 2, a repeated string), so the plane shows the settings location's
/// provider conflict.
#[test]
fn accepted_state_carries_the_provider_conflict() {
    use mintswarm_proto::prost_types::field_descriptor_proto::{Label, Type};

    let conflict = field("AcceptedBranchState", "provider_conflict");
    assert_eq!(conflict.number(), 10);
    assert_eq!(conflict.r#type(), Type::Message);
    assert_eq!(conflict.type_name(), ".mintswarm.auth.v1.ProviderConflict");

    let commit = field("ProviderConflict", "commit");
    assert_eq!(commit.number(), 1);
    assert_eq!(commit.r#type(), Type::String);
    assert_eq!(commit.label(), Label::Optional);

    let ids = field("ProviderConflict", "provider_ids");
    assert_eq!(ids.number(), 2);
    assert_eq!(ids.r#type(), Type::String);
    assert_eq!(ids.label(), Label::Repeated);
}

#[test]
fn client_kind_values() {
    assert_values("ClientKind", "CLIENT_KIND", &["web", "cli", "console_mcp"]);
}

#[test]
fn link_state_values() {
    assert_values(
        "LinkState",
        "LINK_STATE",
        &["active", "refresh_failed", "revoked"],
    );
}

/// The service has exactly the 19 RPCs, and `google.api.http` is set on
/// exactly the nine of design #634, §13, read from the extension options the
/// embedded descriptor set keeps.
#[test]
fn http_annotations() {
    let pool = pool();
    let service = pool
        .get_service_by_name("mintswarm.auth.v1.AuthService")
        .expect("auth.proto defines AuthService");
    let http = pool
        .get_extension_by_name("google.api.http")
        .expect("the pool holds google.api.http");

    let methods: BTreeSet<String> = service
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    let expected: BTreeSet<String> = RPCS.iter().map(|&name| name.to_owned()).collect();
    assert_eq!(methods, expected);

    let annotated: BTreeSet<String> = service
        .methods()
        .filter(|method| method.options().has_extension(&http))
        .map(|method| method.name().to_owned())
        .collect();
    let expected: BTreeSet<String> = ANNOTATED.iter().map(|&name| name.to_owned()).collect();
    assert_eq!(annotated, expected);
}

#[test]
fn begin_login_takes_a_client_kind() {
    assert_eq!(
        field("BeginLoginRequest", "client_kind").type_name(),
        ".mintswarm.auth.v1.ClientKind"
    );
}

#[test]
fn get_link_returns_a_link_state() {
    assert_eq!(
        field("GetLinkResponse", "link").type_name(),
        ".mintswarm.auth.v1.Link"
    );
    assert_eq!(
        field("Link", "state").type_name(),
        ".mintswarm.auth.v1.LinkState"
    );
}

/// `CompleteLogin` and `PollDeviceLogin` return a `SessionGrant`, whose token
/// is a `Secret` with its absolute expiry and idle limit.
#[test]
fn session_token_is_a_secret_with_limits() {
    for (message, name) in [
        ("CompleteLoginResponse", "session"),
        ("PollDeviceLoginResponse", "session"),
    ] {
        assert_eq!(
            field(message, name).type_name(),
            ".mintswarm.auth.v1.SessionGrant",
            "{message}.{name}"
        );
    }
    assert_eq!(field("SessionGrant", "token").type_name(), SECRET);
    assert_eq!(
        field("SessionGrant", "expires_at").type_name(),
        ".google.protobuf.Timestamp"
    );
    assert_eq!(
        field("SessionGrant", "idle_limit").type_name(),
        ".google.protobuf.Duration"
    );
}

#[test]
fn get_link_holds_no_token() {
    for name in ["GetLinkResponse", "Link"] {
        for field in message(name).field {
            assert_ne!(field.type_name(), SECRET, "{name}.{}", field.name());
            assert!(
                !field.name().contains("token"),
                "{name}.{} names a token",
                field.name()
            );
        }
    }
    let _ = field("Link", "state");
    let _ = field("Link", "login");
}

/// `build.rs` keeps the vendored `google.api` files out of code generation.
#[test]
fn no_google_api_module_is_generated() {
    let out = Path::new(env!("OUT_DIR"));
    assert!(out.join("mintswarm.auth.v1.rs").is_file());
    assert!(out.join("mintswarm.common.v1.rs").is_file());
    assert!(!out.join("google.api.rs").exists());
}

/// Names the generated tonic client and server from outside the crate, so
/// they are proven exported.
#[test]
fn client_and_server_are_exported() {
    let _ =
        std::mem::size_of::<auth_service_client::AuthServiceClient<tonic::transport::Channel>>();
    let _ = server_size::<Never>;
}

/// The size of the generated server over `T`; naming it proves the server
/// and its service trait exported.
fn server_size<T: auth_service_server::AuthService>() -> usize {
    std::mem::size_of::<auth_service_server::AuthServiceServer<T>>()
}

/// A service that is never built; it only lets `server_size` be named.
enum Never {}

#[tonic::async_trait]
impl auth_service_server::AuthService for Never {
    async fn list_providers(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::ListProvidersRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::ListProvidersResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn begin_login(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::BeginLoginRequest>,
    ) -> Result<tonic::Response<BeginLoginResponse>, tonic::Status> {
        match *self {}
    }
    async fn poll_device_login(
        &self,
        _: tonic::Request<PollDeviceLoginRequest>,
    ) -> Result<tonic::Response<PollDeviceLoginResponse>, tonic::Status> {
        match *self {}
    }
    async fn complete_login(
        &self,
        _: tonic::Request<CompleteLoginRequest>,
    ) -> Result<tonic::Response<CompleteLoginResponse>, tonic::Status> {
        match *self {}
    }
    async fn get_session(
        &self,
        _: tonic::Request<GetSessionRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::GetSessionResponse>, tonic::Status> {
        match *self {}
    }
    async fn list_sessions(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::ListSessionsRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::ListSessionsResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn revoke_session(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::RevokeSessionRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::RevokeSessionResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn logout(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::LogoutRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::LogoutResponse>, tonic::Status> {
        match *self {}
    }
    async fn begin_link(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::BeginLinkRequest>,
    ) -> Result<tonic::Response<BeginLinkResponse>, tonic::Status> {
        match *self {}
    }
    async fn poll_device_link(
        &self,
        _: tonic::Request<PollDeviceLinkRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::PollDeviceLinkResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn complete_link(
        &self,
        _: tonic::Request<CompleteLinkRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::CompleteLinkResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn unlink(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::UnlinkRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::UnlinkResponse>, tonic::Status> {
        match *self {}
    }
    async fn get_link(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::GetLinkRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::GetLinkResponse>, tonic::Status> {
        match *self {}
    }
    async fn begin_fresh_sign_in(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::BeginFreshSignInRequest>,
    ) -> Result<tonic::Response<BeginFreshSignInResponse>, tonic::Status> {
        match *self {}
    }
    async fn poll_fresh_sign_in(
        &self,
        _: tonic::Request<PollFreshSignInRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::PollFreshSignInResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn complete_fresh_sign_in(
        &self,
        _: tonic::Request<CompleteFreshSignInRequest>,
    ) -> Result<
        tonic::Response<mintswarm_proto::auth::v1::CompleteFreshSignInResponse>,
        tonic::Status,
    > {
        match *self {}
    }
    async fn begin_host_confirm(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::BeginHostConfirmRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::BeginHostConfirmResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn get_accepted_state(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::GetAcceptedStateRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::GetAcceptedStateResponse>, tonic::Status>
    {
        match *self {}
    }
    async fn accept_owners(
        &self,
        _: tonic::Request<mintswarm_proto::auth::v1::AcceptOwnersRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::auth::v1::AcceptOwnersResponse>, tonic::Status>
    {
        match *self {}
    }
}
