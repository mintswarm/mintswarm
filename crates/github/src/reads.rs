//! Reads of one repository's issues, comments, links, dependencies and artifacts as the runner
//! App, design §9 "Reads and writes": an issue with its comments, the issues that block it or that
//! it blocks, its sub-issues with their states, and a listing of issues by state, update time, labels and creator, which drops pull
//! requests and gives GitHub's clock at its first reply. It also reads an issue's parent and a
//! login's role on the repository. For callers that save GitHub's own replies, the raw-reply
//! reads give an issue's parent, the issue, one page of its comments, a login's permission and
//! the time of the body's last edit as the JSON GitHub sent, parsed, and
//! [`GitHubReads::read_raw_reply`] and [`GitHubReads::read_raw_page`] give the reply body of any
//! path under the repository as the bytes GitHub sent, unparsed and outside the ETag cache. The
//! reads are GETs, plus
//! read-only GraphQL queries for what REST does not show, such as whether a review thread is
//! resolved or when a body was last edited; a GraphQL reply with `errors` is
//! [`ReadError::GraphQl`].
//!
//! Every GET goes through one ETag cache, so a repeated read is revalidated with
//! `If-None-Match` and a 304 is served from the cache. Lists are read with `per_page=100`, page by
//! page, following the `Link` header's `rel="next"`, and a list with a page after its 30th is
//! refused. The corpus listings of the `corpus_reads` module are the exception: they read every
//! page, outside the ETag cache. Every GET goes through the retry layer: a transient failure is
//! retried within the client's [`RetryPolicy`], and a read whose retries run out fails with
//! [`ReadError::Exhausted`]. After a rate-limited reply that names a wait, the client sends nothing
//! until that long has passed.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::field::FieldError;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};
use mintswarm_domain::tracker::{
    Artifact, ArtifactSummary, Assignee, Comment, CommentMark, Cursor, Dependency, Direction,
    Issue, IssueRead, Kinds, Link, LinkKind, Login, ParentIssue, RepoRole, SubIssue, is_bot,
};

use crate::etag::{ETAG_CACHE_LIMIT, EtagCache};
use crate::fields::named_values;
use crate::pulls::graphql_data;
use crate::rest::{ClientError, GRAPHQL_PATH, Reply, Rest, check_names, path_segment};
use crate::secret::Token;
use crate::status::status_name;
use crate::token::{Permissions, http_date_to_rfc3339, parse_utc};

/// Items asked for per page.
pub const PER_PAGE: usize = 100;
/// At most this many pages are read of one list.
pub const MAX_PAGES: u32 = 30;

/// The read-only query for the time of an issue body's last edit.
const EDITED_QUERY: &str = concat!(
    "query($owner: String!, $repo: String!, $number: Int!) ",
    "{ repository(owner: $owner, name: $repo) { issue(number: $number) { lastEditedAt } } }",
);

/// The marker line that makes a bot comment a steer.
pub const STEER_MARKER: &str = "<!-- mintswarm: steer -->";
/// The marker line that makes a bot comment a note.
pub const NOTE_MARKER: &str = "<!-- mintswarm: note -->";

/// Why a read failed. No variant carries a token or a response body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReadError {
    /// The request could not be sent or its answer not read.
    #[error("transport error: {0}")]
    Transport(String),
    /// GitHub has no such resource, or does not show it to the token.
    #[error("{endpoint}: not found")]
    NotFound {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub answered with another status that is not a success.
    #[error("{endpoint}: status {status}")]
    Status {
        /// The method and path.
        endpoint: String,
        /// The HTTP status.
        status: u16,
    },
    /// The read kept failing transiently, on server errors, broken connections, timeouts or
    /// rate limits, until its retries ran out; a rate limit's named wait also pauses later
    /// reads.
    #[error(transparent)]
    Exhausted(#[from] Exhausted),
    /// The list needs more than [`MAX_PAGES`] pages.
    #[error("{endpoint}: more than {MAX_PAGES} pages")]
    TooManyPages {
        /// The method and path, without the page.
        endpoint: String,
    },
    /// The answer is not JSON of the expected shape.
    #[error("{endpoint}: not the expected JSON")]
    Unexpected {
        /// The method and path.
        endpoint: String,
    },
    /// GraphQL refused a query with errors other than a rate limit.
    #[error("{endpoint}: GraphQL errors of types {types:?}")]
    GraphQl {
        /// The method and path.
        endpoint: String,
        /// The `type` of each error, in order; GitHub's messages are not kept.
        types: Vec<String>,
    },
    /// A listing asked for a label holding a comma, which GitHub would split into two labels;
    /// nothing is sent.
    #[error("label {label:?} holds a comma and cannot be listed by")]
    CommaInLabel {
        /// The label asked for.
        label: String,
    },
}

impl From<FieldError> for ReadError {
    fn from(error: FieldError) -> Self {
        match error {
            FieldError::Transport(message) => Self::Transport(message),
            FieldError::Exhausted(exhausted) => Self::Exhausted(exhausted),
            other => Self::Transport(other.to_string()),
        }
    }
}

/// Whether `comment` is a steer, a note or neither.
///
/// A comment by a `trusted` login is a steer. A comment by `bot` is a steer or a note when one
/// of its lines, split at LF and trimmed, is exactly [`STEER_MARKER`] or [`NOTE_MARKER`]; a
/// marker inside a line does not count, and a marker on anyone else's comment is ignored.
/// Logins are compared ASCII case-insensitively, as GitHub treats them.
pub fn comment_mark(comment: &Comment, trusted: &[Login], bot: &Login) -> Option<CommentMark> {
    let author = &comment.author.0;
    if trusted
        .iter()
        .any(|login| login.0.eq_ignore_ascii_case(author))
    {
        return Some(CommentMark::Steer);
    }
    if !bot.0.eq_ignore_ascii_case(author) {
        return None;
    }
    let has = |marker: &str| comment.body.split('\n').any(|line| line.trim() == marker);
    if has(STEER_MARKER) {
        Some(CommentMark::Steer)
    } else if has(NOTE_MARKER) {
        Some(CommentMark::Note)
    } else {
        None
    }
}

/// Which issues a listing asks for, by state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    /// Open issues only.
    Open,
    /// Open and closed issues.
    All,
}

impl IssueState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::All => "all",
        }
    }
}

/// What [`GitHubReads::list_issues`] asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueQuery {
    pub state: IssueState,
    /// Only issues updated at or after this time, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub since: Option<String>,
    /// Only issues carrying every one of these labels. GitHub splits the list at commas, so a
    /// label holding one is refused with [`ReadError::CommaInLabel`] before anything is sent.
    pub labels: Vec<String>,
    /// Only issues opened by this login.
    pub creator: Option<Login>,
}

/// The issues a listing found, with GitHub's clock at its first reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueList {
    pub issues: Vec<Issue>,
    /// What each listed issue's entry says beside its [`Issue`], by its number.
    pub details: BTreeMap<IssueNumber, IssueDetails>,
    /// The first reply's `Date`, as `YYYY-MM-DDTHH:MM:SSZ`: a checkpoint for the next listing's
    /// `since` on GitHub's clock, not this host's.
    pub date: String,
}

/// What a listing's entry says of an issue beside its [`Issue`], mapped as the single reads map
/// it: [`FieldPass::read_named`](crate::FieldPass::read_named) the field values and
/// [`StatusPass::read_status`](crate::StatusPass::read_status) the status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueDetails {
    /// The name of its status; `None` when it has none.
    pub status: Option<String>,
    /// The raw value of each field set on it, by the field's name: a single-select option's name
    /// or a text. A listing cannot tell a deleted field from an unset one.
    pub fields: BTreeMap<String, String>,
    /// Its parent's number, the one at the end of `parent_issue_url`; `None` when it has no
    /// parent.
    pub parent: Option<IssueNumber>,
    /// How many of its sub-issues are completed, from `sub_issues_summary.completed`; 0 without
    /// the summary.
    pub sub_issues_completed: u64,
}

/// An issue as a listing shows it, without its title, body or any login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueSummary {
    pub number: IssueNumber,
    /// Whether its `state` is `open`.
    pub open: bool,
    pub labels: Vec<String>,
    /// Whether any of its assignees is a person rather than a bot.
    pub person_assigned: bool,
    /// Its title, cut for display ([`mintswarm_domain::short_title::cut_title`]); the full
    /// title is never kept.
    pub cut_title: String,
    /// When it was last updated, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub updated_at: String,
    /// When it was closed, as `YYYY-MM-DDTHH:MM:SSZ`; `None` while it is open or was reopened.
    pub closed_at: Option<String>,
    /// How many issues block it, from `issue_dependencies_summary.total_blocked_by`; 0 without
    /// the summary.
    pub blocked_by: u64,
    /// How many sub-issues it has, from `sub_issues_summary.total`; 0 without the summary.
    pub sub_issues: u64,
    /// How many of them are closed, from `sub_issues_summary.completed`; 0 without the summary.
    pub sub_issues_done: u64,
}

/// Reads of one repository with a token its caller passes in: GETs, and read-only GraphQL
/// queries.
#[derive(Debug)]
pub struct GitHubReads {
    pub(crate) rest: Rest,
    owner: String,
    repo: String,
    kinds: Kinds,
    trusted: Vec<Login>,
    bot: Login,
    /// The last ETag and page of each path read, kept across reads.
    etags: Mutex<EtagCache<String, Page>>,
}

/// A list read page by page: every item, and the first page's whole body and raw `Date` header.
#[derive(Debug)]
pub(crate) struct Paged {
    pub items: Vec<Value>,
    /// The first page's JSON, for the fields beside the list, such as a `total_count`.
    pub first: Arc<Value>,
    pub date: Option<String>,
}

/// The pages of a list read up to a bound: their items, the first page's body and raw `Date`
/// header when a page was read, and whether the list goes on after the last page read.
struct Pages {
    items: Vec<Value>,
    first: Option<(Arc<Value>, Option<String>)>,
    more: bool,
}

/// One uncached GET's JSON, its next-page hint and its raw `Date` header.
#[derive(Debug)]
pub(crate) struct UncachedPage {
    pub body: Value,
    /// The `Link` header's answer: whether a `rel="next"` page exists; `None` without a `Link`.
    pub next: Option<bool>,
    pub date: Option<String>,
}

/// One read's JSON and whether the list it is a page of goes on.
#[derive(Clone, Debug)]
struct Page {
    body: Arc<Value>,
    /// The `Link` header's answer: whether a `rel="next"` page exists; `None` without a `Link`.
    next: Option<bool>,
}

impl GitHubReads {
    /// Reads of `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)): `kinds` maps issue kinds, and `trusted` and `bot`
    /// are the logins [`comment_mark`] is given. It retries with the default [`RetryPolicy`].
    pub fn new(
        api_base: &str,
        owner: &str,
        repo: &str,
        kinds: Kinds,
        trusted: Vec<Login>,
        bot: Login,
    ) -> Result<Self, ClientError> {
        check_names(owner, repo)?;
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            kinds,
            trusted,
            bot,
            etags: Mutex::new(EtagCache::new(ETAG_CACHE_LIMIT)),
        })
    }

    /// Reads of `owner/repo` for a client of one call family, which maps no issue and marks no
    /// comment: no kind names, no trusted logins and an empty bot login. It shares the paging,
    /// the ETag cache and the retry layer of [`GitHubReads::new`].
    pub(crate) fn plain(api_base: &str, owner: &str, repo: &str) -> Result<Self, ClientError> {
        Self::new(
            api_base,
            owner,
            repo,
            Kinds::issue_types([]),
            Vec::new(),
            Login(String::new()),
        )
    }

    /// Reads on the API at `api_base` that belong to no repository, such as a user's own
    /// installations, for a client of one call family. It shares the paging, the ETag cache and
    /// the retry layer of [`GitHubReads::new`], with an empty owner and repository, so the
    /// repository-scoped helpers ([`GitHubReads::repo_path`], [`GitHubReads::issue_path`] and
    /// the reads built on them) are not for it.
    pub(crate) fn unscoped(api_base: &str) -> Result<Self, ClientError> {
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: String::new(),
            repo: String::new(),
            kinds: Kinds::issue_types([]),
            trusted: Vec::new(),
            bot: Login(String::new()),
            etags: Mutex::new(EtagCache::new(ETAG_CACHE_LIMIT)),
        })
    }

    /// The reads retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The reads keeping the ETag and body of at most `replies` replies, the oldest dropped first,
    /// in place of the default 4096. For reads that live long over bodies that are large or seldom
    /// read again.
    #[must_use]
    pub fn with_cached_replies(mut self, replies: usize) -> Self {
        self.etags = Mutex::new(EtagCache::new(replies));
        self
    }

    /// The permissions a token for these reads asks for, from its
    /// [`TokenClient`](crate::TokenClient).
    pub fn permissions() -> Permissions {
        Permissions::read(["issues", "pull_requests", "checks", "statuses", "metadata"])
    }

    /// What is left of the pause a rate limit's named wait started; zero when there is none.
    pub fn pause_remaining(&self) -> Duration {
        self.rest.pause_remaining()
    }

    /// Whether `comment` is a steer, a note or neither, with this client's logins.
    pub fn mark(&self, comment: &Comment) -> Option<CommentMark> {
        comment_mark(comment, &self.trusted, &self.bot)
    }

    /// `issue` and its comments updated at or after `since`, all of them without it.
    ///
    /// `since` is inclusive, so a comment at the cursor comes back again, as does any edited
    /// since: callers deduplicate by [`Comment::id`]. The new cursor is the latest `updated_at`
    /// seen; with no comments it is `since`, or the issue's `created_at` when there is none.
    pub async fn read_issue(
        &self,
        token: &Token,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, ReadError> {
        let path = self.issue_path(issue.0);
        let body = self.get(token, &path).await?;
        let endpoint = format!("GET {path}");
        let (read, created_at) = self.map_issue(&body, &endpoint)?;
        let mut comments_path = format!("{path}/comments");
        if let Some(Cursor(since)) = &since {
            comments_path.push_str(&format!("?since={}", path_segment(since)));
        }
        let comments = self
            .get_paged(token, &comments_path, None)
            .await?
            .iter()
            .map(|comment| map_comment(comment, &format!("GET {comments_path}")))
            .collect::<Result<Vec<_>, _>>()?;
        let cursor = comments
            .iter()
            .map(|comment| comment.updated_at.as_str())
            .max()
            .map(|latest| Cursor(latest.to_owned()))
            .or(since)
            .unwrap_or_else(|| Cursor(created_at.clone()));
        Ok(IssueRead {
            issue: read,
            comments,
            cursor,
            created_at: Some(created_at),
        })
    }

    /// `issue` alone, from one GET of `issues/{n}`, without its comments.
    pub async fn read_issue_alone(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Issue, ReadError> {
        let path = self.issue_path(issue.0);
        let body = self.get(token, &path).await?;
        Ok(self.map_issue(&body, &format!("GET {path}"))?.0)
    }

    /// The issue or pull request comment `id` of the repository, from `issues/comments/{id}`;
    /// `None` on a 404, when there is no such comment.
    pub async fn read_issue_comment(
        &self,
        token: &Token,
        id: u64,
    ) -> Result<Option<Comment>, ReadError> {
        let path = format!("{}/issues/comments/{id}", self.repo_path());
        match self.get(token, &path).await {
            Ok(body) => map_comment(&body, &format!("GET {path}")).map(Some),
            Err(ReadError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The issues that block `issue`, or that it blocks, from `dependencies/blocked_by` or
    /// `dependencies/blocking`. A dependency may be in another repository.
    pub async fn read_dependencies(
        &self,
        token: &Token,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, ReadError> {
        let leaf = match direction {
            Direction::BlockedBy => "blocked_by",
            Direction::Blocking => "blocking",
        };
        let path = format!("{}/dependencies/{leaf}", self.issue_path(issue.0));
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .map(|dependency| map_dependency(dependency, &endpoint))
            .collect()
    }

    /// The repository's issues that `query` asks for, without pull requests, each with its
    /// [`IssueDetails`], and GitHub's clock at the first reply.
    ///
    /// The date is the first reply's `Date` even when that reply is a 304 served from the ETag
    /// cache; a reply without a `Date` in IMF-fixdate form is [`ReadError::Unexpected`]. A label
    /// holding a comma is [`ReadError::CommaInLabel`], and nothing is sent.
    pub async fn list_issues(
        &self,
        token: &Token,
        query: &IssueQuery,
    ) -> Result<IssueList, ReadError> {
        let path = self.issue_list_path(query)?;
        let endpoint = format!("GET {path}");
        let (items, date) = self.get_paged_dated(token, &path, None).await?;
        let date = date
            .as_deref()
            .and_then(http_date_to_rfc3339)
            .ok_or_else(|| unexpected(&endpoint))?;
        let mut issues = Vec::with_capacity(items.len());
        let mut details = BTreeMap::new();
        for item in items
            .iter()
            .filter(|item| item.get("pull_request").is_none_or(Value::is_null))
        {
            let (issue, _) = self.map_issue(item, &endpoint)?;
            details.insert(issue.number.clone(), map_issue_details(item, &endpoint)?);
            issues.push(issue);
        }
        Ok(IssueList {
            issues,
            details,
            date,
        })
    }

    /// The repository's issues that `query` asks for, without pull requests, each as an
    /// [`IssueSummary`]: no title, body or login is read. A label holding a comma is
    /// [`ReadError::CommaInLabel`], and nothing is sent.
    pub async fn list_issue_summaries(
        &self,
        token: &Token,
        query: &IssueQuery,
    ) -> Result<Vec<IssueSummary>, ReadError> {
        let path = self.issue_list_path(query)?;
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .filter(|item| item.get("pull_request").is_none_or(Value::is_null))
            .map(|item| map_issue_summary(item, &endpoint))
            .collect()
    }

    /// The path of the issue listing `query` asks for. A label holding a comma is
    /// [`ReadError::CommaInLabel`].
    fn issue_list_path(&self, query: &IssueQuery) -> Result<String, ReadError> {
        if let Some(label) = query.labels.iter().find(|label| label.contains(',')) {
            return Err(ReadError::CommaInLabel {
                label: label.clone(),
            });
        }
        let mut path = format!("{}/issues?state={}", self.repo_path(), query.state.as_str());
        if let Some(since) = &query.since {
            path.push_str(&format!("&since={}", path_segment(since)));
        }
        if !query.labels.is_empty() {
            let labels = query
                .labels
                .iter()
                .map(|label| path_segment(label))
                .collect::<Vec<_>>()
                .join(",");
            path.push_str(&format!("&labels={labels}"));
        }
        if let Some(Login(creator)) = &query.creator {
            path.push_str(&format!("&creator={}", path_segment(creator)));
        }
        Ok(path)
    }

    /// `issue`'s parent, if it has one, and its sub-issues.
    pub async fn read_links(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Vec<Link>, ReadError> {
        let path = self.issue_path(issue.0);
        let mut links = Vec::new();
        if let Some((parent, endpoint)) = self.parent_json(token, issue).await? {
            links.push(Link {
                kind: LinkKind::Parent,
                number: u64_at(&parent, "number", &endpoint)?,
            });
        }
        let subs_path = format!("{path}/sub_issues");
        for sub in self.get_paged(token, &subs_path, None).await? {
            links.push(Link {
                kind: LinkKind::SubItem,
                number: u64_at(&sub, "number", &format!("GET {subs_path}"))?,
            });
        }
        Ok(links)
    }

    /// `issue`'s sub-issues from `sub_issues`, open and closed, each with its repository, read
    /// from its `repository_url` as a dependency's is, whether it is open, and its
    /// `state_reason`. A sub-issue may be in another repository.
    pub async fn read_sub_issues(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Vec<SubIssue>, ReadError> {
        let path = format!("{}/sub_issues", self.issue_path(issue.0));
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .map(|sub| map_sub_issue(sub, &endpoint))
            .collect()
    }

    /// `issue`'s parent issue and its author, or `None` for a top-level issue, which GitHub
    /// answers with a 404.
    ///
    /// A parent whose `user` is missing or not an object, or whose `login` is not a string, has
    /// no author: [`ParentIssue::author`] is `None`, which is no error. A missing `number` is
    /// [`ReadError::Unexpected`].
    /// How many pull requests of the repository have been merged, all time: the `total_count`
    /// of a search for them, which reads one result.
    pub async fn count_merged_pulls(&self, token: &Token) -> Result<u64, ReadError> {
        let path = format!(
            "/search/issues?q=repo:{}/{}+is:pr+is:merged&per_page=1",
            self.owner, self.repo
        );
        let body = self.get(token, &path).await?;
        u64_at(&body, "total_count", &path)
    }

    pub async fn read_parent(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Option<ParentIssue>, ReadError> {
        let Some((parent, endpoint)) = self.parent_json(token, issue).await? else {
            return Ok(None);
        };
        let number = IssueNumber(u64_at(&parent, "number", &endpoint)?);
        let user = parent.get("user").filter(|user| user.is_object());
        let login = user
            .and_then(|user| user.get("login"))
            .and_then(Value::as_str);
        let (author, author_is_bot) = match (user, login) {
            (Some(user), Some(login)) => (
                Some(Login(login.to_owned())),
                is_bot(login, user.get("type").and_then(Value::as_str)),
            ),
            _ => (None, false),
        };
        Ok(Some(ParentIssue {
            number,
            author,
            author_is_bot,
        }))
    }

    /// The `/parent` answer for `issue` with its endpoint, or `None` on a 404.
    async fn parent_json(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Option<(Arc<Value>, String)>, ReadError> {
        let path = format!("{}/parent", self.issue_path(issue.0));
        match self.get(token, &path).await {
            Ok(parent) => Ok(Some((parent, format!("GET {path}")))),
            Err(ReadError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `login`'s role on the repository, from `collaborators/{login}/permission`.
    ///
    /// The reply's `role_name` is read first, when it names one of the five built-in roles;
    /// otherwise, for a custom role or none, its `permission` (`admin`, `write`, `read` or
    /// `none`). A 404, for a login that is no user, is [`RepoRole::NoAccess`], and a `permission`
    /// outside those four is [`ReadError::Unexpected`].
    pub async fn read_permission(
        &self,
        token: &Token,
        login: &Login,
    ) -> Result<RepoRole, ReadError> {
        Ok(self.read_permission_of(token, login).await?.0)
    }

    /// `login`'s role on the repository, as [`GitHubReads::read_permission`] reads it, with the
    /// numeric id of the user the reply names (`user.id`), or `None` when it names none, as for
    /// a 404: the id tells which account holds `login` now.
    pub async fn read_permission_of(
        &self,
        token: &Token,
        login: &Login,
    ) -> Result<(RepoRole, Option<u64>), ReadError> {
        let path = format!(
            "{}/collaborators/{}/permission",
            self.repo_path(),
            path_segment(&login.0)
        );
        let body = match self.get(token, &path).await {
            Ok(body) => body,
            Err(ReadError::NotFound { .. }) => return Ok((RepoRole::NoAccess, None)),
            Err(error) => return Err(error),
        };
        let user = body
            .get("user")
            .and_then(|user| user.get("id"))
            .and_then(Value::as_u64);
        Ok((role_of_permission(&body, &path)?, user))
    }
}

/// The role a collaborator permission reply `body` of `path` names: its `role_name` when it is
/// one of the five built-in roles, and otherwise its `permission`.
fn role_of_permission(body: &Value, path: &str) -> Result<RepoRole, ReadError> {
    let role = match body.get("role_name").and_then(Value::as_str) {
        Some("admin") => Some(RepoRole::Admin),
        Some("maintain") => Some(RepoRole::Maintain),
        Some("write") => Some(RepoRole::Write),
        Some("triage") => Some(RepoRole::Triage),
        Some("read") => Some(RepoRole::Read),
        _ => None,
    };
    if let Some(role) = role {
        return Ok(role);
    }
    match body.get("permission").and_then(Value::as_str) {
        Some("admin") => Ok(RepoRole::Admin),
        Some("write") => Ok(RepoRole::Write),
        Some("read") => Ok(RepoRole::Read),
        Some("none") => Ok(RepoRole::NoAccess),
        _ => Err(unexpected(&format!("GET {path}"))),
    }
}

impl GitHubReads {
    /// The `/parent` reply for `issue` as GitHub sent it, parsed, or `None` for a top-level
    /// issue, which GitHub answers with a 404.
    pub async fn read_parent_reply(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Option<Value>, ReadError> {
        Ok(self
            .parent_json(token, issue)
            .await?
            .map(|(parent, _)| Arc::unwrap_or_clone(parent)))
    }

    /// The reply of one GET of `issue`, as GitHub sent it, parsed.
    pub async fn read_issue_reply(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Value, ReadError> {
        let path = self.issue_path(issue.0);
        Ok(Arc::unwrap_or_clone(self.get(token, &path).await?))
    }

    /// Page `page` of `issue`'s comments, [`PER_PAGE`] a page, as GitHub sent it, parsed. It reads
    /// that one page and follows no `Link` header, so the caller decides when the list ends; a
    /// reply that is not an array is [`ReadError::Unexpected`].
    pub async fn read_comments_page_reply(
        &self,
        token: &Token,
        issue: IssueNumber,
        page: u32,
    ) -> Result<Value, ReadError> {
        let path = format!(
            "{}/comments?per_page={PER_PAGE}&page={page}",
            self.issue_path(issue.0)
        );
        let body = Arc::unwrap_or_clone(self.get(token, &path).await?);
        if body.is_array() {
            Ok(body)
        } else {
            Err(unexpected(&format!("GET {path}")))
        }
    }

    /// The reply of `collaborators/{login}/permission` as GitHub sent it, parsed, or `None` on a
    /// 404, for a login that is no user. A reply that is not an object is
    /// [`ReadError::Unexpected`].
    pub async fn read_permission_reply(
        &self,
        token: &Token,
        login: &Login,
    ) -> Result<Option<Value>, ReadError> {
        let path = format!(
            "{}/collaborators/{}/permission",
            self.repo_path(),
            path_segment(&login.0)
        );
        let body = match self.get(token, &path).await {
            Ok(body) => Arc::unwrap_or_clone(body),
            Err(ReadError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        if body.is_object() {
            Ok(Some(body))
        } else {
            Err(unexpected(&format!("GET {path}")))
        }
    }

    /// The body of one GET of `path` under the repository (`pulls/7`, say), as the bytes GitHub
    /// sent, unparsed. It neither reads nor fills the ETag cache. A 404 is
    /// [`ReadError::NotFound`], any other refusal [`ReadError::Status`].
    pub async fn read_raw_reply(&self, token: &Token, path: &str) -> Result<Vec<u8>, ReadError> {
        let path = format!("{}/{path}", self.repo_path());
        self.raw_get(token, &path).await
    }

    /// Page `page` of the list at `path` under the repository, [`PER_PAGE`] a page, as the bytes
    /// GitHub sent, unparsed. The page query goes after `?`, or after `&` when `path` already
    /// has a query. It follows no `Link` header, so the caller decides when the list ends, and
    /// it neither reads nor fills the ETag cache. Errors are those of
    /// [`GitHubReads::read_raw_reply`].
    pub async fn read_raw_page(
        &self,
        token: &Token,
        path: &str,
        page: u32,
    ) -> Result<Vec<u8>, ReadError> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let path = format!(
            "{}/{path}{separator}per_page={PER_PAGE}&page={page}",
            self.repo_path()
        );
        self.raw_get(token, &path).await
    }

    /// The body of one GET of the full `path`, without `If-None-Match`.
    async fn raw_get(&self, token: &Token, path: &str) -> Result<Vec<u8>, ReadError> {
        let reply = self.rest.get(path, token, None).await?;
        if reply.status.is_success() {
            Ok(reply.body)
        } else {
            Err(refused(reply))
        }
    }

    /// One GET of the full `path` without `If-None-Match`, neither reading nor filling the ETag
    /// cache: its JSON, its next-page hint and its raw `Date`. Refusals are those of
    /// [`GitHubReads::read_raw_reply`], and a body that is not JSON is [`ReadError::Unexpected`].
    pub(crate) async fn get_uncached(
        &self,
        token: &Token,
        path: &str,
    ) -> Result<UncachedPage, ReadError> {
        let reply = self.rest.get(path, token, None).await?;
        if !reply.status.is_success() {
            return Err(refused(reply));
        }
        let body = serde_json::from_slice::<Value>(&reply.body)
            .map_err(|_| unexpected(&reply.endpoint))?;
        Ok(UncachedPage {
            body,
            next: reply.next_page,
            date: reply.date,
        })
    }

    /// When the body of `issue` was last edited, through one read-only GraphQL query: the reply
    /// as `{"data": data}`, whose `data.repository.issue.lastEditedAt` is a time, or `null` for a
    /// body never edited (only body edits change it).
    ///
    /// A reply with `errors` is [`ReadError::GraphQl`], a refused status [`ReadError::Status`] or
    /// [`ReadError::NotFound`], a reply without the issue [`ReadError::NotFound`], and a
    /// `lastEditedAt` that is missing or neither `null` nor a string [`ReadError::Unexpected`].
    pub async fn read_body_edited_reply(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Value, ReadError> {
        let body = serde_json::json!({
            "query": EDITED_QUERY,
            "variables": { "owner": self.owner, "repo": self.repo, "number": issue.0 },
        });
        // A query changes nothing on GitHub.
        let reply = self
            .rest
            .post_idempotent(GRAPHQL_PATH, token, &body)
            .await?;
        let data = graphql_data(&reply)?;
        let endpoint = &reply.endpoint;
        match data.pointer("/repository/issue") {
            Some(Value::Object(_)) => {}
            None | Some(Value::Null) => {
                return Err(ReadError::NotFound {
                    endpoint: endpoint.clone(),
                });
            }
            Some(_) => return Err(unexpected(endpoint)),
        }
        match data.pointer("/repository/issue/lastEditedAt") {
            Some(Value::Null | Value::String(_)) => Ok(serde_json::json!({ "data": data })),
            _ => Err(unexpected(endpoint)),
        }
    }

    /// The artifacts published on `issue`, without their bodies.
    pub async fn list_artifacts(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Vec<ArtifactSummary>, ReadError> {
        let path = format!("{}/artifacts", self.issue_path(issue.0));
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .map(|artifact| map_artifact_summary(artifact, &endpoint))
            .collect()
    }

    /// The artifact numbered `number` on `issue` (its per-issue number, not its id).
    pub async fn read_artifact(
        &self,
        token: &Token,
        issue: IssueNumber,
        number: u64,
    ) -> Result<Artifact, ReadError> {
        let path = format!("{}/artifacts/{number}", self.issue_path(issue.0));
        let body = self.get(token, &path).await?;
        map_artifact(&body, &format!("GET {path}"))
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn repo(&self) -> &str {
        &self.repo
    }

    /// How this client maps issue kinds.
    pub fn kinds(&self) -> &Kinds {
        &self.kinds
    }

    pub(crate) fn repo_path(&self) -> String {
        format!("/repos/{}/{}", self.owner, self.repo)
    }

    pub(crate) fn issue_path(&self, issue: u64) -> String {
        format!("{}/issues/{issue}", self.repo_path())
    }

    fn map_issue(&self, body: &Value, endpoint: &str) -> Result<(Issue, String), ReadError> {
        let labels = labels_at(body, endpoint)?;
        let type_name = body
            .get("type")
            .and_then(|kind| kind.get("name"))
            .and_then(Value::as_str);
        let issue_type = self.kinds.resolve(type_name, &labels);
        let issue = Issue {
            number: IssueNumber(u64_at(body, "number", endpoint)?),
            title: str_at(body, "title", endpoint)?,
            body: text_at(body, "body", endpoint)?,
            state: str_at(body, "state", endpoint)?,
            state_reason: body
                .get("state_reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
            labels,
            issue_type,
            type_name: type_name.map(str::to_owned),
            author: login_at(body, "user", endpoint)?,
            author_is_bot: body.get("user").is_some_and(user_is_bot),
            url: str_at(body, "html_url", endpoint)?,
            sub_issues: summary_total_at(body, "sub_issues_summary", "total", endpoint)?,
            blocked_by: summary_total_at(
                body,
                "issue_dependencies_summary",
                "total_blocked_by",
                endpoint,
            )?,
            assignees: assignees_at(body, endpoint)?,
            updated_at: opt_utc_at(body, "updated_at", endpoint)?,
            closed_at: opt_utc_at(body, "closed_at", endpoint)?,
        };
        Ok((issue, str_at(body, "created_at", endpoint)?))
    }

    /// The JSON at `path`, revalidated against the ETag cache.
    pub(crate) async fn get(&self, token: &Token, path: &str) -> Result<Arc<Value>, ReadError> {
        Ok(self.get_page(Some(token), path).await?.0.body)
    }

    /// The JSON at `path`, revalidated against the ETag cache, read with `token` when one is
    /// given and without a credential when it is `None`.
    pub(crate) async fn get_as(
        &self,
        token: Option<&Token>,
        path: &str,
    ) -> Result<Arc<Value>, ReadError> {
        Ok(self.get_page(token, path).await?.0.body)
    }

    /// The JSON at `path` with its next-page hint, revalidated against the ETag cache, and the
    /// reply's own `Date`, which is never cached: a 304 gives its own.
    async fn get_page(
        &self,
        token: Option<&Token>,
        path: &str,
    ) -> Result<(Page, Option<String>), ReadError> {
        let cached = self.cache().get(&path.to_owned());
        let reply = self
            .rest
            .get_as(path, token, cached.as_ref().map(|(etag, _)| etag.as_str()))
            .await?;
        if reply.status == StatusCode::NOT_MODIFIED {
            let (_, page) = cached.ok_or_else(|| {
                ReadError::Transport(format!("{}: 304 with nothing cached", reply.endpoint))
            })?;
            return Ok((page, reply.date));
        }
        if reply.status.is_success() {
            let page = Page {
                body: Arc::new(
                    serde_json::from_slice::<Value>(&reply.body)
                        .map_err(|_| unexpected(&reply.endpoint))?,
                ),
                next: reply.next_page,
            };
            let mut cache = self.cache();
            match reply.etag {
                Some(etag) => cache.insert(path.to_owned(), etag, page.clone()),
                None => cache.remove(&path.to_owned()),
            }
            return Ok((page, reply.date));
        }
        Err(if reply.status == StatusCode::NOT_FOUND {
            ReadError::NotFound {
                endpoint: reply.endpoint,
            }
        } else {
            ReadError::Status {
                endpoint: reply.endpoint,
                status: reply.status.as_u16(),
            }
        })
    }

    /// Every item of the list at `path` (which may carry a query), [`PER_PAGE`] a page: a bare
    /// array, or the array under `items` of an object. A page is the last when its `Link`
    /// header has no `rel="next"`, or, without a `Link`, when it is short. A list that goes on
    /// after page [`MAX_PAGES`] is refused without asking for the next page.
    pub(crate) async fn get_paged(
        &self,
        token: &Token,
        path: &str,
        items: Option<&str>,
    ) -> Result<Vec<Value>, ReadError> {
        Ok(self.get_paged_first(token, path, items).await?.items)
    }

    /// The list [`GitHubReads::get_paged`] reads, with the first reply's raw `Date` header.
    async fn get_paged_dated(
        &self,
        token: &Token,
        path: &str,
        items: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>), ReadError> {
        let paged = self.get_paged_first(token, path, items).await?;
        Ok((paged.items, paged.date))
    }

    /// The list [`GitHubReads::get_paged`] reads, with the first page's whole body and raw
    /// `Date` header.
    pub(crate) async fn get_paged_first(
        &self,
        token: &Token,
        path: &str,
        items: Option<&str>,
    ) -> Result<Paged, ReadError> {
        let pages = self.get_pages(token, path, items, MAX_PAGES).await?;
        match pages.first {
            Some((first, date)) if !pages.more => Ok(Paged {
                items: pages.items,
                first,
                date,
            }),
            _ => Err(ReadError::TooManyPages {
                endpoint: format!("GET {path}"),
            }),
        }
    }

    /// The items of the first `max_pages` pages of the list at `path`, read as
    /// [`GitHubReads::get_paged`] reads them, without refusing a list that goes on after them.
    /// A `max_pages` of 0 sends nothing, and one above [`MAX_PAGES`] reads [`MAX_PAGES`] pages.
    pub(crate) async fn get_paged_upto(
        &self,
        token: &Token,
        path: &str,
        max_pages: u32,
    ) -> Result<Vec<Value>, ReadError> {
        Ok(self
            .get_pages(token, path, None, max_pages.min(MAX_PAGES))
            .await?
            .items)
    }

    /// The items of the list at `path`, read as [`GitHubReads::get_paged`] reads them, up to and
    /// including the first page that holds an item `last` is true of: no later page is asked
    /// for. A list that goes on after page [`MAX_PAGES`] with no such item is refused.
    pub(crate) async fn get_paged_until(
        &self,
        token: &Token,
        path: &str,
        last: impl Fn(&Value) -> bool,
    ) -> Result<Vec<Value>, ReadError> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for number in 1..=MAX_PAGES {
            let page_path = format!("{path}{separator}per_page={PER_PAGE}&page={number}");
            let (page, _) = self.get_page(Some(token), &page_path).await?;
            let list = page
                .body
                .as_array()
                .ok_or_else(|| unexpected(&format!("GET {page_path}")))?;
            all.extend(list.iter().cloned());
            let end = !page.next.unwrap_or(list.len() >= PER_PAGE);
            if end || list.iter().any(&last) {
                return Ok(all);
            }
        }
        Err(ReadError::TooManyPages {
            endpoint: format!("GET {path}"),
        })
    }

    /// Up to `max_pages` pages of the list at `path`, [`PER_PAGE`] a page, as
    /// [`GitHubReads::get_paged`] describes, and whether the list goes on after them.
    async fn get_pages(
        &self,
        token: &Token,
        path: &str,
        items: Option<&str>,
        max_pages: u32,
    ) -> Result<Pages, ReadError> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        let mut first = None;
        for number in 1..=max_pages {
            let page_path = format!("{path}{separator}per_page={PER_PAGE}&page={number}");
            let (page, date) = self.get_page(Some(token), &page_path).await?;
            let list = match items {
                Some(key) => page.body.get(key),
                None => Some(page.body.as_ref()),
            }
            .and_then(Value::as_array)
            .ok_or_else(|| unexpected(&format!("GET {page_path}")))?;
            all.extend(list.iter().cloned());
            let last = !page.next.unwrap_or(list.len() >= PER_PAGE);
            if first.is_none() {
                first = Some((Arc::clone(&page.body), date));
            }
            if last {
                return Ok(Pages {
                    items: all,
                    first,
                    more: false,
                });
            }
        }
        Ok(Pages {
            items: all,
            more: first.is_some(),
            first,
        })
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, EtagCache<String, Page>> {
        self.etags.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One entry of `GET issues/{n}/dependencies/blocked_by` or `/blocking`: an issue, with its
/// repository read from the `owner/name` after `/repos/` in its `repository_url`.
fn map_dependency(body: &Value, endpoint: &str) -> Result<Dependency, ReadError> {
    Ok(Dependency {
        repository: repository_at(body, endpoint)?,
        number: IssueNumber(u64_at(body, "number", endpoint)?),
        open: str_at(body, "state", endpoint)? == "open",
    })
}

/// One entry of `GET issues/{n}/sub_issues`: an issue, with its repository read as
/// [`map_dependency`] reads it, and its `state_reason`, `None` for `null` or a missing key.
fn map_sub_issue(body: &Value, endpoint: &str) -> Result<SubIssue, ReadError> {
    Ok(SubIssue {
        repository: repository_at(body, endpoint)?,
        number: IssueNumber(u64_at(body, "number", endpoint)?),
        open: str_at(body, "state", endpoint)? == "open",
        state_reason: opt_str_at(body, "state_reason", endpoint)?,
    })
}

/// The `owner/name` after `/repos/` in an issue's `repository_url`.
fn repository_at(body: &Value, endpoint: &str) -> Result<String, ReadError> {
    let url = str_at(body, "repository_url", endpoint)?;
    let (owner, name) = url
        .split_once("/repos/")
        .and_then(|(_, repository)| repository.split_once('/'))
        .filter(|(owner, name)| check_names(owner, name).is_ok())
        .ok_or_else(|| unexpected(endpoint))?;
    Ok(format!("{owner}/{name}"))
}

/// What one entry of an issue listing says beside its [`Issue`].
fn map_issue_details(body: &Value, endpoint: &str) -> Result<IssueDetails, ReadError> {
    let bad = || unexpected(endpoint);
    let fields = match body.get("issue_field_values") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Array(entries)) => named_values(entries),
        Some(_) => return Err(bad()),
    };
    let parent = match opt_str_at(body, "parent_issue_url", endpoint)? {
        None => None,
        Some(url) => Some(
            url.rsplit_once("/issues/")
                .and_then(|(_, number)| number.parse().ok())
                .map(IssueNumber)
                .ok_or_else(bad)?,
        ),
    };
    Ok(IssueDetails {
        status: status_name(body).ok_or_else(bad)?,
        fields,
        parent,
        sub_issues_completed: summary_total_at(body, "sub_issues_summary", "completed", endpoint)?,
    })
}

/// One entry of an issue listing as an [`IssueSummary`].
fn map_issue_summary(body: &Value, endpoint: &str) -> Result<IssueSummary, ReadError> {
    let person_assigned = match body.get("assignees") {
        None | Some(Value::Null) => false,
        Some(Value::Array(assignees)) => assignees.iter().any(|user| !user_is_bot(user)),
        Some(_) => return Err(unexpected(endpoint)),
    };
    Ok(IssueSummary {
        number: IssueNumber(u64_at(body, "number", endpoint)?),
        open: str_at(body, "state", endpoint)? == "open",
        labels: labels_at(body, endpoint)?,
        person_assigned,
        cut_title: mintswarm_domain::short_title::cut_title(&str_at(body, "title", endpoint)?),
        updated_at: utc_at(body, "updated_at", endpoint)?,
        closed_at: opt_utc_at(body, "closed_at", endpoint)?,
        blocked_by: summary_total_at(
            body,
            "issue_dependencies_summary",
            "total_blocked_by",
            endpoint,
        )?,
        sub_issues: summary_total_at(body, "sub_issues_summary", "total", endpoint)?,
        sub_issues_done: summary_total_at(body, "sub_issues_summary", "completed", endpoint)?,
    })
}

/// The names of the `labels` array, whose entries are label objects or bare names.
pub(crate) fn labels_at(body: &Value, endpoint: &str) -> Result<Vec<String>, ReadError> {
    let bad = || unexpected(endpoint);
    body.get("labels")
        .and_then(Value::as_array)
        .ok_or_else(bad)?
        .iter()
        .map(|label| match label {
            Value::String(name) => Some(name.clone()),
            other => other.get("name").and_then(Value::as_str).map(str::to_owned),
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)
}

/// The time at `key`, which must be `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn utc_at(body: &Value, key: &str, endpoint: &str) -> Result<String, ReadError> {
    let time = str_at(body, key, endpoint)?;
    parse_utc(&time)
        .map(|_| time)
        .ok_or_else(|| unexpected(endpoint))
}

/// The time at `key`, `None` for `null` or a missing key; any other value must be
/// `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn opt_utc_at(
    body: &Value,
    key: &str,
    endpoint: &str,
) -> Result<Option<String>, ReadError> {
    match opt_str_at(body, key, endpoint)? {
        Some(time) if parse_utc(&time).is_none() => Err(unexpected(endpoint)),
        time => Ok(time),
    }
}

/// The `assignees` of an issue, sorted by login and each once; `null` or a missing key gives
/// none.
fn assignees_at(body: &Value, endpoint: &str) -> Result<Vec<Assignee>, ReadError> {
    let mut assignees = match body.get("assignees") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(users)) => users
            .iter()
            .map(|user| {
                Ok(Assignee {
                    login: Login(
                        user.get("login")
                            .and_then(Value::as_str)
                            .ok_or_else(|| unexpected(endpoint))?
                            .to_owned(),
                    ),
                    bot: user_is_bot(user),
                })
            })
            .collect::<Result<Vec<_>, ReadError>>()?,
        Some(_) => return Err(unexpected(endpoint)),
    };
    assignees.sort();
    assignees.dedup_by(|a, b| a.login == b.login);
    Ok(assignees)
}

pub(crate) fn map_comment(body: &Value, endpoint: &str) -> Result<Comment, ReadError> {
    Ok(Comment {
        id: u64_at(body, "id", endpoint)?,
        author: login_at(body, "user", endpoint)?,
        author_is_bot: body.get("user").is_some_and(user_is_bot),
        body: text_at(body, "body", endpoint)?,
        created_at: str_at(body, "created_at", endpoint)?,
        updated_at: str_at(body, "updated_at", endpoint)?,
        url: str_at(body, "html_url", endpoint)?,
    })
}

/// One entry of `GET issues/{n}/artifacts`.
fn map_artifact_summary(body: &Value, endpoint: &str) -> Result<ArtifactSummary, ReadError> {
    Ok(ArtifactSummary {
        id: u64_at(body, "id", endpoint)?,
        number: u64_at(body, "number", endpoint)?,
        name: str_at(body, "name", endpoint)?,
        url: str_at(body, "html_url", endpoint)?,
    })
}

/// The answer of `GET issues/{n}/artifacts/{number}`: the artifact under `artifact`, beside its
/// versions.
fn map_artifact(body: &Value, endpoint: &str) -> Result<Artifact, ReadError> {
    let artifact = body.get("artifact").ok_or_else(|| unexpected(endpoint))?;
    Ok(Artifact {
        name: str_at(artifact, "name", endpoint)?,
        body: text_at(artifact, "body", endpoint)?,
    })
}

/// What a GraphQL reply says, before a caller maps it to its own error type.
#[derive(Debug)]
pub(crate) enum GraphQlReply {
    /// The reply's `data`, an object.
    Data(Value),
    /// The status is not a success.
    Refused,
    /// A non-empty `errors`, with only the errors' types.
    Errors(Vec<String>),
    /// A body that is not JSON, an `errors` that is not an array, or a `data` that is not an
    /// object.
    Unexpected,
}

/// Reads a GraphQL reply into a [`GraphQlReply`].
pub(crate) fn graphql_reply(reply: &Reply) -> GraphQlReply {
    if !reply.status.is_success() {
        return GraphQlReply::Refused;
    }
    let Ok(mut body) = serde_json::from_slice::<Value>(&reply.body) else {
        return GraphQlReply::Unexpected;
    };
    match body.get("errors") {
        None | Some(Value::Null) => {}
        Some(Value::Array(errors)) if errors.is_empty() => {}
        Some(Value::Array(errors)) => {
            return GraphQlReply::Errors(
                errors
                    .iter()
                    .map(|error| {
                        error
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned()
                    })
                    .collect(),
            );
        }
        Some(_) => return GraphQlReply::Unexpected,
    }
    match body.get_mut("data").map(Value::take) {
        Some(data @ Value::Object(_)) => GraphQlReply::Data(data),
        _ => GraphQlReply::Unexpected,
    }
}

/// The error of a reply whose status is not a success: [`ReadError::NotFound`] for a 404, and
/// [`ReadError::Status`] for any other.
fn refused(reply: Reply) -> ReadError {
    if reply.status == StatusCode::NOT_FOUND {
        ReadError::NotFound {
            endpoint: reply.endpoint,
        }
    } else {
        ReadError::Status {
            endpoint: reply.endpoint,
            status: reply.status.as_u16(),
        }
    }
}

pub(crate) fn unexpected(endpoint: &str) -> ReadError {
    ReadError::Unexpected {
        endpoint: endpoint.to_owned(),
    }
}

/// The string at `key`.
pub(crate) fn str_at(body: &Value, key: &str, endpoint: &str) -> Result<String, ReadError> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| unexpected(endpoint))
}

/// The string at `key`, or empty for `null` or a missing key.
pub(crate) fn text_at(body: &Value, key: &str, endpoint: &str) -> Result<String, ReadError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(unexpected(endpoint)),
    }
}

/// The string at `key`, `None` for `null` or a missing key.
pub(crate) fn opt_str_at(
    body: &Value,
    key: &str,
    endpoint: &str,
) -> Result<Option<String>, ReadError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(unexpected(endpoint)),
    }
}

pub(crate) fn u64_at(body: &Value, key: &str, endpoint: &str) -> Result<u64, ReadError> {
    body.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| unexpected(endpoint))
}

/// The non-zero id at `key`; a zero, a missing key or another shape is
/// [`ReadError::Unexpected`].
pub(crate) fn nonzero_u64_at(
    body: &Value,
    key: &str,
    endpoint: &str,
) -> Result<NonZeroU64, ReadError> {
    NonZeroU64::new(u64_at(body, key, endpoint)?).ok_or_else(|| unexpected(endpoint))
}

/// The count at `total` in the summary object at `summary`, as GitHub's issue body carries
/// `sub_issues_summary.total` and `issue_dependencies_summary.total_blocked_by`.
///
/// A missing or `null` summary reads as 0, as [`text_at`] reads a missing body as empty:
/// older API responses omit the summaries. A summary that is present but has no count is
/// refused.
pub(crate) fn summary_total_at(
    body: &Value,
    summary: &str,
    total: &str,
    endpoint: &str,
) -> Result<u64, ReadError> {
    match body.get(summary) {
        None | Some(Value::Null) => Ok(0),
        Some(object) => u64_at(object, total, endpoint),
    }
}

/// Whether the user object `user` is a bot, as [`is_bot`] decides from its `login` and `type`.
pub(crate) fn user_is_bot(user: &Value) -> bool {
    is_bot(
        user.get("login")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        user.get("type").and_then(Value::as_str),
    )
}

/// The `login` of the user object at `key`.
pub(crate) fn login_at(body: &Value, key: &str, endpoint: &str) -> Result<Login, ReadError> {
    body.get(key)
        .map(|user| str_at(user, "login", endpoint))
        .unwrap_or_else(|| Err(unexpected(endpoint)))
        .map(Login)
}
