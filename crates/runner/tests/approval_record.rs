//! `mintswarm-runner tool approval-record` against a scripted local GitHub serving the fixture
//! approval of `mintswarm_rules::test_fixtures::approval_record`: the tool prints the fixture's
//! record in everything code reads back, as the plane's own test checks, and refuses a changed
//! artefact, a listed number with no artefact and a package without a list. Failures are checked
//! by exit class and the stderr prefix, never by wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_rules::exit::{self, Outcome};
use mintswarm_rules::render::decision::{self, Decided, Marker, Ruling};
use mintswarm_rules::test_fixtures::approval_record as fixture;
use mintswarm_runner::tool::approval_record;
use tempfile::TempDir;

const TOKEN: &str = "ghs_appr0valRec0rdT0ken";

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

async fn run(args: Vec<String>, token: Option<&str>, base: &str) -> Ran {
    let token = token.map(OsString::from);
    let base = base.to_owned();
    tokio::task::spawn_blocking(move || {
        let argv: Vec<OsString> = args.into_iter().map(OsString::from).collect();
        let env = |name: &str| match name {
            "MSW_TOKEN" => token.clone(),
            _ => None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome: Outcome = approval_record::run(&argv, &env, &base, &mut out, &mut err);
        Ran {
            code: exit::code(&outcome),
            stdout: String::from_utf8(out).unwrap(),
            stderr: String::from_utf8(err).unwrap(),
        }
    })
    .await
    .unwrap()
}

/// The package and command files in a directory of their own.
struct Files {
    _dir: TempDir,
    package: PathBuf,
    command: PathBuf,
}

fn files(package: &str) -> Files {
    let dir = TempDir::new().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let package = write("package.md", package);
    let command = write("command.md", fixture::COMMAND);
    Files {
        _dir: dir,
        package,
        command,
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// The fixture's facts, with `ruling`, then `extra`.
fn args(files: &Files, ruling: &str, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = [
        "--repo",
        fixture::REPO,
        "--issue",
        &fixture::ISSUE.to_string(),
        "--package",
        &text(&files.package),
        "--package-url",
        fixture::PACKAGE_URL,
        "--ruling",
        ruling,
        "--approver",
        fixture::APPROVER,
        "--time",
        fixture::TIME,
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    args
}

/// GitHub's answer to reading an artefact holding `body`.
fn read_reply(body: &str) -> String {
    serde_json::json!({ "artifact": { "name": "artefact", "body": body } }).to_string()
}

/// Scripts the reads of the fixture's entries in list order, `analysis` served as given.
fn serve(responder: &Responder, analysis: &str) {
    responder.reply(200, read_reply(fixture::PLAN));
    responder.reply(200, read_reply(analysis));
    responder.reply(200, read_reply(fixture::DECISION));
}

fn read_paths(responder: &Responder) -> Vec<String> {
    responder
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

/// That `body` is the fixture's record in everything code reads: its markers, its decision line
/// and what it binds. Its wording is not compared.
fn assert_fixture_record(body: &str) {
    assert_eq!(decision::read(body), decision::read(fixture::RECORD));
    assert!(
        matches!(decision::decision_line(body), Decided::Read(_)),
        "{body}"
    );
    assert_eq!(
        decision::decision_line(body),
        decision::decision_line(fixture::RECORD)
    );
    assert!(decision::bound(body).is_some(), "{body}");
    assert_eq!(decision::bound(body), decision::bound(fixture::RECORD));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tool_prints_the_fixture_record() {
    let responder = Responder::start().await;
    serve(&responder, fixture::ANALYSIS);
    let files = files(fixture::PACKAGE);
    let answer = fixture::COMMAND_ID.to_string();
    let command = text(&files.command);
    let ran = run(
        args(
            &files,
            "approved",
            &["--answer", &answer, "--command", &command],
        ),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_fixture_record(&ran.stdout);
    assert_eq!(
        read_paths(&responder),
        [
            "GET /repos/o/r/issues/7/artifacts/2",
            "GET /repos/o/r/issues/7/artifacts/1",
            "GET /repos/o/r/issues/7/artifacts/3",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn line_ending_variants_are_recorded() {
    let responder = Responder::start().await;
    serve(&responder, &fixture::ANALYSIS.replace('\n', "\r\n"));
    let files = files(fixture::PACKAGE);
    let ran = run(args(&files, "approved", &[]), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_artefact_exits_1_with_no_record() {
    let responder = Responder::start().await;
    serve(&responder, &fixture::ANALYSIS.replace("One", "Two"));
    let files = files(fixture::PACKAGE);
    let ran = run(args(&files, "approved", &[]), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 1, "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    assert!(
        ran.stderr.starts_with("approval-record: "),
        "{}",
        ran.stderr
    );
    assert_eq!(ran.stderr.lines().count(), 1, "{}", ran.stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listed_number_with_no_artefact_exits_1() {
    let responder = Responder::start().await;
    responder.reply(200, read_reply(fixture::PLAN));
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let files = files(fixture::PACKAGE);
    let ran = run(args(&files, "approved", &[]), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 1, "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    assert!(
        ran.stderr.starts_with("approval-record: "),
        "{}",
        ran.stderr
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_package_without_a_list_is_not_approved() {
    let responder = Responder::start().await;
    let unlisted: String = fixture::PACKAGE
        .lines()
        .enumerate()
        .filter(|(index, _)| !(2..=6).contains(index))
        .map(|(_, line)| format!("{line}\n"))
        .collect();
    let files = files(&unlisted);
    let ran = run(args(&files, "approved", &[]), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_without_an_answer_answers_no_command() {
    let responder = Responder::start().await;
    serve(&responder, fixture::ANALYSIS);
    let files = files(fixture::PACKAGE);
    let ran = run(args(&files, "approved", &[]), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        decision::read(&ran.stdout),
        Some(Marker::Decision {
            kind: mintswarm_rules::command::PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: None,
        })
    );
    assert!(ran.stdout.ends_with("Note: none.\n"), "{}", ran.stdout);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_note_is_taken_as_given() {
    let responder = Responder::start().await;
    serve(&responder, fixture::ANALYSIS);
    let files = files(fixture::PACKAGE);
    let ran = run(
        args(&files, "approved", &["--note", "Approved in the session."]),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout
            .ends_with("Note:\n\n```\nApproved in the session.\n```\n"),
        "{}",
        ran.stdout
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reject_reads_nothing_and_needs_no_token() {
    let responder = Responder::start().await;
    let files = files(fixture::PACKAGE);
    let ran = run(args(&files, "rejected", &[]), None, &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(responder.requests().is_empty());
    assert!(
        ran.stdout
            .starts_with("<!-- mintswarm: plan rejected -->\n"),
        "{}",
        ran.stdout
    );
    assert_eq!(
        decision::bound(&ran.stdout).and_then(|bound| bound.decision_number()),
        Some(fixture::DECISION_NUMBER)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_errors_and_a_missing_token_send_nothing() {
    let responder = Responder::start().await;
    let files = files(fixture::PACKAGE);
    let command = text(&files.command);
    for (extra, ruling, token) in [
        (
            vec!["--note", "x", "--command", command.as_str()],
            "approved",
            Some(TOKEN),
        ),
        (vec!["--command", command.as_str()], "rejected", Some(TOKEN)),
        (vec![], "maybe", Some(TOKEN)),
        (vec![], "approved", None),
    ] {
        let ran = run(args(&files, ruling, &extra), token, &responder.base).await;
        assert_eq!(ran.code, 2, "{extra:?} {ruling}: {}", ran.stderr);
        assert!(ran.stdout.is_empty());
        assert!(
            ran.stderr.starts_with("approval-record: "),
            "{}",
            ran.stderr
        );
    }
    assert!(responder.requests().is_empty());
}
