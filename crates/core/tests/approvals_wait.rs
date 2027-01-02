//! The approval wait on `FakeTracker`: a package delivery opens it from the lifecycle window,
//! and a hand-set `plan approved` with no record is judged by its label's sender or set back,
//! in field and labels mode. An unowned issue's wait assigns its root code owners at the work
//! branch's head, any person with write access approves it, and an approve the no-owner refusal
//! answered is judged again.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use mintswarm_config::{
    AWAITING_APPROVAL, Action, ActionTable, ActionTrust, NONE, PLAN_APPROVED, PLANNING, People,
    StateOption, StateSettings, StatusMode, Trust,
};
use mintswarm_core::approvals::evaluate::evaluate;
use mintswarm_core::approvals::judge::Refusal;
use mintswarm_core::approvals::trigger::{ApprovalCause, Sender};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::tracker::{FakeCall, FakeTracker, FakeWrite};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::records::Json;
use mintswarm_domain::tracker::{
    Artifact, AssignmentReason, Comment, Issue, IssueType, LabelSetter, Login, RepoRole, SetBy,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::AssignedEvent;
use mintswarm_proto::job::v1;
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{self, Marker, PENDING_DECISION, Record, Ruling};
use mintswarm_rules::render::message::{Messages, Reason};
use serde_json::Value;

const REPO: &str = "mintswarm/mintswarm";
const BOT: &str = "bee[bot]";
const KEEPER: &str = "keeper[bot]";
const MAINTAINER: &str = "maintainer";
const COLLEAGUE: &str = "colleague";
/// The main artefact's body on every issue, whatever the package's kind.
const MAIN_BODY: &str = "# Main\n";
/// The sha256 of [`MAIN_BODY`], the digest every package binds.
const SHA: &str = "3f81d490fecff0e6614b0e887b18b80cca52a9c51b6ddbb8557d4d416fabc909";
const IN_PROGRESS: &str = "In progress";
const IN_REVIEW: &str = "In review";
/// The name of the set-back reason when who set `plan approved` cannot be read.
const UNREAD_SENDER: &str = "UnreadSender";
/// The name of the set-back reason when a command decides before the label.
const COMMAND_FIRST: &str = "CommandFirst";

/// The main artefact's number on every issue: the plan, design or decomposition.
const MAIN_ARTIFACT: u64 = 2;
/// The decision artefact's number on every issue.
const DECISION_ARTIFACT: u64 = 3;
/// The package comment's id.
const PACKAGE: u64 = 10;
/// The shadow record comment's id.
const SHADOW: u64 = 9;
/// The command comment's id.
const COMMAND: u64 = 11;
/// A record comment's id.
const RECORD: u64 = 12;

/// `tracker.state.options` of `.mintswarm/config.yaml`, in its order, with their statuses.
const OPTIONS: [(&str, Option<&str>); 13] = [
    ("none", None),
    ("queued", Some("Todo")),
    ("blocked", Some("Todo")),
    ("analysing", Some(IN_PROGRESS)),
    ("designing", Some(IN_PROGRESS)),
    ("planning", Some(IN_PROGRESS)),
    ("awaiting approval", Some(IN_REVIEW)),
    ("plan approved", Some(IN_PROGRESS)),
    ("implementing", Some(IN_PROGRESS)),
    ("in review", Some(IN_REVIEW)),
    ("awaiting merge", Some(IN_REVIEW)),
    ("escalated", Some(IN_REVIEW)),
    ("done", Some("Done")),
];

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn labels_source() -> FieldSource {
    FieldSource::Labels {
        label: "msw-state:{option}".to_owned(),
    }
}

/// The settings with `source`, every approval row trusting the issue's owner.
fn settings(source: &FieldSource) -> Settings {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: vec![Login(KEEPER.to_owned())],
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(MAINTAINER.to_owned())],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: source.clone(),
            status: StatusMode::IssueStatus,
            options: OPTIONS
                .iter()
                .map(|(name, status)| StateOption {
                    name: (*name).to_owned(),
                    status: status.map(str::to_owned),
                })
                .collect(),
        },
        actions: ActionTable::default()
            .with(Action::ApprovePlan, owner.clone())
            .with(Action::ApproveDesign, owner.clone())
            .with(Action::ApproveDecomposition, owner),
        commands_since: None,
        sources: Default::default(),
    }
}

/// The status of the option `value`.
fn status_of(value: &str) -> Option<&'static str> {
    OPTIONS
        .iter()
        .find(|(name, _)| *name == value)
        .and_then(|(_, status)| *status)
}

fn time(minute: u32) -> String {
    format!("2026-11-24T10:{minute:02}:00Z")
}

fn comment_url(number: u64, id: u64) -> String {
    format!("https://github.com/{REPO}/issues/{number}#issuecomment-{id}")
}

fn artifact_url(number: u64, artifact: u64) -> String {
    format!("https://github.com/{REPO}/issues/{number}/artifacts/{artifact}")
}

/// A comment on `number`, by `login`, at `minute`.
fn comment_on(id: u64, number: u64, login: &str, minute: u32, body: &str) -> Comment {
    Comment {
        id,
        author: Login(login.to_owned()),
        author_is_bot: login.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: time(minute),
        updated_at: time(minute),
        url: comment_url(number, id),
    }
}

/// The binding list of a `kind` package: its main artefact and, for a plan, the decision
/// artefact as seeded.
fn entries(kind: PackageKind) -> Vec<BindingEntry> {
    let mut entries = vec![BindingEntry {
        kind: kind.artefact_kind(),
        sha256: SHA.to_owned(),
        number: MAIN_ARTIFACT,
    }];
    if kind == PackageKind::Plan {
        entries.push(BindingEntry {
            kind: ArtefactKind::Decision,
            sha256: digest(canonical(&decision_body()).as_bytes()),
            number: DECISION_ARTIFACT,
        });
    }
    entries
}

/// The current package of `kind` on `number` at minute 1, with its binding list; a plan's
/// carries a Mode line linking the decision artefact and the shadow record.
fn package(number: u64, kind: PackageKind) -> Comment {
    let mut body = format!(
        "{}\n{}\n{}\n",
        kind.marker(),
        kind.digest_line(SHA),
        binding_list(&entries(kind))
    );
    if kind == PackageKind::Plan {
        body.push_str(&format!(
            "- **Mode `shadow`:** decision **human**, `judged_decision` **auto** \
             ([decision]({}), [shadow record]({})).\n",
            artifact_url(number, DECISION_ARTIFACT),
            comment_url(number, SHADOW)
        ));
    }
    comment_on(PACKAGE, number, BOT, 1, &body)
}

/// A package of `kind` on `number` without a well-formed digest line, so not current.
fn not_current(number: u64, kind: PackageKind) -> Comment {
    comment_on(
        PACKAGE,
        number,
        BOT,
        1,
        &format!("{}\nno digest\n", kind.marker()),
    )
}

/// A decision artefact in the disk form.
fn decision_body() -> String {
    let tree = Json::Object(vec![
        (
            "tool".to_owned(),
            Json::String("mintswarm-approval-decision".to_owned()),
        ),
        ("version".to_owned(), Json::Int(3)),
        ("decision".to_owned(), Json::String("human".to_owned())),
        ("reasons".to_owned(), Json::Array(Vec::new())),
    ]);
    json::to_file_text(&tree, Style::DISK)
}

/// The issue `number`, labelled `mintswarm` and filed by the maintainer.
fn issue_record(number: u64) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login(MAINTAINER.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// A fake holding `issue` at `value` in `source`, its status the value's, with the shadow
/// record, the main and decision artefacts, one assignment by an own login, the given `package`, and
/// the maintainer and colleague with write access.
fn seeded(
    issue: Issue,
    value: &str,
    source: &FieldSource,
    package: Option<Comment>,
) -> FakeTracker {
    let number = issue.number.clone();
    let fake = FakeTracker::new(Login(BOT.to_owned()))
        .with_own_logins(vec![Login(BOT.to_owned()), Login(KEEPER.to_owned())]);
    fake.add_issue(issue);
    fake.put_field(&number, source.clone(), value);
    if let Some(status) = status_of(value) {
        fake.put_status(&number, status);
    }
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.set_role(Login(COLLEAGUE.to_owned()), RepoRole::Write);
    fake.set_now("2026-11-24T11:00:00Z");
    fake.add_comment(
        &number,
        comment_on(
            SHADOW,
            number.0,
            BOT,
            0,
            &format!("## Shadow record\n\n{PENDING_DECISION}\n- **Reason:** none\n"),
        ),
    );
    fake.add_artifact(
        &number,
        MAIN_ARTIFACT,
        Artifact {
            name: "Main".to_owned(),
            body: MAIN_BODY.to_owned(),
        },
    );
    fake.add_artifact(
        &number,
        DECISION_ARTIFACT,
        Artifact {
            name: "Plan approval decision".to_owned(),
            body: decision_body(),
        },
    );
    if let Some(package) = package {
        fake.add_comment(&number, package);
    }
    fake.seed_assignment(
        &number,
        AssignedEvent {
            assignee: Login("reviewer".to_owned()),
            actor: Some(Login(BOT.to_owned())),
            assigner: Some(Login(BOT.to_owned())),
            app: None,
            created_at: Some(time(0)),
            id: Some(1),
        },
    );
    fake
}

/// A trusted issue `number` at `value` in `source` with a current `kind` package.
fn issue(number: u64, value: &str, kind: PackageKind, source: &FieldSource) -> FakeTracker {
    seeded(
        issue_record(number),
        value,
        source,
        Some(package(number, kind)),
    )
}

/// Has `login` set the trusted label of issue `number`; `None` when who set it is unknown.
fn label_set_by(fake: &FakeTracker, number: u64, login: Option<&str>) {
    fake.put_label_setter(
        &IssueNumber(number),
        "mintswarm",
        login.map_or(SetBy::Unknown, |login| {
            SetBy::Known(LabelSetter {
                login: Login(login.to_owned()),
                bot: login.ends_with("[bot]"),
            })
        }),
    );
}

fn add(fake: &FakeTracker, number: u64, id: u64, login: &str, minute: u32, body: &str) {
    fake.add_comment(
        &IssueNumber(number),
        comment_on(id, number, login, minute, body),
    );
}

/// The record of a `kind` decision ruled `ruling` on `number`'s package, answering `answer`,
/// by the maintainer at `minute`.
fn record_body(
    number: u64,
    kind: PackageKind,
    ruling: Ruling,
    answer: Option<u64>,
    minute: u32,
) -> String {
    let approver = Login(MAINTAINER.to_owned());
    decision::record(
        &Messages::builtin(),
        &Record {
            kind,
            ruling,
            answer,
            approver: &approver,
            time: &time(minute),
            package_url: &comment_url(number, PACKAGE),
            sha256: SHA,
            entries: &entries(kind),
            note: "",
        },
    )
    .expect("the default renders")
    .text
}

/// The set-back of `package` for the reason named `reason`, as the plane posts it.
fn set_back_body(package: u64, reason: &str) -> String {
    decision::set_back(&Messages::builtin(), package, &Reason::new(reason))
        .expect("the default renders")
        .text
}

/// The refusal of command `answer` for the reason named `reason`, as the plane posts it.
fn refusal_body(answer: u64, reason: &str) -> String {
    decision::refusal(&Messages::builtin(), answer, &Reason::new(reason))
        .expect("the default renders")
        .text
}

/// The plane's record of a `kind` decision ruled `ruling`, with no answer line, at minute 6.
fn add_record(fake: &FakeTracker, number: u64, kind: PackageKind, ruling: Ruling) {
    add(
        fake,
        number,
        RECORD,
        BOT,
        6,
        &record_body(number, kind, ruling, None, 2),
    );
}

async fn run(
    fake: &FakeTracker,
    number: u64,
    source: &FieldSource,
    cause: ApprovalCause,
    label: Option<&Sender>,
) -> Value {
    run_at(fake, number, source, cause, label, None).await
}

/// [`run`] with `work_branch` as the base an unowned issue's root code owners are read at.
async fn run_at(
    fake: &FakeTracker,
    number: u64,
    source: &FieldSource,
    cause: ApprovalCause,
    label: Option<&Sender>,
    work_branch: Option<&BranchName>,
) -> Value {
    evaluate(
        fake,
        &MemoryBlobs::new(),
        &settings(source),
        work_branch,
        IssueNumber(number),
        cause,
        label,
    )
    .await
}

fn sender(login: &str, minute: u32) -> Sender {
    Sender {
        login: Login(login.to_owned()),
        is_bot: login.ends_with("[bot]"),
        at: time(minute),
    }
}

fn set_field(number: u64, source: &FieldSource, value: &str) -> FakeWrite {
    FakeWrite::SetField {
        issue: IssueNumber(number),
        field: source.clone(),
        option: Some(value.to_owned()),
    }
}

fn set_status(number: u64, status: &str) -> FakeWrite {
    FakeWrite::SetStatus {
        issue: IssueNumber(number),
        status: status.to_owned(),
    }
}

fn assign(number: u64, reason: AssignmentReason) -> FakeWrite {
    FakeWrite::Assign {
        issue: IssueNumber(number),
        logins: vec![Login(MAINTAINER.to_owned())],
        reason,
    }
}

fn set_back_post(number: u64, package: u64, reason: &str) -> FakeWrite {
    FakeWrite::PostComment {
        issue: IssueNumber(number),
        body: set_back_body(package, reason),
    }
}

fn reason_of(kind: PackageKind) -> AssignmentReason {
    match kind {
        PackageKind::Plan => AssignmentReason::Plan,
        PackageKind::Design => AssignmentReason::Design,
        PackageKind::Decomposition => AssignmentReason::Decomposition,
    }
}

/// The bodies of the comments among `writes`.
fn posts(writes: &[FakeWrite]) -> Vec<String> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. } => Some(body.clone()),
            _ => None,
        })
        .collect()
}

/// The set-back answers among `writes`, each with its package.
fn set_backs(writes: &[FakeWrite]) -> Vec<(u64, String)> {
    posts(writes)
        .into_iter()
        .filter_map(|body| match decision::read(&body) {
            Some(Marker::SetBack(id)) => Some((id, body)),
            _ => None,
        })
        .collect()
}

/// The decision records among `writes`.
fn records(writes: &[FakeWrite]) -> Vec<String> {
    posts(writes)
        .into_iter()
        .filter(|body| matches!(decision::read(body), Some(Marker::Decision { .. })))
        .collect()
}

fn is_assign(write: &FakeWrite) -> bool {
    matches!(write, FakeWrite::Assign { .. })
}

fn is_set_field(write: &FakeWrite) -> bool {
    matches!(write, FakeWrite::SetField { .. })
}

/// The kinds of `writes`, by name.
fn kinds(writes: &[FakeWrite]) -> Vec<&'static str> {
    writes
        .iter()
        .map(|write| match write {
            FakeWrite::SetField { .. } => "SetField",
            FakeWrite::SetStatus { .. } => "SetStatus",
            FakeWrite::PostComment { .. } => "PostComment",
            FakeWrite::Assign { .. } => "Assign",
            FakeWrite::Release { .. } => "Release",
            FakeWrite::React { .. } => "React",
            FakeWrite::EditComment { .. } => "EditComment",
            FakeWrite::UpdateArtifact { .. } => "UpdateArtifact",
            FakeWrite::ResolveThread { .. } => "ResolveThread",
            FakeWrite::ApproveReview { .. } => "ApproveReview",
            FakeWrite::RequestReview { .. } => "RequestReview",
            FakeWrite::Merge { .. } => "Merge",
            FakeWrite::CreateIssue { .. } => "CreateIssue",
            FakeWrite::CreateItem { .. } => "CreateItem",
            FakeWrite::AddLabels { .. } => "AddLabels",
            FakeWrite::SetIssueType { .. } => "SetIssueType",
            FakeWrite::LinkSubItem { .. } => "LinkSubItem",
            FakeWrite::LinkBlockedBy { .. } => "LinkBlockedBy",
            FakeWrite::SetIssueState { .. } => "SetIssueState",
            FakeWrite::RewriteIssueBody { .. } => "RewriteIssueBody",
        })
        .collect()
}

fn key<'a>(tree: &'a Json, name: &str) -> Option<&'a Json> {
    let Json::Object(entries) = tree else {
        return None;
    };
    entries.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

// Opening the wait.

#[tokio::test]
async fn a_package_delivery_opens_the_wait_from_the_lifecycle_window() {
    let source = field_source();
    for value in ["analysing", "designing", PLANNING] {
        for kind in PackageKind::ALL {
            let fake = issue(20, value, kind, &source);
            let line = run(&fake, 20, &source, ApprovalCause::Opened, None).await;
            assert_eq!(
                fake.writes(),
                [
                    set_field(20, &source, AWAITING_APPROVAL),
                    set_status(20, IN_REVIEW),
                    assign(20, reason_of(kind)),
                ],
                "{value} {kind:?}: {line}"
            );
            assert_eq!(fake.permission_reads(), 0, "{value} {kind:?}");
            assert_eq!(line["outcome"], "judged", "{line}");
            assert_eq!(line["state"], value, "{line}");
            assert_eq!(line["event"], Value::Null, "{line}");
        }
    }
}

#[tokio::test]
async fn outside_the_window_a_package_delivery_opens_nothing() {
    let source = field_source();
    for value in [NONE, "queued", "blocked", "implementing", "done"] {
        let fake = issue(21, value, PackageKind::Plan, &source);
        let line = run(&fake, 21, &source, ApprovalCause::Opened, None).await;
        let writes = fake.writes();
        assert!(!writes.iter().any(is_set_field), "{value}: {line}");
        assert!(!writes.iter().any(is_assign), "{value}: {line}");
    }

    // An approved plan record after the package lets `plan approved` stand.
    let fake = issue(21, PLAN_APPROVED, PackageKind::Plan, &source);
    add_record(&fake, 21, PackageKind::Plan, Ruling::Approved);
    let line = run(&fake, 21, &source, ApprovalCause::Opened, None).await;
    let writes = fake.writes();
    assert!(!writes.iter().any(is_set_field), "{line}");
    assert!(!writes.iter().any(is_assign), "{line}");

    // Only a package delivery opens the wait.
    let fake = issue(21, PLANNING, PackageKind::Plan, &source);
    let line = run(&fake, 21, &source, ApprovalCause::Triggered, None).await;
    let writes = fake.writes();
    assert!(!writes.iter().any(is_set_field), "{line}");
    assert!(!writes.iter().any(is_assign), "{line}");
}

#[tokio::test]
async fn a_package_on_an_issue_already_awaiting_finishes_its_opening() {
    let source = field_source();
    let fake = issue(21, AWAITING_APPROVAL, PackageKind::Plan, &source);
    fake.put_status(&IssueNumber(21), IN_PROGRESS);
    let line = run(&fake, 21, &source, ApprovalCause::Opened, None).await;
    assert_eq!(
        fake.writes(),
        [
            set_status(21, IN_REVIEW),
            assign(21, AssignmentReason::Plan)
        ],
        "{line}"
    );
    assert_eq!(line["outcome"], "judged", "{line}");

    // No other delivery does.
    let fake = issue(21, AWAITING_APPROVAL, PackageKind::Plan, &source);
    let line = run(&fake, 21, &source, ApprovalCause::Triggered, None).await;
    assert!(fake.writes().is_empty(), "{line}");
}

#[tokio::test]
async fn a_not_current_package_opens_nothing() {
    let source = field_source();
    let fake = seeded(
        issue_record(22),
        PLANNING,
        &source,
        Some(not_current(22, PackageKind::Plan)),
    );
    let line = run(&fake, 22, &source, ApprovalCause::Opened, None).await;
    assert!(fake.writes().is_empty(), "{line}");
}

#[tokio::test]
async fn a_decided_package_opens_nothing() {
    let source = field_source();
    let fake = issue(23, PLANNING, PackageKind::Design, &source);
    add_record(&fake, 23, PackageKind::Design, Ruling::Approved);
    let line = run(&fake, 23, &source, ApprovalCause::Opened, None).await;
    let writes = fake.writes();
    assert!(
        !writes.contains(&set_field(23, &source, AWAITING_APPROVAL)),
        "{line}"
    );
    assert!(!writes.iter().any(is_assign), "{line}");
    assert!(set_backs(&writes).is_empty(), "{line}");
}

#[tokio::test]
async fn an_opening_without_an_owner_sets_the_value_only() {
    let source = field_source();
    let mut record = issue_record(24);
    record.author = Login("filer[bot]".to_owned());
    record.author_is_bot = true;
    let fake = seeded(
        record,
        PLANNING,
        &source,
        Some(package(24, PackageKind::Plan)),
    );
    label_set_by(&fake, 24, Some(MAINTAINER));
    let line = run(&fake, 24, &source, ApprovalCause::Opened, None).await;
    assert_eq!(
        fake.writes(),
        [
            set_field(24, &source, AWAITING_APPROVAL),
            set_status(24, IN_REVIEW),
        ],
        "{line}"
    );
    assert!(
        line["detail"]
            .as_str()
            .unwrap()
            .contains("no owner to assign"),
        "{line}"
    );
}

#[tokio::test]
async fn an_opening_already_awaiting_still_assigns() {
    let source = field_source();
    let fake = issue(25, PLANNING, PackageKind::Plan, &source);
    fake.script_field_changes(
        &IssueNumber(25),
        source.clone(),
        vec![Some(AWAITING_APPROVAL.to_owned())],
    );
    let line = run(&fake, 25, &source, ApprovalCause::Opened, None).await;
    let writes = fake.writes();
    assert!(!writes.iter().any(is_set_field), "{line}");
    assert!(
        writes.contains(&assign(25, AssignmentReason::Plan)),
        "{line}"
    );
    assert_eq!(line["outcome"], "judged", "{line}");
}

#[tokio::test]
async fn a_deferred_opening_assigns_no_one() {
    let source = field_source();
    let fake = issue(26, PLANNING, PackageKind::Plan, &source);
    fake.script_field_changes(
        &IssueNumber(26),
        source.clone(),
        vec![Some("queued".to_owned())],
    );
    let line = run(&fake, 26, &source, ApprovalCause::Opened, None).await;
    let writes = fake.writes();
    assert!(!writes.iter().any(is_set_field), "{line}");
    assert!(!writes.iter().any(is_assign), "{line}");
    assert_eq!(line["outcome"], "deferred", "{line}");
}

#[tokio::test]
async fn a_package_on_an_untrusted_issue_sets_nothing_and_assigns_no_one() {
    let source = field_source();
    let mut record = issue_record(27);
    record.labels = Vec::new();
    record.author = Login("stranger".to_owned());
    let fake = seeded(
        record,
        PLANNING,
        &source,
        Some(package(27, PackageKind::Plan)),
    );
    let line = run(&fake, 27, &source, ApprovalCause::Opened, None).await;
    assert!(fake.writes().is_empty(), "{line}");
}

#[tokio::test]
async fn who_set_the_label_decides_an_opening_and_the_issues_author_does_not() {
    let source = field_source();
    for (author, setter, opens) in [
        ("stranger", Some(MAINTAINER), true),
        (MAINTAINER, Some("stranger"), false),
        (MAINTAINER, None, false),
    ] {
        let mut record = issue_record(28);
        record.author = Login(author.to_owned());
        let fake = seeded(
            record,
            PLANNING,
            &source,
            Some(package(28, PackageKind::Plan)),
        );
        label_set_by(&fake, 28, setter);
        let line = run(&fake, 28, &source, ApprovalCause::Opened, None).await;
        assert_eq!(
            fake.writes()
                .contains(&set_field(28, &source, AWAITING_APPROVAL)),
            opens,
            "by {author}, labelled by {setter:?}: {line}"
        );
        assert_eq!(fake.writes().is_empty(), !opens, "{line}");
    }
}

#[tokio::test]
async fn a_failed_read_of_who_set_the_label_fails_the_evaluation() {
    let source = field_source();
    let fake = issue(29, PLANNING, PackageKind::Plan, &source);
    fake.fail_next_call(FakeCall::ReadLabelSetters);
    let line = run(&fake, 29, &source, ApprovalCause::Opened, None).await;
    assert_eq!(line["outcome"], "failed", "{line}");
    assert!(fake.writes().is_empty(), "{line}");
}

// Field mode.

#[tokio::test]
async fn field_mode_sets_a_hand_set_value_back_once() {
    let source = field_source();
    let fake = issue(30, PLAN_APPROVED, PackageKind::Plan, &source);
    fake.put_status(&IssueNumber(30), IN_PROGRESS);
    let line = run(&fake, 30, &source, ApprovalCause::Triggered, None).await;
    assert_eq!(
        fake.writes(),
        [
            set_back_post(30, PACKAGE, UNREAD_SENDER),
            set_field(30, &source, AWAITING_APPROVAL),
            set_status(30, IN_REVIEW),
        ],
        "{line}"
    );
    assert_eq!(line["event"], Value::Null, "{line}");
    assert_eq!(line["outcome"], "judged", "{line}");

    // A second evaluation writes nothing.
    let first = fake.writes();
    let line = run(&fake, 30, &source, ApprovalCause::Triggered, None).await;
    assert_eq!(fake.writes(), first, "{line}");

    // Set by hand again: the value goes back, with no second answer.
    fake.put_field(&IssueNumber(30), source.clone(), PLAN_APPROVED);
    let line = run(&fake, 30, &source, ApprovalCause::Triggered, None).await;
    let writes = fake.writes();
    assert_eq!(
        writes[first.len()..],
        [set_field(30, &source, AWAITING_APPROVAL)],
        "{line}"
    );
    assert_eq!(set_backs(&writes).len(), 1, "{line}");
}

#[tokio::test]
async fn field_mode_sets_back_without_a_current_package() {
    let source = field_source();
    for package in [None, Some(not_current(31, PackageKind::Plan))] {
        let fake = seeded(issue_record(31), PLAN_APPROVED, &source, package.clone());
        let line = run(&fake, 31, &source, ApprovalCause::Triggered, None).await;
        let writes = fake.writes();
        assert!(
            writes.contains(&set_field(31, &source, AWAITING_APPROVAL)),
            "{package:?}: {line}"
        );
        assert!(posts(&writes).is_empty(), "{package:?}: {line}");
    }
}

#[tokio::test]
async fn field_mode_sets_back_under_an_opened_cause() {
    let source = field_source();
    let fake = issue(32, PLAN_APPROVED, PackageKind::Plan, &source);
    let line = run(&fake, 32, &source, ApprovalCause::Opened, None).await;
    assert_eq!(
        fake.writes(),
        [
            set_back_post(32, PACKAGE, UNREAD_SENDER),
            set_field(32, &source, AWAITING_APPROVAL),
            set_status(32, IN_REVIEW),
            assign(32, AssignmentReason::Plan),
        ],
        "{line}"
    );
}

#[tokio::test]
async fn field_mode_judges_an_approve_after_a_hand_set_value() {
    let source = field_source();
    let fake = issue(33, PLAN_APPROVED, PackageKind::Plan, &source);
    add(&fake, 33, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 33, &source, ApprovalCause::Triggered, None).await;
    let writes = fake.writes();
    assert_eq!(
        posts(&writes),
        [
            set_back_body(PACKAGE, UNREAD_SENDER),
            record_body(33, PackageKind::Plan, Ruling::Approved, Some(COMMAND), 5),
        ],
        "{line}"
    );
    assert_eq!(
        fake.field(&IssueNumber(33), &source).as_deref(),
        Some(PLAN_APPROVED)
    );
    assert_eq!(line["event"], v1::Event::Approved.as_str_name(), "{line}");
    assert_eq!(line["outcome"], "judged", "{line}");
}

#[tokio::test]
async fn field_mode_leaves_a_recorded_approval_alone() {
    let source = field_source();
    let fake = issue(34, PLAN_APPROVED, PackageKind::Plan, &source);
    add_record(&fake, 34, PackageKind::Plan, Ruling::Approved);
    let line = run(&fake, 34, &source, ApprovalCause::Triggered, None).await;
    let writes = fake.writes();
    assert!(
        !writes.contains(&set_field(34, &source, AWAITING_APPROVAL)),
        "{line}"
    );
    assert!(!writes.iter().any(is_assign), "{line}");
    assert!(set_backs(&writes).is_empty(), "{line}");
}

// Labels mode.

#[tokio::test]
async fn labels_mode_records_the_owners_label() {
    let source = labels_source();
    let fake = issue(40, PLAN_APPROVED, PackageKind::Plan, &source);
    fake.put_status(&IssueNumber(40), IN_REVIEW);
    let owner = sender(MAINTAINER, 5);
    let line = run(&fake, 40, &source, ApprovalCause::Triggered, Some(&owner)).await;
    let writes = fake.writes();
    assert_eq!(
        kinds(&writes),
        [
            "PostComment",
            "SetStatus",
            "Release",
            "EditComment",
            "UpdateArtifact"
        ],
        "{line}"
    );
    let expected = record_body(40, PackageKind::Plan, Ruling::Approved, None, 5);
    assert_eq!(
        writes[0],
        FakeWrite::PostComment {
            issue: IssueNumber(40),
            body: expected.clone(),
        }
    );
    assert_eq!(
        decision::read(&expected),
        Some(Marker::Decision {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: None,
        })
    );
    assert_eq!(writes[1], set_status(40, IN_PROGRESS));
    let FakeWrite::EditComment { comment, .. } = &writes[3] else {
        panic!("no shadow edit");
    };
    assert_eq!(*comment, SHADOW);
    let body = fake
        .artifact(&IssueNumber(40), DECISION_ARTIFACT)
        .unwrap()
        .body;
    let tree = json::read(&body).unwrap();
    let maintainer = key(&tree, "maintainer").unwrap();
    assert_eq!(
        key(maintainer, "approver"),
        Some(&Json::String(MAINTAINER.to_owned()))
    );
    assert_eq!(key(maintainer, "time"), Some(&Json::String(time(5))));
    assert_eq!(line["event"], v1::Event::Approved.as_str_name(), "{line}");
    assert_eq!(line["outcome"], "judged", "{line}");
}

#[tokio::test]
async fn labels_mode_resolves_both_labels() {
    let source = labels_source();
    let fake = issue(41, AWAITING_APPROVAL, PackageKind::Plan, &source);
    fake.put_conflict(
        &IssueNumber(41),
        source.clone(),
        &[PLAN_APPROVED, AWAITING_APPROVAL],
    );
    let owner = sender(MAINTAINER, 5);
    let line = run(&fake, 41, &source, ApprovalCause::Triggered, Some(&owner)).await;
    let writes = fake.writes();
    assert_eq!(records(&writes).len(), 1, "{line}");
    assert_eq!(
        writes
            .iter()
            .filter(|write| is_set_field(write))
            .collect::<Vec<_>>(),
        [&set_field(41, &source, PLAN_APPROVED)],
        "{line}"
    );
    assert_eq!(line["state"], PLAN_APPROVED, "{line}");

    // A colleague's label is set back.
    let fake = issue(42, AWAITING_APPROVAL, PackageKind::Plan, &source);
    fake.put_conflict(
        &IssueNumber(42),
        source.clone(),
        &[PLAN_APPROVED, AWAITING_APPROVAL],
    );
    let colleague = sender(COLLEAGUE, 5);
    let line = run(
        &fake,
        42,
        &source,
        ApprovalCause::Triggered,
        Some(&colleague),
    )
    .await;
    let writes = fake.writes();
    assert_eq!(set_backs(&writes).len(), 1, "{line}");
    assert!(
        writes.contains(&set_field(42, &source, AWAITING_APPROVAL)),
        "{line}"
    );
    assert!(records(&writes).is_empty(), "{line}");
}

#[tokio::test]
async fn labels_mode_sets_back_anyone_elses_label() {
    let source = labels_source();
    let cases: Vec<(Sender, bool, &str)> = vec![
        (sender(COLLEAGUE, 5), false, "NotOwner"),
        (sender("helper[bot]", 5), false, "Bot"),
        (sender(KEEPER, 5), false, "Bot"),
        (sender(MAINTAINER, 5), true, "NoWriteAccess"),
        (sender(MAINTAINER, 0), false, "Predates"),
        (sender(MAINTAINER, 1), false, "Predates"),
    ];
    // The flag marks the owner who can only read the repository.
    for (label, read_only, reason) in cases {
        let fake = issue(43, PLAN_APPROVED, PackageKind::Plan, &source);
        if read_only {
            fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Read);
        }
        let line = run(&fake, 43, &source, ApprovalCause::Triggered, Some(&label)).await;
        let writes = fake.writes();
        assert_eq!(
            set_backs(&writes),
            [(PACKAGE, set_back_body(PACKAGE, reason))],
            "{label:?}: {line}"
        );
        assert!(
            writes.contains(&set_field(43, &source, AWAITING_APPROVAL)),
            "{label:?}: {line}"
        );
        assert!(records(&writes).is_empty(), "{label:?}: {line}");
    }

    // A second hand-set label on the same package gets no second answer.
    let fake = issue(44, PLAN_APPROVED, PackageKind::Plan, &source);
    run(
        &fake,
        44,
        &source,
        ApprovalCause::Triggered,
        Some(&sender(COLLEAGUE, 5)),
    )
    .await;
    fake.put_field(&IssueNumber(44), source.clone(), PLAN_APPROVED);
    let line = run(
        &fake,
        44,
        &source,
        ApprovalCause::Triggered,
        Some(&sender("other", 7)),
    )
    .await;
    let writes = fake.writes();
    assert_eq!(set_backs(&writes).len(), 1, "{line}");
    assert_eq!(
        writes
            .iter()
            .filter(|write| **write == set_field(44, &source, AWAITING_APPROVAL))
            .count(),
        2,
        "{line}"
    );
}

#[tokio::test]
async fn labels_mode_judges_a_command_after_a_refused_label() {
    let source = labels_source();
    let fake = issue(45, PLAN_APPROVED, PackageKind::Plan, &source);
    add(&fake, 45, COMMAND, MAINTAINER, 6, "reject");
    let colleague = sender(COLLEAGUE, 5);
    let line = run(
        &fake,
        45,
        &source,
        ApprovalCause::Triggered,
        Some(&colleague),
    )
    .await;
    let writes = fake.writes();
    assert_eq!(
        posts(&writes),
        [
            set_back_body(PACKAGE, "NotOwner"),
            record_body(45, PackageKind::Plan, Ruling::Rejected, Some(COMMAND), 6),
        ],
        "{line}"
    );
    let fields: Vec<&FakeWrite> = writes.iter().filter(|write| is_set_field(write)).collect();
    assert_eq!(
        fields,
        [
            &set_field(45, &source, AWAITING_APPROVAL),
            &set_field(45, &source, NONE)
        ],
        "{line}"
    );
    assert_eq!(line["event"], v1::Event::Reject.as_str_name(), "{line}");
}

#[tokio::test]
async fn labels_mode_an_earlier_reject_wins_over_the_owners_label() {
    let source = labels_source();
    let fake = issue(49, PLAN_APPROVED, PackageKind::Plan, &source);
    add(&fake, 49, COMMAND, MAINTAINER, 5, "reject");
    let owner = sender(MAINTAINER, 6);
    let line = run(&fake, 49, &source, ApprovalCause::Triggered, Some(&owner)).await;
    let writes = fake.writes();
    assert_eq!(
        posts(&writes),
        [
            set_back_body(PACKAGE, COMMAND_FIRST),
            record_body(49, PackageKind::Plan, Ruling::Rejected, Some(COMMAND), 5),
        ],
        "{line}"
    );
    let fields: Vec<&FakeWrite> = writes.iter().filter(|write| is_set_field(write)).collect();
    assert_eq!(
        fields,
        [
            &set_field(49, &source, AWAITING_APPROVAL),
            &set_field(49, &source, NONE)
        ],
        "{line}"
    );
    assert_eq!(line["event"], v1::Event::Reject.as_str_name(), "{line}");
}

#[tokio::test]
async fn labels_mode_a_later_approve_is_already_decided() {
    let source = labels_source();
    let fake = issue(50, PLAN_APPROVED, PackageKind::Plan, &source);
    add(&fake, 50, COMMAND, MAINTAINER, 7, "approve");
    let owner = sender(MAINTAINER, 5);
    let line = run(&fake, 50, &source, ApprovalCause::Triggered, Some(&owner)).await;
    let writes = fake.writes();
    assert_eq!(
        posts(&writes),
        [
            record_body(50, PackageKind::Plan, Ruling::Approved, None, 5),
            refusal_body(COMMAND, "AlreadyDecided"),
        ],
        "{line}"
    );
    assert!(set_backs(&writes).is_empty(), "{line}");
    assert!(
        !writes
            .iter()
            .any(|write| matches!(write, FakeWrite::React { .. })),
        "{line}"
    );
    assert_eq!(line["judged"][0]["check"], 9, "{line}");
    assert_eq!(
        fake.field(&IssueNumber(50), &source).as_deref(),
        Some(PLAN_APPROVED)
    );
    assert_eq!(line["event"], v1::Event::Approved.as_str_name(), "{line}");
}

#[tokio::test]
async fn labels_mode_an_earlier_colleagues_approve_does_not_hold_the_label_back() {
    let source = labels_source();
    let fake = issue(51, PLAN_APPROVED, PackageKind::Plan, &source);
    add(&fake, 51, COMMAND, COLLEAGUE, 5, "approve");
    let owner = sender(MAINTAINER, 6);
    let line = run(&fake, 51, &source, ApprovalCause::Triggered, Some(&owner)).await;
    let writes = fake.writes();
    assert_eq!(
        posts(&writes),
        [
            record_body(51, PackageKind::Plan, Ruling::Approved, None, 6),
            refusal_body(COMMAND, "NotOwner"),
        ],
        "{line}"
    );
    assert!(set_backs(&writes).is_empty(), "{line}");
    assert_eq!(
        fake.field(&IssueNumber(51), &source).as_deref(),
        Some(PLAN_APPROVED)
    );
    assert_eq!(line["judged"][0]["verdict"], "refused", "{line}");
    assert_eq!(line["event"], v1::Event::Approved.as_str_name(), "{line}");
}

#[tokio::test]
async fn labels_mode_sets_back_a_label_on_a_design_package() {
    let source = labels_source();
    let mut settings = settings(&source);
    settings.actions = settings.actions.with(
        Action::ApproveDesign,
        ActionTrust {
            people: People::None,
            apps: Vec::new(),
            required_checks: Vec::new(),
        },
    );
    let fake = issue(46, PLAN_APPROVED, PackageKind::Design, &source);
    let owner = sender(MAINTAINER, 5);
    let line = evaluate(
        &fake,
        &MemoryBlobs::new(),
        &settings,
        None,
        IssueNumber(46),
        ApprovalCause::Triggered,
        Some(&owner),
    )
    .await;
    let writes = fake.writes();
    assert_eq!(
        set_backs(&writes),
        [(PACKAGE, set_back_body(PACKAGE, "NoPackage"))],
        "{line}"
    );
    assert!(records(&writes).is_empty(), "{line}");
    assert!(
        writes.contains(&set_field(46, &source, AWAITING_APPROVAL)),
        "{line}"
    );
}

#[tokio::test]
async fn labels_mode_does_not_overturn_a_reject() {
    let source = labels_source();
    let fake = issue(47, PLAN_APPROVED, PackageKind::Plan, &source);
    add_record(&fake, 47, PackageKind::Plan, Ruling::Rejected);
    let owner = sender(MAINTAINER, 7);
    let line = run(&fake, 47, &source, ApprovalCause::Triggered, Some(&owner)).await;
    let writes = fake.writes();
    assert_eq!(writes, [set_field(47, &source, NONE)], "{line}");
    assert_eq!(line["event"], Value::Null, "{line}");
}

#[tokio::test]
async fn labels_mode_without_a_sender_is_set_back() {
    let source = labels_source();
    let fake = issue(48, PLAN_APPROVED, PackageKind::Plan, &source);
    let line = run(&fake, 48, &source, ApprovalCause::Triggered, None).await;
    assert_eq!(
        fake.writes(),
        [
            set_back_post(48, PACKAGE, UNREAD_SENDER),
            set_field(48, &source, AWAITING_APPROVAL),
            set_status(48, IN_REVIEW),
        ],
        "{line}"
    );
}

// An unowned issue: the bee filed it, with no person-filed ancestor.

const WORK_BRANCH: &str = "master";
/// The work branch's head, where CODEOWNERS is read.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// An issue `number` the bee filed and the maintainer labelled, at `value`, with a current `kind` package, and the
/// work branch at [`HEAD`] holding `codeowners` when given.
fn unowned(
    number: u64,
    value: &str,
    kind: PackageKind,
    source: &FieldSource,
    codeowners: Option<&str>,
) -> FakeTracker {
    let mut record = issue_record(number);
    record.author = Login("mintswarm-dev-bee[bot]".to_owned());
    record.author_is_bot = true;
    let fake = seeded(record, value, source, Some(package(number, kind)));
    label_set_by(&fake, number, Some(MAINTAINER));
    fake.set_branch_head(&BranchName(WORK_BRANCH.to_owned()), RevId(HEAD.to_owned()));
    if let Some(text) = codeowners {
        fake.put_file(&RevId(HEAD.to_owned()), ".github/CODEOWNERS", text);
    }
    fake
}

fn work_branch() -> BranchName {
    BranchName(WORK_BRANCH.to_owned())
}

#[tokio::test]
async fn an_unowned_opening_assigns_the_catch_alls_user_logins() {
    let source = field_source();
    for kind in PackageKind::ALL {
        let fake = unowned(
            40,
            PLANNING,
            kind,
            &source,
            Some("* @maintainer @org/core @colleague\n/docs/ @writer\n"),
        );
        let branch = work_branch();
        let line = run_at(
            &fake,
            40,
            &source,
            ApprovalCause::Opened,
            None,
            Some(&branch),
        )
        .await;
        assert_eq!(
            fake.writes(),
            [
                set_field(40, &source, AWAITING_APPROVAL),
                set_status(40, IN_REVIEW),
                FakeWrite::Assign {
                    issue: IssueNumber(40),
                    logins: vec![Login(MAINTAINER.to_owned()), Login(COLLEAGUE.to_owned())],
                    reason: reason_of(kind),
                },
            ],
            "{kind:?}: {line}"
        );
        assert_eq!(line["outcome"], "judged", "{line}");
    }
}

#[tokio::test]
async fn an_unowned_opening_with_no_root_code_owners_assigns_no_one() {
    let source = field_source();
    let branch = work_branch();
    for (codeowners, branch) in [
        (Some("/docs/ @writer\n* @org/core\n"), Some(&branch)),
        (None, Some(&branch)),
        (Some("* @maintainer\n"), None),
    ] {
        let fake = unowned(41, PLANNING, PackageKind::Plan, &source, codeowners);
        let line = run_at(&fake, 41, &source, ApprovalCause::Opened, None, branch).await;
        assert_eq!(
            fake.writes(),
            [
                set_field(41, &source, AWAITING_APPROVAL),
                set_status(41, IN_REVIEW),
            ],
            "{codeowners:?}: {line}"
        );
        assert!(
            line["detail"]
                .as_str()
                .unwrap()
                .contains("no owner to assign"),
            "{line}"
        );
    }
}

#[tokio::test]
async fn a_colleague_with_write_access_approves_an_unowned_issue() {
    let source = field_source();
    let fake = unowned(42, AWAITING_APPROVAL, PackageKind::Plan, &source, None);
    add(&fake, 42, COMMAND, COLLEAGUE, 5, "approve");
    let line = run(&fake, 42, &source, ApprovalCause::Triggered, None).await;
    let writes = fake.writes();
    assert_eq!(records(&writes).len(), 1, "{line}");
    assert_eq!(
        fake.field(&IssueNumber(42), &source).as_deref(),
        Some(PLAN_APPROVED),
        "{line}"
    );
    assert_eq!(line["event"], v1::Event::Approved.as_str_name(), "{line}");

    // One without write access is refused by check 4.
    let fake = unowned(43, AWAITING_APPROVAL, PackageKind::Plan, &source, None);
    add(&fake, 43, COMMAND, "reader", 5, "approve");
    fake.set_role(Login("reader".to_owned()), RepoRole::Read);
    let line = run(&fake, 43, &source, ApprovalCause::Triggered, None).await;
    assert!(records(&fake.writes()).is_empty(), "{line}");
    assert_eq!(line["judged"][0]["check"], 4, "{line}");
}

/// The keeper's no-owner refusal of [`COMMAND`] at minute 6, as the plane posted it before
/// unowned issues were approvable.
fn add_no_owner_refusal(fake: &FakeTracker, number: u64) {
    add(
        fake,
        number,
        RECORD + 1,
        KEEPER,
        6,
        &Refusal::NoOwner
            .answer(&Messages::builtin(), COMMAND)
            .expect("the default renders")
            .text,
    );
}

#[tokio::test]
async fn an_approve_the_no_owner_refusal_answered_is_recorded_on_the_next_sweep() {
    let source = field_source();
    let fake = unowned(44, AWAITING_APPROVAL, PackageKind::Plan, &source, None);
    add(&fake, 44, COMMAND, MAINTAINER, 5, "Approve");
    add_no_owner_refusal(&fake, 44);
    let line = run(&fake, 44, &source, ApprovalCause::Triggered, None).await;
    let writes = fake.writes();
    assert_eq!(
        records(&writes),
        [record_body(
            44,
            PackageKind::Plan,
            Ruling::Approved,
            Some(COMMAND),
            5
        )],
        "{line}"
    );
    assert!(
        !posts(&writes).iter().any(|body| body.contains("Not done")),
        "{line}"
    );
    assert_eq!(
        fake.field(&IssueNumber(44), &source).as_deref(),
        Some(PLAN_APPROVED),
        "{line}"
    );
    assert_eq!(line["outcome"], "judged", "{line}");
}

#[tokio::test]
async fn an_approve_the_no_owner_refusal_answered_before_a_newer_package_posts_nothing() {
    let source = field_source();
    let fake = unowned(45, AWAITING_APPROVAL, PackageKind::Plan, &source, None);
    add(&fake, 45, COMMAND, MAINTAINER, 5, "Approve");
    add_no_owner_refusal(&fake, 45);
    let newer = Comment {
        id: 20,
        created_at: time(7),
        updated_at: time(7),
        url: comment_url(45, 20),
        ..package(45, PackageKind::Plan)
    };
    fake.add_comment(&IssueNumber(45), newer);
    let line = run(&fake, 45, &source, ApprovalCause::Triggered, None).await;
    assert!(posts(&fake.writes()).is_empty(), "{line}");
    assert_eq!(
        fake.field(&IssueNumber(45), &source).as_deref(),
        Some(AWAITING_APPROVAL),
        "{line}"
    );
}
