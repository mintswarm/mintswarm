//! The admin check (design #634 §10.1 and §14): whether a session may perform a plane
//! administration action on a repository, answered as allowed, `confirm`, refused with a reason
//! or unavailable, after recomputing the accepted states it rests on.
//!
//! - **Roles.** Installation administrators are the config owners of the config repository,
//!   `installation.config_repository`: the individual logins with write access that its
//!   project's CODEOWNERS rule for `.mintswarm/config.yaml` names at the default row's accepted
//!   commit ([`config_owners`]). They hold all five plane administration actions on any served
//!   repository. Repository administrators are the config owners of the project that serves the
//!   action's repository, when that project is not the config repository's. They hold
//!   `accept_owners`, `runner_registration_token` and `plane_settings` on that project's
//!   repositories only, and never `login_token` or `revoke_any_session`. Bootstrap operators,
//!   the `bootstrap_operators` entries, hold `runner_registration_token`, `login_token`,
//!   `revoke_any_session` and `plane_settings` on any served repository, and `accept_owners` on
//!   the config repository's project, only while the bootstrap fallback is in force
//!   ([`bootstrap_fallback`]), and nothing under [`Via::GitHub`].
//! - **Installation-wide actions.** `login_token` and `revoke_any_session` are about no one
//!   repository, and callers pass the config repository for them; their answer does not depend on
//!   the served repository passed, since the check recomputes and reads only the config
//!   repository's project for them, and needs the passed repository only to be served. A plane with no config repository serves no repository, so it
//!   refuses every action as [`AdminRefusal::NotServed`].
//! - **Matching the session.** A config owner is matched by the identity's GitHub link login,
//!   ignoring ASCII case, and only through an `active` link: no link, or a `refresh_failed` or
//!   `revoked` one, gives no administrator role under either [`Via`]. Under [`Via::GitHub`] such
//!   a link is refused as [`AdminRefusal::LinkBroken`]; under [`Via::PlaneRecord`] the caller is
//!   refused as [`AdminRefusal::NotAdministrator`] unless it matches a bootstrap operator. A bootstrap operator is matched by
//!   the session's own provider: it must be of the entry's kind, and its login binding of the
//!   entry's subject (the decimal user id for `github:`, the token name for `token:`,
//!   `<iss>#<sub>` for `oidc:`) must be bound to the session's identity. A GitHub link alone never
//!   matches an entry.
//! - **Order.** [`AdminCheck::check`] resolves the action repository's project and the config
//!   repository's project from the config, with no read. When the action is not a plane
//!   administration action or no project serves the repository, it calls [`decide`] with empty
//!   owners and no link, which refuses, and reads nothing. Otherwise it recomputes the accepted
//!   states of both projects, reads the caller's link and bootstrap bindings in one read-only
//!   transaction, reads the config owners of both projects, and calls [`decide`]; for an
//!   installation-wide action it recomputes and reads only the config repository's project. [`decide`]
//!   tests, in this order: the action class ([`AdminRefusal::NotPlaneAdministration`]), the
//!   action repository ([`AdminRefusal::NotServed`]), under [`Via::GitHub`] the session's
//!   interactivity, then the plane's `act_as_user` setting and then its link's state
//!   ([`AdminRefusal::NotInteractive`], [`AdminRefusal::ActingDisabled`],
//!   [`AdminRefusal::NoLink`], [`AdminRefusal::LinkBroken`]), as availability orders them, the roles
//!   ([`AdminRefusal::NotAdministrator`]), and last the admin window, which gives
//!   [`AdminAnswer::Confirm`] when [`Session::admin_window_open`] is false for the action's
//!   [`purpose`] and [`scope`].
//! - **Availability.** [`AdminAnswer::availability`] gives `act` for allowed, `confirm` for
//!   confirm, and `hidden` for a refusal, with `non_interactive_session`, `acting_disabled`,
//!   `no_link`, `link_broken`, or `insufficient_role` for every other refusal. An unavailable answer has no
//!   availability, so the caller serves none rather than a guess.
//! - **Unavailable.** An unavailable read in the recompute or in the config owners, and a
//!   recompute that kept being contended, answer [`AdminAnswer::Unavailable`]; a failed read is
//!   never an empty owner list, so it never puts the bootstrap fallback in force. A store error
//!   is returned as [`AuthStoreError`]. A project with no ownership reads, as without the keeper,
//!   gets reads that fail every read as unavailable: with no default row nothing is read, and with
//!   one the check answers unavailable rather than use a possibly stale state. The check writes
//!   nothing itself; only the recompute writes, and only when it succeeds.
//! - **The role answer.** [`AdminCheck::check_with_role`] gives the answer with whether the
//!   caller is an installation administrator, from the facts the check already read: its
//!   `active` link's login is one of the config owners of the config repository's project. It is
//!   false for an answer decided before any read. `GetAcceptedState` uses it to warn only
//!   installation administrators of a branch that does not require Code Owners review.
//! - **Callers.** A caller runs the check right before its write, since an owner removed after
//!   the check answers is not caught later, and then performs its window step,
//!   [`admin_window::perform`](crate::admin_window::perform), with [`purpose`] and [`scope`] of the action, in the transaction
//!   of its write.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_config::{BootstrapOperator, PlaneConfig, ProviderKind};
use mintswarm_domain::auth::{AcceptancePolicy, AcceptedBranch, MergedChange, Session};
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{IdentityId, ProjectId, ProviderId, RevId};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CommitRange, RangeCommit};
use mintswarm_proto::auth::v1::{
    ActionAvailability, ActionKind, AvailabilityReason, AvailabilityState, LinkState,
};

use crate::accepted_states::{
    CommitFacts, DefaultNames, OwnershipRead, OwnershipReads, Placement, PlacementReads,
    RecomputeError, StoredAcceptedStates, Unavailable, config_owners, recompute,
};
use crate::admin_window::{is_plane_administration, purpose, scope};
use crate::auth_store::{AuthStoreError, bindings, links};
use crate::availability::ownership::AcceptedStateSource;
use crate::ext::PgTx;

/// How the action is performed: as a plane record, or as a write on GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// A write of the plane's own records, such as a runner registration token.
    PlaneRecord,
    /// A write on GitHub as the person: it needs an interactive session and an active GitHub
    /// link, and bootstrap operators hold nothing under it.
    GitHub,
}

/// Why the admin check refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminRefusal {
    /// The action is not a plane administration action.
    NotPlaneAdministration,
    /// No project serves the action's repository.
    NotServed,
    /// The caller holds no role that holds the action on the repository.
    NotAdministrator,
    /// Under [`Via::GitHub`], the session is not interactive.
    NotInteractive,
    /// Under [`Via::GitHub`], the plane's `act_as_user` setting is off, so it makes no write on
    /// GitHub as a person.
    ActingDisabled,
    /// Under [`Via::GitHub`], the identity has no GitHub link.
    NoLink,
    /// Under [`Via::GitHub`], the identity's link is `refresh_failed` or `revoked`.
    LinkBroken,
}

impl AdminRefusal {
    /// The availability reason the refusal is served with.
    #[must_use]
    pub fn reason(self) -> AvailabilityReason {
        match self {
            Self::NotInteractive => AvailabilityReason::NonInteractiveSession,
            Self::ActingDisabled => AvailabilityReason::ActingDisabled,
            Self::NoLink => AvailabilityReason::NoLink,
            Self::LinkBroken => AvailabilityReason::LinkBroken,
            Self::NotAdministrator | Self::NotServed | Self::NotPlaneAdministration => {
                AvailabilityReason::InsufficientRole
            }
        }
    }
}

/// What the admin check answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminAnswer {
    /// The caller may perform the action; its write then performs the window step.
    Allowed,
    /// The caller holds the action, but its admin window does not: it confirms first.
    Confirm,
    /// The caller may not perform the action.
    Refused(AdminRefusal),
    /// A read the answer rests on is unavailable; nothing was written.
    Unavailable(Unavailable),
}

impl AdminAnswer {
    /// The `ActionAvailability` of `action` under this answer: `act`, `confirm`, or `hidden`
    /// with the refusal's reason; `None` for an unavailable answer.
    #[must_use]
    pub fn availability(&self, action: ActionKind) -> Option<ActionAvailability> {
        let (state, reason) = match self {
            Self::Allowed => (AvailabilityState::Act, AvailabilityReason::Unspecified),
            Self::Confirm => (AvailabilityState::Confirm, AvailabilityReason::Unspecified),
            Self::Refused(refusal) => (AvailabilityState::Hidden, refusal.reason()),
            Self::Unavailable(_) => return None,
        };
        Some(ActionAvailability {
            action: action as i32,
            state: state as i32,
            url: String::new(),
            reason: reason as i32,
        })
    }
}

/// What [`AdminCheck::check_with_role`] answered: the check's answer and the caller's role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    /// The admin check's answer.
    pub answer: AdminAnswer,
    /// Whether the caller is an installation administrator: its `active` link's login is a
    /// config owner of the config repository's project. False when the answer was decided before
    /// any read, or a read was unavailable.
    pub installation_administrator: bool,
}

/// The caller's GitHub link, as the check needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerLink {
    /// The current GitHub login.
    pub login: Login,
    /// The link's state.
    pub state: LinkState,
}

/// What [`decide`] decides on, for one session, action and repository.
#[derive(Clone, Debug)]
pub struct AdminFacts<'a> {
    /// The calling session, which gives its interactivity and its admin window.
    pub session: &'a Session,
    /// How long an admin window stays open: `installation.admin_window`.
    pub window_length: Duration,
    /// The time the check answers at.
    pub now: SystemTime,
    /// The plane's `act_as_user` setting: whether it writes on GitHub as a linked person.
    pub act_as_user: bool,
    /// The project that serves the action's repository; `None` when none does.
    pub action_project: Option<ProjectId>,
    /// The config repository's project; `None` when there is no config repository.
    pub config_project: Option<ProjectId>,
    /// The config owners of the config repository's project.
    pub config_owners: Vec<Login>,
    /// The config owners of the action repository's project.
    pub project_owners: Vec<Login>,
    /// The caller's GitHub link; `None` without one.
    pub link: Option<CallerLink>,
    /// Whether the session matches a bootstrap operator entry.
    pub bootstrap_operator: bool,
}

impl AdminFacts<'_> {
    /// Whether the bootstrap fallback is in force: there is no config repository, or its
    /// project's config owners are empty.
    #[must_use]
    pub fn bootstrap_fallback(&self) -> bool {
        self.config_project.is_none() || self.config_owners.is_empty()
    }

    /// Whether the caller's link is `active` and its login is one of `owners`, ignoring ASCII
    /// case: a `refresh_failed` or `revoked` link matches no owner.
    fn owner_of(&self, owners: &[Login]) -> bool {
        self.link.as_ref().is_some_and(|link| {
            link.state == LinkState::Active
                && owners
                    .iter()
                    .any(|owner| owner.0.eq_ignore_ascii_case(&link.login.0))
        })
    }
}

/// Whether `action` is installation-wide: about no one repository.
fn installation_wide(action: ActionKind) -> bool {
    matches!(
        action,
        ActionKind::LoginToken | ActionKind::RevokeAnySession
    )
}

/// Whether the caller's role under `facts` holds `action` under `via`.
fn holds(facts: &AdminFacts<'_>, action: ActionKind, via: Via) -> bool {
    let installation = facts.config_project.is_some() && facts.owner_of(&facts.config_owners);
    if installation {
        return true;
    }
    let in_config_project =
        facts.action_project.is_some() && facts.action_project == facts.config_project;
    let repository =
        !in_config_project && !installation_wide(action) && facts.owner_of(&facts.project_owners);
    if repository {
        return true;
    }
    via == Via::PlaneRecord
        && facts.bootstrap_operator
        && facts.bootstrap_fallback()
        && (action != ActionKind::AcceptOwners || in_config_project)
}

/// The admin check's answer for `action` under `via`, from `facts`, in the order of the module's
/// docs.
#[must_use]
pub fn decide(facts: &AdminFacts<'_>, action: ActionKind, via: Via) -> AdminAnswer {
    if !is_plane_administration(action) {
        return AdminAnswer::Refused(AdminRefusal::NotPlaneAdministration);
    }
    if facts.action_project.is_none() {
        return AdminAnswer::Refused(AdminRefusal::NotServed);
    }
    if via == Via::GitHub {
        if !facts.session.interactive {
            return AdminAnswer::Refused(AdminRefusal::NotInteractive);
        }
        if !facts.act_as_user {
            return AdminAnswer::Refused(AdminRefusal::ActingDisabled);
        }
        match &facts.link {
            None => return AdminAnswer::Refused(AdminRefusal::NoLink),
            Some(link) if link.state != LinkState::Active => {
                return AdminAnswer::Refused(AdminRefusal::LinkBroken);
            }
            Some(_) => {}
        }
    }
    if !holds(facts, action, via) {
        return AdminAnswer::Refused(AdminRefusal::NotAdministrator);
    }
    if facts.session.admin_window_open(
        facts.now,
        facts.window_length,
        &purpose(action),
        scope(action),
    ) {
        AdminAnswer::Allowed
    } else {
        AdminAnswer::Confirm
    }
}

/// Whether the bootstrap fallback is in force for `home`, the config repository's placement:
/// no config owner with write access resolves for `.mintswarm/config.yaml` at its default row's
/// accepted commit, read from `source` and through `reads`, the default repository's reads.
/// With no config repository, `None`, it is in force and nothing is read.
///
/// # Errors
///
/// [`Unavailable`] when a read fails: a failed read never puts the fallback in force.
pub async fn bootstrap_fallback(
    source: &dyn AcceptedStateSource,
    reads: &dyn OwnershipReads,
    home: Option<&Placement>,
) -> Result<bool, Unavailable> {
    let Some(home) = home else {
        return Ok(true);
    };
    let owners = config_owners(source, reads, home, AcceptedBranch::Default).await?;
    Ok(owners.is_empty())
}

/// What [`AdminCheck::bootstrap_fallback`] answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FallbackState {
    /// No config owner resolves: bootstrap operators hold their actions.
    InForce,
    /// A config owner resolves: bootstrap operators hold nothing.
    Over,
    /// A read the answer rests on is unavailable.
    Unavailable(Unavailable),
}

/// The provider kinds a bootstrap operator entry may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OperatorKind {
    GitHub,
    Token,
    Oidc,
}

impl OperatorKind {
    fn of_provider(kind: &ProviderKind) -> Self {
        match kind {
            ProviderKind::GitHub(_) => Self::GitHub,
            ProviderKind::Token => Self::Token,
            ProviderKind::Oidc(_) => Self::Oidc,
        }
    }

    /// The entry's kind and the login binding subject it names.
    fn of_entry(entry: &BootstrapOperator) -> (Self, String) {
        match entry {
            BootstrapOperator::GitHub(user) => (Self::GitHub, user.0.to_string()),
            BootstrapOperator::Token(name) => (Self::Token, name.clone()),
            BootstrapOperator::Oidc { issuer, subject } => {
                (Self::Oidc, format!("{issuer}#{subject}"))
            }
        }
    }
}

/// The ownership reads of a project that has none: every read fails as unavailable.
#[derive(Debug)]
struct NoReads;

impl NoReads {
    fn fail<'a, T: Send + 'a>() -> OwnershipRead<'a, T> {
        Box::pin(async {
            Err(Unavailable {
                read: "ownership_reads",
                error: "the project has no ownership reads".to_owned(),
            })
        })
    }
}

impl OwnershipReads for NoReads {
    fn default_name(&self) -> OwnershipRead<'_, BranchName> {
        Self::fail()
    }

    fn branch_head<'a>(&'a self, _: &'a BranchName) -> OwnershipRead<'a, Option<RevId>> {
        Self::fail()
    }

    fn commit<'a>(&'a self, _: &'a RevId) -> OwnershipRead<'a, CommitFacts> {
        Self::fail()
    }

    fn compare<'a>(&'a self, _: &'a RevId, _: &'a RevId) -> OwnershipRead<'a, Option<CommitRange>> {
        Self::fail()
    }

    fn range_commits<'a>(
        &'a self,
        _: &'a RevId,
        _: &'a RevId,
    ) -> OwnershipRead<'a, Vec<RangeCommit>> {
        Self::fail()
    }

    fn merged_change<'a>(&'a self, _: &'a RevId) -> OwnershipRead<'a, Option<MergedChange>> {
        Self::fail()
    }

    fn codeowners_at<'a>(&'a self, _: &'a RevId) -> OwnershipRead<'a, Option<CodeOwnersFile>> {
        Self::fail()
    }

    fn role<'a>(&'a self, _: &'a Login) -> OwnershipRead<'a, RepoRole> {
        Self::fail()
    }
}

/// The store-backed admin check: the config's projects and their placements, the config
/// repository's project, the ownership policy, the login providers' kinds, the bootstrap
/// operators and the window length, over a pool and each project's ownership reads.
#[derive(Clone)]
pub struct AdminCheck {
    pool: Pool,
    /// Each project with its repositories, in the file's order.
    projects: Vec<(ProjectId, Vec<String>)>,
    placements: BTreeMap<ProjectId, Placement>,
    config_project: Option<ProjectId>,
    policy: Option<AcceptancePolicy>,
    provider_kinds: BTreeMap<ProviderId, OperatorKind>,
    operators: Vec<(OperatorKind, String)>,
    window_length: Duration,
    act_as_user: bool,
    names: DefaultNames,
    reads: BTreeMap<ProjectId, PlacementReads>,
    source: StoredAcceptedStates,
}

impl std::fmt::Debug for AdminCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminCheck")
            .field("config_project", &self.config_project)
            .field("projects", &self.placements.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl AdminCheck {
    /// The check over `pool`, from `config`, with the default branch names `names` and each
    /// project's ownership `reads`; a project without reads gets reads that always fail as
    /// unavailable.
    pub fn new(
        pool: Pool,
        config: &PlaneConfig,
        names: DefaultNames,
        reads: BTreeMap<ProjectId, PlacementReads>,
    ) -> Self {
        let projects: Vec<(ProjectId, Vec<String>)> = config
            .projects
            .iter()
            .map(|project| {
                let repositories = project
                    .repositories()
                    .iter()
                    .map(|repository| repository.repository.clone())
                    .collect();
                (project.id().clone(), repositories)
            })
            .collect();
        let placements: BTreeMap<ProjectId, Placement> = config
            .projects
            .iter()
            .filter_map(Placement::of)
            .map(|placement| (placement.project.clone(), placement))
            .collect();
        let config_project = config
            .installation
            .config_repository
            .as_deref()
            .and_then(|repository| project_of(&projects, repository));
        let no_reads: Arc<dyn OwnershipReads> = Arc::new(NoReads);
        let filled = placements
            .keys()
            .map(|project| {
                let found = reads
                    .get(project)
                    .cloned()
                    .unwrap_or_else(|| PlacementReads {
                        default: Arc::clone(&no_reads),
                        settings: Arc::clone(&no_reads),
                    });
                (project.clone(), found)
            })
            .collect();
        let source = StoredAcceptedStates::new(
            pool.clone(),
            Arc::new(placements.clone()),
            names.clone(),
            reads,
        );
        Self {
            pool,
            projects,
            placements,
            config_project,
            policy: config
                .installation
                .ownership
                .as_ref()
                .map(|ownership| ownership.policy),
            provider_kinds: config
                .providers
                .iter()
                .map(|(id, provider)| (id.clone(), OperatorKind::of_provider(&provider.kind)))
                .collect(),
            operators: config
                .bootstrap_operators
                .iter()
                .map(OperatorKind::of_entry)
                .collect(),
            window_length: config.installation.admin_window,
            act_as_user: config.act_as_user,
            names,
            reads: filled,
            source,
        }
    }

    /// The admin check's answer for `session` performing `action` on `repository`, `owner/name`,
    /// under `via`, at `now`, in the order of the module's docs.
    ///
    /// # Errors
    ///
    /// An [`AuthStoreError`] of the recompute's store, or of the link and binding reads.
    pub async fn check(
        &self,
        session: &Session,
        action: ActionKind,
        repository: &str,
        via: Via,
        now: SystemTime,
    ) -> Result<AdminAnswer, AuthStoreError> {
        Ok(self
            .check_with_role(session, action, repository, via, now)
            .await?
            .answer)
    }

    /// The answer of [`Self::check`], with whether the caller is an installation administrator,
    /// from the facts the check read.
    ///
    /// # Errors
    ///
    /// An [`AuthStoreError`] of the recompute's store, or of the link and binding reads.
    pub async fn check_with_role(
        &self,
        session: &Session,
        action: ActionKind,
        repository: &str,
        via: Via,
        now: SystemTime,
    ) -> Result<Checked, AuthStoreError> {
        let early = |answer| Checked {
            answer,
            installation_administrator: false,
        };
        let action_project = project_of(&self.projects, repository);
        let mut facts = AdminFacts {
            session,
            window_length: self.window_length,
            now,
            act_as_user: self.act_as_user,
            action_project,
            config_project: self.config_project.clone(),
            config_owners: Vec::new(),
            project_owners: Vec::new(),
            link: None,
            bootstrap_operator: false,
        };
        let Some(action_project) = facts.action_project.clone() else {
            return Ok(early(decide(&facts, action, via)));
        };
        if !is_plane_administration(action) {
            return Ok(early(decide(&facts, action, via)));
        }
        // An installation-wide action rests on the config repository's project alone, so its
        // answer does not depend on the served repository passed.
        let wide = installation_wide(action);
        let mut concerned = Vec::new();
        concerned.extend(self.config_project.clone());
        if !wide && !concerned.contains(&action_project) {
            concerned.push(action_project.clone());
        }
        for project in &concerned {
            if let Err(unavailable) = self.recompute(project).await? {
                return Ok(early(AdminAnswer::Unavailable(unavailable)));
            }
        }
        let (link, bootstrap_operator) = self.caller(session).await?;
        facts.link = link;
        facts.bootstrap_operator = bootstrap_operator;
        if let Some(config_project) = &self.config_project {
            match self.owners(config_project).await {
                Ok(owners) => facts.config_owners = owners,
                Err(unavailable) => return Ok(early(AdminAnswer::Unavailable(unavailable))),
            }
        }
        facts.project_owners = if wide {
            Vec::new()
        } else if Some(&action_project) == self.config_project.as_ref() {
            facts.config_owners.clone()
        } else {
            match self.owners(&action_project).await {
                Ok(owners) => owners,
                Err(unavailable) => return Ok(early(AdminAnswer::Unavailable(unavailable))),
            }
        };
        Ok(Checked {
            answer: decide(&facts, action, via),
            installation_administrator: facts.config_project.is_some()
                && facts.owner_of(&facts.config_owners),
        })
    }

    /// The project that serves `repository`, `owner/name`, ignoring ASCII case: the first in
    /// the file's order.
    #[must_use]
    pub fn project_of(&self, repository: &str) -> Option<ProjectId> {
        project_of(&self.projects, repository)
    }

    /// `project`'s placement.
    #[must_use]
    pub fn placement(&self, project: &ProjectId) -> Option<&Placement> {
        self.placements.get(project)
    }

    /// `project`'s ownership reads: its own, or reads that fail every read as unavailable.
    #[must_use]
    pub fn reads(&self, project: &ProjectId) -> Option<&PlacementReads> {
        self.reads.get(project)
    }

    /// The ownership policy of `installation.ownership`, when it is set.
    #[must_use]
    pub fn policy(&self) -> Option<AcceptancePolicy> {
        self.policy
    }

    /// How long an admin window stays open: `installation.admin_window`.
    #[must_use]
    pub fn window_length(&self) -> Duration {
        self.window_length
    }

    /// Whether the bootstrap fallback is in force, after recomputing the config repository's
    /// project; [`FallbackState::InForce`] with nothing read when there is no config repository.
    ///
    /// # Errors
    ///
    /// An [`AuthStoreError`] of the recompute's store.
    pub async fn bootstrap_fallback(&self) -> Result<FallbackState, AuthStoreError> {
        let Some(project) = &self.config_project else {
            return Ok(FallbackState::InForce);
        };
        if let Err(unavailable) = self.recompute(project).await? {
            return Ok(FallbackState::Unavailable(unavailable));
        }
        let (Some(placement), Some(reads)) =
            (self.placements.get(project), self.reads.get(project))
        else {
            return Ok(FallbackState::Unavailable(no_placement(project)));
        };
        Ok(
            match bootstrap_fallback(&self.source, &*reads.default, Some(placement)).await {
                Ok(true) => FallbackState::InForce,
                Ok(false) => FallbackState::Over,
                Err(unavailable) => FallbackState::Unavailable(unavailable),
            },
        )
    }

    /// Recomputes `project`'s accepted states: `Ok(Err(_))` for an unavailable read or a
    /// contended recompute.
    async fn recompute(
        &self,
        project: &ProjectId,
    ) -> Result<Result<(), Unavailable>, AuthStoreError> {
        let (Some(placement), Some(reads)) =
            (self.placements.get(project), self.reads.get(project))
        else {
            return Ok(Err(no_placement(project)));
        };
        match recompute(&self.pool, reads, placement, self.policy, &self.names).await {
            Ok(_) => Ok(Ok(())),
            Err(RecomputeError::Unavailable(unavailable)) => Ok(Err(unavailable)),
            Err(RecomputeError::Contended) => Ok(Err(Unavailable {
                read: "recompute",
                error: "the accepted states kept changing while they were recomputed".to_owned(),
            })),
            Err(RecomputeError::Store(error)) => Err(error),
        }
    }

    /// The config owners of `project`'s default row.
    async fn owners(&self, project: &ProjectId) -> Result<Vec<Login>, Unavailable> {
        let (Some(placement), Some(reads)) =
            (self.placements.get(project), self.reads.get(project))
        else {
            return Err(no_placement(project));
        };
        config_owners(
            &self.source,
            &*reads.default,
            placement,
            AcceptedBranch::Default,
        )
        .await
    }

    /// The caller's GitHub link and whether the session matches a bootstrap operator entry,
    /// read in one read-only transaction.
    async fn caller(
        &self,
        session: &Session,
    ) -> Result<(Option<CallerLink>, bool), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        let link = links::find(&tx, &session.identity)
            .await?
            .map(|link| CallerLink {
                login: Login(link.login),
                state: LinkState::from_str_name(&link.state.0).unwrap_or(LinkState::Unspecified),
            });
        let mut operator = false;
        if let Some(kind) = self.provider_kinds.get(&session.provider) {
            for (entry_kind, subject) in &self.operators {
                if entry_kind != kind {
                    continue;
                }
                if bound(&tx, &session.provider, subject, &session.identity).await? {
                    operator = true;
                    break;
                }
            }
        }
        tx.commit().await.map_err(AuthStoreError::Tx)?;
        Ok((link, operator))
    }
}

/// The unavailable answer for `project` with no placement or no reads, which fails closed: it
/// never reads as an empty owner list, so it never puts the bootstrap fallback in force.
fn no_placement(project: &ProjectId) -> Unavailable {
    Unavailable {
        read: "placement",
        error: format!("project {} has no placement or ownership reads", project.0),
    }
}

/// Whether `provider`'s login binding of `subject` is bound to `identity`.
async fn bound(
    tx: &PgTx,
    provider: &ProviderId,
    subject: &str,
    identity: &IdentityId,
) -> Result<bool, AuthStoreError> {
    Ok(bindings::find(tx, provider, subject)
        .await?
        .is_some_and(|binding| binding.identity == *identity))
}

/// The first project, in the file's order, whose repositories include `repository`, ignoring
/// ASCII case.
fn project_of(projects: &[(ProjectId, Vec<String>)], repository: &str) -> Option<ProjectId> {
    projects
        .iter()
        .find(|(_, repositories)| {
            repositories
                .iter()
                .any(|served| served.eq_ignore_ascii_case(repository))
        })
        .map(|(project, _)| project.clone())
}
