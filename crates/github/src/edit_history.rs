//! The edit history of a pull request's body or of a comment on it, read through read-only
//! GraphQL queries with a token the caller passes in.
//!
//! GitHub keeps a body's revisions in its `userContentEdits` connection, newest first, each with
//! its editor, its time, whether it was deleted and its `diff`. The read pages the connection
//! a hundred at a time, up to [`MAX_PAGES`] pages, and lists the edits oldest first. A
//! history is complete when every page was read, no revision was deleted and every revision
//! carries its text; a history past the page cap is partial, not an error. Beside it the read
//! gives the subject's last editor (GraphQL's `editor`), its last edit time and its creation
//! time.
//!
//! GraphQL names a bot by its App's slug alone, so a `Bot` editor's login is given the `[bot]`
//! suffix its REST login carries, and logins from this read compare with those of the REST
//! reads.
//!
//! A comment is read by its node id, so the read also asks for the comment's repository and pull
//! request and answers only for a comment on the pull request asked for in this client's
//! repository.
//!
//! A subject GitHub does not show is [`ReadError::NotFound`], never an empty history: a `null`
//! pull request or node, a node that is not an issue comment, a comment on another repository,
//! on a plain issue or on another pull request, or a reply whose errors are all of type
//! `NOT_FOUND`.

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::tracker::{Login, is_bot};
use serde_json::Value;

use crate::pulls::graphql_data;
use crate::reads::{GitHubReads, MAX_PAGES, ReadError, opt_utc_at, str_at, unexpected, utc_at};
use crate::rest::{ClientError, GRAPHQL_PATH};
use crate::secret::Token;
use crate::token::Permissions;

/// Edits asked for per page of `userContentEdits`.
const EDITS_PER_PAGE: usize = 100;

/// The fields read of a pull request or an issue comment, with one page of its edits after
/// `$after`.
fn subject_fields() -> String {
    format!(
        "createdAt lastEditedAt includesCreatedEdit editor {{ __typename login }} \
         userContentEdits(first: {EDITS_PER_PAGE}, after: $after) \
         {{ pageInfo {{ hasNextPage endCursor }} \
         nodes {{ editedAt deletedAt diff editor {{ __typename login }} }} }}"
    )
}

/// One revision of a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentEdit {
    /// Who made it; `None` when GitHub names nobody, as for a deleted account.
    pub editor: Option<Login>,
    /// When, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub edited_at: String,
    /// Whether the revision was deleted from the history.
    pub deleted: bool,
    /// The revision's text, GitHub's `diff`; `None` when GitHub gives none.
    pub text: Option<String>,
}

/// The edit history of a pull request's body or a comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditHistory {
    /// The revisions, oldest first.
    pub edits: Vec<ContentEdit>,
    /// Whether every page was read, no revision was deleted and each carries its text.
    pub complete: bool,
    /// GitHub's `includesCreatedEdit`: whether the history holds the revision that created the
    /// body.
    pub includes_created_edit: bool,
    /// Who last edited the body, GraphQL's `editor`; `None` for a body never edited.
    pub last_edited_by: Option<Login>,
    /// When the body was last edited, as `YYYY-MM-DDTHH:MM:SSZ`; `None` for a body never edited.
    pub last_edited_at: Option<String>,
    /// When the subject was created, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub created_at: String,
}

/// Whose history is read.
#[derive(Clone, Copy)]
enum Subject<'a> {
    /// A pull request's body, by its number.
    PullBody(u64),
    /// An issue comment, by its GraphQL node id, on the pull request numbered `pr`.
    Comment {
        /// The comment's node id.
        node_id: &'a str,
        /// The number of the pull request it must be on.
        pr: u64,
    },
}

/// Reads the edit history of one repository's pull request bodies and comments.
#[derive(Debug)]
pub struct EditHistoryReads {
    reads: GitHubReads,
}

impl EditHistoryReads {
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

    /// The permissions a token for these reads asks for: reading issues and pull requests (a
    /// comment on a pull request is an issue comment) and the repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::read(["issues", "pull_requests", "metadata"])
    }

    /// The edit history of pull request `pr`'s body.
    pub async fn read_pull_body(
        &self,
        token: &Token,
        pr: PrNumber,
    ) -> Result<EditHistory, ReadError> {
        self.read(token, Subject::PullBody(pr.0)).await
    }

    /// The edit history of the issue comment whose GraphQL node id is `node_id`, the `node_id`
    /// REST gives it, on pull request `pr`. A comment on another repository (its owner and name
    /// compared ASCII case-insensitively), on a plain issue or on another pull request is
    /// [`ReadError::NotFound`].
    pub async fn read_comment(
        &self,
        token: &Token,
        pr: PrNumber,
        node_id: &str,
    ) -> Result<EditHistory, ReadError> {
        self.read(token, Subject::Comment { node_id, pr: pr.0 })
            .await
    }

    async fn read(&self, token: &Token, subject: Subject<'_>) -> Result<EditHistory, ReadError> {
        let mut edits = Vec::new();
        let mut head = None;
        let mut read_all = false;
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let body = self.request(subject, after.as_deref());
            // A query changes nothing on GitHub.
            let reply = self
                .reads
                .rest
                .post_idempotent(GRAPHQL_PATH, token, &body)
                .await?;
            let endpoint = &reply.endpoint;
            let data = graphql_data(&reply).map_err(not_found_errors)?;
            let node = self.subject_node(subject, &data, endpoint)?;
            if head.is_none() {
                head = Some(Head::of(node, endpoint)?);
            }
            let connection = match node.get("userContentEdits") {
                None | Some(Value::Null) => {
                    read_all = true;
                    break;
                }
                Some(connection) => connection,
            };
            let nodes = connection
                .get("nodes")
                .and_then(Value::as_array)
                .ok_or_else(|| unexpected(endpoint))?;
            for edit in nodes {
                edits.push(content_edit(edit, endpoint)?);
            }
            let page = connection
                .get("pageInfo")
                .ok_or_else(|| unexpected(endpoint))?;
            let more = page
                .get("hasNextPage")
                .and_then(Value::as_bool)
                .ok_or_else(|| unexpected(endpoint))?;
            if !more {
                read_all = true;
                break;
            }
            after = Some(str_at(page, "endCursor", endpoint)?);
        }
        let head = head.ok_or_else(|| unexpected(GRAPHQL_PATH))?;
        edits.reverse();
        let complete = read_all
            && edits
                .iter()
                .all(|edit| !edit.deleted && edit.text.is_some());
        Ok(EditHistory {
            edits,
            complete,
            includes_created_edit: head.includes_created_edit,
            last_edited_by: head.last_edited_by,
            last_edited_at: head.last_edited_at,
            created_at: head.created_at,
        })
    }

    /// The subject's object in a reply's `data`: the pull request, or the node when it is an
    /// issue comment on pull request `pr` of this client's repository. Anything else is
    /// [`ReadError::NotFound`].
    fn subject_node<'a>(
        &self,
        subject: Subject<'_>,
        data: &'a Value,
        endpoint: &str,
    ) -> Result<&'a Value, ReadError> {
        let not_found = || ReadError::NotFound {
            endpoint: endpoint.to_owned(),
        };
        let node = match subject {
            Subject::PullBody(_) => data.pointer("/repository/pullRequest"),
            Subject::Comment { .. } => data.get("node"),
        };
        let node = match node {
            None | Some(Value::Null) => return Err(not_found()),
            Some(node @ Value::Object(_)) => node,
            Some(_) => return Err(unexpected(endpoint)),
        };
        let Subject::Comment { pr, .. } = subject else {
            return Ok(node);
        };
        let text = |pointer: &str| node.pointer(pointer).and_then(Value::as_str);
        let same = |pointer: &str, expected: &str| {
            text(pointer).is_some_and(|value| value.eq_ignore_ascii_case(expected))
        };
        let on_this_pull = text("/__typename") == Some("IssueComment")
            && same("/repository/owner/login", self.reads.owner())
            && same("/repository/name", self.reads.repo())
            && node.pointer("/pullRequest/number").and_then(Value::as_u64) == Some(pr);
        if on_this_pull {
            Ok(node)
        } else {
            Err(not_found())
        }
    }

    /// The GraphQL request for one page of `subject`'s edits after the cursor `after`.
    fn request(&self, subject: Subject<'_>, after: Option<&str>) -> Value {
        match subject {
            Subject::PullBody(pr) => serde_json::json!({
                "query": format!(
                    "query($owner: String!, $repo: String!, $number: Int!, $after: String) \
                     {{ repository(owner: $owner, name: $repo) \
                     {{ pullRequest(number: $number) {{ {} }} }} }}",
                    subject_fields()
                ),
                "variables": {
                    "owner": self.reads.owner(),
                    "repo": self.reads.repo(),
                    "number": pr,
                    "after": after,
                },
            }),
            Subject::Comment { node_id, .. } => serde_json::json!({
                "query": format!(
                    "query($id: ID!, $after: String) \
                     {{ node(id: $id) {{ __typename ... on IssueComment \
                     {{ repository {{ name owner {{ login }} }} pullRequest {{ number }} {} }} }} }}",
                    subject_fields()
                ),
                "variables": { "id": node_id, "after": after },
            }),
        }
    }
}

/// The fields of the subject that are the same on every page.
struct Head {
    created_at: String,
    last_edited_at: Option<String>,
    last_edited_by: Option<Login>,
    includes_created_edit: bool,
}

impl Head {
    fn of(node: &Value, endpoint: &str) -> Result<Self, ReadError> {
        Ok(Self {
            created_at: utc_at(node, "createdAt", endpoint)?,
            last_edited_at: opt_utc_at(node, "lastEditedAt", endpoint)?,
            last_edited_by: editor_at(node, endpoint)?,
            includes_created_edit: node
                .get("includesCreatedEdit")
                .and_then(Value::as_bool)
                .ok_or_else(|| unexpected(endpoint))?,
        })
    }
}

/// A GraphQL error whose types are all `NOT_FOUND` is [`ReadError::NotFound`]; any other error
/// is kept.
fn not_found_errors(error: ReadError) -> ReadError {
    match error {
        ReadError::GraphQl { endpoint, types }
            if !types.is_empty() && types.iter().all(|kind| kind == "NOT_FOUND") =>
        {
            ReadError::NotFound { endpoint }
        }
        other => other,
    }
}

/// One node of `userContentEdits`.
fn content_edit(edit: &Value, endpoint: &str) -> Result<ContentEdit, ReadError> {
    let deleted = match edit.get("deletedAt") {
        None | Some(Value::Null) => false,
        Some(Value::String(_)) => true,
        Some(_) => return Err(unexpected(endpoint)),
    };
    let text = match edit.get("diff") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(unexpected(endpoint)),
    };
    Ok(ContentEdit {
        editor: editor_at(edit, endpoint)?,
        edited_at: utc_at(edit, "editedAt", endpoint)?,
        deleted,
        text,
    })
}

/// The login of the actor at `editor`, with `[bot]` after a `Bot`'s slug that lacks it; `None`
/// for `null`.
fn editor_at(body: &Value, endpoint: &str) -> Result<Option<Login>, ReadError> {
    let editor = match body.get("editor") {
        None | Some(Value::Null) => return Ok(None),
        Some(editor) => editor,
    };
    let login = str_at(editor, "login", endpoint)?;
    if editor.get("__typename").and_then(Value::as_str) == Some("Bot") && !is_bot(&login, None) {
        Ok(Some(Login(format!("{login}[bot]"))))
    } else {
        Ok(Some(Login(login)))
    }
}
