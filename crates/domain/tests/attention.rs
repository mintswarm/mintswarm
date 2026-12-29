//! The attention reads' rules: the served subject and its digest, the groups and order of the
//! rows, a pull request escalation's subject and the default view.

#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_domain::interaction::attention::{
    EntryKind, Group, ItemEntry, Joined, PullEscalation, Viewer, entry_group, item_in_view,
    notice_in_view, pull_escalation, pull_escalation_in_view, review_request_in_view, row_order,
    served_sha256, served_subject,
};
use mintswarm_domain::interaction::notice::{Recipient, Recipients};
use mintswarm_domain::interaction::outcome::subject_sha256;
use mintswarm_domain::item_dag::review_request::Reviewer;
use serde_json::json;

const OWNER: &str = "acme";

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn me() -> Viewer {
    Viewer::person("Alice", vec!["acme/Core".to_owned()])
}

fn logins(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn recipients(people: &[&str], teams: &[&str]) -> Recipients {
    Recipients::new(
        people
            .iter()
            .map(|login| Recipient::Person((*login).to_owned()))
            .chain(teams.iter().map(|team| Recipient::Team((*team).to_owned()))),
    )
    .expect("the recipients are not blank")
}

#[test]
fn a_notice_digest_changes_with_its_content() {
    let first = json!({"title": "CI is red", "facts": [], "links": [], "incident": true});
    let second = json!({"title": "CI is green", "facts": [], "links": [], "incident": false});
    assert_eq!(served_subject(&first, Joined::Nothing), first);
    assert_eq!(
        served_sha256(&first, Joined::Nothing),
        subject_sha256(&first)
    );
    assert_ne!(
        served_sha256(&first, Joined::Nothing),
        served_sha256(&second, Joined::Nothing)
    );
}

#[test]
fn a_review_request_digest_changes_with_the_head() {
    let subject = json!({"reviewer": "alice", "known_reviews": [1]});
    let at_head = |head| Joined::PullHead {
        repository: "acme/app",
        number: 7,
        head: Some(head),
    };
    assert_eq!(
        served_subject(&subject, at_head("aaa")),
        json!({
            "reviewer": "alice",
            "known_reviews": [1],
            "pull": {"repository": "acme/app", "number": 7, "head": "aaa"},
        })
    );
    assert_ne!(
        served_sha256(&subject, at_head("aaa")),
        served_sha256(&subject, at_head("bbb"))
    );
    assert_ne!(
        served_sha256(&subject, at_head("aaa")),
        subject_sha256(&subject)
    );
}

#[test]
fn a_pull_escalation_digest_stays_when_the_head_moves() {
    let subject = json!({"reason": "the retries ran out", "head": "aaa"});
    let joined = Joined::Pull {
        repository: "acme/app",
        number: 7,
    };
    let served = served_subject(&subject, joined);
    assert_eq!(
        served,
        json!({
            "reason": "the retries ran out",
            "head": "aaa",
            "pull": {"repository": "acme/app", "number": 7},
        })
    );
    // The pull request's head is not part of it, so a push leaves the digest as it was.
    assert_eq!(served_sha256(&subject, joined), subject_sha256(&served));
}

#[test]
fn a_subject_that_is_not_an_object_is_kept_beside_the_pull() {
    let joined = Joined::Pull {
        repository: "acme/app",
        number: 7,
    };
    assert_eq!(
        served_subject(&json!("why"), joined),
        json!({"subject": "why", "pull": {"repository": "acme/app", "number": 7}})
    );
}

#[test]
fn a_pull_escalation_reads_its_reason_and_keyed_head() {
    assert_eq!(
        pull_escalation(&json!({"reason": "stuck", "head": "aaa"})),
        Some(PullEscalation {
            reason: "stuck".to_owned(),
            head: Some("aaa".to_owned()),
        })
    );
    assert_eq!(
        pull_escalation(&json!({"reason": "stuck"})),
        Some(PullEscalation {
            reason: "stuck".to_owned(),
            head: None,
        })
    );
    assert_eq!(pull_escalation(&json!({"head": "aaa"})), None);
    assert_eq!(
        pull_escalation(&json!({"reason": "stuck", "head": 1})),
        None
    );
}

#[test]
fn blocking_entries_come_first_and_notices_last() {
    let table = [
        (EntryKind::QuestionSet, Group::Blocking),
        (EntryKind::HumanCall, Group::Blocking),
        (EntryKind::Escalation, Group::Blocking),
        (EntryKind::PullEscalation, Group::Blocking),
        (EntryKind::Permission, Group::Blocking),
        (EntryKind::Cancelled, Group::Blocking),
        (EntryKind::Approval, Group::Blocking),
        (EntryKind::ReviewRequest, Group::ReviewRequest),
        (EntryKind::Assumption, Group::Assumption),
        (EntryKind::Notice, Group::Notice),
    ];
    for (kind, group) in table {
        assert_eq!(entry_group(kind), group, "{kind:?}");
    }
    assert!(Group::Blocking < Group::ReviewRequest);
    assert!(Group::ReviewRequest < Group::Assumption);
    assert!(Group::Assumption < Group::Notice);
}

#[test]
fn rows_sort_by_group_then_oldest_then_key() {
    let assumption = row_order("12", [(EntryKind::Assumption, at(50))]).expect("one entry");
    let notice = row_order("n", [(EntryKind::Notice, at(1))]).expect("one entry");
    assert!(assumption < notice, "notices come after assumptions");

    let pull = row_order(
        "acme/app#7",
        [
            (EntryKind::ReviewRequest, at(5)),
            (EntryKind::PullEscalation, at(40)),
        ],
    )
    .expect("two entries");
    assert_eq!(pull.group, Group::Blocking);
    assert_eq!(pull.oldest, at(5));
    let reviews = row_order("acme/app#3", [(EntryKind::ReviewRequest, at(1))]).expect("one entry");
    assert!(
        pull < reviews,
        "a row with an escalation sorts with the blocking rows"
    );

    let older = row_order("9", [(EntryKind::QuestionSet, at(1))]).expect("one entry");
    let newer = row_order("1", [(EntryKind::QuestionSet, at(2))]).expect("one entry");
    assert!(older < newer);
    let same_a = row_order("1", [(EntryKind::QuestionSet, at(2))]).expect("one entry");
    let same_b = row_order("2", [(EntryKind::QuestionSet, at(2))]).expect("one entry");
    assert!(same_a < same_b);

    assert_eq!(row_order("empty", []), None);
}

#[test]
fn the_default_view_shows_the_notices_addressed_to_the_person() {
    let viewer = me();
    assert!(notice_in_view(&viewer, &recipients(&["alice"], &[]), OWNER));
    assert!(notice_in_view(&viewer, &recipients(&[], &["core"]), OWNER));
    assert!(notice_in_view(&viewer, &recipients(&[], &[]), OWNER));
    assert!(!notice_in_view(
        &viewer,
        &recipients(&["bob"], &["web"]),
        OWNER
    ));
    // A team of the same slug under another owner is not theirs.
    assert!(!notice_in_view(
        &viewer,
        &recipients(&[], &["core"]),
        "other"
    ));
}

#[test]
fn a_notice_for_a_team_whose_members_were_not_read_is_shown() {
    let viewer = Viewer::Person {
        login: "alice".to_owned(),
        teams: Vec::new(),
        unread: vec!["acme/web".to_owned()],
    };
    assert!(notice_in_view(&viewer, &recipients(&[], &["web"]), OWNER));
    assert!(!notice_in_view(&viewer, &recipients(&[], &["ops"]), OWNER));
}

#[test]
fn the_default_view_shows_the_pull_escalations_that_assign_the_person_or_nobody() {
    let viewer = me();
    assert!(pull_escalation_in_view(&viewer, &logins(&["ALICE"])));
    assert!(pull_escalation_in_view(&viewer, &[]));
    assert!(!pull_escalation_in_view(&viewer, &logins(&["bob"])));
}

#[test]
fn the_default_view_shows_the_reviews_asked_of_the_person_or_their_team() {
    let viewer = me();
    assert!(review_request_in_view(&viewer, &Reviewer::person("alice")));
    assert!(review_request_in_view(
        &viewer,
        &Reviewer::team("acme", "core")
    ));
    assert!(!review_request_in_view(&viewer, &Reviewer::person("bob")));
    assert!(!review_request_in_view(
        &viewer,
        &Reviewer::team("acme", "web")
    ));
    // A team whose members could not be read is not theirs.
    let unread = Viewer::Person {
        login: "alice".to_owned(),
        teams: Vec::new(),
        unread: vec!["acme/web".to_owned()],
    };
    assert!(!review_request_in_view(
        &unread,
        &Reviewer::team("acme", "web")
    ));
}

#[test]
fn every_identified_caller_sees_an_item_with_a_question_set_or_assumption() {
    let viewer = me();
    for kind in [EntryKind::QuestionSet, EntryKind::Assumption] {
        let entries = [ItemEntry {
            kind,
            assigned: &[],
        }];
        assert!(item_in_view(&viewer, Some("bob"), &entries), "{kind:?}");
    }
}

#[test]
fn an_item_is_shown_to_its_owner_and_when_nobody_owns_it() {
    let viewer = me();
    let assigned = logins(&["bob"]);
    let entries = [ItemEntry {
        kind: EntryKind::Escalation,
        assigned: &assigned,
    }];
    assert!(item_in_view(&viewer, Some("Alice"), &entries));
    assert!(item_in_view(&viewer, None, &entries));
}

#[test]
fn another_persons_item_with_only_an_escalation_for_someone_else_is_left_out() {
    let viewer = me();
    let bob = logins(&["bob"]);
    let entries = [ItemEntry {
        kind: EntryKind::Escalation,
        assigned: &bob,
    }];
    assert!(!item_in_view(&viewer, Some("bob"), &entries));
    let alice = logins(&["alice"]);
    let assigned = [ItemEntry {
        kind: EntryKind::HumanCall,
        assigned: &alice,
    }];
    assert!(item_in_view(&viewer, Some("bob"), &assigned));
}

#[test]
fn an_unidentified_viewer_sees_everything() {
    let viewer = Viewer::Unidentified;
    assert!(notice_in_view(
        &viewer,
        &recipients(&["bob"], &["web"]),
        OWNER
    ));
    assert!(pull_escalation_in_view(&viewer, &logins(&["bob"])));
    assert!(review_request_in_view(&viewer, &Reviewer::person("bob")));
    let bob = logins(&["bob"]);
    let entries = [ItemEntry {
        kind: EntryKind::Escalation,
        assigned: &bob,
    }];
    assert!(item_in_view(&viewer, Some("bob"), &entries));
}
