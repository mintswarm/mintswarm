//! `membership_change` over the documented-payload fixtures of the `member`, `membership`,
//! `organization` and `team` deliveries and the actions that change nothing, and the
//! `availability.role_changed` and `availability.item_changed` events.

#![cfg(test)]

use mintswarm_config::Trust;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::watch::{
    AVAILABILITY_ITEM_CHANGED_KIND, MembershipChange, ProjectSenders, ROLE_CHANGED_KIND, Senders,
    item_availability, membership_change, normalise, role_changed,
};
use mintswarm_proto::watch::v1::{ActorClass, ActorType, ItemKind, watch_event};
use serde_json::{Value, json};

/// The delivery `tests/fixtures/webhooks/<name>.json`.
fn fixture(name: &str) -> Value {
    serde_json::from_slice(&fixture_bytes(name)).expect("the fixture is JSON")
}

/// The bytes of the delivery `tests/fixtures/webhooks/<name>.json`.
fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// `payload` with its `action` set to `action`.
fn with_action(mut payload: Value, action: &str) -> Value {
    payload["action"] = json!(action);
    payload
}

/// `payload` without its top-level `key`.
fn without(mut payload: Value, key: &str) -> Value {
    payload
        .as_object_mut()
        .expect("the payload is an object")
        .remove(key);
    payload
}

#[test]
fn an_organisation_removal_names_the_organisation_and_the_member() {
    assert_eq!(
        membership_change("organization", &fixture("organization.member_removed")),
        Some(MembershipChange::OrganisationRemoval {
            organisation: "placeholder-org".to_owned(),
            user: 1_000_001,
        })
    );
}

#[test]
fn an_organisation_join_is_a_member_change_without_removal() {
    let added = with_action(fixture("organization.member_removed"), "member_added");
    assert_eq!(
        membership_change("organization", &added),
        Some(MembershipChange::OrganisationMember {
            organisation: "placeholder-org".to_owned(),
            user: 1_000_001,
        })
    );
}

#[test]
fn a_team_membership_change_is_an_organisation_member_change() {
    let removed = fixture("membership.removed");
    let expected = Some(MembershipChange::OrganisationMember {
        organisation: "placeholder-org".to_owned(),
        user: 1_000_001,
    });
    assert_eq!(membership_change("membership", &removed), expected);
    assert_eq!(
        membership_change("membership", &with_action(removed, "added")),
        expected
    );
}

#[test]
fn a_collaborator_change_names_the_repository_and_the_member() {
    let edited = fixture("member.edited");
    let expected = Some(MembershipChange::Collaborator {
        repository: "placeholder-org/widgets".to_owned(),
        user: 1_000_001,
    });
    for action in ["added", "edited", "removed"] {
        assert_eq!(
            membership_change("member", &with_action(edited.clone(), action)),
            expected,
            "{action}"
        );
    }
}

#[test]
fn a_team_change_on_a_repository_names_the_repository() {
    let added = fixture("team.added_to_repository");
    let expected = Some(MembershipChange::Repository {
        repository: "placeholder-org/widgets".to_owned(),
    });
    for action in ["added_to_repository", "removed_from_repository", "edited"] {
        assert_eq!(
            membership_change("team", &with_action(added.clone(), action)),
            expected,
            "{action}"
        );
    }
}

#[test]
fn a_team_change_without_a_repository_names_the_organisation() {
    let organisation_wide = without(fixture("team.added_to_repository"), "repository");
    let expected = Some(MembershipChange::Organisation {
        organisation: "placeholder-org".to_owned(),
    });
    for action in ["deleted", "edited"] {
        assert_eq!(
            membership_change("team", &with_action(organisation_wide.clone(), action)),
            expected,
            "{action}"
        );
    }
    assert_eq!(
        membership_change(
            "team",
            &with_action(fixture("team.added_to_repository"), "deleted")
        ),
        expected,
        "a deleted team is organisation-wide whatever it names"
    );
}

#[test]
fn other_events_actions_and_missing_fields_change_nothing() {
    let removal = fixture("organization.member_removed");
    let team = fixture("team.added_to_repository");
    let mut no_user = removal.clone();
    no_user["membership"]
        .as_object_mut()
        .expect("membership is an object")
        .remove("user");
    let mut no_login = removal.clone();
    no_login["organization"]
        .as_object_mut()
        .expect("organization is an object")
        .remove("login");
    let cases: Vec<(&str, Value)> = vec![
        (
            "organization",
            with_action(removal.clone(), "member_invited"),
        ),
        ("organization", with_action(removal.clone(), "renamed")),
        ("organization", with_action(removal.clone(), "deleted")),
        ("organization", no_user),
        ("organization", no_login),
        ("organization", without(removal.clone(), "action")),
        ("team", with_action(team.clone(), "created")),
        (
            "team",
            without(
                with_action(team.clone(), "added_to_repository"),
                "repository",
            ),
        ),
        ("team", without(without(team, "repository"), "organization")),
        ("member", without(fixture("member.edited"), "repository")),
        ("member", without(fixture("member.edited"), "member")),
        ("member", with_action(fixture("member.edited"), "invited")),
        (
            "membership",
            without(fixture("membership.removed"), "member"),
        ),
        ("issues", fixture("issues.labeled")),
        ("installation", removal),
    ];
    for (event, payload) in cases {
        assert_eq!(
            membership_change(event, &payload),
            None,
            "{event} {:?}",
            payload.get("action")
        );
    }
}

#[test]
fn role_changed_names_only_its_repository() {
    let event = role_changed::event("placeholder-org/widgets");
    assert_eq!(event.kind, ROLE_CHANGED_KIND);
    assert_eq!(event.kind, "availability.role_changed");
    let subject = event.subject.expect("a subject");
    assert_eq!(subject.repository, "placeholder-org/widgets");
    assert_eq!(subject.number, 0);
    assert_eq!(subject.item_kind, i32::from(ItemKind::None));
    let actor = event.actor.expect("an actor");
    assert_eq!(actor.r#type, i32::from(ActorType::Plane));
    assert_eq!(actor.class, i32::from(ActorClass::Plane));
    assert_eq!(
        event.summary,
        "availability.role_changed placeholder-org/widgets"
    );
    assert!(matches!(
        event.body,
        Some(watch_event::Body::RoleChanged(_))
    ));
}

/// `body` of `event` normalised with no trust and no routes.
fn normalised(event: &str, body: Vec<u8>) -> mintswarm_core::watch::Normalised {
    let senders = ProjectSenders::new(
        Senders::new(&Trust::default(), Vec::new()),
        ProjectRoutes::default(),
    );
    normalise("d-1", event, body, &senders).expect("the delivery normalises")
}

#[test]
fn item_changed_follows_labels_assignees_and_state() {
    let cases = [
        ("issues", "issues.labeled", ItemKind::Issue),
        (
            "pull_request",
            "pull_request.assigned",
            ItemKind::PullRequest,
        ),
        ("pull_request", "pull_request.closed", ItemKind::PullRequest),
    ];
    for (event, name, kind) in cases {
        let delivered = normalised(event, fixture_bytes(name));
        let changed = item_availability::event(event, &delivered).expect(name);
        assert_eq!(changed.kind, AVAILABILITY_ITEM_CHANGED_KIND);
        assert_eq!(changed.kind, "availability.item_changed");
        let from = delivered.event.subject.expect("the delivery's subject");
        let subject = changed.subject.expect("a subject");
        assert_eq!(subject.repository, from.repository, "{name}");
        assert_eq!(subject.number, from.number, "{name}");
        assert_ne!(subject.number, 0, "{name}");
        assert_eq!(subject.item_kind, i32::from(kind), "{name}");
        assert_eq!(subject.title, None, "{name}");
        assert_eq!(
            changed.summary,
            format!(
                "availability.item_changed {}#{}",
                subject.repository, subject.number
            )
        );
        assert_eq!(
            changed.actor.map(|actor| actor.class),
            Some(i32::from(ActorClass::Plane))
        );
        assert!(matches!(
            changed.body,
            Some(watch_event::Body::ItemChanged(_))
        ));
    }
}

#[test]
fn item_changed_takes_each_of_the_six_actions_and_no_other() {
    let labeled = fixture("issues.labeled");
    for action in [
        "labeled",
        "unlabeled",
        "assigned",
        "unassigned",
        "closed",
        "reopened",
    ] {
        let body = serde_json::to_vec(&with_action(labeled.clone(), action)).expect("JSON");
        assert!(
            item_availability::event("issues", &normalised("issues", body)).is_some(),
            "{action}"
        );
    }
    for action in ["edited", "opened", "milestoned", "transferred"] {
        let body = serde_json::to_vec(&with_action(labeled.clone(), action)).expect("JSON");
        assert!(
            item_availability::event("issues", &normalised("issues", body)).is_none(),
            "{action}"
        );
    }
    let comment = normalised("issue_comment", fixture_bytes("issue_comment.created"));
    assert!(item_availability::event("issue_comment", &comment).is_none());
    let mut no_number = labeled;
    no_number["issue"]
        .as_object_mut()
        .expect("issue is an object")
        .remove("number");
    let body = serde_json::to_vec(&no_number).expect("JSON");
    assert!(item_availability::event("issues", &normalised("issues", body)).is_none());
}
