//! `mintswarm-runner tool approval-record` against a scripted local GitHub serving the fixture
//! approval of `mintswarm_rules::test_fixtures::approval_record`: the tool prints the fixture's
//! record in everything code reads back, as the plane's own test checks, and refuses a changed
//! artefact, a listed number with no artefact and a package without a list; its judged-80 form
//! prints records that read back as the judged fixtures do. An edited `record.md` or `judged-record.md`
//! written to a temporary definitions directory at run time changes the record with no rebuild,
//! exactly as the renderer the plane posts with gives it, and a missing directory, a template that
//! does not parse and one that drops a line code reads back give the default, named on stderr.
//! Failures are checked by exit class and the stderr prefix, never by wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_rules::exit::{self, Outcome};
use std::collections::BTreeMap;

use mintswarm_domain::tracker::Login;
use mintswarm_rules::command::{self, PackageKind, Reading};
use mintswarm_rules::render::decision::{self, Decided, JudgedRecord, Marker, Record, Ruling};
use mintswarm_rules::render::message::Messages;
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
    assert!(!ran.stdout.contains("```"), "{}", ran.stdout);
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
            .ends_with("\n```\nApproved in the session.\n```\n"),
        "{}",
        ran.stdout
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_first_policy_flag_chooses_the_judged_form() {
    let responder = Responder::start().await;
    serve(&responder, fixture::ANALYSIS);
    let files = files(fixture::PACKAGE);
    let ran = run(
        args(&files, "approved", &["--note", "--policy"]),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.ends_with("\n```\n--policy\n```\n"),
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
async fn a_changes_request_reads_nothing_and_prints_the_planes_record() {
    let responder = Responder::start().await;
    let files = files(fixture::PACKAGE);
    let dir = TempDir::new().unwrap();
    let command = dir.path().join("changes.md");
    std::fs::write(&command, "changes\nSplit the reader from the writer.\n").unwrap();
    let ran = run(
        args(
            &files,
            "changes_requested",
            &["--answer", "71", "--command", &text(&command)],
        ),
        None,
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(responder.requests().is_empty());
    let Some(command::PackageRead::Current { sha256, .. }) = command::package(fixture::PACKAGE)
    else {
        panic!("the fixture package is current");
    };
    let entries = command::bindings(fixture::PACKAGE).unwrap();
    let approver = Login(fixture::APPROVER.to_owned());
    let expected = decision::record(
        &Messages::builtin(),
        &Record {
            kind: PackageKind::Plan,
            ruling: Ruling::ChangesRequested,
            answer: Some(71),
            approver: &approver,
            time: fixture::TIME,
            package_url: fixture::PACKAGE_URL,
            sha256: &sha256,
            entries: &entries,
            note: "Split the reader from the writer.",
        },
    )
    .unwrap()
    .text;
    assert_eq!(ran.stdout, expected);
    assert!(
        ran.stdout
            .starts_with("<!-- mintswarm: plan changes_requested -->\n"),
        "{}",
        ran.stdout
    );
    let reject = dir.path().join("reject.md");
    std::fs::write(&reject, "reject\n").unwrap();
    let ran = run(
        args(&files, "changes_requested", &["--command", &text(&reject)]),
        None,
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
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

/// A definitions directory holding the edited message templates `templates`, by name.
fn definitions(templates: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    let messages = dir.path().join("pipelines/templates/messages");
    std::fs::create_dir_all(&messages).unwrap();
    for (name, source) in templates {
        std::fs::write(messages.join(format!("{name}.md")), source).unwrap();
    }
    dir
}

/// An edited `record.md` that keeps every block code reads back and adds a line of its own.
const EDITED_RECORD: &str = "{{ markers | raw }}\n\nEdited: the {{ label }} was {{ ruling }} by \
                             {{ approver | raw }}.\n\n{{ package | raw }}\n";

/// An edited `judged-record.md` that keeps every block code reads back and adds a line of its own.
const EDITED_JUDGED: &str = "{{ markers | raw }}\nEdited: judged {{ kind }} ({{ confidence | raw \
                             }}).\n\n{{ package | raw }}\n";

/// The fixture approval as `tool approval-record` renders it, by `decision::record` with
/// `messages`.
fn fixture_record(messages: &Messages, answer: Option<u64>) -> String {
    let Some(command::PackageRead::Current { sha256, .. }) = command::package(fixture::PACKAGE)
    else {
        panic!("the fixture package is current");
    };
    let entries = command::bindings(fixture::PACKAGE).unwrap();
    let note = match command::read(fixture::COMMAND) {
        Some(Reading::Command { note, .. }) => note,
        _ => panic!("the fixture command reads"),
    };
    let approver = Login(fixture::APPROVER.to_owned());
    decision::record(
        messages,
        &Record {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer,
            approver: &approver,
            time: fixture::TIME,
            package_url: fixture::PACKAGE_URL,
            sha256: &sha256,
            entries: &entries,
            note: &note,
        },
    )
    .unwrap()
    .text
}

/// The fixture approval's arguments with `--definitions DIR`.
async fn approve_with(definitions: &Path) -> Ran {
    let responder = Responder::start().await;
    serve(&responder, fixture::ANALYSIS);
    let files = files(fixture::PACKAGE);
    let answer = fixture::COMMAND_ID.to_string();
    let command = text(&files.command);
    let definitions = text(definitions);
    run(
        args(
            &files,
            "approved",
            &[
                "--answer",
                &answer,
                "--command",
                &command,
                "--definitions",
                &definitions,
            ],
        ),
        Some(TOKEN),
        &responder.base,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_record_template_changes_the_record_as_the_plane_renders_it() {
    let dir = definitions(&[("record", EDITED_RECORD)]);
    let ran = approve_with(dir.path()).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stderr.is_empty(), "{}", ran.stderr);
    assert!(
        ran.stdout
            .contains("\nEdited: the Plan was approved by `maintainer`.\n"),
        "{}",
        ran.stdout
    );
    assert_fixture_record(&ran.stdout);
    let edited = Messages::with_overrides(BTreeMap::from([(
        "record".to_owned(),
        EDITED_RECORD.to_owned(),
    )]));
    assert_eq!(
        ran.stdout,
        fixture_record(&edited, Some(fixture::COMMAND_ID))
    );
    // Without --definitions, the default, as the plane posts it.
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
    assert_eq!(
        ran.stdout,
        fixture_record(&Messages::builtin(), Some(fixture::COMMAND_ID))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_or_missing_template_gives_the_default_named_on_stderr() {
    let default = fixture_record(&Messages::builtin(), Some(fixture::COMMAND_ID));
    let cases = [
        ("does not parse", "{% if %}"),
        ("does not render", "{{ markers | raw }}{{ nothing.here }}"),
        (
            "drops the decided line",
            "<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n\n{{ package | raw }}\n",
        ),
        (
            "drops the digest line",
            "{{ markers | raw }}\n\n- Package: elsewhere\n",
        ),
        (
            "moves the binding list",
            "{{ markers | raw }}\n\n{{ package | raw | replace(\"<!-- mintswarm: bindings\", \
             \"\\n<!-- mintswarm: bindings\") }}\n",
        ),
    ];
    for (case, source) in cases {
        let dir = definitions(&[("record", source)]);
        let ran = approve_with(dir.path()).await;
        assert_eq!(ran.code, 0, "{case}: {}", ran.stderr);
        assert_eq!(ran.stdout, default, "{case}");
        assert_eq!(ran.stderr.lines().count(), 1, "{case}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with("approval-record: ")
                && ran
                    .stderr
                    .contains("pipelines/templates/messages/record.md"),
            "{case}: {}",
            ran.stderr
        );
    }
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing");
    let ran = approve_with(&missing).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, default);
    assert_eq!(ran.stderr.lines().count(), 1, "{}", ran.stderr);
    assert!(ran.stderr.contains("missing"), "{}", ran.stderr);
    // A directory without the messages directory: the default, silently.
    let ran = approve_with(dir.path()).await;
    assert_eq!(
        (ran.stdout.as_str(), ran.stderr.as_str()),
        (default.as_str(), "")
    );
}

/// A judged-80 run over `data`, with `--definitions DIR` when given.
async fn judged(data: &str, definitions: Option<&Path>) -> Ran {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("data.json");
    std::fs::write(&path, data).unwrap();
    let mut args = vec![
        "--policy".to_owned(),
        "judged-80".to_owned(),
        "--data".to_owned(),
        text(&path),
    ];
    if let Some(definitions) = definitions {
        args.extend(["--definitions".to_owned(), text(definitions)]);
    }
    let ran = run(args, None, "http://127.0.0.1:9").await;
    drop(dir);
    ran
}

/// The judged record of `data` as `decision::judged_record` renders it with `messages`.
fn judged_record(messages: &Messages, data: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(data).unwrap();
    let field = |key: &str| value[key].as_str().unwrap();
    let kind = match field("kind") {
        "plan" => PackageKind::Plan,
        _ => PackageKind::Decomposition,
    };
    decision::judged_record(
        messages,
        &JudgedRecord {
            kind,
            keeper: field("keeper"),
            time: field("time"),
            package_url: field("package_url"),
            sha256: field("sha256"),
            confidence: field("confidence"),
            assessment_url: field("assessment_url"),
            shadow_url: value["shadow_url"].as_str(),
            exemption: value["exemption"].as_bool().unwrap(),
        },
    )
    .unwrap()
    .text
}

#[tokio::test(flavor = "multi_thread")]
async fn the_judged_form_reads_back_as_the_judged_fixtures() {
    for (data, record) in [
        (fixture::JUDGED_PLAN_DATA, fixture::JUDGED_PLAN),
        (
            fixture::JUDGED_DECOMPOSITION_DATA,
            fixture::JUDGED_DECOMPOSITION,
        ),
    ] {
        let ran = judged(data, None).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(ran.stderr.is_empty(), "{}", ran.stderr);
        assert_eq!(decision::read(&ran.stdout), decision::read(record));
        assert!(
            matches!(decision::decision_line(&ran.stdout), Decided::Read(_)),
            "{}",
            ran.stdout
        );
        assert_eq!(
            decision::decision_line(&ran.stdout),
            decision::decision_line(record)
        );
        assert_eq!(decision::bound(&ran.stdout), decision::bound(record));
        assert_eq!(ran.stdout, judged_record(&Messages::builtin(), data));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_judged_template_changes_both_judged_records() {
    let dir = definitions(&[("judged-record", EDITED_JUDGED)]);
    let edited = Messages::with_overrides(BTreeMap::from([(
        "judged-record".to_owned(),
        EDITED_JUDGED.to_owned(),
    )]));
    for (data, record, kind) in [
        (fixture::JUDGED_PLAN_DATA, fixture::JUDGED_PLAN, "plan"),
        (
            fixture::JUDGED_DECOMPOSITION_DATA,
            fixture::JUDGED_DECOMPOSITION,
            "decomposition",
        ),
    ] {
        let ran = judged(data, Some(dir.path())).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(ran.stderr.is_empty(), "{}", ran.stderr);
        assert!(
            ran.stdout.contains(&format!("\nEdited: judged {kind} (")),
            "{}",
            ran.stdout
        );
        assert_eq!(decision::read(&ran.stdout), decision::read(record));
        assert_eq!(
            decision::decision_line(&ran.stdout),
            decision::decision_line(record)
        );
        assert_eq!(decision::bound(&ran.stdout), decision::bound(record));
        assert_eq!(ran.stdout, judged_record(&edited, data));
        let broken = definitions(&[("judged-record", "{{ package | raw }}\n")]);
        let ran = judged(data, Some(broken.path())).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert_eq!(ran.stdout, judged_record(&Messages::builtin(), data));
        assert!(
            ran.stderr.starts_with("approval-record: ")
                && ran
                    .stderr
                    .contains("pipelines/templates/messages/judged-record.md"),
            "{}",
            ran.stderr
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn judged_data_that_does_not_read_exits_2() {
    let plan: serde_json::Value = serde_json::from_str(fixture::JUDGED_PLAN_DATA).unwrap();
    let with = |key: &str, value: serde_json::Value| {
        let mut data = plan.clone();
        data[key] = value;
        data.to_string()
    };
    let without = |key: &str| {
        let mut data = plan.clone();
        data.as_object_mut().unwrap().remove(key);
        data.to_string()
    };
    for data in [
        with("keeper", "".into()),
        with("time", "2026-12-08\n11:00".into()),
        with("sha256", "21C9".repeat(16).into()),
        with("sha256", "abc".into()),
        with("package_url", "https://x.invalid/a b".into()),
        with("kind", "design".into()),
        with("extra", true.into()),
        without("shadow_url"),
        without("exemption"),
        "not json".to_owned(),
    ] {
        let ran = judged(&data, None).await;
        assert_eq!(ran.code, 2, "{data}: {}", ran.stderr);
        assert!(ran.stdout.is_empty(), "{data}");
        assert!(
            ran.stderr.starts_with("approval-record: "),
            "{}",
            ran.stderr
        );
    }
    let mut args = vec!["--policy", "judged-81", "--data", "x"];
    let ran = run(
        args.iter().map(|a| (*a).to_owned()).collect(),
        None,
        "http://127.0.0.1:9",
    )
    .await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    args.truncate(2);
    let ran = run(
        args.iter().map(|a| (*a).to_owned()).collect(),
        None,
        "http://127.0.0.1:9",
    )
    .await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
}
