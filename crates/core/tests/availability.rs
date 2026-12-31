//! The pure availability evaluator, its fallback URLs and CODEOWNERS ownership at accepted
//! states: each reason from its own input, the switch, non-interactive sessions, merge never
//! `act`, every `open_on_github` with its URL, no CODEOWNERS read without an accepted state or at
//! a commit other than the source's, and the logins a CODEOWNERS rule names for a path.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mintswarm_config::{Action, ActionTable, ActionTrust, People};
use mintswarm_core::action_endpoints::{Endpoint, endpoint};
use mintswarm_core::admin_window::{self, ENDPOINT_ADMIN_ROWS};
use mintswarm_core::availability::ownership::{
    AcceptedStateSource, CodeOwnersAt, NoAcceptedState, Read, config_owner, named_owners,
};
use mintswarm_core::availability::urls::fallback_url;
use mintswarm_core::availability::{Facts, ITEM_ACTIONS, PULL_ACTIONS, Target, decide, decide_all};
use mintswarm_domain::auth::{
    AdminPurpose, AdminScope, AdminWindowOpener, AdminWindowState, ClientKindName,
};
use mintswarm_domain::hosting::{CodeOwnersFile, GitHost};
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_github::Permissions;
use mintswarm_proto::auth::v1::{
    ActionAvailability, ActionKind, AvailabilityReason, AvailabilityState, LinkState,
};
use mintswarm_rules::approver::IssueOwner;

const REPOSITORY: &str = "acme/widgets";
const PERSON: &str = "octocat";

/// The `ActionKind` values with an endpoint row: the 18 values of §12, every value but
/// `Unspecified` and the plane administration values of §10.1.
fn kinds() -> Vec<ActionKind> {
    (1..=18)
        .map(|value| ActionKind::try_from(value).expect("an ActionKind value"))
        .collect()
}

fn git() -> GitHost {
    GitHost::default()
}

fn item() -> Target {
    Target::Item {
        repository: REPOSITORY.to_owned(),
        number: 42,
        owner: Some(IssueOwner::Person(Login(PERSON.to_owned()))),
    }
}

fn pull() -> Target {
    Target::Pull {
        repository: REPOSITORY.to_owned(),
        number: 7,
    }
}

fn comment() -> Target {
    Target::Comment {
        repository: REPOSITORY.to_owned(),
        number: 42,
        comment: 9001,
    }
}

/// The target `kind` is decided on: a comment for edits and reactions, a pull request for
/// reviews and merge, and an item for the rest.
fn target_of(kind: ActionKind) -> Target {
    match kind {
        ActionKind::EditComment | ActionKind::React => comment(),
        ActionKind::Review | ActionKind::Merge => pull(),
        _ => item(),
    }
}

/// Every permission any endpoint row needs.
fn full_grants() -> Permissions {
    kinds()
        .into_iter()
        .filter_map(endpoint)
        .fold(Permissions::default(), |joined, row| {
            joined.and((row.permissions)())
        })
}

/// A trust table counting the issue's owner for the three approvals.
fn owner_trust() -> ActionTable {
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

/// The all-act baseline: an interactive session with the switch on, an active link, an admin
/// role, every grant and a table trusting the issue's owner.
fn baseline() -> Facts {
    let mut facts = Facts::new(
        true,
        ClientKindName("CLIENT_KIND_WEB".to_owned()),
        true,
        git(),
    );
    facts.link = Some(LinkState::Active);
    facts.login = Some(Login(PERSON.to_owned()));
    facts.role = Some(RepoRole::Admin);
    facts.trust = Some(owner_trust());
    facts.grants = Some(full_grants());
    facts
}

/// The endpoint table with every row refusing user tokens.
fn refusing(kind: ActionKind) -> Option<Endpoint> {
    endpoint(kind).map(|row| Endpoint {
        user_token: false,
        ..row
    })
}

fn decided(facts: &Facts, kind: ActionKind, target: &Target) -> ActionAvailability {
    decide(facts, kind, target).unwrap_or_else(|| panic!("{kind:?} is decided"))
}

fn assert_open(availability: &ActionAvailability, reason: AvailabilityReason, url: &str) {
    assert_eq!(
        availability.state,
        AvailabilityState::OpenOnGithub as i32,
        "{availability:?}"
    );
    assert_eq!(availability.reason, reason as i32, "{availability:?}");
    assert_eq!(availability.url, url, "{availability:?}");
}

#[test]
fn the_baseline_acts_on_every_offered_action() {
    let facts = baseline();
    for kind in kinds() {
        if kind == ActionKind::Merge {
            continue;
        }
        let availability = decided(&facts, kind, &target_of(kind));
        assert_eq!(
            availability.state,
            AvailabilityState::Act as i32,
            "{kind:?}: {availability:?}"
        );
        assert_eq!(availability.reason, AvailabilityReason::Unspecified as i32);
        assert!(availability.url.is_empty());
    }
}

#[test]
fn with_the_switch_off_every_action_opens_github_as_acting_disabled() {
    let mut facts = baseline();
    facts.act_as_user = false;
    for kind in kinds() {
        let target = target_of(kind);
        assert_open(
            &decided(&facts, kind, &target),
            AvailabilityReason::ActingDisabled,
            &fallback_url(&git(), kind, &target),
        );
    }
}

#[test]
fn a_non_interactive_session_is_hidden_for_every_action() {
    for act_as_user in [true, false] {
        for link in [None, Some(LinkState::Active)] {
            let mut facts = baseline();
            facts.interactive = false;
            facts.act_as_user = act_as_user;
            facts.link = link;
            for kind in kinds() {
                let availability = decided(&facts, kind, &target_of(kind));
                assert_eq!(availability.state, AvailabilityState::Hidden as i32);
                assert_eq!(
                    availability.reason,
                    AvailabilityReason::NonInteractiveSession as i32
                );
                assert!(availability.url.is_empty(), "{availability:?}");
            }
        }
    }
}

#[test]
fn each_reason_comes_from_its_own_input() {
    type Flip = fn(&mut Facts);
    let rows: [(&str, Flip, ActionKind, AvailabilityReason); 8] = [
        (
            "no link",
            |facts| facts.link = None,
            ActionKind::Comment,
            AvailabilityReason::NoLink,
        ),
        (
            "a refresh_failed link",
            |facts| facts.link = Some(LinkState::RefreshFailed),
            ActionKind::Comment,
            AvailabilityReason::LinkBroken,
        ),
        (
            "a revoked link",
            |facts| facts.link = Some(LinkState::Revoked),
            ActionKind::Comment,
            AvailabilityReason::LinkBroken,
        ),
        (
            "a role below the row's least role",
            |facts| facts.role = Some(RepoRole::Read),
            ActionKind::AddLabel,
            AvailabilityReason::InsufficientRole,
        ),
        (
            "an approval by another person than the owner",
            |facts| facts.login = Some(Login("hubot".to_owned())),
            ActionKind::ApprovePlan,
            AvailabilityReason::NotTrusted,
        ),
        (
            "an approval by the owner with a role that cannot write",
            |facts| facts.role = Some(RepoRole::Read),
            ActionKind::ApprovePlan,
            AvailabilityReason::InsufficientRole,
        ),
        (
            "a grant without the row's permission",
            |facts| facts.grants = Some(Permissions::read(["metadata"])),
            ActionKind::AddLabel,
            AvailabilityReason::AppPermissionMissing,
        ),
        (
            "an endpoint refusing user tokens",
            |facts| facts.endpoint = refusing,
            ActionKind::Comment,
            AvailabilityReason::EndpointRefusesUserToken,
        ),
    ];
    for (name, flip, kind, reason) in rows {
        let target = target_of(kind);
        let mut facts = baseline();
        assert_eq!(
            decided(&facts, kind, &target).state,
            AvailabilityState::Act as i32,
            "{name}: the baseline acts"
        );
        flip(&mut facts);
        let availability = decided(&facts, kind, &target);
        assert_eq!(
            availability.reason, reason as i32,
            "{name}: {availability:?}"
        );
        assert_open(&availability, reason, &fallback_url(&git(), kind, &target));
    }
}

#[test]
fn an_unowned_issue_takes_any_writer_and_an_unread_owner_counts_no_one() {
    let mut facts = baseline();
    facts.login = Some(Login("hubot".to_owned()));
    let unowned = Target::Item {
        repository: REPOSITORY.to_owned(),
        number: 42,
        owner: Some(IssueOwner::Unowned),
    };
    assert_eq!(
        decided(&facts, ActionKind::ApproveDesign, &unowned).state,
        AvailabilityState::Act as i32
    );
    let unread = Target::Item {
        repository: REPOSITORY.to_owned(),
        number: 42,
        owner: None,
    };
    assert_eq!(
        decided(&facts, ActionKind::ApproveDesign, &unread).reason,
        AvailabilityReason::NotTrusted as i32
    );
}

#[test]
fn a_none_row_trusts_no_one_and_no_trust_table_is_undecided() {
    let mut facts = baseline();
    facts.trust = Some(ActionTable::default());
    assert_eq!(
        decided(&facts, ActionKind::ApprovePlan, &item()).reason,
        AvailabilityReason::NotTrusted as i32
    );
    facts.trust = None;
    assert!(decide(&facts, ActionKind::ApprovePlan, &item()).is_none());
    assert!(decide_all(&facts, &ITEM_ACTIONS, &item()).is_none());
    assert_eq!(
        decided(&facts, ActionKind::AddLabel, &item()).state,
        AvailabilityState::Act as i32,
        "only the approvals read the trust table"
    );
}

#[test]
fn a_missing_role_or_grants_leave_the_action_undecided() {
    let mut facts = baseline();
    facts.role = None;
    assert!(decide(&facts, ActionKind::Comment, &item()).is_none());
    let mut facts = baseline();
    facts.grants = None;
    assert!(decide(&facts, ActionKind::Comment, &item()).is_none());
    assert_eq!(
        decided(&facts, ActionKind::Merge, &pull()).reason,
        AvailabilityReason::NotTrusted as i32,
        "merge is decided before the App step"
    );
}

#[test]
fn the_confirm_hook_turns_act_into_confirm() {
    let mut facts = baseline();
    facts.confirm = Arc::new(|_, kind| kind == ActionKind::Comment);
    assert_eq!(
        decided(&facts, ActionKind::Comment, &item()).state,
        AvailabilityState::Confirm as i32
    );
    assert_eq!(
        decided(&facts, ActionKind::AddLabel, &item()).state,
        AvailabilityState::Act as i32
    );
}

/// The time the window tests read the facts at.
fn read_at() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// The admin window length of the window tests: 30 minutes.
const LENGTH: Duration = Duration::from_secs(30 * 60);

/// The baseline under the served confirm hook, read at [`read_at`] with a [`LENGTH`] window
/// opened at `at` by `opener` for `purpose`.
fn windowed(
    at: Option<SystemTime>,
    opener: AdminWindowOpener,
    purpose: Option<ActionKind>,
) -> Facts {
    let mut facts = baseline();
    facts.confirm = admin_window::confirm_hook();
    facts.now = read_at();
    facts.admin_window_length = LENGTH;
    facts.admin_window = AdminWindowState {
        at,
        purpose: purpose.map(admin_window::purpose),
        opener: at.map(|_| opener),
    };
    facts
}

fn state_of(facts: &Facts, kind: ActionKind) -> AvailabilityState {
    AvailabilityState::try_from(decided(facts, kind, &target_of(kind)).state)
        .expect("an AvailabilityState value")
}

#[test]
fn an_endpoint_admin_row_confirms_outside_the_window_and_acts_inside_it() {
    let github = AdminWindowOpener::GithubFreshSignIn;
    let unset = windowed(None, github, None);
    let stale = windowed(
        Some(read_at() - LENGTH - Duration::from_secs(1)),
        github,
        None,
    );
    let fresh = windowed(Some(read_at()), github, None);
    let edge = windowed(Some(read_at() - LENGTH), github, None);
    for kind in ENDPOINT_ADMIN_ROWS {
        assert_eq!(
            state_of(&unset, kind),
            AvailabilityState::Confirm,
            "{kind:?}"
        );
        assert_eq!(
            state_of(&stale, kind),
            AvailabilityState::Confirm,
            "{kind:?}"
        );
        assert_eq!(state_of(&fresh, kind), AvailabilityState::Act, "{kind:?}");
        assert_eq!(state_of(&edge, kind), AvailabilityState::Act, "{kind:?}");
    }
}

#[test]
fn a_window_for_one_purpose_confirms_the_other_endpoint_admin_rows() {
    let github = AdminWindowOpener::GithubFreshSignIn;
    let rulesets = windowed(Some(read_at()), github, Some(ActionKind::Rulesets));
    assert_eq!(
        state_of(&rulesets, ActionKind::BranchProtection),
        AvailabilityState::Confirm
    );
    assert_eq!(
        state_of(&rulesets, ActionKind::Rulesets),
        AvailabilityState::Act
    );
    let every = windowed(Some(read_at()), github, None);
    for kind in ENDPOINT_ADMIN_ROWS {
        assert_eq!(state_of(&every, kind), AvailabilityState::Act, "{kind:?}");
    }
}

#[test]
fn the_admin_window_hook_never_confirms_an_action_that_is_not_an_endpoint_admin_row() {
    let hook = admin_window::confirm_hook();
    let mut windows = vec![windowed(None, AdminWindowOpener::GithubFreshSignIn, None)];
    for opener in [
        AdminWindowOpener::GithubFreshSignIn,
        AdminWindowOpener::OidcFreshSignIn,
        AdminWindowOpener::HostConfirmation,
    ] {
        windows.push(windowed(Some(read_at()), opener, None));
    }
    for facts in &windows {
        // Every window here is open for every purpose but the first, which is unset, so only
        // the opener and the row decide.
        let github_window = facts.admin_window.at.is_some()
            && facts.admin_window.opener == Some(AdminWindowOpener::GithubFreshSignIn);
        for kind in (0..).map_while(|value| ActionKind::try_from(value).ok()) {
            assert_eq!(
                hook(facts, kind),
                ENDPOINT_ADMIN_ROWS.contains(&kind) && !github_window,
                "{kind:?} under {:?}",
                facts.admin_window
            );
        }
        for kind in kinds() {
            if !ENDPOINT_ADMIN_ROWS.contains(&kind) {
                assert_ne!(
                    state_of(facts, kind),
                    AvailabilityState::Confirm,
                    "{kind:?} under {:?}",
                    facts.admin_window
                );
            }
        }
    }
}

#[test]
fn only_a_github_fresh_sign_in_window_holds_the_endpoint_admin_rows() {
    let oidc = windowed(Some(read_at()), AdminWindowOpener::OidcFreshSignIn, None);
    let host = windowed(
        Some(read_at()),
        AdminWindowOpener::HostConfirmation,
        Some(ActionKind::BranchProtection),
    );
    let github = windowed(Some(read_at()), AdminWindowOpener::GithubFreshSignIn, None);
    let kind = ActionKind::BranchProtection;
    assert_eq!(state_of(&oidc, kind), AvailabilityState::Confirm);
    assert_eq!(state_of(&host, kind), AvailabilityState::Confirm);
    assert_eq!(state_of(&github, kind), AvailabilityState::Act);

    let accept = ActionKind::AcceptOwners;
    assert_eq!(admin_window::scope(accept), AdminScope::Plane);
    assert_eq!(
        admin_window::purpose(accept),
        AdminPurpose("ACTION_KIND_ACCEPT_OWNERS".to_owned())
    );
    assert!(oidc.admin_window.holds(
        read_at(),
        LENGTH,
        &admin_window::purpose(accept),
        admin_window::scope(accept),
    ));
}

fn repository() -> Target {
    Target::Repository {
        repository: REPOSITORY.to_owned(),
    }
}

#[test]
fn an_endpoint_admin_row_on_a_repository_opens_its_settings_or_confirms() {
    let mut unlinked = baseline();
    unlinked.link = None;
    let settings = [
        (
            ActionKind::BranchProtection,
            "https://github.com/acme/widgets/settings/branches",
        ),
        (
            ActionKind::Rulesets,
            "https://github.com/acme/widgets/settings/rules",
        ),
        (
            ActionKind::RepositorySettings,
            "https://github.com/acme/widgets/settings",
        ),
        (
            ActionKind::IssueTypes,
            "https://github.com/organizations/acme/settings",
        ),
        (
            ActionKind::IssueFields,
            "https://github.com/organizations/acme/settings",
        ),
    ];
    assert_eq!(settings.map(|(kind, _)| kind), ENDPOINT_ADMIN_ROWS);
    for (kind, url) in settings {
        assert_open(
            &decided(&unlinked, kind, &repository()),
            AvailabilityReason::NoLink,
            url,
        );
    }
    let oidc = windowed(Some(read_at()), AdminWindowOpener::OidcFreshSignIn, None);
    let host = windowed(Some(read_at()), AdminWindowOpener::HostConfirmation, None);
    let github = windowed(Some(read_at()), AdminWindowOpener::GithubFreshSignIn, None);
    for kind in ENDPOINT_ADMIN_ROWS {
        for facts in [&oidc, &host] {
            assert_eq!(
                decided(facts, kind, &repository()).state,
                AvailabilityState::Confirm as i32,
                "{kind:?} under {:?}",
                facts.admin_window
            );
        }
        assert_eq!(
            decided(&github, kind, &repository()).state,
            AvailabilityState::Act as i32,
            "{kind:?}"
        );
    }
}

#[test]
fn an_item_action_on_a_repository_falls_back_to_the_repository_s_page() {
    for kind in [
        ActionKind::Comment,
        ActionKind::EditComment,
        ActionKind::Review,
        ActionKind::Merge,
        ActionKind::ApprovePlan,
    ] {
        assert_eq!(
            fallback_url(&git(), kind, &repository()),
            "https://github.com/acme/widgets",
            "{kind:?}"
        );
    }
}

/// Every combination of the inputs the merge and URL properties range over.
fn every_facts() -> Vec<Facts> {
    let mut all = Vec::new();
    for interactive in [true, false] {
        for act_as_user in [true, false] {
            for link in [
                None,
                Some(LinkState::Active),
                Some(LinkState::RefreshFailed),
                Some(LinkState::Revoked),
            ] {
                for role in [
                    RepoRole::Admin,
                    RepoRole::Maintain,
                    RepoRole::Write,
                    RepoRole::Triage,
                    RepoRole::Read,
                    RepoRole::NoAccess,
                ] {
                    for grants in [full_grants(), Permissions::default()] {
                        for table in [endpoint as fn(ActionKind) -> Option<Endpoint>, refusing] {
                            let mut facts = baseline();
                            facts.interactive = interactive;
                            facts.act_as_user = act_as_user;
                            facts.link = link;
                            facts.role = Some(role);
                            facts.grants = Some(grants.clone());
                            facts.endpoint = table;
                            all.push(facts);
                        }
                    }
                }
            }
        }
    }
    all
}

#[test]
fn merge_is_never_act_for_a_person() {
    for facts in every_facts() {
        let availability = decided(&facts, ActionKind::Merge, &pull());
        assert_ne!(
            availability.state,
            AvailabilityState::Act as i32,
            "{facts:?}"
        );
        assert_ne!(
            availability.state,
            AvailabilityState::Confirm as i32,
            "{facts:?}"
        );
    }
    assert_open(
        &decided(&baseline(), ActionKind::Merge, &pull()),
        AvailabilityReason::NotTrusted,
        "https://github.com/acme/widgets/pull/7",
    );
}

#[test]
fn every_open_on_github_carries_the_builders_url_and_never_an_empty_one() {
    for facts in every_facts() {
        for kind in kinds() {
            for target in [item(), pull(), comment()] {
                let availability = decided(&facts, kind, &target);
                if availability.state == AvailabilityState::OpenOnGithub as i32 {
                    assert_eq!(availability.url, fallback_url(&git(), kind, &target));
                    assert!(!availability.url.is_empty());
                }
            }
        }
    }
}

#[test]
fn the_item_and_pull_lists_hold_their_actions() {
    let facts = baseline();
    let items = decide_all(&facts, &ITEM_ACTIONS, &item()).expect("decided");
    let pulls = decide_all(&facts, &PULL_ACTIONS, &pull()).expect("decided");
    let actions = |list: &[ActionAvailability]| -> Vec<i32> {
        list.iter()
            .map(|availability| availability.action)
            .collect()
    };
    assert_eq!(
        actions(&items),
        ITEM_ACTIONS
            .iter()
            .map(|kind| *kind as i32)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        actions(&pulls),
        PULL_ACTIONS
            .iter()
            .map(|kind| *kind as i32)
            .collect::<Vec<_>>()
    );
}

#[test]
fn fallback_urls_follow_design_section_nine() {
    let git = git();
    let base = "https://github.com/acme/widgets";
    assert_eq!(
        fallback_url(&git, ActionKind::Review, &pull()),
        format!("{base}/pull/7/files")
    );
    for kind in [
        ActionKind::EditComment,
        ActionKind::React,
        ActionKind::Comment,
    ] {
        assert_eq!(
            fallback_url(&git, kind, &comment()),
            format!("{base}/issues/42#issuecomment-9001"),
            "{kind:?}"
        );
    }
    for kind in [
        ActionKind::AddLabel,
        ActionKind::RemoveLabel,
        ActionKind::SetField,
        ActionKind::ApproveDesign,
        ActionKind::ApprovePlan,
        ActionKind::ApproveDecomposition,
        ActionKind::UpdateArtefact,
        ActionKind::Comment,
    ] {
        assert_eq!(
            fallback_url(&git, kind, &item()),
            format!("{base}/issues/42"),
            "{kind:?}"
        );
    }
    for kind in [
        ActionKind::AddLabel,
        ActionKind::RemoveLabel,
        ActionKind::Comment,
        ActionKind::Merge,
    ] {
        assert_eq!(
            fallback_url(&git, kind, &pull()),
            format!("{base}/pull/7"),
            "{kind:?}"
        );
    }
    assert_eq!(
        fallback_url(&git, ActionKind::BranchProtection, &item()),
        format!("{base}/settings/branches")
    );
    assert_eq!(
        fallback_url(&git, ActionKind::Rulesets, &item()),
        format!("{base}/settings/rules")
    );
    assert_eq!(
        fallback_url(&git, ActionKind::RepositorySettings, &item()),
        format!("{base}/settings")
    );
    for kind in [ActionKind::IssueTypes, ActionKind::IssueFields] {
        assert_eq!(
            fallback_url(&git, kind, &item()),
            "https://github.com/organizations/acme/settings",
            "{kind:?}"
        );
    }
    assert_eq!(
        fallback_url(&git, ActionKind::SettingsWrite, &item()),
        format!("{base}/branches")
    );
    let enterprise = GitHost::parse("git.example.com:8443").expect("a git host");
    assert_eq!(
        fallback_url(&enterprise, ActionKind::Review, &pull()),
        "https://git.example.com:8443/acme/widgets/pull/7/files"
    );
}

/// A CODEOWNERS reader whose every commit holds `* @octocat`, recording the commits it is read
/// at.
#[derive(Default)]
struct Recording {
    reads: Mutex<Vec<RevId>>,
}

impl Recording {
    fn reads(&self) -> Vec<RevId> {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl CodeOwnersAt for Recording {
    fn codeowners_at(&self, rev: RevId) -> Read<'_, Option<CodeOwnersFile>> {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(rev);
        Box::pin(async {
            Ok(Some(CodeOwnersFile {
                path: RepoPath(b".github/CODEOWNERS".to_vec()),
                text: format!("* @{PERSON}\n"),
            }))
        })
    }
}

/// An accepted-state source giving one commit.
struct Accepted(RevId);

impl AcceptedStateSource for Accepted {
    fn default_branch<'a>(&'a self, _project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        let commit = self.0.clone();
        Box::pin(async move { Ok(Some(commit)) })
    }

    fn settings_location<'a>(&'a self, _project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        let commit = self.0.clone();
        Box::pin(async move { Ok(Some(commit)) })
    }
}

fn project() -> ProjectId {
    ProjectId("widgets".to_owned())
}

#[tokio::test]
async fn with_no_accepted_state_no_codeowners_is_read_and_ownership_is_empty() {
    let reader = Recording::default();
    let owner = config_owner(
        &NoAcceptedState,
        &reader,
        &project(),
        &Login(PERSON.to_owned()),
        RepoRole::Admin,
    )
    .await
    .expect("the ownership reads");
    assert!(!owner, "no accepted state gives no ownership");
    assert!(reader.reads().is_empty(), "no CODEOWNERS file is read");
}

#[tokio::test]
async fn codeowners_is_read_only_at_the_sources_commit() {
    let reader = Recording::default();
    let commit = RevId("c".repeat(40));
    let owner = config_owner(
        &Accepted(commit.clone()),
        &reader,
        &project(),
        &Login(PERSON.to_owned()),
        RepoRole::Write,
    )
    .await
    .expect("the ownership reads");
    assert!(owner, "the file at the accepted commit names the person");
    assert_eq!(reader.reads(), vec![commit.clone()]);
    let other = config_owner(
        &Accepted(commit.clone()),
        &reader,
        &project(),
        &Login("hubot".to_owned()),
        RepoRole::Write,
    )
    .await
    .expect("the ownership reads");
    assert!(!other, "another login owns nothing");
    let reader_only = config_owner(
        &Accepted(commit.clone()),
        &reader,
        &project(),
        &Login(PERSON.to_owned()),
        RepoRole::Read,
    )
    .await
    .expect("the ownership reads");
    assert!(!reader_only, "an owner without write access is not counted");
    assert_eq!(reader.reads(), vec![commit.clone(), commit.clone(), commit]);
}

#[test]
fn the_named_owners_are_the_individual_logins_of_the_last_matching_rule() {
    let text =
        "* @bob @acme/everyone\n/factory/installation.yaml @alice owner@example.com @Carol\n";
    assert_eq!(
        named_owners(text, "factory/installation.yaml"),
        vec![Login("alice".to_owned()), Login("Carol".to_owned())]
    );
    assert_eq!(
        named_owners(text, ".mintswarm/config.yaml"),
        vec![Login("bob".to_owned())]
    );
    assert!(named_owners("/docs/ @dora\n", ".mintswarm/config.yaml").is_empty());
}
