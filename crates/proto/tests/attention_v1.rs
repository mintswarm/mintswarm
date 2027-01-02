//! The `AttentionService` contract of `mintswarm.control.v1` (design #926, §8.1 and §10): its two
//! reads bound to `GET` and its writes to `POST` with `body: "*"` at their routes, its enums'
//! unspecified zero values, and a row, an entry with its outcomes, a reply, a draft, a permission
//! answer and an answer by outcome through ProtoJSON, checked against the embedded descriptor set;
//! and the exported tonic client and server.

#![cfg(test)]

use mintswarm_proto::control::v1::{
    AnswerHold, AnswerPermissionRequest, AnswerRequest, AnswerResponse, AttentionCount,
    AttentionEntry, AttentionGroup, AttentionOutcome, AttentionPull, AttentionRow, AttentionView,
    DeadlineEffect, GetItemAttentionResponse, ItemDraft, ListAttentionRequest,
    ListAttentionResponse, NoticeDetail, PullEscalationDetail, PullRef, Reply, ReplyAnswer,
    ReplyEntry, ReplyInvestigate, RespondRequest, ReviewRequestDetail, attention_entry,
    attention_row, attention_service_client, attention_service_server, reply_entry,
};
use mintswarm_proto::job::v1::{InteractionKind, PermissionDecision};
use mintswarm_proto::json;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::UntrustedText;
use prost_reflect::{DescriptorPool, DynamicMessage, MethodDescriptor, ServiceDescriptor, Value};

/// The package's full name.
const PACKAGE: &str = "mintswarm.control.v1";

/// A route: its verb, its path and its body, empty for none.
type Binding = (&'static str, &'static str, &'static str);

/// Each call with its route, then its additional bindings.
const ROUTES: [(&str, &[Binding]); 7] = [
    (
        "ListAttention",
        &[("get", "/v1/projects/{project}/attention", "")],
    ),
    (
        "GetItemAttention",
        &[("get", "/v1/projects/{project}/items/{number}/attention", "")],
    ),
    (
        "Respond",
        &[
            ("post", "/v1/projects/{project}/items/{number}:respond", "*"),
            (
                "post",
                "/v1/projects/{project}/pulls/{owner}/{repo}/{number}:respond",
                "*",
            ),
        ],
    ),
    (
        "SaveDraft",
        &[(
            "post",
            "/v1/projects/{project}/items/{number}/draft:save",
            "*",
        )],
    ),
    (
        "ListDrafts",
        &[("get", "/v1/projects/{project}/drafts", "")],
    ),
    (
        "AnswerPermission",
        &[(
            "post",
            "/v1/projects/{project}/interactions/{interaction}:answerPermission",
            "*",
        )],
    ),
    (
        "Answer",
        &[(
            "post",
            "/v1/projects/{project}/interactions/{interaction}:answer",
            "*",
        )],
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

fn method(name: &str) -> MethodDescriptor {
    service()
        .methods()
        .find(|method| method.name() == name)
        .unwrap_or_else(|| panic!("AttentionService has {name}"))
}

/// The verb, path and body of `rule`, sorted by field name, without its additional bindings.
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
fn attention_service_declares_its_reads_on_get_and_its_writes_on_post() {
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
fn the_enums_read_unspecified_as_zero() {
    for (name, zero) in [
        ("AttentionView", "ATTENTION_VIEW_UNSPECIFIED"),
        ("AttentionGroup", "ATTENTION_GROUP_UNSPECIFIED"),
        ("SetOutcome", "SET_OUTCOME_UNSPECIFIED"),
        ("AnswerSource", "ANSWER_SOURCE_UNSPECIFIED"),
        ("DeadlineEffect", "DEADLINE_EFFECT_UNSPECIFIED"),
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

/// An outcome with its text rules and its hold.
fn outcome(name: &str, takes_text: bool, needs_text: bool, held_reason: &str) -> AttentionOutcome {
    AttentionOutcome {
        name: name.to_owned(),
        takes_text,
        needs_text,
        held_reason: held_reason.to_owned(),
    }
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
        reference: "c1".to_owned(),
        outcomes: vec![outcome("resolve", true, false, "")],
        github_url: "https://github.com/acme/app/pull/7".to_owned(),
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
        outcomes: vec![
            outcome("approve", true, false, ""),
            outcome("request_changes", true, true, ""),
        ],
        github_url: "https://github.com/acme/app/pull/7/files".to_owned(),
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
    assert_eq!(value["entries"][0]["reference"], "c1");
    assert_eq!(value["entries"][0]["outcomes"][0]["takesText"], true);
    assert_eq!(
        value["entries"][0]["githubUrl"],
        "https://github.com/acme/app/pull/7"
    );
    assert_eq!(value["entries"][1]["outcomes"][1]["needsText"], true);
    assert_eq!(
        value["entries"][1]["githubUrl"],
        "https://github.com/acme/app/pull/7/files"
    );
}

#[test]
fn a_notice_row_entry_carries_outcomes_and_a_github_link() {
    let entry = AttentionEntry {
        interaction: "0190f1d2-0000-7000-8000-000000000005".to_owned(),
        kind: InteractionKind::Notice as i32,
        detail: Some(attention_entry::Detail::Notice(NoticeDetail {
            title: text("Runner offline"),
            recipient_logins: vec!["alice".to_owned()],
            ..NoticeDetail::default()
        })),
        outcomes: vec![outcome("acknowledge", false, false, "")],
        github_url: "https://github.com/acme/app/issues/9".to_owned(),
        ..AttentionEntry::default()
    };
    let row = AttentionRow {
        row: entry.interaction.clone(),
        group: AttentionGroup::Notice as i32,
        entries: vec![entry],
        ..AttentionRow::default()
    };
    let (value, read) = round_trip(&row);
    assert_eq!(read, row);
    assert_eq!(value["entries"][0]["outcomes"][0]["name"], "acknowledge");
    assert!(
        value["entries"][0]["outcomes"][0]
            .get("takesText")
            .is_none()
    );
    assert_eq!(
        value["entries"][0]["githubUrl"],
        "https://github.com/acme/app/issues/9"
    );
}

#[test]
fn an_item_entry_carries_its_reference_outcomes_and_github_link() {
    let entry = AttentionEntry {
        interaction: "0190f1d2-0000-7000-8000-000000000006".to_owned(),
        kind: InteractionKind::HumanCall as i32,
        subject_sha256: "cd".repeat(32),
        reference: "c2".to_owned(),
        outcomes: vec![
            outcome("approve", true, false, "OVERRULE_PENDING"),
            outcome("change", true, true, ""),
        ],
        github_url: "https://github.com/acme/tracker/issues/7".to_owned(),
        ..AttentionEntry::default()
    };
    let (value, read) = round_trip(&entry);
    assert_eq!(read, entry);
    assert_eq!(value["reference"], "c2");
    assert_eq!(value["outcomes"][0]["name"], "approve");
    assert_eq!(value["outcomes"][0]["takesText"], true);
    assert_eq!(value["outcomes"][0]["heldReason"], "OVERRULE_PENDING");
    assert_eq!(value["outcomes"][1]["needsText"], true);
    assert!(value["outcomes"][1].get("heldReason").is_none());
    assert_eq!(
        value["githubUrl"],
        "https://github.com/acme/tracker/issues/7"
    );
}

#[test]
fn an_entry_deadline_and_the_plane_time_round_trip_through_proto_json() {
    let at = Timestamp {
        seconds: 1_800_000_000,
        nanos: 0,
    };
    let now = Timestamp {
        seconds: 1_799_990_000,
        nanos: 500_000_000,
    };
    let entry = AttentionEntry {
        interaction: "0190f1d2-0000-7000-8000-000000000007".to_owned(),
        kind: InteractionKind::HumanCall as i32,
        deadline_at: Some(at),
        deadline_effect: DeadlineEffect::PipelineTimeout as i32,
        ..AttentionEntry::default()
    };
    let (value, read) = round_trip(&entry);
    assert_eq!(read, entry);
    assert_eq!(value["deadlineAt"], "2027-01-15T08:00:00Z");
    assert_eq!(value["deadlineEffect"], "DEADLINE_EFFECT_PIPELINE_TIMEOUT");

    let list = ListAttentionResponse {
        plane_time: Some(now),
        ..ListAttentionResponse::default()
    };
    let (value, read) = round_trip(&list);
    assert_eq!(read, list);
    assert_eq!(value["planeTime"], "2027-01-15T05:13:20.500Z");

    let item = GetItemAttentionResponse {
        entries: vec![entry],
        plane_time: Some(now),
        ..GetItemAttentionResponse::default()
    };
    let (value, read) = round_trip(&item);
    assert_eq!(read, item);
    assert_eq!(value["planeTime"], "2027-01-15T05:13:20.500Z");
    assert_eq!(value["entries"][0]["deadlineAt"], "2027-01-15T08:00:00Z");
}

#[test]
fn an_answer_request_round_trips_through_proto_json() {
    let request = AnswerRequest {
        project: "p".to_owned(),
        interaction: "0190f1d2-0000-7000-8000-000000000006".to_owned(),
        outcome: "change".to_owned(),
        text: Some("Split the migration.".to_owned()),
        subject_sha256: "cd".repeat(32),
        session: "0190f1d2-0000-7000-8000-000000000001".to_owned(),
        request_id: "0190f1d2-0000-7000-8000-000000000002".to_owned(),
    };
    let (value, read) = round_trip(&request);
    assert_eq!(read, request);
    assert_eq!(value["interaction"], request.interaction);
    assert_eq!(value["outcome"], "change");
    assert_eq!(value["text"], "Split the migration.");
    assert_eq!(value["subjectSha256"], "cd".repeat(32));
    assert_eq!(value["requestId"], request.request_id);
}

#[test]
fn an_answer_response_tells_an_ended_answer_from_a_held_one() {
    let ended = AnswerResponse {
        interaction: "0190f1d2-0000-7000-8000-000000000006".to_owned(),
        ended: true,
        run: "0190f1d2-0000-7000-8000-000000000009".to_owned(),
        no_stage_ahead: false,
        hold: None,
        action_id: String::new(),
    };
    let (value, read) = round_trip(&ended);
    assert_eq!(read, ended);
    assert_eq!(value["ended"], true);
    assert_eq!(value["run"], ended.run);
    assert!(value.get("hold").is_none());

    let held = AnswerResponse {
        interaction: ended.interaction.clone(),
        ended: false,
        hold: Some(AnswerHold {
            reason: "OVERRULE_PENDING".to_owned(),
            review_url: "https://github.com/acme/app/pull/7#pullrequestreview-1".to_owned(),
        }),
        action_id: "0190f1d2-0000-7000-8000-00000000000a".to_owned(),
        ..AnswerResponse::default()
    };
    let (value, read) = round_trip(&held);
    assert_eq!(read, held);
    assert!(value.get("ended").is_none());
    assert_eq!(value["hold"]["reason"], "OVERRULE_PENDING");
    assert_eq!(
        value["hold"]["reviewUrl"],
        "https://github.com/acme/app/pull/7#pullrequestreview-1"
    );
    assert_eq!(value["actionId"], held.action_id);
}

/// A reply with both kinds of entry, a message and a run.
fn reply() -> Reply {
    Reply {
        entries: vec![
            ReplyEntry {
                set: 1,
                kind: Some(reply_entry::Kind::Answer(ReplyAnswer {
                    question: "q1".to_owned(),
                    labels: vec!["Option a".to_owned()],
                    text: Some("Because.".to_owned()),
                })),
            },
            ReplyEntry {
                set: 2,
                kind: Some(reply_entry::Kind::Investigate(ReplyInvestigate {
                    text: None,
                })),
            },
        ],
        message: Some("Soon.".to_owned()),
        run: "0190f1d2-0000-7000-8000-000000000009".to_owned(),
    }
}

#[test]
fn a_respond_request_round_trips_through_proto_json() {
    let request = RespondRequest {
        project: "p".to_owned(),
        number: 7,
        owner: String::new(),
        repo: String::new(),
        session: "0190f1d2-0000-7000-8000-000000000001".to_owned(),
        request_id: "0190f1d2-0000-7000-8000-000000000002".to_owned(),
        reply: Some(reply()),
    };
    let (value, read) = round_trip(&request);
    assert_eq!(read, request);
    assert_eq!(value["requestId"], request.request_id);
    assert_eq!(
        value["reply"]["entries"][0]["answer"]["labels"][0],
        "Option a"
    );
    assert!(value["reply"]["entries"][1]["investigate"].is_object());
    assert_eq!(value["reply"]["message"], "Soon.");
}

#[test]
fn an_item_draft_round_trips_through_proto_json() {
    let draft = ItemDraft {
        number: 7,
        reply: Some(reply()),
        etag: "0190f1d2-0000-7000-8000-000000000003".to_owned(),
        update_time: Some(Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
    };
    let (value, read) = round_trip(&draft);
    assert_eq!(read, draft);
    assert_eq!(value["etag"], draft.etag);
    assert_eq!(value["updateTime"], "2027-01-15T08:00:00Z");
}

#[test]
fn an_answer_permission_request_round_trips_through_proto_json() {
    let request = AnswerPermissionRequest {
        project: "p".to_owned(),
        interaction: "0190f1d2-0000-7000-8000-000000000004".to_owned(),
        subject_sha256: "ab".repeat(32),
        session: "0190f1d2-0000-7000-8000-000000000001".to_owned(),
        request_id: "0190f1d2-0000-7000-8000-000000000002".to_owned(),
        decision: PermissionDecision::AllowSimilar as i32,
        message: None,
        prefix: vec!["cargo".to_owned(), "test".to_owned()],
    };
    let (value, read) = round_trip(&request);
    assert_eq!(read, request);
    assert_eq!(value["decision"], "PERMISSION_DECISION_ALLOW_SIMILAR");
    assert_eq!(value["subjectSha256"], "ab".repeat(32));
    assert_eq!(value["prefix"][1], "test");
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

    async fn respond(
        &self,
        _: tonic::Request<RespondRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::control::v1::RespondResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn save_draft(
        &self,
        _: tonic::Request<mintswarm_proto::control::v1::SaveDraftRequest>,
    ) -> Result<tonic::Response<ItemDraft>, tonic::Status> {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn list_drafts(
        &self,
        _: tonic::Request<mintswarm_proto::control::v1::ListDraftsRequest>,
    ) -> Result<tonic::Response<mintswarm_proto::control::v1::ListDraftsResponse>, tonic::Status>
    {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn answer_permission(
        &self,
        _: tonic::Request<AnswerPermissionRequest>,
    ) -> Result<
        tonic::Response<mintswarm_proto::control::v1::AnswerPermissionResponse>,
        tonic::Status,
    > {
        Err(tonic::Status::unimplemented("unused"))
    }

    async fn answer(
        &self,
        _: tonic::Request<AnswerRequest>,
    ) -> Result<tonic::Response<AnswerResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("unused"))
    }
}
