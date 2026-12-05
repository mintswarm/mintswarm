//! Reads for the tracker corpus, design #848 §5.4, §7.1 and §8: every issue and pull request of
//! the repository updated since a time, every comment on them updated since a time, and one item
//! with its comments, each with the fields the corpus reads beside those of
//! [`Issue`](mintswarm_domain::tracker::Issue): the author's `author_association` as an
//! [`AuthorAssociation`], the milestone's title, and for a pull request its `merged_at`.
//!
//! The two repository-wide listings keep pull requests, read every page with no
//! [`MAX_PAGES`](crate::MAX_PAGES) bound, and go around the ETag cache: each sync asks a new
//! `since`, so its pages are never read twice, and they would push out the entries the other
//! reads revalidate. Each is built on a one-page read that says whether more pages follow, so a
//! caller can resume a long listing by page. The per-item read goes through the cache, as
//! [`GitHubReads::read_issue`] does. A saved issue reply or comments page is mapped the same way
//! by [`GitHubReads::corpus_item_of`] and [`corpus_comments_of`].
//!
//! A missing or `null` `author_association` reads as an untrusted
//! [`AuthorAssociation::Other`] with an empty value, so one missing field never stops a sync;
//! one that is present but not a string is [`ReadError::Unexpected`].

use serde_json::Value;

use mintswarm_domain::corpus::AuthorAssociation;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Cursor, IssueType, Kinds, Login};

use crate::reads::{
    GitHubReads, PER_PAGE, ReadError, labels_at, login_at, opt_utc_at, str_at, summary_total_at,
    text_at, u64_at, unexpected, user_is_bot, utc_at,
};
use crate::rest::path_segment;
use crate::secret::Token;
use crate::token::http_date_to_rfc3339;

/// The endpoint a saved issue reply's errors name.
const SAVED_ISSUE: &str = "saved issue reply";
/// The endpoint a saved comments page's errors name.
const SAVED_COMMENTS: &str = "saved comments page";

/// An issue or pull request as the corpus reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusItem {
    pub number: IssueNumber,
    pub title: String,
    /// The body; empty for a `null` one.
    pub body: String,
    /// Whether its `state` is `open`.
    pub open: bool,
    pub labels: Vec<String>,
    /// The GitHub issue type's name as given, such as `Idea`; `None` without a type.
    pub type_name: Option<String>,
    /// The kind the client's [`Kinds`] resolves from the type and labels.
    pub issue_type: Option<IssueType>,
    pub author: Login,
    pub author_is_bot: bool,
    /// The author's `author_association`.
    pub author_association: AuthorAssociation,
    /// The milestone's title; `None` without a milestone.
    pub milestone: Option<String>,
    pub url: String,
    /// When it was opened, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub created_at: String,
    /// When it was last updated, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub updated_at: String,
    /// When it was closed, as `YYYY-MM-DDTHH:MM:SSZ`; `None` while it is open.
    pub closed_at: Option<String>,
    /// What makes it a pull request; `None` for an issue.
    pub pull_request: Option<CorpusPull>,
    /// How many sub-issues it has, from `sub_issues_summary.total`; 0 without the summary.
    pub sub_issues: u64,
    /// How many issues block it, from `issue_dependencies_summary.total_blocked_by`; 0 without
    /// the summary.
    pub blocked_by: u64,
}

/// The pull-request part of a [`CorpusItem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusPull {
    /// When it was merged, as `YYYY-MM-DDTHH:MM:SSZ`; `None` while it is not merged.
    pub merged_at: Option<String>,
}

/// A comment on an issue or a pull request's conversation, as the corpus reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusComment {
    pub id: u64,
    /// The issue or pull request it is on, from the number at the end of its `issue_url`.
    pub issue: IssueNumber,
    pub author: Login,
    pub author_is_bot: bool,
    /// The author's `author_association`.
    pub author_association: AuthorAssociation,
    /// The body; empty for a `null` one.
    pub body: String,
    /// As `YYYY-MM-DDTHH:MM:SSZ`.
    pub created_at: String,
    /// As `YYYY-MM-DDTHH:MM:SSZ`.
    pub updated_at: String,
    pub url: String,
}

/// One page of a corpus listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusPage<T> {
    pub entries: Vec<T>,
    /// The reply's `Date`, as `YYYY-MM-DDTHH:MM:SSZ`: GitHub's clock, not this host's.
    pub date: String,
    /// Whether a page follows: the `Link` header's `rel="next"`, or without a `Link`, a full page.
    pub more: bool,
}

/// Every issue and pull request a corpus listing found, with GitHub's clock at its first reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusItemList {
    pub items: Vec<CorpusItem>,
    /// The first reply's `Date`, as `YYYY-MM-DDTHH:MM:SSZ`: the next listing's `since`.
    pub date: String,
}

/// Every comment a corpus listing found, with GitHub's clock at its first reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusCommentList {
    pub comments: Vec<CorpusComment>,
    /// The first reply's `Date`, as `YYYY-MM-DDTHH:MM:SSZ`: the next listing's `since`.
    pub date: String,
}

/// An item and its comments since a cursor, as [`GitHubReads::read_corpus_item`] reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorpusItemRead {
    pub item: CorpusItem,
    pub comments: Vec<CorpusComment>,
    /// The latest comment `updated_at` read; with no comments, the `since` given, or the item's
    /// `created_at` without one.
    pub cursor: Cursor,
}

impl GitHubReads {
    /// Page `page` (from 1) of the repository's issues and pull requests, open and closed,
    /// updated at or after `since` (`YYYY-MM-DDTHH:MM:SSZ`), [`PER_PAGE`] a page, outside the
    /// ETag cache.
    ///
    /// A reply that is not an array of items, or has no `Date` in IMF-fixdate form, is
    /// [`ReadError::Unexpected`]; a 404 is [`ReadError::NotFound`] and any other refusal
    /// [`ReadError::Status`].
    pub async fn read_corpus_items_page(
        &self,
        token: &Token,
        since: Option<&str>,
        page: u32,
    ) -> Result<CorpusPage<CorpusItem>, ReadError> {
        let mut path = format!("{}/issues?state=all", self.repo_path());
        if let Some(since) = since {
            path.push_str(&format!("&since={}", path_segment(since)));
        }
        self.corpus_page(token, &path, page, |item, endpoint| {
            map_item(self.kinds(), item, endpoint)
        })
        .await
    }

    /// Page `page` (from 1) of the comments on every issue and pull request of the repository,
    /// updated at or after `since` (`YYYY-MM-DDTHH:MM:SSZ`), [`PER_PAGE`] a page, outside the
    /// ETag cache. Errors are those of [`GitHubReads::read_corpus_items_page`], and a comment
    /// whose `issue_url` does not end in an issue number is [`ReadError::Unexpected`].
    pub async fn read_corpus_comments_page(
        &self,
        token: &Token,
        since: Option<&str>,
        page: u32,
    ) -> Result<CorpusPage<CorpusComment>, ReadError> {
        let mut path = format!("{}/issues/comments", self.repo_path());
        if let Some(since) = since {
            path.push_str(&format!("?since={}", path_segment(since)));
        }
        self.corpus_page(token, &path, page, map_comment).await
    }

    /// Every issue and pull request updated at or after `since`, read page by page with
    /// [`GitHubReads::read_corpus_items_page`] until no page follows, with no page bound, and
    /// the first reply's `Date`.
    ///
    /// `since` is inclusive, so an item updated at the cursor comes back again: callers
    /// deduplicate by number.
    pub async fn list_corpus_items(
        &self,
        token: &Token,
        since: Option<&str>,
    ) -> Result<CorpusItemList, ReadError> {
        let first = self.read_corpus_items_page(token, since, 1).await?;
        let mut items = first.entries;
        let (mut page, mut more) = (1, first.more);
        while more {
            page += 1;
            let read = self.read_corpus_items_page(token, since, page).await?;
            items.extend(read.entries);
            more = read.more;
        }
        Ok(CorpusItemList {
            items,
            date: first.date,
        })
    }

    /// Every comment updated at or after `since`, read page by page with
    /// [`GitHubReads::read_corpus_comments_page`] until no page follows, with no page bound,
    /// and the first reply's `Date`.
    ///
    /// `since` is inclusive, so a comment updated at the cursor comes back again: callers
    /// deduplicate by id.
    pub async fn list_corpus_comments(
        &self,
        token: &Token,
        since: Option<&str>,
    ) -> Result<CorpusCommentList, ReadError> {
        let first = self.read_corpus_comments_page(token, since, 1).await?;
        let mut comments = first.entries;
        let (mut page, mut more) = (1, first.more);
        while more {
            page += 1;
            let read = self.read_corpus_comments_page(token, since, page).await?;
            comments.extend(read.entries);
            more = read.more;
        }
        Ok(CorpusCommentList {
            comments,
            date: first.date,
        })
    }

    /// `issue`, an issue or a pull request, and its comments updated at or after `since`, all
    /// of them without it, read as [`GitHubReads::read_issue`] reads them: through the ETag
    /// cache, its comments bounded by [`MAX_PAGES`](crate::MAX_PAGES), and the cursor computed
    /// the same way.
    pub async fn read_corpus_item(
        &self,
        token: &Token,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<CorpusItemRead, ReadError> {
        let path = self.issue_path(issue.0);
        let body = self.get(token, &path).await?;
        let item = map_item(self.kinds(), &body, &format!("GET {path}"))?;
        let mut comments_path = format!("{path}/comments");
        if let Some(Cursor(since)) = &since {
            comments_path.push_str(&format!("?since={}", path_segment(since)));
        }
        let endpoint = format!("GET {comments_path}");
        let comments = self
            .get_paged(token, &comments_path, None)
            .await?
            .iter()
            .map(|comment| map_comment(comment, &endpoint))
            .collect::<Result<Vec<_>, _>>()?;
        let cursor = comments
            .iter()
            .map(|comment| comment.updated_at.as_str())
            .max()
            .map(|latest| Cursor(latest.to_owned()))
            .or(since)
            .unwrap_or_else(|| Cursor(item.created_at.clone()));
        Ok(CorpusItemRead {
            item,
            comments,
            cursor,
        })
    }

    /// A saved issue reply, such as [`GitHubReads::read_issue_reply`] gives, as a
    /// [`CorpusItem`], with this client's [`Kinds`]. A reply of another shape is
    /// [`ReadError::Unexpected`].
    pub fn corpus_item_of(&self, body: &Value) -> Result<CorpusItem, ReadError> {
        map_item(self.kinds(), body, SAVED_ISSUE)
    }

    /// One page of the list at `path` (which may carry a query), mapped with `map`.
    async fn corpus_page<T>(
        &self,
        token: &Token,
        path: &str,
        page: u32,
        map: impl Fn(&Value, &str) -> Result<T, ReadError>,
    ) -> Result<CorpusPage<T>, ReadError> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let page_path = format!("{path}{separator}per_page={PER_PAGE}&page={page}");
        let endpoint = format!("GET {page_path}");
        let reply = self.get_uncached(token, &page_path).await?;
        let date = reply
            .date
            .as_deref()
            .and_then(http_date_to_rfc3339)
            .ok_or_else(|| unexpected(&endpoint))?;
        let list = reply.body.as_array().ok_or_else(|| unexpected(&endpoint))?;
        let more = reply.next.unwrap_or(list.len() >= PER_PAGE);
        let entries = list
            .iter()
            .map(|entry| map(entry, &endpoint))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CorpusPage {
            entries,
            date,
            more,
        })
    }
}

/// A saved page of comments, such as [`GitHubReads::read_comments_page_reply`] gives, as
/// [`CorpusComment`]s. A page that is not an array, or a comment of another shape, is
/// [`ReadError::Unexpected`].
pub fn corpus_comments_of(page: &Value) -> Result<Vec<CorpusComment>, ReadError> {
    page.as_array()
        .ok_or_else(|| unexpected(SAVED_COMMENTS))?
        .iter()
        .map(|comment| map_comment(comment, SAVED_COMMENTS))
        .collect()
}

/// An issue or pull request in GitHub's shape as a [`CorpusItem`].
fn map_item(kinds: &Kinds, body: &Value, endpoint: &str) -> Result<CorpusItem, ReadError> {
    let labels = labels_at(body, endpoint)?;
    let type_name = body
        .get("type")
        .and_then(|kind| kind.get("name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let issue_type = kinds.resolve(type_name.as_deref(), &labels);
    let pull_request = match body.get("pull_request") {
        None | Some(Value::Null) => None,
        Some(pull @ Value::Object(_)) => Some(CorpusPull {
            merged_at: opt_utc_at(pull, "merged_at", endpoint)?,
        }),
        Some(_) => return Err(unexpected(endpoint)),
    };
    let milestone = match body.get("milestone") {
        None | Some(Value::Null) => None,
        Some(milestone) => Some(str_at(milestone, "title", endpoint)?),
    };
    Ok(CorpusItem {
        number: IssueNumber(u64_at(body, "number", endpoint)?),
        title: str_at(body, "title", endpoint)?,
        body: text_at(body, "body", endpoint)?,
        open: str_at(body, "state", endpoint)? == "open",
        labels,
        type_name,
        issue_type,
        author: login_at(body, "user", endpoint)?,
        author_is_bot: body.get("user").is_some_and(user_is_bot),
        author_association: association_at(body, endpoint)?,
        milestone,
        url: str_at(body, "html_url", endpoint)?,
        created_at: utc_at(body, "created_at", endpoint)?,
        updated_at: utc_at(body, "updated_at", endpoint)?,
        closed_at: opt_utc_at(body, "closed_at", endpoint)?,
        pull_request,
        sub_issues: summary_total_at(body, "sub_issues_summary", "total", endpoint)?,
        blocked_by: summary_total_at(
            body,
            "issue_dependencies_summary",
            "total_blocked_by",
            endpoint,
        )?,
    })
}

/// A comment in GitHub's shape as a [`CorpusComment`].
fn map_comment(body: &Value, endpoint: &str) -> Result<CorpusComment, ReadError> {
    Ok(CorpusComment {
        id: u64_at(body, "id", endpoint)?,
        issue: issue_of_url(&str_at(body, "issue_url", endpoint)?)
            .ok_or_else(|| unexpected(endpoint))?,
        author: login_at(body, "user", endpoint)?,
        author_is_bot: body.get("user").is_some_and(user_is_bot),
        author_association: association_at(body, endpoint)?,
        body: text_at(body, "body", endpoint)?,
        created_at: utc_at(body, "created_at", endpoint)?,
        updated_at: utc_at(body, "updated_at", endpoint)?,
        url: str_at(body, "html_url", endpoint)?,
    })
}

/// The `author_association`: missing or `null` is an untrusted [`AuthorAssociation::Other`]
/// with an empty value, and any other value that is not a string is refused.
fn association_at(body: &Value, endpoint: &str) -> Result<AuthorAssociation, ReadError> {
    match body.get("author_association") {
        None | Some(Value::Null) => Ok(AuthorAssociation::Other(String::new())),
        Some(Value::String(value)) => Ok(AuthorAssociation::parse(value)),
        Some(_) => Err(unexpected(endpoint)),
    }
}

/// The issue number after the last `/issues/` of `url`, which must be all decimal digits.
fn issue_of_url(url: &str) -> Option<IssueNumber> {
    let (_, number) = url.rsplit_once("/issues/")?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().map(IssueNumber)
}
