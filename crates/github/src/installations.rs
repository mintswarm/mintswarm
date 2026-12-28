//! The App installations a person's user token reaches, and the repositories of each, read with
//! that token: `GET /user/installations` and `GET /user/installations/{id}/repositories`.
//!
//! These reads belong to no repository, and GitHub answers them only for a user token; an
//! installation token is refused, which comes back as its [`ReadError`]. A user token is not
//! narrowed, so the client declares no permissions.

use std::collections::BTreeMap;

use mintswarm_domain::retry::RetryPolicy;
use serde_json::Value;

use crate::reads::{GitHubReads, ReadError, str_at, u64_at, unexpected};
use crate::rest::ClientError;
use crate::secret::Token;

/// One App installation a user token reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInstallation {
    /// The installation's id.
    pub id: u64,
    /// The id of the App installed.
    pub app_id: u64,
    /// The permissions the installation was granted, by name, each at its level, such as
    /// `administration` at `write`.
    pub permissions: BTreeMap<String, String>,
    /// Whether the installation is suspended: the reply's `suspended_at` is set. A suspended
    /// installation's tokens are refused, so it grants nothing.
    pub suspended: bool,
}

impl UserInstallation {
    /// The level the installation holds permission `name` at, such as `read` or `write`, or
    /// `None` when it holds none.
    pub fn level(&self, name: &str) -> Option<&str> {
        self.permissions.get(name).map(String::as_str)
    }
}

/// Reads the installations a user token reaches.
#[derive(Debug)]
pub struct UserInstallationReads {
    reads: GitHubReads,
}

impl UserInstallationReads {
    /// Reads on the API at `api_base` (normally [`GITHUB_API`](crate::GITHUB_API)). It retries
    /// with the default [`RetryPolicy`] and pauses every later call after a rate limit that names
    /// a wait.
    pub fn new(api_base: &str) -> Result<Self, ClientError> {
        Ok(Self {
            reads: GitHubReads::unscoped(api_base)?,
        })
    }

    /// The reads retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self
    }

    /// The installations `token`'s person can reach, with each App's id and the permissions it
    /// was granted.
    pub async fn list(&self, token: &Token) -> Result<Vec<UserInstallation>, ReadError> {
        let path = "/user/installations";
        let items = self
            .reads
            .get_paged(token, path, Some("installations"))
            .await?;
        let endpoint = format!("GET {path}");
        items
            .iter()
            .map(|item| installation(item, &endpoint))
            .collect()
    }

    /// The full names (`owner/repo`) of the repositories installation `id` covers that
    /// `token`'s person can reach.
    pub async fn repositories(&self, token: &Token, id: u64) -> Result<Vec<String>, ReadError> {
        let path = format!("/user/installations/{id}/repositories");
        let items = self
            .reads
            .get_paged(token, &path, Some("repositories"))
            .await?;
        let endpoint = format!("GET {path}");
        items
            .iter()
            .map(|item| str_at(item, "full_name", &endpoint))
            .collect()
    }
}

/// One installation of the list.
fn installation(item: &Value, endpoint: &str) -> Result<UserInstallation, ReadError> {
    let granted = item
        .get("permissions")
        .and_then(Value::as_object)
        .ok_or_else(|| unexpected(endpoint))?;
    let permissions = granted
        .iter()
        .map(|(name, level)| {
            level
                .as_str()
                .map(|level| (name.clone(), level.to_owned()))
                .ok_or_else(|| unexpected(endpoint))
        })
        .collect::<Result<_, _>>()?;
    Ok(UserInstallation {
        id: u64_at(item, "id", endpoint)?,
        app_id: u64_at(item, "app_id", endpoint)?,
        permissions,
        suspended: item
            .get("suspended_at")
            .is_some_and(|suspended| !suspended.is_null()),
    })
}
