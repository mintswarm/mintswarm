//! A pull request as the licence check reads it, and its comments with their edit histories,
//! read with a token the caller passes in.
//!
//! [`PullRequestReads::read`] reads the pull request through REST `pulls/{n}` as
//! [`PullRequestData`], with the time its description was last edited from one read-only GraphQL
//! query. [`PullRequestReads::read_comments`] pages REST `issues/{n}/comments` and reads each
//! comment's edit history by its node id through [`EditHistoryReads::read_comment`], as
//! [`PrComment`]s in the order GitHub lists them.

use mintswarm_domain::cla::{Account, PrComment};
use mintswarm_domain::data_kinds::{
    PullRequestAuthor, PullRequestBase, PullRequestData, PullRequestHead, PullRequestSource,
    PullRequestState,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::tracker::Login;
use serde_json::Value;

use crate::edit_history::EditHistoryReads;
use crate::pulls::graphql_data;
use crate::reads::{
    GitHubReads, ReadError, labels_at, nonzero_u64_at, opt_str_at, opt_utc_at, str_at, text_at,
    unexpected, utc_at,
};
use crate::rest::{ClientError, GRAPHQL_PATH};
use crate::secret::Token;
use crate::token::Permissions;

/// When a pull request's description was last edited.
const EDITED_QUERY: &str = concat!(
    "query($owner: String!, $repo: String!, $number: Int!) ",
    "{ repository(owner: $owner, name: $repo) { pullRequest(number: $number) { lastEditedAt } } }",
);

/// Reads one repository's pull requests and their comments.
#[derive(Debug)]
pub struct PullRequestReads {
    reads: GitHubReads,
    history: EditHistoryReads,
}

impl PullRequestReads {
    /// Reads of `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)). It retries with the default [`RetryPolicy`] and pauses
    /// every later call after a rate limit that names a wait.
    pub fn new(api_base: &str, owner: &str, repo: &str) -> Result<Self, ClientError> {
        Ok(Self {
            reads: GitHubReads::plain(api_base, owner, repo)?,
            history: EditHistoryReads::new(api_base, owner, repo)?,
        })
    }

    /// The reads retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self.history = self.history.with_retry(policy);
        self
    }

    /// The permissions a token for these reads asks for: reading pull requests, issues (a
    /// comment on a pull request is an issue comment) and the repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::read(["pull_requests", "issues", "metadata"])
    }

    /// Pull request `pr` as [`PullRequestData`]: a `null` body reads as empty, a head whose
    /// repository was deleted has none and comes from a fork, and a head in the base repository
    /// (compared ASCII case-insensitively) is from the repository itself.
    ///
    /// A pull request GitHub does not show is [`ReadError::NotFound`], and a reply of another
    /// shape, or a number or author id of zero, [`ReadError::Unexpected`].
    pub async fn read(&self, token: &Token, pr: PrNumber) -> Result<PullRequestData, ReadError> {
        let path = format!("{}/pulls/{}", self.reads.repo_path(), pr.0);
        let endpoint = format!("GET {path}");
        let body = self.reads.get(token, &path).await?;
        let mut data = pull_request(&body, &endpoint)?;
        data.body_edited_at = self.body_edited_at(token, pr).await?;
        Ok(data)
    }

    /// The comments on pull request `pr`, in the order GitHub lists them, each with its edit
    /// history. A comment whose author GitHub names as `null` has none.
    ///
    /// A comment list longer than [`MAX_PAGES`](crate::MAX_PAGES) pages is
    /// [`ReadError::TooManyPages`], and a comment of another shape, or with an id of zero,
    /// [`ReadError::Unexpected`]; a history read's error is passed through.
    pub async fn read_comments(
        &self,
        token: &Token,
        pr: PrNumber,
    ) -> Result<Vec<PrComment>, ReadError> {
        let path = format!("{}/comments", self.reads.issue_path(pr.0));
        let endpoint = format!("GET {path}");
        let items = self.reads.get_paged(token, &path, None).await?;
        let mut comments = Vec::with_capacity(items.len());
        for item in &items {
            let node_id = str_at(item, "node_id", &endpoint)?;
            let history = self
                .history
                .read_comment(token, PrNumber(pr.0), &node_id)
                .await?;
            let body = text_at(item, "body", &endpoint)?;
            comments.push(PrComment {
                id: nonzero_u64_at(item, "id", &endpoint)?,
                url: str_at(item, "html_url", &endpoint)?,
                author: account_at(item, "user", &endpoint)?,
                sha256: sha256_hex(body.as_bytes()),
                body,
                created_at: utc_at(item, "created_at", &endpoint)?,
                history,
            });
        }
        Ok(comments)
    }

    /// GraphQL's `lastEditedAt` of pull request `pr`; `None` for a description never edited.
    async fn body_edited_at(
        &self,
        token: &Token,
        pr: PrNumber,
    ) -> Result<Option<String>, ReadError> {
        let body = serde_json::json!({
            "query": EDITED_QUERY,
            "variables": {
                "owner": self.reads.owner(),
                "repo": self.reads.repo(),
                "number": pr.0,
            },
        });
        // A query changes nothing on GitHub.
        let reply = self
            .reads
            .rest
            .post_idempotent(GRAPHQL_PATH, token, &body)
            .await?;
        let data = graphql_data(&reply)?;
        let endpoint = &reply.endpoint;
        match data.pointer("/repository/pullRequest") {
            Some(pull @ Value::Object(_)) => opt_utc_at(pull, "lastEditedAt", endpoint),
            None | Some(Value::Null) => Err(ReadError::NotFound {
                endpoint: endpoint.clone(),
            }),
            Some(_) => Err(unexpected(endpoint)),
        }
    }
}

/// A REST `pulls/{n}` reply as [`PullRequestData`], with no description edit time.
fn pull_request(body: &Value, endpoint: &str) -> Result<PullRequestData, ReadError> {
    let object = |key: &str| body.get(key).ok_or_else(|| unexpected(endpoint));
    let user = object("user")?;
    let head = object("head")?;
    let base = object("base")?;
    let head_repository = match head.get("repo") {
        None | Some(Value::Null) => None,
        Some(repo) => Some(str_at(repo, "full_name", endpoint)?),
    };
    let base_repository = base
        .get("repo")
        .ok_or_else(|| unexpected(endpoint))
        .and_then(|repo| str_at(repo, "full_name", endpoint))?;
    let source = match &head_repository {
        Some(name) if name.eq_ignore_ascii_case(&base_repository) => PullRequestSource::Repository,
        _ => PullRequestSource::Fork,
    };
    let state = match str_at(body, "state", endpoint)?.as_str() {
        "open" => PullRequestState::Open,
        "closed" => PullRequestState::Closed,
        _ => return Err(unexpected(endpoint)),
    };
    let text = text_at(body, "body", endpoint)?;
    Ok(PullRequestData {
        number: nonzero_u64_at(body, "number", endpoint)?,
        url: str_at(body, "html_url", endpoint)?,
        title: str_at(body, "title", endpoint)?,
        body_sha256: sha256_hex(text.as_bytes()),
        body: text,
        body_edited_at: None,
        author: PullRequestAuthor {
            login: Login(str_at(user, "login", endpoint)?),
            id: nonzero_u64_at(user, "id", endpoint)?,
            r#type: str_at(user, "type", endpoint)?,
        },
        head: PullRequestHead {
            sha: str_at(head, "sha", endpoint)?,
            r#ref: str_at(head, "ref", endpoint)?,
            repository: head_repository,
        },
        base: PullRequestBase {
            r#ref: str_at(base, "ref", endpoint)?,
        },
        state,
        labels: labels_at(body, endpoint)?,
        source,
    })
}

/// The account at `key`; `None` for `null` or a missing key.
fn account_at(body: &Value, key: &str, endpoint: &str) -> Result<Option<Account>, ReadError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(user @ Value::Object(_)) => Ok(Some(Account {
            login: Login(str_at(user, "login", endpoint)?),
            id: nonzero_u64_at(user, "id", endpoint)?,
            user_type: opt_str_at(user, "type", endpoint)?,
        })),
        Some(_) => Err(unexpected(endpoint)),
    }
}
