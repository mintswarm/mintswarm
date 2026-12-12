//! The `mintswarm.control.v1` contract (design #578, §6): `ObserveService`'s
//! RPCs and their HTTP routes, the value sets of its enums, its request and
//! response shapes, checked against the embedded descriptor set through
//! `mintswarm_proto::descriptor_pool`; the exported tonic client and server;
//! and the vendored `google.rpc` files, kept out of code generation.

#![cfg(test)]

use std::path::Path;

use mintswarm_proto::control::v1::{
    GetItemRequest, GetJobRequest, GetPullRequest, Item, Job, ListItemsRequest, ListItemsResponse,
    ListJobsRequest, ListJobsResponse, ListProjectsRequest, ListProjectsResponse, ListPullsRequest,
    ListPullsResponse, ListStageRunsRequest, ListStageRunsResponse, Pull, observe_service_client,
    observe_service_server,
};
use prost_reflect::{DescriptorPool, Kind, MessageDescriptor, Value};

/// The package's full name.
const PACKAGE: &str = "mintswarm.control.v1";

/// Each of `ObserveService`'s RPCs with the `get` path of its route, as §6
/// gives them.
const ROUTES: [(&str, &str); 8] = [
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
];

/// Each request's fields, in number order, from 1.
const REQUESTS: [(&str, &[&str]); 8] = [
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
];

/// Each List RPC's request and response, with the response's resource and
/// the plural it is listed under.
const LISTS: [(&str, &str, &str, &str); 5] = [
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
fn observe_service_declares_exactly_the_eight_reads() {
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
    for (name, path) in ROUTES {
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
    for (name, output) in [("GetItem", "Item"), ("GetPull", "Pull"), ("GetJob", "Job")] {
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
            "JobClass",
            "JOB_CLASS",
            &["stage", "step", "interaction", "service"][..],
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
            [(plural.to_owned(), 1), ("next_page_token".to_owned(), 2)],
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
    for (request, names) in REQUESTS {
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
}
