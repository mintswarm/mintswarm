#![cfg(test)]
//! `mintswarm session`, `admin-window open`, `accepted-state` and `accept-owners` against the
//! stub `AuthService`: the fresh sign-in of a github session, the oidc session's own fresh
//! sign-in by the device grant and by the browser redirect, the endpoint admin row's GitHub
//! fresh sign-in through an active link or its refusal without one, the host confirmation of
//! any other, the pending change shown and the explicit yes, the window opened on `confirm`,
//! and the stored session each needs. The checks read the exit code, the class and the CLI's
//! own lines only, never the plane's text.

mod stub;

use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptedBranch, ActionKind, AvailabilityState, BeginFreshSignInRequest,
    BeginHostConfirmRequest, CompleteFreshSignInRequest, GetSessionRequest, LinkState,
    PollFreshSignInRequest,
};
use serde_json::Value;
use stub::{
    AcceptedMode, DIFF, DIFF_LENGTH, EXPIRED_TOKEN, HOST_CODE, Home, OIDC_CODE, OIDC_STATE,
    PENDING_COMMIT, RESULTING_OWNERS, SESSION_TOKEN, Stub, USER_CODE, VERIFY_URL,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// A home whose config points at `stub`, with `token` stored when there is one.
fn home_for(stub: &Stub, token: Option<&str>) -> Home {
    let home = Home::new();
    home.write_default(&format!("address = \"{}\"\n", stub.address()));
    if let Some(token) = token {
        home.store_token(&stub.origin(), token);
    }
    home
}

/// A signed-in home for `stub`.
fn signed_in(stub: &Stub) -> Home {
    home_for(stub, Some(SESSION_TOKEN))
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

/// The output's stdout as JSON.
fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

/// Asserts that `output` succeeded.
fn assert_ok(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

/// Asserts that `output` failed with `class` and `exit`, printed nothing on stdout, and that its
/// error line is the last on stderr.
fn assert_fails(output: &Output, class: &str, exit: i32) {
    assert_eq!(output.status.code(), Some(exit), "{output:?}");
    assert_eq!(stub::class(output), class);
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        last_line(output).starts_with(&format!("mintswarm: {class}: ")),
        "{output:?}"
    );
}

/// The token session of `provider`, with the providers `providers`.
fn host_session(stub: &Stub, provider: &str, providers: &[&str]) {
    stub.set_session_provider(provider);
    stub.set_providers(providers);
}

/// Asserts that stderr shows the host code and the command to run on the host.
fn assert_host_prompt(output: &Output, purpose: &str) {
    let text = stderr(output);
    assert!(
        text.lines().any(|line| line.starts_with(&format!(
            "To open the admin window for {purpose}, run this on the plane's host before "
        ))),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line == format!("    mintswarm-server confirm {HOST_CODE}")),
        "{text}"
    );
    assert!(
        text.contains("Waiting for the host confirmation..."),
        "{text}"
    );
}

/// Asserts that stderr shows the fresh sign-in's device challenge.
fn assert_fresh_prompt(output: &Output) {
    let text = stderr(output);
    assert!(
        text.contains(&format!("Open {VERIFY_URL} and enter the code {USER_CODE}")),
        "{text}"
    );
    assert!(
        text.contains("Waiting for the fresh sign-in to be approved..."),
        "{text}"
    );
}

/// Every `AcceptOwners` the stub received.
fn accepts(stub: &Stub) -> Vec<AcceptOwnersRequest> {
    stub.requests::<AcceptOwnersRequest>("AcceptOwners")
        .into_iter()
        .map(|(request, _)| request)
        .collect()
}

/// Asserts that every `AcceptOwners` carries the repository, the default branch and the commit
/// shown.
fn assert_accepts_shown(stub: &Stub, count: usize) {
    let requests = accepts(stub);
    assert_eq!(requests.len(), count, "{requests:?}");
    for request in requests {
        assert_eq!(request.repository, "acme/widgets");
        assert_eq!(request.branch, AcceptedBranch::Default as i32);
        assert_eq!(request.commit, PENDING_COMMIT);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_github_session_opens_the_window_by_fresh_sign_in() {
    let stub = Stub::start().await;
    let home = signed_in(&stub);
    let output = home.run(&["admin-window", "open"]).await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "ListProviders",
            "BeginFreshSignIn",
            "PollFreshSignIn",
            "PollFreshSignIn"
        ]
    );
    let begin: Vec<(BeginFreshSignInRequest, _)> = stub.requests("BeginFreshSignIn");
    assert_eq!(begin[0].0.provider, "github");
    let polls: Vec<(PollFreshSignInRequest, _)> = stub.requests("PollFreshSignIn");
    for (poll, _) in &polls {
        assert_eq!(
            poll.handle.as_ref().map(|handle| handle.value.as_str()),
            Some("fresh-github")
        );
    }
    assert_fresh_prompt(&output);
    assert_eq!(json(&output)["adminWindow"]["open"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_session_shows_the_host_code_and_waits_for_the_window() {
    let stub = Stub::start().await;
    host_session(&stub, "token", &["token"]);
    stub.set_host_confirm(2, 600);
    let home = signed_in(&stub);
    let output = home
        .run(&["admin-window", "open", "--purpose", "accept-owners"])
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "ListProviders",
            "BeginHostConfirm",
            "GetSession",
            "GetSession"
        ]
    );
    let begin: Vec<(BeginHostConfirmRequest, _)> = stub.requests("BeginHostConfirm");
    assert_eq!(begin[0].0.purpose, ActionKind::AcceptOwners as i32);
    assert_host_prompt(&output, "accept-owners");
    let session = json(&output);
    assert_eq!(session["adminWindow"]["open"], true);
    assert_eq!(
        session["adminWindow"]["purpose"],
        "ACTION_KIND_ACCEPT_OWNERS"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_provider_takes_the_host_arm() {
    let stub = Stub::start().await;
    host_session(&stub, "gone", &["github"]);
    let home = signed_in(&stub);
    let output = home
        .run(&["admin-window", "open", "--purpose", "plane-settings"])
        .await;
    assert_ok(&output);
    let begin: Vec<(BeginHostConfirmRequest, _)> = stub.requests("BeginHostConfirm");
    assert_eq!(begin.len(), 1);
    assert_eq!(begin[0].0.purpose, ActionKind::PlaneSettings as i32);
    assert!(!stub.rpcs().contains(&"BeginFreshSignIn"));
    assert_host_prompt(&output, "plane-settings");
}

/// Asserts that stderr shows no host code.
fn assert_no_host_prompt(output: &Output) {
    let text = stderr(output);
    assert!(!text.contains("mintswarm-server confirm"), "{text}");
    assert!(!text.contains(HOST_CODE), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oidc_session_opens_the_window_by_its_own_device_fresh_sign_in() {
    for purpose in [None, Some("plane-settings"), Some("accept-owners")] {
        let stub = Stub::start().await;
        host_session(&stub, "oidc", &["oidc", "github"]);
        let home = signed_in(&stub);
        let mut args = vec!["admin-window", "open"];
        args.extend(
            purpose
                .map(|purpose| ["--purpose", purpose])
                .into_iter()
                .flatten(),
        );
        let output = home.run(&args).await;
        assert_ok(&output);
        assert_eq!(
            stub.rpcs(),
            [
                "GetSession",
                "ListProviders",
                "BeginFreshSignIn",
                "PollFreshSignIn",
                "PollFreshSignIn"
            ],
            "{purpose:?}"
        );
        let begin: Vec<(BeginFreshSignInRequest, _)> = stub.requests("BeginFreshSignIn");
        assert_eq!(begin[0].0.provider, "oidc");
        assert!(
            begin[0]
                .0
                .loopback_redirect_uri
                .starts_with("http://127.0.0.1:"),
            "{begin:?}"
        );
        assert_fresh_prompt(&output);
        assert_no_host_prompt(&output);
        assert_eq!(json(&output)["adminWindow"]["open"], true);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn confirm_on_an_oidc_session_runs_its_own_fresh_sign_in_first() {
    let stub = Stub::start().await;
    host_session(&stub, "oidc", &["oidc"]);
    stub.set_accept_availability(AvailabilityState::Confirm);
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "GetAcceptedState",
            "GetSession",
            "ListProviders",
            "BeginFreshSignIn",
            "PollFreshSignIn",
            "PollFreshSignIn",
            "AcceptOwners"
        ]
    );
    let begin: Vec<(BeginFreshSignInRequest, _)> = stub.requests("BeginFreshSignIn");
    assert_eq!(begin[0].0.provider, "oidc");
    assert_no_host_prompt(&output);
    assert_accepts_shown(&stub, 1);
}

/// The loopback URI the CLI sent in its first `BeginFreshSignIn`, once the stub has it.
async fn fresh_loopback_uri(stub: &Stub) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let begin: Vec<(BeginFreshSignInRequest, _)> = stub.requests("BeginFreshSignIn");
        if let Some((request, _)) = begin.first() {
            return request.loopback_redirect_uri.clone();
        }
        assert!(
            Instant::now() < deadline,
            "the CLI sends BeginFreshSignIn in time"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Sends `GET <target>` to the `host:port` of `uri` as a browser would, and gives the answer's
/// status.
async fn browse(uri: &str, target: &str) -> Option<u16> {
    let authority = uri
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .expect("an http URI");
    let mut stream = tokio::net::TcpStream::connect(authority).await.ok()?;
    stream
        .write_all(format!("GET {target} HTTP/1.1\r\nhost: {authority}\r\n\r\n").as_bytes())
        .await
        .expect("the request is written");
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer).await;
    answer
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .and_then(|status| status.parse().ok())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oidc_session_opens_the_window_by_its_own_browser_fresh_sign_in() {
    let stub = Stub::start().await;
    host_session(&stub, "oidc", &["oidc"]);
    stub.set_fresh_redirect();
    let home = signed_in(&stub);
    let child = home
        .command(&["admin-window", "open", "--purpose", "plane-settings"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("the binary starts");
    let uri = fresh_loopback_uri(&stub).await;
    assert_eq!(
        browse(
            &uri,
            &format!("/callback?code={OIDC_CODE}&state={OIDC_STATE}")
        )
        .await,
        Some(200)
    );
    let output = child.wait_with_output().await.expect("the command ends");
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "ListProviders",
            "BeginFreshSignIn",
            "CompleteFreshSignIn"
        ]
    );
    let complete: Vec<(CompleteFreshSignInRequest, _)> = stub.requests("CompleteFreshSignIn");
    assert_eq!(complete[0].0.provider, "oidc");
    assert!(
        stderr(&output).contains("in a browser to sign in"),
        "{output:?}"
    );
    assert_no_host_prompt(&output);
    assert_eq!(json(&output)["adminWindow"]["open"], true);
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(!text.contains(OIDC_CODE), "the code in {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_row_on_a_linked_oidc_session_begins_the_github_fresh_sign_in() {
    let stub = Stub::start().await;
    host_session(&stub, "oidc", &["oidc", "github"]);
    stub.set_link_state(Some(LinkState::Active));
    let home = signed_in(&stub);
    let output = home
        .run(&["admin-window", "open", "--purpose", "branch-protection"])
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "ListProviders",
            "GetLink",
            "BeginFreshSignIn",
            "PollFreshSignIn",
            "PollFreshSignIn"
        ]
    );
    let begin: Vec<(BeginFreshSignInRequest, _)> = stub.requests("BeginFreshSignIn");
    assert_eq!(begin[0].0.provider, "github");
    assert_fresh_prompt(&output);
    assert_no_host_prompt(&output);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_row_without_an_active_link_ends_before_any_sign_in() {
    for (provider, link) in [
        ("oidc", None),
        ("oidc", Some(LinkState::RefreshFailed)),
        ("token", None),
    ] {
        let stub = Stub::start().await;
        host_session(&stub, provider, &[provider, "github"]);
        stub.set_link_state(link);
        let home = signed_in(&stub);
        let output = home
            .run(&["admin-window", "open", "--purpose", "branch-protection"])
            .await;
        assert_fails(&output, "FAILED_PRECONDITION", 1);
        assert!(last_line(&output).contains("mintswarm link"), "{output:?}");
        assert_eq!(
            stub.rpcs(),
            ["GetSession", "ListProviders", "GetLink"],
            "{provider} {link:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_confirmation_needs_a_purpose() {
    let stub = Stub::start().await;
    host_session(&stub, "token", &["token"]);
    let home = signed_in(&stub);
    let output = home.run(&["admin-window", "open"]).await;
    assert_fails(&output, "USAGE", 2);
    assert!(last_line(&output).contains("--purpose"), "{output:?}");
    assert_eq!(stub.rpcs(), ["GetSession", "ListProviders"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_host_code_ends_the_wait() {
    let stub = Stub::start().await;
    host_session(&stub, "token", &["token"]);
    stub.set_host_confirm(100, 1);
    let home = signed_in(&stub);
    let output = home
        .run(&["admin-window", "open", "--purpose", "login-token"])
        .await;
    assert_fails(&output, "DEADLINE_EXCEEDED", 1);
    assert_eq!(
        last_line(&output),
        "mintswarm: DEADLINE_EXCEEDED: the host confirmation code expired before it was \
         entered: run mintswarm admin-window open again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_owners_shows_the_escaped_diff_and_accepts_the_commit_shown() {
    let stub = Stub::start().await;
    stub.set_admin_window(Some(ActionKind::Unspecified));
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        ["GetSession", "GetAcceptedState", "AcceptOwners"]
    );
    assert_accepts_shown(&stub, 1);
    assert!(!output.stderr.contains(&0x1b), "{output:?}");
    let text = stderr(&output);
    assert!(
        text.contains(&format!(
            "The owners change of acme/widgets branch main at {PENDING_COMMIT}:"
        )),
        "{text}"
    );
    assert!(text.contains("@acme/core \\u{1b}[8m@mallory"), "{text}");
    assert!(
        text.lines().any(|line| line
            == format!(
                "The change is cut short: {} of its {DIFF_LENGTH} bytes are shown.",
                DIFF.len()
            )),
        "{text}"
    );
    assert!(
        text.contains(
            "mintswarm: warning: the branch main does not require Code Owners review on GitHub"
        ),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Accept these owners for acme/widgets main at {PENDING_COMMIT}? Type yes to accept: "
        )),
        "{text}"
    );
    assert_eq!(json(&output), serde_json::json!({}));
}

#[tokio::test(flavor = "multi_thread")]
async fn anything_but_yes_declines() {
    for input in [&b"no\n"[..], b"\n", b"", b"y\n"] {
        let stub = Stub::start().await;
        stub.set_admin_window(Some(ActionKind::Unspecified));
        let home = signed_in(&stub);
        let output = home
            .run_stdin(&["accept-owners", "acme/widgets"], input)
            .await;
        assert_fails(&output, "CANCELLED", 1);
        assert_eq!(
            last_line(&output),
            "mintswarm: CANCELLED: declined, so no owners were accepted"
        );
        assert!(accepts(&stub).is_empty(), "{input:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_owners_lists_the_resulting_owners() {
    let stub = Stub::start().await;
    stub.set_admin_window(Some(ActionKind::AcceptOwners));
    stub.set_accepted(AcceptedMode::Owners);
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"YES\n")
        .await;
    assert_ok(&output);
    let text = stderr(&output);
    for login in RESULTING_OWNERS {
        assert!(
            text.lines().any(|line| line == format!("  {login}")),
            "{text}"
        );
    }
    assert_accepts_shown(&stub, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn confirm_on_a_github_session_runs_the_fresh_sign_in_first() {
    let stub = Stub::start().await;
    stub.set_accept_availability(AvailabilityState::Confirm);
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "GetAcceptedState",
            "GetSession",
            "ListProviders",
            "BeginFreshSignIn",
            "PollFreshSignIn",
            "PollFreshSignIn",
            "AcceptOwners"
        ]
    );
    assert_fresh_prompt(&output);
    assert_accepts_shown(&stub, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn confirm_on_a_token_session_runs_the_host_confirmation_first() {
    let stub = Stub::start().await;
    host_session(&stub, "token", &["token"]);
    stub.set_accept_availability(AvailabilityState::Confirm);
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "GetAcceptedState",
            "GetSession",
            "ListProviders",
            "BeginHostConfirm",
            "GetSession",
            "AcceptOwners"
        ]
    );
    let begin: Vec<(BeginHostConfirmRequest, _)> = stub.requests("BeginHostConfirm");
    assert_eq!(begin[0].0.purpose, ActionKind::AcceptOwners as i32);
    assert_host_prompt(&output, "accept-owners");
    assert_accepts_shown(&stub, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirm_refusal_opens_the_window_and_sends_the_same_commit_once_more() {
    let stub = Stub::start().await;
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_ok(&output);
    assert_eq!(
        stub.rpcs(),
        [
            "GetSession",
            "GetAcceptedState",
            "AcceptOwners",
            "GetSession",
            "ListProviders",
            "BeginFreshSignIn",
            "PollFreshSignIn",
            "PollFreshSignIn",
            "AcceptOwners"
        ]
    );
    assert_accepts_shown(&stub, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn hidden_availability_sends_no_write() {
    let stub = Stub::start().await;
    stub.set_accept_availability(AvailabilityState::Hidden);
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_fails(&output, "PERMISSION_DENIED", 1);
    assert_eq!(
        last_line(&output),
        "mintswarm: PERMISSION_DENIED: accepting owners is not offered to this session \
         (AVAILABILITY_STATE_HIDDEN, reason insufficient_role), so no owners were accepted"
    );
    assert!(accepts(&stub).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_pending_asks_nothing_and_sends_no_write() {
    let stub = Stub::start().await;
    stub.set_accepted(AcceptedMode::Nothing);
    let home = signed_in(&stub);
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_fails(&output, "FAILED_PRECONDITION", 1);
    assert!(!stderr(&output).contains("Type yes"), "{output:?}");
    assert_eq!(stub.rpcs(), ["GetSession", "GetAcceptedState"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_session_ends_accept_owners_before_the_read() {
    let stub = Stub::start().await;
    let home = home_for(&stub, Some(EXPIRED_TOKEN));
    let output = home
        .run_stdin(&["accept-owners", "acme/widgets"], b"yes\n")
        .await;
    assert_fails(&output, "UNAUTHENTICATED", 1);
    assert!(
        last_line(&output).contains("run mintswarm login"),
        "{output:?}"
    );
    assert_eq!(stub.rpcs(), ["GetSession"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_state_prints_each_rule_with_its_source() {
    let stub = Stub::start().await;
    let home = signed_in(&stub);
    let output = home.run(&["accepted-state", "acme/widgets"]).await;
    assert_ok(&output);
    let answer = json(&output);
    let sources: Vec<&str> = answer["branches"][0]["rules"]
        .as_array()
        .expect("the branch has rules")
        .iter()
        .map(|rule| rule["source"].as_str().expect("a source name"))
        .collect();
    assert_eq!(sources, ["RULE_SOURCE_GITHUB", "RULE_SOURCE_OPERATOR"]);
    assert_eq!(stub.rpcs(), ["GetSession", "GetAcceptedState"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_state_needs_owner_and_repo() {
    let stub = Stub::start().await;
    let home = signed_in(&stub);
    let output = home.run(&["accepted-state", "acme"]).await;
    assert_fails(&output, "USAGE", 2);
    assert_eq!(stub.total(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn session_shows_the_admin_window() {
    let stub = Stub::start().await;
    let home = signed_in(&stub);
    let closed = home.run(&["session"]).await;
    assert_ok(&closed);
    assert_eq!(json(&closed)["session"]["adminWindow"]["open"], false);
    let _: GetSessionRequest = stub.single("GetSession");

    let stub = Stub::start().await;
    stub.set_admin_window(Some(ActionKind::AcceptOwners));
    let home = signed_in(&stub);
    let open = home.run(&["session"]).await;
    assert_ok(&open);
    let window = &json(&open)["session"]["adminWindow"];
    assert_eq!(window["open"], true);
    assert_eq!(window["closesAt"], "2027-01-01T02:00:00Z");
    assert_eq!(stub.rpcs(), ["GetSession"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_commands_need_a_stored_session() {
    for args in [
        &["session"][..],
        &["admin-window", "open", "--purpose", "accept-owners"],
        &["accept-owners", "acme/widgets"],
    ] {
        let stub = Stub::start().await;
        let home = home_for(&stub, None);
        let output = home.run_stdin(args, b"yes\n").await;
        assert_fails(&output, "USAGE", 2);
        assert!(
            last_line(&output).contains("run mintswarm login"),
            "{args:?}"
        );
        assert_eq!(stub.total(), 0, "{args:?}");
    }
}
