//! A pull request's commits with their authors, committers, messages and verification, read
//! with a token the caller passes in.
//!
//! GitHub lists at most [`MAX_PR_COMMITS`] commits of a pull request, [`PER_PAGE`] a page, so
//! the read asks for no page after the third. A list that holds exactly that many cannot tell a
//! pull request of that many commits from a longer one, so the pull request's own `commits`
//! count is read beside it: the list is truncated only when it holds [`MAX_PR_COMMITS`] and the
//! count is higher. A push between the two reads can raise the count, but never makes a short
//! list read as truncated.

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::tracker::Login;
use serde_json::Value;

use crate::reads::{GitHubReads, PER_PAGE, ReadError, opt_str_at, str_at, u64_at, unexpected};
use crate::rest::ClientError;
use crate::secret::Token;
use crate::token::Permissions;

/// The most commits GitHub lists of one pull request.
pub const MAX_PR_COMMITS: usize = 250;

/// The pages that hold [`MAX_PR_COMMITS`] commits at [`PER_PAGE`] a page.
const COMMIT_PAGES: u32 = MAX_PR_COMMITS.div_ceil(PER_PAGE) as u32;

/// The GitHub account a commit's author or committer resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// Its login.
    pub login: Login,
    /// Its user id.
    pub id: u64,
    /// Its `type`, such as `User` or `Bot`, when GitHub gives one.
    pub user_type: Option<String>,
}

/// A commit's author or committer: the raw name and e-mail the commit carries, and the account
/// GitHub resolved them to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitIdentity {
    /// The name in the commit; `None` when GitHub gives none.
    pub name: Option<String>,
    /// The e-mail in the commit; `None` when GitHub gives none.
    pub email: Option<String>,
    /// The account, or `None` when GitHub resolved the identity to none.
    pub account: Option<Account>,
}

/// One commit of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullCommit {
    /// The commit's id.
    pub sha: String,
    /// Who wrote it.
    pub author: CommitIdentity,
    /// Who committed it.
    pub committer: CommitIdentity,
    /// The whole message, trailers included.
    pub message: String,
    /// Whether GitHub marks its signature `verification.verified`.
    pub verified: bool,
}

/// A pull request's commits, oldest first, as GitHub lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullCommits {
    /// The commits listed, at most [`MAX_PR_COMMITS`].
    pub commits: Vec<PullCommit>,
    /// The pull request's own `commits` count.
    pub total: u64,
    /// Whether GitHub's list ended at [`MAX_PR_COMMITS`] before the pull request's last commit.
    pub truncated: bool,
}

/// Reads the commits of one repository's pull requests.
#[derive(Debug)]
pub struct PullCommitReads {
    reads: GitHubReads,
}

impl PullCommitReads {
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

    /// The permissions a token for these reads asks for: reading pull requests and the
    /// repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::read(["pull_requests", "metadata"])
    }

    /// The commits of pull request `pr`, up to [`MAX_PR_COMMITS`], and its `commits` count.
    ///
    /// A pull request GitHub does not show is [`ReadError::NotFound`], and a commit or a count
    /// of another shape [`ReadError::Unexpected`].
    pub async fn read(&self, token: &Token, pr: PrNumber) -> Result<PullCommits, ReadError> {
        let pull = format!("{}/pulls/{}", self.reads.repo_path(), pr.0);
        let path = format!("{pull}/commits");
        let endpoint = format!("GET {path}");
        let mut commits = self
            .reads
            .get_paged_upto(token, &path, COMMIT_PAGES)
            .await?
            .iter()
            .map(|commit| pull_commit(commit, &endpoint))
            .collect::<Result<Vec<_>, _>>()?;
        commits.truncate(MAX_PR_COMMITS);
        let body = self.reads.get(token, &pull).await?;
        let total = u64_at(&body, "commits", &format!("GET {pull}"))?;
        let truncated = commits.len() == MAX_PR_COMMITS && total > MAX_PR_COMMITS as u64;
        Ok(PullCommits {
            commits,
            total,
            truncated,
        })
    }
}

/// One entry of `GET pulls/{n}/commits`.
fn pull_commit(body: &Value, endpoint: &str) -> Result<PullCommit, ReadError> {
    let commit = body.get("commit").ok_or_else(|| unexpected(endpoint))?;
    let verified = commit
        .get("verification")
        .and_then(|verification| verification.get("verified"))
        .and_then(Value::as_bool)
        .ok_or_else(|| unexpected(endpoint))?;
    Ok(PullCommit {
        sha: str_at(body, "sha", endpoint)?,
        author: identity(body, commit, "author", endpoint)?,
        committer: identity(body, commit, "committer", endpoint)?,
        message: str_at(commit, "message", endpoint)?,
        verified,
    })
}

/// The identity at `key`: its git name and e-mail from `commit`, and its account from `body`.
fn identity(
    body: &Value,
    commit: &Value,
    key: &str,
    endpoint: &str,
) -> Result<CommitIdentity, ReadError> {
    let (name, email) = match commit.get(key) {
        None | Some(Value::Null) => (None, None),
        Some(user @ Value::Object(_)) => (
            opt_str_at(user, "name", endpoint)?,
            opt_str_at(user, "email", endpoint)?,
        ),
        Some(_) => return Err(unexpected(endpoint)),
    };
    let account = match body.get(key) {
        None | Some(Value::Null) => None,
        Some(user @ Value::Object(_)) => Some(Account {
            login: Login(str_at(user, "login", endpoint)?),
            id: u64_at(user, "id", endpoint)?,
            user_type: opt_str_at(user, "type", endpoint)?,
        }),
        Some(_) => return Err(unexpected(endpoint)),
    };
    Ok(CommitIdentity {
        name,
        email,
        account,
    })
}
