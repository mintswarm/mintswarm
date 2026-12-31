//! The approval judge: the judging cases of the retired session watcher's selftest, ported with
//! its slash approve command as `approve` and the dogfood markers as `render::decision` markers; one case
//! per check of design #548 §6.3, their order, the binding per package kind, a widened
//! footprint, relayed steers, and when the approver is needed; and check 11, the binding list an
//! approve needs. Outcome classes only.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_config::{AWAITING_APPROVAL, Action, ActionTable, ActionTrust, People, Stage};
use mintswarm_core::approvals::judge::{
    Approver, ApproverNotRead, Binding, Facts, Judged, Refusal, Verdict, deciders, decision_before,
    judge, latest_package, needs_approver, placed,
};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::field::{FieldChange, FieldChangeKind};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Comment, Issue, IssueType, Login, RepoRole};
use mintswarm_rules::command::{BindingEntry, Command, Hint, PackageKind, binding_list};
use mintswarm_rules::render::decision::{self, Marker, Ruling};
use mintswarm_rules::render::message::{Messages, Reason};

const BOT: &str = "mintswarm-dev-keeper[bot]";
const OWNER: &str = "zmij";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn url(id: u64) -> String {
    format!("https://github.com/mintswarm/mintswarm/issues/81#issuecomment-{id}")
}

fn at(minute: u32) -> String {
    format!("2026-11-24T10:{minute:02}:00Z")
}

/// A comment by a person, posted at `minute` and never edited.
fn comment(id: u64, login: &str, minute: u32, body: &str) -> Comment {
    Comment {
        id,
        author: Login(login.to_owned()),
        author_is_bot: false,
        body: body.to_owned(),
        created_at: at(minute),
        updated_at: at(minute),
        url: url(id),
    }
}

/// A comment by an account the tracker flags as a bot.
fn bot_comment(id: u64, login: &str, minute: u32, body: &str) -> Comment {
    Comment {
        author_is_bot: true,
        ..comment(id, login, minute, body)
    }
}

/// The binding list of a `kind` package binding `sha256`: its main entry and an analysis.
fn entries(kind: PackageKind, sha256: &str) -> Vec<BindingEntry> {
    vec![
        BindingEntry {
            kind: kind.artefact_kind(),
            sha256: sha256.to_owned(),
            number: 2,
        },
        BindingEntry {
            kind: ArtefactKind::Analysis,
            sha256: "c".repeat(64),
            number: 1,
        },
    ]
}

fn package_body(kind: PackageKind, sha256: &str) -> String {
    format!(
        "{}\n{}\n{}\nPlease approve.",
        kind.marker(),
        kind.digest_line(sha256),
        binding_list(&entries(kind, sha256))
    )
}

/// A `kind` package binding `sha256` without a binding list.
fn unlisted_body(kind: PackageKind, sha256: &str) -> String {
    format!(
        "{}\n{}\nPlease approve.",
        kind.marker(),
        kind.digest_line(sha256)
    )
}

/// A plan package by the plane.
fn package(id: u64, minute: u32) -> Comment {
    bot_comment(id, BOT, minute, &package_body(PackageKind::Plan, SHA))
}

/// A record by the plane answering `answer`.
fn record(id: u64, minute: u32, answer: u64) -> Comment {
    let marker = Marker::Decision {
        kind: PackageKind::Plan,
        ruling: Ruling::Approved,
        answer: Some(answer),
    };
    bot_comment(id, BOT, minute, &marker.lines())
}

/// An answer by the plane to `answer`, with `text` after the marker.
fn answer(id: u64, minute: u32, answer: u64, text: &str) -> Comment {
    let body = format!("{}{text}", Marker::Answer(answer).lines());
    bot_comment(id, BOT, minute, &body)
}

fn issue(author: &str) -> Issue {
    Issue {
        number: IssueNumber(81),
        title: "An issue".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: Vec::new(),
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login(author.to_owned()),
        author_is_bot: false,
        url: "https://github.com/mintswarm/mintswarm/issues/81".to_owned(),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn owner_rows() -> ActionTable {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    ActionTable::default()
        .with(Action::ApprovePlan, owner.clone())
        .with(Action::ApproveDesign, owner.clone())
        .with(Action::ApproveDecomposition, owner)
}

/// Everything a case may change, with the dogfood selftest's defaults: issue 81 by `zmij`,
/// trusted, owned by `zmij` with write access, awaiting approval.
struct Case {
    comments: Vec<Comment>,
    issue: Issue,
    trusted: bool,
    owner: Login,
    approver: Option<Approver<'static>>,
    role: RepoRole,
    state: String,
    /// The `msw-state` history, `None` when not read.
    history: Option<Vec<FieldChange>>,
    actions: ActionTable,
    self_logins: Vec<Login>,
}

fn case(comments: Vec<Comment>) -> Case {
    Case {
        comments,
        issue: issue(OWNER),
        trusted: true,
        owner: Login(OWNER.to_owned()),
        approver: None,
        role: RepoRole::Write,
        state: AWAITING_APPROVAL.to_owned(),
        history: None,
        actions: owner_rows(),
        self_logins: vec![Login(BOT.to_owned())],
    }
}

impl Case {
    fn run(&self) -> Result<Vec<Judged>, ApproverNotRead> {
        let approver = self.approver.unwrap_or(Approver::Owner {
            login: &self.owner,
            role: self.role,
        });
        judge(&Facts {
            issue: &self.issue,
            comments: &self.comments,
            trusted: self.trusted,
            approver,
            state: &self.state,
            history: self.history.as_deref(),
            actions: &self.actions,
            self_logins: &self.self_logins,
        })
    }

    /// Each outcome's comment and class.
    fn classes(&self) -> Vec<(u64, Class)> {
        self.run()
            .unwrap()
            .into_iter()
            .map(|judged| (judged.comment, Class::of(&judged.verdict)))
            .collect()
    }
}

/// An outcome's class.
#[derive(Debug, PartialEq, Eq)]
enum Class {
    Approve,
    Changes,
    Reject,
    Check(u8),
    Help(Option<PackageKind>),
    Hint(Option<PackageKind>),
}

impl Class {
    fn of(verdict: &Verdict) -> Self {
        match verdict {
            Verdict::Approve { .. } => Class::Approve,
            Verdict::Changes { .. } => Class::Changes,
            Verdict::Reject { .. } => Class::Reject,
            Verdict::Refused(refusal) => Class::Check(refusal.check()),
            Verdict::Help { context } => Class::Help(*context),
            Verdict::Hint { context, .. } => Class::Hint(*context),
        }
    }
}

fn refusal_of(case: &Case, id: u64) -> Refusal {
    let judged = case.run().unwrap();
    let found = judged.iter().find(|judged| judged.comment == id).unwrap();
    match &found.verdict {
        Verdict::Refused(refusal) => refusal.clone(),
        other => panic!("{other:?}"),
    }
}

// The 14 judging checks of the retired session watcher's selftest section.

#[test]
fn a_trusted_command_after_the_package_approves() {
    let case = case(vec![package(10, 0), comment(11, OWNER, 5, "approve")]);
    assert_eq!(case.classes(), [(11, Class::Approve)]);
}

#[test]
fn a_note_crlf_and_the_login_in_another_case_approve() {
    let case = case(vec![
        package(10, 0),
        comment(11, "ZMIJ", 5, "Approve \r\nlooks good"),
    ]);
    assert_eq!(case.classes(), [(11, Class::Approve)]);
    let judged = case.run().unwrap();
    assert!(matches!(&judged[0].verdict, Verdict::Approve { note, .. } if note == "looks good"));
}

#[test]
fn a_login_that_is_not_the_owner_is_refused() {
    let case = case(vec![package(10, 0), comment(11, "mallory", 5, "approve")]);
    assert_eq!(case.classes(), [(11, Class::Check(3))]);
    assert_eq!(refusal_of(&case, 11), Refusal::NotOwner);
}

#[test]
fn a_bot_login_is_refused() {
    let case = case(vec![
        package(10, 0),
        bot_comment(11, "helper[bot]", 5, "approve"),
    ]);
    assert_eq!(case.classes(), [(11, Class::Check(1))]);
}

#[test]
fn an_account_of_type_bot_is_refused() {
    let case = case(vec![package(10, 0), bot_comment(11, OWNER, 5, "approve")]);
    assert_eq!(case.classes(), [(11, Class::Check(1))]);
}

#[test]
fn an_issue_not_awaiting_approval_is_refused() {
    let mut case = case(vec![package(10, 0), comment(11, OWNER, 5, "approve")]);
    case.state = "implementing".to_owned();
    assert_eq!(case.classes(), [(11, Class::Check(5))]);
}

#[test]
fn an_issue_with_no_marked_package_is_refused() {
    let case = case(vec![
        bot_comment(10, BOT, 0, "An unmarked package"),
        comment(11, OWNER, 5, "approve"),
    ]);
    assert_eq!(case.classes(), [(11, Class::Check(6))]);
}

#[test]
fn a_command_before_the_latest_package_is_refused() {
    let case = case(vec![
        package(9, 0),
        comment(11, OWNER, 5, "approve"),
        package(12, 10),
    ]);
    assert_eq!(case.classes(), [(11, Class::Check(7))]);
}

#[test]
fn an_edited_command_is_refused() {
    let mut edited = comment(11, OWNER, 5, "approve");
    edited.updated_at = at(7);
    let case = case(vec![package(10, 0), edited]);
    assert_eq!(case.classes(), [(11, Class::Check(8))]);
}

#[test]
fn a_second_valid_command_is_already_decided() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        comment(12, OWNER, 6, "approve"),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Approve), (12, Class::Check(9))]
    );
}

#[test]
fn an_answered_command_gives_nothing_and_a_later_one_is_already_decided() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        record(13, 6, 11),
        comment(14, OWNER, 7, "approve"),
    ]);
    assert_eq!(case.classes(), [(14, Class::Check(9))]);
}

#[test]
fn a_command_answered_with_a_refusal_is_not_judged_again() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        answer(
            13,
            6,
            11,
            "Not done: `the issue is not awaiting approval`\n",
        ),
        comment(14, OWNER, 7, "approve"),
    ]);
    assert_eq!(case.classes(), [(14, Class::Approve)]);
}

#[test]
fn an_approval_of_an_earlier_package_leaves_the_current_one_open() {
    let case = case(vec![
        package(9, 0),
        comment(11, OWNER, 1, "approve"),
        record(12, 2, 11),
        package(10, 3),
        comment(14, OWNER, 5, "approve"),
    ]);
    assert_eq!(case.classes(), [(14, Class::Approve)]);
}

#[test]
fn an_answer_marker_from_a_person_does_not_answer_and_the_planes_command_is_a_bots() {
    let case = case(vec![
        package(10, 0),
        comment(11, "mallory", 5, "approve"),
        comment(12, "mallory", 6, &Marker::Answer(11).lines()),
        bot_comment(13, BOT, 7, "approve"),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Check(3)), (13, Class::Check(1))]
    );
}

// The help and hint cases.

#[test]
fn help_with_a_plan_package_carries_plan() {
    let case = case(vec![package(10, 0), comment(11, OWNER, 5, "help\napprove")]);
    assert_eq!(case.classes(), [(11, Class::Help(Some(PackageKind::Plan)))]);
}

#[test]
fn help_after_a_decomposition_package_carries_decomposition() {
    let decomposition = bot_comment(
        10,
        BOT,
        1,
        &format!(
            "{}\npackage: none\nPlease approve.",
            PackageKind::Decomposition.marker()
        ),
    );
    let case = case(vec![
        package(9, 0),
        decomposition,
        comment(11, OWNER, 5, "help"),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Help(Some(PackageKind::Decomposition)))]
    );
}

#[test]
fn help_after_a_design_package_carries_design() {
    let design = bot_comment(
        10,
        BOT,
        0,
        &format!("{}\nPlease approve.", PackageKind::Design.marker()),
    );
    let case = case(vec![design, comment(11, OWNER, 5, "help")]);
    assert_eq!(
        case.classes(),
        [(11, Class::Help(Some(PackageKind::Design)))]
    );
}

#[test]
fn help_while_implementing_carries_none() {
    let mut case = case(vec![package(10, 0), comment(11, OWNER, 5, "help")]);
    case.state = "implementing".to_owned();
    assert_eq!(case.classes(), [(11, Class::Help(None))]);
}

#[test]
fn a_help_and_a_hint_answered_by_the_plane_give_nothing() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "help"),
        comment(12, OWNER, 6, "aprove"),
        answer(13, 7, 11, "Commands"),
        answer(14, 8, 12, "Did you mean"),
    ]);
    assert_eq!(case.classes(), []);
}

#[test]
fn an_answer_marker_from_a_person_does_not_answer_a_help() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "help"),
        comment(12, "mallory", 6, &Marker::Answer(11).lines()),
    ]);
    assert_eq!(case.classes(), [(11, Class::Help(Some(PackageKind::Plan)))]);
}

#[test]
fn a_help_and_a_near_miss_from_another_bot_give_nothing() {
    let case = case(vec![
        package(10, 0),
        bot_comment(11, "helper[bot]", 5, "help"),
        bot_comment(12, "helper[bot]", 6, "aprove"),
    ]);
    assert_eq!(case.classes(), []);
}

#[test]
fn hint_help_and_approve_come_out_in_comment_order() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "aprove"),
        comment(12, OWNER, 6, "help"),
        comment(13, OWNER, 7, "approve"),
    ]);
    let plan = Some(PackageKind::Plan);
    assert_eq!(
        case.classes(),
        [
            (11, Class::Hint(plan)),
            (12, Class::Help(plan)),
            (13, Class::Approve)
        ]
    );
}

// One case per check, and their order.

#[test]
fn each_check_has_its_own_refusal() {
    let approve = || comment(11, OWNER, 5, "approve");

    let flagged = case(vec![package(10, 0), bot_comment(11, OWNER, 5, "approve")]);
    assert_eq!(refusal_of(&flagged, 11), Refusal::Bot);

    let mut untrusted = case(vec![package(10, 0), approve()]);
    untrusted.trusted = false;
    assert_eq!(refusal_of(&untrusted, 11), Refusal::Untrusted);

    let mut no_row = case(vec![package(10, 0), approve()]);
    no_row.actions = ActionTable::default();
    assert_eq!(
        refusal_of(&no_row, 11),
        Refusal::NotTrustedWith(Action::ApprovePlan)
    );

    let mut no_owner = case(vec![package(10, 0), approve()]);
    no_owner.approver = Some(Approver::NoOwner);
    assert_eq!(refusal_of(&no_owner, 11), Refusal::NoOwner);

    let not_owner = case(vec![package(10, 0), comment(11, "mallory", 5, "approve")]);
    assert_eq!(refusal_of(&not_owner, 11), Refusal::NotOwner);

    let mut read_only = case(vec![package(10, 0), approve()]);
    read_only.role = RepoRole::Read;
    assert_eq!(
        refusal_of(&read_only, 11),
        Refusal::NoWriteAccess(RepoRole::Read)
    );

    let mut planning = case(vec![package(10, 0), approve()]);
    planning.state = "planning".to_owned();
    assert_eq!(
        refusal_of(&planning, 11),
        Refusal::NotAwaiting("planning".to_owned())
    );

    let no_package = case(vec![approve()]);
    assert_eq!(refusal_of(&no_package, 11), Refusal::NoPackage);

    // A newer package without a well-formed digest line leaves no current package.
    let not_current = case(vec![
        package(9, 0),
        bot_comment(10, BOT, 1, PackageKind::Plan.marker()),
        approve(),
    ]);
    assert_eq!(refusal_of(&not_current, 11), Refusal::NoPackage);

    let predates = case(vec![approve(), package(12, 10)]);
    assert_eq!(refusal_of(&predates, 11), Refusal::Predates);

    // The same time breaks by comment id.
    let same_time = case(vec![package(12, 5), approve()]);
    assert_eq!(refusal_of(&same_time, 11), Refusal::Predates);

    let mut edited = approve();
    edited.updated_at = at(6);
    let edited = case(vec![package(10, 0), edited]);
    assert_eq!(refusal_of(&edited, 11), Refusal::Edited);

    let recorded = case(vec![
        package(10, 0),
        bot_comment(
            12,
            BOT,
            3,
            &Marker::Decision {
                kind: PackageKind::Plan,
                ruling: Ruling::Rejected,
                answer: None,
            }
            .lines(),
        ),
        approve(),
    ]);
    assert_eq!(refusal_of(&recorded, 11), Refusal::AlreadyDecided);

    let checks: Vec<u8> = [
        Refusal::Bot,
        Refusal::Untrusted,
        Refusal::NotTrustedWith(Action::ApprovePlan),
        Refusal::NoOwner,
        Refusal::NotOwner,
        Refusal::NoWriteAccess(RepoRole::Read),
        Refusal::NotAwaiting("planning".to_owned()),
        Refusal::NoPackage,
        Refusal::Predates,
        Refusal::Edited,
        Refusal::AlreadyDecided,
    ]
    .iter()
    .map(Refusal::check)
    .collect();
    assert_eq!(checks, [1, 2, 3, 3, 3, 4, 5, 6, 7, 8, 9]);
}

#[test]
fn a_people_none_row_refuses_at_check_three_for_every_kind() {
    for (kind, action) in [
        (PackageKind::Plan, Action::ApprovePlan),
        (PackageKind::Design, Action::ApproveDesign),
        (PackageKind::Decomposition, Action::ApproveDecomposition),
    ] {
        let mut case = case(vec![
            bot_comment(10, BOT, 0, &package_body(kind, SHA)),
            comment(11, OWNER, 5, "approve"),
        ]);
        case.actions = owner_rows().with(action, ActionTrust::default());
        assert_eq!(refusal_of(&case, 11), Refusal::NotTrustedWith(action));
    }
}

#[test]
fn the_first_failing_check_is_reported() {
    let mut bot_edited = bot_comment(11, "helper[bot]", 5, "approve");
    bot_edited.updated_at = at(6);
    let mut several = case(vec![package(10, 0), bot_edited]);
    several.state = "planning".to_owned();
    assert_eq!(several.classes(), [(11, Class::Check(1))]);

    let mut predates_edited = comment(11, OWNER, 5, "approve");
    predates_edited.updated_at = at(20);
    let case = case(vec![predates_edited, package(12, 10)]);
    assert_eq!(case.classes(), [(11, Class::Check(7))]);
}

#[test]
fn a_passing_command_binds_its_package_of_every_kind() {
    for kind in PackageKind::ALL {
        let case = case(vec![
            bot_comment(10, BOT, 0, &package_body(kind, SHA)),
            comment(11, OWNER, 5, "approve"),
        ]);
        let judged = case.run().unwrap();
        let expected = Binding {
            kind,
            package_url: url(10),
            package_id: 10,
            sha256: SHA.to_owned(),
            entries: entries(kind, SHA),
        };
        assert!(
            matches!(&judged[..], [Judged { verdict: Verdict::Approve { binding, .. }, .. }] if *binding == expected),
            "{kind:?}: {judged:?}"
        );
    }
}

#[test]
fn a_passing_reject_binds_the_package() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "reject\nNot yet."),
    ]);
    assert_eq!(case.classes(), [(11, Class::Reject)]);
    let judged = case.run().unwrap();
    assert!(matches!(
        &judged[0].verdict,
        Verdict::Reject { binding, note } if binding.sha256 == SHA && note == "Not yet."
    ));
}

#[test]
fn a_passing_changes_binds_the_package_with_its_note() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "changes\nSplit the reader."),
    ]);
    assert_eq!(case.classes(), [(11, Class::Changes)]);
    let judged = case.run().unwrap();
    assert!(matches!(
        &judged[0].verdict,
        Verdict::Changes { binding, note } if binding.sha256 == SHA && note == "Split the reader."
    ));
}

#[test]
fn a_changes_by_someone_else_is_refused_as_a_reject_is() {
    let case = case(vec![package(10, 0), comment(11, "mallory", 5, "changes")]);
    assert_eq!(case.classes(), [(11, Class::Check(3))]);
    assert_eq!(refusal_of(&case, 11), Refusal::NotOwner);
    let own = [Login(BOT.to_owned())];
    let comments = [package(10, 0), comment(11, "mallory", 5, "changes")];
    assert!(needs_approver(&comments, &own));
}

#[test]
fn a_changes_decides_the_package_and_needs_no_binding_list() {
    let case = case(vec![
        bot_comment(10, BOT, 0, &unlisted_body(PackageKind::Plan, SHA)),
        comment(11, OWNER, 5, "changes"),
        comment(12, OWNER, 6, "approve"),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Changes), (12, Class::Check(9))]
    );
}

#[test]
fn a_widened_footprint_binds_a_later_approve_to_the_new_digest() {
    let widened = bot_comment(12, BOT, 10, &package_body(PackageKind::Plan, SHA_B));
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        widened,
        comment(13, OWNER, 15, "approve"),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Check(7)), (13, Class::Approve)]
    );
    let judged = case.run().unwrap();
    assert!(matches!(
        &judged[1].verdict,
        Verdict::Approve { binding, .. } if binding.sha256 == SHA_B && binding.package_url == url(12)
    ));
}

#[test]
fn comments_are_judged_in_time_order_whatever_the_read_order() {
    let case = case(vec![
        comment(12, OWNER, 6, "approve"),
        comment(11, OWNER, 5, "approve"),
        package(10, 0),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Approve), (12, Class::Check(9))]
    );
}

// Relayed approval steers are no approval form: the plane's own comment with an approve line
// is a bot's, whatever markers and digest it carries.

fn steer(sha256: &str) -> String {
    format!(
        "<!-- mintswarm: steer -->\n<!-- mintswarm: approval steer -->\n\nApprove\n\n{}\n",
        PackageKind::Plan.digest_line(sha256)
    )
}

#[test]
fn a_relayed_steer_with_the_current_digest_does_not_approve() {
    let case = case(vec![package(10, 0), bot_comment(11, BOT, 5, &steer(SHA))]);
    assert_eq!(case.classes(), [(11, Class::Check(1))]);
}

#[test]
fn a_relayed_steer_with_a_stale_digest_is_refused() {
    let case = case(vec![package(10, 0), bot_comment(11, BOT, 5, &steer(SHA_B))]);
    assert_eq!(case.classes(), [(11, Class::Check(1))]);
}

#[test]
fn a_bot_approve_without_steer_markers_is_refused_as_a_bot() {
    let mut unflagged = comment(13, BOT, 7, "Approve");
    unflagged.author_is_bot = false;
    let case = case(vec![
        package(10, 0),
        bot_comment(11, "helper[bot]", 5, "Approve"),
        bot_comment(12, "relay", 6, "Approve"),
        unflagged,
    ]);
    assert_eq!(
        case.classes(),
        [
            (11, Class::Check(1)),
            (12, Class::Check(1)),
            (13, Class::Check(1))
        ]
    );
}

// When the approver is needed.

#[test]
fn only_an_open_approve_or_reject_by_a_person_needs_the_approver() {
    let own = [Login(BOT.to_owned())];
    let help = [package(10, 0), comment(11, OWNER, 5, "help")];
    assert!(!needs_approver(&help, &own));
    let approve = [package(10, 0), comment(11, OWNER, 5, "approve")];
    assert!(needs_approver(&approve, &own));
    let reject = [package(10, 0), comment(11, "mallory", 5, "reject")];
    assert!(needs_approver(&reject, &own));
    let by_bot = [package(10, 0), bot_comment(11, "helper[bot]", 5, "approve")];
    assert!(!needs_approver(&by_bot, &own));
    let answered = [
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        record(12, 6, 11),
    ];
    assert!(!needs_approver(&answered, &own));
}

#[test]
fn an_approve_without_the_approver_read_is_an_error() {
    let mut not_read = case(vec![package(10, 0), comment(11, OWNER, 5, "approve")]);
    not_read.approver = Some(Approver::NotRead);
    assert_eq!(not_read.run(), Err(ApproverNotRead));

    // Help needs no approver, nor does an untrusted issue's command.
    let mut help = case(vec![package(10, 0), comment(11, OWNER, 5, "help")]);
    help.approver = Some(Approver::NotRead);
    assert!(help.run().is_ok());
    let mut untrusted = case(vec![package(10, 0), comment(11, OWNER, 5, "approve")]);
    untrusted.approver = Some(Approver::NotRead);
    untrusted.trusted = false;
    assert_eq!(untrusted.classes(), [(11, Class::Check(2))]);
}

#[test]
fn the_latest_package_is_the_planes_own() {
    let own = [Login(BOT.to_owned())];
    let comments = [
        package(10, 0),
        comment(11, "mallory", 5, &package_body(PackageKind::Design, SHA_B)),
    ];
    let latest = latest_package(&comments, &own).unwrap();
    assert_eq!(latest.comment.id, 10);
    assert_eq!(latest.kind, PackageKind::Plan);
    assert_eq!(latest.sha256.as_deref(), Some(SHA));
}

// A reject that names a target stage, and partial readings.

#[test]
fn a_targeted_reject_is_refused_and_releases_nothing() {
    let targeted = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "reject plan\nWrong direction."),
    ]);
    assert_eq!(targeted.classes(), [(11, Class::Check(10))]);
    let refusal = refusal_of(&targeted, 11);
    assert_eq!(refusal, Refusal::TargetNotActedOn(Stage::Plan));
    assert!(refusal.reason().contains("`plan`"), "{refusal}");

    // It decides nothing, so a later bare reject still decides.
    let later = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "reject plan\nWrong direction."),
        comment(12, OWNER, 6, "reject"),
    ]);
    assert_eq!(
        later.classes(),
        [(11, Class::Check(10)), (12, Class::Reject)]
    );
}

#[test]
fn a_targeted_reject_fails_its_earlier_checks_first() {
    let case = case(vec![
        package(10, 0),
        comment(11, "mallory", 5, "reject plan"),
    ]);
    assert_eq!(case.classes(), [(11, Class::Check(3))]);
}

#[test]
fn a_targeted_reject_needs_the_approver_but_does_not_come_before_a_label() {
    let own = [Login(BOT.to_owned())];
    let owner = Login(OWNER.to_owned());
    let targeted = [package(10, 0), comment(11, OWNER, 5, "reject analysis")];
    assert!(needs_approver(&targeted, &own));
    let approver = Approver::Owner {
        login: &owner,
        role: RepoRole::Write,
    };
    assert!(!decision_before(&targeted, &own, &approver, &at(9)));
    let bare = [package(10, 0), comment(11, OWNER, 5, "reject")];
    assert!(decision_before(&bare, &own, &approver, &at(9)));
}

#[test]
fn a_partial_line_gives_no_outcome() {
    let comments = vec![package(10, 0), comment(11, OWNER, 5, "reject the plan")];
    assert!(!needs_approver(&comments, &[Login(BOT.to_owned())]));
    let case = case(comments);
    assert_eq!(case.classes(), []);
}

#[test]
fn a_partial_line_keeps_the_hint_of_a_near_miss() {
    let case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approved\nreject the plan"),
    ]);
    let judged = case.run().unwrap();
    assert_eq!(judged.len(), 1);
    assert_eq!(
        judged[0].verdict,
        Verdict::Hint {
            hint: Hint::DidYouMean(Command::Approve),
            context: Some(PackageKind::Plan),
        }
    );
}

#[test]
fn an_approve_without_a_binding_list_is_refused() {
    for kind in PackageKind::ALL {
        let case = case(vec![
            bot_comment(10, BOT, 0, &unlisted_body(kind, SHA)),
            comment(11, OWNER, 5, "approve"),
        ]);
        assert_eq!(case.classes(), [(11, Class::Check(11))], "{kind:?}");
        let refusal = refusal_of(&case, 11);
        assert_eq!(refusal, Refusal::NoBindingList);
        assert!(refusal.reason().contains("binding list"), "{refusal}");
    }
}

#[test]
fn an_approve_with_an_unreadable_binding_list_is_refused() {
    let body = format!(
        "{}\n{}\n<!-- mintswarm: bindings\nplan {SHA} 2\n",
        PackageKind::Plan.marker(),
        PackageKind::Plan.digest_line(SHA)
    );
    let case = case(vec![
        bot_comment(10, BOT, 0, &body),
        comment(11, OWNER, 5, "approve"),
    ]);
    assert_eq!(case.classes(), [(11, Class::Check(11))]);
    let refusal = refusal_of(&case, 11);
    assert!(matches!(refusal, Refusal::BadBindingList(_)), "{refusal:?}");
    assert!(refusal.reason().contains("binding list"), "{refusal}");
}

#[test]
fn a_reject_needs_no_binding_list() {
    let case = case(vec![
        bot_comment(10, BOT, 0, &unlisted_body(PackageKind::Plan, SHA)),
        comment(11, OWNER, 5, "reject"),
    ]);
    let judged = case.run().unwrap();
    assert!(
        matches!(&judged[..], [Judged { verdict: Verdict::Reject { binding, .. }, .. }] if binding.entries.is_empty()),
        "{judged:?}"
    );
}

#[test]
fn a_refused_approve_leaves_the_package_open() {
    let case = case(vec![
        bot_comment(10, BOT, 0, &unlisted_body(PackageKind::Plan, SHA)),
        comment(11, OWNER, 5, "approve"),
        comment(12, OWNER, 6, "reject"),
    ]);
    assert_eq!(
        case.classes(),
        [(11, Class::Check(11)), (12, Class::Reject)]
    );
}

// Check 5 at the command's time, from the `msw-state` history.

/// The history of an issue whose `msw-state` was set to the first value at its time, then
/// changed to each next value at its time, as GitHub's issue field events give it.
fn moves(steps: &[(&str, &str)]) -> Vec<FieldChange> {
    let mut changes = Vec::new();
    let mut previous: Option<&str> = None;
    for (time, value) in steps {
        if let Some(previous) = previous {
            changes.push(FieldChange {
                at: (*time).to_owned(),
                kind: FieldChangeKind::Removed(Some(previous.to_owned())),
            });
        }
        changes.push(FieldChange {
            at: (*time).to_owned(),
            kind: FieldChangeKind::Added((*value).to_owned()),
        });
        previous = Some(value);
    }
    changes
}

/// A case whose issue is at `state` now, with `history`.
fn late(comments: Vec<Comment>, state: &str, history: Vec<FieldChange>) -> Case {
    let mut case = case(comments);
    case.state = state.to_owned();
    case.history = Some(history);
    case
}

/// Planning at minute 0, awaiting approval at minute 2, then `now` at minute 30.
fn awaited_then(now: &str) -> Vec<FieldChange> {
    moves(&[
        (&at(0), "planning"),
        (&at(2), AWAITING_APPROVAL),
        (&at(30), now),
    ])
}

#[test]
fn the_1612_sequence_places_its_approve_as_awaiting() {
    let history = moves(&[
        ("2026-12-12T19:17:54Z", "analysing"),
        ("2026-12-12T19:21:33Z", "planning"),
        ("2026-12-12T19:34:00Z", AWAITING_APPROVAL),
        ("2026-12-12T20:08:49Z", "in review"),
    ]);
    let mut package = package(10, 0);
    package.created_at = "2026-12-12T19:34:00Z".to_owned();
    package.updated_at = package.created_at.clone();
    let mut approve = comment(11, OWNER, 0, "approve");
    approve.created_at = "2026-12-12T19:36:35Z".to_owned();
    approve.updated_at = approve.created_at.clone();
    assert!(placed(&history, "in review"));
    let case = late(vec![package, approve], "in review", history);
    assert_eq!(case.classes(), [(11, Class::Approve)]);
}

#[test]
fn a_late_approve_posted_while_awaiting_passes_check_five() {
    for now in ["in review", "implementing", "planning"] {
        let case = late(
            vec![package(10, 3), comment(11, OWNER, 5, "approve")],
            now,
            awaited_then(now),
        );
        assert_eq!(case.classes(), [(11, Class::Approve)], "{now}");
    }
}

#[test]
fn an_approve_in_a_gap_out_of_awaiting_is_refused() {
    let history = moves(&[
        (&at(0), AWAITING_APPROVAL),
        (&at(4), "planning"),
        (&at(8), AWAITING_APPROVAL),
        (&at(30), "in review"),
    ]);
    let case = late(
        vec![package(10, 1), comment(11, OWNER, 5, "approve")],
        "in review",
        history,
    );
    assert_eq!(
        refusal_of(&case, 11),
        Refusal::NotAwaiting("planning".to_owned())
    );
}

#[test]
fn an_approve_after_the_state_re_entered_awaiting_passes() {
    let history = moves(&[
        (&at(0), AWAITING_APPROVAL),
        (&at(4), "planning"),
        (&at(8), AWAITING_APPROVAL),
        (&at(30), "in review"),
    ]);
    let case = late(
        vec![package(10, 1), comment(11, OWNER, 9, "approve")],
        "in review",
        history,
    );
    assert_eq!(case.classes(), [(11, Class::Approve)]);
}

#[test]
fn a_change_in_the_commands_second_is_not_awaiting() {
    // Into awaiting approval in the command's second.
    let into = late(
        vec![package(10, 1), comment(11, OWNER, 5, "approve")],
        "in review",
        moves(&[
            (&at(0), "planning"),
            (&at(5), AWAITING_APPROVAL),
            (&at(30), "in review"),
        ]),
    );
    assert_eq!(
        refusal_of(&into, 11),
        Refusal::NotAwaiting("planning".to_owned())
    );
    // Out of awaiting approval in the command's second.
    let out = late(
        vec![package(10, 1), comment(11, OWNER, 5, "approve")],
        "in review",
        moves(&[(&at(0), AWAITING_APPROVAL), (&at(5), "in review")]),
    );
    assert_eq!(
        refusal_of(&out, 11),
        Refusal::NotAwaiting("in review".to_owned())
    );
}

#[test]
fn a_late_reject_is_judged_by_the_value_at_its_time() {
    let case = late(
        vec![package(10, 3), comment(11, OWNER, 5, "reject")],
        "in review",
        awaited_then("in review"),
    );
    assert_eq!(case.classes(), [(11, Class::Reject)]);

    let early = late(
        vec![package(10, 0), comment(11, OWNER, 1, "reject")],
        "in review",
        awaited_then("in review"),
    );
    assert_eq!(
        refusal_of(&early, 11),
        Refusal::NotAwaiting("planning".to_owned())
    );
}

#[test]
fn an_unplaced_history_judges_the_current_value() {
    // A history that ends elsewhere than the current value, and one never read.
    for history in [Some(awaited_then("implementing")), Some(Vec::new()), None] {
        let mut case = late(
            vec![package(10, 3), comment(11, OWNER, 5, "approve")],
            "in review",
            Vec::new(),
        );
        case.history = history.clone();
        assert_eq!(
            refusal_of(&case, 11),
            Refusal::NotAwaiting("in review".to_owned()),
            "{history:?}"
        );
    }
}

#[test]
fn a_late_approve_binds_the_package_it_answered() {
    let comments = vec![package(10, 3), comment(11, OWNER, 5, "approve")];
    let expected = latest_package(&comments, &[Login(BOT.to_owned())])
        .unwrap()
        .binding()
        .unwrap();
    let case = late(comments, "in review", awaited_then("in review"));
    let judged = case.run().unwrap();
    let Verdict::Approve { binding, .. } = &judged[0].verdict else {
        panic!("{judged:?}");
    };
    assert_eq!(binding, &expected);
    assert_eq!(binding.package_id, 10);
    assert_eq!(binding.sha256, SHA);
    assert_eq!(binding.entries, entries(PackageKind::Plan, SHA));
}

#[test]
fn a_late_approve_after_a_newer_package_predates_it() {
    let newer = bot_comment(12, BOT, 7, &package_body(PackageKind::Plan, SHA_B));
    let case = late(
        vec![package(10, 3), comment(11, OWNER, 5, "approve"), newer],
        "in review",
        awaited_then("in review"),
    );
    assert_eq!(refusal_of(&case, 11), Refusal::Predates);
}

// An unowned issue: a bot filed it and no person-filed ancestor, so any person with write
// access approves it.

/// `entries` as the roles an unowned issue is judged with, for the whole test.
fn unowned(entries: &[(&str, RepoRole)]) -> Approver<'static> {
    let roles: BTreeMap<Login, RepoRole> = entries
        .iter()
        .map(|(login, role)| (Login((*login).to_owned()), *role))
        .collect();
    Approver::Unowned {
        roles: Box::leak(Box::new(roles)),
    }
}

/// The answer the plane posts for `refusal` of `command`.
fn refusal_answer(refusal: &Refusal, command: u64) -> String {
    refusal
        .answer(&Messages::builtin(), command)
        .expect("the default renders")
        .text
}

/// The plane's no-owner refusal of `command`, as it posts it.
fn no_owner_refusal(id: u64, minute: u32, command: u64) -> Comment {
    bot_comment(id, BOT, minute, &refusal_answer(&Refusal::NoOwner, command))
}

#[test]
fn any_person_with_write_access_approves_an_unowned_issue() {
    let mut case = case(vec![package(10, 0), comment(11, "colleague", 5, "approve")]);
    case.approver = Some(unowned(&[("colleague", RepoRole::Maintain)]));
    assert_eq!(case.classes(), [(11, Class::Approve)]);
}

#[test]
fn an_unowned_issue_refuses_a_person_without_write_access_and_a_bot() {
    let mut case = case(vec![
        package(10, 0),
        comment(11, "reader", 5, "approve"),
        comment(12, "stranger", 6, "approve"),
        bot_comment(13, "helper[bot]", 7, "approve"),
    ]);
    case.approver = Some(unowned(&[
        ("reader", RepoRole::Read),
        ("helper[bot]", RepoRole::Admin),
    ]));
    assert_eq!(
        case.classes(),
        [
            (11, Class::Check(4)),
            (12, Class::Check(4)),
            (13, Class::Check(1))
        ]
    );
    assert_eq!(
        refusal_of(&case, 12),
        Refusal::NoWriteAccess(RepoRole::NoAccess),
        "a login missing from the roles has no access"
    );
}

#[test]
fn a_no_owner_refused_approve_passes_once_the_issue_reads_as_unowned() {
    let comments = vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        no_owner_refusal(12, 6, 11),
    ];
    let own = [Login(BOT.to_owned())];
    assert_eq!(deciders(&comments, &own), [Login(OWNER.to_owned())]);
    let mut case = case(comments);
    case.approver = Some(unowned(&[(OWNER, RepoRole::Admin)]));
    assert_eq!(case.classes(), [(11, Class::Approve)]);
}

#[test]
fn a_no_owner_refusal_with_crlf_line_ends_is_judged_again() {
    let mut refusal = no_owner_refusal(12, 6, 11);
    refusal.body = refusal.body.replace('\n', "\r\n");
    let mut case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        refusal,
    ]);
    case.approver = Some(unowned(&[(OWNER, RepoRole::Write)]));
    assert_eq!(case.classes(), [(11, Class::Approve)]);
}

#[test]
fn a_no_owner_refusal_is_known_by_its_stable_line_or_its_old_text() {
    let posted = refusal_answer(&Refusal::NoOwner, 11);
    let marker_lines: Vec<&str> = posted.lines().take(2).collect();
    let reworded = format!("{}\n\nNobody owns this yet.\n", marker_lines.join("\n"));
    // As the plane posted it before the refusal carried a line.
    let old = "<!-- mintswarm: answer 11 -->\n\n\
               Not done: `the issue has no owner who filed it or an ancestor`\n";
    for body in [posted.as_str(), &reworded, old, &old.replace('\n', "\r\n")] {
        let mut case = case(vec![
            package(10, 0),
            comment(11, OWNER, 5, "approve"),
            bot_comment(12, BOT, 6, body),
        ]);
        case.approver = Some(unowned(&[(OWNER, RepoRole::Write)]));
        assert_eq!(case.classes(), [(11, Class::Approve)], "{body}");
    }
}

#[test]
fn a_refusal_whose_line_names_another_reason_is_an_answer() {
    let body = decision::named_refusal(&Messages::builtin(), 11, &Reason::new("NotOwner"))
        .expect("the default renders")
        .text;
    let mut case = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        bot_comment(12, BOT, 6, &body),
    ]);
    case.approver = Some(unowned(&[(OWNER, RepoRole::Write)]));
    assert_eq!(case.classes(), []);
}

#[test]
fn a_command_judged_again_and_refused_again_gives_no_outcome() {
    // A newer package came after the approve: it stays answered, since check 7 refuses it.
    let mut newer = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        no_owner_refusal(12, 6, 11),
        package(13, 7),
    ]);
    newer.approver = Some(unowned(&[(OWNER, RepoRole::Write)]));
    assert_eq!(newer.classes(), []);

    // The walk still gives no owner (a loop): refused by check 3 again, silently.
    let mut looped = case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        no_owner_refusal(12, 6, 11),
    ]);
    looped.approver = Some(Approver::NoOwner);
    assert_eq!(looped.classes(), []);
}

#[test]
fn a_no_owner_refused_command_before_the_latest_package_stays_answered() {
    let own = [Login(BOT.to_owned())];
    let comments = vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        no_owner_refusal(12, 6, 11),
        package(13, 7),
    ];
    // Check 7 can never pass for it, so it needs no approver read and has no decider.
    assert!(!needs_approver(&comments, &own));
    assert!(deciders(&comments, &own).is_empty());
    let mut case = case(comments);
    case.approver = Some(Approver::NotRead);
    assert_eq!(case.classes(), [], "judged without the approver read");

    // After the latest package, it is judged again and needs the approver.
    let after = [
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        no_owner_refusal(12, 6, 11),
    ];
    assert!(needs_approver(&after, &own));
}

#[test]
fn a_command_answered_by_any_other_refusal_stays_answered() {
    let other = bot_comment(12, BOT, 6, &refusal_answer(&Refusal::NotOwner, 11));
    let mut case = case(vec![
        package(10, 0),
        comment(11, "colleague", 5, "approve"),
        other,
    ]);
    case.approver = Some(unowned(&[("colleague", RepoRole::Write)]));
    assert_eq!(case.classes(), []);

    // A no-owner refusal and another answer: the other answer stands.
    let mut both = self::case(vec![
        package(10, 0),
        comment(11, OWNER, 5, "approve"),
        no_owner_refusal(12, 6, 11),
        record(13, 7, 11),
    ]);
    both.approver = Some(unowned(&[(OWNER, RepoRole::Write)]));
    assert_eq!(both.classes(), []);
}

#[test]
fn on_an_unowned_issue_a_writers_command_comes_before_a_label() {
    let own = [Login(BOT.to_owned())];
    let comments = [package(10, 0), comment(11, "colleague", 5, "approve")];
    let writer = unowned(&[("colleague", RepoRole::Write)]);
    let reader = unowned(&[("colleague", RepoRole::Read)]);
    assert!(decision_before(&comments, &own, &writer, &at(9)));
    assert!(!decision_before(&comments, &own, &reader, &at(9)));
    assert!(!decision_before(
        &comments,
        &own,
        &Approver::NoOwner,
        &at(9)
    ));
}

// The report's reason is the sentence the default `reason.md` writes, so the sentence has one copy.

#[test]
fn a_refusals_report_reason_is_the_default_reason_template_sentence() {
    use mintswarm_core::approvals::write::StoreRefusal;
    use mintswarm_core::tracker::UNTRUSTED_ISSUE;

    let refusals = [
        Refusal::Bot,
        Refusal::Untrusted,
        Refusal::NotTrustedWith(Action::ApprovePlan),
        Refusal::NoOwner,
        Refusal::NotOwner,
        Refusal::NoWriteAccess(RepoRole::Read),
        Refusal::NotAwaiting("planning".to_owned()),
        Refusal::NoPackage,
        Refusal::Predates,
        Refusal::Edited,
        Refusal::AlreadyDecided,
        Refusal::TargetNotActedOn(Stage::Analyse),
        Refusal::NoBindingList,
        Refusal::Bytes(StoreRefusal::ArtefactMissing {
            kind: "plan".to_owned(),
            number: 7,
        }),
        Refusal::Bytes(StoreRefusal::DigestMismatch {
            kind: "plan".to_owned(),
            number: 7,
            actual: SHA.to_owned(),
            listed: SHA_B.to_owned(),
        }),
        Refusal::Bytes(StoreRefusal::StoreRefused {
            kind: "plan".to_owned(),
            number: 7,
            refusal: "too large".to_owned(),
        }),
    ];
    for refusal in refusals {
        let sentence = decision::reason_sentence(&Messages::builtin(), &refusal.named())
            .unwrap()
            .text;
        assert_eq!(refusal.reason(), sentence, "{:?}", refusal.named());
        assert_eq!(refusal.to_string(), sentence);
        assert_ne!(sentence, refusal.named().name(), "{sentence}");
        if let Refusal::Bytes(store) = &refusal {
            assert_eq!(store.to_string(), sentence);
        }
    }
    assert_eq!(Refusal::Untrusted.reason(), UNTRUSTED_ISSUE);
    assert!(
        Refusal::TargetNotActedOn(Stage::Analyse)
            .reason()
            .contains("`analysis`")
    );
}
