//! `tracker::issue_facts` over the fake tracker: the type read afresh after a retype, the labels,
//! intake trust judged by who set the trusted label, by their permission when no authors are
//! listed, an issue with no type, and a failed read.
//! Only error classes are checked.

#![cfg(test)]

use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::testing::permissions::FakePermissions;
use mintswarm_core::testing::project::record;
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_core::tracker::issue_facts;
use mintswarm_core::trust_permissions::{TrackerRoles, TrustRule};
use mintswarm_domain::engine::IssueFacts;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Issue, IssueType, Issues, LabelSetter, Login, RepoRole, SetBy};

const NUMBER: u64 = 7;

/// An open issue numbered [`NUMBER`] by `ann`, with `labels` and the type name `type_name`.
fn issue(labels: &[&str], type_name: Option<&str>) -> Issue {
    Issue {
        number: IssueNumber(NUMBER),
        title: "An issue".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        state_reason: None,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        issue_type: None,
        type_name: type_name.map(str::to_owned),
        author: Login("ann".to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/o/a/issues/{NUMBER}"),
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// Intake trust of the label `mintswarm`, set by `zed`.
fn trust() -> TrustRule {
    Trust {
        labels: vec!["mintswarm".to_owned()],
        authors: vec![Login("zed".to_owned())],
        own: Vec::new(),
    }
    .into()
}

/// Intake trust of the label `mintswarm` with no authors and the trust permission `write`,
/// reading permissions from `source`.
fn by_permission(source: &FakePermissions) -> TrustRule {
    let project = record("p", &[("o/a", "main")], "o/a");
    TrustRule::new(
        Trust {
            labels: vec!["mintswarm".to_owned()],
            ..Trust::default()
        },
        TrustPermission::Write,
        Some(TrackerRoles {
            source: source.shared(),
            project: project.id().clone(),
            tracker: project.trackers()[0].clone(),
        }),
    )
}

/// A fake tracker holding `issue`, whose `mintswarm` label `setter` set.
fn tracker(issue: Issue, setter: &str) -> FakeTracker {
    let fake = FakeTracker::new(Login("bot[bot]".to_owned()));
    fake.add_issue(issue);
    fake.put_label_setter(
        &IssueNumber(NUMBER),
        "mintswarm",
        SetBy::Known(LabelSetter {
            login: Login(setter.to_owned()),
            bot: false,
        }),
    );
    fake
}

#[tokio::test]
async fn a_retyped_issue_reads_with_its_new_type() {
    let fake = tracker(issue(&["mintswarm", "x"], Some("Task")), "zed");
    let before = issue_facts(&fake, &trust(), IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert_eq!(before.type_, "Task");
    fake.set_issue_type(IssueNumber(NUMBER), IssueType::Plan)
        .await
        .expect("the issue is retyped");
    let after = issue_facts(&fake, &trust(), IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert_eq!(
        after,
        IssueFacts {
            type_: "Plan".to_owned(),
            labels: vec!["mintswarm".to_owned(), "x".to_owned()],
            trusted: true,
        }
    );
}

#[tokio::test]
async fn trust_holds_only_for_a_label_set_by_a_listed_author() {
    let trusted = tracker(issue(&["mintswarm"], Some("Task")), "zed");
    let facts = issue_facts(&trusted, &trust(), IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert!(facts.trusted, "zed is a listed author");
    let untrusted = tracker(issue(&["mintswarm"], Some("Task")), "eve");
    let facts = issue_facts(&untrusted, &trust(), IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert!(!facts.trusted, "eve is not listed");
    // The issue's author decides nothing: `ann` wrote it, and she is not listed either.
    let unlabelled = tracker(issue(&[], Some("Task")), "zed");
    let facts = issue_facts(&unlabelled, &trust(), IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert!(!facts.trusted, "an issue without the trusted label");
}

#[tokio::test]
async fn with_no_authors_trust_follows_the_setters_permission() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("unknown", None);
    let rule = by_permission(&source);
    let writer = tracker(issue(&["mintswarm"], Some("Task")), "writer");
    let facts = issue_facts(&writer, &rule, IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert!(facts.trusted, "a writer meets the trust permission");
    let unknown = tracker(issue(&["mintswarm"], Some("Task")), "unknown");
    let facts = issue_facts(&unknown, &rule, IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert!(!facts.trusted, "an unknown permission trusts no one");
}

#[tokio::test]
async fn an_issue_with_no_type_reads_with_an_empty_type() {
    let fake = tracker(issue(&["mintswarm"], None), "zed");
    let facts = issue_facts(&fake, &trust(), IssueNumber(NUMBER))
        .await
        .expect("the issue reads");
    assert_eq!(facts.type_, "");
}

#[tokio::test]
async fn a_failed_read_is_an_error() {
    let fake = tracker(issue(&["mintswarm"], Some("Task")), "zed");
    fake.unreadable(&IssueNumber(NUMBER));
    issue_facts(&fake, &trust(), IssueNumber(NUMBER))
        .await
        .expect_err("an unreadable issue is no answer");
    let missing = FakeTracker::new(Login("bot[bot]".to_owned()));
    issue_facts(&missing, &trust(), IssueNumber(NUMBER))
        .await
        .expect_err("an unknown issue is no answer");
}
