//! The membership hook (design #634 §6, §9, R15): what a membership or collaborator delivery to
//! the envoy's webhook does to sessions and to the RepoRole cache, through the ingest hook
//! [`MembershipChanges::hook`].
//!
//! - **A removal.** An `organization` `member_removed` delivery revokes every unrevoked session
//!   of that GitHub user that the organisation admitted, comparing the organisation's name
//!   ignoring ASCII case. Its open streams end at their next session check.
//! - **The drops.** Every change drops the RepoRole entries it names, on served repositories
//!   only: a person's entries on the organisation's served repositories for an organisation or
//!   team membership change, a collaborator's entry on its repository, every entry of a
//!   repository a team's access changed on, and every entry of the organisation's served
//!   repositories for a team changed across it.
//! - **The events.** One `availability.role_changed` is appended for each served repository the
//!   change affects, in the transaction of the revocation and the drops, the watch log's lock
//!   taken last. A change that affects no served repository and revokes nothing opens no
//!   transaction.
//!
//! A served repository belongs to an organisation when its owner equals the organisation's
//! login ignoring ASCII case. A redelivery runs it all again: earlier revocations are kept, and
//! the events are appended again.

use std::time::SystemTime;

use deadpool_postgres::Pool;
use mintswarm_domain::ids::GitHubUserId;

use crate::auth_store::{AuthStoreError, repo_roles, sessions};
use crate::ext::PgTx;
use crate::watch::{MembershipChange, MembershipChanged, role_changed};

/// What one membership change did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MembershipEffects {
    /// How many sessions it revoked.
    pub revoked: u64,
    /// How many RepoRole entries it dropped.
    pub dropped: u64,
    /// The served repositories it appended `availability.role_changed` for, in ASCII lower
    /// case, in order.
    pub repositories: Vec<String>,
}

/// The membership hook over the served repositories.
#[derive(Debug, Clone)]
pub struct MembershipChanges {
    served: Vec<String>,
}

/// What a change does, by the served repositories it affects.
enum Plan {
    /// Revoke the user's sessions the organisation admitted, if any, and drop the user's
    /// entries on the repositories.
    User {
        user: GitHubUserId,
        revoke: Option<String>,
        repositories: Vec<String>,
    },
    /// Drop every entry of the repositories.
    Repositories(Vec<String>),
}

impl MembershipChanges {
    /// The hook over `served`, the served repositories, `owner/name`, kept in ASCII lower case,
    /// sorted and without repeats.
    pub fn new(served: impl IntoIterator<Item = String>) -> Self {
        let mut served: Vec<String> = served
            .into_iter()
            .map(|repository| repository.to_ascii_lowercase())
            .collect();
        served.sort();
        served.dedup();
        Self { served }
    }

    /// The served repositories, in ASCII lower case, sorted.
    pub fn served(&self) -> &[String] {
        &self.served
    }

    /// Applies `change` at `at` on `pool`, as the module doc says, in one transaction.
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the transaction or one of its statements fails; nothing is then
    /// committed.
    pub async fn apply(
        &self,
        pool: &Pool,
        change: &MembershipChange,
        at: SystemTime,
    ) -> Result<MembershipEffects, AuthStoreError> {
        let Some(plan) = self.plan(change) else {
            return Ok(MembershipEffects::default());
        };
        let repositories = match &plan {
            Plan::User {
                revoke: None,
                repositories,
                ..
            }
            | Plan::Repositories(repositories)
                if repositories.is_empty() =>
            {
                return Ok(MembershipEffects::default());
            }
            Plan::User { repositories, .. } | Plan::Repositories(repositories) => {
                repositories.clone()
            }
        };
        let tx = PgTx::begin(pool).await.map_err(AuthStoreError::Tx)?;
        let applied = async {
            let mut effects = MembershipEffects::default();
            match &plan {
                Plan::User {
                    user,
                    revoke,
                    repositories,
                } => {
                    if let Some(organisation) = revoke {
                        effects.revoked =
                            sessions::revoke_member_of(&tx, user, organisation, at).await?;
                    }
                    if !repositories.is_empty() {
                        effects.dropped =
                            repo_roles::drop_for_user(&tx, user, repositories).await?;
                    }
                }
                Plan::Repositories(repositories) => {
                    effects.dropped = repo_roles::drop_repositories(&tx, repositories).await?;
                }
            }
            for repository in &repositories {
                role_changed::append(&tx, repository, at).await?;
            }
            effects.repositories = repositories;
            Ok::<_, AuthStoreError>(effects)
        }
        .await;
        match applied {
            Ok(effects) => {
                tx.commit().await.map_err(AuthStoreError::Tx)?;
                Ok(effects)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    /// The ingest hook that applies each change on `pool` at the wall-clock now. A failure is
    /// the error's text, which ingest retries and then logs.
    pub fn hook(self, pool: Pool) -> MembershipChanged {
        let changes = std::sync::Arc::new(self);
        std::sync::Arc::new(move |change| {
            let changes = std::sync::Arc::clone(&changes);
            let pool = pool.clone();
            Box::pin(async move {
                changes
                    .apply(&pool, &change, SystemTime::now())
                    .await
                    .map(|_| ())
                    .map_err(|error| crate::watch::chain(&error))
            })
        })
    }

    /// What `change` does here; `None` for a user id outside `i64`.
    fn plan(&self, change: &MembershipChange) -> Option<Plan> {
        let user = |user: u64| i64::try_from(user).ok().map(GitHubUserId);
        Some(match change {
            MembershipChange::OrganisationRemoval {
                organisation,
                user: id,
            } => Plan::User {
                user: user(*id)?,
                revoke: Some(organisation.clone()),
                repositories: self.owned_by(organisation),
            },
            MembershipChange::OrganisationMember {
                organisation,
                user: id,
            } => Plan::User {
                user: user(*id)?,
                revoke: None,
                repositories: self.owned_by(organisation),
            },
            MembershipChange::Collaborator {
                repository,
                user: id,
            } => Plan::User {
                user: user(*id)?,
                revoke: None,
                repositories: self.served_as(repository),
            },
            MembershipChange::Repository { repository } => {
                Plan::Repositories(self.served_as(repository))
            }
            MembershipChange::Organisation { organisation } => {
                Plan::Repositories(self.owned_by(organisation))
            }
        })
    }

    /// The served repositories `organisation` owns, ignoring ASCII case.
    fn owned_by(&self, organisation: &str) -> Vec<String> {
        self.served
            .iter()
            .filter(|repository| {
                repository
                    .split_once('/')
                    .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(organisation))
            })
            .cloned()
            .collect()
    }

    /// `repository` in ASCII lower case when it is served, alone, and nothing otherwise.
    fn served_as(&self, repository: &str) -> Vec<String> {
        let lowered = repository.to_ascii_lowercase();
        if self.served.binary_search(&lowered).is_ok() {
            vec![lowered]
        } else {
            Vec::new()
        }
    }
}
