//! A pull request's `labeled` and `unlabeled` events from its issue timeline, with who acted
//! and through which App, read with a token the caller passes in.
//!
//! The read pages `issues/{n}/timeline` and keeps only the two label kinds, in the order GitHub
//! lists them; every other entry, such as a comment or a commit, is left out.

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::tracker::Login;
use serde_json::Value;

use crate::reads::{GitHubReads, ReadError, str_at, u64_at, unexpected, utc_at};
use crate::rest::ClientError;
use crate::secret::Token;
use crate::token::Permissions;

/// Whether a label was added or removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelEventKind {
    /// A `labeled` event: the label was added.
    Labeled,
    /// An `unlabeled` event: the label was removed.
    Unlabeled,
}

/// One `labeled` or `unlabeled` event of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelEvent {
    /// Whether the label was added or removed.
    pub kind: LabelEventKind,
    /// The label's name.
    pub label: String,
    /// The login that acted; `None` when GitHub names none, as for a deleted account.
    pub actor: Option<Login>,
    /// The slug of the App the event was performed through, if any.
    pub app: Option<String>,
    /// When, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub created_at: String,
    /// The event's id.
    pub id: u64,
}

/// Reads the label events of one repository's pull requests.
#[derive(Debug)]
pub struct LabelEventReads {
    reads: GitHubReads,
}

impl LabelEventReads {
    /// Reads of `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)). It retries with the default [`RetryPolicy`] and pauses
    /// every later call after a rate limit that names a wait.
    pub fn new(api_base: &str, owner: &str, repo: &str) -> Result<Self, ClientError> {
        Ok(Self {
            reads: GitHubReads::plain(api_base, owner, repo)?,
        })
    }

    /// The reads retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self
    }

    /// The permissions a token for these reads asks for: reading issues and pull requests (the
    /// timeline is an issue resource on a pull request) and the repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::read(["issues", "pull_requests", "metadata"])
    }

    /// The `labeled` and `unlabeled` events of pull request `pr`, in the order GitHub lists them.
    ///
    /// A timeline longer than [`MAX_PAGES`](crate::MAX_PAGES) pages is
    /// [`ReadError::TooManyPages`], and a label event without its label, time or id
    /// [`ReadError::Unexpected`].
    pub async fn read(&self, token: &Token, pr: PrNumber) -> Result<Vec<LabelEvent>, ReadError> {
        let path = format!("{}/timeline", self.reads.issue_path(pr.0));
        let endpoint = format!("GET {path}");
        self.reads
            .get_paged(token, &path, None)
            .await?
            .iter()
            .filter_map(|entry| label_event(entry, &endpoint).transpose())
            .collect()
    }
}

/// `entry` as a [`LabelEvent`] when it is a `labeled` or `unlabeled` event; `None` for any other
/// timeline entry.
fn label_event(entry: &Value, endpoint: &str) -> Result<Option<LabelEvent>, ReadError> {
    let kind = match entry.get("event").and_then(Value::as_str) {
        Some("labeled") => LabelEventKind::Labeled,
        Some("unlabeled") => LabelEventKind::Unlabeled,
        _ => return Ok(None),
    };
    let label = entry.get("label").ok_or_else(|| unexpected(endpoint))?;
    let actor = match entry.get("actor") {
        None | Some(Value::Null) => None,
        Some(user) => Some(Login(str_at(user, "login", endpoint)?)),
    };
    let app = match entry.get("performed_via_github_app") {
        None | Some(Value::Null) => None,
        Some(app) => Some(str_at(app, "slug", endpoint)?),
    };
    Ok(Some(LabelEvent {
        kind,
        label: str_at(label, "name", endpoint)?,
        actor,
        app,
        created_at: utc_at(entry, "created_at", endpoint)?,
        id: u64_at(entry, "id", endpoint)?,
    }))
}
