//! The envoy's granted permissions per repository (design #634 §9 input 6), read with the
//! person's user token and cached per envoy installation in Postgres.
//!
//! - **Reads.** On a miss, [`AppGrants::granted`] notes the drop epoch, lists the installations
//!   the person's user token reaches (`GET /user/installations`), keeps those of the envoy's App
//!   id, and reads each one's repositories (`GET /user/installations/{id}/repositories`). An
//!   installation whose repositories answer 404 or 403 is refused: the store removes it without
//!   raising the epoch.
//! - **The drop epoch.** The store writes only while the epoch is the one the fill noted, so a
//!   drop on an installation event or a write's refusal always wins over a fill that read before
//!   it ([`auth_store::app_grants`]). A fill whose store was voided still answers from what it
//!   read, and the next call reads again.
//! - **Freshness.** An installation and each of its repository rows are fresh for
//!   [`APP_GRANTS_TTL`], and an answer needs both. No negative entry is kept: a repository no
//!   fresh row holds is read again on each call.
//! - **The grants.** Each `read` and `write` entry becomes that permission, joined with
//!   [`Permissions::and`]; any other level is skipped, so that permission counts as not granted
//!   and the rest stand. A suspended installation grants nothing.
//!
//! No error, log or `Debug` output carries a token.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_domain::ids::GitHubUserId;
use mintswarm_github::{Permissions, ReadError, Token, UserInstallation, UserInstallationReads};

use crate::auth_service::Clock;
use crate::auth_store::app_grants::{self, Filled, Grant};
use crate::auth_store::{AuthStoreError, repo_roles};
use crate::ext::PgTx;

/// How long an installation's grants and each of its repository rows stay fresh: 10 minutes,
/// which bounds how stale a drop that failed, or a change no webhook announced, leaves them.
pub const APP_GRANTS_TTL: Duration = Duration::from_secs(10 * 60);

/// A user-token read's future.
pub type InstallationRead<'a, T> = Pin<Box<dyn Future<Output = Result<T, ReadError>> + Send + 'a>>;

/// The user-token reads of the installations a person reaches.
pub trait InstallationReads: Send + Sync {
    /// The installations `token`'s person reaches, with their grants.
    fn list<'a>(&'a self, token: &'a Token) -> InstallationRead<'a, Vec<UserInstallation>>;

    /// The full names of installation `id`'s repositories that `token`'s person reaches.
    fn repositories<'a>(&'a self, token: &'a Token, id: u64) -> InstallationRead<'a, Vec<String>>;
}

impl InstallationReads for UserInstallationReads {
    fn list<'a>(&'a self, token: &'a Token) -> InstallationRead<'a, Vec<UserInstallation>> {
        Box::pin(UserInstallationReads::list(self, token))
    }

    fn repositories<'a>(&'a self, token: &'a Token, id: u64) -> InstallationRead<'a, Vec<String>> {
        Box::pin(UserInstallationReads::repositories(self, token, id))
    }
}

/// Why the grants could not be given.
#[derive(Debug, thiserror::Error)]
pub enum GrantsError {
    /// The cache's tables could not be read or written.
    #[error("the grants cache failed")]
    Store(#[source] AuthStoreError),
    /// A user-token read of the installations failed.
    #[error("the installations read failed")]
    Read(#[source] ReadError),
}

/// The envoy's grants cache: the `app_grants` tables on `pool`, filled through `reads` with a
/// person's user token, for the envoy's App id.
#[derive(Clone)]
pub struct AppGrants {
    pool: Pool,
    reads: Arc<dyn InstallationReads>,
    app_id: u64,
    ttl: Duration,
    clock: Clock,
}

impl fmt::Debug for AppGrants {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppGrants")
            .field("app_id", &self.app_id)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl AppGrants {
    /// The cache on `pool`, reading misses through `reads`, for the envoy's App `app_id`
    /// (`apps.sign-in.id`), fresh for [`APP_GRANTS_TTL`] on `clock`.
    pub fn new(pool: Pool, reads: Arc<dyn InstallationReads>, app_id: u64, clock: Clock) -> Self {
        Self {
            pool,
            reads,
            app_id,
            ttl: APP_GRANTS_TTL,
            clock,
        }
    }

    /// The cache with `ttl` in place of [`APP_GRANTS_TTL`].
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// What the envoy's installations covering `repository` were granted, read with `token` on
    /// a miss; `None` when no envoy installation covers it. A suspended installation grants
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`GrantsError::Store`] when the cache fails, and [`GrantsError::Read`] when a read other
    /// than a refused repositories read fails.
    pub async fn granted(
        &self,
        repository: &str,
        token: &Token,
    ) -> Result<Option<Permissions>, GrantsError> {
        let repository = repository.to_ascii_lowercase();
        let now = (self.clock)();
        let since = now.checked_sub(self.ttl).unwrap_or(SystemTime::UNIX_EPOCH);
        let (cached, epoch) = self.cached(&repository, since).await?;
        if !cached.is_empty() {
            return Ok(Some(union(&cached)));
        }
        let (filled, refused) = self.fill(token).await?;
        let wrote = self
            .store(&filled, &refused, epoch, (self.clock)())
            .await
            .map_err(GrantsError::Store)?;
        if !wrote {
            tracing::debug!("a grants fill read before a drop, and stored nothing");
        }
        let covering: Vec<Grant> = filled
            .into_iter()
            .filter(|filled| {
                filled
                    .repositories
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&repository))
            })
            .map(|filled| filled.grant)
            .collect();
        Ok((!covering.is_empty()).then(|| union(&covering)))
    }

    /// Drops the grants of every installation covering `repository` and `user`'s RepoRole entry
    /// on it, for a write GitHub refused with 403 or 404: GitHub's answer wins (N8).
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the transaction fails; nothing is dropped then.
    pub async fn refused(
        &self,
        repository: &str,
        user: &GitHubUserId,
    ) -> Result<(), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        let dropped = async {
            app_grants::drop_repository(&tx, repository).await?;
            repo_roles::invalidate(&tx, repository, user).await?;
            Ok::<_, AuthStoreError>(())
        }
        .await;
        finish(tx, dropped).await
    }

    /// Drops installation `installation`'s grants, for its R14 installation events.
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the transaction fails; nothing is dropped then.
    pub async fn drop_installation(&self, installation: u64) -> Result<(), AuthStoreError> {
        drop_installation(&self.pool, installation).await
    }

    /// The fresh grants covering `repository` since `since`, and the epoch noted before them.
    async fn cached(
        &self,
        repository: &str,
        since: SystemTime,
    ) -> Result<(Vec<Grant>, i64), GrantsError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|error| GrantsError::Store(AuthStoreError::Tx(error)))?;
        let read = async {
            let epoch = app_grants::epoch(&tx).await?;
            let grants = app_grants::for_repository(&tx, repository, since).await?;
            Ok::<_, AuthStoreError>((grants, epoch))
        }
        .await;
        roll_back(tx).await;
        read.map_err(GrantsError::Store)
    }

    /// Reads the envoy's installations `token` reaches and their repositories, giving those read
    /// and the ids of those whose repositories GitHub refused.
    async fn fill(&self, token: &Token) -> Result<(Vec<Filled>, Vec<u64>), GrantsError> {
        let installations = self.reads.list(token).await.map_err(GrantsError::Read)?;
        let mut filled = Vec::new();
        let mut refused = Vec::new();
        for installation in installations
            .into_iter()
            .filter(|installation| installation.app_id == self.app_id)
        {
            match self.reads.repositories(token, installation.id).await {
                Ok(repositories) => filled.push(Filled {
                    grant: Grant {
                        installation: installation.id,
                        app_id: installation.app_id,
                        suspended: installation.suspended,
                        permissions: installation.permissions,
                    },
                    repositories,
                }),
                Err(ReadError::NotFound { .. } | ReadError::Status { status: 403, .. }) => {
                    refused.push(installation.id);
                }
                Err(error) => return Err(GrantsError::Read(error)),
            }
        }
        Ok((filled, refused))
    }

    /// Stores a fill under `epoch`, in one transaction; whether it wrote.
    async fn store(
        &self,
        filled: &[Filled],
        refused: &[u64],
        epoch: i64,
        at: SystemTime,
    ) -> Result<bool, AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        match app_grants::store(&tx, filled, refused, epoch, at).await {
            Ok(true) => {
                tx.commit().await.map_err(AuthStoreError::Tx)?;
                Ok(true)
            }
            Ok(false) => {
                roll_back(tx).await;
                Ok(false)
            }
            Err(error) => {
                roll_back(tx).await;
                Err(error)
            }
        }
    }
}

/// Drops installation `installation`'s grants on `pool`, raising the drop epoch first, in one
/// transaction: what ingest awaits for an installation's R14 events.
///
/// # Errors
///
/// [`AuthStoreError`] when the transaction fails; nothing is dropped then.
pub async fn drop_installation(pool: &Pool, installation: u64) -> Result<(), AuthStoreError> {
    let tx = PgTx::begin(pool).await.map_err(AuthStoreError::Tx)?;
    let dropped = app_grants::drop_installation(&tx, installation)
        .await
        .map(|_| ());
    finish(tx, dropped).await
}

/// Commits `tx` after `result` succeeded, and rolls it back otherwise.
async fn finish(tx: PgTx, result: Result<(), AuthStoreError>) -> Result<(), AuthStoreError> {
    match result {
        Ok(()) => tx.commit().await.map_err(AuthStoreError::Tx),
        Err(error) => {
            roll_back(tx).await;
            Err(error)
        }
    }
}

/// Rolls `tx` back, logging a failure: it wrote nothing to keep, or failed, and a failed
/// rollback closes its connection.
async fn roll_back(tx: PgTx) {
    if let Err(error) = tx.rollback().await {
        tracing::warn!(error = %error, "a grants cache transaction did not roll back");
    }
}

/// The permissions of the installations `grants` that are not suspended, joined.
fn union(grants: &[Grant]) -> Permissions {
    grants
        .iter()
        .filter(|grant| !grant.suspended)
        .fold(Permissions::default(), |joined, grant| {
            joined.and(permissions(&grant.permissions))
        })
}

/// The permissions `granted` names at `read` or `write`; any other level is skipped.
pub fn permissions(granted: &BTreeMap<String, String>) -> Permissions {
    granted.iter().fold(
        Permissions::default(),
        |joined, (name, level)| match level.as_str() {
            "read" => joined.and(Permissions::read([name.as_str()])),
            "write" => joined.and(Permissions::write([name.as_str()])),
            _ => joined,
        },
    )
}
