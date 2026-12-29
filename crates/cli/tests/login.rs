#![cfg(test)]
//! `mintswarm login` and `mintswarm logout` against the stub `AuthService`: the device
//! challenge and its polling, the token prompt through a pty, where the session is stored, the
//! session on every call and its check, that no command shows a token, and the oidc login's
//! listener on 127.0.0.1: sent with `BeginLogin`, closed on a device answer, and taking the
//! issuer's redirect, with the test as the browser. The checks read the
//! exit code, the class and the CLI's own lines only, never a foreign error's text.

mod stub;

use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, CompleteLoginRequest, LogoutRequest,
};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, tcgetattr};
use stub::{
    DESCRIPTION, EXPIRED_TOKEN, FAILING_TOKEN, Home, LOGIN_TOKEN, OIDC_CODE, OIDC_STATE,
    SESSION_TOKEN, Stub, USER_CODE, VERIFY_URL,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// A home whose config points at `stub`, with `project = "widgets"` when `project`.
fn home_for(stub: &Stub, project: bool) -> Home {
    let home = Home::new();
    let project = if project {
        "project = \"widgets\"\n"
    } else {
        ""
    };
    home.write_default(&format!("address = \"{}\"\n{project}", stub.address()));
    home
}

/// The output's stderr as text.
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The token the CLI stored, from the tokens file or the fake keychain.
fn stored(home: &Home, stub: &Stub) -> Option<String> {
    home.stored_token(&stub.origin())
        .or_else(|| home.keychain_entry())
}

/// The bearer value of `token`.
fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn github_login_shows_the_challenge_and_stores_the_session() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["login", "--provider", "github"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = stderr(&output);
    for shown in [USER_CODE, VERIFY_URL, DESCRIPTION] {
        assert!(text.contains(shown), "{shown} in {text}");
    }
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(!text.contains(SESSION_TOKEN), "the session token in {text}");
    }
    let begin: Vec<(BeginLoginRequest, _)> = stub.requests("BeginLogin");
    assert_eq!(begin.len(), 1);
    assert_eq!(begin[0].0.client_kind, ClientKind::Cli as i32);
    assert!(!begin[0].0.host.is_empty());
    assert_eq!(stub.authorizations("PollDeviceLogin").len(), 2);
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));

    let output = home.run(&["projects", "list"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let rpcs = stub.rpcs();
    assert_eq!(&rpcs[rpcs.len() - 2..], ["GetSession", "ListProjects"]);
    assert_eq!(stub.authorizations("GetSession"), [bearer(SESSION_TOKEN)]);
    assert_eq!(stub.authorizations("ListProjects"), [bearer(SESSION_TOKEN)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_provider_is_chosen_and_several_need_the_flag() {
    let stub = Stub::start().await;
    stub.set_providers(&["github", "token"]);
    let home = home_for(&stub, false);
    let output = home.run(&["login"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(stub::class(&output), "USAGE");
    assert!(stub.authorizations("BeginLogin").is_empty());

    let output = home.run(&["login", "--provider", "github"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));

    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["login"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let begin: Vec<(BeginLoginRequest, _)> = stub.requests("BeginLogin");
    assert_eq!(begin[0].0.provider, "github");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_challenge_ends_the_login() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["login", "--provider", "slow"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "DEADLINE_EXCEEDED");
    assert!(output.stdout.is_empty());
    assert_eq!(stored(&home, &stub), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_poll_is_tried_again() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["login", "--provider", "flaky"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        stderr(&output)
            .lines()
            .filter(|line| line.starts_with("mintswarm: warning: the poll"))
            .count(),
        1
    );
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_poll_ends_the_login() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["login", "--provider", "refused"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "INVALID_ARGUMENT");
    assert_eq!(stub.authorizations("PollDeviceLogin").len(), 1);
    assert!(
        !stderr(&output).contains("mintswarm: warning:"),
        "{output:?}"
    );
    assert_eq!(stored(&home, &stub), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_challenge_without_a_handle_is_refused() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["login", "--provider", "nohandle"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "INTERNAL");
    assert!(stub.authorizations("PollDeviceLogin").is_empty());
    assert_eq!(stored(&home, &stub), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn token_login_reads_stdin_and_stores_the_session() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home
        .run_stdin(
            &["login", "--provider", "token"],
            format!("{LOGIN_TOKEN}\n").as_bytes(),
        )
        .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let complete: Vec<(CompleteLoginRequest, _)> = stub.requests("CompleteLogin");
    assert_eq!(complete.len(), 1);
    assert!(matches!(
        &complete[0].0.credentials,
        Some(Credentials::Token(token)) if token.value == LOGIN_TOKEN
    ));
    assert_eq!(complete[0].0.client_kind, ClientKind::Cli as i32);
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));

    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home
        .run_stdin(&["login", "--provider", "token"], b"wrong\n")
        .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "UNAUTHENTICATED");
    assert_eq!(stored(&home, &stub), None);
}

/// A pty whose slave is the child's terminal.
struct Pty {
    /// The slave, kept open for `tcgetattr` after the child exits.
    slave: std::fs::File,
    /// The master's writing end.
    master: std::fs::File,
    /// Everything read from the master so far.
    read: Arc<Mutex<Vec<u8>>>,
}

impl Pty {
    fn open() -> Self {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pty opens");
        grantpt(&master).expect("the pty is granted");
        unlockpt(&master).expect("the pty is unlocked");
        let name = ptsname(&master, Vec::new()).expect("the pty has a name");
        let slave = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().expect("a UTF-8 pty name"))
            .expect("the slave opens");
        let master = std::fs::File::from(master);
        let mut reader = master.try_clone().expect("the master is cloned");
        let read = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&read);
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 1024];
            while let Ok(count) = reader.read(&mut buffer) {
                if count == 0 {
                    break;
                }
                sink.lock()
                    .expect("the buffer is not poisoned")
                    .extend_from_slice(&buffer[..count]);
            }
        });
        Self {
            slave,
            master,
            read,
        }
    }

    /// A child stdio on the slave.
    fn stdio(&self) -> Stdio {
        Stdio::from(self.slave.try_clone().expect("the slave is cloned"))
    }

    /// Everything read from the master so far, as text.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.read.lock().expect("the buffer is not poisoned")).into_owned()
    }

    /// Waits until the master has shown `text`.
    async fn wait_for(&self, text: &str) {
        let start = Instant::now();
        while !self.text().contains(text) {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{text:?} in {:?}",
                self.text()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Whether the slave's terminal echoes.
    fn echoes(&self) -> bool {
        tcgetattr(&self.slave)
            .expect("the slave has termios")
            .local_modes
            .contains(LocalModes::ECHO)
    }
}

/// Starts `login --provider token` on a pty's slave.
fn token_login_on(home: &Home, pty: &Pty) -> tokio::process::Child {
    home.command(&["login", "--provider", "token"])
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio())
        .kill_on_drop(true)
        .spawn()
        .expect("the binary starts")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_prompt_does_not_echo() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let mut pty = Pty::open();
    assert!(pty.echoes());
    let mut child = token_login_on(&home, &pty);
    pty.wait_for("Login token: ").await;
    pty.master
        .write_all(format!("{LOGIN_TOKEN}\n").as_bytes())
        .expect("the token is typed");
    let status = tokio::time::timeout(Duration::from_secs(20), child.wait())
        .await
        .expect("the login ends")
        .expect("the binary runs");
    // Give the reader thread the last of the output.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(status.code(), Some(0), "{}", pty.text());
    assert!(!pty.text().contains(LOGIN_TOKEN), "{}", pty.text());
    assert!(!pty.text().contains(SESSION_TOKEN), "{}", pty.text());
    assert!(pty.echoes());
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));
}

/// Sends `signal` to `login --provider token` at its prompt, and checks that it exits with
/// `code`, echo back on and no `CompleteLogin` sent.
async fn signal_at_the_prompt_restores_echo(signal: rustix::process::Signal, code: i32) {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let pty = Pty::open();
    let mut child = token_login_on(&home, &pty);
    pty.wait_for("Login token: ").await;
    assert!(!pty.echoes());
    let pid = rustix::process::Pid::from_raw(
        i32::try_from(child.id().expect("the child runs")).expect("a pid"),
    )
    .expect("a non-zero pid");
    rustix::process::kill_process(pid, signal).expect("the signal is sent");
    let status = tokio::time::timeout(Duration::from_secs(20), child.wait())
        .await
        .expect("the login ends")
        .expect("the binary runs");
    assert_eq!(status.code(), Some(code), "{}", pty.text());
    assert!(pty.echoes());
    assert!(stub.authorizations("CompleteLogin").is_empty());
    assert_eq!(stored(&home, &stub), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_at_the_prompt_restores_echo() {
    signal_at_the_prompt_restores_echo(rustix::process::Signal::INT, 130).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_at_the_prompt_restores_echo() {
    signal_at_the_prompt_restores_echo(rustix::process::Signal::TERM, 143).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sigquit_at_the_prompt_restores_echo() {
    signal_at_the_prompt_restores_echo(rustix::process::Signal::QUIT, 131).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_on_the_command_line_is_refused() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    for args in [
        &["login", "--provider", "token", LOGIN_TOKEN][..],
        &["login", "--token", LOGIN_TOKEN][..],
    ] {
        let output = home.run(args).await;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
    }
    assert_eq!(stub.total(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_keychain_holds_the_token_when_its_tool_works() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    home.fake_keychain();
    let output = home
        .run_stdin(
            &["login", "--provider", "token"],
            format!("{LOGIN_TOKEN}\n").as_bytes(),
        )
        .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(home.keychain_entry().as_deref(), Some(SESSION_TOKEN));
    assert!(!home.tokens_file().exists());
    assert!(!home.tool_argv().is_empty());
    assert!(
        !home.tool_argv().contains(SESSION_TOKEN),
        "{}",
        home.tool_argv()
    );

    let output = home.run(&["projects", "list"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stub.authorizations("ListProjects"), [bearer(SESSION_TOKEN)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_keychain_the_token_is_in_a_0600_file() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home
        .run_stdin(
            &["login", "--provider", "token"],
            format!("{LOGIN_TOKEN}\n").as_bytes(),
        )
        .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        home.stored_token(&stub.origin()).as_deref(),
        Some(SESSION_TOKEN)
    );
    let mode = |path: &std::path::Path| {
        std::fs::metadata(path)
            .expect("the path exists")
            .permissions()
            .mode()
            & 0o777
    };
    let file = home.tokens_file();
    assert_eq!(mode(&file), 0o600);
    assert_eq!(
        mode(file.parent().expect("the file has a directory")),
        0o700
    );
    let file = file.display().to_string();
    assert!(
        stderr(&output)
            .lines()
            .any(|line| line.starts_with("mintswarm: warning:") && line.contains(&file)),
        "{output:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn no_command_shows_the_token() {
    for keychain in [false, true] {
        let stub = Stub::start().await;
        let home = home_for(&stub, true);
        if keychain {
            home.fake_keychain();
        }
        let mut outputs = vec![
            home.run_stdin(
                &["login", "--provider", "token"],
                format!("{LOGIN_TOKEN}\n").as_bytes(),
            )
            .await,
        ];
        for args in [
            &["projects", "list"][..],
            &["items", "get", "42"],
            &["logout"],
        ] {
            outputs.push(home.run(args).await);
        }
        for output in &outputs {
            assert_eq!(output.status.code(), Some(0), "{output:?}");
            for stream in [&output.stdout, &output.stderr] {
                let text = String::from_utf8_lossy(stream);
                for token in [SESSION_TOKEN, LOGIN_TOKEN] {
                    assert!(!text.contains(token), "{token} in {text}");
                }
            }
        }
        for token in [SESSION_TOKEN, LOGIN_TOKEN] {
            assert!(!home.tool_argv().contains(token), "{token} in the argv");
        }
        assert_eq!(stub.authorizations("GetItem"), [bearer(SESSION_TOKEN)]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_ends_the_session_and_removes_the_token() {
    for keychain in [false, true] {
        let stub = Stub::start().await;
        let home = home_for(&stub, false);
        if keychain {
            home.fake_keychain();
        }
        let login = home
            .run_stdin(
                &["login", "--provider", "token"],
                format!("{LOGIN_TOKEN}\n").as_bytes(),
            )
            .await;
        assert_eq!(login.status.code(), Some(0), "{login:?}");
        assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));
        let output = home.run(&["logout"]).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(stub.authorizations("Logout"), [bearer(SESSION_TOKEN)]);
        assert_eq!(home.stored_token(&stub.origin()), None);
        assert_eq!(home.keychain_entry(), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_after_the_session_ended_still_removes_the_token() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    home.store_token(&stub.origin(), EXPIRED_TOKEN);
    let output = home.run(&["logout"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let _: LogoutRequest = stub.single("Logout");
    assert_eq!(stub.authorizations("Logout"), [bearer(EXPIRED_TOKEN)]);
    assert_eq!(home.stored_token(&stub.origin()), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_logout_keeps_the_token() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    home.store_token(&stub.origin(), FAILING_TOKEN);
    let output = home.run(&["logout"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "UNAVAILABLE");
    assert_eq!(
        home.stored_token(&stub.origin()).as_deref(),
        Some(FAILING_TOKEN)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn logout_without_a_session_makes_no_call() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let output = home.run(&["logout"]).await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stub.total(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_session_says_to_log_in_again() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    home.store_token(&stub.origin(), EXPIRED_TOKEN);
    let output = home.run(&["projects", "list"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "UNAUTHENTICATED");
    assert!(stderr(&output).contains("mintswarm login"), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(stub.rpcs(), ["GetSession"]);
    assert_eq!(
        home.stored_token(&stub.origin()).as_deref(),
        Some(EXPIRED_TOKEN)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_comes_before_the_session_check() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    home.store_token(&stub.origin(), EXPIRED_TOKEN);
    let output = home.run(&["items", "list"]).await;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(stub::class(&output), "USAGE");
    assert_eq!(stub.total(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_carry_the_session() {
    let stub = Stub::start().await;
    let home = home_for(&stub, true);
    let anonymous = home.run(&["items", "list"]).await;
    assert_eq!(anonymous.status.code(), Some(0), "{anonymous:?}");
    home.store_token(&stub.origin(), SESSION_TOKEN);
    let signed_in = home.run(&["items", "list"]).await;
    assert_eq!(signed_in.status.code(), Some(0), "{signed_in:?}");
    assert_eq!(signed_in.stdout, anonymous.stdout);
    assert_eq!(
        stub.authorizations("ListItems"),
        [None, bearer(SESSION_TOKEN)]
    );
}

/// The loopback URI the CLI sent in its first `BeginLogin`, once the stub has it.
async fn loopback_uri(stub: &Stub) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let begin: Vec<(BeginLoginRequest, _)> = stub.requests("BeginLogin");
        if let Some((request, _)) = begin.first() {
            return request.loopback_redirect_uri.clone();
        }
        assert!(
            Instant::now() < deadline,
            "the CLI sends BeginLogin in time"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The `host:port` of a loopback URI.
fn authority(uri: &str) -> &str {
    uri.strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
        .expect("an http URI")
}

/// Sends `GET <target>` to `authority` as a browser would, and gives the answer's status, or
/// `None` when nothing accepts the connection.
async fn browse(authority: &str, target: &str) -> Option<u16> {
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

/// Runs `mintswarm login --provider <provider>` as a child with its output piped.
fn spawn_login(home: &Home, provider: &str) -> tokio::process::Child {
    home.command(&["login", "--provider", provider])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("the binary starts")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oidc_login_sends_a_127_0_0_1_listener() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let mut child = spawn_login(&home, "oidc");
    let uri = loopback_uri(&stub).await;
    let port: u16 = authority(&uri)
        .strip_prefix("127.0.0.1:")
        .and_then(|port| port.parse().ok())
        .expect("a 127.0.0.1 listener");
    assert_ne!(port, 0);
    assert_eq!(uri, format!("http://127.0.0.1:{port}/callback"));
    child.kill().await.expect("the login is stopped");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_redirect_answer_completes_through_the_listener() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let child = spawn_login(&home, "oidc");
    let uri = loopback_uri(&stub).await;
    let at = authority(&uri);
    assert_eq!(
        browse(at, &format!("/other?code={OIDC_CODE}&state={OIDC_STATE}")).await,
        Some(404)
    );
    assert_eq!(
        browse(at, &format!("/callback?code={OIDC_CODE}&state=another")).await,
        Some(400)
    );
    assert_eq!(
        browse(
            at,
            &format!("/callback?code={OIDC_CODE}&state={OIDC_STATE}")
        )
        .await,
        Some(200)
    );
    let output = child.wait_with_output().await.expect("the login ends");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        stderr(&output).contains("in a browser to sign in"),
        "{output:?}"
    );
    let complete: Vec<(CompleteLoginRequest, _)> = stub.requests("CompleteLogin");
    assert_eq!(complete.len(), 1);
    assert!(matches!(
        &complete[0].0.credentials,
        Some(Credentials::Redirect(redirect))
            if redirect.state == OIDC_STATE
                && redirect.code.as_ref().is_some_and(|code| code.value == OIDC_CODE)
    ));
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(!text.contains(OIDC_CODE), "the code in {text}");
        assert!(!text.contains(SESSION_TOKEN), "the session token in {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_answer_closes_the_listener() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let mut child = spawn_login(&home, "github");
    let uri = loopback_uri(&stub).await;
    let at = authority(&uri).to_owned();
    let deadline = Instant::now() + Duration::from_millis(900);
    while browse(&at, "/callback").await.is_some() {
        assert!(
            Instant::now() < deadline,
            "the listener closes on a device answer"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        child.try_wait().expect("the child's status").is_none(),
        "the login still polls while the listener is closed"
    );
    let output = child.wait_with_output().await.expect("the login ends");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(stub.authorizations("PollDeviceLogin").len(), 2);
    assert_eq!(stored(&home, &stub).as_deref(), Some(SESSION_TOKEN));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_callback_ends_the_login() {
    let stub = Stub::start().await;
    let home = home_for(&stub, false);
    let child = spawn_login(&home, "oidc");
    let uri = loopback_uri(&stub).await;
    let at = authority(&uri);
    assert_eq!(
        browse(at, "/callback?error=access_denied&state=another").await,
        Some(400)
    );
    assert_eq!(
        browse(
            at,
            &format!("/callback?error=access_denied&state={OIDC_STATE}")
        )
        .await,
        Some(200)
    );
    let output = child.wait_with_output().await.expect("the login ends");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "PERMISSION_DENIED");
    assert!(
        stub.requests::<CompleteLoginRequest>("CompleteLogin")
            .is_empty()
    );
    assert_eq!(stored(&home, &stub), None);
}
