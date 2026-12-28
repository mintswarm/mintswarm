//! The on-demand refresh of the GitHub link and the broken-link transition (design #634, §8.3).
//!
//! - **Refresh on demand.** [`AuthServiceImpl::user_token`] gives the caller's user token for
//!   an action the person started. It refuses a non-interactive session before any database or
//!   GitHub call, so no background path refreshes. Then, in one [`PgTx`], it takes the link's
//!   row lock, which serialises callers across replicas, re-reads the calling session, refusing
//!   it once revoked, and re-reads the newest version of the link's entry, refreshing only when
//!   that version's access token expires within [`REFRESH_MARGIN`]. It writes the refreshed pair
//!   as a new version and, when an organisation admitted the calling session, re-reads that
//!   membership with the new token in one attempt cut off after the refresh timeout, ending the
//!   sessions the organisation admitted when the person is no longer a member. A caller that
//!   waited for the lock re-reads the version the first committed and makes no GitHub call.
//! - **The broken-link transition.** [`mark_link_broken`] is the only code that sets a link to
//!   `refresh_failed`, and appends the identity's `availability.link_changed` in the caller's
//!   transaction when it changes the link. It serves a refused refresh here, and a refresh
//!   GitHub answers with `incorrect_client_credentials` from a client that holds no client
//!   secret: a pair GitHub refreshes only with the secret, which a device link replaces, or a
//!   client GitHub does not accept, which breaks every link at its next refresh until the
//!   setting is fixed and each person links again; the write path
//!   ([`user_writes`](crate::user_writes)) calls it for a 401 to a write made with the user
//!   token. The same answer to a client that holds the secret points to the plane's own
//!   settings and stays `UNAVAILABLE`.
//!
//! A refresh timeout, a lock wait that runs out, or a failed write rolls back, so the stored
//! refresh token stays. No error, `Debug` output or log carries a token.

use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::IdentityId;
use mintswarm_github::{NEVER_EXPIRES, OwnMembership, Token, UserTokenClient, UserTokenError};
use mintswarm_proto::auth::v1::LinkState;
use tonic::{Code, Status};

use super::check::{database_unavailable, store_status};
use super::links::{self as link_entry, GitHubLinks};
use super::{AuthServiceImpl, Caller, links_not_served};
use crate::auth_store::{AuthStoreError, links, sessions};
use crate::ext::{PgTx, SecretStore as _, SecretStoreError};
use crate::watch::link_changed;

/// How close to its expiry a stored access token is refreshed: 5 minutes, so an action that
/// takes several GitHub calls does not start with a token about to run out.
pub const REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);

/// What a refresh's transaction found, before it ends.
enum Refreshed {
    /// The stored token is fresh; nothing was written, so the transaction rolls back.
    Fresh(Token),
    /// The refreshed pair is written; the transaction commits and the new token is given.
    Stored(Token),
    /// GitHub refused the refresh and the link is broken; the transaction commits.
    Broken,
    /// The admitting organisation no longer has the person and its sessions are ended; the
    /// transaction commits.
    Removed,
}

impl AuthServiceImpl {
    /// The user token of `caller`'s GitHub link, refreshed under the link's row lock when it is
    /// within [`REFRESH_MARGIN`] of its expiry.
    ///
    /// # Errors
    ///
    /// - `PERMISSION_DENIED` with reason `NON_INTERACTIVE_SESSION` for a non-interactive
    ///   session, before any database or GitHub call;
    /// - `FAILED_PRECONDITION` when the plane serves no links or has no client to refresh with,
    ///   when the identity has no link or its link is not active, and when GitHub refuses the
    ///   refresh, which breaks the link through [`mark_link_broken`] and leaves the session
    ///   valid;
    /// - `UNAVAILABLE` when the row lock is not granted in time, the refresh times out or
    ///   fails, or the database fails: the stored pair stays;
    /// - `UNAUTHENTICATED` when the session was revoked or removed while the call waited for the
    ///   lock, and when the organisation that admitted the session no longer has the person:
    ///   the refreshed pair is kept and the sessions it admitted are ended;
    /// - `INTERNAL` when the link or its entry cannot be read.
    pub async fn user_token(&self, caller: &Caller) -> Result<Token, Status> {
        if !caller.session.interactive {
            return Err(crate::observe::error(
                Code::PermissionDenied,
                "NON_INTERACTIVE_SESSION",
                "a non-interactive session cannot act as the user",
                &[],
            ));
        }
        let Some(links) = &self.links else {
            return Err(links_not_served());
        };
        let provider = self
            .link_provider(&caller.session.provider)
            .ok()
            .map(|github| &github.login().users);
        let Some(client) = links.refresher().or(provider) else {
            return Err(Status::failed_precondition(
                "no user-token client is served to refresh the GitHub link with",
            ));
        };
        let reader = provider.unwrap_or(client);
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        match refresh_in(&tx, links, client, reader, caller, now).await {
            Ok(Refreshed::Fresh(token)) => {
                roll_back(tx).await;
                Ok(token)
            }
            Ok(Refreshed::Stored(token)) => {
                tx.commit().await.map_err(|_| database_unavailable())?;
                Ok(token)
            }
            Ok(Refreshed::Broken) => {
                tx.commit().await.map_err(|_| database_unavailable())?;
                Err(Status::failed_precondition(
                    "the GitHub link is broken; link again",
                ))
            }
            Ok(Refreshed::Removed) => {
                tx.commit().await.map_err(|_| database_unavailable())?;
                Err(Status::unauthenticated(
                    "the organisation that admitted the session no longer has the person",
                ))
            }
            Err(status) => {
                roll_back(tx).await;
                Err(status)
            }
        }
    }
}

/// The steps of [`AuthServiceImpl::user_token`] in `tx` at `now`: the lock, the re-read, the
/// refresh with `client`, the write, and the membership read with `reader`.
async fn refresh_in(
    tx: &PgTx,
    links: &GitHubLinks,
    client: &UserTokenClient,
    reader: &UserTokenClient,
    caller: &Caller,
    now: SystemTime,
) -> Result<Refreshed, Status> {
    let identity = &caller.identity.id;
    let link = links::lock_within(tx, identity, links.lock_wait())
        .await
        .map_err(|error| store_status(&error))?
        .ok_or_else(|| Status::failed_precondition("the identity has no GitHub link"))?;
    // A caller that waited for the lock may have had its session ended meanwhile, such as by
    // another caller's membership re-check.
    let session = sessions::find(tx, &caller.session.id)
        .await
        .map_err(|error| store_status(&error))?;
    if session.is_none_or(|session| session.revoked_at.is_some()) {
        return Err(Status::unauthenticated("the session has ended"));
    }
    if link.state.0 != LinkState::Active.as_str_name() {
        return Err(Status::failed_precondition(
            "the GitHub link is not active; link again",
        ));
    }
    let entry = match links.store().read(tx, &link.token_ref).await {
        Ok(entry) => entry,
        Err(SecretStoreError::Tx(_)) => return Err(database_unavailable()),
        Err(_) => return Err(unreadable_entry()),
    };
    let pair = entry
        .and_then(|entry| link_entry::decode(entry.value.expose()))
        .ok_or_else(unreadable_entry)?;
    let expires_at = pair.access.expires_at();
    if expires_at == NEVER_EXPIRES || expires_at > unix_secs(now + REFRESH_MARGIN) {
        return Ok(Refreshed::Fresh(pair.access));
    }
    let Some(refresh) = pair.refresh else {
        return Ok(Refreshed::Fresh(pair.access));
    };
    let tokens = match client.refresh(&refresh).await {
        Ok(tokens) => tokens,
        Err(UserTokenError::Refused { code }) => {
            tracing::warn!(identity = %identity.0, code, "GitHub refused a link's refresh");
            mark_link_broken(tx, identity, now)
                .await
                .map_err(|error| store_status(&error))?;
            return Ok(Refreshed::Broken);
        }
        Err(UserTokenError::IncorrectClientCredentials) if !client.has_client_secret() => {
            tracing::warn!(
                identity = %identity.0,
                "GitHub refused a secretless refresh's client credentials"
            );
            mark_link_broken(tx, identity, now)
                .await
                .map_err(|error| store_status(&error))?;
            return Ok(Refreshed::Broken);
        }
        Err(error) => {
            tracing::warn!(identity = %identity.0, error = %error, "a link's refresh failed");
            return Err(Status::unavailable(
                "GitHub could not refresh the link; try again",
            ));
        }
    };
    links
        .store()
        .write(tx, &link.token_ref, link_entry::encode(&tokens).expose())
        .await
        .map_err(|_| database_unavailable())?;
    let access = tokens.access().clone();
    let Some(organisation) = caller
        .session
        .github
        .as_ref()
        .and_then(|facts| facts.organisation.as_deref())
    else {
        return Ok(Refreshed::Stored(access));
    };
    // One attempt, cut off after the refresh timeout, so the lock and the uncommitted pair are
    // held at most that long more.
    match reader.own_membership_once(&access, organisation).await {
        Ok(OwnMembership::Member) => Ok(Refreshed::Stored(access)),
        Ok(OwnMembership::NotMember) => {
            sessions::revoke_admitted_by(tx, identity, organisation, now)
                .await
                .map_err(|error| store_status(&error))?;
            Ok(Refreshed::Removed)
        }
        Err(error) => {
            // A failed read is not a removal (R19): the refreshed pair is kept all the same.
            tracing::warn!(
                identity = %identity.0,
                organisation,
                error = %error,
                "a refresh's membership read failed"
            );
            Ok(Refreshed::Stored(access))
        }
    }
}

/// Sets `identity`'s link to `refresh_failed` in `tx`, the broken-link transition, made when
/// GitHub refuses the link's refresh, or a secretless one's client credentials, and by the write
/// path ([`user_writes`](crate::user_writes)) for a 401 to a write made with its user token. It
/// is the only code that writes that state.
///
/// It takes the link's row lock, which costs nothing when `tx` holds it already, and changes
/// only an active link: a revoked or missing link is left as it is. When it changes the link it
/// appends the identity's `availability.link_changed` at `at` in `tx`, so every caller's change
/// has its event. It gives whether it changed the link.
///
/// # Errors
///
/// [`AuthStoreError::LockTimeout`] when the row lock is not granted within the link lock wait,
/// [`AuthStoreError::WatchLog`] when the event's append fails, and any other failure of the
/// store; the caller rolls back.
pub async fn mark_link_broken(
    tx: &PgTx,
    identity: &IdentityId,
    at: SystemTime,
) -> Result<bool, AuthStoreError> {
    let Some(link) = links::lock(tx, identity).await? else {
        return Ok(false);
    };
    if link.state.0 != LinkState::Active.as_str_name() {
        return Ok(false);
    }
    let changed = links::set_state(tx, identity, LinkState::RefreshFailed).await?;
    if changed {
        link_changed::append(tx, identity, at).await?;
    }
    Ok(changed)
}

/// The `INTERNAL` status of a link entry that cannot be read or holds no pair.
fn unreadable_entry() -> Status {
    Status::internal("the GitHub link's entry is unreadable")
}

/// `at` in whole seconds since the Unix epoch, 0 before it.
fn unix_secs(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Rolls `tx` back, logging a failure: the transaction wrote nothing to keep, or failed, and a
/// failed rollback closes its connection.
async fn roll_back(tx: PgTx) {
    if let Err(error) = tx.rollback().await {
        tracing::warn!(error = %error, "a link refresh's transaction did not roll back");
    }
}
