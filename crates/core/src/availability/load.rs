//! Loading the [`Facts`] of one caller on one repository, once per request, for the Control
//! API's item and pull reads.
//!
//! [`Availability::caller`] runs the session check when the request carries `authorization`,
//! and [`Availability::facts`] then takes the calling session's admin window, the plane's window
//! length and the session check's time of the read, and reads, in order: the caller's GitHub
//! link; its role on the
//! repository, only when some action reaches the role step; and the envoy's grants with the
//! person's user token, only when some action the role allows is offered to a person. The trust
//! rows are the project's admission settings, which the caller passes in. CODEOWNERS ownership
//! is read only at the commit the accepted-state source gives.
//!
//! A user token refused with `FAILED_PRECONDITION`, as after a refused refresh, reloads the link,
//! which then reads as broken. Any input that cannot be read leaves the facts out (`None`), so
//! the read is served with its availability empty, which the contract reads as not evaluated.
//! Each such failure is logged without a token.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::Pool;
use mintswarm_config::ActionTable;
use mintswarm_domain::auth::GitHubLink;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{Permissions, Token};
use mintswarm_proto::auth::v1::{ActionKind, LinkState};
use tonic::metadata::MetadataMap;
use tonic::{Code, Status};

use super::grants::AppGrants;
use super::ownership::{self, AcceptedStateSource, CodeOwnersAt};
use super::{ConfirmHook, Facts, Needs, needs};
use crate::auth_service::repo_roles::RepoRoleCache;
use crate::auth_service::{AuthServiceImpl, Caller, SessionCheck};
use crate::auth_store::links;
use crate::ext::PgTx;

/// A user-token read's future.
pub type TokenRead<'a> = Pin<Box<dyn Future<Output = Result<Token, Status>> + Send + 'a>>;

/// Gives a caller's user token, refreshed on demand.
pub trait UserTokenSource: Send + Sync {
    /// The user token of `caller`'s GitHub link.
    fn user_token<'a>(&'a self, caller: &'a Caller) -> TokenRead<'a>;
}

impl UserTokenSource for AuthServiceImpl {
    fn user_token<'a>(&'a self, caller: &'a Caller) -> TokenRead<'a> {
        Box::pin(AuthServiceImpl::user_token(self, caller))
    }
}

/// The inputs [`Availability`] loads the facts from.
pub struct AvailabilityParts {
    /// The plane's database, where the links are.
    pub pool: Pool,
    /// The session check.
    pub check: SessionCheck,
    /// The RepoRole cache, when the plane serves one.
    pub roles: Option<RepoRoleCache>,
    /// The user tokens.
    pub tokens: Arc<dyn UserTokenSource>,
    /// The envoy's grants cache; `None` without `apps.sign-in`.
    pub grants: Option<AppGrants>,
    /// The `act_as_user` switch.
    pub act_as_user: bool,
    /// The accepted-state source.
    pub accepted: Arc<dyn AcceptedStateSource>,
    /// Each project's CODEOWNERS reads.
    pub codeowners: BTreeMap<ProjectId, Arc<dyn CodeOwnersAt>>,
    /// The confirm hook.
    pub confirm: ConfirmHook,
    /// The git host of the fallback URLs.
    pub git: GitHost,
    /// How long an admin window stays open: `installation.admin_window`.
    pub admin_window: Duration,
}

impl AvailabilityParts {
    /// The parts with `auth`'s session check, RepoRole cache, user tokens and admin window length
    /// on `pool`, and the other inputs as given.
    pub fn of(pool: Pool, auth: &AuthServiceImpl, rest: AvailabilityRest) -> Self {
        let AvailabilityRest {
            grants,
            act_as_user,
            accepted,
            codeowners,
            confirm,
            git,
        } = rest;
        Self {
            pool,
            check: auth.session_check().clone(),
            roles: auth.repo_roles().cloned(),
            tokens: Arc::new(auth.clone()),
            grants,
            act_as_user,
            accepted,
            codeowners,
            confirm,
            git,
            admin_window: auth.admin_window(),
        }
    }
}

/// The inputs of [`AvailabilityParts::of`] that do not come from the `AuthService`.
pub struct AvailabilityRest {
    /// The envoy's grants cache; `None` without `apps.sign-in`.
    pub grants: Option<AppGrants>,
    /// The `act_as_user` switch.
    pub act_as_user: bool,
    /// The accepted-state source.
    pub accepted: Arc<dyn AcceptedStateSource>,
    /// Each project's CODEOWNERS reads.
    pub codeowners: BTreeMap<ProjectId, Arc<dyn CodeOwnersAt>>,
    /// The confirm hook.
    pub confirm: ConfirmHook,
    /// The git host of the fallback URLs.
    pub git: GitHost,
}

/// What the availability of a caller is loaded from.
pub struct Availability {
    parts: AvailabilityParts,
}

impl fmt::Debug for Availability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts = &self.parts;
        f.debug_struct("Availability")
            .field("roles", &parts.roles)
            .field("grants", &parts.grants)
            .field("act_as_user", &parts.act_as_user)
            .field("codeowners", &parts.codeowners.keys().collect::<Vec<_>>())
            .field("git", &parts.git)
            .finish_non_exhaustive()
    }
}

/// What the grants read gave.
enum Granted {
    /// The grants, empty when no envoy installation covers the repository.
    Permissions(Permissions),
    /// The user token was refused as a precondition: the link may have broken.
    Precondition,
}

impl Availability {
    /// The loader over `parts`.
    pub fn new(parts: AvailabilityParts) -> Self {
        Self { parts }
    }

    /// The `act_as_user` switch.
    pub fn act_as_user(&self) -> bool {
        self.parts.act_as_user
    }

    /// The caller of a request with `metadata`, when it carries `authorization` and the session
    /// check admits it; `None` otherwise, a refusal or a failure logged.
    pub async fn caller(&self, metadata: &MetadataMap) -> Option<Caller> {
        metadata.get("authorization")?;
        match self.parts.check.authenticate(metadata).await {
            Ok(caller) => Some(caller),
            Err(status) => {
                tracing::info!(
                    code = ?status.code(),
                    "a read's session check failed, so its availability is left empty"
                );
                None
            }
        }
    }

    /// The facts of `caller` on `repository` of `project` for `actions`, with the project's
    /// `trust` rows, `None` when its settings have not loaded; `None` when an input they need
    /// cannot be read.
    pub async fn facts(
        &self,
        caller: &Caller,
        project: &ProjectId,
        repository: &str,
        actions: &[ActionKind],
        trust: Option<ActionTable>,
    ) -> Option<Facts> {
        let parts = &self.parts;
        let session = &caller.session;
        let mut facts = Facts::new(
            session.interactive,
            session.client_kind.clone(),
            parts.act_as_user,
            parts.git.clone(),
        );
        facts.confirm = Arc::clone(&parts.confirm);
        facts.trust = trust;
        facts.admin_window = session.admin_window();
        facts.admin_window_length = parts.admin_window;
        facts.now = parts.check.now();
        if !session.interactive || !parts.act_as_user {
            return Some(facts);
        }
        let link = self.link(caller).await?;
        set_link(&mut facts, link.as_ref())?;
        let Some(link) = link else {
            return Some(facts);
        };
        if actions
            .iter()
            .all(|action| needs(&facts, *action) == Needs::Nothing)
        {
            return Some(facts);
        }
        let Some(roles) = &parts.roles else {
            tracing::info!("the plane serves no RepoRole cache, so availability is left empty");
            return None;
        };
        let login = Login(link.login.clone());
        let role = match roles.role(&link.github_user, &login, repository).await {
            Ok(role) => role,
            Err(error) => {
                tracing::warn!(repository, error = %error, "an availability role read failed");
                return None;
            }
        };
        facts.role = Some(role);
        let reaches_grants = actions.iter().any(|action| {
            needs(&facts, *action) == Needs::Grants
                && (facts.endpoint)(*action).is_some_and(|row| role.at_least(row.role))
        });
        if reaches_grants {
            match self.grants(caller, repository).await? {
                Granted::Permissions(granted) => facts.grants = Some(granted),
                Granted::Precondition => {
                    let link = self.link(caller).await?;
                    set_link(&mut facts, link.as_ref())?;
                    if facts.link == Some(LinkState::Active) {
                        tracing::info!(
                            "the user token was refused while the link is active, so \
                             availability is left empty"
                        );
                        return None;
                    }
                    return Some(facts);
                }
            }
        }
        if let Some(reader) = parts.codeowners.get(project) {
            match ownership::config_owner(&*parts.accepted, &**reader, project, &login, role).await
            {
                Ok(owner) => facts.config_owner = owner,
                Err(error) => {
                    tracing::warn!(error, "an availability CODEOWNERS read failed");
                    return None;
                }
            }
        }
        Some(facts)
    }

    /// The login of `caller`'s active GitHub link; `None` for a caller without one, with a link
    /// in any other state, or when the link cannot be read.
    pub async fn github_login(&self, caller: &Caller) -> Option<String> {
        let link = self.link(caller).await??;
        (LinkState::from_str_name(&link.state.0) == Some(LinkState::Active)).then_some(link.login)
    }

    /// The caller's link, read in a transaction of its own; `None` inside when it has none, and
    /// `None` outside when the read failed.
    async fn link(&self, caller: &Caller) -> Option<Option<GitHubLink>> {
        let tx = match PgTx::begin(&self.parts.pool).await {
            Ok(tx) => tx,
            Err(error) => {
                tracing::warn!(error = %error, "an availability link read could not begin");
                return None;
            }
        };
        let found = links::find(&tx, &caller.identity.id).await;
        if let Err(error) = tx.rollback().await {
            tracing::warn!(error = %error, "an availability link read did not roll back");
        }
        match found {
            Ok(link) => Some(link),
            Err(error) => {
                tracing::warn!(error = %error, "an availability link read failed");
                None
            }
        }
    }

    /// The envoy's grants on `repository` for `caller`, read with its user token; `None` when
    /// they cannot be read.
    async fn grants(&self, caller: &Caller, repository: &str) -> Option<Granted> {
        let Some(grants) = &self.parts.grants else {
            tracing::info!("the plane has no apps.sign-in, so availability is left empty");
            return None;
        };
        let token = match self.parts.tokens.user_token(caller).await {
            Ok(token) => token,
            Err(status) if status.code() == Code::FailedPrecondition => {
                return Some(Granted::Precondition);
            }
            Err(status) => {
                tracing::warn!(code = ?status.code(), "an availability user token was refused");
                return None;
            }
        };
        match grants.granted(repository, &token).await {
            Ok(granted) => Some(Granted::Permissions(granted.unwrap_or_default())),
            Err(error) => {
                tracing::warn!(repository, error = %error, "an availability grants read failed");
                None
            }
        }
    }
}

/// Sets `facts`' link state, login and GitHub user from `link`; `None` for a stored state that is not a
/// link state, which the store never gives.
fn set_link(facts: &mut Facts, link: Option<&GitHubLink>) -> Option<()> {
    facts.link = match link {
        Some(link) => {
            let Some(state) = LinkState::from_str_name(&link.state.0) else {
                tracing::warn!("a link's stored state is not a link state");
                return None;
            };
            Some(state)
        }
        None => None,
    };
    facts.login = link.map(|link| Login(link.login.clone()));
    facts.github_user = link.map(|link| link.github_user.clone());
    Some(())
}
