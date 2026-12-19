#![cfg(test)]
//! The ticket commands against a stub `IntakeService`: each makes exactly the one RPC it is
//! named after, with the request its flags give and the header `x-mintswarm-client: cli`, and
//! prints the answer as ProtoJSON with default values written. A failed write ends its error
//! line with the session and request id it sent; a failed read does not. The checks read the
//! exit code, the class and the CLI's own suffix only, never a foreign error's text.

mod stub;

use std::process::Output;

use mintswarm_proto::control::v1::{
    DraftTicketRequest, ItemKind, SearchTicketsRequest, SearchTicketsResponse, SubmitTicketRequest,
    TicketDraft, TicketDraftState, ValidateTicketRequest, ValidateTicketResponse,
};
use prost::Name;
use prost_reflect::DynamicMessage;
use stub::{Home, MISSING_DRAFT, STALE_DRAFT, Stub};

/// The draft the tests name.
const DRAFT: &str = "projects/widgets/ticketDrafts/d1";

/// A session and a request id the tests pass.
const SESSION: &str = "0193f1a2-0000-7000-8000-000000000001";
const REQUEST: &str = "0193f1a2-0000-7000-8000-000000000002";
const OTHER_REQUEST: &str = "0193f1a2-0000-7000-8000-000000000003";

/// A home whose default config points at `stub`, with the project `widgets`.
fn home_for(stub: &Stub) -> Home {
    let home = Home::new();
    home.write_default(&format!(
        "address = \"{}\"\nproject = \"widgets\"\n",
        stub.address()
    ));
    home
}

/// `output`'s stdout as the ProtoJSON of `M`, after asserting that `output` succeeded and that
/// `default_key`, a field left at its default, is written.
fn printed<M>(output: &Output, default_key: &str) -> M
where
    M: prost::Message + Name + Default,
{
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let pool = mintswarm_proto::descriptor_pool().expect("the descriptor pool decodes");
    let descriptor = pool
        .get_message_by_name(&M::full_name())
        .expect("the response has a descriptor");
    let mut json = serde_json::Deserializer::from_slice(&output.stdout);
    let dynamic = DynamicMessage::deserialize(descriptor, &mut json).expect("stdout is ProtoJSON");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    assert!(
        value.get(default_key).is_some(),
        "the default field {default_key} is written"
    );
    dynamic.transcode_to().expect("stdout is the response")
}

/// Asserts that `text` is a canonical UUID.
fn assert_uuid(text: &str) {
    let parts: Vec<usize> = text.split('-').map(str::len).collect();
    assert_eq!(parts, [8, 4, 4, 4, 12], "{text:?} is a UUID");
    assert!(
        text.chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "{text:?} is lower-case hex"
    );
}

/// `output`'s stderr, which must be one line.
fn error_line(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr.strip_suffix('\n').unwrap_or(&stderr);
    assert!(!line.contains('\n'), "one error line: {stderr:?}");
    line.to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_creates() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&[
            "tickets",
            "draft",
            "--kind",
            "implementation",
            "--title",
            "the title",
            "--problem",
            "the problem",
            "--suggested-approach",
            "the approach",
            "--non-goals",
            "the non-goals",
            "--criterion",
            "one",
            "--criterion",
            "two",
            "--component",
            "cli",
            "--component",
            "docs",
            "--parent-issue",
            "7",
            "--blocked-by",
            "8",
            "--blocked-by",
            "9",
            "--label",
            "bug",
            "--mintswarm-label",
        ])
        .await;
    let mut requests = stub.requests::<DraftTicketRequest>("DraftTicket");
    assert_eq!(requests.len(), 1, "exactly one DraftTicket");
    let (request, client) = requests.remove(0);
    assert_eq!(client.as_deref(), Some("cli"));
    assert_uuid(&request.session);
    assert_uuid(&request.request_id);
    assert_eq!(
        request,
        DraftTicketRequest {
            parent: "projects/widgets".to_owned(),
            name: String::new(),
            etag: String::new(),
            request_id: request.request_id.clone(),
            session: request.session.clone(),
            kind: "implementation".to_owned(),
            title: "the title".to_owned(),
            problem: "the problem".to_owned(),
            suggested_approach: "the approach".to_owned(),
            non_goals: "the non-goals".to_owned(),
            acceptance_criteria: vec!["one".to_owned(), "two".to_owned()],
            components: vec!["cli".to_owned(), "docs".to_owned()],
            parent_issue: Some(7),
            blocked_by: vec![8, 9],
            labels: vec!["bug".to_owned()],
            mintswarm_label: true,
        }
    );
    assert_eq!(
        printed::<TicketDraft>(&output, "issue"),
        stub::drafted(&request)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_updates() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&[
            "tickets", "draft", "--draft", DRAFT, "--etag", "e1", "--title", "new",
        ])
        .await;
    let mut requests = stub.requests::<DraftTicketRequest>("DraftTicket");
    assert_eq!(requests.len(), 1, "exactly one DraftTicket");
    let (request, client) = requests.remove(0);
    assert_eq!(client.as_deref(), Some("cli"));
    assert_eq!(request.name, DRAFT);
    assert_eq!(request.etag, "e1");
    assert_eq!(request.parent, "");
    assert_eq!(request.title, "new");
    assert_eq!(request.problem, "", "an omitted flag is sent empty");
    assert_eq!(request.parent_issue, None);
    assert!(request.acceptance_criteria.is_empty());
    assert_eq!(
        printed::<TicketDraft>(&output, "issue"),
        stub::drafted(&request)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn validate_prints_findings() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home.run(&["tickets", "validate", DRAFT]).await;
    let (request, client) = stub.single_with_client::<ValidateTicketRequest>("ValidateTicket");
    assert_eq!(request.name, DRAFT);
    assert_eq!(client.as_deref(), Some("cli"));
    let answer = printed::<ValidateTicketResponse>(&output, "draft");
    assert_eq!(answer, stub::validated(DRAFT));
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    assert!(
        value["draft"].get("issue").is_some(),
        "the draft's default issue is written"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn search_sends_filters() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&[
            "tickets",
            "search",
            "widget",
            "--kind",
            "plan",
            "--kind",
            "idea",
            "--state",
            "implementing",
            "--open=false",
            "--component",
            "cli",
            "--page-size",
            "5",
            "--page-token",
            "tok",
        ])
        .await;
    assert_eq!(
        printed::<SearchTicketsResponse>(&output, "nextPageToken"),
        stub::tickets()
    );
    assert_eq!(
        stub.single::<SearchTicketsRequest>("SearchTickets"),
        SearchTicketsRequest {
            parent: "projects/widgets".to_owned(),
            query: "widget".to_owned(),
            kinds: vec![ItemKind::Plan as i32, ItemKind::Idea as i32],
            states: vec!["implementing".to_owned()],
            open: Some(false),
            components: vec!["cli".to_owned()],
            page_size: 5,
            page_token: "tok".to_owned(),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn submit_prints_the_issue() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&["tickets", "submit", DRAFT, "--etag", "e1"])
        .await;
    let mut requests = stub.requests::<SubmitTicketRequest>("SubmitTicket");
    assert_eq!(requests.len(), 1, "exactly one SubmitTicket");
    let (request, client) = requests.remove(0);
    assert_eq!(client.as_deref(), Some("cli"));
    assert_eq!(request.name, DRAFT);
    assert_eq!(request.etag, "e1");
    assert_uuid(&request.session);
    assert_uuid(&request.request_id);
    let answer = printed::<TicketDraft>(&output, "requester");
    assert_eq!(answer, stub::submitted(DRAFT, 100));
    assert_eq!(answer.state, TicketDraftState::Submitted as i32);
    assert_eq!(answer.issue, 100);
}

#[tokio::test(flavor = "multi_thread")]
async fn submit_replay_answers_the_same_issue() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let submit = |request: &'static str| {
        let home = &home;
        async move {
            let output = home
                .run(&[
                    "tickets",
                    "submit",
                    DRAFT,
                    "--etag",
                    "e1",
                    "--session",
                    SESSION,
                    "--request-id",
                    request,
                ])
                .await;
            printed::<TicketDraft>(&output, "requester").issue
        }
    };
    let first = submit(REQUEST).await;
    let replay = submit(REQUEST).await;
    let other = submit(OTHER_REQUEST).await;
    assert_eq!(first, replay, "the same ids answer the same issue");
    assert_ne!(first, other, "another request id files another issue");
    let sent: Vec<(String, String)> = stub
        .requests::<SubmitTicketRequest>("SubmitTicket")
        .into_iter()
        .map(|(request, _)| (request.session, request.request_id))
        .collect();
    assert_eq!(
        sent,
        [
            (SESSION.to_owned(), REQUEST.to_owned()),
            (SESSION.to_owned(), REQUEST.to_owned()),
            (SESSION.to_owned(), OTHER_REQUEST.to_owned()),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_write_prints_its_ids() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let stale = format!("projects/widgets/ticketDrafts/d1{STALE_DRAFT}");
    let output = home
        .run(&["tickets", "draft", "--draft", &stale, "--etag", "e1"])
        .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "ABORTED ETAG_STALE");
    assert!(output.stdout.is_empty());
    let (request, _) = stub.single_with_client::<DraftTicketRequest>("DraftTicket");
    let suffix = format!(
        " [session {} request_id {}]",
        request.session, request.request_id
    );
    assert!(error_line(&output).ends_with(&suffix), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_write_prints_its_ids() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port is free");
    let port = listener
        .local_addr()
        .expect("the listener has an address")
        .port();
    drop(listener);
    let home = Home::new();
    home.write_default(&format!("address = \"http://127.0.0.1:{port}\"\n"));
    let output = home
        .run(&[
            "tickets",
            "submit",
            DRAFT,
            "--etag",
            "e1",
            "--session",
            SESSION,
            "--request-id",
            REQUEST,
        ])
        .await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(stub::class(&output), "UNREACHABLE");
    assert!(output.stdout.is_empty());
    let suffix = format!(" [session {SESSION} request_id {REQUEST}]");
    assert!(error_line(&output).ends_with(&suffix), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_read_has_no_ids() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let missing = format!("projects/widgets/ticketDrafts/d1{MISSING_DRAFT}");
    let output = home.run(&["tickets", "validate", &missing]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "NOT_FOUND DRAFT_NOT_FOUND");
    assert!(output.stdout.is_empty());
    assert!(!error_line(&output).contains("[session"), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn draft_without_project_is_usage_without_ids() {
    let stub = Stub::start().await;
    let home = Home::new();
    home.write_default(&format!("address = \"{}\"\n", stub.address()));
    let output = home.run(&["tickets", "draft", "--title", "t"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(stub::class(&output), "USAGE");
    assert!(output.stdout.is_empty());
    assert!(!error_line(&output).contains("[session"), "{output:?}");
    assert!(
        stub.requests::<DraftTicketRequest>("DraftTicket")
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_flags_are_usage() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    for args in [
        &["tickets", "search", "--kind", "bogus"][..],
        &["tickets", "draft", "--etag", "e1"][..],
        &[
            "tickets",
            "submit",
            DRAFT,
            "--etag",
            "e1",
            "--session",
            "not-a-uuid",
        ][..],
    ] {
        let output = home.run(args).await;
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    assert!(
        stub.requests::<DraftTicketRequest>("DraftTicket")
            .is_empty()
    );
    assert!(
        stub.requests::<SearchTicketsRequest>("SearchTickets")
            .is_empty()
    );
    assert!(
        stub.requests::<SubmitTicketRequest>("SubmitTicket")
            .is_empty()
    );
}
