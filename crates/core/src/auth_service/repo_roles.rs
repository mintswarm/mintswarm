//! The RepoRole cache (design #634, §7.2): a GitHub user's role on each served repository, kept
//! in the plane's `repo_roles` table for [`REPO_ROLE_TTL`] and read again on a miss.
//!
//! - **Shared.** The entries live in Postgres, so every plane instance reads the same ones and an
//!   invalidation reaches them all.
//! - **Reads.** A miss is read through a [`RoleReader`], outside any transaction. The plane's
//!   reader is [`KeeperRoleReader`], which mints the keeper's limited installation token with
//!   metadata read only and reads `collaborators/{login}/permission`.
//! - **Invalidation.** [`RepoRoleCache::invalidate`] drops one (repository, user) entry, so the
//!   next admission reads that role again. A caller inside its own transaction uses
//!   [`auth_store::repo_roles::invalidate`](crate::auth_store::repo_roles::invalidate) instead.
//!
//! No error carries a token.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_domain::ids::GitHubUserId;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::{
    ClientError, GitHubReads, Kinds, Permissions, ReadError, TokenClient, TokenError,
};

use super::check::Clock;
use crate::auth_store::{AuthStoreError, repo_roles};
use crate::ext::PgTx;

/// How long a cached role stays fresh: 60 seconds, so a dropped role ends a role-admitted
/// session within a minute.
pub const REPO_ROLE_TTL: Duration = Duration::from_secs(60);

/// Why a role read failed. No case carries a token.
#[derive(Debug, thiserror::Error)]
pub enum RoleReadError {
    /// The repository is not one the reader serves.
    #[error("the repository is not served")]
    NotServed,
    /// The keeper's installation token could not be minted.
    #[error("the role read's token could not be minted")]
    Token(#[source] TokenError),
    /// GitHub's permission read failed.
    #[error("the role read failed")]
    Read(#[source] ReadError),
}

/// A role read's future.
pub type RoleRead<'a> = Pin<Box<dyn Future<Output = Result<RepoRole, RoleReadError>> + Send + 'a>>;

/// Reads a GitHub user's role on a served repository.
pub trait RoleReader: Send + Sync {
    /// The role of the GitHub user `user`, whose login was `login`, on `repository`,
    /// `owner/name`. A login that names another account now gives that user no access.
    fn read_role<'a>(
        &'a self,
        repository: &'a str,
        login: &'a Login,
        user: &'a GitHubUserId,
    ) -> RoleRead<'a>;
}

/// The plane's [`RoleReader`]: the keeper's limited token client, minting metadata read only,
/// and one [`GitHubReads`] per served repository, built at start.
pub struct KeeperRoleReader {
    tokens: Arc<TokenClient>,
    reads: BTreeMap<String, (String, String, GitHubReads)>,
}

impl fmt::Debug for KeeperRoleReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeeperRoleReader")
            .field("served", &self.reads.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl KeeperRoleReader {
    /// The permissions a role read's token asks for: metadata read, inside the plane set.
    pub fn permissions() -> Permissions {
        Permissions::read(["metadata"])
    }

    /// A reader on the API at `api_base` minting with `tokens`, for each of `repositories`,
    /// `owner/name`, compared ignoring ASCII case.
    ///
    /// # Errors
    ///
    /// [`ClientError`] when a repository's name is not one GitHub accepts, or the client cannot
    /// be built.
    pub fn new(
        api_base: &str,
        tokens: Arc<TokenClient>,
        repositories: impl IntoIterator<Item = String>,
    ) -> Result<Self, ClientError> {
        let mut reads = BTreeMap::new();
        for repository in repositories {
            let key = repository.to_ascii_lowercase();
            if reads.contains_key(&key) {
                continue;
            }
            let Some((owner, name)) = repository.split_once('/') else {
                return Err(ClientError::InvalidName {
                    what: "repository",
                    value: repository,
                });
            };
            let client = GitHubReads::new(
                api_base,
                owner,
                name,
                Kinds::issue_types([]),
                Vec::new(),
                Login(String::new()),
            )?;
            reads.insert(key, (owner.to_owned(), name.to_owned(), client));
        }
        Ok(Self { tokens, reads })
    }

    /// The reader with every repository's reads retrying with `policy`.
    #[must_use]
    pub fn with_retry(mut self, policy: mintswarm_github::RetryPolicy) -> Self {
        self.reads = self
            .reads
            .into_iter()
            .map(|(key, (owner, name, reads))| (key, (owner, name, reads.with_retry(policy))))
            .collect();
        self
    }

    /// The served repositories, in ASCII lower case.
    pub fn served(&self) -> Vec<String> {
        self.reads.keys().cloned().collect()
    }
}

impl RoleReader for KeeperRoleReader {
    /// Reads `collaborators/{login}/permission`, and gives [`RepoRole::NoAccess`] unless the
    /// reply names `user` by its numeric id: a login GitHub freed after a rename may name
    /// another account now, whose role is not `user`'s.
    fn read_role<'a>(
        &'a self,
        repository: &'a str,
        login: &'a Login,
        user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        Box::pin(async move {
            let (owner, name, reads) = self
                .reads
                .get(&repository.to_ascii_lowercase())
                .ok_or(RoleReadError::NotServed)?;
            let token = self
                .tokens
                .token(owner, name, &Self::permissions())
                .await
                .map_err(RoleReadError::Token)?;
            let (role, named) = reads
                .read_permission_of(&token, login)
                .await
                .map_err(RoleReadError::Read)?;
            let same_user = named
                .and_then(|named| i64::try_from(named).ok())
                .is_some_and(|named| named == user.0);
            Ok(if same_user { role } else { RepoRole::NoAccess })
        })
    }
}

/// Why a role refresh admitted no one.
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    /// A role read failed, and no role read admits.
    #[error("a role read failed")]
    Read(#[source] RoleReadError),
    /// The cache's table could not be written.
    #[error("the RepoRole cache's table failed")]
    Store(#[source] AuthStoreError),
}

/// The RepoRole cache: the `repo_roles` table on `pool`, read again through `reader` once an
/// entry is older than its TTL, for the served repositories.
#[derive(Clone)]
pub struct RepoRoleCache {
    pool: Pool,
    reader: Arc<dyn RoleReader>,
    served: Arc<Vec<String>>,
    ttl: Duration,
    clock: Clock,
}

impl fmt::Debug for RepoRoleCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepoRoleCache")
            .field("served", &self.served)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl RepoRoleCache {
    /// The cache on `pool`, reading misses through `reader`, for `served`, each `owner/name`,
    /// with [`REPO_ROLE_TTL`] and time from `clock`.
    pub fn new(pool: Pool, reader: Arc<dyn RoleReader>, served: Vec<String>, clock: Clock) -> Self {
        let mut served: Vec<String> = served
            .into_iter()
            .map(|repository| repository.to_ascii_lowercase())
            .collect();
        served.sort();
        served.dedup();
        Self {
            pool,
            reader,
            served: Arc::new(served),
            ttl: REPO_ROLE_TTL,
            clock,
        }
    }

    /// The cache with `ttl` in place of [`REPO_ROLE_TTL`].
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// The served repositories, in ASCII lower case.
    pub fn served(&self) -> &[String] {
        &self.served
    }

    /// The entries of `user` still fresh at `now`, read in `tx`.
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the read fails.
    pub async fn cached(
        &self,
        tx: &PgTx,
        user: &GitHubUserId,
        now: SystemTime,
    ) -> Result<Vec<(String, RepoRole)>, AuthStoreError> {
        let since = now.checked_sub(self.ttl).unwrap_or(SystemTime::UNIX_EPOCH);
        repo_roles::fresh_for_user(tx, user, &self.served, since).await
    }

    /// The entries of `user` still fresh at `now`, read in a transaction of the cache's own.
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the read fails.
    pub async fn fresh(
        &self,
        user: &GitHubUserId,
        now: SystemTime,
    ) -> Result<Vec<(String, RepoRole)>, AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        let cached = self.cached(&tx, user, now).await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        cached
    }

    /// The served repositories without a fresh entry among `cached`.
    pub fn missing(&self, cached: &[(String, RepoRole)]) -> Vec<String> {
        self.served
            .iter()
            .filter(|repository| !cached.iter().any(|(cached, _)| cached == *repository))
            .cloned()
            .collect()
    }

    /// Reads the role of `login`, user `user`, on each of `missing` outside any transaction,
    /// stopping at the first that meets `threshold`, and stores what it read. True when a role
    /// read meets the threshold.
    ///
    /// # Errors
    ///
    /// [`RefreshError::Read`] when a read failed and none meets the threshold, and
    /// [`RefreshError::Store`] when what was read cannot be stored.
    pub async fn refresh(
        &self,
        user: &GitHubUserId,
        login: &Login,
        missing: &[String],
        threshold: RepoRole,
    ) -> Result<bool, RefreshError> {
        let mut read = Vec::new();
        let mut failed = None;
        let mut admitted = false;
        for repository in missing {
            match self.reader.read_role(repository, login, user).await {
                Ok(role) => {
                    read.push((repository.clone(), role, (self.clock)()));
                    if meets(role, threshold) {
                        admitted = true;
                        break;
                    }
                }
                Err(error) => {
                    tracing::warn!(repository, error = %error, "a role read failed");
                    failed.get_or_insert(error);
                }
            }
        }
        if !read.is_empty() {
            self.store(user, &read).await.map_err(RefreshError::Store)?;
        }
        match failed {
            Some(error) if !admitted => Err(RefreshError::Read(error)),
            _ => Ok(admitted),
        }
    }

    /// The role of `login`, user `user`, on `repository`: the cached entry while it is fresh,
    /// and otherwise one read outside any transaction, stored, and returned.
    ///
    /// # Errors
    ///
    /// [`RefreshError::Store`] when the cache cannot be read or written, and
    /// [`RefreshError::Read`] when the role read fails.
    pub async fn role(
        &self,
        user: &GitHubUserId,
        login: &Login,
        repository: &str,
    ) -> Result<RepoRole, RefreshError> {
        let repository = repository.to_ascii_lowercase();
        let now = (self.clock)();
        let since = now.checked_sub(self.ttl).unwrap_or(SystemTime::UNIX_EPOCH);
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|error| RefreshError::Store(AuthStoreError::Tx(error)))?;
        let cached =
            repo_roles::fresh_for_user(&tx, user, std::slice::from_ref(&repository), since).await;
        if let Err(error) = tx.rollback().await {
            tracing::warn!(error = %error, "a role read's transaction did not roll back");
        }
        if let Some((_, role)) = cached.map_err(RefreshError::Store)?.into_iter().next() {
            return Ok(role);
        }
        let role = self
            .reader
            .read_role(&repository, login, user)
            .await
            .map_err(RefreshError::Read)?;
        self.store(user, &[(repository, role, (self.clock)())])
            .await
            .map_err(RefreshError::Store)?;
        Ok(role)
    }

    /// Drops the entry of `repository` and `user`, so the next admission reads that role again;
    /// false when there was none.
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the delete fails.
    pub async fn invalidate(
        &self,
        repository: &str,
        user: &GitHubUserId,
    ) -> Result<bool, AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        match repo_roles::invalidate(&tx, repository, user).await {
            Ok(dropped) => {
                tx.commit().await.map_err(AuthStoreError::Tx)?;
                Ok(dropped)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    /// Stores the roles `read` of `user`, in one transaction.
    async fn store(
        &self,
        user: &GitHubUserId,
        read: &[(String, RepoRole, SystemTime)],
    ) -> Result<(), AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        for (repository, role, at) in read {
            if let Err(error) = repo_roles::upsert(&tx, repository, user, *role, *at).await {
                let _ = tx.rollback().await;
                return Err(error);
            }
        }
        tx.commit().await.map_err(AuthStoreError::Tx)
    }
}

/// Whether `role` is `threshold` or above, as [`RepoRole::at_least`] orders them.
pub(super) fn meets(role: RepoRole, threshold: RepoRole) -> bool {
    role.at_least(threshold)
}
