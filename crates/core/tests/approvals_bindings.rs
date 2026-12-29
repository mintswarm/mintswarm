//! Approvals that bind every listed artefact, on `FakeTracker` and `MemoryBlobs`: the record
//! repeats the package's binding list and gives it back, each listed artefact's canonical bytes
//! are checked and stored before anything is written, the faults that last are answered and the
//! others retried, the decision artefact is located by the record's entry, and the plane posts the
//! fixture record in everything code reads back.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use mintswarm_config::{
    AWAITING_APPROVAL, Action, ActionTable, ActionTrust, PLAN_APPROVED, PLANNING, People,
    REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode, Trust,
};
use mintswarm_core::approvals::evaluate::evaluate;
use mintswarm_core::approvals::trigger::{ApprovalCause, Sender};
use mintswarm_core::blob::{BlobStore, MemoryBlobs};
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::tracker::{FakeTracker, FakeWrite};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::records::Json;
use mintswarm_domain::tracker::{Artifact, Comment, Issue, IssueType, Login, RepoRole};
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{
    self, Bound, Decided, Marker, PENDING_DECISION, Record, Ruling,
};
use mintswarm_rules::render::message::Messages;
use mintswarm_rules::test_fixtures::approval_record as fixture;
use serde_json::Value;

const REPO: &str = fixture::REPO;
const ISSUE: u64 = fixture::ISSUE;
const BOT: &str = "bee[bot]";
const KEEPER: &str = "keeper[bot]";
const MAINTAINER: &str = fixture::APPROVER;
const WAITING: &str = "Waiting";
const IN_PROGRESS: &str = "In progress";

/// The package comment's id.
const PACKAGE: u64 = 10;
/// The shadow record comment's id.
const SHADOW: u64 = 9;
/// The command comment's id.
const COMMAND: u64 = 11;
/// A seeded record comment's id.
const RECORD: u64 = 12;

/// The analysis's artefact number.
const ANALYSIS_NUMBER: u64 = 1;
/// The main artefact's number.
const MAIN_NUMBER: u64 = 2;
/// The decision artefact's number.
const DECISION_NUMBER: u64 = 3;

const MAIN_BODY: &str = "# Main\n\nOne step.\n";
const ANALYSIS_BODY: &str = "# Analysis\n\nOne finding.\n";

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
    format!("2026-12-08T10:{minute:02}:00Z")
}

fn comment_url(id: u64) -> String {
    format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{id}")
}

fn artifact_url(number: u64) -> String {
    format!("https://github.com/{REPO}/issues/{ISSUE}/artifacts/{number}")
}

fn issue() -> IssueNumber {
    IssueNumber(ISSUE)
}

/// A comment by `login` at `time`.
fn comment_at(id: u64, login: &str, time: &str, body: &str) -> Comment {
    Comment {
        id,
        author: Login(login.to_owned()),
        author_is_bot: login.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: time.to_owned(),
        updated_at: time.to_owned(),
        url: comment_url(id),
    }
}

/// A comment by `login` at `minute`.
fn comment_on(id: u64, login: &str, minute: u32, body: &str) -> Comment {
    comment_at(id, login, &time(minute), body)
}

/// A decision record in the disk form, with `reason` among its reasons.
fn decision_body(reason: &str) -> String {
    let tree = Json::Object(vec![
        (
            "tool".to_owned(),
            Json::String("mintswarm-approval-decision".to_owned()),
        ),
        ("version".to_owned(), Json::Int(3)),
        ("decision".to_owned(), Json::String("human".to_owned())),
        (
            "reasons".to_owned(),
            Json::Array(vec![Json::String(reason.to_owned())]),
        ),
    ]);
    json::to_file_text(&tree, Style::DISK)
}

/// The entry binding `body`'s canonical form as artefact `number` of `kind`.
fn entry(kind: ArtefactKind, body: &str, number: u64) -> BindingEntry {
    BindingEntry {
        kind,
        sha256: digest(canonical(body).as_bytes()),
        number,
    }
}

/// The Mode line of a plan package in shadow mode, linking artefact `decision` and the shadow
/// record.
fn mode_line(decision: u64) -> String {
    format!(
        "- **Mode `shadow`:** decision **human**, `judged_decision` **auto** \
         ([decision]({}), [shadow record]({})).\n",
        artifact_url(decision),
        comment_url(SHADOW)
    )
}

/// A `kind` package listing `entries`, whose first entry is the main one, with `mode` after.
fn package_body(kind: PackageKind, entries: &[BindingEntry], mode: &str) -> String {
    format!(
        "{}\n{}\n{}\n{mode}",
        kind.marker(),
        kind.digest_line(&entries[0].sha256),
        binding_list(entries)
    )
}

/// A fake with the plane's own logins and the trusted issue at `value`, its owner, the
/// maintainer, with write access.
fn world(value: &str) -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.to_owned()))
        .with_own_logins(vec![Login(BOT.to_owned()), Login(KEEPER.to_owned())]);
    fake.add_issue(Issue {
        number: issue(),
        title: "Issue".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login(MAINTAINER.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{ISSUE}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.put_field(&issue(), field_source(), value);
    fake.put_status(&issue(), WAITING);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.set_now("2026-12-08T11:00:00Z");
    fake
}

fn add_artifact(fake: &FakeTracker, number: u64, body: &str) {
    fake.add_artifact(
        &issue(),
        number,
        Artifact {
            name: format!("artefact {number}"),
            body: body.to_owned(),
        },
    );
}

fn add_shadow(fake: &FakeTracker) {
    fake.add_comment(
        &issue(),
        comment_on(
            SHADOW,
            BOT,
            0,
            &format!("## Shadow record\n\n{PENDING_DECISION}\n- **Reason:** none\n"),
        ),
    );
}

/// A world awaiting approval of a `kind` package that lists its main artefact and the analysis,
/// and for a plan the decision artefact, each served as listed, with the maintainer's `approve`;
/// gives the entries.
fn approval(kind: PackageKind) -> (FakeTracker, Vec<BindingEntry>) {
    let fake = world(AWAITING_APPROVAL);
    let decision = decision_body("first");
    let mut entries = vec![
        entry(kind.artefact_kind(), MAIN_BODY, MAIN_NUMBER),
        entry(ArtefactKind::Analysis, ANALYSIS_BODY, ANALYSIS_NUMBER),
    ];
    add_artifact(&fake, MAIN_NUMBER, MAIN_BODY);
    add_artifact(&fake, ANALYSIS_NUMBER, ANALYSIS_BODY);
    let mut mode = String::new();
    if kind == PackageKind::Plan {
        entries.push(entry(ArtefactKind::Decision, &decision, DECISION_NUMBER));
        add_artifact(&fake, DECISION_NUMBER, &decision);
        add_shadow(&fake);
        mode = mode_line(DECISION_NUMBER);
    }
    let body = package_body(kind, &entries, &mode);
    fake.add_comment(&issue(), comment_on(PACKAGE, BOT, 1, &body));
    fake.add_comment(&issue(), comment_on(COMMAND, MAINTAINER, 5, "approve"));
    (fake, entries)
}

async fn run(fake: &FakeTracker, blobs: &MemoryBlobs) -> Value {
    evaluate(
        fake,
        blobs,
        &settings(),
        None,
        issue(),
        ApprovalCause::Triggered,
        None,
    )
    .await
}

async fn run_label(fake: &FakeTracker, blobs: &MemoryBlobs, minute: u32) -> Value {
    let sender = Sender {
        login: Login(MAINTAINER.to_owned()),
        is_bot: false,
        at: time(minute),
    };
    evaluate(
        fake,
        blobs,
        &settings(),
        None,
        issue(),
        ApprovalCause::Triggered,
        Some(&sender),
    )
    .await
}

/// The bodies of the decision records posted, in order.
fn records(fake: &FakeTracker) -> Vec<String> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. }
                if matches!(decision::read(&body), Some(Marker::Decision { .. })) =>
            {
                Some(body)
            }
            _ => None,
        })
        .collect()
}

/// The bodies of the answers posted, in order.
fn answers(fake: &FakeTracker) -> Vec<String> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. }
                if matches!(decision::read(&body), Some(Marker::Answer(_))) =>
            {
                Some(body)
            }
            _ => None,
        })
        .collect()
}

/// The numbers of the artefacts updated, in order.
fn updated(fake: &FakeTracker) -> Vec<u64> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::UpdateArtifact { number, .. } => Some(number),
            _ => None,
        })
        .collect()
}

async fn stored(blobs: &MemoryBlobs, entries: &[BindingEntry]) -> Vec<bool> {
    let mut out = Vec::new();
    for entry in entries {
        out.push(blobs.contains(&entry.sha256).await.unwrap());
    }
    out
}

/// That the one record posted approves a `kind` package and binds exactly `entries`.
fn assert_binds(fake: &FakeTracker, kind: PackageKind, entries: &[BindingEntry]) {
    let records = records(fake);
    assert_eq!(records.len(), 1, "{:?}", fake.writes());
    assert_eq!(
        decision::read(&records[0]),
        Some(Marker::Decision {
            kind,
            ruling: Ruling::Approved,
            answer: Some(COMMAND),
        })
    );
    assert_eq!(
        decision::bound(&records[0]),
        Some(Bound::Listed(entries.to_vec()))
    );
}

#[tokio::test]
async fn a_plan_approval_binds_the_plan_and_its_analysis() {
    let (fake, entries) = approval(PackageKind::Plan);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_binds(&fake, PackageKind::Plan, &entries);
    let Some(Bound::Listed(read)) = decision::bound(&records(&fake)[0]) else {
        panic!("a listed record");
    };
    for kind in [ArtefactKind::Plan, ArtefactKind::Analysis] {
        let listed = entries.iter().find(|e| e.kind == kind).unwrap();
        let back = read.iter().find(|e| e.kind == kind).unwrap();
        assert_eq!(back.sha256, listed.sha256, "{kind:?}");
    }
}

#[tokio::test]
async fn a_design_approval_binds_the_design_and_its_analysis() {
    let (fake, entries) = approval(PackageKind::Design);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_binds(&fake, PackageKind::Design, &entries);
    assert_eq!(stored(&blobs, &entries).await, [true, true]);
}

#[tokio::test]
async fn a_decomposition_approval_binds_the_decomposition_and_its_analysis() {
    let (fake, entries) = approval(PackageKind::Decomposition);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_binds(&fake, PackageKind::Decomposition, &entries);
    let kinds: Vec<ArtefactKind> = entries.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, [ArtefactKind::Decomposition, ArtefactKind::Analysis]);
}

#[tokio::test]
async fn each_listed_artefact_is_stored_by_its_digest() {
    let (fake, entries) = approval(PackageKind::Plan);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    let bodies = [
        MAIN_BODY.to_owned(),
        ANALYSIS_BODY.to_owned(),
        decision_body("first"),
    ];
    for (entry, body) in entries.iter().zip(&bodies) {
        let got = blobs.get(&entry.sha256).await.unwrap();
        assert_eq!(got, Some(canonical(body).into_bytes()), "{:?}", entry.kind);
    }
    let wrote: Vec<&str> = line["wrote"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step.as_str().unwrap())
        .collect();
    let at = |step: &str| wrote.iter().position(|s| *s == step).unwrap();
    assert!(at("store") < at("react"), "{line}");
    assert!(at("store") < at("record"), "{line}");
    assert_eq!(fake.writes()[0], FakeWrite::React { comment: COMMAND });
}

#[tokio::test]
async fn a_plan_approved_label_stores_and_records() {
    let (fake, entries) = approval(PackageKind::Plan);
    // The label alone: no command.
    let fake = {
        let without = world(PLAN_APPROVED);
        for comment in fake.comments(&issue()) {
            if comment.id != COMMAND {
                without.add_comment(&issue(), comment);
            }
        }
        add_artifact(&without, MAIN_NUMBER, MAIN_BODY);
        add_artifact(&without, ANALYSIS_NUMBER, ANALYSIS_BODY);
        add_artifact(&without, DECISION_NUMBER, &decision_body("first"));
        without
    };
    let blobs = MemoryBlobs::new();
    let line = run_label(&fake, &blobs, 6).await;
    let records = records(&fake);
    assert_eq!(records.len(), 1, "{line}");
    assert_eq!(
        decision::read(&records[0]),
        Some(Marker::Decision {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: None,
        })
    );
    assert_eq!(
        decision::bound(&records[0]),
        Some(Bound::Listed(entries.clone()))
    );
    assert_eq!(stored(&blobs, &entries).await, [true, true, true]);
    assert_eq!(updated(&fake), [DECISION_NUMBER], "{line}");
}

/// The three line-ending variants of a canonical body that the canonical form takes back.
fn variants(body: &str) -> [String; 3] {
    [
        body.replace('\n', "\r\n"),
        body.trim_end_matches('\n').to_owned(),
        format!("{body}\n"),
    ]
}

#[tokio::test]
async fn line_ending_variants_are_approved() {
    for variant in 0..3 {
        let (fake, entries) = approval(PackageKind::Plan);
        add_artifact(&fake, MAIN_NUMBER, &variants(MAIN_BODY)[variant]);
        add_artifact(&fake, ANALYSIS_NUMBER, &variants(ANALYSIS_BODY)[variant]);
        add_artifact(
            &fake,
            DECISION_NUMBER,
            &variants(&decision_body("first"))[variant],
        );
        let blobs = MemoryBlobs::new();
        let line = run(&fake, &blobs).await;
        assert_eq!(records(&fake).len(), 1, "variant {variant}: {line}");
        assert!(answers(&fake).is_empty(), "variant {variant}: {line}");
        assert_eq!(stored(&blobs, &entries).await, [true, true, true]);
    }
}

#[tokio::test]
async fn a_changed_byte_refuses_the_approval() {
    let (fake, entries) = approval(PackageKind::Plan);
    let changed = ANALYSIS_BODY.replace("One", "Two");
    add_artifact(&fake, ANALYSIS_NUMBER, &changed);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;

    assert!(records(&fake).is_empty(), "{line}");
    let answers = answers(&fake);
    assert_eq!(answers.len(), 1, "{line}");
    let answer = &answers[0];
    assert_eq!(decision::read(answer), Some(Marker::Answer(COMMAND)));
    assert!(answer.contains("analysis"), "{answer}");
    assert!(
        answer.contains(&format!("artefact {ANALYSIS_NUMBER}")),
        "{answer}"
    );
    assert!(answer.contains(&entries[1].sha256), "{answer}");
    assert!(
        answer.contains(&digest(canonical(&changed).as_bytes())),
        "{answer}"
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 1, "only the answer: {writes:?}");
    assert_eq!(
        fake.field(&issue(), &field_source()).as_deref(),
        Some(AWAITING_APPROVAL)
    );
    assert_eq!(fake.status(&issue()).as_deref(), Some(WAITING));
    assert_eq!(stored(&blobs, &entries).await, [false, false, false]);
    assert_eq!(line["judged"][0]["verdict"], "refused");
    assert_eq!(line["judged"][0]["check"], 12);
    assert_eq!(line["wrote"], serde_json::json!(["answer"]));
}

#[tokio::test]
async fn a_plan_approved_label_with_a_changed_byte_is_set_back() {
    let fake = world(PLAN_APPROVED);
    let decision = decision_body("first");
    let entries = vec![
        entry(ArtefactKind::Plan, MAIN_BODY, MAIN_NUMBER),
        entry(ArtefactKind::Decision, &decision, DECISION_NUMBER),
    ];
    add_artifact(&fake, MAIN_NUMBER, "# Main\n\nTwo steps.\n");
    add_artifact(&fake, DECISION_NUMBER, &decision);
    add_shadow(&fake);
    let body = package_body(PackageKind::Plan, &entries, &mode_line(DECISION_NUMBER));
    fake.add_comment(&issue(), comment_on(PACKAGE, BOT, 1, &body));
    let blobs = MemoryBlobs::new();
    let line = run_label(&fake, &blobs, 6).await;

    assert!(records(&fake).is_empty(), "{line}");
    let set_back = fake
        .writes()
        .into_iter()
        .find_map(|write| match write {
            FakeWrite::PostComment { body, .. }
                if decision::read(&body) == Some(Marker::SetBack(PACKAGE)) =>
            {
                Some(body)
            }
            _ => None,
        })
        .expect("a set-back");
    assert!(set_back.contains(&entries[0].sha256), "{set_back}");
    assert_eq!(
        fake.field(&issue(), &field_source()).as_deref(),
        Some(AWAITING_APPROVAL)
    );
    assert_eq!(stored(&blobs, &entries).await, [false, false]);
    assert!(updated(&fake).is_empty());
}

#[tokio::test]
async fn a_refused_blob_put_is_answered() {
    let (fake, entries) = approval(PackageKind::Design);
    let blobs = MemoryBlobs::with_limit(4);
    let line = run(&fake, &blobs).await;
    assert!(records(&fake).is_empty(), "{line}");
    let answers = answers(&fake);
    assert_eq!(answers.len(), 1, "{line}");
    assert!(answers[0].contains("design"), "{}", answers[0]);
    assert!(
        !fake
            .writes()
            .iter()
            .any(|w| matches!(w, FakeWrite::React { .. }))
    );
    assert_eq!(line["retry"], false);
    assert_eq!(stored(&blobs, &entries).await, [false, false]);
}

#[tokio::test]
async fn a_listed_number_with_no_artefact_is_refused() {
    let fake = world(AWAITING_APPROVAL);
    let entries = vec![
        entry(ArtefactKind::Design, MAIN_BODY, MAIN_NUMBER),
        entry(ArtefactKind::Analysis, ANALYSIS_BODY, 9),
    ];
    add_artifact(&fake, MAIN_NUMBER, MAIN_BODY);
    let body = package_body(PackageKind::Design, &entries, "");
    fake.add_comment(&issue(), comment_on(PACKAGE, BOT, 1, &body));
    fake.add_comment(&issue(), comment_on(COMMAND, MAINTAINER, 5, "approve"));
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert!(records(&fake).is_empty(), "{line}");
    let answers = answers(&fake);
    assert_eq!(answers.len(), 1, "{line}");
    assert!(answers[0].contains("artefact 9"), "{}", answers[0]);
    assert_eq!(line["retry"], false);
    assert_eq!(line["outcome"], "judged");
}

#[tokio::test]
async fn a_failed_artefact_read_leaves_the_command_open() {
    let (fake, entries) = approval(PackageKind::Plan);
    fake.fail_artifact_reads(&issue(), ANALYSIS_NUMBER);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "failed", "{line}");
    assert_eq!(line["retry"], true);
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert_eq!(stored(&blobs, &entries).await, [false, false, false]);

    fake.serve_artifact_reads(&issue(), ANALYSIS_NUMBER);
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(line["retry"], false);
    assert_binds(&fake, PackageKind::Plan, &entries);
}

#[tokio::test]
async fn a_package_without_a_list_posts_no_record() {
    let fake = world(AWAITING_APPROVAL);
    let body = format!(
        "{}\n{}\n\nPlease approve.\n",
        PackageKind::Plan.marker(),
        PackageKind::Plan.digest_line(&digest(MAIN_BODY.as_bytes()))
    );
    fake.add_comment(&issue(), comment_on(PACKAGE, BOT, 1, &body));
    fake.add_comment(&issue(), comment_on(COMMAND, MAINTAINER, 5, "approve"));
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert!(records(&fake).is_empty(), "{line}");
    let answers = answers(&fake);
    assert_eq!(answers.len(), 1, "{line}");
    assert!(answers[0].contains("binding list"), "{}", answers[0]);
    assert_eq!(line["judged"][0]["check"], 11);
}

#[tokio::test]
async fn round_two_binds_its_own_decision_artefact() {
    let (fake, _) = approval(PackageKind::Plan);
    let blobs = MemoryBlobs::new();
    run(&fake, &blobs).await;
    assert_eq!(records(&fake).len(), 1);
    assert_eq!(updated(&fake), [DECISION_NUMBER]);
    let round_one_reads = fake.artifact_reads(&issue(), DECISION_NUMBER);

    // Round 2: a new plan and its own decision artefact, under a new package.
    fake.put_field(&issue(), field_source(), AWAITING_APPROVAL);
    let plan_two = "# Main\n\nTwo steps.\n";
    let decision_two = decision_body("second");
    add_artifact(&fake, 4, plan_two);
    add_artifact(&fake, 5, &decision_two);
    let entries = vec![
        entry(ArtefactKind::Plan, plan_two, 4),
        entry(ArtefactKind::Analysis, ANALYSIS_BODY, ANALYSIS_NUMBER),
        entry(ArtefactKind::Decision, &decision_two, 5),
    ];
    let body = package_body(PackageKind::Plan, &entries, &mode_line(5));
    // After round 1's record, which the fake stamped at its current time.
    fake.add_comment(&issue(), comment_at(20, BOT, "2026-12-08T12:00:00Z", &body));
    fake.add_comment(
        &issue(),
        comment_at(21, MAINTAINER, "2026-12-08T12:05:00Z", "approve"),
    );
    fake.set_now("2026-12-08T13:00:00Z");
    let line = run(&fake, &blobs).await;

    assert_eq!(records(&fake).len(), 2, "{line}");
    assert!(answers(&fake).is_empty(), "{line}");
    assert_eq!(updated(&fake), [DECISION_NUMBER, 5], "{line}");
    assert_eq!(
        fake.artifact_reads(&issue(), DECISION_NUMBER),
        round_one_reads,
        "round 2 never reads round 1's decision artefact"
    );
    assert_eq!(
        decision::bound(&records(&fake)[1]).and_then(|b| b.decision_number()),
        Some(5)
    );
}

/// The record a crash may have left: the maintainer's approval of the package binding `sha256`,
/// answering the command, binding `entries`.
fn left_record(sha256: &str, entries: &[BindingEntry]) -> Comment {
    let approver = Login(MAINTAINER.to_owned());
    let body = decision::record(
        &Messages::builtin(),
        &Record {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            answer: Some(COMMAND),
            approver: &approver,
            time: &time(5),
            package_url: &comment_url(PACKAGE),
            sha256,
            entries,
            note: "",
        },
    )
    .expect("the default renders")
    .text;
    comment_on(RECORD, KEEPER, 6, &body)
}

#[tokio::test]
async fn a_retried_decision_write_reads_the_number_from_the_record() {
    let (fake, entries) = approval(PackageKind::Plan);
    fake.add_comment(&issue(), left_record(&entries[0].sha256, &entries));
    fake.put_field(&issue(), field_source(), PLAN_APPROVED);
    // The artefact no longer matches its entry, as an earlier edit could leave it.
    add_artifact(&fake, DECISION_NUMBER, &decision_body("changed"));
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;

    assert!(answers(&fake).is_empty(), "{line}");
    assert!(records(&fake).is_empty(), "{line}");
    assert_eq!(updated(&fake), [DECISION_NUMBER], "{line}");
    // The edit's own read, and no other.
    assert_eq!(fake.artifact_reads(&issue(), DECISION_NUMBER), 1);
    assert_eq!(fake.artifact_reads(&issue(), MAIN_NUMBER), 0);
    assert_eq!(fake.artifact_reads(&issue(), ANALYSIS_NUMBER), 0);
    assert_eq!(stored(&blobs, &entries).await, [false, false, false]);
    assert!(!line["wrote"].as_array().unwrap().contains(&"store".into()));

    // Once decided, a later pass reads it once more and writes nothing.
    let again = run(&fake, &blobs).await;
    assert_eq!(updated(&fake), [DECISION_NUMBER], "{again}");
}

#[tokio::test]
async fn an_old_record_writes_no_decision_artefact() {
    let (fake, entries) = approval(PackageKind::Plan);
    fake.add_comment(&issue(), left_record(&entries[0].sha256, &[]));
    fake.put_field(&issue(), field_source(), PLAN_APPROVED);
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;

    assert!(updated(&fake).is_empty(), "{line}");
    assert_eq!(fake.artifact_reads(&issue(), DECISION_NUMBER), 0);
    assert_eq!(line["outcome"], "failed", "{line}");
    assert!(
        line["detail"]
            .as_str()
            .unwrap()
            .contains(&comment_url(RECORD)),
        "{line}"
    );
    assert!(
        fake.writes()
            .iter()
            .any(|w| matches!(w, FakeWrite::EditComment { comment, .. } if *comment == SHADOW)),
        "the shadow line is still filled: {line}"
    );
    assert_eq!(stored(&blobs, &entries).await, [false, false, false]);
}

#[tokio::test]
async fn the_decision_number_comes_from_the_record() {
    let fake = world(AWAITING_APPROVAL);
    let decision = decision_body("first");
    let entries = vec![
        entry(ArtefactKind::Plan, MAIN_BODY, MAIN_NUMBER),
        entry(ArtefactKind::Decision, &decision, DECISION_NUMBER),
    ];
    add_artifact(&fake, MAIN_NUMBER, MAIN_BODY);
    add_artifact(&fake, DECISION_NUMBER, &decision);
    // The Mode line links another decision artefact, which is never touched.
    add_artifact(&fake, 8, &decision_body("other"));
    add_shadow(&fake);
    let body = package_body(PackageKind::Plan, &entries, &mode_line(8));
    fake.add_comment(&issue(), comment_on(PACKAGE, BOT, 1, &body));
    fake.add_comment(&issue(), comment_on(COMMAND, MAINTAINER, 5, "approve"));
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(updated(&fake), [DECISION_NUMBER], "{line}");
    assert_eq!(fake.artifact_reads(&issue(), 8), 0);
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

#[tokio::test]
async fn the_plane_posts_the_fixture_record() {
    let fake = world(AWAITING_APPROVAL);
    fake.add_comment(
        &issue(),
        Comment {
            url: fixture::PACKAGE_URL.to_owned(),
            ..comment_at(
                fixture::PACKAGE_ID,
                BOT,
                fixture::PACKAGE_TIME,
                fixture::PACKAGE,
            )
        },
    );
    fake.add_comment(
        &issue(),
        comment_at(
            fixture::SHADOW_ID,
            BOT,
            "2026-12-08T08:00:00Z",
            &format!("## Shadow record\n\n{PENDING_DECISION}\n"),
        ),
    );
    add_artifact(&fake, fixture::PLAN_NUMBER, fixture::PLAN);
    add_artifact(&fake, fixture::ANALYSIS_NUMBER, fixture::ANALYSIS);
    add_artifact(&fake, fixture::DECISION_NUMBER, fixture::DECISION);
    fake.add_comment(
        &issue(),
        comment_at(
            fixture::COMMAND_ID,
            MAINTAINER,
            fixture::TIME,
            fixture::COMMAND,
        ),
    );
    let blobs = MemoryBlobs::new();
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    let records = records(&fake);
    assert_eq!(records.len(), 1, "{line}");
    assert_fixture_record(&records[0]);
    assert_eq!(updated(&fake), [fixture::DECISION_NUMBER], "{line}");
}
