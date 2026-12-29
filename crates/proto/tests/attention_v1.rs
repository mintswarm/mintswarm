//! The `AttentionService` contract of `mintswarm.control.v1` (design #926, §10): its two reads
//! bound to `GET` at their routes, its enums' unspecified zero values, and a row and an entry
//! through ProtoJSON, checked against the embedded descriptor set; and the exported tonic client
//! and server.

#![cfg(test)]

use mintswarm_proto::control::v1::{
    AttentionCount, AttentionEntry, AttentionGroup, AttentionPull, AttentionRow, AttentionView,
    ListAttentionRequest, PullEscalationDetail, PullRef, ReviewRequestDetail, attention_entry,
    attention_row, attention_service_client, attention_service_server,
};
use mintswarm_proto::job::v1::InteractionKind;
use mintswarm_proto::json;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::UntrustedText;
use prost_reflect::{DescriptorPool, ServiceDescriptor, Value};

/// The package's full name.
const PACKAGE: &str = "mintswarm.control.v1";

/// Each read with the `get` path of its route.
const ROUTES: [(&str, &str); 2] = [
    ("ListAttention", "/v1/projects/{project}/attention"),
    (
        "GetItemAttention",
        "/v1/projects/{project}/items/{number}/attention",
    ),
];

fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

fn service() -> ServiceDescriptor {
    pool()
        .get_service_by_name(&format!("{PACKAGE}.AttentionService"))
        .expect("attention.proto defines AttentionService")
}

#[test]
fn attention_service_declares_its_two_reads_on_get() {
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
            .unwrap_or_else(|| panic!("AttentionService has {name}"));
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

#[test]
fn the_enums_read_unspecified_as_zero() {
    for (name, zero) in [
        ("AttentionView", "ATTENTION_VIEW_UNSPECIFIED"),
        ("AttentionGroup", "ATTENTION_GROUP_UNSPECIFIED"),
    ] {
        let enumeration = pool()
            .get_enum_by_name(&format!("{PACKAGE}.{name}"))
            .unwrap_or_else(|| panic!("{PACKAGE} defines {name}"));
        let value = enumeration.get_value(0).expect("a zero value");
        assert_eq!(value.name(), zero);
    }
    assert_eq!(
        ListAttentionRequest::default().view(),
        AttentionView::Unspecified
    );
}

fn text(text: &str) -> Option<UntrustedText> {
    Some(UntrustedText {
        text: text.to_owned(),
        truncated: false,
        original_length: u32::try_from(text.len()).expect("short"),
    })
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
fn a_pull_row_round_trips_through_proto_json() {
    let entry = AttentionEntry {
        interaction: "0190f1d2-0000-7000-8000-000000000001".to_owned(),
        kind: InteractionKind::Escalation as i32,
        job: "42".to_owned(),
        opened_at: Some(Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
        assigned_logins: vec!["alice".to_owned()],
        subject_sha256: "ab".repeat(32),
        subject: text(r#"{"pull":{"number":7,"repository":"acme/app"},"reason":"stuck"}"#),
        detail: Some(attention_entry::Detail::PullEscalation(
            PullEscalationDetail {
                reason: text("stuck"),
                assignee: "alice".to_owned(),
                head_sha: "aaa".to_owned(),
            },
        )),
        ..AttentionEntry::default()
    };
    let review = AttentionEntry {
        kind: InteractionKind::ReviewRequest as i32,
        detail: Some(attention_entry::Detail::ReviewRequest(
            ReviewRequestDetail {
                reviewer: "acme/core".to_owned(),
                team: true,
            },
        )),
        ..AttentionEntry::default()
    };
    let row = AttentionRow {
        row: "acme/app#7".to_owned(),
        group: AttentionGroup::Blocking as i32,
        oldest: Some(Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
        subject: Some(attention_row::Subject::Pull(AttentionPull {
            pull: Some(PullRef {
                repository: "acme/app".to_owned(),
                number: 7,
                phase: 0,
            }),
            head_sha: "bbb".to_owned(),
        })),
        counts: vec![AttentionCount {
            kind: InteractionKind::ReviewRequest as i32,
            count: 1,
        }],
        entries: vec![entry, review],
    };
    let (value, read) = round_trip(&row);
    assert_eq!(read, row);
    assert_eq!(value["group"], "ATTENTION_GROUP_BLOCKING");
    assert_eq!(value["pull"]["headSha"], "bbb");
    assert_eq!(value["entries"][0]["subjectSha256"], "ab".repeat(32));
    assert_eq!(value["entries"][0]["pullEscalation"]["headSha"], "aaa");
    assert_eq!(value["entries"][1]["reviewRequest"]["team"], true);
}

/// The generated client and server are exported.
#[test]
fn the_client_and_server_are_exported() {
    fn exported<T>() {}
    exported::<attention_service_client::AttentionServiceClient<tonic::transport::Channel>>();
    assert_eq!(
        <attention_service_server::AttentionServiceServer<Unused> as tonic::server::NamedService>::NAME,
        "mintswarm.control.v1.AttentionService"
    );
}

/// A server that is never called, for the server's name.
struct Unused;

#[tonic::async_trait]
impl attention_service_server::AttentionService for Unused {
    async fn list_attention(
        &self,
        _: tonic::Request<ListAttentionRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::control::v1::ListAttentionResponse>, tonic::Status>
    {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn get_item_attention(
        &self,
        _: tonic::Request<mintswarm_proto::control::v1::GetItemAttentionRequest>,
    ) -> Result<
        tonic::Response<mintswarm_proto::control::v1::GetItemAttentionResponse>,
        tonic::Status,
    > {
        Err(tonic::Status::unimplemented("unused"))
    }
}
