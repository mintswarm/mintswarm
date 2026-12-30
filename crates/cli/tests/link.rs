#![cfg(test)]
//! `mintswarm link` and `mintswarm unlink` against the stub `AuthService`: the device flow and
//! the link it prints, an account linked elsewhere, a spent handle and an expired challenge,
//! and the stored session both need. The checks read the exit code, the class and the CLI's own
//! lines only, never the plane's text.

mod stub;

use std::process::Output;

use mintswarm_proto::auth::v1::{
    BeginLinkRequest, ClientKind, Link, LinkState, PollDeviceLinkRequest, UnlinkRequest,
};
use prost::Name as _;
use prost_reflect::DynamicMessage;
use stub::{
    EXPIRED_TOKEN, Home, LINK_HANDLE, LinkMode, SESSION_TOKEN, Stub, USER_CODE, VERIFY_URL,
};

/// A home whose config points at `stub`, with [`SESSION_TOKEN`] stored when `signed_in`.
fn home_for(stub: &Stub, signed_in: bool) -> Home {
    let home = Home::new();
    home.write_default(&format!("address = \"{}\"\n", stub.address()));
    if signed_in {
        home.store_token(&stub.origin(), SESSION_TOKEN);
    }
    home
}

/// The output's stderr as text.
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The last line of the output's stderr, the error line of a failed command.
fn last_line(output: &Output) -> String {
    stderr(output)
        .lines()
        .last()
        .expect("stderr holds a line")
        .to_owned()
}

/// The bearer value of `token`.
fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

/// Asserts that `output` failed with `class` and exit code 1, printed nothing on stdout, and
/// that its error line is the last on stderr.
fn assert_fails(output: &Output, class: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(output), class);
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        last_line(output).starts_with(&format!("mintswarm: {class}: ")),
        "{output:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn link_runs_the_device_flow_and_reports_the_login() {
    let stub = Stub::start().await;
    let home = home_for(&stub, true);
    let output = home.run(&["link"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stub.rpcs(),
        ["BeginLink", "PollDeviceLink", "PollDeviceLink"]
    );
    let begin: Vec<(BeginLinkRequest, _)> = stub.requests("BeginLink");
    assert_eq!(begin[0].0.client_kind, ClientKind::Cli as i32);
    assert!(!begin[0].0.host.is_empty());
    let polls: Vec<(PollDeviceLinkRequest, _)> = stub.requests("PollDeviceLink");
    for (poll, _) in &polls {
        assert_eq!(
            poll.handle.as_ref().map(|handle| handle.value.as_str()),
            Some(LINK_HANDLE)
        );
    }
    for rpc in ["BeginLink", "PollDeviceLink"] {
        for authorization in stub.authorizations(rpc) {
            assert_eq!(authorization, bearer(SESSION_TOKEN), "{rpc}");
        }
    }
    assert!(
        stderr(&output).contains(&format!("Open {VERIFY_URL} and enter the code {USER_CODE}")),
        "{output:?}"
    );
    let pool = mintswarm_proto::descriptor_pool().expect("the descriptor pool decodes");
    let descriptor = pool
        .get_message_by_name(&Link::full_name())
        .expect("the link has a descriptor");
    let mut json = serde_json::Deserializer::from_slice(&output.stdout);
    let dynamic = DynamicMessage::deserialize(descriptor, &mut json).expect("stdout is ProtoJSON");
    let link: Link = dynamic.transcode_to().expect("stdout is the link");
    assert_eq!(link.login, "octocat");
    assert_eq!(link.state, LinkState::Active as i32);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_linked_elsewhere_is_already_exists() {
    let stub = Stub::start().await;
    stub.set_link_mode(LinkMode::Taken);
    let home = home_for(&stub, true);
    let output = home.run(&["link"]).await;
    assert_fails(&output, "ALREADY_EXISTS");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spent_link_handle_says_to_link_again() {
    let stub = Stub::start().await;
    stub.set_link_mode(LinkMode::Spent);
    let home = home_for(&stub, true);
    let output = home.run(&["link"]).await;
    assert_eq!(
        stderr(&output)
            .lines()
            .filter(|line| line.starts_with("mintswarm: warning: the poll"))
            .count(),
        1,
        "{output:?}"
    );
    assert_fails(&output, "NOT_FOUND");
    assert!(last_line(&output).contains("mintswarm link"), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_link_challenge_says_to_link_again() {
    let stub = Stub::start().await;
    stub.set_link_mode(LinkMode::Slow);
    let home = home_for(&stub, true);
    let output = home.run(&["link"]).await;
    assert_fails(&output, "DEADLINE_EXCEEDED");
    assert!(last_line(&output).contains("mintswarm link"), "{output:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn link_without_a_session_is_a_usage_error() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["link"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(stub::class(&output), "USAGE");
    assert!(last_line(&output).contains("mintswarm login"), "{output:?}");
    assert_eq!(stub.total(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn unlink_without_a_session_is_a_usage_error() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["unlink"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(stub::class(&output), "USAGE");
    assert_eq!(stub.total(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn link_with_an_ended_session_says_to_log_in() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    home.store_token(&stub.origin(), EXPIRED_TOKEN);
    let output = home.run(&["link"]).await;
    assert_fails(&output, "UNAUTHENTICATED");
    assert!(last_line(&output).contains("mintswarm login"), "{output:?}");
    assert_eq!(stub.rpcs(), ["BeginLink"]);
    assert_eq!(stub.authorizations("BeginLink"), [bearer(EXPIRED_TOKEN)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn unlink_drops_the_link() {
    let stub = Stub::start().await;
    let home = home_for(&stub, true);
    let output = home.run(&["unlink"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let _: UnlinkRequest = stub.single("Unlink");
    assert_eq!(stub.authorizations("Unlink"), [bearer(SESSION_TOKEN)]);
    let printed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    assert_eq!(printed, serde_json::json!({}));
}
