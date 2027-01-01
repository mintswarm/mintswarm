//! Rust code generated from the protos under `api/proto/`: the shared
//! `Secret`, the runner protocol, the runner's local job tools service, the job
//! vocabulary, the watch protocol, the facts contract, the authentication contract
//! and the Control API contract; and the hand-written job rules in [`job`]: the pipeline table,
//! its planner and its counters, the queue model, the assigner pass's rules and
//! the kind projection.
//!
//! It also generates the eight vendored OTLP packages under `api/proto/opentelemetry/`:
//! `opentelemetry.proto.{common,resource,trace,logs,metrics}.v1` and
//! `opentelemetry.proto.collector.{trace,logs,metrics}.v1`, at [`opentelemetry`]. The
//! runner protocol's `Facts` and `Telemetry` and the facts contract's `FactRecord` carry
//! their export requests, and [`otlp`] encodes and decodes them.
//!
//! `build.rs` compiles every `.proto` there into `OUT_DIR`; nothing generated
//! is committed. The messages carry prost's binary encoding; their proto3 JSON
//! mapping goes through [`json`], and their serde naming, the form stored rows
//! and the frontmatter hold, through [`serde_naming`]. The well-known types, such as
//! `google.protobuf.Timestamp`, are at [`prost_types`].

/// The well-known types, such as `Timestamp` and `Duration`, that the
/// generated messages use: `prost-reflect`'s re-export of `prost-types`, so
/// they are the same types that [`json`] serialises.
pub use prost_reflect::prost_types;

/// The `mintswarm.*` packages, mounted at their package path so the generated
/// paths to the OTLP packages resolve; `job::v1` is re-exported from the
/// hand-written [`job`] module, and the other packages at the crate root.
mod mintswarm {
    /// The `mintswarm.common.v1` package.
    pub mod common {
        /// Version 1 of the types the other packages share: `Secret`
        /// (`secret.proto`), which `runner::v1` and `auth::v1` hold.
        pub mod v1 {
            tonic::include_proto!("mintswarm.common.v1");

            /// Prints `Secret(<redacted>)`, never the value (the runner protocol
            /// design on #156, §9.5).
            ///
            /// `build.rs` skips prost's derived `Debug` for `Secret`, so every
            /// message that contains one redacts it through its own derived
            /// `Debug`.
            impl std::fmt::Debug for Secret {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("Secret(<redacted>)")
                }
            }
        }
    }

    /// The `mintswarm.runner.v1` package, and the runner's local
    /// `mintswarm.runner.local.v1` package at `runner::local`.
    pub mod runner {
        /// Version 1 of the runner protocol: `RunnerService` and its messages
        /// (`runner.proto`), with the generated tonic client and server; the
        /// `Connect` stream's envelopes, `ConnectRequest` and `ConnectResponse`,
        /// and the messages they carry (`connect.proto`); `StepKind`
        /// (`steps.proto`); the runner events, `RunnerEvent` and `EventBatch`
        /// (`events.proto`); and the artefact kinds, `ArtefactKind` and the
        /// `ArtefactClass` of its `artefact_class` value option (`artefact.proto`),
        /// from which `mintswarm-domain` generates its own `ArtefactKind`. Its
        /// secrets are `common::v1::Secret`.
        ///
        /// The client has no `connect(dst)` constructor, since it would clash
        /// with the `Connect` RPC's method: build one with
        /// `RunnerServiceClient::new(channel)`.
        pub mod v1 {
            tonic::include_proto!("mintswarm.runner.v1");

            /// The `google.rpc.ErrorInfo` reason of a `FAILED_PRECONDITION` from
            /// `Register` when a repository the runner holds is not one of the
            /// project's (design §9.1).
            pub const REPOSITORY_MISMATCH: &str = "repository_mismatch";

            /// The `google.rpc.ErrorInfo` reason of a `FAILED_PRECONDITION` from
            /// `Register` when the runner's protocol minor is below the lowest
            /// the plane accepts (design §9.1, §10).
            pub const UPGRADE_REQUIRED: &str = "upgrade_required";

            /// The only `client_assertion_type` `Authenticate` accepts (RFC 7523; design
            /// §9.2).
            pub const ASSERTION_TYPE: &str =
                "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
        }

        /// The `mintswarm.runner.local.v1` package.
        pub mod local {
            /// Version 1 of the runner's local service: `JobToolsService` and
            /// its messages (`job_tools.proto`), with the generated tonic
            /// client and server, served on the runner directory's
            /// `run/tools.sock`. The package is self-contained: it imports no
            /// other package.
            ///
            /// Like every client in this crate, the client has no
            /// `connect(dst)` constructor: build one with
            /// `JobToolsServiceClient::new(channel)`, which suits a channel over
            /// a Unix socket.
            pub mod v1 {
                tonic::include_proto!("mintswarm.runner.local.v1");
            }
        }
    }

    /// The `mintswarm.job.v1` package.
    pub mod job {
        /// Version 1 of the job vocabulary: `WorkItemKind`, `JobState`, `Event`,
        /// `EscalationCause`, `AssignReason`, `JobKind`, `InteractionKind`,
        /// `Executor`, `JobStatus` and `BlockReason` (`job.proto`); and the
        /// permission messages of design #630, §10: `PermissionRequest`, its
        /// `PermissionAcknowledgement`, `PermissionAnswer` and the later
        /// `PermissionAnswered`, with `ItemRule` (`permission.proto`).
        ///
        /// `Event` is a generic name; use it qualified, as `job::v1::Event`.
        pub mod v1 {
            tonic::include_proto!("mintswarm.job.v1");
        }
    }

    /// The `mintswarm.watch.v1` package.
    pub mod watch {
        /// Version 1 of the watch protocol: `WatchService`, with the generated
        /// tonic client and server, the `WatchEvent` envelope, the `WatchFilter`
        /// and the stream's marks (`watch.proto`); the `github.webhook` body,
        /// `GitHubWebhook`, with `IssueDependency` and `UntrustedText`
        /// (`github.proto`); and `ItemRef`, which both use (`common.proto`).
        ///
        /// Like every client in this crate, the client has no `connect(dst)`
        /// constructor: build one with `WatchServiceClient::new(channel)`.
        pub mod v1 {
            tonic::include_proto!("mintswarm.watch.v1");
        }
    }

    /// The `mintswarm.facts.v1` package.
    pub mod facts {
        /// Version 1 of the facts contract: `FactsService`, its requests and
        /// responses, `FactRecord`, `FactsReportGrouping` and
        /// `FactsReportFormat` (`facts.proto`), with the generated tonic
        /// client and server. `FactRecord` holds the export requests of the
        /// vendored OTLP packages at [`crate::opentelemetry`].
        ///
        /// Like every client in this crate, the client has no `connect(dst)`
        /// constructor: build one with `FactsServiceClient::new(channel)`.
        pub mod v1 {
            tonic::include_proto!("mintswarm.facts.v1");
        }
    }

    /// The `mintswarm.auth.v1` package.
    pub mod auth {
        /// Version 1 of the authentication contract (design #634, §13): the
        /// availability types, `ActionAvailability` with `ActionKind`,
        /// `AvailabilityState` and `AvailabilityReason`, and `ActionRefusal`,
        /// the detail of a refused write (`availability.proto`);
        /// and `AuthService`, its messages, `ClientKind` and `LinkState`
        /// (`auth.proto`), with the generated tonic client and server. Its
        /// secrets are `common::v1::Secret`.
        ///
        /// Like every client in this crate, the client has no `connect(dst)`
        /// constructor: build one with `AuthServiceClient::new(channel)`.
        pub mod v1 {
            tonic::include_proto!("mintswarm.auth.v1");
        }
    }

    /// The `mintswarm.control.v1` package.
    pub mod control {
        /// Version 1 of the Control API contract (design #578, §6): the
        /// resources the reads return, `Project`, `Item`, `Pull`, `Job`,
        /// `StageRun`, `Budget`, `Directive`, `Warning` and
        /// `ReviewLogEntry`, with their parts, references, details and enums
        /// (`resources.proto`); `ObserveService`, its requests and
        /// responses, `ItemView`, `JobClass`, `ReviewLogView` and
        /// `ReviewLogEntryKind` (`observe.proto`);
        /// `ControlService`, the directive calls of design #577, §6, with
        /// their requests and responses (`control.proto`); and
        /// `IntakeService`, with `TicketDraft`, `Ticket` and their requests
        /// and responses (`intake.proto`); and `AttentionService`, its
        /// `AttentionRow`, `AttentionEntry`, `AttentionRun`,
        /// `WaitingForRunner`, the entry details and its `AttentionOutcome`,
        /// `AttentionView` and `AttentionGroup`, and its writes' `Reply`,
        /// `RespondResponse`, `RespondRefusalDetail`, `ItemDraft`,
        /// `ListDraftsResponse`, `AnswerPermissionResponse`,
        /// `AnswerResponse`, `AnswerHold`, `SetOutcome` and `AnswerSource`,
        /// with their requests (`attention.proto`); each with the generated tonic
        /// client and server. Its titles, the text of a ticket draft and a
        /// review log's findings are `watch::v1::UntrustedText`, its job
        /// enums those of `job::v1`, a review log's verdicts, severities
        /// and answers the artefact enums of `runner::v1`, and the
        /// `availability` of `Item` and `Pull` is `auth::v1::ActionAvailability`.
        ///
        /// Like every client in this crate, the client has no `connect(dst)`
        /// constructor: build one with `ObserveServiceClient::new(channel)`,
        /// `ControlServiceClient::new(channel)`,
        /// `IntakeServiceClient::new(channel)` or
        /// `AttentionServiceClient::new(channel)`.
        pub mod v1 {
            tonic::include_proto!("mintswarm.control.v1");
        }
    }
}

pub use mintswarm::{auth, common, control, facts, runner, watch};

pub mod job;

/// The vendored OTLP packages, `opentelemetry.proto.*`, mounted at their package path so the
/// generated cross-package paths resolve. `runner::v1` holds their export requests in `Facts`
/// and `Telemetry`, and `facts::v1` in `FactRecord`; [`otlp`] encodes and decodes them.
pub mod opentelemetry {
    /// The `opentelemetry.proto` packages.
    pub mod proto {
        /// The `opentelemetry.proto.common` package.
        pub mod common {
            /// `AnyValue`, `KeyValue` and `InstrumentationScope` (`common.proto`).
            pub mod v1 {
                tonic::include_proto!("opentelemetry.proto.common.v1");
            }
        }

        /// The `opentelemetry.proto.resource` package.
        pub mod resource {
            /// `Resource` (`resource.proto`).
            pub mod v1 {
                tonic::include_proto!("opentelemetry.proto.resource.v1");
            }
        }

        /// The `opentelemetry.proto.trace` package.
        pub mod trace {
            /// Spans and their resource and scope groupings (`trace.proto`).
            pub mod v1 {
                tonic::include_proto!("opentelemetry.proto.trace.v1");
            }
        }

        /// The `opentelemetry.proto.logs` package.
        pub mod logs {
            /// Log records and their resource and scope groupings (`logs.proto`).
            pub mod v1 {
                tonic::include_proto!("opentelemetry.proto.logs.v1");
            }
        }

        /// The `opentelemetry.proto.metrics` package.
        pub mod metrics {
            /// Metrics and their resource and scope groupings (`metrics.proto`).
            pub mod v1 {
                tonic::include_proto!("opentelemetry.proto.metrics.v1");
            }
        }

        /// The `opentelemetry.proto.collector` packages: the export services.
        pub mod collector {
            /// The `opentelemetry.proto.collector.trace` package.
            pub mod trace {
                /// `TraceService` and `ExportTraceServiceRequest` (`trace_service.proto`).
                pub mod v1 {
                    tonic::include_proto!("opentelemetry.proto.collector.trace.v1");
                }
            }

            /// The `opentelemetry.proto.collector.logs` package.
            pub mod logs {
                /// `LogsService` and `ExportLogsServiceRequest` (`logs_service.proto`).
                pub mod v1 {
                    tonic::include_proto!("opentelemetry.proto.collector.logs.v1");
                }
            }

            /// The `opentelemetry.proto.collector.metrics` package.
            pub mod metrics {
                /// `MetricsService` and `ExportMetricsServiceRequest`
                /// (`metrics_service.proto`).
                pub mod v1 {
                    tonic::include_proto!("opentelemetry.proto.collector.metrics.v1");
                }
            }
        }
    }
}

/// The receive checks: each received `runner/v1` message, and a stage's
/// `StageResult`, is accepted or refused with a typed error naming the
/// message, the field and the rule.
pub mod check;

/// The proto3 JSON mapping of every generated message, derived from the
/// protos (design §12.4), with Z-normalised RFC 3339 timestamps.
///
/// `build.rs` writes the descriptor set into `OUT_DIR` and gives every message
/// `prost::Name`; this module finds a message's descriptor by its full name,
/// transcodes it to a `prost_reflect::DynamicMessage` through the binary
/// encoding, and lets `prost-reflect` write or read the JSON with its default
/// options: lowerCamel keys on output, JSON or proto names on input, full
/// enum value names, defaults omitted, proto3 `optional` presence kept, and
/// unknown keys refused.
///
/// Every `Secret`, at any depth, is written as `{"value":"<redacted>"}`, never
/// its value (design §9.5, D15). No JSON that holds a `Secret` is read, since
/// JSON is never a transport for the protocol (design §11); a message whose
/// `Secret` field is absent still parses, with the field `None`.
///
/// The two functions are shaped as a serde `with` module, so a field can use
/// `#[serde(with = "mintswarm_proto::json")]`.
pub mod json {
    use std::sync::LazyLock;

    use prost::{Message, Name};
    use prost_reflect::{
        DescriptorPool, DynamicMessage, MessageDescriptor, ReflectMessage as _, Value,
    };
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserializer, Serialize as _, Serializer};

    use crate::common::v1::Secret;

    /// What a `Secret`'s value is replaced with.
    const REDACTED: &str = "<redacted>";

    /// The descriptors of every compiled proto, decoded once.
    static DESCRIPTORS: LazyLock<Result<DescriptorPool, String>> = LazyLock::new(|| {
        DescriptorPool::decode(
            include_bytes!(concat!(env!("OUT_DIR"), "/descriptors.bin")).as_slice(),
        )
        .map_err(|error| format!("the descriptor set does not decode: {error}"))
    });

    /// The descriptors of every compiled proto, shared with [`crate::schema`].
    pub(crate) fn pool() -> Result<&'static DescriptorPool, String> {
        DESCRIPTORS.as_ref().map_err(Clone::clone)
    }

    /// The descriptor of the generated message `M`.
    pub(crate) fn descriptor<M: Name>() -> Result<MessageDescriptor, String> {
        let pool = pool()?;
        let name = M::full_name();
        pool.get_message_by_name(&name)
            .ok_or_else(|| format!("no descriptor for {name}"))
    }

    /// Writes `message` as proto3 JSON, with every `Secret` redacted.
    pub fn serialize<M, S>(message: &M, serializer: S) -> Result<S::Ok, S::Error>
    where
        M: Message + Name,
        S: Serializer,
    {
        let desc = descriptor::<M>().map_err(S::Error::custom)?;
        let mut dynamic = DynamicMessage::decode(desc, message.encode_to_vec().as_slice())
            .map_err(S::Error::custom)?;
        redact(&mut dynamic).map_err(S::Error::custom)?;
        dynamic.serialize(serializer)
    }

    /// Reads `M` from proto3 JSON, refusing any JSON that holds a `Secret`.
    pub fn deserialize<'de, M, D>(deserializer: D) -> Result<M, D::Error>
    where
        M: Message + Name + Default,
        D: Deserializer<'de>,
    {
        let desc = descriptor::<M>().map_err(D::Error::custom)?;
        let dynamic = DynamicMessage::deserialize(desc, deserializer)?;
        if holds_secret(&dynamic) {
            return Err(D::Error::custom("a Secret is never read from JSON"));
        }
        dynamic.transcode_to::<M>().map_err(D::Error::custom)
    }

    /// Whether `message` is a `Secret`.
    fn is_secret(message: &DynamicMessage) -> bool {
        message.descriptor().full_name() == Secret::full_name()
    }

    /// Replaces the value of every `Secret` in `message`, itself included.
    pub(crate) fn redact(message: &mut DynamicMessage) -> Result<(), prost::DecodeError> {
        if is_secret(message) {
            message.clear();
            return message.transcode_from(&Secret {
                value: REDACTED.to_owned(),
            });
        }
        for (_, value) in message.fields_mut() {
            redact_value(value)?;
        }
        Ok(())
    }

    /// Redacts every `Secret` inside `value`.
    fn redact_value(value: &mut Value) -> Result<(), prost::DecodeError> {
        match value {
            Value::Message(message) => redact(message),
            Value::List(values) => values.iter_mut().try_for_each(redact_value),
            Value::Map(values) => values.values_mut().try_for_each(redact_value),
            _ => Ok(()),
        }
    }

    /// Whether `message`, or any message inside it, is a `Secret`.
    pub(crate) fn holds_secret(message: &DynamicMessage) -> bool {
        is_secret(message) || message.fields().any(|(_, value)| value_holds_secret(value))
    }

    /// Whether any message inside `value` is a `Secret`.
    fn value_holds_secret(value: &Value) -> bool {
        match value {
            Value::Message(message) => holds_secret(message),
            Value::List(values) => values.iter().any(value_holds_secret),
            Value::Map(values) => values.values().any(value_holds_secret),
            _ => false,
        }
    }
}

/// The descriptors of every compiled proto, as `build.rs` embeds them: with
/// source info, comments included, and extension options, such as
/// `google.api.http` and `artefact_class`.
///
/// # Errors
///
/// Returns the reason when the embedded descriptor set does not decode.
pub fn descriptor_pool() -> Result<&'static prost_reflect::DescriptorPool, String> {
    json::pool()
}

/// The leading comment of the message, field, oneof, enum, enum value,
/// service or method named `full_name` in [`descriptor_pool`], with each line
/// trimmed, empty lines dropped and the rest joined by single spaces.
///
/// An enum value is named in its protobuf scope, as a sibling of its enum:
/// `mintswarm.watch.v1.GAP_REASON_STORE_CHANGED`, not
/// `mintswarm.watch.v1.GapReason.GAP_REASON_STORE_CHANGED`.
///
/// Returns `None` when the descriptor set does not decode, no element has
/// that name, the element has no source location, such as a synthetic map
/// entry, or its location has no leading comment.
#[must_use]
pub fn leading_comment(full_name: &str) -> Option<String> {
    let pool = descriptor_pool().ok()?;
    let (file, path) = element_path(pool, full_name)?;
    let location = file
        .file_descriptor_proto()
        .source_code_info
        .as_ref()?
        .location
        .iter()
        .find(|location| location.path == path)?;
    let comment = location
        .leading_comments
        .as_deref()?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!comment.is_empty()).then_some(comment)
}

/// The file and source path of the element of `pool` named `full_name`.
fn element_path(
    pool: &prost_reflect::DescriptorPool,
    full_name: &str,
) -> Option<(prost_reflect::FileDescriptor, Vec<i32>)> {
    for message in pool.all_messages() {
        if message.full_name() == full_name {
            return Some((message.parent_file(), message.path().to_vec()));
        }
        if let Some(field) = message
            .fields()
            .find(|field| field.full_name() == full_name)
        {
            return Some((field.parent_file(), field.path().to_vec()));
        }
        if let Some(oneof) = message
            .oneofs()
            .find(|oneof| oneof.full_name() == full_name)
        {
            return Some((oneof.parent_file(), oneof.path().to_vec()));
        }
    }
    for enumeration in pool.all_enums() {
        if enumeration.full_name() == full_name {
            return Some((enumeration.parent_file(), enumeration.path().to_vec()));
        }
        if let Some(value) = enumeration
            .values()
            .find(|value| value.full_name() == full_name)
        {
            return Some((value.parent_file(), value.path().to_vec()));
        }
    }
    for service in pool.services() {
        if service.full_name() == full_name {
            return Some((service.parent_file(), service.path().to_vec()));
        }
        if let Some(method) = service
            .methods()
            .find(|method| method.full_name() == full_name)
        {
            return Some((method.parent_file(), method.path().to_vec()));
        }
    }
    None
}

pub mod frontmatter;

pub mod link;

pub use link::PlaneLink;

pub mod otlp;

pub mod schema;

pub mod serde_naming;

/// The protocol's conformance scenarios; the fake plane, an in-memory
/// `RunnerService` on loopback that runner-side code is tested against; the
/// fake runner, a scripted client that the plane's stream side is tested
/// against; the scenario driver, which runs the scenarios fake against fake;
/// and the conformance suite, which runs the scenarios' link-level cases
/// against any [`PlaneLink`].
#[cfg(feature = "fakes")]
pub mod fakes {
    pub mod conformance;
    pub mod driver;
    pub mod plane;
    pub mod runner;
    pub mod scenarios;
}

/// Test fixtures exported to other crates' tests, behind the `test-fixtures` feature.
#[cfg(feature = "test-fixtures")]
pub mod test_fixtures {
    /// The golden journal lines `tests/otlp.rs` checks: line *i* is the [`otlp::encode_line`]
    /// output of the first example fact of `FactKind::ALL[i]` in the domain crate's id fixture,
    /// written by the origin `mintswarm-session` `0.1.0`, instance
    /// `00000000-0000-4000-8000-000000000001`, on `host.example`; each line ends in `\n`.
    ///
    /// [`otlp::encode_line`]: crate::otlp::encode_line
    pub const JOURNAL_LINES: &str = include_str!("../tests/fixtures/otlp/journal.jsonl");

    /// The 19 golden journal lines at catalogue version 1, as the codec wrote them before
    /// version 2: kept so that tests prove lines of older versions keep decoding, and never
    /// re-blessed.
    pub const JOURNAL_V1_LINES: &str = include_str!("../tests/fixtures/otlp/journal-v1.jsonl");

    /// The 23 golden journal lines at catalogue version 2, as the codec wrote them before
    /// version 3: kept so that tests prove lines of older versions keep decoding, and never
    /// re-blessed.
    pub const JOURNAL_V2_LINES: &str = include_str!("../tests/fixtures/otlp/journal-v2.jsonl");

    /// Where the glossary schema is committed, relative to the workspace root: the one file
    /// outside [`FRONTMATTER_SCHEMAS`] that a reference relative to that directory may reach, such
    /// as the glossary drift test's reference to its `$defs/Entry`.
    ///
    /// [`FRONTMATTER_SCHEMAS`]: crate::schema::FRONTMATTER_SCHEMAS
    pub const GLOSSARY_SCHEMA_PATH: &str = "api/schemas/glossary/v1/glossary.schema.yaml";

    /// The glossary schema at [`GLOSSARY_SCHEMA_PATH`], in which the glossary drift test, and the
    /// frontmatter tests' answers that flip against it, resolve `$defs/Entry` and `$defs/Line`.
    pub const GLOSSARY_SCHEMA: &str =
        include_str!("../../../api/schemas/glossary/v1/glossary.schema.yaml");

    use mintswarm_domain::artefact::ArtefactKind;
    use mintswarm_domain::test_fixtures::{RulesData, fixture_rules};
    use serde_json::Value;

    use crate::frontmatter::{Frontmatter, FrontmatterError};
    use crate::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
    use crate::opentelemetry::proto::metrics::v1::{
        Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, metric, number_data_point,
    };

    /// A metrics export request of one resource, one scope and one gauge, `mintswarm.test`,
    /// with one data point per time in `points`, in nanoseconds since the Unix epoch, each
    /// valued by its place. Other crates' tests build a `Telemetry` from it without naming an
    /// OTLP type.
    pub fn metrics_export(points: &[u64]) -> ExportMetricsServiceRequest {
        let data_points = points
            .iter()
            .zip(0_i64..)
            .map(|(time, place)| NumberDataPoint {
                time_unix_nano: *time,
                value: Some(number_data_point::Value::AsInt(place)),
                ..NumberDataPoint::default()
            })
            .collect();
        ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                scope_metrics: vec![ScopeMetrics {
                    metrics: vec![Metric {
                        name: "mintswarm.test".to_owned(),
                        data: Some(metric::Data::Gauge(Gauge { data_points })),
                        ..Metric::default()
                    }],
                    ..ScopeMetrics::default()
                }],
                ..ResourceMetrics::default()
            }],
        }
    }

    /// Reads `value` as a `kind` frontmatter whose data keys are the fixture message `message`
    /// with its rules, as [`Frontmatter::from_value`] reads a kind's own data message; an unknown
    /// `message` reads with no rules.
    ///
    /// # Errors
    ///
    /// What [`Frontmatter::from_value`] refuses.
    pub fn read_with_fixture_rules(
        kind: ArtefactKind,
        value: Value,
        message: &str,
    ) -> Result<Frontmatter<RulesData>, FrontmatterError> {
        crate::frontmatter::read_with_rules(kind, value, fixture_rules(message))
    }
}
