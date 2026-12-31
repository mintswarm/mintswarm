//! The fresh sign-in (design #634, §6, §7.3 and §10.2): a new authorisation by the account the
//! calling session stands for, which opens that session's admin window for every purpose and
//! creates no session. It has two cores, so each provider's checks have one code path:
//!
//! - the GitHub core, [`AuthServiceImpl::fresh_granted`], which `PollFreshSignIn` and the HTTP
//!   edge's callback ([`WebSignIn::callback`](super::web::WebSignIn::callback)) share, opens the
//!   window as `github_fresh_sign_in`;
//! - the OIDC core, [`AuthServiceImpl::oidc_granted`], which `PollFreshSignIn`,
//!   `CompleteFreshSignIn` and the edge's oidc callback
//!   ([`WebSignIn::oidc_callback`](super::web::WebSignIn::oidc_callback)) share, opens it as
//!   `oidc_fresh_sign_in`, whose window never holds the endpoint admin rows.
//!
//! The GitHub core:
//!
//! - **Eligibility.** [`AuthServiceImpl::fresh_provider`] refuses a non-interactive session. It
//!   accepts the session's own served github provider whatever the state of any link its
//!   identity holds, and the session's own served oidc provider. A session
//!   of another kind may name only the github provider its link goes through, on a plane that
//!   serves links, and only while that link is `active`: a link that is `refresh_failed` or
//!   `revoked` is `FAILED_PRECONDITION`. Any other provider is refused as invalid.
//! - **The account.** Once GitHub grants, the core checks the session again, for an early answer,
//!   and reads `GET /user`. For a github session the GitHub user id must be the session's own,
//!   compared before any membership read, so no read is made with another account's token. When
//!   the identity holds a link, the id must also be the link's, compared on the locked row.
//! - **Admission.** When an organisation admitted the session, its membership is read again with
//!   the new access token, outside any transaction. A removal spends the flow, takes the link's
//!   row lock, checks a held link's id, ends the sessions that organisation admitted and commits,
//!   storing nothing of the pair and opening no window. A failed read is `UNAVAILABLE`: it
//!   writes nothing and ends no session (R19).
//! - **The transaction.** One transaction spends a device fresh sign-in's pre-session and device
//!   login, takes the link's row lock and then the session's, and acts on the locked rows:
//!   - a link with another GitHub user id refuses, writing nothing;
//!   - for a session of another kind, a link that is not `active` refuses, and so does no link;
//!   - a link with the user id is written by `store_link` on a plane that serves links, which
//!     only updates it, with the new pair, `authorised_at` and `active`, appending
//!     `availability.link_changed`; on a plane that serves none, a github session's row is
//!     compared and left as it is;
//!   - a github session with no link writes only its window.
//!
//!   The session row, once locked, must still be found, unrevoked, valid and interactive; in
//!   both cores this locked-row filter is the only check that catches a session ended after the
//!   core's first check. The window is
//!   opened at the same time as the link write, and the session is read back in the same
//!   transaction. A fresh sign-in never reaches `store_link`'s insert, so it never creates a
//!   link, and uses no link-conflict retry.
//! - **Lock order.** The link's row, then the session's: the refresh takes the link, then the
//!   sessions, and the admin step under the session lock (`admin_window::perform`) takes the
//!   session row alone, so no path takes the session row before the link row.
//!
//! The OIDC core takes the checked ID token's claims, the creation time of the flow's
//! pre-session and, for a device fresh sign-in, the hashes to spend:
//!
//! - **The checks.** In this order: the session is still live and of the provider; the
//!   provider's claim rule admits the claims (`ClaimRuleRefused` otherwise); the token's
//!   `<iss>#<sub>` is bound, for the session's provider, to the session's identity
//!   (`DifferentSubject` otherwise); and `auth_time`, in whole seconds, is no earlier than the
//!   pre-session's creation truncated to its second, and no more than the ID token's leeway
//!   ([`LEEWAY`]) after the plane's time (`NotReauthenticated` otherwise, and for a missing
//!   one). Each refusal is `PERMISSION_DENIED`, ends no session and opens no window.
//! - **The transaction.** It spends a device fresh sign-in's pre-session and device login, locks
//!   the session row, which must still be live, opens the window as `oidc_fresh_sign_in` at
//!   `auth_time` for every purpose, and reads the session back.
//! - **Lock order.** The session row alone, as the admin step takes it, so it orders with every
//!   other path.
//!
//! Any refusal rolls the transaction back. No error, `Debug` output or log carries a token.

use std::time::{Duration, SystemTime};

use mintswarm_domain::auth::{AdminWindowOpener, PreSessionPurpose, Session, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, ProviderId, SessionId};
use mintswarm_github::{OwnMembership, UserTokens};
use mintswarm_proto::auth::v1::LinkState;
use serde_json::{Map, Value};
use tonic::{Code, Status};

use super::check::{database_unavailable, store_status};
use super::links::{self, GitHubLinks, LinkOutcome};
use super::oidc::{LEEWAY, OidcProvider, subject_of};
use super::{AuthServiceImpl, Caller, GitHubProvider, ServedProvider, links_not_served};
use crate::auth_store::{
    AuthStoreError, Consumed, bindings, device_logins, links as link_rows, pre_sessions, sessions,
};
use crate::ext::{AuthProvider as _, PgTx};

/// The provider a fresh sign-in runs through.
#[derive(Clone, Debug)]
pub(crate) enum FreshProvider {
    /// A github provider: the session's own, or the one its link goes through.
    GitHub(GitHubProvider),
    /// The session's own oidc provider.
    Oidc(OidcProvider),
}

/// Why a fresh sign-in is refused. No case carries a token.
#[derive(Clone, Debug)]
pub(crate) enum FreshRefusal {
    /// The session is not interactive.
    NonInteractive,
    /// The provider is neither the session's own nor the github provider of its link.
    ProviderInvalid,
    /// The session is gone, revoked, past its limits or not interactive any more.
    SessionGone,
    /// Another GitHub account authorised it (the same-account check).
    DifferentAccount,
    /// The GitHub account is linked to another identity.
    LinkedElsewhere,
    /// The organisation that admitted the session no longer has the person.
    NotAdmitted,
    /// The flow's pre-session or device login is gone, used or expired.
    NotFound,
    /// The ID token's subject is not the one the session's identity is bound to.
    DifferentSubject,
    /// The oidc provider's claim rule does not admit the ID token's claims.
    ClaimRuleRefused,
    /// The ID token's `auth_time` is missing, earlier than the flow's start or beyond the
    /// leeway after the plane's time: the issuer did not authenticate the person again.
    NotReauthenticated,
    /// Any other refusal or failure, as its status.
    Status(Status),
}

impl FreshRefusal {
    /// The gRPC status of the refusal.
    pub(crate) fn status(&self) -> Status {
        match self {
            Self::NonInteractive => crate::observe::error(
                Code::PermissionDenied,
                "NON_INTERACTIVE_SESSION",
                "a non-interactive session cannot run a fresh sign-in",
                &[],
            ),
            Self::ProviderInvalid => Status::invalid_argument(
                "the provider is neither the session's own nor the github provider of its GitHub \
                 link",
            ),
            Self::SessionGone => Status::unauthenticated("the session has ended"),
            Self::DifferentAccount => Status::permission_denied(
                "the GitHub account is not the one the session stands for",
            ),
            Self::LinkedElsewhere => {
                Status::already_exists("the GitHub account is linked to another identity")
            }
            Self::NotAdmitted => Status::permission_denied(
                "the organisation that admitted the session no longer has the person",
            ),
            Self::NotFound => super::device_not_found(),
            Self::DifferentSubject => Status::permission_denied(
                "the ID token's subject is not the one the session stands for",
            ),
            Self::ClaimRuleRefused => {
                Status::permission_denied("the provider's claim rule does not admit the person")
            }
            Self::NotReauthenticated => Status::permission_denied(
                "the issuer did not authenticate the person again for this fresh sign-in",
            ),
            Self::Status(status) => status.clone(),
        }
    }

    /// The refusal of a failed auth record statement.
    fn store(error: &AuthStoreError) -> Self {
        Self::Status(store_status(error))
    }

    /// The refusal of a failed database call.
    fn database() -> Self {
        Self::Status(database_unavailable())
    }
}

/// The `FAILED_PRECONDITION` status of a link that is not active.
fn link_not_active() -> Status {
    Status::failed_precondition("the GitHub link is not active; link again")
}

/// Whether `state` is the stored name of an active link.
fn is_active(state: &str) -> bool {
    state == LinkState::Active.as_str_name()
}

impl AuthServiceImpl {
    /// The provider `provider` that `caller`'s session may run a fresh sign-in through, as the
    /// module docs' eligibility rules say.
    ///
    /// # Errors
    ///
    /// [`FreshRefusal::NonInteractive`] for a non-interactive session;
    /// [`FreshRefusal::ProviderInvalid`] for a provider neither the session's own nor the github
    /// provider of an identity's link; `FAILED_PRECONDITION` as [`FreshRefusal::Status`] for a
    /// session of another kind on a plane that serves no links, or whose link is not active, and
    /// `UNAVAILABLE` when the database fails.
    pub(crate) async fn fresh_provider(
        &self,
        caller: &Caller,
        provider: &ProviderId,
    ) -> Result<FreshProvider, FreshRefusal> {
        let session = &caller.session;
        if !session.interactive {
            return Err(FreshRefusal::NonInteractive);
        }
        let own = self.providers.get(&session.provider);
        if *provider == session.provider {
            return match own {
                Some(ServedProvider::GitHub(github)) => Ok(FreshProvider::GitHub(github)),
                Some(ServedProvider::Oidc(oidc)) => Ok(FreshProvider::Oidc(oidc)),
                _ => Err(FreshRefusal::ProviderInvalid),
            };
        }
        // A github session runs it through its own provider alone.
        if matches!(own, Some(ServedProvider::GitHub(_))) {
            return Err(FreshRefusal::ProviderInvalid);
        }
        let Some(ServedProvider::GitHub(github)) = self.providers.get(provider) else {
            return Err(FreshRefusal::ProviderInvalid);
        };
        if !self
            .link_provider(&session.provider)
            .is_ok_and(|linked| linked.id() == provider)
        {
            return Err(FreshRefusal::ProviderInvalid);
        }
        if self.links.is_none() {
            return Err(FreshRefusal::Status(links_not_served()));
        }
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| FreshRefusal::database())?;
        let found = link_rows::find(&tx, &caller.identity.id).await;
        // Read only: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        match found.map_err(|error| FreshRefusal::store(&error))? {
            None => Err(FreshRefusal::ProviderInvalid),
            Some(link) if !is_active(&link.state.0) => Err(FreshRefusal::Status(link_not_active())),
            Some(_) => Ok(FreshProvider::GitHub(github)),
        }
    }

    /// Runs the fresh sign-in of session `session_id` with the granted `tokens` of `github`, on
    /// a plane serving the links `links`, if any, as the module docs say: with `device`, the
    /// pre-session's key hash and the device login's handle hash of a device fresh sign-in,
    /// spent in the transaction. It gives the session as read back, its window open.
    ///
    /// # Errors
    ///
    /// Each [`FreshRefusal`] but the eligibility ones, as the module docs say; `UNAVAILABLE`
    /// as [`FreshRefusal::Status`] when GitHub or the database fails.
    pub(crate) async fn fresh_granted(
        &self,
        github: &GitHubProvider,
        links: Option<&GitHubLinks>,
        session_id: &SessionId,
        device: Option<(&TokenHash, &TokenHash)>,
        tokens: &UserTokens,
    ) -> Result<Session, FreshRefusal> {
        let session = self.live_session(session_id).await?;
        let after_grant = || {
            FreshRefusal::Status(Status::unavailable(
                "GitHub could not be read after the fresh sign-in was granted; begin a new one",
            ))
        };
        let user = github
            .login()
            .users
            .user(tokens.access())
            .await
            .map_err(|_| after_grant())?;
        let user_id = GitHubUserId(i64::try_from(user.id).map_err(|_| after_grant())?);
        if let Some(facts) = &session.github
            && facts.user != user_id
        {
            return Err(FreshRefusal::DifferentAccount);
        }
        if let Some(organisation) = session
            .github
            .as_ref()
            .and_then(|facts| facts.organisation.as_deref())
        {
            match github
                .login()
                .users
                .own_membership(tokens.access(), organisation)
                .await
            {
                Ok(OwnMembership::Member) => {}
                Ok(OwnMembership::NotMember) => {
                    return Err(self
                        .fresh_removed(&session, organisation, &user_id, device)
                        .await);
                }
                Err(error) => {
                    // A failed read is not a removal (R19), and admission was not checked.
                    tracing::warn!(
                        identity = %session.identity.0,
                        organisation,
                        error = %error,
                        "a fresh sign-in's membership read failed"
                    );
                    return Err(FreshRefusal::Status(Status::unavailable(
                        "GitHub could not read the organisation's membership; try again",
                    )));
                }
            }
        }
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| FreshRefusal::database())?;
        let granted = Granted {
            links,
            session: &session,
            user: &user_id,
            login: &user.login.0,
            tokens,
            now,
        };
        match granted.write(&tx, device).await {
            Ok(opened) => {
                tx.commit().await.map_err(|_| FreshRefusal::database())?;
                Ok(opened)
            }
            Err(refusal) => {
                let _ = tx.rollback().await;
                Err(refusal)
            }
        }
    }

    /// Runs the OIDC fresh sign-in of session `session_id` through its own `oidc` provider, with
    /// the checked ID token `claims` of a flow whose pre-session was created at `created_at`, as
    /// the module docs say: with `device`, the pre-session's key hash and the device login's
    /// handle hash of a device fresh sign-in, spent in the transaction. It gives the session as
    /// read back, its window open at `auth_time`.
    ///
    /// # Errors
    ///
    /// [`FreshRefusal::SessionGone`], [`FreshRefusal::ProviderInvalid`] for a session of another
    /// provider, [`FreshRefusal::ClaimRuleRefused`], [`FreshRefusal::DifferentSubject`],
    /// [`FreshRefusal::NotReauthenticated`] and [`FreshRefusal::NotFound`] for a spent flow;
    /// `UNAVAILABLE` as [`FreshRefusal::Status`] when the database fails.
    pub(crate) async fn oidc_granted(
        &self,
        oidc: &OidcProvider,
        session_id: &SessionId,
        created_at: SystemTime,
        device: Option<(&TokenHash, &TokenHash)>,
        claims: &Map<String, Value>,
    ) -> Result<Session, FreshRefusal> {
        let session = self.live_session(session_id).await?;
        if session.provider != *oidc.id() {
            return Err(FreshRefusal::ProviderInvalid);
        }
        if !oidc.claim_rule().admits(claims) {
            return Err(FreshRefusal::ClaimRuleRefused);
        }
        let subject = subject_of(claims).ok_or(FreshRefusal::DifferentSubject)?;
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| FreshRefusal::database())?;
        let bound = bindings::find(&tx, &session.provider, &subject).await;
        // Read only: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        match bound.map_err(|error| FreshRefusal::store(&error))? {
            Some(binding) if binding.identity == session.identity => {}
            _ => return Err(FreshRefusal::DifferentSubject),
        }
        let now = (self.clock)();
        let auth_time = reauthenticated_at(claims, created_at, now)?;
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| FreshRefusal::database())?;
        match oidc_write(&tx, &session, device, auth_time, now).await {
            Ok(opened) => {
                tx.commit().await.map_err(|_| FreshRefusal::database())?;
                Ok(opened)
            }
            Err(refusal) => {
                let _ = tx.rollback().await;
                Err(refusal)
            }
        }
    }

    /// The session `id`, when it is still found, unrevoked, valid and interactive.
    async fn live_session(&self, id: &SessionId) -> Result<Session, FreshRefusal> {
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| FreshRefusal::database())?;
        let found = sessions::find(&tx, id).await;
        // Read only: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        found
            .map_err(|error| FreshRefusal::store(&error))?
            .filter(|session| live(session, now))
            .ok_or(FreshRefusal::SessionGone)
    }

    /// The removal a fresh sign-in of `session` found: the person is no longer a member of
    /// `organisation`. In one transaction it spends `device`, takes the link's row lock, checks
    /// a held link's GitHub user id against `user`, and ends the sessions `organisation`
    /// admitted; it gives the refusal to answer.
    async fn fresh_removed(
        &self,
        session: &Session,
        organisation: &str,
        user: &GitHubUserId,
        device: Option<(&TokenHash, &TokenHash)>,
    ) -> FreshRefusal {
        let now = (self.clock)();
        let Ok(tx) = PgTx::begin(&self.pool).await else {
            return FreshRefusal::database();
        };
        let removed = async {
            spend(&tx, session, device, now).await?;
            let held = link_rows::lock(&tx, &session.identity)
                .await
                .map_err(|error| FreshRefusal::store(&error))?;
            if held.is_some_and(|link| link.github_user != *user) {
                return Err(FreshRefusal::DifferentAccount);
            }
            sessions::revoke_admitted_by(&tx, &session.identity, organisation, now)
                .await
                .map_err(|error| FreshRefusal::store(&error))?;
            Ok(())
        }
        .await;
        match removed {
            Ok(()) => match tx.commit().await {
                Ok(()) => {
                    tracing::info!(
                        identity = %session.identity.0,
                        organisation,
                        "a fresh sign-in found the person removed from the admitting organisation"
                    );
                    FreshRefusal::NotAdmitted
                }
                Err(_) => FreshRefusal::database(),
            },
            Err(refusal) => {
                let _ = tx.rollback().await;
                refusal
            }
        }
    }
}

/// What a granted fresh sign-in writes with: the plane's links, if served, the session the core
/// checked, the GitHub user id and login `GET /user` gave, the granted pair and the time.
struct Granted<'a> {
    links: Option<&'a GitHubLinks>,
    session: &'a Session,
    user: &'a GitHubUserId,
    login: &'a str,
    tokens: &'a UserTokens,
    now: std::time::SystemTime,
}

impl Granted<'_> {
    /// The steps in `tx`: `device` spent, the link's row lock, then the session's, the link
    /// written or left, and the window opened; the session read back.
    async fn write(
        &self,
        tx: &PgTx,
        device: Option<(&TokenHash, &TokenHash)>,
    ) -> Result<Session, FreshRefusal> {
        let store = |error: AuthStoreError| FreshRefusal::store(&error);
        spend(tx, self.session, device, self.now).await?;
        let identity = &self.session.identity;
        let held = link_rows::lock(tx, identity).await.map_err(store)?;
        if held
            .as_ref()
            .is_some_and(|link| link.github_user != *self.user)
        {
            return Err(FreshRefusal::DifferentAccount);
        }
        let locked = sessions::lock(tx, &self.session.id)
            .await
            .map_err(store)?
            .filter(|session| live(session, self.now))
            .ok_or(FreshRefusal::SessionGone)?;
        let github_session = locked.github.is_some();
        match (held, github_session) {
            (Some(_), true) => {
                if let Some(links) = self.links {
                    self.store_link(tx, links).await?;
                }
            }
            (Some(link), false) => {
                if !is_active(&link.state.0) {
                    return Err(FreshRefusal::Status(link_not_active()));
                }
                let links = self
                    .links
                    .ok_or_else(|| FreshRefusal::Status(links_not_served()))?;
                self.store_link(tx, links).await?;
            }
            (None, true) => {}
            (None, false) => {
                return Err(FreshRefusal::Status(Status::failed_precondition(
                    "the identity has no GitHub link; link it first",
                )));
            }
        }
        let opened = sessions::open_admin_window(
            tx,
            &locked.id,
            AdminWindowOpener::GithubFreshSignIn,
            None,
            self.now,
        )
        .await
        .map_err(store)?;
        if !opened {
            return Err(FreshRefusal::SessionGone);
        }
        sessions::find(tx, &locked.id)
            .await
            .map_err(store)?
            .ok_or(FreshRefusal::SessionGone)
    }

    /// Updates the held link of the session's identity with the granted pair through `links`.
    async fn store_link(&self, tx: &PgTx, links: &GitHubLinks) -> Result<(), FreshRefusal> {
        let written = links
            .store_link(
                tx,
                &self.session.identity,
                self.user.clone(),
                self.login,
                self.tokens,
                self.now,
            )
            .await;
        match written {
            Ok(LinkOutcome::Stored(_)) => Ok(()),
            Ok(LinkOutcome::DifferentAccount) => Err(FreshRefusal::DifferentAccount),
            Ok(LinkOutcome::LinkedElsewhere) => Err(FreshRefusal::LinkedElsewhere),
            Err(error) => Err(FreshRefusal::Status(links::link_status(Err(&error)))),
        }
    }
}

/// The OIDC core's steps in `tx`: `device` spent, the session's row locked and checked live at
/// `now`, and the window opened as `oidc_fresh_sign_in` at `auth_time`; the session read back.
async fn oidc_write(
    tx: &PgTx,
    session: &Session,
    device: Option<(&TokenHash, &TokenHash)>,
    auth_time: SystemTime,
    now: SystemTime,
) -> Result<Session, FreshRefusal> {
    let store = |error: AuthStoreError| FreshRefusal::store(&error);
    spend(tx, session, device, now).await?;
    let locked = sessions::lock(tx, &session.id)
        .await
        .map_err(store)?
        .filter(|locked| live(locked, now))
        .ok_or(FreshRefusal::SessionGone)?;
    let opened = sessions::open_admin_window(
        tx,
        &locked.id,
        AdminWindowOpener::OidcFreshSignIn,
        None,
        auth_time,
    )
    .await
    .map_err(store)?;
    if !opened {
        return Err(FreshRefusal::SessionGone);
    }
    sessions::find(tx, &locked.id)
        .await
        .map_err(store)?
        .ok_or(FreshRefusal::SessionGone)
}

/// The time the issuer last authenticated the person, from the `auth_time` of checked ID token
/// `claims`, when it shows a new login for a flow begun at `created_at`: no earlier than
/// `created_at` truncated to its second, and no more than [`LEEWAY`] after `now`.
///
/// # Errors
///
/// [`FreshRefusal::NotReauthenticated`] for a missing, early or far-future `auth_time`.
fn reauthenticated_at(
    claims: &Map<String, Value>,
    created_at: SystemTime,
    now: SystemTime,
) -> Result<SystemTime, FreshRefusal> {
    let secs = |at: SystemTime| {
        at.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    };
    let auth_time = claims
        .get("auth_time")
        .and_then(Value::as_u64)
        .ok_or(FreshRefusal::NotReauthenticated)?;
    if auth_time < secs(created_at) || auth_time > secs(now).saturating_add(LEEWAY.as_secs()) {
        return Err(FreshRefusal::NotReauthenticated);
    }
    Ok(SystemTime::UNIX_EPOCH + Duration::from_secs(auth_time))
}

/// Whether `session` is still unrevoked, valid at `now` and interactive.
fn live(session: &Session, now: std::time::SystemTime) -> bool {
    session.revoked_at.is_none() && session.validity(now).is_ok() && session.interactive
}

/// Spends a device fresh sign-in's flow in `tx` at `now`: the pre-session of key hash
/// `device.0`, which must be a live fresh sign-in of `session`, and the device login of handle
/// hash `device.1`. Nothing to spend without `device`.
async fn spend(
    tx: &PgTx,
    session: &Session,
    device: Option<(&TokenHash, &TokenHash)>,
    now: std::time::SystemTime,
) -> Result<(), FreshRefusal> {
    let Some((hash, handle_hash)) = device else {
        return Ok(());
    };
    let store = |error: AuthStoreError| FreshRefusal::store(&error);
    let taken = match pre_sessions::consume(tx, hash, now).await.map_err(store)? {
        Consumed::Taken(taken) => {
            taken.purpose == PreSessionPurpose::FreshSignIn
                && taken.session.as_ref() == Some(&session.id)
        }
        Consumed::Refused(_) | Consumed::Missing => false,
    };
    if !taken
        || device_logins::consume(tx, handle_hash)
            .await
            .map_err(store)?
            .is_none()
    {
        return Err(FreshRefusal::NotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use serde_json::{Map, Value, json};

    use super::{FreshRefusal, reauthenticated_at};

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn claims(auth_time: Value) -> Map<String, Value> {
        let mut claims = Map::new();
        claims.insert("auth_time".to_owned(), auth_time);
        claims
    }

    #[test]
    fn auth_time_is_compared_in_whole_seconds_with_the_flows_start() {
        let created = at(1_000) + Duration::from_millis(700);
        let now = at(1_010);
        for accepted in [1_000, 1_005, 1_010, 1_070] {
            assert_eq!(
                reauthenticated_at(&claims(json!(accepted)), created, now).ok(),
                Some(at(accepted)),
                "{accepted}"
            );
        }
        for refused in [
            json!(999),
            json!(1_071),
            json!("1000"),
            json!(-1),
            json!(null),
        ] {
            assert!(
                matches!(
                    reauthenticated_at(&claims(refused.clone()), created, now),
                    Err(FreshRefusal::NotReauthenticated)
                ),
                "{refused}"
            );
        }
        assert!(matches!(
            reauthenticated_at(&Map::new(), created, now),
            Err(FreshRefusal::NotReauthenticated)
        ));
    }
}
