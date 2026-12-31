//! OTLP for facts: the one Rust code that builds or reads OTLP records, and the reference for
//! the journal line format.
//!
//! A [`Fact`] encodes to one export request, an [`Export`], with one resource, one scope and
//! one record. [`encode_line`] writes it as a journal line and [`decode_line`] reads one back
//! to the same [`Fact`], so the plane and the report tool need no second decoder. A runner's
//! `Facts` event carries the same messages, but one of its requests may hold several records:
//! [`split`] divides it into one-record requests and decodes each on its own. [`journal`] reads
//! the journal's day files of these lines, giving each decoded line's [`Export`] and [`Fact`].
//!
//! # The request
//!
//! - **Resource:** `service.name`, `service.version`, `service.instance.id` and `host.name`,
//!   in that order, from the caller's [`Origin`].
//! - **Scope:** name [`SCOPE_NAME`](mintswarm_domain::facts::SCOPE_NAME), version
//!   [`CATALOGUE_VERSION`](mintswarm_domain::facts::CATALOGUE_VERSION) as a decimal string,
//!   and [`SCHEMA_URL`](mintswarm_domain::facts::SCHEMA_URL) as the `schemaUrl` of the
//!   `ScopeSpans` or `ScopeLogs`.
//! - **Record attributes,** in this order:
//!   1. the five `mintswarm.item.*` keys;
//!   2. the [envelope keys](mintswarm_domain::facts::envelope) that are present;
//!   3. on a log record only, `mintswarm.fact.id`, the record's fact id in hex; spans do not
//!      carry it;
//!   4. the kind's attributes in the catalogue's field order.
//!
//!   A string becomes a `stringValue`, an integer an `intValue`, a double a `doubleValue`, a
//!   boolean a `boolValue` and an array an `arrayValue`. An integer attribute above `i64::MAX`
//!   is refused by [`encode_line`].
//! - **A log record** has `timeUnixNano`, `eventName` (the kind's event name), `traceId` and
//!   the `spanId` of the span it concerns, or of the item's root.
//! - **A span** has `traceId`, `spanId`, `parentSpanId` (the parent span, or the item's root;
//!   absent on the root itself), `name` (the kind's template with `{key}` filled from the
//!   attribute), `kind` `SPAN_KIND_INTERNAL`, its start and end times, its links and its
//!   status. A link carries the target item's trace id and the span id of the target's span,
//!   or of its root; its attributes are in field order, with the `mintswarm.link.to.*` keys in
//!   the place of `target`.
//! - **Status:** OK for a stage run whose `mintswarm.outcome.status` is `complete` or
//!   `needs_input`, ERROR for `failed`. An UNSET status, for `unknown` and for every kind
//!   without an outcome, is omitted; `"status":{}` is refused on reading.
//!
//! # The line
//!
//! - OTLP/JSON: lowerCamelCase keys, enums as integers, 64-bit integers as strings, fields
//!   with their default value omitted, and `traceId`, `spanId` and `parentSpanId` in lowercase
//!   hex instead of base64, at span, link and log-record level.
//! - Compact, with object keys sorted, and non-ASCII text written as raw UTF-8. Arrays keep
//!   their order.
//! - [`encode_line`] returns the line without a trailing `\n`; the journal adds it.
//!
//! Decoding refuses a request with other than exactly one resource, scope and record, a scope
//! name other than the catalogue's, a scope version that is not a decimal number without sign
//! or leading zero from 1 up to
//! [`CATALOGUE_VERSION`](mintswarm_domain::facts::CATALOGUE_VERSION), and any record that is
//! not exactly the encoding of the fact it decodes to, its ids and fact id included. An older
//! record is compared with its fact's encoding at the record's own scope version.
//!
//! # The bytes
//!
//! A one-record request is also kept as its protobuf bytes, as the plane's facts table stores
//! it. [`to_bytes`] gives the protobuf encoding of the request, without its signal; the reader
//! knows the signal from where it keeps the bytes, and [`from_bytes`] and [`decode_bytes`] read
//! them back under it. The SHA-256 of exactly those bytes, [`sha256`], is the record's
//! identity: an exact copy gives the same digest, and a copy that differs in any field, its
//! resource or its provenance included, gives another.
//!
//! # The feed
//!
//! The plane's fact feed, `mintswarm.facts.v1`'s `ListFacts`, answers each stored row as a
//! `FactRecord` holding its request. [`fact_record`] decodes one row's bytes under its signal into
//! that record, and [`list_facts_page`] builds a page of rows in the order given, with its `next`
//! cursor, so the plane passes bytes and never names an OTLP type. [`export_of`] gives back the
//! request a record holds.
//!
//! # The metrics
//!
//! A runner's `Telemetry` carries one metrics export request, which the plane's telemetry sink
//! keeps as its protobuf bytes. [`metrics_sample`] gives those bytes with the request's latest
//! data-point time, as a plain [`MetricsSample`], so the plane stores a sample without naming an
//! OTLP type, and [`metrics_from_bytes`] reads the bytes back to the same request.
//!
//! # The totals snapshot
//!
//! `mintswarm.facts.v1`'s `GetTotals` answers the totals snapshot, which [`totals_snapshot`]
//! builds from plain values: each live plane instance as a [`TotalsInstance`], its series as
//! [`TotalsSeries`] of a [`TotalsValue`], and the stored runner samples as their protobuf bytes.
//! It gives one `ResourceMetrics` per instance, with `service.name` and `service.instance.id`
//! and one scope with no name or version, its counters as monotonic cumulative `Sum`s and its
//! histograms as cumulative `Histogram`s with their explicit bounds, every point starting at the
//! instance's start and timed at its last flush. The `resource_metrics` of each sample follow,
//! decoded and kept as they are. Everything is in the order given, so the same input gives the
//! same bytes.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::{Fact, Signal};
use prost::Message as _;
use sha2::{Digest as _, Sha256};

use crate::facts::v1::{FactRecord, ListFactsResponse, fact_record};
use crate::opentelemetry::proto::collector::logs::v1::ExportLogsServiceRequest;
use crate::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use crate::opentelemetry::proto::collector::trace::v1::ExportTraceServiceRequest;
use crate::opentelemetry::proto::metrics::v1::metric::Data;

mod fact;
pub mod journal;
pub mod json;
mod totals;

pub use totals::{TotalsInstance, TotalsSeries, TotalsValue, totals_snapshot};

/// One OTLP export request: spans or log records.
#[derive(Clone, Debug, PartialEq)]
pub enum Export {
    Traces(ExportTraceServiceRequest),
    Logs(ExportLogsServiceRequest),
}

/// Who wrote a record: the resource attributes of its request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    /// `service.name`: the writer, for example `mintswarm-runner`.
    pub service_name: String,
    /// `service.version`.
    pub service_version: String,
    /// `service.instance.id`: a UUID per process.
    pub instance_id: String,
    /// `host.name`.
    pub host_name: String,
}

/// Why a fact or a line was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The text is not the OTLP/JSON form of an export request.
    Json(String),
    /// The request does not have the shape of a fact: one resource, one scope of the catalogue
    /// and one record, without an empty status.
    Shape(String),
    /// An attribute value has no OTLP encoding, or an OTLP value no attribute decoding.
    Value(String),
    /// The record does not decode to a fact.
    Fact(String),
    /// An id or the fact id differs from the one the decoded fact derives.
    Ids(String),
    /// The record differs from the encoding of the fact it decodes to.
    Differs,
    /// The bytes are not the protobuf encoding of an export request of their signal.
    Protobuf(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Json(detail) => write!(f, "not an OTLP/JSON export request: {detail}"),
            Error::Shape(detail) => write!(f, "not the request of one fact: {detail}"),
            Error::Value(detail) => write!(f, "an attribute value does not encode: {detail}"),
            Error::Fact(detail) => write!(f, "the record is not a fact: {detail}"),
            Error::Ids(detail) => write!(f, "an id differs from the fact's: {detail}"),
            Error::Differs => f.write_str("the record is not the encoding of its fact"),
            Error::Protobuf(detail) => write!(f, "not a protobuf export request: {detail}"),
        }
    }
}

impl std::error::Error for Error {}

impl Export {
    /// The signal of the request's records: [`Signal::Span`] for traces, [`Signal::Log`] for
    /// logs.
    pub fn signal(&self) -> Signal {
        match self {
            Export::Traces(_) => Signal::Span,
            Export::Logs(_) => Signal::Log,
        }
    }
}

/// The protobuf encoding of `export`'s request, without its signal.
pub fn to_bytes(export: &Export) -> Vec<u8> {
    match export {
        Export::Traces(request) => request.encode_to_vec(),
        Export::Logs(request) => request.encode_to_vec(),
    }
}

/// The export request of `signal` whose protobuf encoding is `bytes`.
pub fn from_bytes(signal: Signal, bytes: &[u8]) -> Result<Export, Error> {
    let protobuf = |error: prost::DecodeError| Error::Protobuf(error.to_string());
    Ok(match signal {
        Signal::Span => Export::Traces(ExportTraceServiceRequest::decode(bytes).map_err(protobuf)?),
        Signal::Log => Export::Logs(ExportLogsServiceRequest::decode(bytes).map_err(protobuf)?),
    })
}

/// The feed's `FactRecord` of the request of `signal` whose protobuf encoding is `bytes`: its
/// `spans` case for a span, its `logs` case for a log record.
pub fn fact_record(signal: Signal, bytes: &[u8]) -> Result<FactRecord, Error> {
    let record = match from_bytes(signal, bytes)? {
        Export::Traces(request) => fact_record::Record::Spans(request),
        Export::Logs(request) => fact_record::Record::Logs(request),
    };
    Ok(FactRecord {
        record: Some(record),
    })
}

/// The `ListFacts` page of `rows`, each a signal and the protobuf bytes of its request, as
/// [`fact_record`]s in the order given, with the cursor `next`. Fails on the first row that does
/// not decode.
pub fn list_facts_page<'a>(
    rows: impl IntoIterator<Item = (Signal, &'a [u8])>,
    next: String,
) -> Result<ListFactsResponse, Error> {
    let records = rows
        .into_iter()
        .map(|(signal, bytes)| fact_record(signal, bytes))
        .collect::<Result<_, _>>()?;
    Ok(ListFactsResponse { records, next })
}

/// The export request `record` holds; `None` when no case is set.
pub fn export_of(record: &FactRecord) -> Option<Export> {
    match &record.record {
        Some(fact_record::Record::Spans(request)) => Some(Export::Traces(request.clone())),
        Some(fact_record::Record::Logs(request)) => Some(Export::Logs(request.clone())),
        None => None,
    }
}

/// The fact the protobuf bytes `bytes` of a request of `signal` hold.
pub fn decode_bytes(signal: Signal, bytes: &[u8]) -> Result<Fact, Error> {
    decode(&from_bytes(signal, bytes)?)
}

/// The SHA-256 of `bytes`, a record's identity when they are its [`to_bytes`].
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The export request of `fact`, written by `origin`.
pub fn encode(fact: &Fact, origin: &Origin) -> Result<Export, Error> {
    fact::encode(fact, origin)
}

/// The fact `export` is the encoding of; the resource is not read.
pub fn decode(export: &Export) -> Result<Fact, Error> {
    fact::decode(export)
}

/// One record of a request [`split`] divided.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The record's zero-based place in its request, counted across resources and scopes.
    pub index: usize,
    /// The request of this record alone, with its resource and scope.
    pub export: Export,
    /// The fact [`decode`] reads from [`export`](Self::export), or why it refused it.
    pub fact: Result<Fact, Error>,
}

/// The records of `export` in request order, each as a one-record request with its own decode
/// result; a request without records gives none.
pub fn split(export: &Export) -> Vec<Record> {
    fact::records(export)
        .into_iter()
        .enumerate()
        .map(|(index, export)| {
            let fact = decode(&export);
            Record {
                index,
                export,
                fact,
            }
        })
        .collect()
}

/// The journal line of `fact`, written by `origin`, without a trailing `\n`.
pub fn encode_line(fact: &Fact, origin: &Origin) -> Result<String, Error> {
    Ok(json::to_json(&encode(fact, origin)?))
}

/// The fact a journal line holds.
pub fn decode_line(line: &str) -> Result<Fact, Error> {
    decode(&json::from_json(line)?)
}

/// A metrics export request as the plane stores it: its protobuf bytes and its latest data-point
/// time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricsSample {
    /// The protobuf encoding of the request.
    pub bytes: Vec<u8>,
    /// The greatest `time_unix_nano` of the request's data points; `None` when it has no point
    /// with a time set.
    pub latest_point: Option<SystemTime>,
}

/// The [`MetricsSample`] of `request`: its protobuf bytes, and the greatest `time_unix_nano`
/// over every data point of every gauge, sum, histogram, exponential histogram and summary under
/// every resource and scope, a time of 0 read as unset.
pub fn metrics_sample(request: &ExportMetricsServiceRequest) -> MetricsSample {
    let latest = request
        .resource_metrics
        .iter()
        .flat_map(|resource| &resource.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .filter_map(|metric| metric.data.as_ref())
        .flat_map(point_times)
        .filter(|time| *time != 0)
        .max();
    MetricsSample {
        bytes: request.encode_to_vec(),
        latest_point: latest.map(|nanos| UNIX_EPOCH + Duration::from_nanos(nanos)),
    }
}

/// The `time_unix_nano` of each data point of `data`.
fn point_times(data: &Data) -> Vec<u64> {
    match data {
        Data::Gauge(gauge) => gauge.data_points.iter().map(|p| p.time_unix_nano).collect(),
        Data::Sum(sum) => sum.data_points.iter().map(|p| p.time_unix_nano).collect(),
        Data::Histogram(histogram) => histogram
            .data_points
            .iter()
            .map(|p| p.time_unix_nano)
            .collect(),
        Data::ExponentialHistogram(histogram) => histogram
            .data_points
            .iter()
            .map(|p| p.time_unix_nano)
            .collect(),
        Data::Summary(summary) => summary
            .data_points
            .iter()
            .map(|p| p.time_unix_nano)
            .collect(),
    }
}

/// The metrics export request whose protobuf encoding is `bytes`; [`Error::Protobuf`] when they
/// are not one.
pub fn metrics_from_bytes(bytes: &[u8]) -> Result<ExportMetricsServiceRequest, Error> {
    ExportMetricsServiceRequest::decode(bytes).map_err(|error| Error::Protobuf(error.to_string()))
}
