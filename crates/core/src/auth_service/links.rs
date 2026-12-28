//! The GitHub link (design #634, §7.1, §7.3 and §8.2): one link per identity, its token pair in
//! one versioned SecretStore entry, and the checks every authorisation for it passes.
//!
//! - **The link write.** [`GitHubLinks::store_link`] runs in its caller's [`PgTx`]: it takes the
//!   identity's link with [`links::lock`], refuses a link that holds another GitHub user id (the
//!   same-account check), reads [`links::find_by_github_user`] and refuses a GitHub user id
//!   another identity holds, so it never aborts the transaction to learn either, and otherwise
//!   writes a version of the entry `github-link/<identity id>`, inserts or updates the link
//!   row and appends the identity's `availability.link_changed` in the same transaction. A first
//!   link is serialised by the unique constraints, not by the row lock, which covers
//!   nothing while the identity has no link: a caller rolls back on a link conflict
//!   ([`is_link_conflict`]) and runs its transaction once more, whose reads then give the
//!   refusal.
//! - **The token pair.** The entry holds the pair as JSON, `access`, `access_expires_at`,
//!   `refresh` and `refresh_expires_at`, each `null` when GitHub gave none.
//! - **Unlink.** [`GitHubLinks::unlink`] deletes the link and its entry and appends the
//!   identity's `availability.link_changed` in one transaction, then,
//!   outside any transaction, revokes the grant with the deleted access token at best effort: a
//!   failed revocation, a plane without the sign-in App's client secret, or an entry that cannot
//!   be read is logged, and the link is gone all the same.
//! - **Revocation.** [`GitHubLinks::revoke`] serves a `github_app_authorization` `revoked`
//!   delivery to the envoy's webhook, through the ingest hook [`GitHubLinks::revocations`]: in
//!   one transaction it finds the sender's link in the tenant, takes its row lock, sets it
//!   `revoked`, deletes its entry and appends the identity's `availability.link_changed`. A link
//!   of another App id, a missing link and one already `revoked` change nothing, so a
//!   redelivery is a no-op. It never ends a session.
//! - **Refresh.** The on-demand refresh in `auth_service/link_refresh.rs` reads the entry
//!   through [`GitHubLinks`]: its store, its link lock wait ([`GitHubLinks::with_lock_wait`])
//!   and the code client that holds the client secret, and writes the refreshed pair as a new
//!   version of the entry.
//!
//! No error, `Debug` output or log carries a token.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::auth::{GitHubLink, LinkStateName, SecretRef};
use mintswarm_domain::ids::{GitHubUserId, IdentityId};
use mintswarm_github::{NEVER_EXPIRES, SecretBytes, Token, UserTokenClient, UserTokens};
use mintswarm_proto::auth::v1::{Link, LinkState};
use serde_json::{Value, json};
use tonic::Status;

use super::check::{database_unavailable, store_status};
use crate::auth_store::{AuthStoreError, LINK_LOCK_WAIT, Uniqueness, links};
use crate::ext::{PgSecretStore, PgTx, SecretStore as _, SecretStoreError, SingleTenant, TenantId};
use crate::watch::{AuthorisationRevoked, link_changed};

/// What the plane serves the GitHub link with: the SecretStore, the sign-in App's id, the
/// tenant, the sign-in App's user-token client with its client secret, which grant revocation
/// and the refresh of a redirect pair need, and how long a refresh waits for the link's row
/// lock. Its `Debug` output shows no key or secret.
#[derive(Clone)]
pub struct GitHubLinks {
    store: PgSecretStore,
    app_id: u64,
    tenant: TenantId,
    code_client: Option<Arc<UserTokenClient>>,
    lock_wait: Duration,
}

impl fmt::Debug for GitHubLinks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubLinks")
            .field("store", &self.store)
            .field("app_id", &self.app_id)
            .field("tenant", &self.tenant)
            .field("revokes", &self.revokes())
            .field("lock_wait", &self.lock_wait)
            .finish()
    }
}

/// What a link write found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LinkOutcome {
    /// The link as written.
    Stored(GitHubLink),
    /// The identity is linked to another GitHub user id: nothing is stored.
    DifferentAccount,
    /// The GitHub user id is linked to another identity: nothing is stored.
    LinkedElsewhere,
}

/// Why a link write failed. No case carries a token.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LinkError {
    /// An auth record statement failed.
    #[error(transparent)]
    Store(#[from] AuthStoreError),
    /// The SecretStore failed.
    #[error(transparent)]
    Secret(#[from] SecretStoreError),
}

/// Whether `error` is a unique conflict of a link, which a retry in a new transaction resolves.
pub(crate) fn is_link_conflict(error: &LinkError) -> bool {
    matches!(
        error,
        LinkError::Store(AuthStoreError::Conflict(
            Uniqueness::LinkGitHubUser | Uniqueness::LinkIdentity
        ))
    )
}

/// The status of a link write that stored nothing: `PERMISSION_DENIED` for another GitHub
/// account, `ALREADY_EXISTS` for an account linked to another identity, and for a failure
/// `UNAVAILABLE`, but `INTERNAL` for an auth record the store cannot read.
pub(crate) fn link_status(outcome: Result<&LinkOutcome, &LinkError>) -> Status {
    match outcome {
        Ok(LinkOutcome::DifferentAccount) => {
            Status::permission_denied("the GitHub account is not the one the identity is linked to")
        }
        Ok(LinkOutcome::LinkedElsewhere) => {
            Status::already_exists("the GitHub account is linked to another identity")
        }
        Ok(LinkOutcome::Stored(_)) => Status::internal("the link was stored"),
        Err(LinkError::Store(AuthStoreError::Conflict(_))) => link_changed(),
        Err(LinkError::Store(error)) => store_status(error),
        Err(LinkError::Secret(_)) => database_unavailable(),
    }
}

/// The `UNAVAILABLE` status of a link write whose one retry met a link conflict again.
pub(crate) fn link_changed() -> Status {
    Status::unavailable("the GitHub link changed during the call; try again")
}

/// `link` as its owner sees it: its state, login and GitHub user id, never a token.
pub(crate) fn proto_link(link: &GitHubLink) -> Link {
    Link {
        state: LinkState::from_str_name(&link.state.0).map_or(0, |state| state as i32),
        login: link.login.clone(),
        github_user_id: link.github_user.0,
    }
}

/// The name of `identity`'s link entry: `github-link/<identity id>`.
pub(crate) fn token_ref(identity: &IdentityId) -> SecretRef {
    SecretRef(format!("github-link/{}", identity.0))
}

/// The stored state of an active link.
fn active() -> LinkStateName {
    LinkStateName(LinkState::Active.as_str_name().to_owned())
}

/// The stored state of a revoked link.
fn revoked() -> LinkStateName {
    LinkStateName(LinkState::Revoked.as_str_name().to_owned())
}

impl GitHubLinks {
    /// The links over `store`, issued by the sign-in App `app_id`, in the single tenant, with
    /// `code_client`, the sign-in App's user-token client, to revoke grants and refresh pairs
    /// with when it holds the client secret. A refresh waits [`LINK_LOCK_WAIT`] for the link's
    /// row lock.
    #[must_use]
    pub fn new(
        store: PgSecretStore,
        app_id: u64,
        code_client: Option<Arc<UserTokenClient>>,
    ) -> Self {
        Self {
            store,
            app_id,
            tenant: TenantId(SingleTenant::TENANT.to_owned()),
            code_client,
            lock_wait: LINK_LOCK_WAIT,
        }
    }

    /// The links with a refresh waiting at most `wait` for the link's row lock, capped at
    /// [`LINK_LOCK_WAIT`].
    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait.min(LINK_LOCK_WAIT);
        self
    }

    /// The SecretStore the link entries are kept in.
    pub(crate) fn store(&self) -> &PgSecretStore {
        &self.store
    }

    /// How long a refresh waits for the link's row lock.
    pub(crate) fn lock_wait(&self) -> Duration {
        self.lock_wait
    }

    /// The code client, when it holds the client secret, which refreshes any pair.
    pub(crate) fn refresher(&self) -> Option<&Arc<UserTokenClient>> {
        self.code_client.as_ref().filter(|_| self.revokes())
    }

    /// Whether Unlink can revoke the grant: the code client holds the client secret.
    fn revokes(&self) -> bool {
        self.code_client
            .as_ref()
            .is_some_and(|client| client.has_client_secret())
    }

    /// Creates or refreshes `identity`'s link to GitHub user `user`, of login `login`, keeping
    /// `tokens`, in `tx` at `now`, appending its `availability.link_changed` in `tx`, or refuses
    /// it storing nothing and appending nothing.
    pub(crate) async fn store_link(
        &self,
        tx: &PgTx,
        identity: &IdentityId,
        user: GitHubUserId,
        login: &str,
        tokens: &UserTokens,
        now: SystemTime,
    ) -> Result<LinkOutcome, LinkError> {
        let held = links::lock(tx, identity).await?;
        if held.as_ref().is_some_and(|link| link.github_user != user) {
            return Ok(LinkOutcome::DifferentAccount);
        }
        if let Some(other) = links::find_by_github_user(tx, &self.tenant, user.clone()).await?
            && other.identity != *identity
        {
            return Ok(LinkOutcome::LinkedElsewhere);
        }
        let name = token_ref(identity);
        self.store.write(tx, &name, encode(tokens).expose()).await?;
        let link = GitHubLink {
            identity: identity.clone(),
            github_user: user,
            login: login.to_owned(),
            app_id: self.app_id,
            token_ref: name,
            authorised_at: now,
            state: active(),
        };
        if held.is_some() {
            links::update(tx, &link).await?;
        } else {
            links::insert(tx, &self.tenant, &link).await?;
        }
        link_changed::append(tx, identity, now).await?;
        Ok(LinkOutcome::Stored(link))
    }

    /// `identity`'s link, unset when it has none.
    pub(crate) async fn get_link(
        &self,
        pool: &deadpool_postgres::Pool,
        identity: &IdentityId,
    ) -> Result<Option<Link>, Status> {
        let tx = PgTx::begin(pool)
            .await
            .map_err(|_| database_unavailable())?;
        let found = links::find(&tx, identity).await;
        // Read only: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        Ok(found
            .map_err(|error| store_status(&error))?
            .as_ref()
            .map(proto_link))
    }

    /// Deletes `identity`'s link and its entry and appends its `availability.link_changed` at
    /// `now`, in one transaction, then revokes the grant with the deleted access token at best
    /// effort. With no link it changes nothing and appends nothing.
    pub(crate) async fn unlink(
        &self,
        pool: &deadpool_postgres::Pool,
        identity: &IdentityId,
        now: SystemTime,
    ) -> Result<(), Status> {
        let tx = PgTx::begin(pool)
            .await
            .map_err(|_| database_unavailable())?;
        let dropped = async {
            let Some(link) = links::lock(&tx, identity).await? else {
                return Ok::<_, LinkError>(None);
            };
            let access = match self.store.read(&tx, &link.token_ref).await {
                Ok(entry) => entry.and_then(|entry| decode(entry.value.expose())),
                Err(SecretStoreError::Decrypt { .. }) => None,
                Err(error) => return Err(error.into()),
            };
            links::delete(&tx, identity).await?;
            self.store.delete(&tx, &link.token_ref).await?;
            link_changed::append(&tx, identity, now).await?;
            Ok(Some(access))
        }
        .await;
        let access = match dropped {
            Ok(Some(access)) => {
                tx.commit().await.map_err(|_| database_unavailable())?;
                access
            }
            Ok(None) => {
                let _ = tx.rollback().await;
                return Ok(());
            }
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(link_status(Err(&error)));
            }
        };
        let Some(pair) = access else {
            tracing::warn!(
                identity = %identity.0,
                "an unlinked link's entry could not be read, so its grant is not revoked"
            );
            return Ok(());
        };
        let Some(client) = self.code_client.as_ref().filter(|_| self.revokes()) else {
            tracing::warn!(
                identity = %identity.0,
                "the sign-in App's client secret is not held, so an unlinked grant is not revoked"
            );
            return Ok(());
        };
        if let Err(error) = client.revoke_grant(&pair.access).await {
            tracing::warn!(identity = %identity.0, error = %error, "an unlinked grant was not revoked");
        }
        Ok(())
    }
}

impl GitHubLinks {
    /// Revokes the link of GitHub user `github_user`, whose grant of the sign-in App GitHub
    /// reported revoked, at `now`: in one transaction on `pool` it finds the link in the
    /// tenant, takes its row lock, checks the GitHub user id again, writes the state `revoked`,
    /// deletes its entry and appends the identity's `availability.link_changed`, then commits.
    /// A link of another App id, a missing link and one already `revoked` change nothing. It
    /// gives whether it revoked a link.
    pub(crate) async fn revoke(
        &self,
        pool: &deadpool_postgres::Pool,
        github_user: GitHubUserId,
        now: SystemTime,
    ) -> Result<bool, LinkError> {
        let tx = PgTx::begin(pool).await.map_err(AuthStoreError::Tx)?;
        let revoked_link = async {
            let Some(found) =
                links::find_by_github_user(&tx, &self.tenant, github_user.clone()).await?
            else {
                return Ok::<_, LinkError>(false);
            };
            if found.app_id != self.app_id || found.state == revoked() {
                return Ok(false);
            }
            let Some(mut link) = links::lock(&tx, &found.identity).await? else {
                return Ok(false);
            };
            if link.github_user != github_user || link.app_id != self.app_id {
                return Ok(false);
            }
            if link.state == revoked() {
                return Ok(false);
            }
            link.state = revoked();
            links::update(&tx, &link).await?;
            self.store.delete(&tx, &link.token_ref).await?;
            link_changed::append(&tx, &link.identity, now).await?;
            Ok(true)
        }
        .await;
        match revoked_link {
            Ok(true) => {
                tx.commit().await.map_err(AuthStoreError::Tx)?;
                Ok(true)
            }
            Ok(false) => {
                let _ = tx.rollback().await;
                Ok(false)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    /// The ingest hook that revokes the link of a `github_app_authorization` `revoked`
    /// delivery's sender ([`GitHubLinks::revoke`]) on `pool`, at the wall-clock now. A no-op
    /// logs nothing; a failure is the error's text, which ingest retries and then logs.
    pub fn revocations(self, pool: deadpool_postgres::Pool) -> AuthorisationRevoked {
        let links = Arc::new(self);
        Arc::new(move |github_user| {
            let links = Arc::clone(&links);
            let pool = pool.clone();
            Box::pin(async move {
                let Ok(user) = i64::try_from(github_user) else {
                    return Ok(());
                };
                links
                    .revoke(&pool, GitHubUserId(user), SystemTime::now())
                    .await
                    .map(|_| ())
                    .map_err(|error| crate::watch::chain(&error))
            })
        })
    }
}

/// A link's token pair as its entry holds it. Its `Debug` output is redacted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredPair {
    /// The access token, with [`NEVER_EXPIRES`] when GitHub gave it no expiry.
    pub(crate) access: Token,
    /// The refresh token, with its expiry, when GitHub gave one.
    pub(crate) refresh: Option<Token>,
}

/// `tokens` as the entry's JSON.
pub(crate) fn encode(tokens: &UserTokens) -> SecretBytes {
    encode_parts(
        tokens.access(),
        tokens.access_expires_at(),
        tokens.refresh(),
    )
}

/// The entry's JSON of an access token expiring at `access_expires_at` and `refresh`.
fn encode_parts(
    access: &Token,
    access_expires_at: Option<u64>,
    refresh: Option<&Token>,
) -> SecretBytes {
    let value = json!({
        "access": access.expose(),
        "access_expires_at": access_expires_at,
        "refresh": refresh.map(Token::expose),
        "refresh_expires_at": refresh.map(Token::expires_at),
    });
    SecretBytes::new(value.to_string().into_bytes())
}

/// The pair the entry's JSON `bytes` holds; `None` when it does not hold one.
pub(crate) fn decode(bytes: &[u8]) -> Option<StoredPair> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let expiry = |key: &str| match value.get(key) {
        None | Some(Value::Null) => Some(NEVER_EXPIRES),
        Some(at) => at.as_u64(),
    };
    let access = value.get("access")?.as_str()?.to_owned();
    let access = Token::new(access, expiry("access_expires_at")?);
    let refresh = match value.get("refresh") {
        None | Some(Value::Null) => None,
        Some(refresh) => Some(Token::new(
            refresh.as_str()?.to_owned(),
            expiry("refresh_expires_at")?,
        )),
    };
    Some(StoredPair { access, refresh })
}

#[cfg(test)]
mod tests {
    use mintswarm_github::test_fixtures::user_token;

    use super::*;

    /// The Unix time the fixtures' expiries count from.
    const NOW: u64 = 1_800_000_000;

    /// The pair GitHub's JSON `body` grants at [`NOW`]: the access token, its expiry and the
    /// refresh token, as the user-token client reads them.
    fn granted(body: &str) -> (Token, Option<u64>, Option<Token>) {
        let body: Value = serde_json::from_str(body).expect("the fixture parses");
        let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_owned);
        let after = |key: &str| body.get(key).and_then(Value::as_u64).map(|secs| NOW + secs);
        let access_expires_at = after("expires_in");
        let access = Token::new(
            text("access_token").expect("the fixture has an access token"),
            access_expires_at.unwrap_or(NEVER_EXPIRES),
        );
        let refresh = text("refresh_token").map(|refresh| {
            Token::new(
                refresh,
                after("refresh_token_expires_in").unwrap_or(NEVER_EXPIRES),
            )
        });
        (access, access_expires_at, refresh)
    }

    #[test]
    fn an_expiring_pair_round_trips() {
        let (access, access_expires_at, refresh) = granted(user_token::ACCESS_TOKEN);
        let encoded = encode_parts(&access, access_expires_at, refresh.as_ref());
        let decoded = decode(encoded.expose()).expect("the entry decodes");
        assert_eq!(decoded.access, access);
        assert_eq!(decoded.access.expires_at(), NOW + 28_800);
        assert_eq!(decoded.refresh, refresh);
        assert_eq!(
            decoded.refresh.as_ref().map(Token::expires_at),
            Some(NOW + 15_897_600)
        );
    }

    #[test]
    fn a_pair_without_expiry_round_trips_with_no_refresh_token() {
        let (access, access_expires_at, refresh) = granted(user_token::ACCESS_TOKEN_NO_EXPIRY);
        assert!(access_expires_at.is_none() && refresh.is_none());
        let encoded = encode_parts(&access, access_expires_at, refresh.as_ref());
        let json: Value = serde_json::from_slice(encoded.expose()).unwrap();
        for key in ["access_expires_at", "refresh", "refresh_expires_at"] {
            assert_eq!(json.get(key), Some(&Value::Null), "{key}");
        }
        let decoded = decode(encoded.expose()).expect("the entry decodes");
        assert_eq!(decoded.access, access);
        assert_eq!(decoded.access.expires_at(), NEVER_EXPIRES);
        assert!(decoded.refresh.is_none());
    }

    #[test]
    fn an_entry_that_holds_no_pair_does_not_decode() {
        for bytes in [&b"not json"[..], b"{}", br#"{"access": 7}"#] {
            assert!(
                decode(bytes).is_none(),
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn no_debug_output_shows_a_token() {
        let (access, access_expires_at, refresh) = granted(user_token::ACCESS_TOKEN);
        let encoded = encode_parts(&access, access_expires_at, refresh.as_ref());
        let decoded = decode(encoded.expose()).unwrap();
        let shown = format!("{decoded:?} {encoded:?}");
        assert!(!shown.contains(access.expose()), "{shown}");
        assert!(
            !shown.contains(refresh.as_ref().unwrap().expose()),
            "{shown}"
        );
    }
}
