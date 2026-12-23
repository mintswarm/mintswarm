//! `tracker::issue_facts` over the fake tracker: the type read afresh after a retype, the labels,
//! intake trust judged by who set the trusted label, an issue with no type, and a failed read.
//! Only error classes are checked.

#![cfg(test)]

use mintswarm_config::Trust;
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_core::tracker::issue_facts;
use mintswarm_domain::engine::IssueFacts;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Issue, IssueType, Issues, LabelSetter, Login, SetBy};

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
fn trust() -> Trust {
    Trust {
        labels: vec!["mintswarm".to_owned()],
        authors: vec![Login("zed".to_owned())],
        own: Vec::new(),
    }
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
