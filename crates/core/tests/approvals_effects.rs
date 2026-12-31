//! The effects of approvals on `FakeTracker`, design #548 §6.4: their order on a plan approval,
//! the values each decision sets, duplicates, completion after a crash, the answers, the event on
//! each decision's line, a decision judged after the value moved on, by the `msw-state`
//! history, and the failures that ask for a retry, with what the second run does.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use mintswarm_config::{
    AWAITING_APPROVAL, AWAITING_MERGE, Action, ActionTable, ActionTrust, IN_REVIEW, NONE,
    PLAN_APPROVED, PLANNING, People, REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode,
    Trust,
};
use mintswarm_core::approvals::evaluate::evaluate;
use mintswarm_core::approvals::trigger::{ApprovalCause, Sender};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::queue::{Entry, Evaluator};
use mintswarm_core::testing::handles::{tracker_key, tracking_handles};
use mintswarm_core::testing::tracker::{FakeCall, FakeTracker, FakeTrackerError, FakeWrite};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::field::{
    FieldChange, FieldChangeKind, FieldError, FieldFinding, FieldSource,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::records::Decision;
use mintswarm_domain::records::Json;
use mintswarm_domain::tracker::{Artifact, Comment, Issue, IssueType, Login, RepoRole};
use mintswarm_github::AssignedEvent;
use mintswarm_proto::job::v1;
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::commands;
use mintswarm_rules::render::decision::{
    self, Marker, PENDING_DECISION, Record, Ruling, shadow_line,
};
use mintswarm_rules::render::message::Messages;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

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
const WAITING: &str = "Waiting";

/// The main artefact's number on every issue: the plan, design or decomposition.
const PLAN_ARTIFACT: u64 = 2;
/// The decision artefact's number on every issue.
const DECISION_ARTIFACT: u64 = 3;
/// The package comment's id.
const PACKAGE: u64 = 10;
/// The shadow record comment's id.
const SHADOW: u64 = 9;
/// The command comment's id.
const COMMAND: u64 = 11;

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn settings() -> Settings {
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
            source: field_source(),
            status: StatusMode::IssueStatus,
            // `target_of` still writes `plan approved`, which is not required.
            options: REQUIRED_OPTIONS
                .iter()
                .chain(&[PLAN_APPROVED])
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: match *name {
                        AWAITING_APPROVAL => Some(WAITING.to_owned()),
                        PLAN_APPROVED | PLANNING => Some(IN_PROGRESS.to_owned()),
                        _ => None,
                    },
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
        number: PLAN_ARTIFACT,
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

/// The package of `kind` on `number`, with its binding list; a plan's carries a Mode line
/// linking the decision artefact and the shadow record.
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

/// The shadow record, its decision still pending.
fn shadow(number: u64) -> Comment {
    let body = format!("## Shadow record\n\n{PENDING_DECISION}\n- **Reason:** none\n");
    comment_on(SHADOW, number, BOT, 0, &body)
}

/// A decision record in Python's disk form.
fn decision_body() -> String {
    let tree = Json::Object(vec![
        (
            "tool".to_owned(),
            Json::String("mintswarm-approval-decision".to_owned()),
        ),
        ("version".to_owned(), Json::Int(3)),
        ("decision".to_owned(), Json::String("human".to_owned())),
        (
            "reasons".to_owned(),
            Json::Array(vec![Json::String("größer".to_owned())]),
        ),
    ]);
    json::to_file_text(&tree, Style::DISK)
}

/// The open issue `number`, trusted by its label and author.
fn open_issue(number: u64) -> Issue {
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

/// A fake with the plane's own logins, an issue `number` at `value` with a `kind` package, its
/// main artefact, and for a plan the shadow record and the decision artefact, and two
/// assignments, one by an own login and one by a person.
fn issue(number: u64, value: &str, kind: PackageKind) -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.to_owned()))
        .with_own_logins(vec![Login(BOT.to_owned()), Login(KEEPER.to_owned())]);
    fake.add_issue(open_issue(number));
    fake.put_field(&IssueNumber(number), field_source(), value);
    fake.put_status(&IssueNumber(number), WAITING);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.set_role(Login(COLLEAGUE.to_owned()), RepoRole::Write);
    fake.set_now("2026-11-24T11:00:00Z");
    fake.add_artifact(
        &IssueNumber(number),
        PLAN_ARTIFACT,
        Artifact {
            name: "Main".to_owned(),
            body: MAIN_BODY.to_owned(),
        },
    );
    if kind == PackageKind::Plan {
        fake.add_comment(&IssueNumber(number), shadow(number));
        fake.add_artifact(
            &IssueNumber(number),
            DECISION_ARTIFACT,
            Artifact {
                name: "Plan approval decision".to_owned(),
                body: decision_body(),
            },
        );
    }
    fake.add_comment(&IssueNumber(number), package(number, kind));
    for (assignee, by, id) in [("reviewer", BOT, 1), ("person", MAINTAINER, 2)] {
        fake.seed_assignment(
            &IssueNumber(number),
            AssignedEvent {
                assignee: Login(assignee.to_owned()),
                actor: Some(Login(by.to_owned())),
                assigner: Some(Login(by.to_owned())),
                app: None,
                created_at: Some(time(0)),
                id: Some(id),
            },
        );
    }
    fake
}

fn command(fake: &FakeTracker, number: u64, id: u64, login: &str, minute: u32, body: &str) {
    fake.add_comment(
        &IssueNumber(number),
        comment_on(id, number, login, minute, body),
    );
}

async fn run(fake: &FakeTracker, number: u64) -> Value {
    evaluate(
        fake,
        &MemoryBlobs::new(),
        &settings(),
        None,
        IssueNumber(number),
        ApprovalCause::Triggered,
        None,
    )
    .await
}

/// The record the plane would post for the command `COMMAND` at minute 5.
fn record_body(number: u64, kind: PackageKind, ruling: Ruling) -> String {
    let approver = Login(MAINTAINER.to_owned());
    decision::record(
        &Messages::builtin(),
        &Record {
            kind,
            ruling,
            answer: Some(COMMAND),
            approver: &approver,
            time: &time(5),
            package_url: &comment_url(number, PACKAGE),
            sha256: SHA,
            entries: &entries(kind),
            note: "",
        },
    )
    .expect("the default renders")
    .text
}

fn set_field(number: u64, value: &str) -> FakeWrite {
    FakeWrite::SetField {
        issue: IssueNumber(number),
        field: field_source(),
        option: Some(value.to_owned()),
    }
}

fn set_status(number: u64) -> FakeWrite {
    FakeWrite::SetStatus {
        issue: IssueNumber(number),
        status: IN_PROGRESS.to_owned(),
    }
}

fn release(number: u64) -> FakeWrite {
    FakeWrite::Release {
        issue: IssueNumber(number),
        logins: vec![Login("reviewer".to_owned())],
    }
}

fn is_post(write: &FakeWrite) -> bool {
    matches!(write, FakeWrite::PostComment { .. })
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

/// The decision artefact's body, read back as a tree.
fn decided_artifact(fake: &FakeTracker, number: u64) -> Json {
    let body = fake
        .artifact(&IssueNumber(number), DECISION_ARTIFACT)
        .unwrap()
        .body;
    json::read(&body).unwrap()
}

fn key<'a>(tree: &'a Json, name: &str) -> Option<&'a Json> {
    let Json::Object(entries) = tree else {
        return None;
    };
    entries.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

#[tokio::test]
async fn a_plan_approve_writes_every_effect_in_order() {
    let fake = issue(4, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 4, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 4).await;

    let writes = fake.writes();
    assert_eq!(
        kinds(&writes),
        [
            "React",
            "PostComment",
            "SetField",
            "SetStatus",
            "Release",
            "EditComment",
            "UpdateArtifact"
        ],
        "{line}"
    );
    assert_eq!(writes[0], FakeWrite::React { comment: COMMAND });
    let FakeWrite::PostComment { body, .. } = &writes[1] else {
        panic!("no record");
    };
    assert_eq!(body, &record_body(4, PackageKind::Plan, Ruling::Approved));
    assert_eq!(
        decision::read(body),
        Some(Marker::Decision {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: Some(COMMAND),
        })
    );
    assert_eq!(writes[2], set_field(4, PLAN_APPROVED));
    assert_eq!(writes[3], set_status(4));
    assert_eq!(writes[4], release(4));
    assert_eq!(
        fake.assignees(&IssueNumber(4)),
        [Login("person".to_owned())]
    );

    let record = fake
        .comments(&IssueNumber(4))
        .into_iter()
        .find(|comment| comment.body == *body)
        .unwrap();
    let FakeWrite::EditComment { comment, body } = &writes[5] else {
        panic!("no shadow edit");
    };
    assert_eq!(*comment, SHADOW);
    assert!(
        body.contains(&shadow_line(Ruling::Approved, Decision::Auto, &record.url)),
        "{body}"
    );
    assert!(!body.contains(PENDING_DECISION), "{body}");

    let FakeWrite::UpdateArtifact { number, .. } = &writes[6] else {
        panic!("no artefact write");
    };
    assert_eq!(*number, DECISION_ARTIFACT);
    let tree = decided_artifact(&fake, 4);
    let maintainer = key(&tree, "maintainer").unwrap();
    assert_eq!(
        key(maintainer, "ruling"),
        Some(&Json::String("approved".to_owned()))
    );
    assert_eq!(
        key(maintainer, "approver"),
        Some(&Json::String(MAINTAINER.to_owned()))
    );
    assert_eq!(key(maintainer, "time"), Some(&Json::String(time(5))));
    assert_eq!(key(maintainer, "agrees"), Some(&Json::Bool(true)));
    assert_eq!(key(maintainer, "record"), Some(&Json::String(record.url)));
    // The plan artefact is never written.
    assert_eq!(
        fake.artifact(&IssueNumber(4), PLAN_ARTIFACT).unwrap().body,
        MAIN_BODY
    );

    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(
        line["wrote"],
        json!([
            "store", "react", "record", "value", "status", "shadow", "artifact"
        ])
    );
    assert_eq!(line["release_called"], true);
}

#[tokio::test]
async fn design_and_decomposition_approvals_set_planning() {
    for kind in [PackageKind::Design, PackageKind::Decomposition] {
        let fake = issue(5, AWAITING_APPROVAL, kind);
        command(&fake, 5, COMMAND, MAINTAINER, 5, "Approve");
        let line = run(&fake, 5).await;
        let writes = fake.writes();
        assert_eq!(
            kinds(&writes),
            ["React", "PostComment", "SetField", "SetStatus", "Release"],
            "{kind:?}: {line}"
        );
        assert_eq!(writes[2], set_field(5, PLANNING));
        assert_eq!(line["outcome"], "judged", "{line}");
    }
}

#[tokio::test]
async fn every_reject_sets_none() {
    for kind in PackageKind::ALL {
        let fake = issue(6, AWAITING_APPROVAL, kind);
        command(&fake, 6, COMMAND, MAINTAINER, 5, "reject");
        let line = run(&fake, 6).await;
        let writes = fake.writes();
        assert!(
            writes.contains(&FakeWrite::PostComment {
                issue: IssueNumber(6),
                body: record_body(6, kind, Ruling::Rejected),
            }),
            "{kind:?}: {writes:?}"
        );
        assert!(writes.contains(&set_field(6, NONE)), "{kind:?}: {writes:?}");
        assert!(
            !writes
                .iter()
                .any(|write| matches!(write, FakeWrite::SetStatus { .. })),
            "`none` sets no status: {writes:?}"
        );
        assert_eq!(line["outcome"], "judged", "{line}");
        assert_eq!(line["event"], v1::Event::Reject.as_str_name());
    }
}

/// The changes record the plane would post for the command `COMMAND` at minute 5, with `note`.
fn changes_body(number: u64, kind: PackageKind, note: &str) -> String {
    let approver = Login(MAINTAINER.to_owned());
    decision::record(
        &Messages::builtin(),
        &Record {
            kind,
            ruling: Ruling::ChangesRequested,
            answer: Some(COMMAND),
            approver: &approver,
            time: &time(5),
            package_url: &comment_url(number, PACKAGE),
            sha256: SHA,
            entries: &entries(kind),
            note,
        },
    )
    .expect("the default renders")
    .text
}

#[tokio::test]
async fn a_changes_request_sets_planning_and_releases_with_no_plan_steps() {
    for kind in PackageKind::ALL {
        let fake = issue(9, AWAITING_APPROVAL, kind);
        command(
            &fake,
            9,
            COMMAND,
            MAINTAINER,
            5,
            "changes\nSplit the reader.",
        );
        let line = run(&fake, 9).await;
        let writes = fake.writes();
        assert_eq!(
            kinds(&writes),
            ["React", "PostComment", "SetField", "SetStatus", "Release"],
            "{kind:?}: {line}"
        );
        assert_eq!(writes[0], FakeWrite::React { comment: COMMAND });
        let FakeWrite::PostComment { body, .. } = &writes[1] else {
            panic!("no record");
        };
        assert_eq!(body, &changes_body(9, kind, "Split the reader."));
        assert_eq!(
            decision::read(body),
            Some(Marker::Decision {
                kind,
                ruling: Ruling::ChangesRequested,
                answer: Some(COMMAND),
            })
        );
        assert_eq!(writes[2], set_field(9, PLANNING));
        assert_eq!(writes[3], set_status(9));
        assert_eq!(writes[4], release(9));
        assert_eq!(line["outcome"], "judged", "{line}");
        assert_eq!(line["judged"][0]["verdict"], "changes", "{line}");
        assert_eq!(line["event"], v1::Event::ChangesRequested.as_str_name());
        if kind == PackageKind::Plan {
            // The shadow line and the decision artefact stay pending for the revised plan.
            let shadow = fake
                .comments(&IssueNumber(9))
                .into_iter()
                .find(|comment| comment.id == SHADOW)
                .unwrap();
            assert!(shadow.body.contains(PENDING_DECISION), "{}", shadow.body);
            assert_eq!(key(&decided_artifact(&fake, 9), "maintainer"), None);
        }
    }
}

#[tokio::test]
async fn a_changes_record_left_by_a_crash_is_completed() {
    let fake = issue(10, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 10, COMMAND, MAINTAINER, 5, "changes");
    command(
        &fake,
        10,
        12,
        BOT,
        6,
        &changes_body(10, PackageKind::Plan, ""),
    );
    let line = run(&fake, 10).await;
    let writes = fake.writes();
    assert_eq!(
        kinds(&writes),
        ["SetField", "SetStatus", "Release"],
        "{line}"
    );
    assert_eq!(writes[0], set_field(10, PLANNING));
    assert_eq!(line["event"], v1::Event::ChangesRequested.as_str_name());
}

#[tokio::test]
async fn an_old_design_record_does_nothing_after_a_decomposition_package() {
    let fake = issue(7, AWAITING_APPROVAL, PackageKind::Design);
    command(&fake, 7, COMMAND, MAINTAINER, 5, "approve");
    command(
        &fake,
        7,
        12,
        BOT,
        6,
        &record_body(7, PackageKind::Design, Ruling::Approved),
    );
    let later = PackageKind::Decomposition;
    command(
        &fake,
        7,
        13,
        BOT,
        7,
        &format!("{}\n{}\n", later.marker(), later.digest_line(SHA)),
    );
    let line = run(&fake, 7).await;
    assert!(fake.writes().is_empty(), "{line}");
    assert_eq!(line["outcome"], "judged");
    assert_eq!(line["event"], Value::Null);

    // A record after a package that is not current does nothing either.
    let fake = issue(7, AWAITING_APPROVAL, PackageKind::Design);
    command(
        &fake,
        7,
        13,
        BOT,
        3,
        &format!("{}\nno digest\n", PackageKind::Design.marker()),
    );
    command(&fake, 7, COMMAND, MAINTAINER, 5, "approve");
    command(
        &fake,
        7,
        12,
        BOT,
        6,
        &record_body(7, PackageKind::Design, Ruling::Approved),
    );
    let line = run(&fake, 7).await;
    assert!(fake.writes().is_empty(), "{line}");
}

#[tokio::test]
async fn a_duplicate_delivery_writes_nothing_new() {
    let fake = issue(8, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 8, COMMAND, MAINTAINER, 5, "approve");
    command(&fake, 8, 12, MAINTAINER, 6, "help");
    run(&fake, 8).await;
    let first = fake.writes();
    assert_eq!(first.iter().filter(|write| is_post(write)).count(), 2);

    let line = run(&fake, 8).await;
    assert_eq!(fake.writes(), first, "{line}");
    assert_eq!(line["event"], Value::Null);
    assert_eq!(line["approval_matches"], Value::Null);
    assert_eq!(line["wrote"], json!([]));
    assert_eq!(line["outcome"], "judged");
}

/// The state a crash after the record leaves: the command answered by the plane's record,
/// `msw-state` still at `value`.
fn crashed(number: u64, value: &str) -> FakeTracker {
    let fake = issue(number, value, PackageKind::Plan);
    command(&fake, number, COMMAND, MAINTAINER, 5, "approve");
    command(
        &fake,
        number,
        12,
        BOT,
        6,
        &record_body(number, PackageKind::Plan, Ruling::Approved),
    );
    fake
}

#[tokio::test]
async fn a_record_without_its_field_is_completed() {
    let fake = crashed(12, AWAITING_APPROVAL);
    let line = run(&fake, 12).await;
    let writes = fake.writes();
    assert_eq!(
        kinds(&writes),
        [
            "SetField",
            "SetStatus",
            "Release",
            "EditComment",
            "UpdateArtifact"
        ],
        "{line}"
    );
    assert_eq!(writes[0], set_field(12, PLAN_APPROVED));
    let tree = decided_artifact(&fake, 12);
    let maintainer = key(&tree, "maintainer").unwrap();
    assert_eq!(
        key(maintainer, "record"),
        Some(&Json::String(comment_url(12, 12)))
    );
    assert_eq!(line["outcome"], "judged");
    assert_eq!(line["event"], v1::Event::Approved.as_str_name());

    // A later stage's value is outside the window: nothing is read or written. The decision
    // artefact is removed, so a read of it would fail the line.
    let fake = issue_without_artifacts(13, AWAITING_MERGE);
    let line = run(&fake, 13).await;
    assert!(fake.writes().is_empty(), "{line}");
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(line["release_called"], false);

    // The value moves out of the window between the two reads: no write, and a deferral.
    let fake = crashed(14, AWAITING_APPROVAL);
    fake.script_field_changes(
        &IssueNumber(14),
        field_source(),
        vec![Some(AWAITING_MERGE.to_owned())],
    );
    let line = run(&fake, 14).await;
    assert!(fake.writes().is_empty(), "{line}");
    assert_eq!(line["outcome"], "deferred", "{line}");
}

/// [`crashed`], with no artefacts seeded.
fn issue_without_artifacts(number: u64, value: &str) -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.to_owned()))
        .with_own_logins(vec![Login(BOT.to_owned()), Login(KEEPER.to_owned())]);
    let seeded = crashed(number, value);
    fake.add_issue(Issue {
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
    });
    for comment in seeded.comments(&IssueNumber(number)) {
        fake.add_comment(&IssueNumber(number), comment);
    }
    fake.put_field(&IssueNumber(number), field_source(), value);
    fake.seed_assignee(&IssueNumber(number), Login("reviewer".to_owned()));
    fake
}

#[tokio::test]
async fn a_deleted_command_still_completes_state_and_release() {
    let seeded = crashed(15, AWAITING_APPROVAL);
    let fake = issue(15, AWAITING_APPROVAL, PackageKind::Plan);
    fake.add_comment(
        &IssueNumber(15),
        seeded
            .comments(&IssueNumber(15))
            .into_iter()
            .find(|comment| comment.id == 12)
            .unwrap(),
    );
    let line = run(&fake, 15).await;
    assert_eq!(
        kinds(&fake.writes()),
        ["SetField", "SetStatus", "Release", "EditComment"],
        "{line}"
    );
    assert_eq!(line["outcome"], "failed");
    assert!(
        line["detail"]
            .as_str()
            .unwrap()
            .contains(&format!("command comment {COMMAND} not found")),
        "{line}"
    );
}

/// The answers among `writes`, each with the comment it answers.
fn answers(writes: &[FakeWrite]) -> Vec<(u64, String)> {
    writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. } => match decision::read(body) {
                Some(Marker::Answer(id)) => Some((id, body.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn refusals_help_and_hints_answer_once() {
    let fake = issue(16, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 16, 20, COLLEAGUE, 5, "approve");
    let mut edited = comment_on(21, 16, MAINTAINER, 6, "approve");
    edited.updated_at = time(7);
    fake.add_comment(&IssueNumber(16), edited);
    command(&fake, 16, 22, MAINTAINER, 8, "help");
    command(&fake, 16, 23, MAINTAINER, 9, "aprove");
    let line = run(&fake, 16).await;
    let writes = fake.writes();
    assert!(writes.iter().all(is_post), "{writes:?}");
    let answered = answers(&writes);
    assert_eq!(
        answered.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [20, 21, 22, 23],
        "{line}"
    );
    assert!(
        answered[0]
            .1
            .contains("the sender is not the issue's owner")
    );
    assert!(answered[1].1.contains("it was edited after it was posted"));
    let section = commands(&Messages::builtin(), PackageKind::Plan)
        .expect("the default renders")
        .text;
    assert!(answered[2].1.contains(&section), "{}", answered[2].1);
    assert!(answered[3].1.contains(&section), "{}", answered[3].1);
    assert!(answered[3].1.contains("Did you mean `approve`?"));
    assert_eq!(line["event"], Value::Null);

    let line = run(&fake, 16).await;
    assert_eq!(fake.writes(), writes, "{line}");

    // An approve while the issue is not awaiting approval.
    let fake = issue(17, PLANNING, PackageKind::Plan);
    command(&fake, 17, 20, MAINTAINER, 5, "approve");
    run(&fake, 17).await;
    let answered = answers(&fake.writes());
    assert_eq!(fake.writes().len(), 1);
    assert_eq!(answered.len(), 1);
    assert!(
        answered[0]
            .1
            .contains("the issue is not awaiting approval (msw-state planning)"),
        "{}",
        answered[0].1
    );
}

#[tokio::test]
async fn each_decision_logs_its_event() {
    let fake = issue(18, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 18, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 18).await;
    assert_eq!(line["event"], v1::Event::Approved.as_str_name());
    assert_eq!(line["approval_matches"], true);
    assert_eq!(line["evaluator"], "approvals");

    let fake = issue(19, AWAITING_APPROVAL, PackageKind::Design);
    command(&fake, 19, COMMAND, MAINTAINER, 5, "reject");
    let line = run(&fake, 19).await;
    assert_eq!(line["event"], v1::Event::Reject.as_str_name());
    assert_eq!(line["approval_matches"], true);

    // At the target with every step done: the release is called, and no event is logged.
    let line = run(&fake, 19).await;
    assert_eq!(line["event"], Value::Null, "{line}");
    assert_eq!(line["approval_matches"], Value::Null);
    assert_eq!(line["release_called"], true);
    assert_eq!(line["wrote"], json!([]));
}

/// [`crashed`] at `plan approved` with the status `Waiting`, so a completion would write the
/// status, then closed with the reason `reason`.
fn closed_after_approval(number: u64, reason: &str) -> FakeTracker {
    let fake = crashed(number, PLAN_APPROVED);
    fake.add_issue(Issue {
        state: "closed".to_owned(),
        state_reason: Some(reason.to_owned()),
        ..open_issue(number)
    });
    fake
}

#[tokio::test]
async fn approvals_on_a_closed_issue_write_nothing() {
    for reason in ["completed", "not_planned", "duplicate"] {
        // Each approvals cause alone.
        for cause in [ApprovalCause::Triggered, ApprovalCause::Opened] {
            let fake = closed_after_approval(20, reason);
            let line = evaluate(
                &fake,
                &MemoryBlobs::new(),
                &settings(),
                None,
                IssueNumber(20),
                cause,
                None,
            )
            .await;
            assert!(fake.writes().is_empty(), "{reason} {line}");
            assert_eq!(line["outcome"], "skipped", "{reason} {line}");
            assert_eq!(line["detail"], "the issue is closed", "{reason} {line}");
            assert_eq!(line["wrote"], json!([]), "{reason}");
        }

        // The sweep's job: state-sync and approvals on one evaluation.
        let fake = Arc::new(closed_after_approval(21, reason));
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let evaluator = Evaluator::new(
            tracking_handles(Arc::clone(&fake)),
            tracker_key(),
            Arc::new(MemoryBlobs::new()),
            settings(),
        )
        .with_approvals()
        .with_sink(Arc::new(move |line: &str| {
            sink.lock()
                .unwrap()
                .push(serde_json::from_str::<Value>(line).unwrap());
        }));
        evaluator
            .run(IssueNumber(21), &Entry::swept())
            .await
            .expect("the tracker is tracking");
        assert!(fake.writes().is_empty(), "{reason}");
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 2, "{reason}");
        for line in lines.iter() {
            assert_eq!(line["outcome"], "skipped", "{reason} {line}");
        }
    }

    // Open, the same issue is completed: the status is written.
    let fake = crashed(22, PLAN_APPROVED);
    let line = run(&fake, 22).await;
    assert!(fake.writes().contains(&set_status(22)), "{line}");
    assert_eq!(line["outcome"], "judged", "{line}");
}

// A decision judged after the value moved on.

/// The `msw-state` history of #1612's shape: `planning`, `awaiting approval` from the package's
/// minute, then `in review` at minute 30.
fn moved_on() -> Vec<FieldChange> {
    let change = |minute, kind| FieldChange {
        at: time(minute),
        kind,
    };
    vec![
        change(0, FieldChangeKind::Added(PLANNING.to_owned())),
        change(1, FieldChangeKind::Removed(Some(PLANNING.to_owned()))),
        change(1, FieldChangeKind::Added(AWAITING_APPROVAL.to_owned())),
        change(
            30,
            FieldChangeKind::Removed(Some(AWAITING_APPROVAL.to_owned())),
        ),
        change(30, FieldChangeKind::Added(IN_REVIEW.to_owned())),
    ]
}

#[tokio::test]
async fn a_late_approve_in_review_posts_its_record_and_plan_artefacts() {
    let fake = issue(20, IN_REVIEW, PackageKind::Plan);
    fake.put_field_history(&IssueNumber(20), field_source(), moved_on());
    command(&fake, 20, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 20).await;

    let writes = fake.writes();
    assert_eq!(
        kinds(&writes),
        ["React", "PostComment", "EditComment", "UpdateArtifact"],
        "{line}"
    );
    // The record binds the package the command answered, with its digest and binding list.
    assert_eq!(
        writes[1],
        FakeWrite::PostComment {
            issue: IssueNumber(20),
            body: record_body(20, PackageKind::Plan, Ruling::Approved),
        }
    );
    let tree = decided_artifact(&fake, 20);
    let maintainer = key(&tree, "maintainer").unwrap();
    assert_eq!(
        key(maintainer, "ruling"),
        Some(&Json::String("approved".to_owned()))
    );
    // Nothing a later stage set is undone.
    assert_eq!(
        fake.field(&IssueNumber(20), &field_source()).as_deref(),
        Some(IN_REVIEW)
    );
    assert_eq!(line["release_called"], false, "{line}");
    assert_eq!(line["history"], "placed", "{line}");
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(line["judged"][0]["verdict"], "approve", "{line}");
    assert_eq!(line["event"], v1::Event::Approved.as_str_name());
    assert_eq!(
        line["wrote"],
        json!(["store", "react", "record", "shadow", "artifact"])
    );
}

#[tokio::test]
async fn the_history_is_read_only_when_a_command_needs_it() {
    // Awaiting approval: the value now is the value at the command's time.
    let fake = issue(21, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 21, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 21).await;
    assert_eq!(fake.field_history_reads(), 0, "{line}");
    assert_eq!(line["history"], "not_read");

    // No command still to answer.
    let fake = issue(21, IN_REVIEW, PackageKind::Plan);
    let line = run(&fake, 21).await;
    assert_eq!(fake.field_history_reads(), 0, "{line}");
    assert_eq!(line["history"], "not_read");
}

#[tokio::test]
async fn a_failed_history_read_retries_with_nothing_written() {
    let fake = issue(22, IN_REVIEW, PackageKind::Plan);
    fake.fail_field_history(&IssueNumber(22), FakeTrackerError::ListingFailed);
    command(&fake, 22, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 22).await;
    assert!(fake.writes().is_empty(), "{line}");
    assert_eq!(fake.field_history_reads(), 1);
    assert_eq!(line["outcome"], "failed", "{line}");
    assert_eq!(line["retry"], true, "{line}");
}

#[tokio::test]
async fn an_incomplete_history_refuses_on_the_current_value() {
    let fake = issue(23, IN_REVIEW, PackageKind::Plan);
    command(&fake, 23, COMMAND, MAINTAINER, 5, "approve");
    let line = run(&fake, 23).await;
    assert_eq!(line["history"], "incomplete", "{line}");
    assert_eq!(line["judged"][0]["check"], 5, "{line}");
    assert_eq!(kinds(&fake.writes()), ["PostComment"], "{line}");
    assert_eq!(line["retry"], false, "{line}");
}

// ---------------------------------------------------------------------------------------------
// The failures that ask for a retry.

/// Asserts that `line` failed with `detail` in it and asks for a retry or not.
fn assert_failed(line: &Value, detail: &str, retry: bool) {
    assert_eq!(line["outcome"], "failed", "{line}");
    let given = line["detail"].as_str().unwrap();
    assert!(given.contains(detail), "{line}");
    assert_eq!(line["retry"], retry, "{line}");
}

fn down() -> FieldError {
    FieldError::Transport("down".to_owned())
}

/// Evaluates with a wait to open, or with `label`'s sender of a `plan approved` label.
async fn run_opened(fake: &FakeTracker, number: u64, label: Option<&Sender>) -> Value {
    evaluate(
        fake,
        &MemoryBlobs::new(),
        &settings(),
        None,
        IssueNumber(number),
        ApprovalCause::Opened,
        label,
    )
    .await
}

/// The number of comments on `number` that are decision records.
fn records(fake: &FakeTracker, number: u64) -> usize {
    fake.comments(&IssueNumber(number))
        .iter()
        .filter(|comment| matches!(decision::read(&comment.body), Some(Marker::Decision { .. })))
        .count()
}

#[tokio::test]
async fn every_step_of_an_approval_that_failed_is_finished_by_the_second_run() {
    for (call, detail) in [
        (FakeCall::ReadIssue, "issue read"),
        (FakeCall::ReadPermission, "role read"),
        (FakeCall::React, "reaction"),
        (FakeCall::PostComment, "record post"),
        (FakeCall::ReadStatus, "status read"),
        (FakeCall::SetStatus, "status write"),
        (FakeCall::Release, "release"),
        (FakeCall::EditComment, "shadow edit"),
        (FakeCall::UpdateArtifact, "artefact write"),
    ] {
        let fake = issue(30, AWAITING_APPROVAL, PackageKind::Plan);
        command(&fake, 30, COMMAND, MAINTAINER, 5, "approve");
        fake.fail_next_call(call);
        assert_failed(&run(&fake, 30).await, detail, true);

        let line = run(&fake, 30).await;
        assert_eq!(line["outcome"], "judged", "{call:?}: {line}");
        assert_eq!(line["retry"], false, "{call:?}: {line}");
        let number = IssueNumber(30);
        let value = fake.field(&number, &field_source());
        assert_eq!(value.as_deref(), Some(PLAN_APPROVED), "{call:?}");
        assert_eq!(fake.status(&number).as_deref(), Some(IN_PROGRESS));
        assert_eq!(fake.assignees(&number), [Login("person".to_owned())]);
        assert_eq!(records(&fake, 30), 1, "{call:?}");
        let tree = decided_artifact(&fake, 30);
        assert!(key(&tree, "maintainer").is_some(), "{call:?}");
    }
}

#[tokio::test]
async fn a_failed_owner_read_is_tried_again() {
    let fake = issue(31, AWAITING_APPROVAL, PackageKind::Plan);
    // A bot filed it, so its owner is read from its parent.
    fake.add_issue(Issue {
        author: Login(BOT.to_owned()),
        author_is_bot: true,
        ..open_issue(31)
    });
    command(&fake, 31, COMMAND, MAINTAINER, 5, "approve");
    fake.fail_next_call(FakeCall::ReadParent);
    assert_failed(&run(&fake, 31).await, "owner read", true);
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn a_failed_value_read_or_write_is_tried_again_only_when_it_may_clear() {
    for (error, retry) in [
        (down(), true),
        (FieldError::Field(FieldFinding::FieldMissing), false),
        (FieldError::Refused("404".to_owned()), false),
    ] {
        let fake = issue(32, AWAITING_APPROVAL, PackageKind::Plan);
        command(&fake, 32, COMMAND, MAINTAINER, 5, "approve");
        fake.fail_next_field_write(&IssueNumber(32), error.clone());
        assert_failed(&run(&fake, 32).await, "field write", retry);

        fake.fail_fields(&IssueNumber(32), error);
        assert_failed(&run(&fake, 32).await, "field read", retry);
    }
}

#[tokio::test]
async fn a_lasting_failure_is_not_tried_again() {
    // No such issue.
    let fake = issue(33, AWAITING_APPROVAL, PackageKind::Plan);
    assert_failed(&run(&fake, 34).await, "issue read", false);
    // A labels conflict, and a value the settings do not name.
    fake.put_conflict(&IssueNumber(33), field_source(), &[PLANNING, IN_REVIEW]);
    assert_failed(&run(&fake, 33).await, "", false);
    let fake = issue(33, "unheard of", PackageKind::Plan);
    assert_failed(&run(&fake, 33).await, "not configured", false);
}

#[tokio::test]
async fn a_reject_whose_release_failed_is_released_with_one_record() {
    let fake = issue(35, AWAITING_APPROVAL, PackageKind::Design);
    command(&fake, 35, COMMAND, MAINTAINER, 5, "reject");
    fake.fail_next_call(FakeCall::Release);
    assert_failed(&run(&fake, 35).await, "release", true);
    let number = IssueNumber(35);
    assert_eq!(fake.field(&number, &field_source()).as_deref(), Some(NONE));
    let before = fake.writes().len();

    let line = run(&fake, 35).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(fake.writes()[before..], [release(35)], "{line}");
    assert_eq!(records(&fake, 35), 1);
}

#[tokio::test]
async fn a_refusal_whose_answer_failed_is_answered_once() {
    let fake = issue(36, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 36, 20, COLLEAGUE, 5, "approve");
    command(&fake, 36, 21, MAINTAINER, 6, "help");
    fake.fail_next_call(FakeCall::PostComment);
    assert_failed(&run(&fake, 36).await, "answer post", true);
    assert!(fake.writes().is_empty());
    for _ in 0..2 {
        run(&fake, 36).await;
        let answered = answers(&fake.writes());
        let ids: Vec<u64> = answered.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [20, 21]);
    }

    // The first answer is posted and the second command's reaction fails: the retry does not
    // repeat the answer.
    let fake = issue(37, AWAITING_APPROVAL, PackageKind::Plan);
    command(&fake, 37, 20, COLLEAGUE, 5, "approve");
    command(&fake, 37, COMMAND, MAINTAINER, 6, "approve");
    fake.fail_next_call(FakeCall::React);
    assert_failed(&run(&fake, 37).await, "reaction", true);
    run(&fake, 37).await;
    assert_eq!(answers(&fake.writes()).len(), 1);
    assert_eq!(records(&fake, 37), 1);
}

#[tokio::test]
async fn a_failed_set_back_is_tried_again_but_not_its_status() {
    // The answer, then the value.
    let fake = issue(38, PLAN_APPROVED, PackageKind::Plan);
    fake.fail_next_call(FakeCall::PostComment);
    assert_failed(&run(&fake, 38).await, "set-back post", true);
    fake.fail_next_field_write(&IssueNumber(38), down());
    assert_failed(&run(&fake, 38).await, "field write", true);
    let line = run(&fake, 38).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(kinds(&fake.writes()), ["PostComment", "SetField"]);

    // The status after `awaiting approval`.
    for call in [FakeCall::ReadStatus, FakeCall::SetStatus] {
        let fake = issue(38, PLAN_APPROVED, PackageKind::Plan);
        fake.put_status(&IssueNumber(38), IN_PROGRESS);
        fake.fail_next_call(call);
        assert_failed(&run(&fake, 38).await, "status", false);
    }

    // Only a current package's delivery finishes it: one that is not current opens no wait.
    for (body, retry) in [
        (package(38, PackageKind::Plan).body, true),
        (
            format!("{}\nNo digest.\n", PackageKind::Plan.marker()),
            false,
        ),
    ] {
        let fake = issue(38, PLAN_APPROVED, PackageKind::Plan);
        command(&fake, 38, 12, BOT, 6, &body);
        fake.put_status(&IssueNumber(38), IN_PROGRESS);
        fake.fail_next_call(FakeCall::SetStatus);
        assert_failed(&run_opened(&fake, 38, None).await, "status write", retry);
        let line = run_opened(&fake, 38, None).await;
        assert_eq!(line["outcome"], "judged", "{line}");
        let status = if retry { WAITING } else { IN_PROGRESS };
        assert_eq!(fake.status(&IssueNumber(38)).as_deref(), Some(status));
    }
}

#[tokio::test]
async fn an_opening_that_failed_is_finished_by_the_second_run() {
    let number = IssueNumber(39);
    let opening = || {
        let fake = issue(39, PLANNING, PackageKind::Plan);
        fake.put_status(&number, IN_PROGRESS);
        fake
    };
    let fake = opening();
    fake.fail_next_field_write(&number, down());
    assert_failed(&run_opened(&fake, 39, None).await, "field write", true);
    let line = run_opened(&fake, 39, None).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(kinds(&fake.writes()), ["SetField", "SetStatus", "Assign"]);

    // The write failed, but it landed.
    let fake = opening();
    fake.fail_next_field_write(&number, down());
    assert_failed(&run_opened(&fake, 39, None).await, "field write", true);
    fake.put_field(&number, field_source(), AWAITING_APPROVAL);
    let line = run_opened(&fake, 39, None).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(kinds(&fake.writes()), ["SetStatus", "Assign"]);

    for (call, detail) in [
        (FakeCall::ReadStatus, "status read"),
        (FakeCall::SetStatus, "status write"),
        (FakeCall::Assign, "assignment"),
    ] {
        let fake = opening();
        fake.fail_next_call(call);
        assert_failed(&run_opened(&fake, 39, None).await, detail, true);
        let line = run_opened(&fake, 39, None).await;
        assert_eq!(line["outcome"], "judged", "{call:?}: {line}");
        assert_eq!(
            kinds(&fake.writes()),
            ["SetField", "SetStatus", "Assign"],
            "{call:?}"
        );
    }
}

#[tokio::test]
async fn a_refusal_or_an_item_not_found_is_not_tried_again() {
    let missing = || FakeTrackerError::NoSuchComment { comment: SHADOW };
    for (call, error, detail) in [
        (
            FakeCall::ReadPermission,
            FakeTrackerError::Refused,
            "role read",
        ),
        (FakeCall::React, missing(), "reaction"),
        (
            FakeCall::PostComment,
            FakeTrackerError::Refused,
            "record post",
        ),
        (
            FakeCall::SetStatus,
            FakeTrackerError::Refused,
            "status write",
        ),
        (FakeCall::Release, FakeTrackerError::Refused, "release"),
        (FakeCall::EditComment, missing(), "shadow edit"),
        (
            FakeCall::UpdateArtifact,
            FakeTrackerError::Refused,
            "artefact write",
        ),
    ] {
        let fake = issue(42, AWAITING_APPROVAL, PackageKind::Plan);
        command(&fake, 42, COMMAND, MAINTAINER, 5, "approve");
        fake.fail_next_call_with(call, error);
        assert_failed(&run(&fake, 42).await, detail, false);
    }
}

#[tokio::test]
async fn a_late_decisions_plan_steps_are_not_tried_again() {
    for (call, detail) in [
        (FakeCall::EditComment, "shadow edit"),
        (FakeCall::UpdateArtifact, "artefact write"),
    ] {
        let fake = issue(40, IN_REVIEW, PackageKind::Plan);
        fake.put_field_history(&IssueNumber(40), field_source(), moved_on());
        command(&fake, 40, COMMAND, MAINTAINER, 5, "approve");
        fake.fail_next_call(call);
        assert_failed(&run(&fake, 40).await, detail, false);
        assert_eq!(records(&fake, 40), 1);
    }
}

#[tokio::test]
async fn the_steps_after_a_labels_record_are_finished_by_the_second_run() {
    let number = IssueNumber(41);
    let sender = Sender {
        login: Login(MAINTAINER.to_owned()),
        is_bot: false,
        at: time(5),
    };
    let finished = |fake: &FakeTracker, line: &Value| {
        assert_eq!(line["outcome"], "judged", "{line}");
        assert_eq!(fake.status(&number).as_deref(), Some(IN_PROGRESS), "{line}");
        assert!(line["release_called"].as_bool().unwrap(), "{line}");
        assert_eq!(records(fake, 41), 1, "{line}");
        let tree = decided_artifact(fake, 41);
        let decided = key(&tree, "maintainer").unwrap();
        let text = |name| match key(decided, name) {
            Some(Json::String(text)) => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(text("approver"), MAINTAINER);
        assert_eq!(text("time"), time(5));
    };

    let fake = issue(41, PLAN_APPROVED, PackageKind::Plan);
    fake.fail_next_call(FakeCall::PostComment);
    let line = run_opened(&fake, 41, Some(&sender)).await;
    assert_failed(&line, "record post", true);
    // The post failed, but it landed.
    let record = decision::record(
        &Messages::builtin(),
        &Record {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: None,
            approver: &sender.login,
            time: &sender.at,
            package_url: &comment_url(41, PACKAGE),
            sha256: SHA,
            entries: &entries(PackageKind::Plan),
            note: "",
        },
    )
    .expect("the default renders")
    .text;
    command(&fake, 41, 12, BOT, 6, &record);
    let line = run_opened(&fake, 41, Some(&sender)).await;
    finished(&fake, &line);

    for (call, detail) in [
        (FakeCall::SetStatus, "status write"),
        (FakeCall::Release, "release"),
        (FakeCall::UpdateArtifact, "artefact write"),
    ] {
        let fake = issue(41, PLAN_APPROVED, PackageKind::Plan);
        fake.fail_next_call(call);
        let line = run_opened(&fake, 41, Some(&sender)).await;
        assert_failed(&line, detail, true);
        // The second run needs no sender: the record names who decided.
        let line = run(&fake, 41).await;
        finished(&fake, &line);
    }

    // It names them in its stable line, whatever its sentence says.
    let sentence = record
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with("<!-- mintswarm: "))
        .expect("a ruling sentence");
    let reworded = record.replace(sentence, "Someone settled this.");
    let fake = issue(41, PLAN_APPROVED, PackageKind::Plan);
    command(&fake, 41, 12, BOT, 6, &reworded);
    let line = run(&fake, 41).await;
    finished(&fake, &line);
}
