//! The `IntakeService` contract of `mintswarm.control.v1` (design #578, §6):
//! its calls and their HTTP routes, its resources, requests and responses, its
//! error and finding reasons, checked against the embedded descriptor set
//! through `mintswarm_proto::descriptor_pool`; and the exported tonic client
//! and server.

#![cfg(test)]

use mintswarm_proto::control::v1::{
    DraftTicketRequest, SearchTicketsRequest, SearchTicketsResponse, SubmitTicketRequest,
    TicketDraft, ValidateTicketRequest, ValidateTicketResponse, intake_service_client,
    intake_service_server,
};
use prost_reflect::{
    DescriptorPool, DynamicMessage, Kind, MessageDescriptor, MethodDescriptor, ServiceDescriptor,
    Value,
};

/// The package's full name.
const PACKAGE: &str = "mintswarm.control.v1";

/// The calls that write, in the service's order.
const WRITES: [&str; 2] = ["DraftTicket", "SubmitTicket"];

/// One HTTP binding: its method, its path and its `body`, empty for none.
type Binding = (&'static str, &'static str, &'static str);

/// Each call with its bindings, the main one first.
const ROUTES: [(&str, &[Binding]); 4] = [
    (
        "DraftTicket",
        &[
            ("post", "/v1/{parent=projects/*}/ticketDrafts", "*"),
            ("post", "/v1/{name=projects/*/ticketDrafts/*}:update", "*"),
        ],
    ),
    (
        "ValidateTicket",
        &[("get", "/v1/{name=projects/*/ticketDrafts/*}:validate", "")],
    ),
    (
        "SearchTickets",
        &[("get", "/v1/{parent=projects/*}/tickets:search", "")],
    ),
    (
        "SubmitTicket",
        &[("post", "/v1/{name=projects/*/ticketDrafts/*}:submit", "*")],
    ),
];

/// Each message's fields in number order, from 1, each with its type: a
/// scalar's proto name, or the name of a message or an enum, relative to the
/// package when it is the package's own. `repeated ` and `optional ` precede
/// the type as in the proto.
const MESSAGES: [(&str, &[(&str, &str)]); 9] = [
    (
        "TicketDraft",
        &[
            ("name", "string"),
            ("etag", "string"),
            ("kind", "string"),
            ("title", "mintswarm.watch.v1.UntrustedText"),
            ("problem", "mintswarm.watch.v1.UntrustedText"),
            ("suggested_approach", "mintswarm.watch.v1.UntrustedText"),
            ("non_goals", "mintswarm.watch.v1.UntrustedText"),
            (
                "acceptance_criteria",
                "repeated mintswarm.watch.v1.UntrustedText",
            ),
            ("components", "repeated string"),
            ("parent", "optional uint64"),
            ("blocked_by", "repeated uint64"),
            ("labels", "repeated string"),
            ("mintswarm_label", "bool"),
            ("state", "TicketDraftState"),
            ("issue", "uint64"),
            ("requester", "string"),
            ("created_at", "google.protobuf.Timestamp"),
            ("updated_at", "google.protobuf.Timestamp"),
        ],
    ),
    (
        "TicketFinding",
        &[
            ("field", "string"),
            ("reason", "string"),
            ("message", "string"),
        ],
    ),
    (
        "Ticket",
        &[
            ("number", "uint64"),
            ("kind", "ItemKind"),
            ("open_state", "ItemState"),
            ("state", "LifecycleState"),
            ("title", "mintswarm.watch.v1.UntrustedText"),
            ("short_title", "string"),
            ("components", "repeated string"),
            ("url", "string"),
        ],
    ),
    (
        "DraftTicketRequest",
        &[
            ("parent", "string"),
            ("name", "string"),
            ("etag", "string"),
            ("request_id", "string"),
            ("session", "string"),
            ("kind", "string"),
            ("title", "string"),
            ("problem", "string"),
            ("suggested_approach", "string"),
            ("non_goals", "string"),
            ("acceptance_criteria", "repeated string"),
            ("components", "repeated string"),
            ("parent_issue", "optional uint64"),
            ("blocked_by", "repeated uint64"),
            ("labels", "repeated string"),
            ("mintswarm_label", "bool"),
        ],
    ),
    ("ValidateTicketRequest", &[("name", "string")]),
    (
        "ValidateTicketResponse",
        &[
            ("findings", "repeated TicketFinding"),
            ("draft", "TicketDraft"),
        ],
    ),
    ("SearchTicketsRequest", &SEARCH_FIELDS),
    (
        "SearchTicketsResponse",
        &[
            ("tickets", "repeated Ticket"),
            ("next_page_token", "string"),
        ],
    ),
    (
        "SubmitTicketRequest",
        &[
            ("name", "string"),
            ("etag", "string"),
            ("request_id", "string"),
            ("session", "string"),
        ],
    ),
];

/// The fields of `SearchTicketsRequest`, as in [`MESSAGES`].
const SEARCH_FIELDS: [(&str, &str); 8] = [
    ("parent", "string"),
    ("query", "string"),
    ("kinds", "repeated ItemKind"),
    ("states", "repeated string"),
    ("open", "optional bool"),
    ("components", "repeated string"),
    ("page_size", "int32"),
    ("page_token", "string"),
];

/// Every call of the service.
const ALL: &[&str] = &[
    "DraftTicket",
    "ValidateTicket",
    "SearchTickets",
    "SubmitTicket",
];

/// Each error reason with its code, and the calls whose `Errors` line names
/// it.
const REASONS: [(&str, &str, &[&str]); 15] = [
    (
        "PROJECT_NOT_FOUND",
        "NOT_FOUND",
        &["DraftTicket", "SearchTickets"],
    ),
    (
        "DRAFT_NOT_FOUND",
        "NOT_FOUND",
        &["DraftTicket", "ValidateTicket", "SubmitTicket"],
    ),
    ("DRAFT_SUBMITTING", "FAILED_PRECONDITION", &WRITES),
    ("DRAFT_SUBMITTED", "FAILED_PRECONDITION", &WRITES),
    ("TICKET_INVALID", "FAILED_PRECONDITION", &["SubmitTicket"]),
    ("ETAG_STALE", "ABORTED", &WRITES),
    ("REQUEST_INVALID", "INVALID_ARGUMENT", ALL),
    ("PAGE_SIZE_INVALID", "INVALID_ARGUMENT", &["SearchTickets"]),
    ("PAGE_TOKEN_INVALID", "INVALID_ARGUMENT", &["SearchTickets"]),
    ("FILTER_INVALID", "INVALID_ARGUMENT", &["SearchTickets"]),
    (
        "PROJECT_SETTINGS_UNAVAILABLE",
        "UNAVAILABLE",
        &["ValidateTicket", "SearchTickets", "SubmitTicket"],
    ),
    ("DATABASE_UNAVAILABLE", "UNAVAILABLE", ALL),
    ("DATABASE_FAILED", "INTERNAL", ALL),
    ("TRACKER_UNAVAILABLE", "UNAVAILABLE", &["SubmitTicket"]),
    ("TRACKER_FAILED", "INTERNAL", &["SubmitTicket"]),
];

fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

fn service() -> ServiceDescriptor {
    pool()
        .get_service_by_name(&format!("{PACKAGE}.IntakeService"))
        .expect("intake.proto defines IntakeService")
}

/// The method `name` of `IntakeService`.
fn method(name: &str) -> MethodDescriptor {
    service()
        .methods()
        .find(|method| method.name() == name)
        .unwrap_or_else(|| panic!("IntakeService has {name}"))
}

/// The descriptor of the `mintswarm.control.v1` message `name`.
fn message(name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(&format!("{PACKAGE}.{name}"))
        .unwrap_or_else(|| panic!("{PACKAGE} defines {name}"))
}

/// The leading comment of `name` in the package, or a panic.
fn comment(name: &str) -> String {
    mintswarm_proto::leading_comment(&format!("{PACKAGE}.{name}"))
        .unwrap_or_else(|| panic!("{name} has a leading comment"))
}

/// The `(name, number, type)` of each field of the message `name`, in number
/// order, the type written as in [`MESSAGES`].
fn typed_fields(name: &str) -> Vec<(String, u32, String)> {
    let own = format!("{PACKAGE}.");
    let mut fields: Vec<(String, u32, String)> = message(name)
        .fields()
        .map(|field| {
            let full = match field.kind() {
                Kind::Message(message) => message.full_name().to_owned(),
                Kind::Enum(enumeration) => enumeration.full_name().to_owned(),
                other => format!("{other:?}"),
            };
            let kind = full.strip_prefix(&own).unwrap_or(&full);
            let label = if field.is_list() {
                "repeated "
            } else if field
                .containing_oneof()
                .is_some_and(|oneof| oneof.is_synthetic())
            {
                "optional "
            } else {
                ""
            };
            (
                field.name().to_owned(),
                field.number(),
                format!("{label}{kind}"),
            )
        })
        .collect();
    fields.sort_by_key(|(_, number, _)| *number);
    fields
}

/// `fields` numbered from 1, as [`typed_fields`] answers them.
fn numbered(fields: &[(&str, &str)]) -> Vec<(String, u32, String)> {
    fields
        .iter()
        .zip(1..)
        .map(|((name, kind), number)| ((*name).to_owned(), number, (*kind).to_owned()))
        .collect()
}

/// The set fields of the HTTP rule `rule`, by name, without its additional
/// bindings.
fn pattern(rule: &DynamicMessage) -> Vec<(String, Value)> {
    let mut set: Vec<(String, Value)> = rule
        .fields()
        .filter(|(field, _)| field.name() != "additional_bindings")
        .map(|(field, value)| (field.name().to_owned(), value.clone()))
        .collect();
    set.sort_by(|a, b| a.0.cmp(&b.0));
    set
}

/// What [`pattern`] answers for `binding`.
fn expected_pattern((verb, path, body): Binding) -> Vec<(String, Value)> {
    let mut set = vec![(verb.to_owned(), Value::String(path.to_owned()))];
    if !body.is_empty() {
        set.insert(0, ("body".to_owned(), Value::String(body.to_owned())));
    }
    set
}

#[test]
fn intake_service_declares_its_four_calls_at_their_routes() {
    let methods: Vec<String> = service()
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    assert_eq!(methods, ROUTES.map(|(name, _)| name));
    let http = pool()
        .get_extension_by_name("google.api.http")
        .expect("the pool holds google.api.http");
    for (name, bindings) in ROUTES {
        let method = method(name);
        assert!(
            !method.is_client_streaming() && !method.is_server_streaming(),
            "{name} is unary"
        );
        let options = method.options();
        assert!(options.has_extension(&http), "{name} has an HTTP rule");
        let rule = options.get_extension(&http);
        let Value::Message(rule) = rule.as_ref() else {
            panic!("{name}'s HTTP rule is a message");
        };
        let additional = rule
            .get_field_by_name("additional_bindings")
            .expect("an HTTP rule has additional_bindings");
        let Value::List(additional) = additional.as_ref() else {
            panic!("{name}'s additional bindings are a list");
        };
        let mut found = vec![pattern(rule)];
        for binding in additional {
            let Value::Message(binding) = binding else {
                panic!("{name}'s additional binding is a message");
            };
            found.push(pattern(binding));
        }
        let expected: Vec<_> = bindings.iter().copied().map(expected_pattern).collect();
        assert_eq!(found, expected, "{name}");
    }
}

#[test]
fn the_writes_answer_the_draft() {
    for name in WRITES {
        assert_eq!(
            method(name).output().full_name(),
            format!("{PACKAGE}.TicketDraft"),
            "{name}"
        );
    }
}

#[test]
fn the_messages_have_their_fields() {
    for (name, fields) in MESSAGES {
        assert_eq!(typed_fields(name), numbered(fields), "{name}");
    }
}

#[test]
fn the_writes_carry_request_id_session_and_etag() {
    for name in WRITES {
        let request = method(name).input();
        for field in ["request_id", "session", "etag"] {
            let field = request
                .get_field_by_name(field)
                .unwrap_or_else(|| panic!("{name}'s request has {field}"));
            assert_eq!(field.kind(), Kind::String, "{name}.{}", field.name());
            assert!(!field.is_list(), "{name}.{}", field.name());
        }
    }
    let etag = comment("DraftTicketRequest.etag");
    assert!(etag.contains("required with `name`"), "{etag}");
    let etag = comment("SubmitTicketRequest.etag");
    assert!(etag.contains("required"), "{etag}");
}

/// The exact field list, so that no expression field joins it unnoticed.
#[test]
fn the_search_has_typed_filters_and_pages() {
    let fields = typed_fields("SearchTicketsRequest");
    assert_eq!(fields, numbered(&SEARCH_FIELDS));
    let last: Vec<&str> = fields[fields.len() - 2..]
        .iter()
        .map(|(name, _, _)| name.as_str())
        .collect();
    assert_eq!(last, ["page_size", "page_token"]);
}

#[test]
fn the_draft_states_have_their_values() {
    let values: Vec<(String, i32)> = pool()
        .get_enum_by_name(&format!("{PACKAGE}.TicketDraftState"))
        .expect("intake.proto defines TicketDraftState")
        .values()
        .map(|value| (value.name().to_owned(), value.number()))
        .collect();
    assert_eq!(
        values,
        [
            ("TICKET_DRAFT_STATE_UNSPECIFIED".to_owned(), 0),
            ("TICKET_DRAFT_STATE_DRAFT".to_owned(), 1),
            ("TICKET_DRAFT_STATE_SUBMITTING".to_owned(), 2),
            ("TICKET_DRAFT_STATE_SUBMITTED".to_owned(), 3),
        ]
    );
}

/// The service's header lists every reason with its code, and each call's
/// `Errors` line names exactly its own reasons with their codes.
#[test]
fn each_error_reason_is_declared_with_its_code() {
    let header = comment("IntakeService");
    for (reason, code, _) in REASONS {
        assert!(
            header.contains(&format!("`{reason}`, `{code}`:")),
            "the header lists {reason} with {code}: {header}"
        );
    }
    assert_eq!(header.matches("`: ").count(), REASONS.len(), "{header}");
    for call in ALL {
        let text = comment(&format!("IntakeService.{call}"));
        let (_, errors) = text
            .split_once("Errors:")
            .unwrap_or_else(|| panic!("{call} has an Errors line"));
        let expected: Vec<String> = REASONS
            .iter()
            .filter(|(_, _, calls)| calls.contains(call))
            .map(|(reason, code, _)| format!("`{reason}` (`{code}`)"))
            .collect();
        for named in &expected {
            assert!(errors.contains(named), "{call} names {named}: {errors}");
        }
        assert_eq!(
            errors.matches("` (`").count(),
            expected.len(),
            "{call} names only its own reasons: {errors}"
        );
    }
}

#[test]
fn each_finding_reason_is_declared() {
    let text = comment("TicketFinding.reason");
    for reason in [
        "KIND_INVALID",
        "FIELD_MISSING",
        "COMPONENT_UNKNOWN",
        "ISSUE_UNKNOWN",
        "TEXT_RESERVED",
        "LABEL_RESERVED",
    ] {
        assert!(
            text.contains(&format!("`{reason}`, on ")),
            "{reason}: {text}"
        );
    }
}

/// Names the generated tonic client and server from outside the crate, so
/// they are proven exported.
#[test]
fn the_server_and_client_are_exported() {
    let _ = std::mem::size_of::<
        intake_service_client::IntakeServiceClient<tonic::transport::Channel>,
    >();
    let _ = server_size::<Never>;
}

/// The size of the generated server over `T`; naming it proves the server
/// and its service trait exported.
fn server_size<T: intake_service_server::IntakeService>() -> usize {
    std::mem::size_of::<intake_service_server::IntakeServiceServer<T>>()
}

/// A service that is never built; it only lets `server_size` be named.
enum Never {}

#[tonic::async_trait]
impl intake_service_server::IntakeService for Never {
    async fn draft_ticket(
        &self,
        _: tonic::Request<DraftTicketRequest>,
    ) -> Result<tonic::Response<TicketDraft>, tonic::Status> {
        match *self {}
    }
    async fn validate_ticket(
        &self,
        _: tonic::Request<ValidateTicketRequest>,
    ) -> Result<tonic::Response<ValidateTicketResponse>, tonic::Status> {
        match *self {}
    }
    async fn search_tickets(
        &self,
        _: tonic::Request<SearchTicketsRequest>,
    ) -> Result<tonic::Response<SearchTicketsResponse>, tonic::Status> {
        match *self {}
    }
    async fn submit_ticket(
        &self,
        _: tonic::Request<SubmitTicketRequest>,
    ) -> Result<tonic::Response<TicketDraft>, tonic::Status> {
        match *self {}
    }
}
