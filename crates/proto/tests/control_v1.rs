//! The `mintswarm.control.v1` contract (design #578, §6, and design #577,
//! §5 and §6): `ObserveService`'s RPCs and their HTTP routes, the value sets
//! of its enums, its request and response shapes, the budget's messages (design
//! #1892, §4.1), the `Directive` resource, the `Warning` resource (design
//! #1892, §5.2), the review log's messages (design #1893, §5), `ControlService`'s
//! directive calls, their routes, results and error
//! reasons, checked against the embedded descriptor set through
//! `mintswarm_proto::descriptor_pool`; the exported tonic clients and
//! servers; and the vendored `google.rpc` files, kept out of code
//! generation.

#![cfg(test)]

use std::path::Path;

use mintswarm_proto::control::v1::{
    AcknowledgeDirectiveRequest, Budget, Directive, GetBudgetRequest, GetItemRequest,
    GetJobRequest, GetPullRequest, Item, Job, ListDirectivesRequest, ListDirectivesResponse,
    ListItemsRequest, ListItemsResponse, ListJobsRequest, ListJobsResponse, ListProjectsRequest,
    ListProjectsResponse, ListPullsRequest, ListPullsResponse, ListReviewLogRequest,
    ListReviewLogResponse, ListStageRunsRequest, ListStageRunsResponse, ListWarningsRequest,
    ListWarningsResponse, Pull, ReleaseDirectiveRequest, ReleaseDirectiveResponse,
    RenewDirectivesRequest, RenewDirectivesResponse, control_service_client,
    control_service_server, observe_service_client, observe_service_server,
};
use prost_reflect::{DescriptorPool, Kind, MessageDescriptor, Value};

/// The package's full name.
const PACKAGE: &str = "mintswarm.control.v1";

/// Each of `ObserveService`'s RPCs with the `get` path of its route, as §6
/// gives them.
const ROUTES: &[(&str, &str)] = &[
    ("ListProjects", "/v1/projects"),
    ("ListItems", "/v1/projects/{project}/items"),
    ("GetItem", "/v1/projects/{project}/items/{number}"),
    ("ListPulls", "/v1/projects/{project}/pulls"),
    (
        "GetPull",
        "/v1/projects/{project}/pulls/{owner}/{repo}/{number}",
    ),
    ("ListJobs", "/v1/projects/{project}/jobs"),
    ("GetJob", "/v1/jobs/{job}"),
    ("ListStageRuns", "/v1/projects/{project}/runs"),
    ("GetBudget", "/v1/projects/{project}/budget"),
    ("ListDirectives", "/v1/projects/{project}/directives"),
    ("ListWarnings", "/v1/projects/{project}/warnings"),
    ("ListReviewLog", "/v1/projects/{project}/review-log"),
];

/// Each request's fields, in number order, from 1.
const REQUESTS: &[(&str, &[&str])] = &[
    ("ListProjectsRequest", &["page_size", "page_token"]),
    (
        "ListItemsRequest",
        &[
            "project",
            "states",
            "open",
            "kinds",
            "waiting_on",
            "waiting",
            "admitted",
            "parent",
            "updated_after",
            "view",
            "page_size",
            "page_token",
        ],
    ),
    ("GetItemRequest", &["project", "number", "view"]),
    (
        "ListPullsRequest",
        &[
            "project",
            "repositories",
            "phases",
            "item",
            "linked",
            "open",
            "updated_after",
            "page_size",
            "page_token",
        ],
    ),
    ("GetPullRequest", &["project", "owner", "repo", "number"]),
    (
        "ListJobsRequest",
        &[
            "project",
            "repository",
            "number",
            "pull_repository",
            "pull_number",
            "statuses",
            "executors",
            "class",
            "ready",
            "page_size",
            "page_token",
        ],
    ),
    ("GetJobRequest", &["job"]),
    (
        "ListStageRunsRequest",
        &[
            "project",
            "item",
            "kinds",
            "running",
            "ended_after",
            "page_size",
            "page_token",
        ],
    ),
    ("GetBudgetRequest", &["project"]),
    (
        "ListDirectivesRequest",
        &["project", "session", "states", "page_size", "page_token"],
    ),
    (
        "ListWarningsRequest",
        &["project", "kinds", "plane_wide", "page_size", "page_token"],
    ),
    (
        "ListReviewLogRequest",
        &[
            "project",
            "item",
            "kinds",
            "judged_kinds",
            "passed",
            "recorded_after",
            "view",
            "page_size",
            "page_token",
        ],
    ),
];

/// Each List RPC's request and response, with the response's resource and
/// the plural it is listed under.
const LISTS: &[(&str, &str, &str, &str)] = &[
    (
        "ListProjectsRequest",
        "ListProjectsResponse",
        "Project",
        "projects",
    ),
    ("ListItemsRequest", "ListItemsResponse", "Item", "items"),
    ("ListPullsRequest", "ListPullsResponse", "Pull", "pulls"),
    ("ListJobsRequest", "ListJobsResponse", "Job", "jobs"),
    (
        "ListStageRunsRequest",
        "ListStageRunsResponse",
        "StageRun",
        "stage_runs",
    ),
    (
        "ListDirectivesRequest",
        "ListDirectivesResponse",
        "Directive",
        "directives",
    ),
    (
        "ListWarningsRequest",
        "ListWarningsResponse",
        "Warning",
        "warnings",
    ),
    (
        "ListReviewLogRequest",
        "ListReviewLogResponse",
        "ReviewLogEntry",
        "entries",
    ),
];

fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The descriptor of the `mintswarm.control.v1` message `name`.
fn message(name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(&format!("{PACKAGE}.{name}"))
        .unwrap_or_else(|| panic!("{PACKAGE} defines {name}"))
}

/// The `(name, number)` of each field of the `mintswarm.control.v1` message
/// `name`, in number order.
fn fields(name: &str) -> Vec<(String, u32)> {
    let mut fields: Vec<(String, u32)> = message(name)
        .fields()
        .map(|field| (field.name().to_owned(), field.number()))
        .collect();
    fields.sort_by_key(|(_, number)| *number);
    fields
}

/// The `(name, number)` of each value of the `mintswarm.control.v1` enum
/// `name`, in number order.
fn values(name: &str) -> Vec<(String, i32)> {
    let mut values: Vec<(String, i32)> = pool()
        .get_enum_by_name(&format!("{PACKAGE}.{name}"))
        .unwrap_or_else(|| panic!("{PACKAGE} defines {name}"))
        .values()
        .map(|value| (value.name().to_owned(), value.number()))
        .collect();
    values.sort_by_key(|(_, number)| *number);
    values
}

/// `prefix` followed by `_UNSPECIFIED` at 0, then by each of `names` in upper
/// case, numbered from 1.
fn expected_values(prefix: &str, names: &[&str]) -> Vec<(String, i32)> {
    std::iter::once("unspecified")
        .chain(names.iter().copied())
        .zip(0..)
        .map(|(name, number)| (format!("{prefix}_{}", name.to_uppercase()), number))
        .collect()
}

#[test]
fn observe_service_declares_exactly_its_reads() {
    let service = pool()
        .get_service_by_name(&format!("{PACKAGE}.ObserveService"))
        .expect("observe.proto defines ObserveService");
    let methods: Vec<String> = service
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    let expected: Vec<String> = ROUTES.iter().map(|(name, _)| (*name).to_owned()).collect();
    assert_eq!(methods, expected);
    assert!(
        service
            .methods()
            .all(|method| !method.is_client_streaming() && !method.is_server_streaming()),
        "every read is unary"
    );
}

/// Each method's `google.api.http` has exactly the `get` pattern of its
/// route: no other pattern, no `body` and no additional bindings.
#[test]
fn each_read_binds_get_at_its_route() {
    let service = pool()
        .get_service_by_name(&format!("{PACKAGE}.ObserveService"))
        .expect("observe.proto defines ObserveService");
    let http = pool()
        .get_extension_by_name("google.api.http")
        .expect("the pool holds google.api.http");
    for &(name, path) in ROUTES {
        let method = service
            .methods()
            .find(|method| method.name() == name)
            .unwrap_or_else(|| panic!("ObserveService has {name}"));
        let options = method.options();
        assert!(options.has_extension(&http), "{name} has an HTTP rule");
        let rule = options.get_extension(&http);
        let Value::Message(rule) = rule.as_ref() else {
            panic!("{name}'s HTTP rule is a message");
        };
        let set: Vec<(String, Value)> = rule
            .fields()
            .map(|(field, value)| (field.name().to_owned(), value.clone()))
            .collect();
        assert_eq!(
            set,
            [("get".to_owned(), Value::String(path.to_owned()))],
            "{name}"
        );
    }
}

#[test]
fn the_gets_return_the_resources() {
    let service = pool()
        .get_service_by_name(&format!("{PACKAGE}.ObserveService"))
        .expect("observe.proto defines ObserveService");
    for (name, output) in [
        ("GetItem", "Item"),
        ("GetPull", "Pull"),
        ("GetJob", "Job"),
        ("GetBudget", "Budget"),
    ] {
        let method = service
            .methods()
            .find(|method| method.name() == name)
            .unwrap_or_else(|| panic!("ObserveService has {name}"));
        assert_eq!(
            method.output().full_name(),
            format!("{PACKAGE}.{output}"),
            "{name}"
        );
    }
}

#[test]
fn the_enums_have_their_values() {
    for (name, prefix, names) in [
        (
            "ItemKind",
            "ITEM_KIND",
            &["design", "plan", "implementation", "goal", "idea"][..],
        ),
        (
            "ItemState",
            "ITEM_STATE",
            &["open", "closed", "gone", "unknown"][..],
        ),
        (
            "PullPhase",
            "PULL_PHASE",
            &[
                "draft",
                "ready",
                "awaiting_approval",
                "changes_requested",
                "approved",
                "merged",
                "closed",
            ][..],
        ),
        ("PullState", "PULL_STATE", &["open", "closed", "merged"][..]),
        ("StateSource", "STATE_SOURCE", &["tracker", "plane"][..]),
        ("ItemView", "ITEM_VIEW", &["basic", "full"][..]),
        (
            "DirectiveState",
            "DIRECTIVE_STATE",
            &["pending", "held"][..],
        ),
        (
            "JobClass",
            "JOB_CLASS",
            &["stage", "step", "interaction", "service"][..],
        ),
        (
            "WarningKind",
            "WARNING_KIND",
            &["field_drift", "github_outage"][..],
        ),
        (
            "FieldDriftFinding",
            "FIELD_DRIFT_FINDING",
            &[
                "field_missing",
                "field_recreated",
                "option_missing",
                "option_renamed",
                "option_unmapped",
                "labels_conflict",
                "write_rejected",
            ][..],
        ),
        ("ReviewLogView", "REVIEW_LOG_VIEW", &["basic", "full"][..]),
        (
            "ReviewLogEntryKind",
            "REVIEW_LOG_ENTRY_KIND",
            &["review", "gates", "cap_decision"][..],
        ),
    ] {
        assert_eq!(values(name), expected_values(prefix, names), "{name}");
    }
}

#[test]
fn item_has_issue_type() {
    let field = message("Item")
        .get_field_by_name("issue_type")
        .expect("Item has issue_type");
    assert_eq!(field.number(), 27);
    assert_eq!(field.kind(), Kind::String);
    assert!(!field.is_list());
}

/// The items a person can act on, `Item` and `Pull`, carry the availability
/// of each action on them (design #634, §13) as a repeated
/// `mintswarm.auth.v1.ActionAvailability`.
#[test]
fn the_actionable_items_carry_availability() {
    for (name, number) in [("Item", 28), ("Pull", 24)] {
        let field = message(name)
            .get_field_by_name("availability")
            .unwrap_or_else(|| panic!("{name} has availability"));
        assert_eq!(field.number(), number, "{name}.availability");
        assert!(field.is_list(), "{name}.availability is repeated");
        match field.kind() {
            Kind::Message(kind) => assert_eq!(
                kind.full_name(),
                "mintswarm.auth.v1.ActionAvailability",
                "{name}.availability"
            ),
            other => panic!("{name}.availability is {other:?}"),
        }
    }
}

/// Availability is returned only in Control API responses (design #634,
/// §13): no `mintswarm.watch.v1` message holds an `auth.v1` type, and no
/// `watch.v1` file imports `availability.proto`.
#[test]
fn watch_v1_carries_no_availability() {
    let pool = pool();
    let watch: Vec<_> = pool
        .files()
        .filter(|file| file.package_name() == "mintswarm.watch.v1")
        .collect();
    assert!(!watch.is_empty(), "the pool holds mintswarm.watch.v1");
    for file in &watch {
        assert!(
            !file
                .dependencies()
                .any(|dependency| dependency.name() == "mintswarm/auth/v1/availability.proto"),
            "{} imports availability.proto",
            file.name()
        );
    }
    for message in pool
        .all_messages()
        .filter(|message| message.package_name() == "mintswarm.watch.v1")
    {
        for field in message.fields() {
            let type_name = match field.kind() {
                Kind::Message(kind) => kind.full_name().to_owned(),
                Kind::Enum(kind) => kind.full_name().to_owned(),
                _ => continue,
            };
            assert!(
                !type_name.starts_with("mintswarm.auth.v1."),
                "{} is {type_name}",
                field.full_name()
            );
        }
    }
}

/// Every `action_id` in `mintswarm.control.v1` follows the action-id rule of
/// `resources.proto` (design #634, §11.2): a singular string, documented as
/// the id that `mintswarm.watch.v1.ActionRef` of the write's echo holds. No
/// served write carries one yet, so the test binds the writes that add one.
#[test]
fn every_action_id_is_the_watch_action_ref() {
    for message in pool()
        .all_messages()
        .filter(|message| message.package_name() == PACKAGE)
    {
        for field in message.fields().filter(|field| field.name() == "action_id") {
            let name = field.full_name();
            assert_eq!(field.kind(), Kind::String, "{name} is a string");
            assert!(!field.is_list(), "{name} is singular");
            let comment = mintswarm_proto::leading_comment(name)
                .unwrap_or_else(|| panic!("{name} has a leading comment"));
            assert!(
                comment.contains("mintswarm.watch.v1.ActionRef"),
                "{name}'s comment names mintswarm.watch.v1.ActionRef: {comment}"
            );
        }
    }
}

/// In each List request, `page_size` and `page_token` are the two
/// highest-numbered fields; each List response has the repeated resource
/// under its plural at 1 and `next_page_token` at 2, and nothing else.
#[test]
fn every_list_pages() {
    for (request, response, resource, plural) in LISTS {
        let fields = fields(request);
        let last: Vec<&str> = fields[fields.len() - 2..]
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(last, ["page_size", "page_token"], "{request}");
        let page_size = message(request)
            .get_field_by_name("page_size")
            .expect("page_size");
        assert_eq!(page_size.kind(), Kind::Int32, "{request}");
        let page_token = message(request)
            .get_field_by_name("page_token")
            .expect("page_token");
        assert_eq!(page_token.kind(), Kind::String, "{request}");

        assert_eq!(
            self::fields(response),
            [((*plural).to_owned(), 1), ("next_page_token".to_owned(), 2)],
            "{response}"
        );
        let listed = message(response)
            .get_field_by_name(plural)
            .expect("the plural");
        assert!(listed.is_list(), "{response}.{plural}");
        let Kind::Message(listed) = listed.kind() else {
            panic!("{response}.{plural} is a message");
        };
        assert_eq!(listed.full_name(), format!("{PACKAGE}.{resource}"));
        let token = message(response)
            .get_field_by_name("next_page_token")
            .expect("next_page_token");
        assert_eq!(token.kind(), Kind::String, "{response}");
    }
}

#[test]
fn the_request_fields_are_in_order() {
    for &(request, names) in REQUESTS {
        let expected: Vec<(String, u32)> = names
            .iter()
            .zip(1..)
            .map(|(name, number)| ((*name).to_owned(), number))
            .collect();
        assert_eq!(fields(request), expected, "{request}");
    }
}

/// The tri-state filters are proto3 `optional`, so unset and false differ.
#[test]
fn the_tri_state_filters_are_optional() {
    for (request, name) in [
        ("ListItemsRequest", "open"),
        ("ListItemsRequest", "waiting"),
        ("ListItemsRequest", "admitted"),
        ("ListPullsRequest", "linked"),
        ("ListPullsRequest", "open"),
        ("ListJobsRequest", "ready"),
        ("ListStageRunsRequest", "running"),
        ("ListWarningsRequest", "plane_wide"),
        ("ListReviewLogRequest", "passed"),
    ] {
        let field = message(request)
            .get_field_by_name(name)
            .unwrap_or_else(|| panic!("{request} has {name}"));
        assert_eq!(field.kind(), Kind::Bool, "{request}.{name}");
        assert!(
            field
                .containing_oneof()
                .is_some_and(|oneof| oneof.is_synthetic()),
            "{request}.{name} is optional"
        );
    }
}

/// `build.rs` keeps the vendored `google.rpc` files out of code generation,
/// while the descriptor pool still holds them.
#[test]
fn no_google_rpc_module_is_generated() {
    let out = Path::new(env!("OUT_DIR"));
    assert!(out.join("mintswarm.control.v1.rs").is_file());
    assert!(!out.join("google.rpc.rs").exists());
    for name in ["google.rpc.Status", "google.rpc.ErrorInfo"] {
        assert!(pool().get_message_by_name(name).is_some(), "{name}");
    }
}

/// Names the generated tonic client and server from outside the crate, so
/// they are proven exported.
#[test]
fn the_server_and_client_are_exported() {
    let _ = std::mem::size_of::<
        observe_service_client::ObserveServiceClient<tonic::transport::Channel>,
    >();
    let _ = server_size::<Never>;
}

/// The size of the generated server over `T`; naming it proves the server
/// and its service trait exported.
fn server_size<T: observe_service_server::ObserveService>() -> usize {
    std::mem::size_of::<observe_service_server::ObserveServiceServer<T>>()
}

/// A service that is never built; it only lets `server_size` be named.
enum Never {}

#[tonic::async_trait]
impl observe_service_server::ObserveService for Never {
    async fn list_projects(
        &self,
        _: tonic::Request<ListProjectsRequest>,
    ) -> Result<tonic::Response<ListProjectsResponse>, tonic::Status> {
        match *self {}
    }
    async fn list_items(
        &self,
        _: tonic::Request<ListItemsRequest>,
    ) -> Result<tonic::Response<ListItemsResponse>, tonic::Status> {
        match *self {}
    }
    async fn get_item(
        &self,
        _: tonic::Request<GetItemRequest>,
    ) -> Result<tonic::Response<Item>, tonic::Status> {
        match *self {}
    }
    async fn list_pulls(
        &self,
        _: tonic::Request<ListPullsRequest>,
    ) -> Result<tonic::Response<ListPullsResponse>, tonic::Status> {
        match *self {}
    }
    async fn get_pull(
        &self,
        _: tonic::Request<GetPullRequest>,
    ) -> Result<tonic::Response<Pull>, tonic::Status> {
        match *self {}
    }
    async fn list_jobs(
        &self,
        _: tonic::Request<ListJobsRequest>,
    ) -> Result<tonic::Response<ListJobsResponse>, tonic::Status> {
        match *self {}
    }
    async fn get_job(
        &self,
        _: tonic::Request<GetJobRequest>,
    ) -> Result<tonic::Response<Job>, tonic::Status> {
        match *self {}
    }
    async fn list_stage_runs(
        &self,
        _: tonic::Request<ListStageRunsRequest>,
    ) -> Result<tonic::Response<ListStageRunsResponse>, tonic::Status> {
        match *self {}
    }
    async fn get_budget(
        &self,
        _: tonic::Request<GetBudgetRequest>,
    ) -> Result<tonic::Response<Budget>, tonic::Status> {
        match *self {}
    }
    async fn list_directives(
        &self,
        _: tonic::Request<ListDirectivesRequest>,
    ) -> Result<tonic::Response<ListDirectivesResponse>, tonic::Status> {
        match *self {}
    }
    async fn list_warnings(
        &self,
        _: tonic::Request<ListWarningsRequest>,
    ) -> Result<tonic::Response<ListWarningsResponse>, tonic::Status> {
        match *self {}
    }
    async fn list_review_log(
        &self,
        _: tonic::Request<ListReviewLogRequest>,
    ) -> Result<tonic::Response<ListReviewLogResponse>, tonic::Status> {
        match *self {}
    }
}

#[tonic::async_trait]
impl control_service_server::ControlService for Never {
    async fn acknowledge_directive(
        &self,
        _: tonic::Request<AcknowledgeDirectiveRequest>,
    ) -> Result<tonic::Response<Directive>, tonic::Status> {
        match *self {}
    }
    async fn renew_directives(
        &self,
        _: tonic::Request<RenewDirectivesRequest>,
    ) -> Result<tonic::Response<RenewDirectivesResponse>, tonic::Status> {
        match *self {}
    }
    async fn release_directive(
        &self,
        _: tonic::Request<ReleaseDirectiveRequest>,
    ) -> Result<tonic::Response<ReleaseDirectiveResponse>, tonic::Status> {
        match *self {}
    }
}

/// The size of the generated control server over `T`.
fn control_server_size<T: control_service_server::ControlService>() -> usize {
    std::mem::size_of::<control_service_server::ControlServiceServer<T>>()
}

/// `ControlService`'s calls with the `post` path of each route, as #577's
/// §6 gives them.
const CONTROL_ROUTES: [(&str, &str); 3] = [
    ("AcknowledgeDirective", "/v1/directives/{job}:acknowledge"),
    ("RenewDirectives", "/v1/directives:renew"),
    ("ReleaseDirective", "/v1/directives/{job}:release"),
];

/// Each error reason of #577's §6 with its code, and the calls whose
/// `Errors` line names it.
const REASONS: [(&str, &str, &[&str]); 8] = [
    (
        "DIRECTIVE_NOT_FOUND",
        "NOT_FOUND",
        &["AcknowledgeDirective", "ReleaseDirective"],
    ),
    (
        "DIRECTIVE_TAKEN",
        "FAILED_PRECONDITION",
        &["AcknowledgeDirective"],
    ),
    (
        "DIRECTIVE_NOT_READY",
        "FAILED_PRECONDITION",
        &["AcknowledgeDirective"],
    ),
    ("DIRECTIVE_FENCE_STALE", "ABORTED", &["ReleaseDirective"]),
    (
        "ARTEFACT_MISMATCH",
        "FAILED_PRECONDITION",
        &["ReleaseDirective"],
    ),
    (
        "REQUEST_INVALID",
        "INVALID_ARGUMENT",
        &[
            "AcknowledgeDirective",
            "RenewDirectives",
            "ReleaseDirective",
        ],
    ),
    (
        "PUBLISHED_UNIMPLEMENTED",
        "UNIMPLEMENTED",
        &["ReleaseDirective"],
    ),
    (
        "HEAD_MISMATCH",
        "FAILED_PRECONDITION",
        &["ReleaseDirective"],
    ),
];

/// The leading comment of `name` in the package, or a panic.
fn comment(name: &str) -> String {
    mintswarm_proto::leading_comment(&format!("{PACKAGE}.{name}"))
        .unwrap_or_else(|| panic!("{name} has a leading comment"))
}

/// The `(name, number, type)` of each field of `message`, in number order,
/// the type a message's or enum's full name, or the scalar's proto name.
fn typed_fields(message_name: &str) -> Vec<(String, u32, String)> {
    let mut fields: Vec<(String, u32, String)> = message(message_name)
        .fields()
        .map(|field| {
            let kind = match field.kind() {
                Kind::Message(message) => message.full_name().to_owned(),
                Kind::Enum(enumeration) => enumeration.full_name().to_owned(),
                other => format!("{other:?}"),
            };
            (field.name().to_owned(), field.number(), kind)
        })
        .collect();
    fields.sort_by_key(|(_, number, _)| *number);
    fields
}

/// The budget's messages are those of design #1892, §4.1: each field by name, number and type,
/// a repeated one marked. Both `used_percent` fields are optional, so an unknown share and a
/// reported 0 % differ.
#[test]
fn the_budget_messages_have_their_fields() {
    const TIME: &str = "google.protobuf.Timestamp";
    for (name, names) in [
        (
            "Budget",
            &[
                ("project", "string"),
                ("plane_time", TIME),
                ("accounts", "repeated mintswarm.control.v1.AccountBudget"),
            ][..],
        ),
        (
            "AccountBudget",
            &[
                ("nickname", "string"),
                ("limits", "repeated mintswarm.control.v1.AccountLimit"),
                ("throttled", "bool"),
                ("throttled_until", TIME),
                ("reports", "repeated mintswarm.control.v1.AccountReport"),
            ][..],
        ),
        (
            "AccountLimit",
            &[
                ("name", "string"),
                ("used_percent", "double"),
                ("resets_at", TIME),
                ("observed_at", TIME),
            ][..],
        ),
        (
            "AccountReport",
            &[
                ("runner", "string"),
                ("harnesses", "repeated string"),
                ("live", "bool"),
                ("last_seen", TIME),
                ("limits", "repeated mintswarm.control.v1.ReportedLimit"),
                ("throttled", "bool"),
                ("throttled_until", TIME),
            ][..],
        ),
        (
            "ReportedLimit",
            &[
                ("name", "string"),
                ("used_percent", "double"),
                ("resets_at", TIME),
                ("reset", "bool"),
                ("observed_at", TIME),
            ][..],
        ),
    ] {
        let expected: Vec<(String, u32, String)> = names
            .iter()
            .zip(1..)
            .map(|((field, kind), number)| ((*field).to_owned(), number, (*kind).to_owned()))
            .collect();
        let fields: Vec<(String, u32, String)> = typed_fields(name)
            .into_iter()
            .map(|(field, number, kind)| {
                let list = message(name)
                    .get_field_by_name(&field)
                    .is_some_and(|field| field.is_list());
                let kind = if list {
                    format!("repeated {kind}")
                } else {
                    kind
                };
                (field, number, kind)
            })
            .collect();
        assert_eq!(fields, expected, "{name}");
    }
    for name in ["AccountLimit", "ReportedLimit"] {
        let used = message(name)
            .get_field_by_name("used_percent")
            .unwrap_or_else(|| panic!("{name} has used_percent"));
        assert!(
            used.containing_oneof()
                .is_some_and(|oneof| oneof.is_synthetic()),
            "{name}.used_percent is optional"
        );
    }
}

#[test]
fn directive_has_the_nine_fields() {
    let expected = [
        ("job", "mintswarm.control.v1.Job"),
        ("state", "mintswarm.control.v1.DirectiveState"),
        ("rank", "uint32"),
        ("url", "string"),
        ("model", "string"),
        ("attempt", "string"),
        ("lease_epoch", "uint64"),
        ("granted_at", "google.protobuf.Timestamp"),
        ("continued", "bool"),
    ];
    let expected: Vec<(String, u32, String)> = expected
        .iter()
        .zip(1..)
        .map(|((name, kind), number)| ((*name).to_owned(), number, (*kind).to_owned()))
        .collect();
    assert_eq!(typed_fields("Directive"), expected);
    assert!(message("Directive").fields().all(|field| !field.is_list()));
    let continued = mintswarm_proto::leading_comment(&format!("{PACKAGE}.Directive.continued"))
        .expect("continued has a comment");
    assert!(continued.contains("#1799"), "{continued}");
}

#[test]
fn the_warning_messages_have_their_fields() {
    const TIMESTAMP: &str = "google.protobuf.Timestamp";
    for (name, expected) in [
        (
            "Warning",
            &[
                ("id", "string"),
                ("kind", "mintswarm.control.v1.WarningKind"),
                ("project", "string"),
                ("summary", "string"),
                ("opened_at", TIMESTAMP),
                ("field_drift", "mintswarm.control.v1.FieldDriftWarning"),
                ("github_outage", "mintswarm.control.v1.GithubOutageWarning"),
            ][..],
        ),
        (
            "FieldDriftWarning",
            &[
                ("tracker", "string"),
                ("role", "string"),
                ("finding", "mintswarm.control.v1.FieldDriftFinding"),
                ("option", "mintswarm.watch.v1.UntrustedText"),
                ("issues", "uint64"),
                ("last_checked_at", TIMESTAMP),
            ][..],
        ),
        (
            "GithubOutageWarning",
            &[
                ("component", "string"),
                ("status", "string"),
                ("status_since", TIMESTAMP),
                ("last_polled_at", TIMESTAMP),
                ("unreachable_since", TIMESTAMP),
            ][..],
        ),
    ] {
        let expected: Vec<(String, u32, String)> = expected
            .iter()
            .zip(1..)
            .map(|((name, kind), number)| ((*name).to_owned(), number, (*kind).to_owned()))
            .collect();
        assert_eq!(typed_fields(name), expected, "{name}");
        for field in message(name).fields() {
            assert_eq!(field.is_list(), field.name() == "issues", "{name}");
        }
    }
    assert_eq!(
        oneof_arms("Warning", "details"),
        [
            (
                "field_drift".to_owned(),
                "mintswarm.control.v1.FieldDriftWarning".to_owned()
            ),
            (
                "github_outage".to_owned(),
                "mintswarm.control.v1.GithubOutageWarning".to_owned()
            ),
        ]
    );
}

/// The review log's messages are those of design #1893, §5.2: each field by name, number and
/// type, the repeated ones marked, and the entry's body a oneof of the three kinds.
#[test]
fn the_review_log_messages_have_their_fields() {
    const TIMESTAMP: &str = "google.protobuf.Timestamp";
    const TEXT: &str = "mintswarm.watch.v1.UntrustedText";
    for (name, expected, repeated) in [
        (
            "ListReviewLogRequest",
            &[
                ("project", "string"),
                ("item", "uint64"),
                ("kinds", "mintswarm.control.v1.ReviewLogEntryKind"),
                ("judged_kinds", "string"),
                ("passed", "bool"),
                ("recorded_after", TIMESTAMP),
                ("view", "mintswarm.control.v1.ReviewLogView"),
                ("page_size", "int32"),
                ("page_token", "string"),
            ][..],
            &["kinds", "judged_kinds"][..],
        ),
        (
            "ReviewLogEntry",
            &[
                ("entry", "string"),
                ("project", "string"),
                ("item", "uint64"),
                ("run", "string"),
                ("pipeline", "string"),
                ("call_path", "string"),
                ("round", "uint32"),
                ("judged", "mintswarm.control.v1.JudgedRevision"),
                ("job", "string"),
                ("attempt", "string"),
                ("recorded_at", TIMESTAMP),
                ("review", "mintswarm.control.v1.ReviewRound"),
                ("gates", "mintswarm.control.v1.GateRound"),
                ("cap_decision", "mintswarm.control.v1.CapDecision"),
            ][..],
            &[][..],
        ),
        (
            "JudgedRevision",
            &[("kind", "string"), ("revision", "string")][..],
            &[][..],
        ),
        (
            "FindingCounts",
            &[
                ("blocker", "uint32"),
                ("major", "uint32"),
                ("minor", "uint32"),
                ("nit", "uint32"),
            ][..],
            &[][..],
        ),
        (
            "ReviewRound",
            &[
                ("verdict", "mintswarm.runner.v1.ReviewVerdict"),
                ("counts", "mintswarm.control.v1.FindingCounts"),
                ("findings", "mintswarm.control.v1.ReviewFinding"),
            ][..],
            &["findings"][..],
        ),
        (
            "ReviewFinding",
            &[
                ("id", TEXT),
                ("severity", "mintswarm.runner.v1.FindingSeverity"),
                ("location", TEXT),
                ("claim", TEXT),
                ("evidence", TEXT),
                ("suggested_fix", TEXT),
                ("answer", "mintswarm.control.v1.FindingAnswer"),
            ][..],
            &[][..],
        ),
        (
            "FindingAnswer",
            &[
                ("response", "mintswarm.runner.v1.ResponseKind"),
                ("commit", "string"),
                ("detail", TEXT),
            ][..],
            &[][..],
        ),
        (
            "GateRound",
            &[
                ("verdict", "mintswarm.runner.v1.GateReportVerdict"),
                ("passed", "uint32"),
                ("failed", "uint32"),
                ("skipped", "uint32"),
                ("gates", "mintswarm.control.v1.GateOutcome"),
            ][..],
            &["gates"][..],
        ),
        (
            "GateOutcome",
            &[
                ("name", TEXT),
                ("status", "mintswarm.runner.v1.GateReportStatus"),
                ("message", TEXT),
            ][..],
            &[][..],
        ),
        (
            "CapDecision",
            &[
                ("outcome", "string"),
                ("person", "string"),
                ("review_entry", "string"),
            ][..],
            &[][..],
        ),
    ] {
        let expected: Vec<(String, u32, String)> = expected
            .iter()
            .zip(1..)
            .map(|((name, kind), number)| ((*name).to_owned(), number, (*kind).to_owned()))
            .collect();
        assert_eq!(typed_fields(name), expected, "{name}");
        for field in message(name).fields() {
            assert_eq!(
                field.is_list(),
                repeated.contains(&field.name()),
                "{name}.{}",
                field.name()
            );
        }
    }
    assert_eq!(
        oneof_arms("ReviewLogEntry", "body"),
        [
            (
                "review".to_owned(),
                "mintswarm.control.v1.ReviewRound".to_owned()
            ),
            (
                "gates".to_owned(),
                "mintswarm.control.v1.GateRound".to_owned()
            ),
            (
                "cap_decision".to_owned(),
                "mintswarm.control.v1.CapDecision".to_owned()
            ),
        ]
    );
}

#[test]
fn control_service_binds_post_with_body_star_at_its_routes() {
    let service = pool()
        .get_service_by_name(&format!("{PACKAGE}.ControlService"))
        .expect("control.proto defines ControlService");
    let methods: Vec<String> = service
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    let expected: Vec<String> = CONTROL_ROUTES
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(methods, expected);
    let http = pool()
        .get_extension_by_name("google.api.http")
        .expect("the pool holds google.api.http");
    for (name, path) in CONTROL_ROUTES {
        let method = service
            .methods()
            .find(|method| method.name() == name)
            .unwrap_or_else(|| panic!("ControlService has {name}"));
        assert!(!method.is_client_streaming() && !method.is_server_streaming());
        let options = method.options();
        assert!(options.has_extension(&http), "{name} has an HTTP rule");
        let rule = options.get_extension(&http);
        let Value::Message(rule) = rule.as_ref() else {
            panic!("{name}'s HTTP rule is a message");
        };
        let mut set: Vec<(String, Value)> = rule
            .fields()
            .map(|(field, value)| (field.name().to_owned(), value.clone()))
            .collect();
        set.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            set,
            [
                ("body".to_owned(), Value::String("*".to_owned())),
                ("post".to_owned(), Value::String(path.to_owned())),
            ],
            "{name}"
        );
    }
    let acknowledge = service
        .methods()
        .find(|method| method.name() == "AcknowledgeDirective")
        .expect("AcknowledgeDirective");
    assert_eq!(
        acknowledge.output().full_name(),
        format!("{PACKAGE}.Directive")
    );
}

#[test]
fn the_control_requests_and_responses_have_their_fields() {
    for (name, names) in [
        (
            "AcknowledgeDirectiveRequest",
            &["job", "session", "request_id"][..],
        ),
        ("DirectiveFence", &["job", "attempt", "lease_epoch"][..]),
        ("RenewDirectivesRequest", &["session", "fences"][..]),
        ("LeaseState", &["fence", "renewed", "revoked"][..]),
        ("Renewed", &["expires_at"][..]),
        (
            "RenewDirectivesResponse",
            &["leases", "held", "plane_time", "renew_after_seconds"][..],
        ),
        (
            "ReleaseDirectiveRequest",
            &[
                "job",
                "session",
                "attempt",
                "lease_epoch",
                "request_id",
                "published",
                "abandoned",
                "timed_out",
            ][..],
        ),
        ("ReleaseDirectiveResponse", &["directive", "granted"][..]),
    ] {
        let expected: Vec<(String, u32)> = names
            .iter()
            .zip(1..)
            .map(|(name, number)| ((*name).to_owned(), number))
            .collect();
        assert_eq!(fields(name), expected, "{name}");
    }
    let granted = message("ReleaseDirectiveResponse")
        .get_field_by_name("granted")
        .expect("granted");
    assert!(granted.is_list());
    assert!(comment("ReleaseDirectiveResponse.granted").contains("#1799"));
}

/// The real oneof `name` of `message`, by its fields' names and types.
fn oneof_arms(message_name: &str, name: &str) -> Vec<(String, String)> {
    let message = message(message_name);
    let oneof = message
        .oneofs()
        .find(|oneof| oneof.name() == name)
        .unwrap_or_else(|| panic!("{message_name} has the oneof {name}"));
    assert!(
        !oneof.is_synthetic(),
        "{message_name}.{name} is a real oneof"
    );
    oneof
        .fields()
        .map(|field| {
            let kind = match field.kind() {
                Kind::Message(message) => message.full_name().to_owned(),
                other => format!("{other:?}"),
            };
            (field.name().to_owned(), kind)
        })
        .collect()
}

#[test]
fn a_release_result_is_published_abandoned_or_timed_out() {
    let arms = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, kind)| ((*name).to_owned(), (*kind).to_owned()))
            .collect()
    };
    assert_eq!(
        oneof_arms("ReleaseDirectiveRequest", "result"),
        arms(&[
            ("published", "mintswarm.control.v1.Published"),
            ("abandoned", "mintswarm.control.v1.Abandoned"),
            ("timed_out", "mintswarm.control.v1.TimedOut"),
        ])
    );
    assert_eq!(
        oneof_arms("Published", "place"),
        arms(&[
            ("artefacts", "mintswarm.control.v1.PublishedArtefacts"),
            ("head", "string"),
            ("outcome", "string"),
        ])
    );
    let listed = message("PublishedArtefacts")
        .get_field_by_name("artefacts")
        .expect("PublishedArtefacts has artefacts");
    assert!(listed.is_list());
    let Kind::Message(artefact) = listed.kind() else {
        panic!("artefacts is a message");
    };
    assert_eq!(artefact.full_name(), format!("{PACKAGE}.PublishedArtefact"));
    assert_eq!(
        fields("PublishedArtefact"),
        [("number".to_owned(), 1), ("sha256".to_owned(), 2)]
    );
    for empty in ["Abandoned", "TimedOut", "Revoked"] {
        assert_eq!(message(empty).fields().len(), 0, "{empty}");
    }
    assert_eq!(
        oneof_arms("LeaseState", "state"),
        arms(&[
            ("renewed", "mintswarm.control.v1.Renewed"),
            ("revoked", "mintswarm.control.v1.Revoked"),
        ])
    );
}

/// The service's header lists every reason with its code, and each call's
/// `Errors` line names its own reasons with their codes.
#[test]
fn each_error_reason_is_declared_with_its_code() {
    let header = comment("ControlService");
    assert!(header.contains("is served on the API listener"), "{header}");
    assert!(!header.contains("not yet served"), "{header}");
    for (reason, code, calls) in REASONS {
        assert!(
            header.contains(&format!("`{reason}`, `{code}`")),
            "the header lists {reason} with {code}: {header}"
        );
        for call in CONTROL_ROUTES.iter().map(|(name, _)| *name) {
            let text = comment(&format!("ControlService.{call}"));
            let errors = text
                .split_once("Errors:")
                .map(|(_, errors)| errors)
                .unwrap_or_else(|| panic!("{call} has an Errors line"));
            let named = errors.contains(&format!("`{reason}` (`{code}`)"));
            assert_eq!(
                named,
                calls.contains(&call),
                "{call} and {reason}: {errors}"
            );
        }
    }
    assert!(header.contains("`UNAVAILABLE`"), "{header}");
}

#[test]
fn the_control_server_and_client_are_exported() {
    let _ = std::mem::size_of::<
        control_service_client::ControlServiceClient<tonic::transport::Channel>,
    >();
    let _ = control_server_size::<Never>;
}
