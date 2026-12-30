//! The `mintswarm.watch.v1` code: its messages carry the design's fields,
//! including the invalidation bodies, the merge refusal body, the plane item,
//! pull, directive-pending and job bodies and the action reference, the body's
//! field numbers, the tonic
//! client and server are exported, a `WatchEvent` round-trips through prost
//! with a known or an unknown body, the protos' comments state the cursor and
//! id rules, the issue dependency's shape and the auth codes' meaning, no
//! proto of the package imports an `auth.v1` file, and `Subscribe` alone
//! binds an HTTP route, its GET.
//!
//! The protos are read from the embedded descriptor set, through
//! `mintswarm_proto::descriptor_pool` and `mintswarm_proto::leading_comment`.

#![cfg(test)]

use std::collections::HashMap;

use mintswarm_proto::prost_types::{DescriptorProto, EnumDescriptorProto};
use mintswarm_proto::watch::v1::{
    ActionRef, Actor, ActorClass, ActorType, AttributeMatch, DirectivePending, Forwarding,
    GapReason, GetServerInfoRequest, GetServerInfoResponse, GetWatchEventRequest,
    GetWatchEventResponse, GitHubWebhook, IssueDependency, ItemChanged, ItemKind, ItemRef,
    LinkChanged, ListWatchEventsRequest, ListWatchEventsResponse, Mark, MarkKind, MergeRefused,
    Party, PartyMatch, PlaneItemChanged, PlaneJobChanged, PlanePullChanged, Retention, RoleChanged,
    StartAt, Subject, SubscribeRequest, SubscribeResponse, UntrustedText, Verdict, WatchEvent,
    WatchFilter, subscribe_request, watch_event, watch_service_client, watch_service_server,
};
use prost::Message;
use prost_reflect::{
    DescriptorPool, DynamicMessage, FileDescriptor, Kind, MapKey, MessageDescriptor, Value,
};

/// The package.
const PACKAGE: &str = "mintswarm.watch.v1";

/// The package's files, by their names in the descriptor set.
const WATCH_PROTO: &str = "mintswarm/watch/v1/watch.proto";
const GITHUB_PROTO: &str = "mintswarm/watch/v1/github.proto";
const COMMON_PROTO: &str = "mintswarm/watch/v1/common.proto";

fn untrusted(text: &str) -> UntrustedText {
    UntrustedText {
        text: text.to_owned(),
        truncated: false,
        original_length: u32::try_from(text.len()).expect("short text"),
    }
}

fn timestamp(seconds: i64) -> mintswarm_proto::prost_types::Timestamp {
    mintswarm_proto::prost_types::Timestamp { seconds, nanos: 0 }
}

/// An event with every envelope field set and no body.
fn envelope() -> WatchEvent {
    WatchEvent {
        cursor: "0193a1b2-0000-7000-8000-000000000001.0193a1b2-0000-7000-8000-000000000002"
            .to_owned(),
        id: "0193a1b2-0000-7000-8000-000000000002".to_owned(),
        at: Some(timestamp(1_800_000_000)),
        kind: "github.webhook".to_owned(),
        subject: Some(Subject {
            repository: "mintswarm/mintswarm".to_owned(),
            item_kind: ItemKind::PullRequest.into(),
            number: 484,
            url: "https://github.com/mintswarm/mintswarm/pull/484".to_owned(),
            job_id: String::new(),
            title: Some(untrusted("feat(api): mintswarm.watch.v1")),
        }),
        actor: Some(Actor {
            login: "maintainer".to_owned(),
            id: "42".to_owned(),
            r#type: ActorType::User.into(),
            class: ActorClass::Maintainer.into(),
        }),
        parties: vec![Party {
            login: "maintainer".to_owned(),
            role: "author".to_owned(),
        }],
        attributes: HashMap::from([
            ("event".to_owned(), "issue_comment".to_owned()),
            ("action".to_owned(), "created".to_owned()),
        ]),
        summary: "issue_comment created on mintswarm/mintswarm#484 by maintainer".to_owned(),
        forwarding: Some(Forwarding {
            verdict: Verdict::Pass.into(),
            rule: "maintainer".to_owned(),
            opt_in: String::new(),
        }),
        action: Some(ActionRef {
            action_id: "0193a1b2-0000-7000-8000-000000000003".to_owned(),
        }),
        body: None,
    }
}

fn github_webhook() -> GitHubWebhook {
    GitHubWebhook {
        delivery: "72d3162e-cc78-11e3-81ab-4c9367dc0958".to_owned(),
        event: "issue_comment".to_owned(),
        action: "created".to_owned(),
        body: Some(untrusted("Looks good.")),
        detail: HashMap::from([("label".to_owned(), untrusted("mintswarm"))]),
        payload: b"{\"action\":\"created\"}".to_vec(),
        dependency: Some(IssueDependency {
            blocked: Some(ItemRef {
                repository: "mintswarm/mintswarm".to_owned(),
                number: 520,
            }),
            blocking: Some(ItemRef {
                repository: "mintswarm/other".to_owned(),
                number: 490,
            }),
        }),
        body_author: envelope().actor,
    }
}

/// Names the generated tonic client, server and service trait from outside
/// the crate, so they are proven exported.
#[test]
fn client_and_server_are_exported() {
    let _ =
        std::mem::size_of::<watch_service_client::WatchServiceClient<tonic::transport::Channel>>();
    let server = watch_service_server::WatchServiceServer::new(Unimplemented);
    let _ = server.max_decoding_message_size(2 * 1024 * 1024);
}

/// Calls the `Subscribe` stub with a single request and binds its answer to a
/// response stream, so the generated client is proven server-streaming. Never
/// run: it only has to compile.
#[expect(
    dead_code,
    reason = "compile-only proof that the Subscribe client stub is server-streaming"
)]
async fn subscribe_is_server_streaming(
    client: &mut watch_service_client::WatchServiceClient<tonic::transport::Channel>,
) {
    let _: Result<tonic::Response<tonic::Streaming<SubscribeResponse>>, tonic::Status> =
        client.subscribe(SubscribeRequest::default()).await;
}

/// A server that answers nothing. It implements exactly the four RPCs, so a
/// missing or extra RPC fails to compile, and `subscribe` takes a single
/// request, not a stream.
struct Unimplemented;

#[tonic::async_trait]
impl watch_service_server::WatchService for Unimplemented {
    async fn get_server_info(
        &self,
        _: tonic::Request<GetServerInfoRequest>,
    ) -> Result<tonic::Response<GetServerInfoResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("get_server_info"))
    }

    type SubscribeStream = tonic::codegen::BoxStream<SubscribeResponse>;

    async fn subscribe(
        &self,
        _: tonic::Request<SubscribeRequest>,
    ) -> Result<tonic::Response<Self::SubscribeStream>, tonic::Status> {
        Err(tonic::Status::unimplemented("subscribe"))
    }

    async fn list_watch_events(
        &self,
        _: tonic::Request<ListWatchEventsRequest>,
    ) -> Result<tonic::Response<ListWatchEventsResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("list_watch_events"))
    }

    async fn get_watch_event(
        &self,
        _: tonic::Request<GetWatchEventRequest>,
    ) -> Result<tonic::Response<GetWatchEventResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("get_watch_event"))
    }
}

#[test]
fn watch_event_with_a_github_body_round_trips() {
    let event = WatchEvent {
        body: Some(watch_event::Body::GithubWebhook(github_webhook())),
        ..envelope()
    };
    let bytes = event.encode_to_vec();
    // Field 20, length-delimited: the varint of (20 << 3) | 2 = 162.
    assert!(
        bytes.windows(2).any(|pair| pair == [0xA2, 0x01]),
        "the body is encoded as field 20"
    );
    let back = WatchEvent::decode(bytes.as_slice()).expect("decodes");
    assert_eq!(back, event);
    let Some(watch_event::Body::GithubWebhook(webhook)) = back.body else {
        panic!("the body is a GitHub webhook");
    };
    let author = webhook.body_author.expect("the text's account survives");
    assert_eq!(author.class(), ActorClass::Maintainer);
    let dependency = webhook.dependency.expect("the dependency survives");
    assert_eq!(dependency.blocked.expect("blocked").number, 520);
    assert_eq!(
        dependency.blocking.expect("blocking").repository,
        "mintswarm/other"
    );
}

#[test]
fn body_has_the_nine_cases() {
    let bodies = [
        watch_event::Body::GithubWebhook(github_webhook()),
        watch_event::Body::LinkChanged(LinkChanged {
            identity_id: "identity".to_owned(),
        }),
        watch_event::Body::RoleChanged(RoleChanged {}),
        watch_event::Body::ItemChanged(ItemChanged {}),
        watch_event::Body::MergeRefused(merge_refused()),
        watch_event::Body::PlaneItemChanged(PlaneItemChanged {}),
        watch_event::Body::PlanePullChanged(plane_pull_changed()),
        watch_event::Body::DirectivePending(DirectivePending {}),
        watch_event::Body::PlaneJobChanged(plane_job_changed(None)),
    ];
    let names: Vec<&str> = bodies
        .iter()
        .map(|body| match body {
            watch_event::Body::GithubWebhook(_) => "github_webhook",
            watch_event::Body::LinkChanged(_) => "link_changed",
            watch_event::Body::RoleChanged(_) => "role_changed",
            watch_event::Body::ItemChanged(_) => "item_changed",
            watch_event::Body::MergeRefused(_) => "merge_refused",
            watch_event::Body::PlaneItemChanged(_) => "plane_item_changed",
            watch_event::Body::PlanePullChanged(_) => "plane_pull_changed",
            watch_event::Body::DirectivePending(_) => "directive_pending",
            watch_event::Body::PlaneJobChanged(_) => "plane_job_changed",
        })
        .collect();
    assert_eq!(
        names,
        [
            "github_webhook",
            "link_changed",
            "role_changed",
            "item_changed",
            "merge_refused",
            "plane_item_changed",
            "plane_pull_changed",
            "directive_pending",
            "plane_job_changed"
        ]
    );
}

/// The bodies the work branch held before `PlaneJobChanged`, each with its
/// field number: none of them is renumbered.
const EARLIER_BODIES: [(&str, u32); 8] = [
    ("github_webhook", 20),
    ("link_changed", 21),
    ("role_changed", 22),
    ("item_changed", 23),
    ("merge_refused", 24),
    ("plane_item_changed", 25),
    ("plane_pull_changed", 26),
    ("directive_pending", 27),
];

fn plane_job_changed(log_kind: Option<&str>) -> PlaneJobChanged {
    PlaneJobChanged {
        job_id: "42".to_owned(),
        item_seq: "0193a1b2-0000-7000-8000-000000000004".to_owned(),
        log_kind: log_kind.map(str::to_owned),
    }
}

#[test]
fn plane_job_changed_takes_a_new_number_and_no_body_is_renumbered() {
    let event = message("mintswarm.watch.v1.WatchEvent");
    let body = event
        .oneofs()
        .find(|oneof| oneof.name() == "body")
        .expect("WatchEvent has the body oneof");
    let numbers: HashMap<String, u32> = body
        .fields()
        .map(|field| (field.name().to_owned(), field.number()))
        .collect();
    for (name, number) in EARLIER_BODIES {
        assert_eq!(numbers.get(name), Some(&number), "{name}");
    }
    let job = *numbers
        .get("plane_job_changed")
        .expect("the body holds plane_job_changed");
    assert!(
        EARLIER_BODIES.iter().all(|(_, number)| job > *number),
        "plane_job_changed = {job} is above every earlier body"
    );
    assert_eq!(numbers.len(), EARLIER_BODIES.len() + 1);
    assert_says(
        &field_comment("mintswarm.watch.v1.WatchEvent.plane_job_changed", job),
        "`plane.job_changed`",
    );
}

#[test]
fn directive_pending_carries_nothing_and_is_documented() {
    let DirectivePending {} = DirectivePending::default();
    assert_eq!(
        message("mintswarm.watch.v1.DirectivePending")
            .fields()
            .len(),
        0,
        "DirectivePending carries nothing"
    );
    assert_says(
        &field_comment("mintswarm.watch.v1.WatchEvent.directive_pending", 27),
        "`plane.directive_pending`",
    );
    let comment = comment("mintswarm.watch.v1.DirectivePending");
    for phrase in [
        "`subject.job_id`",
        "`subject.number`",
        "`ObserveService.ListDirectives`",
    ] {
        assert_says(&comment, phrase);
    }
}

#[test]
fn directive_pending_round_trips() {
    let event = WatchEvent {
        kind: "plane.directive_pending".to_owned(),
        body: Some(watch_event::Body::DirectivePending(DirectivePending {})),
        ..envelope()
    };
    let back = WatchEvent::decode(event.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, event);
}

#[test]
fn plane_job_changed_has_its_three_fields_documented() {
    let PlaneJobChanged {
        job_id,
        item_seq,
        log_kind,
    } = PlaneJobChanged::default();
    let _: (String, String, Option<String>) = (job_id, item_seq, log_kind);
    let fields: Vec<(String, u32)> = message("mintswarm.watch.v1.PlaneJobChanged")
        .fields()
        .map(|field| (field.name().to_owned(), field.number()))
        .collect();
    assert_eq!(
        fields,
        [
            ("job_id".to_owned(), 1),
            ("item_seq".to_owned(), 2),
            ("log_kind".to_owned(), 3)
        ]
    );
    let body = comment("mintswarm.watch.v1.PlaneJobChanged");
    for phrase in [
        "`subject.job_id`",
        "`ObserveService.ListJobs`",
        "`ObserveService.ListStageRuns`",
    ] {
        assert_says(&body, phrase);
    }
    let log_kind = field_comment("mintswarm.watch.v1.PlaneJobChanged.log_kind", 3);
    for phrase in ["`^[a-z0-9_.]{1,64}$`", "unset when it fails the check"] {
        assert_says(&log_kind, phrase);
    }
    assert_says(
        &field_comment("mintswarm.watch.v1.WatchEvent.summary", 9),
        "`subject.job_id`",
    );
}

#[test]
fn plane_job_changed_round_trips_with_and_without_a_log_kind() {
    for log_kind in [Some("priority_changed"), None] {
        let event = WatchEvent {
            kind: "plane.job_changed".to_owned(),
            body: Some(watch_event::Body::PlaneJobChanged(plane_job_changed(
                log_kind,
            ))),
            ..envelope()
        };
        let back = WatchEvent::decode(event.encode_to_vec().as_slice()).expect("decodes");
        assert_eq!(back, event);
        let Some(watch_event::Body::PlaneJobChanged(body)) = back.body else {
            panic!("the body is a job change");
        };
        assert_eq!(body.log_kind.as_deref(), log_kind);
    }
}

#[test]
fn invalidation_bodies_have_exactly_the_design_fields() {
    let LinkChanged { identity_id } = LinkChanged::default();
    let _: String = identity_id;
    let RoleChanged {} = RoleChanged::default();
    let ItemChanged {} = ItemChanged::default();
    let PlaneItemChanged {} = PlaneItemChanged::default();
    let PlanePullChanged { item } = PlanePullChanged::default();
    let _: Option<ItemRef> = item;
    assert_eq!(
        message("mintswarm.watch.v1.LinkChanged").fields().len(),
        1,
        "LinkChanged has exactly one field"
    );
    let pull = message("mintswarm.watch.v1.PlanePullChanged");
    let fields: Vec<(String, u32)> = pull
        .fields()
        .map(|field| (field.name().to_owned(), field.number()))
        .collect();
    assert_eq!(
        fields,
        [("item".to_owned(), 1)],
        "PlanePullChanged has exactly the field item = 1"
    );
}

#[test]
fn invalidation_kinds_are_documented() {
    for (field, number, kind) in [
        ("link_changed", 21, "`availability.link_changed`"),
        ("role_changed", 22, "`availability.role_changed`"),
        ("item_changed", 23, "`availability.item_changed`"),
        ("plane_item_changed", 25, "`plane.item_changed`"),
        ("plane_pull_changed", 26, "`plane.pull_changed`"),
    ] {
        assert_says(
            &field_comment(&format!("mintswarm.watch.v1.WatchEvent.{field}"), number),
            kind,
        );
    }
    let link = comment("mintswarm.watch.v1.LinkChanged");
    assert_says(&link, "`Subscribe`");
    assert_says(&link, "`ListWatchEvents`");
    assert_says(&link, "`GetWatchEvent`");
    assert_says(
        &comment("mintswarm.watch.v1.RoleChanged"),
        "`subject.repository`",
    );
    let item = comment("mintswarm.watch.v1.ItemChanged");
    for field in [
        "`subject.repository`",
        "`subject.item_kind`",
        "`subject.number`",
    ] {
        assert_says(&item, field);
    }
    let plane_item = comment("mintswarm.watch.v1.PlaneItemChanged");
    for phrase in [
        "`subject.repository`",
        "`subject.item_kind`",
        "`subject.number`",
        "`ObserveService`",
    ] {
        assert_says(&plane_item, phrase);
    }
    let plane_pull = comment("mintswarm.watch.v1.PlanePullChanged");
    for phrase in [
        "`subject.repository`",
        "`subject.number`",
        "`subject.item_kind`",
        "`ITEM_KIND_PULL_REQUEST`",
        "`ObserveService`",
    ] {
        assert_says(&plane_pull, phrase);
    }
    assert_says(
        &field_comment("mintswarm.watch.v1.PlanePullChanged.item", 1),
        "unset",
    );
}

fn plane_pull_changed() -> PlanePullChanged {
    PlanePullChanged {
        item: Some(ItemRef {
            repository: "mintswarm/mintswarm".to_owned(),
            number: 1817,
        }),
    }
}

#[test]
fn plane_pull_changed_round_trips() {
    let event = WatchEvent {
        kind: "plane.pull_changed".to_owned(),
        body: Some(watch_event::Body::PlanePullChanged(plane_pull_changed())),
        ..envelope()
    };
    let back = WatchEvent::decode(event.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, event);
    let Some(watch_event::Body::PlanePullChanged(PlanePullChanged { item })) = back.body else {
        panic!("the body is a plane pull change");
    };
    assert_eq!(item.expect("the linked item survives").number, 1817);
}

fn merge_refused() -> MergeRefused {
    MergeRefused {
        head_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        reasons: vec!["NotMergeable".to_owned(), "HeadNotApproved".to_owned()],
        issue: 1815,
        head_branch: Some(untrusted("mintswarm/1815-refusal-event")),
        comment_id: 7_703_570_331,
    }
}

#[test]
fn merge_refused_has_exactly_its_fields() {
    let MergeRefused {
        head_sha,
        reasons,
        issue,
        head_branch,
        comment_id,
    } = merge_refused();
    let _: String = head_sha;
    let _: Vec<String> = reasons;
    let _: u64 = issue;
    let _: Option<UntrustedText> = head_branch;
    let _: u64 = comment_id;
    assert_eq!(
        message("mintswarm.watch.v1.MergeRefused").fields().len(),
        5,
        "MergeRefused has exactly five fields"
    );
}

#[test]
fn merge_refused_round_trips_and_is_documented() {
    let event = WatchEvent {
        kind: "plane.merge_refused".to_owned(),
        body: Some(watch_event::Body::MergeRefused(merge_refused())),
        ..envelope()
    };
    let back = WatchEvent::decode(event.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, event);
    assert_says(
        &field_comment("mintswarm.watch.v1.WatchEvent.merge_refused", 24),
        "`plane.merge_refused`",
    );
    let body = comment("mintswarm.watch.v1.MergeRefused");
    for phrase in ["`ACTOR_TYPE_PLANE`", "`ACTOR_CLASS_PLANE`", "subject"] {
        assert_says(&body, phrase);
    }
    assert_says(
        &field_comment("mintswarm.watch.v1.MergeRefused.head_branch", 4),
        "untrusted",
    );
    assert_says(
        &field_comment("mintswarm.watch.v1.Subject.job_id", 5),
        "`plane.merge_refused`",
    );
}

#[test]
fn action_reference_round_trips() {
    let event = WatchEvent {
        kind: "availability.item_changed".to_owned(),
        body: Some(watch_event::Body::ItemChanged(ItemChanged {})),
        ..envelope()
    };
    let back = WatchEvent::decode(event.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back, event);
    assert_eq!(
        back.action
            .expect("the action reference survives")
            .action_id,
        "0193a1b2-0000-7000-8000-000000000003"
    );
    let unset = WatchEvent {
        action: None,
        ..event
    };
    let back = WatchEvent::decode(unset.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(back.action, None);
    assert_eq!(back, unset);
}

#[test]
fn auth_codes_are_documented() {
    let service = comment("mintswarm.watch.v1.WatchService");
    assert_says(&service, "`UNAUTHENTICATED`");
    assert_says(&service, "expired, revoked or no longer admitted");
    assert_says(&service, "`PERMISSION_DENIED`");
    assert_says(&service, "lacks the right");
    assert!(
        !service.contains("reserved"),
        "the service comment still reserves codes: {service}"
    );
    for rpc in [
        "GetServerInfo",
        "Subscribe",
        "ListWatchEvents",
        "GetWatchEvent",
    ] {
        let rpc = comment(&format!("mintswarm.watch.v1.WatchService.{rpc}"));
        assert_says(&rpc, "`UNAUTHENTICATED`");
        assert_says(&rpc, "`PERMISSION_DENIED`");
    }
    assert_says(
        &comment("mintswarm.watch.v1.WatchService.Subscribe"),
        "Link changes never end a stream",
    );
}

#[test]
fn no_auth_import() {
    for name in [WATCH_PROTO, GITHUB_PROTO, COMMON_PROTO] {
        assert!(
            !imports(name)
                .iter()
                .any(|import| import.starts_with("mintswarm/auth/")),
            "{name} imports an auth.v1 file"
        );
    }
}

#[test]
fn github_webhook_has_exactly_the_design_fields() {
    let GitHubWebhook {
        delivery,
        event,
        action,
        body,
        detail,
        payload,
        dependency,
        body_author,
    } = github_webhook();
    let _: String = delivery;
    let _: String = event;
    let _: String = action;
    let _: Option<UntrustedText> = body;
    let _: HashMap<String, UntrustedText> = detail;
    let _: Vec<u8> = payload;
    let _: Option<IssueDependency> = dependency;
    let _: Option<Actor> = body_author;
}

#[test]
fn get_watch_event_is_documented() {
    let GetWatchEventRequest { id } = GetWatchEventRequest::default();
    let _: String = id;
    let GetWatchEventResponse { event } = GetWatchEventResponse::default();
    let _: Option<WatchEvent> = event;
    let rpc = comment("mintswarm.watch.v1.WatchService.GetWatchEvent");
    for phrase in [
        "`INVALID_ARGUMENT`",
        "`NOT_FOUND`",
        "`availability.link_changed`",
        "never reveals a hidden event",
    ] {
        assert_says(&rpc, phrase);
    }
}

#[test]
fn whose_words_a_body_is_is_documented() {
    let author = field_comment("mintswarm.watch.v1.GitHubWebhook.body_author", 8);
    for phrase in [
        "an issue transferred from another repository",
        "does not prove who wrote the present wording",
        "`created`, `submitted` or `opened`",
        "`actor` and `body_author` are `ACTOR_CLASS_MAINTAINER`",
        "unattributed",
    ] {
        assert_says(&author, phrase);
    }
}

#[test]
fn issue_dependency_has_only_the_two_sides() {
    let IssueDependency { blocked, blocking } = IssueDependency::default();
    let _: Option<ItemRef> = blocked;
    let _: Option<ItemRef> = blocking;
}

#[test]
fn no_blocker_counts_in_the_package() {
    for token in package_tokens() {
        assert!(
            !matches!(
                token.as_str(),
                "total_blocked_by" | "total_blocking" | "issue_dependencies_summary"
            ),
            "a proto of the package mentions `{token}`"
        );
    }
    assert_eq!(
        message("mintswarm.watch.v1.IssueDependency").fields().len(),
        2,
        "IssueDependency has exactly two fields"
    );
}

#[test]
fn issue_dependency_is_documented() {
    let field = field_comment("mintswarm.watch.v1.GitHubWebhook.dependency", 7);
    for phrase in [
        "`issue_dependencies`",
        "`blocked_by_added`",
        "`blocked_by_removed`",
        "`blocking_added`",
        "`blocking_removed`",
    ] {
        assert_says(&field, phrase);
    }
    for (side, number) in [("blocked", 1), ("blocking", 2)] {
        assert_says(
            &field_comment(
                &format!("mintswarm.watch.v1.IssueDependency.{side}"),
                number,
            ),
            "unset when the payload omits it",
        );
    }
}

#[test]
fn github_webhook_facts_are_documented() {
    let message = comment("mintswarm.watch.v1.GitHubWebhook");
    for phrase in [
        "`conclusion`",
        "`head_sha`",
        "`pull_requests`",
        "`review_state`",
        "`app`",
        "`check_name`",
        "`action_identifier`",
        "`comment_url`",
        "`echo`",
        "`unmatched`",
        "sign-in App",
        "echo linking",
        "These nine",
        "validated",
        "safe to show",
        "at most 64",
    ] {
        assert_says(&message, phrase);
    }
    let detail = field_comment("mintswarm.watch.v1.GitHubWebhook.detail", 5);
    for phrase in ["`head_branch`", "`ref`", "`external_id`", "untrusted"] {
        assert_says(&detail, phrase);
    }
}

#[test]
fn filter_and_server_info_carry_the_design_fields() {
    let filter = WatchFilter {
        kinds: vec!["github.*".to_owned()],
        repositories: vec!["mintswarm/mintswarm".to_owned()],
        items: vec![ItemRef {
            repository: "mintswarm/mintswarm".to_owned(),
            number: 484,
        }],
        actors: vec!["maintainer".to_owned()],
        actor_classes: vec![ActorClass::Maintainer.into()],
        parties: vec![PartyMatch {
            login: "maintainer".to_owned(),
            roles: vec!["requested_reviewer".to_owned()],
        }],
        attributes: vec![AttributeMatch {
            key: "event".to_owned(),
            values: vec!["issue_comment".to_owned()],
        }],
        include_opt_in: vec!["bots".to_owned()],
        include_dropped: false,
    };
    let subscribe = SubscribeRequest {
        filter: Some(filter.clone()),
        start: Some(subscribe_request::Start::StartAt(StartAt::Oldest.into())),
        heartbeat_seconds: 30,
        include_payload: false,
    };
    let resumed = SubscribeRequest {
        start: Some(subscribe_request::Start::After(envelope().cursor)),
        ..subscribe.clone()
    };
    assert_ne!(subscribe, resumed);

    let gap = Mark {
        kind: MarkKind::Gap.into(),
        cursor: String::new(),
        gap_reason: GapReason::CursorExpired.into(),
        pruned_before: Some(timestamp(1_799_000_000)),
    };
    let page = ListWatchEventsResponse {
        events: vec![envelope()],
        next_cursor: envelope().cursor,
        head_cursor: envelope().cursor,
        gap: Some(gap),
    };
    let request = ListWatchEventsRequest {
        filter: Some(filter),
        after: String::new(),
        limit: 500,
        include_payload: false,
    };
    assert_eq!(page.events.len(), 1);
    assert_eq!(request.limit, 500);

    let info = GetServerInfoResponse {
        store_epoch: "0193a1b2-0000-7000-8000-000000000001".to_owned(),
        kinds: vec!["github.webhook".to_owned()],
        retention: Some(Retention {
            max_age: Some(mintswarm_proto::prost_types::Duration {
                seconds: 7 * 24 * 60 * 60,
                nanos: 0,
            }),
            max_events: 10_000,
            oldest_cursor: String::new(),
        }),
        protocol_minor: 0,
        server_version: "0.1.0".to_owned(),
    };
    assert!(envelope().cursor.starts_with(&info.store_epoch));
}

#[test]
fn every_enum_has_a_prefixed_zero_value() {
    let zeros = [
        (
            ItemKind::Unspecified as i32,
            ItemKind::Unspecified.as_str_name(),
        ),
        (
            ActorType::Unspecified as i32,
            ActorType::Unspecified.as_str_name(),
        ),
        (
            ActorClass::Unspecified as i32,
            ActorClass::Unspecified.as_str_name(),
        ),
        (
            Verdict::Unspecified as i32,
            Verdict::Unspecified.as_str_name(),
        ),
        (
            StartAt::Unspecified as i32,
            StartAt::Unspecified.as_str_name(),
        ),
        (
            MarkKind::Unspecified as i32,
            MarkKind::Unspecified.as_str_name(),
        ),
        (
            GapReason::Unspecified as i32,
            GapReason::Unspecified.as_str_name(),
        ),
    ];
    let expected = [
        "ITEM_KIND_UNSPECIFIED",
        "ACTOR_TYPE_UNSPECIFIED",
        "ACTOR_CLASS_UNSPECIFIED",
        "VERDICT_UNSPECIFIED",
        "START_AT_UNSPECIFIED",
        "MARK_KIND_UNSPECIFIED",
        "GAP_REASON_UNSPECIFIED",
    ];
    for ((value, name), want) in zeros.into_iter().zip(expected) {
        assert_eq!(value, 0, "{want}");
        assert_eq!(name, want);
    }
    // The package declares exactly these seven enums.
    let declared = pool()
        .all_enums()
        .filter(|enumeration| {
            [WATCH_PROTO, GITHUB_PROTO, COMMON_PROTO].contains(&enumeration.parent_file().name())
        })
        .count();
    assert_eq!(declared, expected.len());
}

#[test]
fn gap_reason_has_the_three_reasons() {
    let names: Vec<&str> = (0..=3)
        .map(|i| GapReason::try_from(i).expect("a gap reason").as_str_name())
        .collect();
    assert_eq!(
        names,
        [
            "GAP_REASON_UNSPECIFIED",
            "GAP_REASON_CURSOR_EXPIRED",
            "GAP_REASON_STORE_CHANGED",
            "GAP_REASON_UNKNOWN",
        ]
    );
    assert!(GapReason::try_from(4).is_err());
}

#[test]
fn unknown_body_field_decodes_with_body_unset() {
    let event = envelope();
    let mut bytes = event.encode_to_vec();
    // Field 30, length-delimited: the varint of (30 << 3) | 2 = 242.
    bytes.extend_from_slice(&[0xF2, 0x01, 0x03, b'n', b'e', b'w']);
    let back = WatchEvent::decode(bytes.as_slice()).expect("decodes");
    assert_eq!(back.body, None);
    assert_eq!(back, event);
}

/// The embedded descriptor set.
fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The file of the package named `name`.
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

/// The names of the files `name` imports, in declaration order.
fn imports(name: &str) -> Vec<String> {
    file(name)
        .dependencies()
        .map(|dependency| dependency.name().to_owned())
        .collect()
}

/// The leading comment of the element named `full_name`.
fn comment(full_name: &str) -> String {
    mintswarm_proto::leading_comment(full_name)
        .unwrap_or_else(|| panic!("`{full_name}` has no leading comment"))
}

/// The leading comment of the field named `full_name`, which must have the
/// field number `number`.
fn field_comment(full_name: &str, number: u32) -> String {
    let (owner, name) = full_name
        .rsplit_once('.')
        .unwrap_or_else(|| panic!("`{full_name}` names no field"));
    let field = message(owner)
        .get_field_by_name(name)
        .unwrap_or_else(|| panic!("no field {full_name}"));
    assert_eq!(field.number(), number, "the number of {full_name}");
    comment(full_name)
}

/// The names in `message`, its nested messages and enums included: its own,
/// its fields' names, JSON names, default values and type names, its oneofs'
/// and its reserved names.
fn message_names<'a>(message: &'a DescriptorProto, names: &mut Vec<&'a str>) {
    names.push(message.name());
    for field in &message.field {
        names.extend([
            field.name(),
            field.json_name(),
            field.default_value(),
            field.type_name(),
        ]);
    }
    names.extend(message.oneof_decl.iter().map(|oneof| oneof.name()));
    names.extend(message.reserved_name.iter().map(String::as_str));
    for nested in &message.nested_type {
        message_names(nested, names);
    }
    for enumeration in &message.enum_type {
        enum_names(enumeration, names);
    }
}

/// The names in `enumeration`: its own, its values' and its reserved names.
fn enum_names<'a>(enumeration: &'a EnumDescriptorProto, names: &mut Vec<&'a str>) {
    names.push(enumeration.name());
    names.extend(enumeration.value.iter().map(|value| value.name()));
    names.extend(enumeration.reserved_name.iter().map(String::as_str));
}

/// The text of every option set in `options`: each field's name, or each
/// extension's full name, and its value, nested messages, lists and maps
/// included, with enum values by name.
fn option_texts(options: &DynamicMessage, texts: &mut Vec<String>) {
    for (field, value) in options.fields() {
        texts.push(field.name().to_owned());
        value_texts(value, &field.kind(), texts);
    }
    for (extension, value) in options.extensions() {
        texts.push(extension.full_name().to_owned());
        value_texts(value, &extension.kind(), texts);
    }
}

/// The text of the option value `value`, whose type is `kind`.
fn value_texts(value: &Value, kind: &Kind, texts: &mut Vec<String>) {
    match value {
        Value::Bool(value) => texts.push(value.to_string()),
        Value::I32(value) => texts.push(value.to_string()),
        Value::I64(value) => texts.push(value.to_string()),
        Value::U32(value) => texts.push(value.to_string()),
        Value::U64(value) => texts.push(value.to_string()),
        Value::F32(value) => texts.push(value.to_string()),
        Value::F64(value) => texts.push(value.to_string()),
        Value::String(value) => texts.push(value.clone()),
        Value::Bytes(value) => texts.push(String::from_utf8_lossy(value).into_owned()),
        Value::EnumNumber(number) => texts.push(
            kind.as_enum()
                .and_then(|enumeration| enumeration.get_value(*number))
                .map_or_else(|| number.to_string(), |value| value.name().to_owned()),
        ),
        Value::Message(message) => option_texts(message, texts),
        Value::List(values) => {
            for value in values {
                value_texts(value, kind, texts);
            }
        }
        Value::Map(entries) => {
            let value_kind = kind
                .as_message()
                .map(|entry| entry.map_entry_value_field().kind());
            for (key, value) in entries {
                texts.push(match key {
                    MapKey::Bool(key) => key.to_string(),
                    MapKey::I32(key) => key.to_string(),
                    MapKey::I64(key) => key.to_string(),
                    MapKey::U32(key) => key.to_string(),
                    MapKey::U64(key) => key.to_string(),
                    MapKey::String(key) => key.clone(),
                });
                value_texts(value, value_kind.as_ref().unwrap_or(kind), texts);
            }
        }
    }
}

/// The text of every option set in the package file `name`: the file's own
/// options and those of every message, field, oneof, enum, enum value,
/// service and method in it. Options are read by reflection, so every option
/// the descriptor pool resolves is covered, extensions such as
/// `google.api.http` included; only an option whose extension the pool does
/// not define stays an unknown field, which has no name to read.
fn file_option_texts(name: &str) -> Vec<String> {
    let mut texts = Vec::new();
    let file = file(name);
    option_texts(&file.options(), &mut texts);
    let in_file = |file: FileDescriptor| file.name() == name;
    for message in pool()
        .all_messages()
        .filter(|message| in_file(message.parent_file()))
    {
        option_texts(&message.options(), &mut texts);
        for field in message.fields() {
            option_texts(&field.options(), &mut texts);
        }
        for oneof in message.oneofs() {
            option_texts(&oneof.options(), &mut texts);
        }
    }
    for enumeration in pool()
        .all_enums()
        .filter(|enumeration| in_file(enumeration.parent_file()))
    {
        option_texts(&enumeration.options(), &mut texts);
        for value in enumeration.values() {
            option_texts(&value.options(), &mut texts);
        }
    }
    for service in file.services() {
        option_texts(&service.options(), &mut texts);
        for method in service.methods() {
            option_texts(&method.options(), &mut texts);
        }
    }
    texts
}

/// Every identifier token of the package's files: the package name, the names
/// of every message, field, oneof, enum, enum value, service and method, each
/// field's JSON name, default value and type name, each method's input and
/// output types, the reserved names, the imported file names, every option
/// name and value (see [`file_option_texts`]), and every leading, trailing
/// and detached comment.
fn package_tokens() -> Vec<String> {
    let options: Vec<String> = [WATCH_PROTO, GITHUB_PROTO, COMMON_PROTO]
        .into_iter()
        .flat_map(file_option_texts)
        .collect();
    let mut texts: Vec<&str> = vec![PACKAGE];
    texts.extend(options.iter().map(String::as_str));
    for name in [WATCH_PROTO, GITHUB_PROTO, COMMON_PROTO] {
        let proto = pool()
            .file_descriptor_protos()
            .find(|proto| proto.name() == name)
            .unwrap_or_else(|| panic!("the descriptor set holds {name}"));
        assert_eq!(proto.package(), PACKAGE, "the package of {name}");
        texts.extend(proto.dependency.iter().map(String::as_str));
        for message in &proto.message_type {
            message_names(message, &mut texts);
        }
        for enumeration in &proto.enum_type {
            enum_names(enumeration, &mut texts);
        }
        for service in &proto.service {
            texts.push(service.name());
            for method in &service.method {
                texts.extend([method.name(), method.input_type(), method.output_type()]);
            }
        }
        let locations = proto
            .source_code_info
            .as_ref()
            .unwrap_or_else(|| panic!("{name} keeps its source info"))
            .location
            .iter();
        for location in locations {
            texts.extend(location.leading_comments.as_deref());
            texts.extend(location.trailing_comments.as_deref());
            texts.extend(
                location
                    .leading_detached_comments
                    .iter()
                    .map(String::as_str),
            );
        }
    }
    texts
        .into_iter()
        .flat_map(|text| text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn assert_says(comment: &str, phrase: &str) {
    assert!(
        comment.contains(phrase),
        "the comment does not say `{phrase}`: {comment}"
    );
}

#[test]
fn cursor_and_id_are_documented() {
    let cursor = field_comment("mintswarm.watch.v1.WatchEvent.cursor", 1);
    assert_says(&cursor, "`<store_epoch>.<id>`");
    assert_says(&cursor, "opaque to clients");
    let id = field_comment("mintswarm.watch.v1.WatchEvent.id", 2);
    assert_says(&id, "UUIDv7");
    assert_says(&id, "de-duplicate");
    assert_says(&id, "commit order within one store epoch");
}

#[test]
fn cursor_rules_are_documented() {
    assert_says(
        &comment("mintswarm.watch.v1.GAP_REASON_STORE_CHANGED"),
        "cursor from another store epoch",
    );
    assert_says(
        &comment("mintswarm.watch.v1.GAP_REASON_CURSOR_EXPIRED"),
        "id is strictly below `pruned_through`",
    );
    let mark = comment("mintswarm.watch.v1.Mark");
    assert_says(&mark, "at or above `pruned_through` resumes with no gap");
    assert_says(&mark, "even when its own event was pruned");
}

#[test]
fn clamped_limits_are_documented() {
    let heartbeat = field_comment("mintswarm.watch.v1.SubscribeRequest.heartbeat_seconds", 4);
    assert_says(&heartbeat, "zero means the default of 30");
    assert_says(&heartbeat, "clamped, not refused");
    assert_says(&heartbeat, "a value from 1 to 4 is raised to 5");
    let limit = field_comment("mintswarm.watch.v1.ListWatchEventsRequest.limit", 3);
    assert_says(&limit, "clamped, not refused");
    assert_says(&limit, "zero means the default of 100");
    assert_says(&limit, "a value above 500 is capped at 500");
}

#[test]
fn no_seq_in_the_package() {
    assert!(
        !package_tokens().iter().any(|token| token == "seq"),
        "a proto of the package mentions `seq`"
    );
}

#[test]
fn one_way_import() {
    assert!(
        imports(COMMON_PROTO).is_empty(),
        "common.proto imports nothing"
    );
    assert_eq!(
        imports(GITHUB_PROTO),
        [COMMON_PROTO],
        "github.proto imports only common.proto"
    );
    assert_eq!(
        imports(WATCH_PROTO),
        [
            "google/api/annotations.proto",
            "google/protobuf/duration.proto",
            "google/protobuf/timestamp.proto",
            COMMON_PROTO,
            GITHUB_PROTO,
        ],
        "watch.proto imports exactly its five files"
    );
    let defined_in = |name: &str| message(name).parent_file().name().to_owned();
    assert_eq!(defined_in("mintswarm.watch.v1.ItemRef"), COMMON_PROTO);
    assert_eq!(defined_in("mintswarm.watch.v1.Actor"), COMMON_PROTO);
    assert_eq!(defined_in("mintswarm.watch.v1.UntrustedText"), GITHUB_PROTO);
}

/// `Subscribe`'s `google.api.http` has exactly the `get` pattern of its
/// route, with no `body` and no additional bindings, and the service's other
/// RPCs carry no HTTP rule.
#[test]
fn subscribe_alone_binds_get_at_its_route() {
    let service = pool()
        .get_service_by_name(&format!("{PACKAGE}.WatchService"))
        .expect("watch.proto defines WatchService");
    let http = pool()
        .get_extension_by_name("google.api.http")
        .expect("the pool holds google.api.http");
    for method in service.methods() {
        let name = method.name().to_owned();
        let options = method.options();
        if name != "Subscribe" {
            assert!(!options.has_extension(&http), "{name} has no HTTP rule");
            continue;
        }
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
            [(
                "get".to_owned(),
                Value::String("/v1/watch/events:subscribe".to_owned())
            )],
            "{name}"
        );
    }
    let names: Vec<String> = service
        .methods()
        .map(|method| method.name().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "GetServerInfo",
            "Subscribe",
            "ListWatchEvents",
            "GetWatchEvent"
        ]
    );
}

#[test]
fn leading_comment_of_an_unknown_name_is_none() {
    assert_eq!(
        mintswarm_proto::leading_comment("mintswarm.watch.v1.NoSuchMessage"),
        None
    );
}

#[test]
fn leading_comment_reads_an_enum() {
    assert_says(
        &comment("mintswarm.watch.v1.ItemKind"),
        "The kind of item a `Subject` names",
    );
}

#[test]
fn leading_comment_reads_a_oneof() {
    assert_says(
        &comment("mintswarm.watch.v1.SubscribeRequest.start"),
        "Where the stream starts",
    );
}

#[test]
fn leading_comment_without_a_location_is_none() {
    let entry = "mintswarm.watch.v1.WatchEvent.AttributesEntry";
    assert!(message(entry).is_map_entry(), "{entry} is a map entry");
    assert_eq!(mintswarm_proto::leading_comment(entry), None);
}
