//! The `FactsService` contract of `mintswarm.facts.v1`: its three reads bound to `GET` at their
//! routes, a page that holds its records only as the vendored OTLP export requests, the report's
//! request and response, the totals' empty request and their response holding one OTLP metrics
//! export request, its enums' unspecified zero values, and a page through ProtoJSON with its ids
//! in base64, checked against the embedded descriptor set; and the exported tonic client and
//! server.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_proto::facts::v1::{
    FactRecord, FactsReportFormat, FactsReportGrouping, GetReportRequest, GetReportResponse,
    GetTotalsRequest, GetTotalsResponse, ListFactsRequest, ListFactsResponse, fact_record,
    facts_service_client, facts_service_server,
};
use mintswarm_proto::json;
use mintswarm_proto::opentelemetry::proto::collector::logs::v1::ExportLogsServiceRequest;
use mintswarm_proto::opentelemetry::proto::collector::trace::v1::ExportTraceServiceRequest;
use mintswarm_proto::opentelemetry::proto::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use mintswarm_proto::opentelemetry::proto::trace::v1::{
    ResourceSpans, ScopeSpans, Span, span::SpanKind,
};
use prost_reflect::{
    Cardinality, DescriptorPool, Kind, MessageDescriptor, ServiceDescriptor, Value,
};

/// The package's full name.
const PACKAGE: &str = "mintswarm.facts.v1";

/// Each read with the `get` path of its route.
const ROUTES: [(&str, &str); 3] = [
    ("ListFacts", "/v1/facts"),
    ("GetReport", "/v1/facts/report"),
    ("GetTotals", "/v1/facts/totals"),
];

/// The trace export request's full name.
const TRACE_EXPORT: &str = "opentelemetry.proto.collector.trace.v1.ExportTraceServiceRequest";

/// The logs export request's full name.
const LOGS_EXPORT: &str = "opentelemetry.proto.collector.logs.v1.ExportLogsServiceRequest";

/// The metrics export request's full name.
const METRICS_EXPORT: &str = "opentelemetry.proto.collector.metrics.v1.ExportMetricsServiceRequest";

fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

fn service() -> ServiceDescriptor {
    pool()
        .get_service_by_name(&format!("{PACKAGE}.FactsService"))
        .expect("facts.proto defines FactsService")
}

fn message(name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(&format!("{PACKAGE}.{name}"))
        .unwrap_or_else(|| panic!("{PACKAGE} defines {name}"))
}

/// A field's type, as its message's or enum's full name or its scalar kind's name.
fn type_name(kind: &Kind) -> String {
    match kind {
        Kind::Message(message) => message.full_name().to_owned(),
        Kind::Enum(enumeration) => enumeration.full_name().to_owned(),
        other => format!("{other:?}"),
    }
}

/// A message's fields, as their name, type and whether they repeat.
fn fields(name: &str) -> Vec<(String, String, bool)> {
    message(name)
        .fields()
        .map(|field| {
            (
                field.name().to_owned(),
                type_name(&field.kind()),
                field.cardinality() == Cardinality::Repeated,
            )
        })
        .collect()
}

fn field(name: &str, kind: &str, repeated: bool) -> (String, String, bool) {
    (name.to_owned(), kind.to_owned(), repeated)
}

#[test]
fn facts_service_declares_its_reads_on_get() {
    let methods: Vec<String> = service()
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    assert_eq!(methods, ROUTES.map(|(name, _)| name));
    let http = pool()
        .get_extension_by_name("google.api.http")
        .expect("the pool holds google.api.http");
    for (name, path) in ROUTES {
        let method = service()
            .methods()
            .find(|method| method.name() == name)
            .unwrap_or_else(|| panic!("FactsService has {name}"));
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

/// Every message type reachable from `message` through its fields, `message` included.
fn reachable(message: &MessageDescriptor, seen: &mut BTreeSet<String>) {
    if !seen.insert(message.full_name().to_owned()) {
        return;
    }
    for field in message.fields() {
        if let Kind::Message(inner) = field.kind() {
            reachable(&inner, seen);
        }
    }
}

#[test]
fn a_page_holds_records_only_as_otlp_export_requests() {
    assert_eq!(
        fields("ListFactsResponse"),
        [
            field("records", &format!("{PACKAGE}.FactRecord"), true),
            field("next", "string", false),
        ]
    );
    assert_eq!(
        fields("FactRecord"),
        [
            field("spans", TRACE_EXPORT, false),
            field("logs", LOGS_EXPORT, false),
        ]
    );
    let record = message("FactRecord");
    let oneofs: Vec<(String, Vec<String>)> = record
        .oneofs()
        .map(|oneof| {
            (
                oneof.name().to_owned(),
                oneof
                    .fields()
                    .map(|field| field.name().to_owned())
                    .collect(),
            )
        })
        .collect();
    assert_eq!(
        oneofs,
        [(
            "record".to_owned(),
            vec!["spans".to_owned(), "logs".to_owned()]
        )]
    );
    let mut seen = BTreeSet::new();
    reachable(&message("ListFactsResponse"), &mut seen);
    let own: BTreeSet<String> = seen
        .into_iter()
        .filter(|name| !name.starts_with("opentelemetry.proto."))
        .collect();
    assert_eq!(
        own,
        BTreeSet::from([
            format!("{PACKAGE}.FactRecord"),
            format!("{PACKAGE}.ListFactsResponse"),
        ])
    );
}

#[test]
fn list_facts_takes_after_and_limit() {
    assert_eq!(
        fields("ListFactsRequest"),
        [
            field("after", "string", false),
            field("limit", "int32", false)
        ]
    );
}

#[test]
fn get_report_takes_window_by_format_and_at() {
    assert_eq!(
        fields("GetReportRequest"),
        [
            field("window", "string", false),
            field("by", &format!("{PACKAGE}.FactsReportGrouping"), false),
            field("format", &format!("{PACKAGE}.FactsReportFormat"), false),
            field("at", "google.protobuf.Timestamp", false),
        ]
    );
    assert_eq!(
        fields("GetReportResponse"),
        [field("text", "string", false)]
    );
}

#[test]
fn get_totals_takes_nothing_and_answers_an_otlp_metrics_export() {
    assert_eq!(fields("GetTotalsRequest"), []);
    assert_eq!(
        fields("GetTotalsResponse"),
        [field("metrics", METRICS_EXPORT, false)]
    );
}

#[test]
fn the_enums_read_unspecified_as_zero() {
    for (name, values) in [
        (
            "FactsReportGrouping",
            [
                "FACTS_REPORT_GROUPING_UNSPECIFIED",
                "FACTS_REPORT_GROUPING_ITEM",
                "FACTS_REPORT_GROUPING_STAGE",
                "FACTS_REPORT_GROUPING_WEEK",
            ],
        ),
        (
            "FactsReportFormat",
            [
                "FACTS_REPORT_FORMAT_UNSPECIFIED",
                "FACTS_REPORT_FORMAT_MARKDOWN",
                "FACTS_REPORT_FORMAT_JSON_LINES",
                "FACTS_REPORT_FORMAT_CSV",
            ],
        ),
    ] {
        let enumeration = pool()
            .get_enum_by_name(&format!("{PACKAGE}.{name}"))
            .unwrap_or_else(|| panic!("{PACKAGE} defines {name}"));
        let declared: Vec<(i32, String)> = enumeration
            .values()
            .map(|value| (value.number(), value.name().to_owned()))
            .collect();
        let expected: Vec<(i32, String)> = (0..)
            .zip(values)
            .map(|(number, name)| (number, name.to_owned()))
            .collect();
        assert_eq!(declared, expected, "{name}");
    }
    let request = GetReportRequest::default();
    assert_eq!(request.by(), FactsReportGrouping::Unspecified);
    assert_eq!(request.format(), FactsReportFormat::Unspecified);
}

/// `message` written as ProtoJSON and read back.
fn round_trip<M>(message: &M) -> (serde_json::Value, M)
where
    M: prost::Message + prost::Name + Default,
{
    let mut written = Vec::new();
    json::serialize(message, &mut serde_json::Serializer::new(&mut written)).expect("serialises");
    let value: serde_json::Value = serde_json::from_slice(&written).expect("JSON");
    let read = json::deserialize::<M, _>(value.clone()).expect("reads back");
    (value, read)
}

#[test]
fn a_page_writes_ids_in_base64_and_enums_as_names() {
    let trace_id: Vec<u8> = (0x00..=0x0f).collect();
    let span_id: Vec<u8> = (0x00..=0x07).collect();
    let span = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            scope_spans: vec![ScopeSpans {
                spans: vec![Span {
                    trace_id: trace_id.clone(),
                    span_id: span_id.clone(),
                    name: "stage".to_owned(),
                    kind: SpanKind::Internal as i32,
                    ..Span::default()
                }],
                ..ScopeSpans::default()
            }],
            ..ResourceSpans::default()
        }],
    };
    let log = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            scope_logs: vec![ScopeLogs {
                log_records: vec![LogRecord {
                    trace_id,
                    span_id,
                    ..LogRecord::default()
                }],
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    };
    let page = ListFactsResponse {
        records: vec![
            FactRecord {
                record: Some(fact_record::Record::Spans(span)),
            },
            FactRecord {
                record: Some(fact_record::Record::Logs(log)),
            },
        ],
        next: "cursor".to_owned(),
    };
    let (value, read) = round_trip(&page);
    assert_eq!(read, page);
    let span = &value["records"][0]["spans"]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["traceId"], "AAECAwQFBgcICQoLDA0ODw==");
    assert_eq!(span["spanId"], "AAECAwQFBgc=");
    assert_eq!(span["kind"], "SPAN_KIND_INTERNAL");
    let log = &value["records"][1]["logs"]["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(log["traceId"], "AAECAwQFBgcICQoLDA0ODw==");
    assert_eq!(log["spanId"], "AAECAwQFBgc=");
    assert_eq!(value["next"], "cursor");
}

/// The generated client and server are exported.
#[test]
fn the_client_and_server_are_exported() {
    fn exported<T>() {}
    exported::<facts_service_client::FactsServiceClient<tonic::transport::Channel>>();
    assert_eq!(
        <facts_service_server::FactsServiceServer<Unused> as tonic::server::NamedService>::NAME,
        "mintswarm.facts.v1.FactsService"
    );
}

/// A server that is never called, for the server's name.
struct Unused;

#[tonic::async_trait]
impl facts_service_server::FactsService for Unused {
    async fn list_facts(
        &self,
        _: tonic::Request<ListFactsRequest>,
    ) -> Result<tonic::Response<ListFactsResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn get_report(
        &self,
        _: tonic::Request<GetReportRequest>,
    ) -> Result<tonic::Response<GetReportResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn get_totals(
        &self,
        _: tonic::Request<GetTotalsRequest>,
    ) -> Result<tonic::Response<GetTotalsResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("unused"))
    }
}
