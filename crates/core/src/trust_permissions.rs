//! The collaborator permission cache of intake trust (#911): a person's permission on a
//! project's tracker, kept in the plane's `trust_permissions` table for
//! [`TRUST_PERMISSION_TTL`] and read again on a miss.
//!
//! - **Keys.** An entry is keyed by the project, the tracker key and the login, in ASCII lower
//!   case, so two projects whose trackers share a key keep their own entries.
//! - **Reads.** A miss is read through a [`TrackerPermissionReader`], outside any transaction.
//!   The plane's reader is [`InstallationPermissionReader`], which mints a metadata-read token
//!   from the tracker's own installation and reads `collaborators/{login}/permission`.
//! - **Outcomes.** A 404 is stored as [`RepoRole::NoAccess`]. A failed read, a token that cannot
//!   be minted among them, gives an unknown permission and stores nothing, and so does a table
//!   that cannot be read. A good read whose entry cannot be written is still returned.
//! - **Shared.** The entries live in Postgres, so every plane instance reads the same ones, and a
//!   tracker's deletion deletes its entries.
//!
//! - **Sources.** A [`PermissionSource`] answers a permission, or unknown; the cache is the
//!   plane's. [`TrackerRoles`] asks one source on one project's tracker, and the [`TrustRule`]
//!   judges intake trust with the roles it gives.
//!
//! No error carries a token.

mod rule;
#[cfg(test)]
mod rule_test;
mod store;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::Tracker;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::{
    ClientError, GitHubReads, Kinds, Permissions, ReadError, RetryPolicy, TokenClient, TokenError,
};

pub use rule::{Judgement, Roles, TrustRule};
pub use store::PermissionStoreError;
pub(crate) use store::{permission_name, permission_named};

use crate::auth_service::Clock;
use crate::ext::PgTx;

/// How long a cached permission stays fresh: 15 minutes.
pub const TRUST_PERMISSION_TTL: Duration = Duration::from_secs(15 * 60);

/// Why a permission read failed. No case carries a token.
#[derive(Debug, thiserror::Error)]
pub enum PermissionReadError {
    /// The tracker names no installation to mint from.
    #[error("the tracker names no installation")]
    NoInstallation,
    /// The tracker's locator is not a repository GitHub accepts, `owner/name`, or the client
    /// cannot be built.
    #[error("the tracker's reads client could not be built")]
    Client(#[source] ClientError),
    /// The tracker's installation token could not be minted.
    #[error("the permission read's token could not be minted")]
    Token(#[source] TokenError),
    /// GitHub's permission read failed.
    #[error("the permission read failed")]
    Read(#[source] ReadError),
}

/// A permission read's future.
pub type PermissionRead<'a> =
    Pin<Box<dyn Future<Output = Result<RepoRole, PermissionReadError>> + Send + 'a>>;

/// Reads a person's permission on a tracker.
pub trait TrackerPermissionReader: Send + Sync {
    /// The permission of `login` on `tracker`; a 404 is [`RepoRole::NoAccess`].
    fn read_permission<'a>(&'a self, tracker: &'a Tracker, login: &'a Login) -> PermissionRead<'a>;
}

/// The plane's [`TrackerPermissionReader`]: it mints a metadata-read token from the tracker's
/// installation, by its id, and reads the tracker repository's collaborator permission.
pub struct InstallationPermissionReader {
    api_base: String,
    tokens: Arc<TokenClient>,
    retry: Option<RetryPolicy>,
}

impl fmt::Debug for InstallationPermissionReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstallationPermissionReader")
            .field("api_base", &self.api_base)
            .finish_non_exhaustive()
    }
}

impl InstallationPermissionReader {
    /// The permissions a permission read's token asks for: metadata read.
    pub fn permissions() -> Permissions {
        Permissions::read(["metadata"])
    }

    /// A reader on the API at `api_base`, minting with `tokens`.
    pub fn new(api_base: &str, tokens: Arc<TokenClient>) -> Self {
        Self {
            api_base: api_base.to_owned(),
            tokens,
            retry: None,
        }
    }

    /// The reader with its permission reads retrying with `policy`.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }
}

impl TrackerPermissionReader for InstallationPermissionReader {
    /// Refuses a tracker without an installation before any request, then mints from that
    /// installation for the tracker's repository and reads `login`'s permission there.
    fn read_permission<'a>(&'a self, tracker: &'a Tracker, login: &'a Login) -> PermissionRead<'a> {
        Box::pin(async move {
            let installation = tracker
                .installation_id
                .as_ref()
                .ok_or(PermissionReadError::NoInstallation)?;
            let Some((owner, name)) = tracker.locator.split_once('/') else {
                return Err(PermissionReadError::Client(ClientError::InvalidName {
                    what: "repository",
                    value: tracker.locator.clone(),
                }));
            };
            let mut reads = GitHubReads::new(
                &self.api_base,
                owner,
                name,
                Kinds::issue_types([]),
                Vec::new(),
                Login(String::new()),
            )
            .map_err(PermissionReadError::Client)?;
            if let Some(policy) = self.retry {
                reads = reads.with_retry(policy);
            }
            let token = self
                .tokens
                .token_for_installation(installation, owner, name, &Self::permissions())
                .await
                .map_err(PermissionReadError::Token)?;
            let (permission, _) = reads
                .read_permission_of(&token, login)
                .await
                .map_err(PermissionReadError::Read)?;
            Ok(permission)
        })
    }
}

/// A permission lookup's future: the permission, or `None` when it is unknown.
pub type PermissionLookup<'a> = Pin<Box<dyn Future<Output = Option<RepoRole>> + Send + 'a>>;

/// Where intake trust reads a person's permission on a project's tracker from.
pub trait PermissionSource: Send + Sync {
    /// The permission of `login` on `project`'s `tracker`, `None` when it is unknown.
    fn permission<'a>(
        &'a self,
        project: &'a ProjectId,
        tracker: &'a Tracker,
        login: &'a Login,
    ) -> PermissionLookup<'a>;
}

/// The permissions of logins on one tracker of one project, read from a [`PermissionSource`].
#[derive(Clone)]
pub struct TrackerRoles {
    /// Where the permissions are read.
    pub source: Arc<dyn PermissionSource>,
    /// The project.
    pub project: ProjectId,
    /// The project's tracker.
    pub tracker: Tracker,
}

impl fmt::Debug for TrackerRoles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackerRoles")
            .field("project", &self.project)
            .field("tracker", &self.tracker.tracker_key)
            .finish_non_exhaustive()
    }
}

impl TrackerRoles {
    /// The permission of `login` on the tracker, `None` when it is unknown.
    pub async fn role(&self, login: &Login) -> Option<RepoRole> {
        self.source
            .permission(&self.project, &self.tracker, login)
            .await
    }
}

/// The collaborator permission cache: the `trust_permissions` table on `pool`, read again
/// through `reader` once an entry is older than its TTL.
#[derive(Clone)]
pub struct TrustPermissionCache {
    pool: Pool,
    reader: Arc<dyn TrackerPermissionReader>,
    ttl: Duration,
    clock: Clock,
}

impl fmt::Debug for TrustPermissionCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustPermissionCache")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl TrustPermissionCache {
    /// The cache on `pool`, reading misses through `reader`, with [`TRUST_PERMISSION_TTL`] and
    /// time from `clock`.
    pub fn new(pool: Pool, reader: Arc<dyn TrackerPermissionReader>, clock: Clock) -> Self {
        Self {
            pool,
            reader,
            ttl: TRUST_PERMISSION_TTL,
            clock,
        }
    }

    /// The cache with `ttl` in place of [`TRUST_PERMISSION_TTL`].
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// The permission of `login` on `project`'s `tracker`: the stored entry while it is fresh,
    /// and otherwise one read outside any transaction, stored, and returned. `None` is unknown:
    /// the table could not be read, or the read failed, and nothing is stored. A good read whose
    /// entry cannot be stored is returned all the same.
    pub async fn permission(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        login: &Login,
    ) -> Option<RepoRole> {
        let now = (self.clock)();
        let since = now.checked_sub(self.ttl).unwrap_or(SystemTime::UNIX_EPOCH);
        match self.cached(project, tracker, login, since).await {
            Ok(Some(permission)) => return Some(permission),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    project = %project.0,
                    tracker = %tracker.tracker_key,
                    error = %error,
                    "the collaborator permission cache could not be read"
                );
                return None;
            }
        }
        let permission = match self.reader.read_permission(tracker, login).await {
            Ok(permission) => permission,
            Err(error) => {
                tracing::warn!(
                    project = %project.0,
                    tracker = %tracker.tracker_key,
                    error = %error,
                    "a collaborator permission read failed"
                );
                return None;
            }
        };
        if let Err(error) = self
            .store(project, tracker, login, permission, (self.clock)())
            .await
        {
            tracing::warn!(
                project = %project.0,
                tracker = %tracker.tracker_key,
                error = %error,
                "a collaborator permission read could not be stored"
            );
        }
        Some(permission)
    }

    /// The entry of `login` on `project`'s `tracker` read after `since`, in a transaction it
    /// rolls back.
    async fn cached(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        login: &Login,
        since: SystemTime,
    ) -> Result<Option<RepoRole>, PermissionStoreError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(PermissionStoreError::Tx)?;
        let cached = store::fresh(&tx, project, &tracker.tracker_key, login, since).await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        cached
    }

    /// Stores `permission` of `login` on `project`'s `tracker`, read at `read_at`.
    async fn store(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        login: &Login,
        permission: RepoRole,
        read_at: SystemTime,
    ) -> Result<(), PermissionStoreError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(PermissionStoreError::Tx)?;
        if let Err(error) = store::upsert(
            &tx,
            project,
            &tracker.tracker_key,
            login,
            permission,
            read_at,
        )
        .await
        {
            let _ = tx.rollback().await;
            return Err(error);
        }
        tx.commit().await.map_err(PermissionStoreError::Tx)
    }
}

impl PermissionSource for TrustPermissionCache {
    /// [`TrustPermissionCache::permission`].
    fn permission<'a>(
        &'a self,
        project: &'a ProjectId,
        tracker: &'a Tracker,
        login: &'a Login,
    ) -> PermissionLookup<'a> {
        Box::pin(TrustPermissionCache::permission(
            self, project, tracker, login,
        ))
    }
}
