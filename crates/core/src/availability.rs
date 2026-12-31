//! Action availability (design #634 §5, §9 and §14): for each action on an item, a pull request
//! or a repository, whether a client offers it, asks for confirmation first, or opens GitHub at a
//! fallback URL.
//!
//! [`decide`] is a pure function over the [`Facts`] of one caller on one repository, which
//! [`load`] fills once per caller and repository. It checks, in this order, for one action:
//!
//! 1. a non-interactive session: `hidden`, `non_interactive_session`, with no URL;
//! 2. the `act_as_user` switch off: `acting_disabled`;
//! 3. no link: `no_link`; a `refresh_failed` or `revoked` link: `link_broken`;
//! 4. a role below the endpoint row's least role: `insufficient_role`;
//! 5. the trust: merge, which no person is offered (N2), and an approval that the project's
//!    `tracker.actions` row does not count the person for: `not_trusted`; an approval refused
//!    only because the owner's role cannot write: `insufficient_role`. No other action has a
//!    trust row, since the table decides whether an action counts, not whether the plane
//!    performs it (§9 input 5);
//! 6. the App's grants: `app_permission_missing` when no envoy installation covers the
//!    repository, when it is suspended, or when it lacks a permission the endpoint needs;
//! 7. an endpoint that refuses user tokens: `endpoint_refuses_user_token`;
//! 8. otherwise the confirm hook chooses between `confirm` and `act`. The plane serves
//!    [`admin_window::confirm_hook`](crate::admin_window::confirm_hook), which gives `confirm`
//!    for an endpoint admin row outside a session's admin window that holds it;
//!    [`never_confirm`] is the default of facts built without a window.
//!
//! Every reason but the first gives `open_on_github` with the URL of [`urls::fallback_url`].
//! When a step needs the role or the grants and the facts do not hold them, [`decide`] gives
//! `None`, and the caller serves no availability rather than a guess. GitHub's own answer at
//! write time still wins (N8): a 403 or 404 on a write drops the cached grants
//! ([`grants::AppGrants::refused`]).
//!
//! CODEOWNERS ownership is read only at the commit an accepted-state source gives
//! ([`ownership`]); with no accepted state no file is read and ownership is empty (§14).

pub mod grants;
pub mod load;
pub mod ownership;
pub mod urls;

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::{Action, ActionTable, People};
use mintswarm_domain::auth::{AdminWindowState, ClientKindName, DEFAULT_ADMIN_WINDOW};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::GitHubUserId;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::Permissions;
use mintswarm_proto::auth::v1::{
    ActionAvailability, ActionKind, AvailabilityReason, AvailabilityState, LinkState,
};
use mintswarm_rules::approver::{IssueOwner, NotApprover, issue_approver};

use crate::action_endpoints::{self, Endpoint};

/// What an action is decided on: an item, a pull request, a comment, or a repository for the
/// admin writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An issue, with its owner when the plane knows it.
    Item {
        /// `owner/name`.
        repository: String,
        /// The issue's number.
        number: u64,
        /// The issue's owner (D5); `None` when it was not read.
        owner: Option<IssueOwner>,
    },
    /// A pull request.
    Pull {
        /// `owner/name`.
        repository: String,
        /// The pull request's number.
        number: u64,
    },
    /// A comment on an issue or pull request, for replies, edits and reactions.
    Comment {
        /// `owner/name`.
        repository: String,
        /// The issue's or pull request's number.
        number: u64,
        /// The comment's id.
        comment: u64,
    },
    /// A repository, for the endpoint admin rows: its settings, and its owner organisation's
    /// issue types and issue fields.
    Repository {
        /// `owner/name`.
        repository: String,
    },
}

impl Target {
    /// The target's repository, `owner/name`.
    pub fn repository(&self) -> &str {
        match self {
            Self::Item { repository, .. }
            | Self::Pull { repository, .. }
            | Self::Comment { repository, .. }
            | Self::Repository { repository } => repository,
        }
    }

    /// The target's issue or pull request number; `None` for a repository.
    pub fn number(&self) -> Option<u64> {
        match self {
            Self::Item { number, .. }
            | Self::Pull { number, .. }
            | Self::Comment { number, .. } => Some(*number),
            Self::Repository { .. } => None,
        }
    }
}

/// The actions an item lists, in this order.
pub const ITEM_ACTIONS: [ActionKind; 8] = [
    ActionKind::Comment,
    ActionKind::AddLabel,
    ActionKind::RemoveLabel,
    ActionKind::SetField,
    ActionKind::UpdateArtefact,
    ActionKind::ApproveDesign,
    ActionKind::ApprovePlan,
    ActionKind::ApproveDecomposition,
];

/// The actions a pull request lists, in this order.
pub const PULL_ACTIONS: [ActionKind; 5] = [
    ActionKind::Comment,
    ActionKind::AddLabel,
    ActionKind::RemoveLabel,
    ActionKind::Review,
    ActionKind::Merge,
];

/// The actions an item lists.
pub fn item_actions() -> &'static [ActionKind] {
    &ITEM_ACTIONS
}

/// The actions a pull request lists.
pub fn pull_actions() -> &'static [ActionKind] {
    &PULL_ACTIONS
}

/// The confirm hook: whether an action that passed every check needs a confirmation first.
pub type ConfirmHook = Arc<dyn Fn(&Facts, ActionKind) -> bool + Send + Sync>;

/// The confirm hook that never asks for a confirmation: the default of [`Facts::new`]. The plane
/// serves [`admin_window::confirm_hook`](crate::admin_window::confirm_hook) instead.
pub fn never_confirm() -> ConfirmHook {
    Arc::new(|_, _| false)
}

/// What [`decide`] decides on, for one caller on one repository.
#[derive(Clone)]
pub struct Facts {
    /// Whether the session is interactive; false for token-provider sessions.
    pub interactive: bool,
    /// The session's client kind.
    pub client_kind: ClientKindName,
    /// The `act_as_user` switch.
    pub act_as_user: bool,
    /// The state of the caller's GitHub link; `None` without a link.
    pub link: Option<LinkState>,
    /// The linked GitHub login, the person the trust rows judge.
    pub login: Option<Login>,
    /// The linked GitHub user id; `None` without a link.
    pub github_user: Option<GitHubUserId>,
    /// The caller's role on the repository; `None` when it was not read.
    pub role: Option<RepoRole>,
    /// The project's `tracker.actions`; `None` when its settings have not loaded.
    pub trust: Option<ActionTable>,
    /// What the envoy's installations covering the repository were granted, empty when none
    /// covers it or the one that does is suspended; `None` when it was not read.
    pub grants: Option<Permissions>,
    /// Whether CODEOWNERS at the accepted state names the person for the config.
    pub config_owner: bool,
    /// The calling session's admin window.
    pub admin_window: AdminWindowState,
    /// How long an admin window stays open: `installation.admin_window`.
    pub admin_window_length: Duration,
    /// The time the facts were read at, which the confirm hook tests the window at.
    pub now: SystemTime,
    /// The git host the fallback URLs are on.
    pub git: GitHost,
    /// The endpoint table, [`action_endpoints::endpoint`] unless a test injects another.
    pub endpoint: fn(ActionKind) -> Option<Endpoint>,
    /// The confirm hook.
    pub confirm: ConfirmHook,
}

impl fmt::Debug for Facts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Facts")
            .field("interactive", &self.interactive)
            .field("client_kind", &self.client_kind)
            .field("act_as_user", &self.act_as_user)
            .field("link", &self.link)
            .field("login", &self.login)
            .field("github_user", &self.github_user)
            .field("role", &self.role)
            .field("trust", &self.trust)
            .field("grants", &self.grants)
            .field("config_owner", &self.config_owner)
            .field("admin_window", &self.admin_window)
            .field("admin_window_length", &self.admin_window_length)
            .field("now", &self.now)
            .field("git", &self.git)
            .finish_non_exhaustive()
    }
}

impl Facts {
    /// The facts of a session that is `interactive`, of `client_kind`, under the switch
    /// `act_as_user`, with nothing else known: no link, role, trust or grants, a closed admin
    /// window of [`DEFAULT_ADMIN_WINDOW`] read at the epoch, the plane's endpoint table and
    /// [`never_confirm`].
    pub fn new(
        interactive: bool,
        client_kind: ClientKindName,
        act_as_user: bool,
        git: GitHost,
    ) -> Self {
        Self {
            interactive,
            client_kind,
            act_as_user,
            link: None,
            login: None,
            github_user: None,
            role: None,
            trust: None,
            grants: None,
            config_owner: false,
            admin_window: AdminWindowState::default(),
            admin_window_length: DEFAULT_ADMIN_WINDOW,
            now: UNIX_EPOCH,
            git,
            endpoint: action_endpoints::endpoint,
            confirm: never_confirm(),
        }
    }
}

/// How far [`decide`] gets for an action without the role or the grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    /// The action is decided before the role step.
    Nothing,
    /// The action reaches the role step.
    Role,
    /// The action reaches the App step, after the role and the trust.
    Grants,
}

/// Which of the role and the grants `action` needs under `facts`, judged without either: the
/// loader reads each only when some action reaches its step.
pub fn needs(facts: &Facts, action: ActionKind) -> Needs {
    if !facts.interactive || !facts.act_as_user || facts.link != Some(LinkState::Active) {
        return Needs::Nothing;
    }
    match (facts.endpoint)(action) {
        Some(row) if row.offered_to_person => Needs::Grants,
        _ => Needs::Role,
    }
}

/// The availability of `action` on `target` under `facts`, in the order of the module's docs;
/// `None` when it needs the role or the grants and `facts` lacks them, or for an action without
/// an endpoint row.
pub fn decide(facts: &Facts, action: ActionKind, target: &Target) -> Option<ActionAvailability> {
    let open = |reason: AvailabilityReason| {
        Some(ActionAvailability {
            action: action as i32,
            state: AvailabilityState::OpenOnGithub as i32,
            url: urls::fallback_url(&facts.git, action, target),
            reason: reason as i32,
        })
    };
    let row = (facts.endpoint)(action)?;
    if !facts.interactive {
        return Some(ActionAvailability {
            action: action as i32,
            state: AvailabilityState::Hidden as i32,
            url: String::new(),
            reason: AvailabilityReason::NonInteractiveSession as i32,
        });
    }
    if !facts.act_as_user {
        return open(AvailabilityReason::ActingDisabled);
    }
    match facts.link {
        None => return open(AvailabilityReason::NoLink),
        Some(LinkState::Active) => {}
        Some(_) => return open(AvailabilityReason::LinkBroken),
    }
    let role = facts.role?;
    if !role.at_least(row.role) {
        return open(AvailabilityReason::InsufficientRole);
    }
    if !row.offered_to_person {
        return open(AvailabilityReason::NotTrusted);
    }
    match trusted(facts, action, target, role)? {
        Counted::Yes => {}
        Counted::No => return open(AvailabilityReason::NotTrusted),
        Counted::RoleTooLow => return open(AvailabilityReason::InsufficientRole),
    }
    let grants = facts.grants.as_ref()?;
    if (row.permissions)().outside(grants).is_some() {
        return open(AvailabilityReason::AppPermissionMissing);
    }
    if !row.user_token {
        return open(AvailabilityReason::EndpointRefusesUserToken);
    }
    let state = if (facts.confirm)(facts, action) {
        AvailabilityState::Confirm
    } else {
        AvailabilityState::Act
    };
    Some(ActionAvailability {
        action: action as i32,
        state: state as i32,
        url: String::new(),
        reason: AvailabilityReason::Unspecified as i32,
    })
}

/// The availability of each of `actions` on `target` under `facts`; `None` when any of them
/// cannot be decided, so a list is never partly guessed.
pub fn decide_all(
    facts: &Facts,
    actions: &[ActionKind],
    target: &Target,
) -> Option<Vec<ActionAvailability>> {
    actions
        .iter()
        .map(|action| decide(facts, *action, target))
        .collect()
}

/// Whether the trust table counts a person for an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Counted {
    /// The person counts, or the action has no trust row.
    Yes,
    /// The row does not count the person: not the issue's owner, a bot, or a row that trusts
    /// no person.
    No,
    /// The person is the one the row counts, but their role cannot write to the repository.
    RoleTooLow,
}

/// Whether the trust table counts the person for `action` on `target`, with `role`: for the
/// three approvals, the project's row, an `issue_owner` row through [`issue_approver`] with the
/// item's owner, and an item whose owner was not read counting no one; [`Counted::RoleTooLow`]
/// when the owner's role alone refuses them; [`Counted::Yes`] for every action without a trust
/// row. `None` for an approval when the project's settings have not loaded.
fn trusted(facts: &Facts, action: ActionKind, target: &Target, role: RepoRole) -> Option<Counted> {
    let decision = match action {
        ActionKind::ApproveDesign => Action::ApproveDesign,
        ActionKind::ApprovePlan => Action::ApprovePlan,
        ActionKind::ApproveDecomposition => Action::ApproveDecomposition,
        _ => return Some(Counted::Yes),
    };
    let trust = facts.trust.as_ref()?;
    let Some(login) = &facts.login else {
        return Some(Counted::No);
    };
    Some(match trust.get(decision).people {
        People::IssueOwner => match target {
            Target::Item {
                owner: Some(owner), ..
            } => match issue_approver(login, false, owner, role) {
                Ok(_) => Counted::Yes,
                Err(NotApprover::NoWriteAccess(_)) => Counted::RoleTooLow,
                Err(NotApprover::Bot | NotApprover::NotOwner) => Counted::No,
            },
            _ => Counted::No,
        },
        People::Codeowners | People::None => Counted::No,
    })
}
