//! An issue's title, body and labels with the history that intake trust judges them by, read
//! together through one read-only GraphQL query, as an [`IssueText`].
//!
//! The history is the issue's label events and title changes, from its timeline, and its body's
//! edits. Each list is read whole, a hundred a page up to [`MAX_PAGES`], one query reading the
//! next page of both. GitHub lists the edits newest first, and with `includesCreatedEdit` the last
//! of them is the text at creation, which is not an edit and is left out. An edit's time is its
//! `editedAt`: the `createdAt` of the text at creation is the first edit's time.
//!
//! The history may trail the text. The whole read is made once more, after the retry policy's base
//! delay, and the second answer stands, when:
//!
//! - the newest edit's time is not `lastEditedAt`, or fewer or more nodes than `totalCount` came;
//! - the newest title change did not give the title;
//! - no title change is listed, and the issue was updated later than every event and edit listed;
//! - a label the issue carries has no event, or a removal as its newest;
//! - two pages disagree on the title, the body, `lastEditedAt` or `totalCount`.
//!
//! What the second read still does not account for is said in [`IssueText::title_accounted`] and
//! [`IssueText::body_accounted`]; pages that disagree account for neither. The third cause says
//! nothing then, since a comment updates an issue too, and a label is judged as it was read.
//!
//! An event that is `null`, or an error inside one event, makes that event an unnamed one, and any
//! other error fails the read. A bot's login gets its `[bot]` suffix, as the `label_setters`
//! module says.

use std::collections::HashSet;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_text::{BodyEdit, IssueText, TextChange, TextEvent};
use mintswarm_domain::tracker::{LabelSetter, Login, deciding_change};
use serde_json::Value;

use crate::edit_history::not_found_errors;
use crate::issue_blockers::data_tolerating;
use crate::label_setters::{change_of, refused_event, setter_of};
use crate::reads::{
    GitHubReads, MAX_PAGES, PER_PAGE, ReadError, opt_utc_at, str_at, text_at, unexpected, utc_at,
};
use crate::rest::GRAPHQL_PATH;
use crate::secret::Token;

/// The query for one page of both lists: the edits after `$after`, the events before `$before`.
fn query() -> String {
    let actor = "{ __typename login }";
    let label = format!("{{ createdAt label {{ name }} actor {actor} }}");
    format!(
        "query($owner: String!, $repo: String!, $number: Int!, $after: String, $before: String) \
         {{ repository(owner: $owner, name: $repo) {{ issue(number: $number) {{ \
         title body createdAt updatedAt lastEditedAt includesCreatedEdit author {actor} \
         labels(first: {PER_PAGE}) {{ nodes {{ name }} }} \
         userContentEdits(first: {PER_PAGE}, after: $after) {{ totalCount \
         pageInfo {{ hasNextPage endCursor }} nodes {{ editedAt editor {actor} }} }} \
         timelineItems(last: {PER_PAGE}, before: $before, \
         itemTypes: [LABELED_EVENT, UNLABELED_EVENT, RENAMED_TITLE_EVENT]) {{ \
         pageInfo {{ hasPreviousPage startCursor }} nodes {{ __typename \
         ... on LabeledEvent {label} ... on UnlabeledEvent {label} \
         ... on RenamedTitleEvent {{ createdAt currentTitle actor {actor} }} }} }} }} }} }}"
    )
}

/// The fields every page repeats and that must agree between pages.
#[derive(PartialEq, Eq)]
struct Head {
    title: String,
    body: String,
    last_edited_at: Option<String>,
    total_edits: u64,
}

impl Head {
    fn of(issue: &Value, endpoint: &str) -> Result<Self, ReadError> {
        let total_edits = match issue.get("userContentEdits") {
            None | Some(Value::Null) => 0,
            Some(edits) => edits
                .get("totalCount")
                .and_then(Value::as_u64)
                .ok_or_else(|| unexpected(endpoint))?,
        };
        Ok(Self {
            title: str_at(issue, "title", endpoint)?,
            body: text_at(issue, "body", endpoint)?,
            last_edited_at: opt_utc_at(issue, "lastEditedAt", endpoint)?,
            total_edits,
        })
    }
}

/// One list of the issue while its pages are read.
struct Paged<T> {
    items: Vec<T>,
    /// The cursor the next query gives; `None` for the first page.
    cursor: Option<String>,
    read_all: bool,
}

impl<T> Paged<T> {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            cursor: None,
            read_all: false,
        }
    }

    /// Adds a page's `items` and reads whether there is another from `connection`'s `pageInfo`.
    /// A list read whole takes no more: the other list's pages repeat its last one.
    fn add(
        &mut self,
        connection: &Value,
        [more, cursor]: [&str; 2],
        endpoint: &str,
        items: impl FnOnce(&Vec<Value>) -> Result<Vec<T>, ReadError>,
    ) -> Result<(), ReadError> {
        if self.read_all {
            return Ok(());
        }
        let nodes = connection
            .get("nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| unexpected(endpoint))?;
        self.items.extend(items(nodes)?);
        let page = connection
            .get("pageInfo")
            .ok_or_else(|| unexpected(endpoint))?;
        let more = page
            .get(more)
            .and_then(Value::as_bool)
            .ok_or_else(|| unexpected(endpoint))?;
        if more {
            self.cursor = Some(str_at(page, cursor, endpoint)?);
        }
        self.read_all = !more;
        Ok(())
    }
}

/// An event of the timeline with the title it gave, when it is a title change.
fn event_of(event: &Value, endpoint: &str) -> Result<(TextEvent, Option<String>), ReadError> {
    if event.get("__typename").and_then(Value::as_str) == Some("RenamedTitleEvent") {
        let actor = match event.get("actor") {
            None | Some(Value::Null) => None,
            Some(actor) => Some(setter_of(actor, endpoint)?),
        };
        let title = str_at(event, "currentTitle", endpoint)?;
        let event = TextEvent {
            at: Some(utc_at(event, "createdAt", endpoint)?),
            change: TextChange::Title(actor),
        };
        return Ok((event, Some(title)));
    }
    let change = change_of(event, endpoint)?;
    if change.label.is_none() {
        return Ok((TextEvent::unnamed(), None));
    }
    let event = TextEvent {
        at: Some(utc_at(event, "createdAt", endpoint)?),
        change: TextChange::Label(change),
    };
    Ok((event, None))
}

/// The account at `key`, as [`setter_of`] names it; `None` for `null`.
fn account_at(body: &Value, key: &str, endpoint: &str) -> Result<Option<Login>, ReadError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(account) => setter_of(account, endpoint).map(|LabelSetter { login, .. }| Some(login)),
    }
}

/// One whole read of an issue's text: the text, and whether its history may still trail it.
struct TextRead {
    text: IssueText,
    lags: bool,
}

impl GitHubReads {
    /// The title, body and labels of `issue` with their history, as the module documentation
    /// says. An issue GitHub does not show is [`ReadError::NotFound`], and a list that needs more
    /// than [`MAX_PAGES`] pages is [`ReadError::TooManyPages`].
    pub async fn read_issue_text(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<IssueText, ReadError> {
        let first = self.issue_text(token, &issue).await?;
        if !first.lags {
            return Ok(first.text);
        }
        tokio::time::sleep(self.rest.policy().base_delay).await;
        Ok(self.issue_text(token, &issue).await?.text)
    }

    async fn issue_text(&self, token: &Token, issue: &IssueNumber) -> Result<TextRead, ReadError> {
        let query = query();
        let mut edits = Paged::new();
        let mut events = Paged::new();
        let mut first: Option<(Head, Value)> = None;
        let mut updated_at = String::new();
        let mut agree = true;
        for _ in 0..MAX_PAGES {
            let body = serde_json::json!({
                "query": query,
                "variables": {
                    "owner": self.owner(),
                    "repo": self.repo(),
                    "number": issue.0,
                    "after": edits.cursor,
                    "before": events.cursor,
                },
            });
            // A query changes nothing on GitHub.
            let reply = self
                .rest
                .post_idempotent(GRAPHQL_PATH, token, &body)
                .await?;
            let endpoint = &reply.endpoint;
            let (data, errors) = data_tolerating(&reply, |error| refused_event(error).is_some())
                .map_err(not_found_errors)?;
            let page = match data.pointer("/repository/issue") {
                None | Some(Value::Null) => {
                    return Err(ReadError::NotFound {
                        endpoint: endpoint.clone(),
                    });
                }
                Some(page) => page,
            };

            match page.get("userContentEdits") {
                None | Some(Value::Null) => edits.read_all = true,
                Some(list) => edits.add(list, ["hasNextPage", "endCursor"], endpoint, |nodes| {
                    nodes
                        .iter()
                        .map(|edit| {
                            Ok(BodyEdit {
                                editor: account_at(edit, "editor", endpoint)?,
                                at: utc_at(edit, "editedAt", endpoint)?,
                            })
                        })
                        .collect()
                })?,
            }
            let timeline = page
                .get("timelineItems")
                .ok_or_else(|| unexpected(endpoint))?;
            let refused: HashSet<u64> = errors.iter().filter_map(refused_event).collect();
            let pages = ["hasPreviousPage", "startCursor"];
            events.add(timeline, pages, endpoint, |nodes| {
                let mut page = (0u64..)
                    .zip(nodes)
                    .map(|(index, event)| {
                        if refused.contains(&index) {
                            Ok((TextEvent::unnamed(), None))
                        } else {
                            event_of(event, endpoint)
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                // GitHub lists a page's events oldest first.
                page.reverse();
                Ok(page)
            })?;

            let head = Head::of(page, endpoint)?;
            updated_at = updated_at.max(utc_at(page, "updatedAt", endpoint)?);
            match &first {
                None => first = Some((head, page.clone())),
                Some((of_first, _)) => agree &= head == *of_first,
            }
            if let Some((head, page)) = &first
                && edits.read_all
                && events.read_all
            {
                let history = History {
                    edits: edits.items,
                    events: events.items,
                    updated_at,
                    agree,
                };
                return history.of(issue, head, page, endpoint);
            }
        }
        Err(ReadError::TooManyPages {
            endpoint: format!("POST {GRAPHQL_PATH}"),
        })
    }
}

/// The history every page of one read gave.
struct History {
    /// The nodes of `userContentEdits`, the text at creation still among them.
    edits: Vec<BodyEdit>,
    /// The events, each with the title it gave.
    events: Vec<(TextEvent, Option<String>)>,
    /// The latest `updatedAt` any page gave.
    updated_at: String,
    /// Whether the pages agree on every field of [`Head`].
    agree: bool,
}

impl History {
    /// The text of `head` and of the first page, `page`, with this history.
    fn of(
        self,
        issue: &IssueNumber,
        head: &Head,
        page: &Value,
        endpoint: &str,
    ) -> Result<TextRead, ReadError> {
        let Self {
            mut edits,
            events,
            updated_at,
            agree,
        } = self;
        let complete = u64::try_from(edits.len()).is_ok_and(|nodes| nodes == head.total_edits);
        let with_creation = page
            .get("includesCreatedEdit")
            .and_then(Value::as_bool)
            .ok_or_else(|| unexpected(endpoint))?;
        if with_creation {
            edits.pop();
        }
        let newest_edit = edits.first().map(|edit| &edit.at);
        let body_accounted = agree && complete && newest_edit == head.last_edited_at.as_ref();

        let newest_title = events.iter().find_map(|(_, title)| title.as_deref());
        let title_accounted =
            agree && newest_title.is_none_or(|title| title.trim() == head.title.trim());
        let updated_since = newest_title.is_none()
            && events
                .iter()
                .filter_map(|(event, _)| event.at.as_ref())
                .chain(edits.iter().map(|edit| &edit.at))
                .all(|at| *at < updated_at);

        let labels = page
            .pointer("/labels/nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| unexpected(endpoint))?
            .iter()
            .map(|label| str_at(label, "name", endpoint))
            .collect::<Result<Vec<_>, _>>()?;
        let label_lags = labels.iter().any(|label| {
            let changes = events.iter().filter_map(|(event, _)| event.label_change());
            deciding_change(label, changes)
                .is_none_or(|change| change.label.is_some() && !change.added)
        });

        Ok(TextRead {
            lags: !body_accounted || !title_accounted || updated_since || label_lags,
            text: IssueText {
                number: issue.clone(),
                title: head.title.clone(),
                body: head.body.clone(),
                labels,
                author: account_at(page, "author", endpoint)?,
                created_at: utc_at(page, "createdAt", endpoint)?,
                events: events.into_iter().map(|(event, _)| event).collect(),
                edits,
                last_edited_at: head.last_edited_at.clone(),
                title_accounted,
                body_accounted,
            },
        })
    }
}
