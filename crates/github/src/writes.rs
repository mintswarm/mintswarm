//! Writes to issue content as an App's installation, design §6.3–§6.4: a `+1` reaction on a
//! comment, a comment's edited body, an artifact created or its body updated, an issue created
//! with its labels and an optional type and milestone ([`IssueWrites::create_issue`]), an issue
//! read back as a create answers ([`IssueWrites::read_issue`]), an issue's assignees added or
//! removed, an issue's type set, an issue closed or reopened ([`IssueWrites::set_issue_state`]),
//! an issue closed with a reason and, for a duplicate, the issue it duplicates
//! ([`IssueWrites::close_issue`]), and an issue's links added: a blocker
//! ([`IssueWrites::add_blocked_by`]) and a sub-issue ([`IssueWrites::add_sub_issue`]). It also
//! lists the issues a creator opened since a given time ([`IssueWrites::recent_issues`]).
//!
//! Every write but a create is safe to repeat: GitHub answers a repeated `+1` with the reaction
//! it already holds, an edit or an update sets the body whatever it held, setting a type sets it
//! whatever it was, setting an issue's state sets it whatever it was, closing an issue with a
//! reason closes it whatever it was, and adding a login
//! already assigned or removing one no longer assigned leaves the assignees as they are. So
//! those writes are retried as idempotent requests. A create repeated after it landed would make
//! a second artifact, so it is sent as a create with a probe: after an attempt that may have
//! landed, the issue's artifacts are listed, and the one artifact with the name and the body sent
//! is taken as the landed attempt instead of sending again. As each attempt of any write changes
//! content, each attempt takes a grant from a [`ContentLimiter`] first. A write waits for its first
//! grant for no longer than one call may take; when the limiter asks for more, it ends unsent.
//!
//! An issue is created with a probe as well: its creator's issues are listed newest first, and the
//! one issue with the title and the body sent is taken as the landed attempt. GitHub's listing
//! lags a few seconds behind a create, so the probe reads it again after each of the listing
//! waits ([`LISTING_WAITS`] by default) before it answers that it cannot tell, and the create is
//! then never sent again.
//!
//! A close changes the reason of an issue already closed without reopening it. GitHub ignores
//! `state_reason` unless the state changes, so when the answer to the close keeps another reason,
//! the close sends the issue's `status` too, which updates the reason as needed. It answers with
//! the state and the reason GitHub then holds, and the caller compares them with what it sent.
//!
//! The recent listing reads the issues list, `issues?creator=...&sort=created`, as the create's
//! probe does, not the search API, which lags further behind a create.
//!
//! A link is sent as a create with a probe too: a blocker probes the issue's blocked-by list for
//! the blocker's id, and a sub-issue probes the child's parent for the parent's number. GitHub
//! answers a link that is already there with a 422, so a final 422 asks the probe once: a link
//! that is there is [`LinkWrite::Present`], and anything else stays the 422. A sub-issue is never
//! sent with `replace_parent`, so a child that has another parent is never moved.
//!
//! An artifact name is checked before any request: an empty or blank name, or one holding a
//! colon or a comma, which GitHub refuses, is [`WriteError::InvalidName`].
//!
//! A 403 that is not a rate limit is [`WriteError::Refused`]: the installation may not change
//! the item. It is told by its status alone; GitHub's wording is never read.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::retry::{Exhausted, Failure, RetryPolicy};
use mintswarm_domain::time::{format_utc_seconds, parse_utc_seconds};
use mintswarm_domain::tracker::{Artifact, CloseReason, Comment, IssueState, Login};

use crate::assignees::assignee_logins;
use crate::limit::ContentLimiter;
use crate::reads::{MAX_PAGES, PER_PAGE, map_comment, str_at, text_at, u64_at};
use crate::rest::{ClientError, Reply, Rest, check_names, path_segment};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// Why a write failed. No variant carries a token or a body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WriteError {
    /// GitHub has no such item, or does not show it to the token.
    #[error("{endpoint}: not found")]
    NotFound {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub refused the change with a 403 that is not a rate limit: the installation may not
    /// change the item.
    #[error("{endpoint}: refused")]
    Refused {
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
    /// The write kept failing transiently until its retries ran out; it may have landed, but
    /// not when it made no attempt, as when a rate limit's pause was too long to wait out.
    #[error(transparent)]
    Exhausted(#[from] Exhausted),
    /// The answer is not JSON of the expected shape, or a list needs more than [`MAX_PAGES`]
    /// pages.
    #[error("{endpoint}: not the expected JSON")]
    Unexpected {
        /// The method and path.
        endpoint: String,
    },
    /// The artifact name is empty or blank, or holds a colon or a comma, which GitHub refuses.
    /// It was refused locally: nothing was sent.
    #[error("the artifact name is empty, or holds a colon or a comma")]
    InvalidName,
    /// Two or more artifacts on the issue carry the name, so it names no one artifact to
    /// update. Raised after the list, before any write: nothing was written.
    #[error("{endpoint}: more than one artifact with the name")]
    DuplicateName {
        /// The method and path of the list.
        endpoint: String,
    },
}

/// What a link write found: the link was added, or it was already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkWrite {
    /// The write added the link.
    Added,
    /// GitHub refused the write with a 422, and the link was there when the probe read it.
    Present,
}

/// How [`IssueWrites::close_issue`] closes an issue: completed, not planned, or as a duplicate of
/// another issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueClose {
    /// Closed as completed.
    Completed,
    /// Closed as not planned.
    NotPlanned,
    /// Closed as a duplicate of another issue.
    Duplicate {
        /// The database id of the issue this one duplicates, not its number.
        of: u64,
    },
}

/// An issue's state and reason as GitHub answers a close.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedIssue {
    /// The state GitHub holds, `closed` after a close.
    pub state: String,
    /// The reason GitHub holds, `None` when it holds none.
    pub state_reason: Option<String>,
}

/// An issue's title and body as GitHub answers a text update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditedIssue {
    pub title: String,
    /// Its body, empty when it has none.
    pub body: String,
}

/// An issue the recent listing found: its number, id, URL, text, state and creation time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentIssue {
    pub number: IssueNumber,
    /// Its database id, which a sub-issue, a blocker link or a duplicate close names.
    pub id: u64,
    /// Where people read it.
    pub url: String,
    pub title: String,
    /// Its body, empty when it has none.
    pub body: String,
    /// `open` or `closed`, as GitHub holds it.
    pub state: String,
    /// Why it was closed, as GitHub holds it, `None` when it holds no reason.
    pub state_reason: Option<String>,
    /// When it was created, to the second.
    pub created_at: SystemTime,
}

/// GitHub's name of a close reason.
fn reason_name(reason: CloseReason) -> &'static str {
    match reason {
        CloseReason::Completed => "completed",
        CloseReason::NotPlanned => "not_planned",
        CloseReason::Duplicate => "duplicate",
    }
}

/// The body of the PATCH that puts an issue in `state`.
fn state_body(state: IssueState) -> Value {
    match state {
        IssueState::Open => serde_json::json!({ "state": "open" }),
        IssueState::Closed(reason) => {
            serde_json::json!({ "state": "closed", "state_reason": reason_name(reason) })
        }
    }
}

/// The close reason `close` closes with.
fn close_reason(close: IssueClose) -> CloseReason {
    match close {
        IssueClose::Completed => CloseReason::Completed,
        IssueClose::NotPlanned => CloseReason::NotPlanned,
        IssueClose::Duplicate { .. } => CloseReason::Duplicate,
    }
}

/// `body` with the duplicated issue's id added when `close` is a duplicate.
fn with_duplicate_target(mut body: Value, close: IssueClose) -> Value {
    if let IssueClose::Duplicate { of } = close {
        body["duplicate_issue_id"] = Value::from(of);
    }
    body
}

/// The body of the PATCH that closes an issue as `close`: the state, the reason, and for a
/// duplicate the duplicated issue's id.
fn close_body(close: IssueClose) -> Value {
    with_duplicate_target(state_body(IssueState::Closed(close_reason(close))), close)
}

/// The body of the PATCH that changes a closed issue's reason to `close`'s through its status:
/// `Done`, `Not planned` or `Duplicate`, and for a duplicate the duplicated issue's id, which
/// GitHub requires with `Duplicate`.
fn status_body(close: IssueClose) -> Value {
    let status = match close {
        IssueClose::Completed => "Done",
        IssueClose::NotPlanned => "Not planned",
        IssueClose::Duplicate { .. } => "Duplicate",
    };
    with_duplicate_target(serde_json::json!({ "status": status }), close)
}

/// The state and the reason in a close's answer.
fn closed_issue(reply: &Reply) -> Result<ClosedIssue, WriteError> {
    let value = json(reply)?;
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| unexpected(reply))?;
    let state_reason = match value.get("state_reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) => Some(reason.clone()),
        Some(_) => return Err(unexpected(reply)),
    };
    Ok(ClosedIssue {
        state: state.to_owned(),
        state_reason,
    })
}

/// The waits between the reads of an issue create's probe: it reads its creator's listing, then
/// again after 5 s and after 10 s more, three reads in all.
pub const LISTING_WAITS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(10)];

/// An issue to create: its title, body and labels, and an optional GitHub type name and milestone
/// number, each sent only when set.
#[derive(Clone, Copy, Debug)]
pub struct NewIssue<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub labels: &'a [String],
    /// The name of the issue's GitHub type, `None` for none; sent only when set, as the milestone
    /// is.
    pub type_name: Option<&'a str>,
    /// The number of the milestone to put the issue in, `None` for none; sent only when set.
    pub milestone: Option<u64>,
}

/// An issue as GitHub answered its create, or as the probe found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedIssue {
    pub number: IssueNumber,
    /// Its database id, which a sub-issue or a blocker link names.
    pub id: u64,
    /// Where people read it.
    pub url: String,
    /// The name of the type GitHub holds, `None` when it holds none.
    pub type_name: Option<String>,
    /// The names of the labels GitHub holds, in its order.
    pub labels: Vec<String>,
    /// The number of the milestone GitHub holds, `None` when it holds none.
    pub milestone: Option<u64>,
}

/// The artifacts of one issue that carry one name, as a paged list found them.
struct Named {
    /// The list's method and path, without its paging query.
    endpoint: String,
    /// The last page's reply.
    reply: Reply,
    /// The list entries whose name is the name, byte for byte.
    entries: Vec<Value>,
}

/// Reacts to, edits, creates and updates the issue content of one repository, and adds and
/// removes its issues' assignees, with a token its caller passes in.
#[derive(Debug)]
pub struct IssueWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
    /// The waits between the reads of an issue create's probe.
    listing_waits: Vec<Duration>,
}

impl IssueWrites {
    /// Writes to `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)), budgeted by `limiter`. It retries with the default
    /// [`RetryPolicy`] and pauses every later call after a rate limit that names a wait.
    pub fn new(
        api_base: &str,
        owner: &str,
        repo: &str,
        limiter: Arc<ContentLimiter>,
    ) -> Result<Self, ClientError> {
        check_names(owner, repo)?;
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            limiter,
            listing_waits: LISTING_WAITS.to_vec(),
        })
    }

    /// The writes retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The writes whose issue create probes its creator's listing once, then again after each of
    /// `waits`, in place of [`LISTING_WAITS`].
    #[must_use]
    pub fn with_listing_waits(mut self, waits: Vec<Duration>) -> Self {
        self.listing_waits = waits;
        self
    }

    /// The permissions a token for these writes asks for, from its
    /// [`TokenClient`](crate::TokenClient): writing issues and pull requests, and reading the
    /// repository's metadata. The plane edits and reacts to comments, and releases assignees,
    /// on pull request numbers too, which rest on its pull requests write.
    pub fn permissions() -> Permissions {
        Permissions::write(["issues", "pull_requests"]).and(Permissions::read(["metadata"]))
    }

    /// Reacts `+1` to the issue comment `comment_id`. A comment that already carries this
    /// installation's `+1` keeps that one reaction, and the call succeeds.
    pub async fn react_plus_one(&self, token: &Token, comment_id: u64) -> Result<(), WriteError> {
        self.react(token, comment_id).await.map(drop)
    }

    /// Reacts `+1` to the issue comment `comment_id`, as
    /// [`react_plus_one`](IssueWrites::react_plus_one) does, and returns the `id` of the reaction
    /// GitHub answers with: the new one, or the one the token's user or installation already
    /// holds. An answer without an `id` is [`WriteError::Unexpected`].
    pub async fn react(&self, token: &Token, comment_id: u64) -> Result<u64, WriteError> {
        let path = format!(
            "{}/issues/comments/{comment_id}/reactions",
            self.repo_path()
        );
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: GitHub answers a repeated `+1` by the same installation with 200 and the
        // reaction it already holds, so a retried attempt adds no second one.
        let sent = self
            .rest
            .post_idempotent_gated(&path, token, &serde_json::json!({ "content": "+1" }), gate)
            .await;
        let reply = self.success(sent)?;
        json(&reply)?
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| unexpected(&reply))
    }

    /// Sets the body of the issue comment `comment_id` to `body`, and returns the comment as
    /// GitHub then holds it.
    pub async fn edit_comment(
        &self,
        token: &Token,
        comment_id: u64,
        body: &str,
    ) -> Result<Comment, WriteError> {
        let path = format!("{}/issues/comments/{comment_id}", self.repo_path());
        let reply = self.patch(token, &path, body).await?;
        let value = json(&reply)?;
        map_comment(&value, &reply.endpoint).map_err(|_| unexpected(&reply))
    }

    /// Sets the body of the artifact numbered `number` on `issue` (its per-issue number, not
    /// its id) to `body`, in place, and returns the artifact as GitHub then holds it.
    pub async fn update_artifact(
        &self,
        token: &Token,
        issue: IssueNumber,
        number: u64,
        body: &str,
    ) -> Result<Artifact, WriteError> {
        let path = format!("{}/issues/{}/artifacts/{number}", self.repo_path(), issue.0);
        let reply = self.patch(token, &path, body).await?;
        let value = json(&reply)?;
        artifact_of(&value, &reply)
    }

    /// Creates an artifact named `name` with `body` on `issue`, once, and returns it as GitHub
    /// answers.
    ///
    /// `name` must pass the local check, or the call is [`WriteError::InvalidName`] before any
    /// request. The POST sends the name and the body only, and its reply is read as a top-level
    /// object with `name` and `body`; neither shape is recorded yet, so both are unverified
    /// until a live call. Each attempt waits until the limiter grants it one request. After an
    /// attempt that may have landed, the issue's artifacts are listed: none with the name sends
    /// again, exactly one holding `body` is returned as the landed attempt, and one holding
    /// another body, which may have had the name before the call, two or more, or a list that
    /// fails, end the call in [`WriteError::Exhausted`] rather than risk a duplicate or take
    /// that artifact for this call's. A rate
    /// limit that ends the call with a named wait also pauses the limiter for that long.
    pub async fn create_artifact(
        &self,
        token: &Token,
        issue: IssueNumber,
        name: &str,
        body: &str,
    ) -> Result<Artifact, WriteError> {
        check_artifact_name(name)?;
        let issue = issue.0;
        let path = self.artifacts_path(issue);
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let probe: Probe<'_> =
            Box::new(move || Box::pin(self.probe_created(token, issue, name, body)));
        // Every attempt is a content-creating request, so each takes a grant of its own.
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self
            .rest
            .create(
                &path,
                token,
                &serde_json::json!({ "name": name, "body": body }),
                probe,
                gate,
            )
            .await;
        let reply = self.success(created)?;
        let value = json(&reply)?;
        artifact_of(&value, &reply)
    }

    /// Publishes `body` as the artifact named `name` on `issue`: lists the issue's artifacts,
    /// updates the one with that name in place, or creates it when there is none, so a second
    /// call, or a rerun after a lost reply, leaves one artifact. Names match byte for byte.
    ///
    /// `name` is checked as [`create_artifact`](IssueWrites::create_artifact) checks it, before
    /// any request. Two or more artifacts with the name are [`WriteError::DuplicateName`], and
    /// nothing is written. A writer racing on the same name between the list and the create can
    /// leave two artifacts, and every later call then fails that way.
    pub async fn create_or_update_artifact(
        &self,
        token: &Token,
        issue: IssueNumber,
        name: &str,
        body: &str,
    ) -> Result<Artifact, WriteError> {
        check_artifact_name(name)?;
        let named = self.artifacts_named(token, issue.0, name).await?;
        match named.entries.as_slice() {
            [] => self.create_artifact(token, issue, name, body).await,
            [entry] => {
                let number = u64_at(entry, "number", &named.endpoint).map_err(|_| {
                    WriteError::Unexpected {
                        endpoint: named.endpoint.clone(),
                    }
                })?;
                self.update_artifact(token, issue, number, body).await
            }
            _ => Err(WriteError::DuplicateName {
                endpoint: named.endpoint,
            }),
        }
    }

    /// Assigns `logins` to `issue`, and returns the logins the issue is assigned to as GitHub
    /// answers. GitHub leaves out, without an error, a login it cannot assign, so the caller
    /// checks the answer.
    pub async fn add_assignees(
        &self,
        token: &Token,
        issue: IssueNumber,
        logins: &[Login],
    ) -> Result<Vec<Login>, WriteError> {
        let path = self.assignees_path(issue);
        let body = assignees_body(logins);
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: a login already assigned stays assigned once, so a retried attempt adds
        // nothing a landed one did not.
        let sent = self
            .rest
            .post_idempotent_gated(&path, token, &body, gate)
            .await;
        assignees_of(&self.success(sent)?)
    }

    /// Removes `logins` from `issue`'s assignees, and returns the logins the issue is assigned
    /// to as GitHub answers. GitHub may keep, without an error, a login it does not remove, so
    /// the caller checks the answer.
    pub async fn remove_assignees(
        &self,
        token: &Token,
        issue: IssueNumber,
        logins: &[Login],
    ) -> Result<Vec<Login>, WriteError> {
        let path = self.assignees_path(issue);
        let body = assignees_body(logins);
        self.limiter
            .first_grant(self.rest.total(), "DELETE", &path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: removing a login no longer assigned leaves the assignees as they are, so a
        // retried attempt removes nothing a landed one did not.
        let sent = self
            .rest
            .delete_gated(&path, token, Some(&body), gate)
            .await;
        assignees_of(&self.success(sent)?)
    }

    /// Sets `issue`'s GitHub type to the type named `name`, with one PATCH of `{"type": name}`
    /// to the issue, and returns the type's name in GitHub's answer, `None` when the answer
    /// holds no type. The caller compares it with `name`: GitHub may answer without the type it
    /// was sent.
    pub async fn set_issue_type(
        &self,
        token: &Token,
        issue: IssueNumber,
        name: &str,
    ) -> Result<Option<String>, WriteError> {
        let path = format!("{}/issues/{}", self.repo_path(), issue.0);
        // Idempotent: the PATCH sets the type whatever it was, so a retried attempt sets it again.
        let reply = self
            .patch_json(token, &path, &serde_json::json!({ "type": name }))
            .await?;
        let value = json(&reply)?;
        match value.get("type") {
            None | Some(Value::Null) => Ok(None),
            Some(kind) => kind
                .get("name")
                .and_then(Value::as_str)
                .map(|found| Some(found.to_owned()))
                .ok_or_else(|| unexpected(&reply)),
        }
    }

    /// Puts `issue` in `state`, with one PATCH to the issue: `{"state": "open"}` to reopen it,
    /// or `{"state": "closed", "state_reason": reason}` to close it, the reason `completed`,
    /// `not_planned` or `duplicate`. An issue already in that state is answered as a change.
    ///
    /// It is for toggling an issue between open and closed, and does not read GitHub's answer:
    /// a close that names the duplicated issue, changes a closed issue's reason, or is checked
    /// against the reason GitHub holds uses [`close_issue`](IssueWrites::close_issue).
    pub async fn set_issue_state(
        &self,
        token: &Token,
        issue: IssueNumber,
        state: IssueState,
    ) -> Result<(), WriteError> {
        let path = format!("{}/issues/{}", self.repo_path(), issue.0);
        // Idempotent: the PATCH sets the state whatever it was, so a retried attempt sets it
        // again.
        self.patch_json(token, &path, &state_body(state)).await?;
        Ok(())
    }

    /// Closes `issue` as `close`, also when it is already closed with another reason, without
    /// reopening it, and returns the state and the reason GitHub then holds. Use it for a close
    /// with a reason checked against GitHub's answer or with a duplicate target;
    /// [`set_issue_state`](IssueWrites::set_issue_state) only toggles open and closed.
    ///
    /// It sends one PATCH to the issue of `{"state": "closed", "state_reason": reason}`, the
    /// reason `completed`, `not_planned` or `duplicate`, and for a duplicate
    /// `"duplicate_issue_id": of` too. GitHub's REST reference for updating an issue documents
    /// `duplicate_issue_id` as "The ID of the issue that this issue duplicates, used when marking
    /// this issue as a duplicate with `status: Duplicate` or `state_reason: duplicate`"; the
    /// tests' request and reply fixtures are written by hand to that reference, not recorded
    /// from a live call.
    ///
    /// The same reference says `state_reason` is "Ignored unless `state` is changed", and that
    /// setting the issue's `status` (`Done`, `Not planned` or `Duplicate`) "also updates `state`
    /// and `state_reason` as needed". So when the answer holds another reason, as for an issue
    /// already closed as completed, a second PATCH sends `{"status": status}`, with
    /// `duplicate_issue_id` for `Duplicate`, which the reference requires, and its answer is
    /// returned. The state fields go first, so an open issue's close needs no status, and an
    /// issue already closed with the reason sent takes one PATCH and is left as it is. The
    /// caller still compares [`ClosedIssue::state_reason`] with what it sent. The duplicate target
    /// cannot be checked from the answer: [`ClosedIssue`] holds no field for it, and the reference
    /// documents none in the issue GitHub answers with.
    ///
    /// Both PATCHes are idempotent and retried, each attempt behind a grant. A 403 that is not a
    /// rate limit is [`WriteError::Refused`].
    pub async fn close_issue(
        &self,
        token: &Token,
        issue: IssueNumber,
        close: IssueClose,
    ) -> Result<ClosedIssue, WriteError> {
        let path = self.issue_path(issue.0);
        let reason = reason_name(close_reason(close));
        // Idempotent: the PATCH closes the issue whatever it was, so a retried attempt closes it
        // again.
        let reply = self.patch_json(token, &path, &close_body(close)).await?;
        let closed = closed_issue(&reply)?;
        if closed.state_reason.as_deref() == Some(reason) {
            return Ok(closed);
        }
        // Idempotent: the PATCH sets the status whatever it was.
        let reply = self.patch_json(token, &path, &status_body(close)).await?;
        closed_issue(&reply)
    }

    /// Replaces `issue`'s body with `body`, and its title with `title` when one is given, with
    /// one PATCH to the issue of `{"body": body}`, `"title"` beside it only when given, and
    /// returns the title and the body GitHub then holds. Nothing else of the issue is sent: its
    /// state, labels, type and fields stay as they are. The caller compares the answer with what
    /// it sent.
    ///
    /// The PATCH is idempotent and retried, each attempt behind a grant. A 404 is
    /// [`WriteError::NotFound`], a 403 that is not a rate limit [`WriteError::Refused`], and an
    /// answer without a string title [`WriteError::Unexpected`].
    pub async fn update_issue_text(
        &self,
        token: &Token,
        issue: IssueNumber,
        title: Option<&str>,
        body: &str,
    ) -> Result<EditedIssue, WriteError> {
        let path = self.issue_path(issue.0);
        let mut sent = serde_json::json!({ "body": body });
        if let Some(title) = title {
            sent["title"] = Value::from(title);
        }
        // Idempotent: the PATCH sets the text whatever it was, so a retried attempt sets it again.
        let reply = self.patch_json(token, &path, &sent).await?;
        let value = json(&reply)?;
        let title = value
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| unexpected(&reply))?;
        let body = match value.get("body") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(body)) => body.clone(),
            Some(_) => return Err(unexpected(&reply)),
        };
        Ok(EditedIssue {
            title: title.to_owned(),
            body,
        })
    }

    /// The issues `creator` opened at or after `since`, to the second, newest first, pull requests
    /// left out.
    ///
    /// It reads the issues list, never search:
    /// `issues?creator=<creator>&state=all&sort=created&direction=desc&since=<since>`,
    /// [`PER_PAGE`] a page. GitHub's `since` filters by update time, which every issue created
    /// since then passes, so it only trims the pages. An entry is kept when it is not a pull
    /// request, its creator's login is `creator`, ignoring ASCII case, and it was created at or
    /// after `since`; the listing stops at the first entry created before `since`, or at the last
    /// page. A page that is not a JSON array, an entry without a field the issue needs, or more
    /// than [`MAX_PAGES`] pages is [`WriteError::Unexpected`], and a 403 that is not a rate limit
    /// is [`WriteError::Refused`]. Reads take no grant.
    pub async fn recent_issues(
        &self,
        token: &Token,
        creator: &Login,
        since: SystemTime,
    ) -> Result<Vec<RecentIssue>, WriteError> {
        let since = since
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let mut issues = Vec::new();
        let mut endpoint = String::new();
        for number in 1..=MAX_PAGES {
            let path = self.creator_listing_path(creator, Some(since), number);
            let reply = self.success(self.rest.get(&path, token, None).await)?;
            let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&reply.body) else {
                return Err(unexpected(&reply));
            };
            let last = !reply.next_page.unwrap_or(items.len() >= PER_PAGE);
            for item in &items {
                let created_at = item
                    .get("created_at")
                    .and_then(Value::as_str)
                    .and_then(parse_utc_seconds)
                    .ok_or_else(|| unexpected(&reply))?;
                if created_at < since {
                    return Ok(issues);
                }
                if item.get("pull_request").is_some_and(|pull| !pull.is_null()) {
                    continue;
                }
                let login = item
                    .get("user")
                    .and_then(|user| user.get("login"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| unexpected(&reply))?;
                if !login.eq_ignore_ascii_case(&creator.0) {
                    continue;
                }
                issues.push(recent_issue(item, created_at).ok_or_else(|| unexpected(&reply))?);
            }
            if last {
                return Ok(issues);
            }
            endpoint = reply.endpoint;
        }
        // More pages than a read takes: an issue created since may be on one not read.
        Err(WriteError::Unexpected { endpoint })
    }

    /// Creates the issue `issue` once, with its type, labels and optional milestone, as a create
    /// whose probe finds it among the issues `creator` opened, and returns it as GitHub answers.
    ///
    /// The POST to `issues` sends the title, the body and the labels, and the type's name and the
    /// milestone's number only when each is set. After an
    /// attempt that may have landed, the probe lists
    /// `issues?creator=<creator>&state=all&sort=created&direction=desc`, one page of
    /// [`PER_PAGE`]: exactly one issue with the title and the body sent is the landed attempt,
    /// and two or more, or a list that fails, cannot tell. While it finds none it reads the list
    /// again after each listing wait, and after the last it cannot tell either, so the create is
    /// never sent again and the call ends in [`WriteError::Exhausted`]. A 403 that is not a rate
    /// limit is [`WriteError::Refused`]. Each attempt takes a grant.
    ///
    /// GitHub drops a type, a label or a milestone it cannot set without an error, so the caller
    /// compares the answer's [`CreatedIssue::type_name`], [`CreatedIssue::labels`] and
    /// [`CreatedIssue::milestone`] with what it sent.
    pub async fn create_issue(
        &self,
        token: &Token,
        issue: &NewIssue<'_>,
        creator: &Login,
    ) -> Result<CreatedIssue, WriteError> {
        let path = format!("{}/issues", self.repo_path());
        let mut body = serde_json::json!({
            "title": issue.title,
            "body": issue.body,
            "labels": issue.labels,
        });
        if let Some(type_name) = issue.type_name {
            body["type"] = Value::from(type_name);
        }
        if let Some(milestone) = issue.milestone {
            body["milestone"] = Value::from(milestone);
        }
        let (title, text) = (issue.title, issue.body);
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let probe: Probe<'_> =
            Box::new(move || Box::pin(self.probe_issue(token, creator, title, text)));
        // Every attempt is a content-creating request, so each takes a grant of its own.
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self.rest.create(&path, token, &body, probe, gate).await;
        let reply = self.success(created)?;
        let value = json(&reply)?;
        created_issue(&value).ok_or_else(|| unexpected(&reply))
    }

    /// The issue `issue` as a create answers: its number, database id, URL, type, labels and
    /// milestone, read with one `GET issues/N`. A 404 is [`WriteError::NotFound`], a 403 that is
    /// not a rate limit [`WriteError::Refused`], and an answer of another shape
    /// [`WriteError::Unexpected`]. Reads take no grant.
    pub async fn read_issue(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<CreatedIssue, WriteError> {
        let path = self.issue_path(issue.0);
        let reply = self.success(self.rest.get(&path, token, None).await)?;
        let value = json(&reply)?;
        created_issue(&value).ok_or_else(|| unexpected(&reply))
    }

    /// Whether an earlier attempt to create the issue `title` with `body` landed among the issues
    /// `creator` opened, as [`create_issue`](IssueWrites::create_issue) describes: one match is
    /// landed, with that issue as the reply, and anything else cannot tell. Reads take no grant.
    async fn probe_issue(
        &self,
        token: &Token,
        creator: &Login,
        title: &str,
        body: &str,
    ) -> Landing {
        let path = self.creator_listing_path(creator, None, 1);
        let mut waits = self.listing_waits.iter();
        loop {
            let Ok(reply) = self.success(self.rest.get(&path, token, None).await) else {
                return Landing::Unknown;
            };
            let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&reply.body) else {
                return Landing::Unknown;
            };
            let found: Vec<&Value> = items
                .iter()
                .filter(|item| item.get("pull_request").is_none_or(Value::is_null))
                .filter(|item| {
                    item.get("title").and_then(Value::as_str) == Some(title)
                        && item.get("body").and_then(Value::as_str) == Some(body)
                })
                .collect();
            match found.as_slice() {
                [] => {}
                [entry] => {
                    return match serde_json::to_vec(entry) {
                        Ok(body) => Landing::Landed(Reply { body, ..reply }),
                        Err(_) => Landing::Unknown,
                    };
                }
                _ => return Landing::Unknown,
            }
            let Some(wait) = waits.next() else {
                return Landing::Unknown;
            };
            tokio::time::sleep(*wait).await;
        }
    }

    /// Adds the issue whose database id is `blocker_id` as a blocker of `issue`: a POST of
    /// `{"issue_id": blocker_id}` to `issues/{issue}/dependencies/blocked_by`, sent as a create
    /// whose probe lists `issue`'s blockers and looks for `blocker_id`.
    ///
    /// A success is [`LinkWrite::Added`]. A final 422 asks the probe once: a blocker that is
    /// listed is [`LinkWrite::Present`], and otherwise the 422 is [`WriteError::Status`]. A 403
    /// that is not a rate limit is [`WriteError::Refused`]. Each attempt takes a grant.
    pub async fn add_blocked_by(
        &self,
        token: &Token,
        issue: IssueNumber,
        blocker_id: u64,
    ) -> Result<LinkWrite, WriteError> {
        let path = format!("{}/dependencies/blocked_by", self.issue_path(issue.0));
        let body = serde_json::json!({ "issue_id": blocker_id });
        let probe = move || -> Probe<'_> {
            Box::new(move || Box::pin(self.probe_blocked_by(token, issue.0, blocker_id)))
        };
        self.add_link(token, &path, &body, probe).await
    }

    /// Adds the issue numbered `child` whose database id is `child_id` as a sub-issue of
    /// `parent`: a POST of `{"sub_issue_id": child_id}` to `issues/{parent}/sub_issues`, never
    /// with `replace_parent`, sent as a create whose probe reads `child`'s parent and compares
    /// its number with `parent`.
    ///
    /// A success is [`LinkWrite::Added`]. A final 422 asks the probe once: a child whose parent
    /// is `parent` is [`LinkWrite::Present`], and otherwise, as for a child with another parent,
    /// the 422 is [`WriteError::Status`]. A 403 that is not a rate limit is
    /// [`WriteError::Refused`]. Each attempt takes a grant.
    pub async fn add_sub_issue(
        &self,
        token: &Token,
        parent: IssueNumber,
        child: IssueNumber,
        child_id: u64,
    ) -> Result<LinkWrite, WriteError> {
        let path = format!("{}/sub_issues", self.issue_path(parent.0));
        let body = serde_json::json!({ "sub_issue_id": child_id });
        let probe = move || -> Probe<'_> {
            Box::new(move || Box::pin(self.probe_parent(token, child.0, parent.0)))
        };
        self.add_link(token, &path, &body, probe).await
    }

    /// Sends the link create `body` to `path` with the probe `probe` makes, and reads a final
    /// 422 through a second one, as [`add_blocked_by`](IssueWrites::add_blocked_by) describes.
    async fn add_link<'a>(
        &'a self,
        token: &'a Token,
        path: &str,
        body: &Value,
        probe: impl Fn() -> Probe<'a>,
    ) -> Result<LinkWrite, WriteError> {
        self.limiter
            .first_grant(self.rest.total(), "POST", path)
            .await?;
        // Every attempt is a content-creating request, so each takes a grant of its own.
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let reply = match self.rest.create(path, token, body, probe(), gate).await {
            Ok(reply) if reply.status == StatusCode::UNPROCESSABLE_ENTITY => {
                return match probe()().await {
                    Landing::Landed(_) => Ok(LinkWrite::Present),
                    Landing::NotLanded | Landing::Unknown => Err(WriteError::Status {
                        endpoint: reply.endpoint,
                        status: reply.status.as_u16(),
                    }),
                };
            }
            sent => sent,
        };
        self.success(reply)?;
        Ok(LinkWrite::Added)
    }

    /// Whether `issue`'s blockers, read [`PER_PAGE`] a page, list the issue with database id
    /// `blocker_id`: listed is landed, with the page's reply, unlisted is not, and a failed or
    /// unreadable list, or one longer than [`MAX_PAGES`] pages, cannot tell.
    async fn probe_blocked_by(&self, token: &Token, issue: u64, blocker_id: u64) -> Landing {
        let path = format!("{}/dependencies/blocked_by", self.issue_path(issue));
        for number in 1..=MAX_PAGES {
            let page = format!("{path}?per_page={PER_PAGE}&page={number}");
            let Ok(reply) = self.success(self.rest.get(&page, token, None).await) else {
                return Landing::Unknown;
            };
            let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&reply.body) else {
                return Landing::Unknown;
            };
            let last = !reply.next_page.unwrap_or(items.len() >= PER_PAGE);
            if items
                .iter()
                .any(|item| item.get("id").and_then(Value::as_u64) == Some(blocker_id))
            {
                return Landing::Landed(reply);
            }
            if last {
                return Landing::NotLanded;
            }
        }
        Landing::Unknown
    }

    /// Whether `child`'s parent is `parent`: it is landed, with the parent's reply, no parent
    /// (a 404) or another one is not, and a failed or unreadable read cannot tell.
    async fn probe_parent(&self, token: &Token, child: u64, parent: u64) -> Landing {
        let path = format!("{}/parent", self.issue_path(child));
        let reply = match self.rest.get(&path, token, None).await {
            Ok(reply) if reply.status == StatusCode::NOT_FOUND => return Landing::NotLanded,
            Ok(reply) if reply.status.is_success() => reply,
            Ok(_) | Err(_) => return Landing::Unknown,
        };
        let Ok(value) = serde_json::from_slice::<Value>(&reply.body) else {
            return Landing::Unknown;
        };
        match value.get("number").and_then(Value::as_u64) {
            Some(number) if number == parent => Landing::Landed(reply),
            Some(_) => Landing::NotLanded,
            None => Landing::Unknown,
        }
    }

    /// A PATCH of `{"body": body}` to `path`, each attempt behind a grant.
    async fn patch(&self, token: &Token, path: &str, body: &str) -> Result<Reply, WriteError> {
        self.patch_json(token, path, &serde_json::json!({ "body": body }))
            .await
    }

    /// A PATCH of `body` to `path`, each attempt behind a grant.
    async fn patch_json(
        &self,
        token: &Token,
        path: &str,
        body: &Value,
    ) -> Result<Reply, WriteError> {
        self.limiter
            .first_grant(self.rest.total(), "PATCH", path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let sent = self.rest.patch(path, token, body, gate).await;
        self.success(sent)
    }

    /// The artifacts on `issue` named `name`, byte for byte, read [`PER_PAGE`] a page. A page
    /// is the last when its `Link` names no next page, or, without a `Link`, when it is short.
    /// A list that needs more than [`MAX_PAGES`] pages, a page that is no JSON array, or an
    /// entry without a `number` and a `name` is [`WriteError::Unexpected`]. Reads take no grant.
    async fn artifacts_named(
        &self,
        token: &Token,
        issue: u64,
        name: &str,
    ) -> Result<Named, WriteError> {
        let path = self.artifacts_path(issue);
        let endpoint = format!("GET {path}");
        let unexpected = || WriteError::Unexpected {
            endpoint: endpoint.clone(),
        };
        let mut entries = Vec::new();
        for number in 1..=MAX_PAGES {
            let page = format!("{path}?per_page={PER_PAGE}&page={number}");
            let reply = self.success(self.rest.get(&page, token, None).await)?;
            let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&reply.body) else {
                return Err(unexpected());
            };
            let last = !reply.next_page.unwrap_or(items.len() >= PER_PAGE);
            for item in items {
                u64_at(&item, "number", &endpoint).map_err(|_| unexpected())?;
                let item_name = str_at(&item, "name", &endpoint).map_err(|_| unexpected())?;
                if item_name == name {
                    entries.push(item);
                }
            }
            if last {
                return Ok(Named {
                    endpoint,
                    reply,
                    entries,
                });
            }
        }
        // More pages than a read takes: an artifact with the name may be on one not read.
        Err(unexpected())
    }

    /// Whether an earlier attempt to create the artifact `name` with `body` on `issue` landed:
    /// none with the name did not, exactly one holding `body` did and is the reply, and one
    /// holding another body, which may have had the name before the call, two or more, or a
    /// failed list, cannot tell.
    async fn probe_created(&self, token: &Token, issue: u64, name: &str, body: &str) -> Landing {
        let Ok(named) = self.artifacts_named(token, issue, name).await else {
            return Landing::Unknown;
        };
        match named.entries.as_slice() {
            [] => Landing::NotLanded,
            [entry] if entry.get("body").and_then(Value::as_str) != Some(body) => Landing::Unknown,
            [entry] => match serde_json::to_vec(entry) {
                Ok(body) => Landing::Landed(Reply {
                    body,
                    ..named.reply
                }),
                Err(_) => Landing::Unknown,
            },
            _ => Landing::Unknown,
        }
    }

    /// The reply when it is a success, or the write's error, as [`write_success`] reads it.
    fn success(&self, sent: Result<Reply, Exhausted>) -> Result<Reply, WriteError> {
        write_success(&self.limiter, sent)
    }

    /// Waits until the limiter grants one request, for an attempt after the first: the call's
    /// total cuts it off.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }

    fn repo_path(&self) -> String {
        format!("/repos/{}/{}", self.owner, self.repo)
    }

    fn issue_path(&self, issue: u64) -> String {
        format!("{}/issues/{issue}", self.repo_path())
    }

    /// The page `page` of the issues `creator` opened, newest created first, [`PER_PAGE`] a page,
    /// trimmed to those updated since `since`, in whole seconds, when it is set.
    fn creator_listing_path(&self, creator: &Login, since: Option<u64>, page: u32) -> String {
        let since = since.map_or_else(String::new, |since| {
            format!("&since={}", path_segment(&format_utc_seconds(since)))
        });
        format!(
            "{}/issues?creator={}&state=all&sort=created&direction=desc{since}&per_page={PER_PAGE}&page={page}",
            self.repo_path(),
            path_segment(&creator.0)
        )
    }

    fn artifacts_path(&self, issue: u64) -> String {
        format!("{}/artifacts", self.issue_path(issue))
    }

    fn assignees_path(&self, issue: IssueNumber) -> String {
        format!("{}/issues/{}/assignees", self.repo_path(), issue.0)
    }
}

/// The reply when it is a success, or an issue write's error, told by its status alone: a 404
/// is [`WriteError::NotFound`], a 403 that is not a rate limit [`WriteError::Refused`], and any
/// other failure [`WriteError::Status`]. A rate limit that ended the call with a named wait
/// pauses `limiter` for that long.
pub(crate) fn write_success(
    limiter: &ContentLimiter,
    sent: Result<Reply, Exhausted>,
) -> Result<Reply, WriteError> {
    let reply = match sent {
        Ok(reply) => reply,
        Err(exhausted) => {
            if let Failure::RateLimited { wait: Some(wait) } = exhausted.last {
                limiter.pause(wait);
            }
            return Err(exhausted.into());
        }
    };
    if reply.status.is_success() {
        return Ok(reply);
    }
    Err(match reply.status {
        StatusCode::NOT_FOUND => WriteError::NotFound {
            endpoint: reply.endpoint,
        },
        StatusCode::FORBIDDEN if !reply.rate_limited => WriteError::Refused {
            endpoint: reply.endpoint,
        },
        status => WriteError::Status {
            endpoint: reply.endpoint,
            status: status.as_u16(),
        },
    })
}

/// Refuses an artifact name that is empty or blank, or holds a colon or a comma.
fn check_artifact_name(name: &str) -> Result<(), WriteError> {
    if name.trim().is_empty() || name.contains([':', ',']) {
        return Err(WriteError::InvalidName);
    }
    Ok(())
}

/// The artifact in a create's, an update's or a list entry's top-level `name` and `body`; any
/// other field is not read, so each of those shapes maps alike.
fn artifact_of(value: &Value, reply: &Reply) -> Result<Artifact, WriteError> {
    let bad = |_| unexpected(reply);
    Ok(Artifact {
        name: str_at(value, "name", &reply.endpoint).map_err(bad)?,
        body: text_at(value, "body", &reply.endpoint).map_err(bad)?,
    })
}

/// The issue a create answers with, or a listing entry: its number, id, URL, type, labels and
/// milestone; `None` when any of them but the type and the milestone is missing, or any is of
/// another shape.
fn created_issue(value: &Value) -> Option<CreatedIssue> {
    let milestone = match value.get("milestone") {
        None | Some(Value::Null) => None,
        Some(milestone) => Some(milestone.get("number")?.as_u64()?),
    };
    let type_name = match value.get("type") {
        None | Some(Value::Null) => None,
        Some(kind) => Some(kind.get("name")?.as_str()?.to_owned()),
    };
    let labels = value
        .get("labels")?
        .as_array()?
        .iter()
        .map(|label| match label {
            Value::String(name) => Some(name.clone()),
            other => other.get("name")?.as_str().map(str::to_owned),
        })
        .collect::<Option<Vec<_>>>()?;
    Some(CreatedIssue {
        number: IssueNumber(value.get("number")?.as_u64()?),
        id: value.get("id")?.as_u64()?,
        url: value.get("html_url")?.as_str()?.to_owned(),
        type_name,
        labels,
        milestone,
    })
}

/// A recent listing's entry created at `created_at`, in seconds since the epoch; `None` when a
/// field it needs is missing or of another shape.
fn recent_issue(value: &Value, created_at: u64) -> Option<RecentIssue> {
    let body = match value.get("body") {
        None | Some(Value::Null) => String::new(),
        Some(body) => body.as_str()?.to_owned(),
    };
    let state_reason = match value.get("state_reason") {
        None | Some(Value::Null) => None,
        Some(reason) => Some(reason.as_str()?.to_owned()),
    };
    Some(RecentIssue {
        number: IssueNumber(value.get("number")?.as_u64()?),
        id: value.get("id")?.as_u64()?,
        url: value.get("html_url")?.as_str()?.to_owned(),
        title: value.get("title")?.as_str()?.to_owned(),
        body,
        state: value.get("state")?.as_str()?.to_owned(),
        state_reason,
        created_at: UNIX_EPOCH + Duration::from_secs(created_at),
    })
}

/// The `{"assignees": [...]}` body of an assignee change.
fn assignees_body(logins: &[Login]) -> Value {
    serde_json::json!({
        "assignees": logins.iter().map(|login| login.0.as_str()).collect::<Vec<_>>()
    })
}

/// The assignees of the issue an assignee change answers with.
fn assignees_of(reply: &Reply) -> Result<Vec<Login>, WriteError> {
    assignee_logins(&json(reply)?, &reply.endpoint).map_err(|_| unexpected(reply))
}

fn json(reply: &Reply) -> Result<Value, WriteError> {
    serde_json::from_slice(&reply.body).map_err(|_| unexpected(reply))
}

fn unexpected(reply: &Reply) -> WriteError {
    WriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    }
}
