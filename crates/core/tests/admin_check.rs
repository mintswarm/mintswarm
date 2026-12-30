//! The admin check's pure rules: `decide` over resolved facts for every plane administration
//! value and role (installation administrator, repository administrator on its own and on
//! another repository, bootstrap operator with the fallback in force and over, and a caller with
//! no role), the refusal of other actions and unserved repositories, installation-wide actions
//! answering alike on either served repository, the admin window through
//! `Session::admin_window_open`, the `Via::GitHub` interactive, `act_as_user` and link tests,
//! config owners matched only through an active link under both vias, and each answer's
//! `ActionAvailability`. No store, network or credential is used.

use std::time::{Duration, SystemTime};

use mintswarm_core::accepted_states::Unavailable;
use mintswarm_core::admin_check::{AdminAnswer, AdminFacts, AdminRefusal, CallerLink, Via, decide};
use mintswarm_core::admin_window::purpose;
use mintswarm_domain::auth::{AdminWindowOpener, ClientKindName, Session, TokenHash};
use mintswarm_domain::ids::{IdentityId, ProjectId, ProviderId, SessionId};
use mintswarm_domain::tracker::Login;
use mintswarm_proto::auth::v1::{
    ActionAvailability, ActionKind, AvailabilityReason, AvailabilityState, LinkState,
};

const LENGTH: Duration = Duration::from_secs(30 * 60);
const MINUTE: Duration = Duration::from_secs(60);

/// The five plane administration values.
const PLANE: [ActionKind; 5] = [
    ActionKind::AcceptOwners,
    ActionKind::RunnerRegistrationToken,
    ActionKind::LoginToken,
    ActionKind::RevokeAnySession,
    ActionKind::PlaneSettings,
];

/// The actions a repository administrator holds.
const REPOSITORY_ACTIONS: [ActionKind; 3] = [
    ActionKind::AcceptOwners,
    ActionKind::RunnerRegistrationToken,
    ActionKind::PlaneSettings,
];

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn widgets() -> ProjectId {
    ProjectId("widgets".to_owned())
}

fn gadgets() -> ProjectId {
    ProjectId("gadgets".to_owned())
}

/// An interactive session whose admin window opened a minute ago for every purpose.
fn session() -> Session {
    Session {
        id: SessionId("s1".to_owned()),
        token_hash: TokenHash::of(b"session"),
        identity: IdentityId("i1".to_owned()),
        provider: ProviderId("github".to_owned()),
        client_kind: ClientKindName("CLIENT_KIND_WEB".to_owned()),
        host: None,
        created_at: now() - 10 * MINUTE,
        last_seen: now(),
        idle_limit: Duration::from_secs(24 * 60 * 60),
        absolute_expiry: now() + Duration::from_secs(24 * 60 * 60),
        revoked_at: None,
        login_fresh_at: Some(now() - 10 * MINUTE),
        admin_window_at: Some(now() - MINUTE),
        admin_purpose: None,
        admin_window_opener: Some(AdminWindowOpener::HostConfirmation),
        admitted_at: Some(now()),
        interactive: true,
        github: None,
    }
}

/// The roles a caller may play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Installation,
    Repository,
    BootstrapInForce,
    BootstrapOver,
    Nobody,
}

const ROLES: [Role; 5] = [
    Role::Installation,
    Role::Repository,
    Role::BootstrapInForce,
    Role::BootstrapOver,
    Role::Nobody,
];

fn link(login: &str, state: LinkState) -> Option<CallerLink> {
    Some(CallerLink {
        login: Login(login.to_owned()),
        state,
    })
}

/// The facts of `role` on `project`, `widgets` the config repository's, with an active link.
fn facts<'a>(session: &'a Session, role: Role, project: Option<ProjectId>) -> AdminFacts<'a> {
    let owners = |logins: &[&str]| logins.iter().map(|l| Login((*l).to_owned())).collect();
    let config_owners = match role {
        Role::BootstrapInForce => Vec::new(),
        _ => owners(&["bob"]),
    };
    let project_owners = match &project {
        Some(project) if *project == gadgets() => owners(&["carol"]),
        _ => config_owners.clone(),
    };
    let (login, bootstrap) = match role {
        Role::Installation => ("Bob", false),
        Role::Repository => ("carol", false),
        Role::BootstrapInForce | Role::BootstrapOver => ("ops", true),
        Role::Nobody => ("mallory", false),
    };
    AdminFacts {
        session,
        window_length: LENGTH,
        now: now(),
        act_as_user: true,
        action_project: project,
        config_project: Some(widgets()),
        config_owners,
        project_owners,
        link: link(login, LinkState::Active),
        bootstrap_operator: bootstrap,
    }
}

/// What `role` is expected to be answered for `action` on `project`, under `Via::PlaneRecord`
/// with the window open.
fn expected(role: Role, action: ActionKind, project: &ProjectId) -> AdminAnswer {
    let home = *project == widgets();
    let allowed = match role {
        Role::Installation => true,
        Role::Repository => !home && REPOSITORY_ACTIONS.contains(&action),
        Role::BootstrapInForce => home || action != ActionKind::AcceptOwners,
        Role::BootstrapOver | Role::Nobody => false,
    };
    if allowed {
        AdminAnswer::Allowed
    } else {
        AdminAnswer::Refused(AdminRefusal::NotAdministrator)
    }
}

#[test]
fn every_role_is_answered_each_plane_administration_value_on_both_repositories() {
    let session = session();
    for role in ROLES {
        for project in [widgets(), gadgets()] {
            for action in PLANE {
                let facts = facts(&session, role, Some(project.clone()));
                assert_eq!(
                    decide(&facts, action, Via::PlaneRecord),
                    expected(role, action, &project),
                    "{role:?} {action:?} on {project:?}"
                );
            }
        }
    }
}

#[test]
fn a_repository_administrator_is_refused_revocation_and_other_repositories() {
    let session = session();
    let on = |project| facts(&session, Role::Repository, Some(project));
    assert_eq!(
        decide(&on(gadgets()), ActionKind::AcceptOwners, Via::PlaneRecord),
        AdminAnswer::Allowed
    );
    for action in [ActionKind::RevokeAnySession, ActionKind::LoginToken] {
        assert_eq!(
            decide(&on(gadgets()), action, Via::PlaneRecord),
            AdminAnswer::Refused(AdminRefusal::NotAdministrator)
        );
    }
    for action in PLANE {
        assert_eq!(
            decide(&on(widgets()), action, Via::PlaneRecord),
            AdminAnswer::Refused(AdminRefusal::NotAdministrator)
        );
    }
}

#[test]
fn installation_wide_actions_answer_alike_on_either_served_repository() {
    let session = session();
    for role in ROLES {
        for action in [ActionKind::LoginToken, ActionKind::RevokeAnySession] {
            let home = decide(
                &facts(&session, role, Some(widgets())),
                action,
                Via::PlaneRecord,
            );
            let other = decide(
                &facts(&session, role, Some(gadgets())),
                action,
                Via::PlaneRecord,
            );
            assert_eq!(home, other, "{role:?} {action:?}");
        }
    }
}

#[test]
fn a_non_plane_action_is_refused_for_every_role() {
    let session = session();
    for role in ROLES {
        for action in [
            ActionKind::Unspecified,
            ActionKind::Comment,
            ActionKind::BranchProtection,
            ActionKind::SettingsWrite,
            ActionKind::Merge,
        ] {
            for via in [Via::PlaneRecord, Via::GitHub] {
                assert_eq!(
                    decide(&facts(&session, role, Some(widgets())), action, via),
                    AdminAnswer::Refused(AdminRefusal::NotPlaneAdministration),
                    "{role:?} {action:?}"
                );
            }
        }
    }
}

#[test]
fn no_config_repository_refuses_every_value_as_not_served() {
    let session = session();
    for role in ROLES {
        for action in PLANE {
            let mut facts = facts(&session, role, None);
            facts.config_project = None;
            facts.config_owners = Vec::new();
            facts.project_owners = Vec::new();
            assert!(facts.bootstrap_fallback());
            assert_eq!(
                decide(&facts, action, Via::PlaneRecord),
                AdminAnswer::Refused(AdminRefusal::NotServed),
                "{role:?} {action:?}"
            );
        }
    }
}

#[test]
fn an_unserved_repository_is_refused_as_not_served() {
    let session = session();
    for role in ROLES {
        for action in PLANE {
            assert_eq!(
                decide(&facts(&session, role, None), action, Via::PlaneRecord),
                AdminAnswer::Refused(AdminRefusal::NotServed),
                "{role:?} {action:?}"
            );
        }
    }
}

#[test]
fn an_allowed_caller_outside_its_window_gets_confirm() {
    let never = Session {
        admin_window_at: None,
        admin_window_opener: None,
        ..session()
    };
    let expired = Session {
        admin_window_at: Some(now() - LENGTH - Duration::from_secs(1)),
        ..session()
    };
    let other_purpose = Session {
        admin_purpose: Some(purpose(ActionKind::LoginToken)),
        ..session()
    };
    for closed in [&never, &expired, &other_purpose] {
        for role in [Role::Installation, Role::BootstrapInForce] {
            let facts = facts(closed, role, Some(widgets()));
            let answer = decide(&facts, ActionKind::PlaneSettings, Via::PlaneRecord);
            assert_eq!(answer, AdminAnswer::Confirm, "{role:?} {closed:?}");
            assert_eq!(
                answer
                    .availability(ActionKind::PlaneSettings)
                    .map(|availability| availability.state),
                Some(AvailabilityState::Confirm as i32)
            );
        }
    }
    let every = session();
    assert_eq!(
        decide(
            &facts(&every, Role::Installation, Some(widgets())),
            ActionKind::PlaneSettings,
            Via::PlaneRecord
        ),
        AdminAnswer::Allowed
    );
    // A window open for the action's own purpose holds it.
    assert_eq!(
        decide(
            &facts(&other_purpose, Role::Installation, Some(widgets())),
            ActionKind::LoginToken,
            Via::PlaneRecord
        ),
        AdminAnswer::Allowed
    );
}

#[test]
fn a_refused_caller_is_refused_whatever_its_window() {
    let never = Session {
        admin_window_at: None,
        admin_window_opener: None,
        ..session()
    };
    assert_eq!(
        decide(
            &facts(&never, Role::Nobody, Some(widgets())),
            ActionKind::PlaneSettings,
            Via::PlaneRecord
        ),
        AdminAnswer::Refused(AdminRefusal::NotAdministrator)
    );
}

#[test]
fn github_writes_need_an_interactive_session_and_an_active_link() {
    let interactive = session();
    let batch = Session {
        interactive: false,
        ..session()
    };
    let action = ActionKind::PlaneSettings;
    let github = |facts: &AdminFacts<'_>| decide(facts, action, Via::GitHub);

    let admin = facts(&batch, Role::Installation, Some(widgets()));
    assert_eq!(
        github(&admin),
        AdminAnswer::Refused(AdminRefusal::NotInteractive)
    );
    let mut unlinked = facts(&batch, Role::Installation, Some(widgets()));
    unlinked.link = None;
    assert_eq!(
        github(&unlinked),
        AdminAnswer::Refused(AdminRefusal::NotInteractive)
    );

    for role in [Role::Installation, Role::Nobody] {
        let mut unlinked = facts(&interactive, role, Some(widgets()));
        unlinked.link = None;
        assert_eq!(
            github(&unlinked),
            AdminAnswer::Refused(AdminRefusal::NoLink),
            "{role:?}"
        );
    }

    for state in [LinkState::RefreshFailed, LinkState::Revoked] {
        let mut broken = facts(&interactive, Role::Installation, Some(widgets()));
        broken.link = link("bob", state);
        assert_eq!(
            github(&broken),
            AdminAnswer::Refused(AdminRefusal::LinkBroken),
            "{state:?}"
        );
    }

    let mut operator = facts(&interactive, Role::BootstrapInForce, Some(widgets()));
    operator.link = None;
    assert_eq!(
        github(&operator),
        AdminAnswer::Refused(AdminRefusal::NoLink)
    );
    let operator = facts(&interactive, Role::BootstrapInForce, Some(widgets()));
    assert_eq!(
        github(&operator),
        AdminAnswer::Refused(AdminRefusal::NotAdministrator)
    );

    let admin = facts(&interactive, Role::Installation, Some(widgets()));
    assert_eq!(github(&admin), AdminAnswer::Allowed);
}

fn hidden(action: ActionKind, reason: AvailabilityReason) -> Option<ActionAvailability> {
    Some(ActionAvailability {
        action: action as i32,
        state: AvailabilityState::Hidden as i32,
        url: String::new(),
        reason: reason as i32,
    })
}

#[test]
fn each_answer_gives_its_availability() {
    let action = ActionKind::RunnerRegistrationToken;
    assert_eq!(
        AdminAnswer::Allowed.availability(action),
        Some(ActionAvailability {
            action: action as i32,
            state: AvailabilityState::Act as i32,
            url: String::new(),
            reason: AvailabilityReason::Unspecified as i32,
        })
    );
    assert_eq!(
        AdminAnswer::Confirm.availability(action),
        Some(ActionAvailability {
            action: action as i32,
            state: AvailabilityState::Confirm as i32,
            url: String::new(),
            reason: AvailabilityReason::Unspecified as i32,
        })
    );
    for (refusal, reason) in [
        (
            AdminRefusal::NotInteractive,
            AvailabilityReason::NonInteractiveSession,
        ),
        (
            AdminRefusal::ActingDisabled,
            AvailabilityReason::ActingDisabled,
        ),
        (AdminRefusal::NoLink, AvailabilityReason::NoLink),
        (AdminRefusal::LinkBroken, AvailabilityReason::LinkBroken),
        (
            AdminRefusal::NotAdministrator,
            AvailabilityReason::InsufficientRole,
        ),
        (
            AdminRefusal::NotServed,
            AvailabilityReason::InsufficientRole,
        ),
        (
            AdminRefusal::NotPlaneAdministration,
            AvailabilityReason::InsufficientRole,
        ),
    ] {
        assert_eq!(
            AdminAnswer::Refused(refusal).availability(action),
            hidden(action, reason),
            "{refusal:?}"
        );
    }
    assert_eq!(
        AdminAnswer::Unavailable(Unavailable {
            read: "role",
            error: "scripted".to_owned(),
        })
        .availability(action),
        None
    );
}

#[test]
fn both_broken_link_states_give_link_broken_availability() {
    let session = session();
    for state in [LinkState::RefreshFailed, LinkState::Revoked] {
        let mut facts = facts(&session, Role::Installation, Some(widgets()));
        facts.link = link("bob", state);
        let action = ActionKind::PlaneSettings;
        assert_eq!(
            decide(&facts, action, Via::GitHub).availability(action),
            hidden(action, AvailabilityReason::LinkBroken)
        );
    }
}

#[test]
fn a_github_write_is_refused_with_acting_disabled_between_the_interactive_and_link_tests() {
    let interactive = session();
    let batch = Session {
        interactive: false,
        ..session()
    };
    let action = ActionKind::PlaneSettings;

    let mut admin = facts(&interactive, Role::Installation, Some(widgets()));
    admin.act_as_user = false;
    let answer = decide(&admin, action, Via::GitHub);
    assert_eq!(answer, AdminAnswer::Refused(AdminRefusal::ActingDisabled));
    assert_eq!(
        answer.availability(action),
        hidden(action, AvailabilityReason::ActingDisabled)
    );

    // The interactive test comes first.
    let mut batch_admin = facts(&batch, Role::Installation, Some(widgets()));
    batch_admin.act_as_user = false;
    assert_eq!(
        decide(&batch_admin, action, Via::GitHub),
        AdminAnswer::Refused(AdminRefusal::NotInteractive)
    );

    // The link tests come after it.
    let mut unlinked = facts(&interactive, Role::Installation, Some(widgets()));
    unlinked.act_as_user = false;
    unlinked.link = None;
    assert_eq!(
        decide(&unlinked, action, Via::GitHub),
        AdminAnswer::Refused(AdminRefusal::ActingDisabled)
    );
    let mut broken = facts(&interactive, Role::Installation, Some(widgets()));
    broken.act_as_user = false;
    broken.link = link("bob", LinkState::Revoked);
    assert_eq!(
        decide(&broken, action, Via::GitHub),
        AdminAnswer::Refused(AdminRefusal::ActingDisabled)
    );

    // A plane record needs no acting.
    assert_eq!(
        decide(&admin, action, Via::PlaneRecord),
        AdminAnswer::Allowed
    );
}

#[test]
fn a_config_owner_with_a_broken_link_holds_no_role_on_plane_records() {
    let session = session();
    for state in [LinkState::RefreshFailed, LinkState::Revoked] {
        for (role, login, project) in [
            (Role::Installation, "bob", widgets()),
            (Role::Installation, "bob", gadgets()),
            (Role::Repository, "carol", gadgets()),
        ] {
            for action in PLANE {
                let mut facts = facts(&session, role, Some(project.clone()));
                facts.link = link(login, state);
                assert_eq!(
                    decide(&facts, action, Via::PlaneRecord),
                    AdminAnswer::Refused(AdminRefusal::NotAdministrator),
                    "{state:?} {role:?} {action:?} on {project:?}"
                );
            }
        }
    }
}

#[test]
fn a_bootstrap_operator_with_a_broken_link_keeps_its_fallback_actions() {
    let session = session();
    for state in [LinkState::RefreshFailed, LinkState::Revoked] {
        for action in PLANE {
            let mut facts = facts(&session, Role::BootstrapInForce, Some(widgets()));
            facts.link = link("ops", state);
            assert_eq!(
                decide(&facts, action, Via::PlaneRecord),
                AdminAnswer::Allowed,
                "{state:?} {action:?}"
            );
        }
    }
}
