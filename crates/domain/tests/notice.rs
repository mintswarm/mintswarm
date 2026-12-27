//! A notice's key, content and recipients, what raising its key does, and who may acknowledge it.

#![cfg(test)]

use mintswarm_domain::ids::IdentityId;
use mintswarm_domain::interaction::notice::{
    Acknowledger, Fact, FoundNotice, Link, NoticeContent, NoticeError, NoticeKey, RaiseAction,
    Recipient, Recipients, acknowledgeable, may_acknowledge, raise_rule,
};
use mintswarm_domain::interaction::outcome::subject_sha256;
use mintswarm_domain::interaction::{AnswerRefusal, Answerer};
use mintswarm_domain::ownership::Client;
use mintswarm_domain::tracker::RepoRole;
use serde_json::json;

fn content(title: &str) -> NoticeContent {
    NoticeContent::new(
        title,
        vec![Fact {
            label: "check".to_owned(),
            value: "rust-test".to_owned(),
        }],
        vec![Link {
            label: "run".to_owned(),
            url: "https://example.test/run/1".to_owned(),
        }],
        true,
    )
    .expect("the title is not blank")
}

fn recipients(people: &[&str], teams: &[&str]) -> Recipients {
    Recipients::new(
        people
            .iter()
            .map(|login| Recipient::Person((*login).to_owned()))
            .chain(teams.iter().map(|team| Recipient::Team((*team).to_owned()))),
    )
    .expect("no recipient is blank")
}

fn by_login(login: &str, role: RepoRole, teams: &[&str]) -> Acknowledger {
    Acknowledger {
        answerer: Answerer::Login {
            login: login.to_owned(),
            client: Client::Ui,
        },
        role,
        teams: teams.iter().map(|team| (*team).to_owned()).collect(),
    }
}

#[test]
fn a_blank_key_title_or_recipient_is_refused() {
    assert_eq!(NoticeKey::new(" "), Err(NoticeError::BlankKey));
    assert_eq!(
        NoticeKey::new("merge:42").map(|k| k.as_str().to_owned()),
        Ok("merge:42".to_owned())
    );
    assert_eq!(
        NoticeContent::new("\t", Vec::new(), Vec::new(), false),
        Err(NoticeError::BlankTitle)
    );
    assert_eq!(
        Recipients::new([Recipient::Team(String::new())]),
        Err(NoticeError::BlankRecipient)
    );
}

#[test]
fn the_content_round_trips_through_its_subject() {
    let shown = content("A merge passed a failing check");
    let subject = shown.to_subject();
    assert_eq!(
        subject,
        json!({
            "title": "A merge passed a failing check",
            "facts": [{"label": "check", "value": "rust-test"}],
            "links": [{"label": "run", "url": "https://example.test/run/1"}],
            "incident": true,
        })
    );
    assert_eq!(NoticeContent::from_subject(&subject), Ok(shown));
}

#[test]
fn a_subject_that_is_not_a_notice_s_is_refused() {
    for subject in [
        json!({}),
        json!({"title": "t", "facts": [], "links": [], "incident": false, "more": 1}),
        json!({"title": "t", "facts": [{"label": "l"}], "links": [], "incident": false}),
    ] {
        assert!(
            matches!(
                NoticeContent::from_subject(&subject),
                Err(NoticeError::Subject(_))
            ),
            "{subject}"
        );
    }
    let blank = json!({"title": " ", "facts": [], "links": [], "incident": false});
    assert_eq!(
        NoticeContent::from_subject(&blank),
        Err(NoticeError::BlankTitle)
    );
}

#[test]
fn recipients_are_sorted_and_deduplicated_without_case() {
    let named = recipients(&["zed", "Alice", "alice", "bob"], &["Ops", "dev", "ops"]);
    assert_eq!(named.logins(), ["Alice", "bob", "zed"]);
    assert_eq!(named.teams(), ["dev", "Ops"]);
    assert!(!named.is_empty());
    assert!(Recipients::default().is_empty());
    assert_eq!(
        Recipients::from_parts(vec!["bob".to_owned(), "Alice".to_owned()], Vec::new()),
        Ok(recipients(&["Alice", "bob"], &[]))
    );
}

#[test]
fn raising_a_key_opens_replaces_keeps_or_does_nothing() {
    let shown = content("first");
    let subject = shown.to_subject();
    let to = recipients(&["alice"], &[]);
    let open = Some(FoundNotice::Open {
        subject: &subject,
        recipients: &to,
    });
    assert_eq!(raise_rule(None, &shown, &to), RaiseAction::Open);
    assert_eq!(raise_rule(open, &shown, &to), RaiseAction::Unchanged);
    assert_eq!(
        raise_rule(open, &content("second"), &to),
        RaiseAction::Replace
    );
    assert_eq!(
        raise_rule(open, &shown, &recipients(&["alice"], &["ops"])),
        RaiseAction::Replace
    );
    assert_eq!(
        raise_rule(Some(FoundNotice::Ended), &shown, &to),
        RaiseAction::Nothing
    );
}

#[test]
fn who_may_acknowledge() {
    let named = recipients(&["Alice"], &["ops"]);
    let nobody = Recipients::default();
    let identity_only = Acknowledger {
        answerer: Answerer::Identity {
            identity: IdentityId("i-1".to_owned()),
            client: Client::Ui,
        },
        role: RepoRole::Read,
        teams: Vec::new(),
    };
    let linked = Acknowledger {
        answerer: Answerer::Linked {
            identity: IdentityId("i-2".to_owned()),
            login: "ALICE".to_owned(),
            client: Client::ConsoleMcp,
        },
        role: RepoRole::NoAccess,
        teams: Vec::new(),
    };
    for (who, to, expected, case) in [
        (
            by_login("alice", RepoRole::Read, &[]),
            &named,
            true,
            "a named login in another case",
        ),
        (linked, &named, true, "a linked identity's named login"),
        (
            by_login("carol", RepoRole::Read, &["OPS"]),
            &named,
            true,
            "a member of a recipient team",
        ),
        (
            by_login("carol", RepoRole::Read, &["dev"]),
            &named,
            false,
            "a member of another team",
        ),
        (
            by_login("carol", RepoRole::Write, &[]),
            &named,
            true,
            "write access",
        ),
        (
            by_login("carol", RepoRole::Maintain, &[]),
            &named,
            true,
            "maintain access",
        ),
        (
            by_login("carol", RepoRole::Admin, &[]),
            &named,
            true,
            "admin access",
        ),
        (
            by_login("carol", RepoRole::Triage, &[]),
            &named,
            false,
            "a triage role",
        ),
        (
            by_login("carol", RepoRole::Read, &[]),
            &named,
            false,
            "an unnamed reader",
        ),
        (
            identity_only.clone(),
            &named,
            false,
            "an identity without a login",
        ),
        (
            by_login("alice", RepoRole::Read, &[]),
            &nobody,
            false,
            "no recipients, read",
        ),
        (
            by_login("alice", RepoRole::Write, &[]),
            &nobody,
            true,
            "no recipients, write",
        ),
        (identity_only, &nobody, false, "no recipients, no login"),
    ] {
        assert_eq!(may_acknowledge(&who, to), expected, "{case}");
    }
}

#[test]
fn acknowledgeable_refuses_the_unpermitted_first_then_a_stale_digest() {
    let subject = content("shown").to_subject();
    let current = subject_sha256(&subject);
    let stale = subject_sha256(&content("before").to_subject());
    let named = recipients(&["alice"], &[]);
    let alice = by_login("alice", RepoRole::Read, &[]);
    let carol = by_login("carol", RepoRole::Read, &[]);
    assert_eq!(acknowledgeable(&alice, &named, &current, &subject), Ok(()));
    assert_eq!(
        acknowledgeable(&alice, &named, &stale, &subject),
        Err(AnswerRefusal::StaleSubject)
    );
    assert_eq!(
        acknowledgeable(&carol, &named, &stale, &subject),
        Err(AnswerRefusal::NotPermitted)
    );
    assert_eq!(
        acknowledgeable(&carol, &named, &current, &subject),
        Err(AnswerRefusal::NotPermitted)
    );
}
