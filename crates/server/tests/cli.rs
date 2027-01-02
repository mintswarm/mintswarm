//! Runs the built `mintswarm-server` binary.

mod support;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use mintswarm_rules::render::message::Messages;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");

/// clap's exit code for a usage error, which it gives before a subcommand runs.
const USAGE: i32 = 2;

/// The exit code of a `serve`, `migrate`, `webhooks` or `migrate new` run that fails,
/// `ExitCode::FAILURE`.
const FAILURE: i32 = 1;

/// How long a run that refuses to start may take before it counts as hung. It measures nothing
/// about `serve`, which exits in milliseconds; it only stops a hung run from blocking the suite.
const HANG_GUARD: Duration = Duration::from_secs(30);

fn code(status: ExitStatus) -> Option<i32> {
    status.code()
}

#[test]
fn help_lists_serve_and_migrate() {
    let output = Command::new(BIN)
        .arg("--help")
        .output()
        .expect("mintswarm-server --help runs");
    assert!(output.status.success(), "--help exits 0");
    let stdout = String::from_utf8(output.stdout).expect("help text is UTF-8");
    assert!(stdout.contains("serve"), "help lists serve: {stdout}");
    assert!(stdout.contains("migrate"), "help lists migrate: {stdout}");
}

/// Every variable that overrides a key of `mintswarm.yaml`, in both forms.
const OVERRIDES: [&str; 6] = [
    "MINTSWARM_LISTEN",
    "MINTSWARM_LISTEN_FILE",
    "MINTSWARM_DATABASE_URL",
    "MINTSWARM_DATABASE_URL_FILE",
    "MINTSWARM_DATABASE_PASSWORD",
    "MINTSWARM_DATABASE_PASSWORD_FILE",
];

/// The SecretStore key the `serve` runs below are given in [`SECRET_STORE_KEY_ENV`]: the base64
/// of 32 bytes.
const SECRET_STORE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// The variable that gives the SecretStore's key, and its `_FILE` form.
const SECRET_STORE_KEY_ENV: &str = "MINTSWARM_SECRET_STORE_KEY";
const SECRET_STORE_KEY_FILE_ENV: &str = "MINTSWARM_SECRET_STORE_KEY_FILE";

/// A command for the binary run in `dir`, with none of the overrides set.
fn in_dir(dir: &std::path::Path) -> Command {
    let mut command = Command::new(BIN);
    command.current_dir(dir);
    for name in OVERRIDES {
        command.env_remove(name);
    }
    command
}

/// A loopback port nothing listens on.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    listener.local_addr().expect("bound").port()
}

/// Writes `mintswarm.yaml` in `dir` listening on `listen`, with a database nothing serves.
fn write_config(dir: &std::path::Path, listen: &str) -> std::path::PathBuf {
    let path = dir.join("mintswarm.yaml");
    let text = format!(
        "listen: {listen}\ndatabase:\n  url: postgres://mintswarm@127.0.0.1:{}/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n",
        closed_port()
    );
    std::fs::write(&path, text).expect("the settings are written");
    path
}

#[test]
fn serve_and_migrate_without_a_config_file_fail_as_a_run() {
    for subcommand in ["serve", "migrate"] {
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let output = in_dir(dir.path())
            .arg(subcommand)
            .output()
            .expect("mintswarm-server runs");
        assert_eq!(
            code(output.status),
            Some(FAILURE),
            "{subcommand} without mintswarm.yaml fails as a run, not as usage"
        );
        // Our wording, then the cause after it, whose own text is the OS's.
        let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
        let prefix = format!("mintswarm-server {subcommand}: cannot read mintswarm.yaml: ");
        let cause = stderr
            .strip_prefix(&prefix)
            .unwrap_or_else(|| panic!("{subcommand} names the file and its cause: {stderr}"));
        assert!(!cause.trim().is_empty(), "the cause is given: {stderr}");
    }
}

#[test]
fn serve_waiting_for_the_database_stops_on_sigterm() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    write_config(dir.path(), "127.0.0.1:0");
    let mut child = in_dir(dir.path())
        .arg("serve")
        .args(["--api-listen", "127.0.0.1:0"])
        .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
        .env(SECRET_STORE_KEY_ENV, SECRET_STORE_KEY)
        .env_remove(SECRET_STORE_KEY_FILE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("mintswarm-server starts");
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
    let mut first = String::new();
    stderr
        .read_line(&mut first)
        .expect("the start line is read");
    assert!(first.contains("listening on"), "{first}");
    send_signal(&child, "-TERM");
    let status =
        wait_bounded(&mut child, Duration::from_secs(5)).expect("serve stops within 5 seconds");
    assert_eq!(code(status), Some(0), "a stop exits 0");
    // The warning comes after the start lines, so the rest of stderr is read to its end.
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).expect("the rest of stderr is read");
    let warnings: Vec<&str> = rest
        .lines()
        .filter(|line| line.contains("installation.webhook_url"))
        .collect();
    assert_eq!(
        warnings.len(),
        1,
        "a loopback plane without webhook URLs warns once: {rest}"
    );
    assert!(
        warnings[0].contains("forwarding-github-webhooks-to-a-local-plane"),
        "the warning points to the forwarding instructions: {rest}"
    );
}

#[test]
fn serve_with_every_webhook_url_logs_no_webhook_warning() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let path = write_config(dir.path(), "127.0.0.1:0");
    let mut text = std::fs::read_to_string(&path).expect("the settings are read");
    text.push_str(
        "installation:\n  webhook_url:\n    bee: https://smee.io/bee\n    keeper: https://smee.io/keeper\n    envoy: https://smee.io/envoy\n",
    );
    std::fs::write(&path, text).expect("the settings are written");
    let mut child = isolated_serve(dir.path())
        .args(["--api-listen", "127.0.0.1:0"])
        .spawn()
        .expect("mintswarm-server starts");
    let lines = stderr_lines(&mut child);
    let mut seen = wait_for_lines(&lines, &["listening on", "serving the API on"]);
    stop_cleanly(&mut child);
    // The reader thread ends once serve's stderr closes, so this reads stderr to its end.
    seen.extend(lines.iter());
    assert!(
        !seen
            .iter()
            .any(|line| line.contains("installation.webhook_url")),
        "every role has a webhook URL, so serve does not warn: {seen:?}"
    );
}

/// The lines naming `installation.public_origin` that `serve` logs with `extra` appended to its
/// settings, read past the start lines and to the end of stderr after a stop.
fn public_origin_warnings(extra: &str) -> Vec<String> {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let path = write_config(dir.path(), "127.0.0.1:0");
    let mut text = std::fs::read_to_string(&path).expect("the settings are read");
    text.push_str(extra);
    std::fs::write(&path, text).expect("the settings are written");
    let mut child = isolated_serve(dir.path())
        .args(["--api-listen", "127.0.0.1:0"])
        .spawn()
        .expect("mintswarm-server starts");
    let lines = stderr_lines(&mut child);
    let mut seen = wait_for_lines(&lines, &["listening on", "serving the API on"]);
    stop_cleanly(&mut child);
    seen.extend(lines.iter());
    seen.into_iter()
        .filter(|line| line.contains("installation.public_origin"))
        .collect()
}

/// A github provider and the sign-in App's client id.
const GITHUB_SIGN_IN: &str = "providers:\n  github:\n    kind: github\n    admission:\n      logins: [octocat]\napps:\n  sign-in:\n    slug: acme\n    id: 103\n    client_id: Iv23liAcme\n";

#[test]
fn serve_warns_once_of_a_plain_http_public_origin_off_loopback() {
    let warnings = public_origin_warnings(&format!(
        "installation:\n  public_origin: http://plane.example.test\n{GITHUB_SIGN_IN}"
    ));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("https"), "{warnings:?}");
}

#[test]
fn serve_does_not_warn_of_the_default_loopback_origin() {
    let warnings = public_origin_warnings(GITHUB_SIGN_IN);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn serve_does_not_warn_of_the_origin_without_a_github_provider() {
    let warnings =
        public_origin_warnings("installation:\n  public_origin: http://plane.example.test\n");
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The webhook secret the `serve` runs below read from `MSW_WEBHOOK_SECRET`.
const SECRET: &str = "it's a secret to everybody";

/// A `serve` command run in `dir` that reads no real configuration: `HOME` is `dir`, the App
/// config variables and the overrides are removed, the webhook secret and the SecretStore key
/// are set, and `--read-timeout 1` keeps a stop within seconds.
fn isolated_serve(dir: &std::path::Path) -> Command {
    let mut command = in_dir(dir);
    command
        .env("HOME", dir)
        .env_remove("MSW_KEEPER_CONFIG")
        .env_remove("MSW_APP_CONFIG")
        .env("MSW_WEBHOOK_SECRET", SECRET)
        .env(SECRET_STORE_KEY_ENV, SECRET_STORE_KEY)
        .env_remove(SECRET_STORE_KEY_FILE_ENV)
        .args(["serve", "--read-timeout", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
}

/// A port nothing listens on, free on every address.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("0.0.0.0:0").expect("a free port");
    listener.local_addr().expect("bound").port()
}

/// Reads `child`'s stderr on a thread, sending each line as it comes.
fn stderr_lines(child: &mut Child) -> std::sync::mpsc::Receiver<String> {
    let stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
    let (lines, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stderr.lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    received
}

/// Waits up to [`HANG_GUARD`] for a line of `lines` that contains each of `wanted`, and gives
/// every line read.
fn wait_for_lines(lines: &std::sync::mpsc::Receiver<String>, wanted: &[&str]) -> Vec<String> {
    let start = Instant::now();
    let mut seen = Vec::new();
    while !wanted
        .iter()
        .all(|want| seen.iter().any(|line: &String| line.contains(want)))
    {
        let left = HANG_GUARD.saturating_sub(start.elapsed());
        match lines.recv_timeout(left) {
            Ok(line) => seen.push(line),
            Err(_) => panic!("serve did not print {wanted:?}: {seen:?}"),
        }
    }
    seen
}

/// Sends SIGTERM to `child` and checks that it exits 0 within [`HANG_GUARD`].
fn stop_cleanly(child: &mut Child) {
    send_signal(child, "-TERM");
    let status = wait_bounded(child, HANG_GUARD).expect("serve stops");
    assert_eq!(code(status), Some(0), "a stop exits 0");
}

/// A project with one code repository, under `projects:`, for `development_runner`.
const WIDGETS: &str = "projects:
  - project_id: widgets
    repositories:
      - repo_key: acme--widgets
        repo: acme/widgets
        work_branch: main
    trackers:
      - tracker_key: acme--widgets
        repo: acme/widgets
        mapping: default
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
";

/// A `github` mapping whose API is the loopback port 1, which nothing listens on and no test
/// binds, so a `serve` that holds a keeper never reaches the real GitHub API.
fn loopback_github() -> String {
    format!("github:\n  api: {CLOSED_API}\n")
}

/// A loopback API base nothing answers: port 1 is privileged, so no test binds it.
const CLOSED_API: &str = "http://127.0.0.1:1";

/// Writes `mintswarm.yaml` in `dir` listening on `listen`, with a database and a GitHub API
/// nothing serves, `extra`, and the project `widgets`, which has a code repository.
fn write_project_config(dir: &std::path::Path, listen: &str, extra: &str) -> std::path::PathBuf {
    let path = dir.join("mintswarm.yaml");
    let text = format!(
        "listen: {listen}\ndatabase:\n  url: postgres://mintswarm@127.0.0.1:{}/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n{}{extra}{WIDGETS}",
        closed_port(),
        loopback_github()
    );
    std::fs::write(&path, text).expect("the settings are written");
    path
}

/// Spawns `serve` in `dir` on its settings, its API listener on any loopback port, waits for it
/// to exit within [`HANG_GUARD`], and gives its exit code and stderr.
fn refused_serve(dir: &std::path::Path) -> (Option<i32>, String) {
    let mut child = isolated_serve(dir)
        .args(["--api-listen", "127.0.0.1:0"])
        .spawn()
        .expect("mintswarm-server starts");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let status = wait_bounded(&mut child, HANG_GUARD).expect("serve exits without hanging");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut text).expect("stderr reads");
    (code(status), text)
}

#[test]
fn serve_with_a_project_refuses_to_start_without_a_usable_keeper() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let port = free_port();
    write_project_config(dir.path(), &format!("127.0.0.1:{port}"), "");
    let (code, text) = refused_serve(dir.path());
    assert_eq!(code, Some(FAILURE), "{text}");
    let (warnings, rest) = support::split_warnings(&text);
    assert!(warnings.is_empty(), "{text}");
    assert_eq!(rest.len(), 1, "{text}");
    assert!(
        rest[0].starts_with("mintswarm-server serve: ")
            && rest[0].contains("so serve needs the keeper App")
            && rest[0].contains("apps.keeper"),
        "{text}"
    );
    assert!(!text.contains("waiting_to_open"), "{text}");
    assert!(!text.contains("listening on"), "{text}");
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens on {port}"
    );
}

/// A github login provider, under `providers:`.
const GITHUB_PROVIDER: &str = "providers:
  github:
    kind: github
    admission:
      organisations: [acme]
";

#[test]
fn serve_with_a_github_provider_and_no_sign_in_client_id_refuses_before_the_database() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let port = free_port();
    write_project_config(
        dir.path(),
        &format!("127.0.0.1:{port}"),
        &format!("{}{GITHUB_PROVIDER}", support::apps_yaml(false)),
    );
    let (code, text) = refused_serve(dir.path());
    assert_eq!(code, Some(FAILURE), "{text}");
    let (_, rest) = support::split_warnings(&text);
    assert_eq!(rest.len(), 1, "{text}");
    assert!(
        rest[0].starts_with("mintswarm-server serve: ")
            && rest[0].contains("apps.sign-in.client_id"),
        "{text}"
    );
    assert!(!text.contains("waiting_to_open"), "{text}");
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens on {port}"
    );
}

#[test]
fn serve_with_a_project_waits_for_the_database_before_binding_and_stops_on_sigterm() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let port = free_port();
    write_project_config(
        dir.path(),
        &format!("127.0.0.1:{port}"),
        &support::apps_yaml(false),
    );
    let mut child = isolated_serve(dir.path())
        .args(["--api-listen", "127.0.0.1:0"])
        .spawn()
        .expect("mintswarm-server starts");
    let lines = stderr_lines(&mut child);
    let seen = wait_for_lines(&lines, &["\"watch_log\":\"waiting_to_open\""]);
    assert!(
        !seen.iter().any(|line| line.contains("listening on")),
        "{seen:?}"
    );
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens on {port} while serve waits"
    );
    send_signal(&child, "-TERM");
    let status =
        wait_bounded(&mut child, Duration::from_secs(5)).expect("serve stops within 5 seconds");
    assert_eq!(code(status), Some(0), "a stop exits 0");
}

/// Posts a signed `ping` with the delivery id `delivery` to the keeper's path on `port`, and
/// gives the status line.
fn post_ping(port: u16, delivery: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};

    let body = br#"{"zen":"Keep it simple.","hook_id":1}"#;
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(SECRET.as_bytes()).expect("any key length");
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("serve accepts");
    write!(
        stream,
        "POST /github/webhook/keeper HTTP/1.1\r\nhost: test\r\nx-github-event: ping\r\n\
         x-github-delivery: {delivery}\r\nx-hub-signature-256: sha256={hex}\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    )
    .expect("the head is sent");
    stream.write_all(body).expect("the body is sent");
    let mut status = String::new();
    BufReader::new(stream)
        .read_line(&mut status)
        .expect("the status line reads");
    status
}

/// Runs `serve` on a free loopback port in `dir`, with `args`, posts one signed `ping` with the
/// delivery id `delivery`, and stops it cleanly.
fn serve_one_ping(dir: &std::path::Path, args: &[&std::ffi::OsStr], delivery: &str) {
    let port = free_port();
    write_config(dir, &format!("127.0.0.1:{port}"));
    let mut child = isolated_serve(dir)
        .args(["--api-listen", "127.0.0.1:0"])
        .args(args)
        .spawn()
        .expect("mintswarm-server starts");
    let lines = stderr_lines(&mut child);
    wait_for_lines(&lines, &["listening on", "serving the API on"]);
    let status = post_ping(port, delivery);
    assert!(status.contains(" 202 "), "{status}");
    stop_cleanly(&mut child);
}

#[test]
fn serve_with_log_appends_each_verified_delivery() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let log = dir.path().join("deliveries.jsonl");
    serve_one_ping(
        dir.path(),
        &["--log".as_ref(), log.as_os_str()],
        "ping-delivery",
    );
    let text = std::fs::read_to_string(&log).expect("the log is written");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let line = lines[0];
    let value: serde_json::Value = serde_json::from_str(line).expect("the line is JSON");
    assert_eq!(value["delivery"], "ping-delivery", "{line}");
    assert_eq!(value["event"], "ping", "{line}");
    let positions: Vec<usize> = [
        "received_at",
        "delivery",
        "event",
        "action",
        "installation",
        "repository",
        "payload",
    ]
    .iter()
    .map(|key| {
        line.find(&format!("\"{key}\":"))
            .unwrap_or_else(|| panic!("{key} is in {line}"))
    })
    .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "the keys are in the README's order: {line}"
    );
}

#[test]
fn serve_without_log_writes_nothing() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    serve_one_ping(dir.path(), &[], "ping-delivery");
    let names: Vec<std::ffi::OsString> = std::fs::read_dir(dir.path())
        .expect("the directory reads")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(names, ["mintswarm.yaml"], "only the settings are there");
}

#[test]
fn serve_with_a_log_in_a_missing_directory_fails_before_listening() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let port = free_port();
    write_config(dir.path(), &format!("127.0.0.1:{port}"));
    let log = dir.path().join("missing").join("deliveries.jsonl");
    let mut child = isolated_serve(dir.path())
        .args(["--api-listen", "127.0.0.1:0", "--log"])
        .arg(&log)
        .spawn()
        .expect("mintswarm-server starts");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let status = wait_bounded(&mut child, HANG_GUARD).expect("serve exits without hanging");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut text).expect("stderr reads");
    assert_eq!(code(status), Some(FAILURE), "{text}");
    assert!(!text.contains("listening on"), "{text}");
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens on {port}"
    );
    assert!(!log.exists(), "no log is created");
}

#[test]
fn serve_refuses_to_start_when_the_secret_store_key_cannot_be_read() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let port = free_port();
    write_config(dir.path(), &format!("127.0.0.1:{port}"));
    let mut child = isolated_serve(dir.path())
        .env_remove(SECRET_STORE_KEY_ENV)
        .args(["--api-listen", "127.0.0.1:0"])
        .spawn()
        .expect("mintswarm-server starts");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let status = wait_bounded(&mut child, HANG_GUARD).expect("serve exits without hanging");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut text).expect("stderr reads");
    assert_eq!(code(status), Some(FAILURE), "{text}");
    let (warnings, rest) = support::split_warnings(&text);
    assert!(
        warnings
            .iter()
            .all(|warning| warning["target"] == "mintswarm_github::key_store"),
        "{text}"
    );
    assert_eq!(rest.len(), 1, "{text}");
    assert!(
        rest[0].starts_with("mintswarm-server serve: ") && rest[0].contains("secret_store.key"),
        "{text}"
    );
    assert!(!text.contains("listening on"), "{text}");
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "nothing listens on {port}"
    );
}

/// Runs `serve` in a fresh directory with a loopback `listen`, the secret set and `args`, and
/// gives its exit code and stderr, once it exits within [`HANG_GUARD`].
fn serve_with(args: &[&str]) -> (Option<i32>, String) {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    write_config(dir.path(), "127.0.0.1:0");
    let mut child = in_dir(dir.path())
        .arg("serve")
        .args(args)
        .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
        .env(SECRET_STORE_KEY_ENV, SECRET_STORE_KEY)
        .env_remove(SECRET_STORE_KEY_FILE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("mintswarm-server starts");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let status = wait_bounded(&mut child, HANG_GUARD).expect("serve exits without hanging");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut text).expect("stderr reads");
    (code(status), text)
}

#[test]
fn serve_refuses_zero_or_unlimited_retention_at_start() {
    for (args, expected) in [
        (["--retention-age", "0s"], FAILURE),
        (["--retention-events", "0"], FAILURE),
        (["--retention-events", "unlimited"], USAGE),
    ] {
        let (code, stderr) = serve_with(&args);
        assert_eq!(code, Some(expected), "{args:?}: {stderr}");
        assert!(!stderr.contains("listening on"), "{args:?}: {stderr}");
    }
}

#[test]
fn serve_refuses_an_age_without_a_known_unit_as_usage() {
    for age in ["7é", "7", "d", "7w"] {
        let (code, stderr) = serve_with(&["--retention-age", age]);
        assert_eq!(code, Some(USAGE), "{age}: {stderr}");
        assert!(!stderr.contains("panicked"), "{age}: {stderr}");
    }
}

#[test]
fn serve_help_lists_the_watch_options_and_one_config() {
    let help = stdout_of(&["serve", "--help"]);
    for wanted in [
        "--api-listen",
        "--self-login",
        "--retention-age",
        "--retention-events",
        "[default: 7d]",
        "[default: 10000]",
        "--config",
        "--log",
    ] {
        assert!(help.contains(wanted), "serve --help lists {wanted}: {help}");
    }
    assert_eq!(help.matches("--config").count(), 1, "{help}");
    assert!(!help.contains("--database"), "{help}");
}

fn stdout_of(args: &[&str]) -> String {
    let output = Command::new(BIN)
        .args(args)
        .output()
        .expect("mintswarm-server runs");
    assert!(output.status.success(), "{args:?} exits 0");
    String::from_utf8(output.stdout).expect("help text is UTF-8")
}

#[test]
fn help_lists_webhooks() {
    let stdout = stdout_of(&["--help"]);
    assert!(stdout.contains("webhooks"), "help lists webhooks: {stdout}");
}

#[test]
fn webhooks_help_lists_listen_and_log() {
    let stdout = stdout_of(&["webhooks", "--help"]);
    for option in [
        "--listen",
        "--log",
        "--secret-env",
        "--key-store",
        "--max-in-flight",
        "--max-queued",
        "--read-timeout",
    ] {
        assert!(
            stdout.contains(option),
            "webhooks help lists {option}: {stdout}"
        );
    }
}

#[test]
fn webhooks_without_a_secret_fails_before_creating_the_log() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let log = dir.path().join("deliveries.jsonl");
    let status = Command::new(BIN)
        .args(["webhooks", "--listen", "127.0.0.1:0", "--log"])
        .arg(&log)
        .env_remove("MSW_WEBHOOK_SECRET")
        .status()
        .expect("mintswarm-server runs");
    assert_eq!(
        code(status),
        Some(FAILURE),
        "webhooks without a secret fails as a run, not as usage"
    );
    assert!(!log.exists(), "the log is not created");
}

#[test]
fn webhooks_key_store_needs_service_and_account() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let log = dir.path().join("deliveries.jsonl");
    let status = Command::new(BIN)
        .args([
            "webhooks",
            "--listen",
            "127.0.0.1:0",
            "--key-store",
            "file",
            "--log",
        ])
        .arg(&log)
        .env_remove("MSW_WEBHOOK_SECRET")
        .status()
        .expect("mintswarm-server runs");
    assert_eq!(code(status), Some(USAGE), "--key-store alone is refused");
    assert!(!log.exists(), "the log is not created");
}

#[test]
fn webhooks_secret_env_conflicts_with_key_store() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let log = dir.path().join("deliveries.jsonl");
    let status = Command::new(BIN)
        .args([
            "webhooks",
            "--listen",
            "127.0.0.1:0",
            "--secret-env",
            "MSW_WEBHOOK_SECRET",
            "--key-store",
            "file",
            "--key-service",
            "mintswarm",
            "--key-account",
            "webhook",
            "--log",
        ])
        .arg(&log)
        .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
        .status()
        .expect("mintswarm-server runs");
    assert_eq!(
        code(status),
        Some(USAGE),
        "--secret-env with --key-store is refused"
    );
    assert!(!log.exists(), "the log is not created");
}

#[test]
fn webhooks_limits_must_be_at_least_one() {
    for option in ["--max-in-flight", "--max-queued", "--read-timeout"] {
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let log = dir.path().join("deliveries.jsonl");
        let status = Command::new(BIN)
            .args(["webhooks", "--listen", "127.0.0.1:0", option, "0", "--log"])
            .arg(&log)
            .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
            .status()
            .expect("mintswarm-server runs");
        assert_eq!(code(status), Some(USAGE), "{option} 0 is refused");
        assert!(!log.exists(), "the log is not created");
    }
}

#[test]
fn webhooks_exits_zero_on_sigterm_and_sigint() {
    for signal in ["-TERM", "-INT"] {
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let log = dir.path().join("deliveries.jsonl");
        let mut child = Command::new(BIN)
            .args(["webhooks", "--listen", "127.0.0.1:0", "--log"])
            .arg(&log)
            .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("mintswarm-server starts");
        let mut stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
        let mut first = String::new();
        stderr
            .read_line(&mut first)
            .expect("the start line is read");
        assert!(log.exists(), "the log is open once it listens");
        let killed = Command::new("kill")
            .arg(signal)
            .arg(child.id().to_string())
            .status()
            .expect("kill runs");
        assert!(killed.success(), "the signal {signal} is sent");
        let status = child.wait().expect("mintswarm-server exits");
        assert_eq!(code(status), Some(0), "{signal} stops it cleanly");
    }
}

/// Sends `signal` to `child` with `kill`.
fn send_signal(child: &Child, signal: &str) {
    let killed = Command::new("kill")
        .arg(signal)
        .arg(child.id().to_string())
        .status()
        .expect("kill runs");
    assert!(killed.success(), "the signal {signal} is sent");
}

/// Waits up to `bound` for `child` to exit, and kills it if it has not.
fn wait_bounded(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let start = Instant::now();
    while start.elapsed() < bound {
        if let Some(status) = child.try_wait().expect("the child can be polled") {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[test]
fn webhooks_a_second_signal_ends_a_stop_held_by_a_stalled_connection() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let log = dir.path().join("deliveries.jsonl");
    // The default read timeout gives a 20-second stop deadline, longer than the bound below.
    let mut child = Command::new(BIN)
        .args(["webhooks", "--listen", "127.0.0.1:0", "--log"])
        .arg(&log)
        .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("mintswarm-server starts");
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr is piped"));
    let mut first = String::new();
    stderr
        .read_line(&mut first)
        .expect("the start line is read");
    // The start line is ours: "... listening on http://<addr>/github/webhook, ...".
    let addr = first
        .split("http://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .expect("the start line gives the address")
        .to_owned();
    let mut stalled = TcpStream::connect(&addr).expect("the receiver accepts");
    stalled
        .write_all(b"POST /github/webhook HTTP/1.1\r\n")
        .expect("the partial head is sent");
    std::thread::sleep(Duration::from_millis(200));

    send_signal(&child, "-TERM");
    let mut stopping = String::new();
    stderr
        .read_line(&mut stopping)
        .expect("the stopping line is read");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().expect("the child can be polled").is_none(),
        "the stalled connection holds the stop"
    );
    send_signal(&child, "-INT");
    let status = wait_bounded(&mut child, Duration::from_secs(10))
        .expect("the second signal ends the stop before the deadline");
    assert_eq!(code(status), Some(0), "a forced stop still exits 0");
    drop(stalled);
}

/// The seconds since the Unix epoch now.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_secs()
}

/// Runs `migrate new <name> --tree <tree>`.
fn migrate_new(name: &str, tree: &std::path::Path) -> std::process::Output {
    Command::new(BIN)
        .args(["migrate", "new", name, "--tree"])
        .arg(tree)
        .output()
        .expect("mintswarm-server runs")
}

/// The path `migrate new` printed, after checking it exited 0.
fn created_path(output: &std::process::Output) -> std::path::PathBuf {
    assert!(output.status.success(), "migrate new exits 0: {output:?}");
    let stdout = String::from_utf8(output.stdout.clone()).expect("the path is UTF-8");
    std::path::PathBuf::from(stdout.trim_end())
}

#[test]
fn migrate_help_lists_new() {
    let stdout = stdout_of(&["migrate", "--help"]);
    assert!(stdout.contains("new"), "migrate help lists new: {stdout}");
}

#[test]
fn migrate_help_lists_down() {
    let stdout = stdout_of(&["migrate", "--help"]);
    assert!(stdout.contains("down"), "migrate help lists down: {stdout}");
}

#[test]
fn serve_and_migrate_help_list_strict_code_floors() {
    for command in ["serve", "migrate"] {
        let help = stdout_of(&[command, "--help"]);
        assert!(
            help.contains("--strict-code-floors"),
            "{command} --help lists --strict-code-floors: {help}"
        );
    }
    let migrate = stdout_of(&["migrate", "--help"]);
    assert!(
        migrate.contains("source_repository"),
        "migrate --help says bare migrate uses source_repository: {migrate}"
    );
}

#[test]
fn migrate_down_without_a_target_is_a_usage_error() {
    let output = Command::new(BIN)
        .args(["migrate", "down"])
        .output()
        .expect("mintswarm-server runs");
    assert_eq!(code(output.status), Some(USAGE), "{output:?}");
}

#[test]
fn migrate_down_without_a_config_file_fails_as_a_run() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let output = in_dir(dir.path())
        .args(["migrate", "down", "--to", "20260101000000"])
        .output()
        .expect("mintswarm-server runs");
    assert_eq!(code(output.status), Some(FAILURE), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    assert!(
        stderr.starts_with("mintswarm-server migrate down: cannot read mintswarm.yaml: "),
        "{stderr}"
    );
}

#[test]
fn migrate_new_names_the_file_for_the_utc_second() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let before = mintswarm_core::migrations::version_of(unix_now());
    let created = created_path(&migrate_new("add_jobs", dir.path()));
    let after = mintswarm_core::migrations::version_of(unix_now());
    assert!(created.is_file(), "{} is created", created.display());
    assert_eq!(
        created.parent(),
        Some(dir.path().join("mintswarm/migrations").as_path())
    );
    let file_name = created
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the file name is UTF-8");
    let version = file_name
        .strip_suffix("_add_jobs.up.sql")
        .expect("the file is <version>_add_jobs.up.sql");
    assert!(
        before.as_str() <= version && version <= after.as_str(),
        "{before} <= {version} <= {after}"
    );
}

#[test]
fn migrate_new_twice_gives_two_files_and_keeps_the_first() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let first = created_path(&migrate_new("same", dir.path()));
    std::fs::write(&first, "CREATE TABLE a ();\n").expect("the first file is written");
    let second = created_path(&migrate_new("same", dir.path()));
    assert_ne!(first, second, "the second run uses another second");
    assert!(second.is_file(), "{} is created", second.display());
    assert_eq!(
        std::fs::read(&first).expect("the first file reads"),
        b"CREATE TABLE a ();\n"
    );
}

#[test]
fn migrate_new_refuses_an_invalid_name() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let output = migrate_new("bad-name", dir.path());
    assert_eq!(code(output.status), Some(FAILURE), "an invalid name fails");
    assert!(!dir.path().join("mintswarm").exists(), "nothing is created");
}

#[test]
fn migrate_new_refuses_a_tree_whose_parent_is_missing() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let parent = dir.path().join("missing");
    let output = migrate_new("add_jobs", &parent.join("migrations"));
    assert_eq!(code(output.status), Some(FAILURE), "a missing parent fails");
    let stderr = String::from_utf8(output.stderr).expect("the error is UTF-8");
    assert!(
        stderr.contains(&parent.display().to_string()),
        "the error names the missing folder: {stderr}"
    );
    assert!(!parent.exists(), "nothing is created");
}

#[test]
fn approvals_commands_prints_render_commands() {
    use mintswarm_rules::command::PackageKind;
    for (context, kind) in [
        ("plan", PackageKind::Plan),
        ("design", PackageKind::Design),
        ("decomposition", PackageKind::Decomposition),
    ] {
        let output = Command::new(BIN)
            .args(["approvals", "commands", context])
            .output()
            .expect("approvals commands runs");
        assert!(output.status.success(), "{context}: {:?}", output.status);
        assert_eq!(
            String::from_utf8(output.stdout).expect("UTF-8"),
            mintswarm_rules::render::commands(&Messages::builtin(), kind)
                .expect("the default renders")
                .text,
            "{context}"
        );
        assert!(output.stderr.is_empty(), "{context}");
    }
    for context in ["none", "triage", ""] {
        let output = Command::new(BIN)
            .args(["approvals", "commands", context])
            .output()
            .expect("approvals commands runs");
        assert_eq!(code(output.status), Some(USAGE), "{context:?}");
        assert!(output.stdout.is_empty(), "{context:?}");
    }
}

/// `approvals commands plan --definitions DIR`: its stdout and stderr, after it exited 0.
fn commands_with(definitions: &std::path::Path) -> (String, String) {
    let output = Command::new(BIN)
        .args(["approvals", "commands", "plan", "--definitions"])
        .arg(definitions)
        .output()
        .expect("approvals commands runs");
    assert!(output.status.success(), "{:?}", output.status);
    (
        String::from_utf8(output.stdout).expect("UTF-8"),
        String::from_utf8(output.stderr).expect("UTF-8"),
    )
}

/// The Commands section of a plan with the default templates.
fn default_commands() -> String {
    mintswarm_rules::render::commands(
        &Messages::builtin(),
        mintswarm_rules::command::PackageKind::Plan,
    )
    .expect("the default renders")
    .text
}

#[test]
fn approvals_commands_reads_an_edited_template_at_each_call() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    // No messages directory: the default, silently.
    assert_eq!(
        commands_with(dir.path()),
        (default_commands(), String::new())
    );
    let messages = dir.path().join("pipelines/templates/messages");
    std::fs::create_dir_all(&messages).expect("the directory");
    let edited = messages.join("commands.md");
    std::fs::write(
        &edited,
        "{% for command in commands %}* {{ command.word | raw }} ({{ kind }})\n{% endfor %}",
    )
    .expect("written");
    let (stdout, stderr) = commands_with(dir.path());
    assert_eq!(
        stdout,
        "* approve (plan)\n* changes (plan)\n* reject (plan)\n* help (plan)\n"
    );
    assert!(stderr.is_empty(), "{stderr}");
    // A template that does not parse, and one that does not render: the default, named.
    for broken in ["{% for %}", "{{ missing.value }}"] {
        std::fs::write(&edited, broken).expect("written");
        let (stdout, stderr) = commands_with(dir.path());
        assert_eq!(stdout, default_commands(), "{broken}");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(
            stderr.starts_with("mintswarm-server approvals: ")
                && stderr.contains("pipelines/templates/messages/commands.md"),
            "{stderr}"
        );
    }
    // A definitions directory that is missing: the default, named.
    let (stdout, stderr) = commands_with(&dir.path().join("missing"));
    assert_eq!(stdout, default_commands());
    assert!(stderr.contains("missing"), "{stderr}");
}

#[test]
fn approvals_refuses_with_exit_2_before_the_database() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let config = write_config(dir.path(), "127.0.0.1:0");
    let config = config.to_str().expect("a UTF-8 path");
    for args in [
        // No number at all.
        vec!["approvals", "--config", config, "--repo", "acme/widgets"],
        // No repository.
        vec!["approvals", "--config", config, "7"],
        // `commands` with planning arguments.
        vec!["approvals", "--repo", "acme/widgets", "commands", "plan"],
        vec!["approvals", "7", "commands", "plan"],
        // A zero number.
        vec![
            "approvals",
            "--config",
            config,
            "--repo",
            "acme/widgets",
            "0",
        ],
        vec![
            "approvals",
            "--config",
            config,
            "--repo",
            "acme/widgets",
            "--pr",
            "0",
        ],
        // A repository no project names.
        vec![
            "approvals",
            "--config",
            config,
            "--repo",
            "acme/widgets",
            "7",
            "--pr",
            "8",
        ],
    ] {
        let output = in_dir(dir.path())
            .args(&args)
            .output()
            .expect("approvals runs");
        assert_eq!(code(output.status), Some(USAGE), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

/// The `--` options a help text lists, each once.
fn long_options(help: &str) -> std::collections::BTreeSet<String> {
    help.split_whitespace()
        .filter_map(|word| {
            let word = word.trim_start_matches(|c: char| c != '-');
            let option: String = word
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            (option.len() > 2 && option.starts_with("--")).then_some(option)
        })
        .collect()
}

#[test]
fn check_run_takes_no_actions_option() {
    let help = stdout_of(&["check-run", "--help"]);
    let listed = long_options(&help);
    let wanted: std::collections::BTreeSet<String> = [
        "--repo",
        "--name",
        "--state",
        "--sha",
        "--title",
        "--summary-file",
        "--text-file",
        "--external-id",
        "--details-url",
        "--annotations-file",
        "--config",
        "--project-setup",
        "--help",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(listed, wanted, "{help}");

    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let output = in_dir(dir.path())
        .args([
            "check-run",
            "--repo",
            "acme/widgets",
            "7",
            "--name",
            "cla",
            "--state",
            "success",
            "--summary-file",
            "summary.md",
            "--actions",
            "rerun",
        ])
        .output()
        .expect("check-run runs");
    assert_eq!(code(output.status), Some(USAGE));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.starts_with("mintswarm-server check-run: "),
        "a usage error, not the command's own refusal: {stderr}"
    );
}

/// A `secret set` command run in `dir`, with `dir` as its home and none of the overrides or the
/// key-store configs set.
fn secret_set(dir: &std::path::Path) -> Command {
    let mut command = in_dir(dir);
    command
        .env("HOME", dir)
        .env_remove("MSW_KEEPER_CONFIG")
        .env_remove("MSW_APP_CONFIG")
        .env_remove(SECRET_STORE_KEY_FILE_ENV)
        .args(["secret", "set"])
        .stdin(Stdio::null());
    command
}

/// A marker that the value files below hold, which no output may show.
const VALUE_MARKER: &str = "secret-set-value-marker-0123456789";

#[test]
fn secret_set_refuses_an_unreadable_file() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    write_config(dir.path(), "127.0.0.1:0");
    let missing = dir.path().join("no-such-key.pem");
    let output = secret_set(dir.path())
        .env(SECRET_STORE_KEY_ENV, SECRET_STORE_KEY)
        .arg("bee-private-key")
        .arg("--from-file")
        .arg(&missing)
        .output()
        .expect("secret set runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(code(output.status), Some(USAGE), "{stderr}");
    assert!(output.stdout.is_empty(), "nothing on stdout");
    let (_, rest) = support::split_warnings(&stderr);
    assert!(
        rest.iter()
            .any(|line| line.starts_with("mintswarm-server secret set: ")
                && line.contains(&missing.display().to_string())),
        "{stderr}"
    );
}

#[test]
fn secret_set_refuses_an_unreadable_store_key() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    write_config(dir.path(), "127.0.0.1:0");
    let value = dir.path().join("key.pem");
    std::fs::write(&value, VALUE_MARKER).expect("the value file is written");
    let output = secret_set(dir.path())
        .env_remove(SECRET_STORE_KEY_ENV)
        .arg("bee-private-key")
        .arg("--from-file")
        .arg(&value)
        .output()
        .expect("secret set runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(code(output.status), Some(USAGE), "{stderr}");
    let (warnings, rest) = support::split_warnings(&stderr);
    assert!(
        warnings
            .iter()
            .all(|warning| warning["target"] == "mintswarm_github::key_store"),
        "{stderr}"
    );
    assert_eq!(rest.len(), 1, "{stderr}");
    assert!(
        rest[0].starts_with("mintswarm-server secret set: ")
            && rest[0].contains("secret_store.key"),
        "{stderr}"
    );
    assert!(!stderr.contains(VALUE_MARKER), "{stderr}");
    assert!(!stdout.contains(VALUE_MARKER), "{stdout}");
}

#[test]
fn secret_set_refuses_an_empty_name_before_reading_anything() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    write_config(dir.path(), "127.0.0.1:0");
    let value = dir.path().join("key.pem");
    std::fs::write(&value, VALUE_MARKER).expect("the value file is written");
    let run = |name: &str| {
        secret_set(dir.path())
            .env(SECRET_STORE_KEY_ENV, SECRET_STORE_KEY)
            .arg(name)
            .arg("--from-file")
            .arg(&value)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("secret set starts")
    };

    let mut empty = run("");
    let status = wait_bounded(&mut empty, HANG_GUARD).expect("secret set exits without hanging");
    let output = empty.wait_with_output().expect("the output reads");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(code(status), Some(USAGE), "{stderr}");
    assert!(
        !stderr
            .lines()
            .any(|line| line.starts_with("mintswarm-server secret set: ")),
        "a usage error, not the command's own refusal: {stderr}"
    );

    // The same command with a name gets as far as the database nothing serves.
    let mut named = run("bee-private-key");
    let status = wait_bounded(&mut named, HANG_GUARD).expect("secret set exits without hanging");
    let output = named.wait_with_output().expect("the output reads");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(code(status), Some(FAILURE), "{stderr}");
    assert!(!stderr.contains(VALUE_MARKER), "{stderr}");
}

/// A project setup naming `acme/widgets` as its tracking tracker and code repository: the
/// `--setup` of the keeper commands that read one before their records.
const WIDGETS_SETUP: &str = "project: widgets
repositories:
  - { repo_key: code, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: own, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
  settings: { repo: acme/widgets, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: own
";

#[test]
fn every_keeper_command_without_record_options_is_refused_before_github() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let write = |name: &str, text: &str| {
        std::fs::write(dir.path().join(name), text).expect("the file is written");
    };
    write("setup.yaml", WIDGETS_SETUP);
    write("body.md", "A body.\n");
    write(
        "review.md",
        "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\nfindings: []\n---\n# Review\n",
    );
    write(
        "analysis.md",
        "---\nstatus: complete\nartefact: analysis\nquestions: []\nreason: \"\"\n\
         split: {proposed: true, reason: components, components: [core, docs], finding: two components}\n\
         size: {value: S, reasons: [\"one component\"]}\nshort_title: One Change\n\
         glossary: {terms: [], remove: []}\n---\n# Analysis\n",
    );
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let record = "https://github.com/acme/widgets/issues/7#issuecomment-1";
    let repo = ["--repo", "acme/widgets"];
    let commands: Vec<Vec<&str>> = vec![
        vec!["label", "add", "7", "cla"],
        vec!["label", "remove", "7", "cla"],
        vec!["pr", "snapshot", "7"],
        vec!["pr", "close", "7"],
        vec!["pr", "reopen", "7"],
        vec![
            "review",
            "post",
            "--head",
            sha,
            "--base",
            sha,
            "--setup",
            "setup.yaml",
            "--review",
            "review.md",
            "--body-file",
            "body.md",
            "7",
        ],
        vec![
            "check-run",
            "--name",
            "cla",
            "--state",
            "success",
            "--summary-file",
            "body.md",
            "7",
        ],
        vec!["request-review", "--base", sha, "7"],
        vec!["workflow-runs", "approve", "--head", sha, "7"],
        vec![
            "reclassify",
            "split",
            "--setup",
            "setup.yaml",
            "--base",
            sha,
            "--analysis",
            "analysis.md",
            "--analysis-artefact",
            "1",
            "7",
        ],
        vec![
            "reclassify",
            "check-parent",
            "--setup",
            "setup.yaml",
            "--base",
            sha,
            "7",
        ],
        vec![
            "tool",
            "land",
            "--setup",
            "setup.yaml",
            "--base",
            sha,
            "--sha",
            sha,
            "--issue",
            "7",
            "8",
        ],
        vec![
            "tool",
            "close-issue",
            "--setup",
            "setup.yaml",
            "--record-url",
            record,
            "--superseded-by",
            "9",
            "7",
        ],
        vec!["tool", "settle-threads", "--issue", "7", "8"],
        vec![
            "tool",
            "tag-release",
            "--setup",
            "setup.yaml",
            "--commit",
            sha,
            "--issue",
            "7",
            "--record-url",
            record,
            "v0.1.0",
        ],
        vec!["comment", "--issue", "7", "--body-file", "body.md"],
        vec!["assign", "7", "needs_input"],
        vec!["release", "7", "needs_input"],
    ];
    let wanted = mintswarm_server::records::RecordError::Missing.to_string();
    for command in commands {
        let what = command.join(" ");
        // No keeper config is under this HOME, so no token could be minted for a request.
        let output = in_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .args(&command)
            .args(repo)
            .output()
            .expect("the command runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(code(output.status), Some(USAGE), "{what}: {stderr}");
        assert!(output.stdout.is_empty(), "{what}");
        assert!(
            stderr.ends_with(&format!(": {wanted}\n")),
            "{what}: {stderr}"
        );
    }
}

#[test]
fn file_tickets_without_config_or_with_project_setup_is_refused_before_github() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    std::fs::write(dir.path().join("setup.yaml"), WIDGETS_SETUP).expect("the file is written");
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let record = "https://github.com/acme/widgets/issues/7#issuecomment-1";
    let command = [
        "tool",
        "file-tickets",
        "--repo",
        "acme/widgets",
        "--setup",
        "setup.yaml",
        "--base",
        sha,
        "--record-url",
        record,
        "7",
    ];
    for extra in [&[][..], &["--project-setup", "setup.yaml"][..]] {
        let what = extra.join(" ");
        // No keeper config is under this HOME, so no token could be minted for a request.
        let output = in_dir(dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .args(command)
            .args(extra)
            .output()
            .expect("the command runs");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(code(output.status), Some(USAGE), "{what}: {stderr}");
        assert!(output.stdout.is_empty(), "{what}");
        assert!(
            stderr.ends_with(
                ": tool file-tickets takes --config, the plane's settings, whose database \
                 stores its facts, and not --project-setup\n"
            ),
            "{what}: {stderr}"
        );
    }
}
