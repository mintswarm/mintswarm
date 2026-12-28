//! The RepoRole cache's entries, in `repo_roles`: a GitHub user's role on a served repository,
//! keyed by the repository, in ASCII lower case, and the GitHub numeric user id, with the time
//! it was read.
//!
//! The role is stored as its snake_case name (`admin`, `maintain`, `write`, `triage`, `read` or
//! `no_access`); a stored name outside those is [`AuthStoreError::Corrupt`]. Every plane
//! instance reads the same entries, so [`invalidate`], [`drop_for_user`] and
//! [`drop_repositories`] drop entries for all of them.

use std::time::SystemTime;

use mintswarm_domain::ids::GitHubUserId;
use mintswarm_domain::tracker::RepoRole;

use super::AuthStoreError;
use crate::ext::PgTx;

/// The entries of user `$1` on the repositories `$2` read after `$3`.
const FRESH_FOR_USER: &str = "SELECT repository, role FROM mintswarm.repo_roles \
     WHERE github_user = $1::bigint AND repository = ANY($2::text[]) \
     AND read_at > $3::timestamptz ORDER BY repository";

/// Sets the entry of repository `$1` and user `$2` to role `$3` read at `$4`.
const UPSERT: &str = "INSERT INTO mintswarm.repo_roles (repository, github_user, role, read_at) \
     VALUES ($1::text, $2::bigint, $3::text, $4::timestamptz) \
     ON CONFLICT (repository, github_user) \
     DO UPDATE SET role = EXCLUDED.role, read_at = EXCLUDED.read_at";

/// Deletes the entry of repository `$1` and user `$2`.
const INVALIDATE: &str =
    "DELETE FROM mintswarm.repo_roles WHERE repository = $1::text AND github_user = $2::bigint";

/// Deletes the entries of user `$1` on the repositories `$2`.
const DROP_FOR_USER: &str =
    "DELETE FROM mintswarm.repo_roles WHERE github_user = $1::bigint AND repository = ANY($2::text[])";

/// Deletes every entry of the repositories `$1`.
const DROP_REPOSITORIES: &str =
    "DELETE FROM mintswarm.repo_roles WHERE repository = ANY($1::text[])";

/// The entries of `user` on `repositories` read after `since`, each repository in ASCII lower
/// case, in its order.
pub async fn fresh_for_user(
    tx: &PgTx,
    user: &GitHubUserId,
    repositories: &[String],
    since: SystemTime,
) -> Result<Vec<(String, RepoRole)>, AuthStoreError> {
    let repositories: Vec<String> = repositories
        .iter()
        .map(|repository| repository.to_ascii_lowercase())
        .collect();
    let rows = tx
        .limited()
        .query(FRESH_FOR_USER, &[&user.0, &repositories, &since])
        .await?;
    rows.iter()
        .map(|row| Ok((row.get(0), role_of(row.get(1))?)))
        .collect()
}

/// Sets the entry of `repository` and `user` to `role`, read at `read_at`.
pub async fn upsert(
    tx: &PgTx,
    repository: &str,
    user: &GitHubUserId,
    role: RepoRole,
    read_at: SystemTime,
) -> Result<(), AuthStoreError> {
    tx.limited()
        .execute(
            UPSERT,
            &[
                &repository.to_ascii_lowercase(),
                &user.0,
                &role_name(role),
                &read_at,
            ],
        )
        .await?;
    Ok(())
}

/// Deletes the entry of `repository` and `user`, so the next admission reads the role again;
/// false when there was none.
pub async fn invalidate(
    tx: &PgTx,
    repository: &str,
    user: &GitHubUserId,
) -> Result<bool, AuthStoreError> {
    Ok(tx
        .limited()
        .execute(INVALIDATE, &[&repository.to_ascii_lowercase(), &user.0])
        .await?
        == 1)
}

/// Deletes the entries of `user` on `repositories`, each in ASCII lower case, so the next
/// admission reads those roles again, and gives how many it deleted.
pub async fn drop_for_user(
    tx: &PgTx,
    user: &GitHubUserId,
    repositories: &[String],
) -> Result<u64, AuthStoreError> {
    Ok(tx
        .limited()
        .execute(DROP_FOR_USER, &[&user.0, &lowered(repositories)])
        .await?)
}

/// Deletes every entry of `repositories`, each in ASCII lower case, whoever its user, and gives
/// how many it deleted.
pub async fn drop_repositories(
    tx: &PgTx,
    repositories: &[String],
) -> Result<u64, AuthStoreError> {
    Ok(tx
        .limited()
        .execute(DROP_REPOSITORIES, &[&lowered(repositories)])
        .await?)
}

/// `repositories`, each in ASCII lower case.
fn lowered(repositories: &[String]) -> Vec<String> {
    repositories
        .iter()
        .map(|repository| repository.to_ascii_lowercase())
        .collect()
}

/// The stored name of `role`.
fn role_name(role: RepoRole) -> &'static str {
    match role {
        RepoRole::Admin => "admin",
        RepoRole::Maintain => "maintain",
        RepoRole::Write => "write",
        RepoRole::Triage => "triage",
        RepoRole::Read => "read",
        RepoRole::NoAccess => "no_access",
    }
}

/// The role a stored `name` names.
fn role_of(name: &str) -> Result<RepoRole, AuthStoreError> {
    Ok(match name {
        "admin" => RepoRole::Admin,
        "maintain" => RepoRole::Maintain,
        "write" => RepoRole::Write,
        "triage" => RepoRole::Triage,
        "read" => RepoRole::Read,
        "no_access" => RepoRole::NoAccess,
        _ => {
            return Err(AuthStoreError::Corrupt {
                column: "repo_roles.role",
            });
        }
    })
}
