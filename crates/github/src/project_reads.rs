//! The repository facts, issue types and labels a project probe reads, with a token the caller
//! passes in.
//!
//! - [`GitHubReads::read_has_issues`] reads `has_issues` from `GET /repos/{owner}/{repo}`
//!   (<https://docs.github.com/en/rest/repos/repos#get-a-repository>).
//! - [`GitHubReads::read_fork_parent`] reads `parent.full_name` from the same reply: the
//!   repository it is a fork of, with a token for [`GitHubReads::fork_parent_permissions`],
//!   `metadata: read` only.
//! - [`GitHubReads::read_issues_readable`] lists one issue with
//!   `GET /repos/{owner}/{repo}/issues?state=all&per_page=1`
//!   (<https://docs.github.com/en/rest/issues/issues#list-repository-issues>), and tells a list
//!   the host gives from one it refuses as an [`IssuesReadable`].
//! - [`GitHubReads::read_issue_types`] pages `GET /orgs/{owner}/issue-types`
//!   (<https://docs.github.com/en/rest/orgs/issue-types>) into the types' names.
//! - [`GitHubReads::read_labels`] pages `GET /repos/{owner}/{repo}/labels`
//!   (<https://docs.github.com/en/rest/issues/labels#list-labels-for-a-repository>) into the
//!   labels' names.
//!
//! A repository or organisation the token cannot see, or that is not there, is
//! [`ReadError::NotFound`], and any other refusal [`ReadError::Status`].

use serde_json::Value;

use crate::reads::{GitHubReads, ReadError, str_at, unexpected};
use crate::rest::path_segment;
use crate::secret::Token;
use crate::token::Permissions;

/// Whether a repository's issues can be listed with a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssuesReadable {
    /// The host listed the issues.
    Readable,
    /// The host refused the list, with a 403 or a 410 (issues disabled).
    Refused {
        /// The HTTP status of the refusal.
        status: u16,
    },
}

impl GitHubReads {
    /// The permissions a token for [`GitHubReads::read_has_issues`],
    /// [`GitHubReads::read_issues_readable`] and [`GitHubReads::read_labels`] asks for: reading
    /// the repository's issues and metadata.
    pub fn project_permissions() -> Permissions {
        Permissions::read(["issues", "metadata"])
    }

    /// The permissions a token for [`GitHubReads::read_issue_types`] asks for: reading the
    /// organisation's issue types and the repository's metadata. `issue_types` is an
    /// organisation permission; `metadata`, a repository permission, makes the
    /// repository-scoped mint's reply name the repository. Without it GitHub's reply carries no
    /// `repositories` list and the token client refuses the token.
    pub fn issue_type_permissions() -> Permissions {
        Permissions::read(["issue_types", "metadata"])
    }

    /// The permissions a token for [`GitHubReads::read_fork_parent`] asks for: reading the
    /// repository's metadata.
    pub fn fork_parent_permissions() -> Permissions {
        Permissions::read(["metadata"])
    }

    /// The repository this one is a fork of, `owner/name` as `parent.full_name` gives it, or
    /// `None` when the reply has no `parent`: the repository is not a fork. A `parent` without a
    /// string `full_name` is [`ReadError::Unexpected`].
    pub async fn read_fork_parent(&self, token: &Token) -> Result<Option<String>, ReadError> {
        let path = self.repository_path();
        let endpoint = format!("GET {path}");
        let reply = self.get(token, &path).await?;
        match reply.get("parent") {
            None | Some(Value::Null) => Ok(None),
            Some(parent) => parent
                .get("full_name")
                .and_then(Value::as_str)
                .map(|name| Some(name.to_owned()))
                .ok_or_else(|| unexpected(&endpoint)),
        }
    }

    /// Whether the repository has issues enabled. A reply without a boolean `has_issues` is
    /// [`ReadError::Unexpected`].
    pub async fn read_has_issues(&self, token: &Token) -> Result<bool, ReadError> {
        let path = self.repository_path();
        let endpoint = format!("GET {path}");
        self.get(token, &path)
            .await?
            .get("has_issues")
            .and_then(Value::as_bool)
            .ok_or_else(|| unexpected(&endpoint))
    }

    /// Whether the repository's issues can be listed: one issue of any state is asked for. A
    /// 403 or a 410 is [`IssuesReadable::Refused`]; a 404 stays [`ReadError::NotFound`], and
    /// every other failure keeps its [`ReadError`]. A reply that is not an array is
    /// [`ReadError::Unexpected`].
    pub async fn read_issues_readable(&self, token: &Token) -> Result<IssuesReadable, ReadError> {
        let path = format!("{}/issues?state=all&per_page=1", self.repository_path());
        match self.get(token, &path).await {
            Ok(body) if body.is_array() => Ok(IssuesReadable::Readable),
            Ok(_) => Err(unexpected(&format!("GET {path}"))),
            Err(ReadError::Status {
                status: status @ (403 | 410),
                ..
            }) => Ok(IssuesReadable::Refused { status }),
            Err(error) => Err(error),
        }
    }

    /// The names of every issue type of the repository's owner, in the host's order. A list of
    /// more than [`MAX_PAGES`](crate::MAX_PAGES) pages is [`ReadError::TooManyPages`], and a type
    /// without a name [`ReadError::Unexpected`].
    pub async fn read_issue_types(&self, token: &Token) -> Result<Vec<String>, ReadError> {
        let path = format!("/orgs/{}/issue-types", path_segment(self.owner()));
        self.names(token, &path).await
    }

    /// The names of every label of the repository, in the host's order. A list of more than
    /// [`MAX_PAGES`](crate::MAX_PAGES) pages is [`ReadError::TooManyPages`], and a label without
    /// a name [`ReadError::Unexpected`].
    pub async fn read_labels(&self, token: &Token) -> Result<Vec<String>, ReadError> {
        let path = format!("{}/labels", self.repository_path());
        self.names(token, &path).await
    }

    /// `/repos/{owner}/{repo}`, each segment escaped.
    fn repository_path(&self) -> String {
        format!(
            "/repos/{}/{}",
            path_segment(self.owner()),
            path_segment(self.repo())
        )
    }

    /// The `name` of every item of the bare-array list at `path`.
    async fn names(&self, token: &Token, path: &str) -> Result<Vec<String>, ReadError> {
        let endpoint = format!("GET {path}");
        self.get_paged(token, path, None)
            .await?
            .iter()
            .map(|item| str_at(item, "name", &endpoint))
            .collect()
    }
}
