//! Who set the labels an issue carries, read from the issue's label events through a read-only
//! GraphQL query.
//!
//! GitHub gives an issue's events oldest first and filters them by type, not by label, so the
//! read starts at the newest hundred and pages back until each label asked for is decided, as
//! [`deciding_change`] says, or the history ends. A label no event decides has no known setter.
//!
//! A label the issue carries whose newest event is missing or is a removal points at a timeline
//! that has not caught up with the label, so the whole read is then made once more, after the
//! retry policy's base delay, and that second answer stands.
//!
//! An event that is `null`, or an error inside one event, makes that event's label unknown, and
//! any other error fails the read.
//!
//! GraphQL names a bot by its App's slug alone, so a `Bot` actor's login is given the `[bot]`
//! suffix its REST login carries. A person whose login is an App's slug is never taken for it.

use std::collections::HashSet;

use serde_json::Value;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{
    LabelChange, LabelSetter, LabelSetters, Login, SetBy, deciding_change, is_bot,
};

use crate::edit_history::not_found_errors;
use crate::issue_blockers::data_tolerating;
use crate::reads::{GitHubReads, MAX_PAGES, PER_PAGE, ReadError, str_at, unexpected};
use crate::rest::GRAPHQL_PATH;
use crate::secret::Token;

/// The path of the events in the single-issue query's reply, as an error's `path` spells it.
const EVENTS_PATH: [&str; 4] = ["repository", "issue", "timelineItems", "nodes"];

/// The label events connection of an issue: its `last` events before the cursor `before`, a
/// GraphQL expression, when one is given.
pub(crate) fn events_connection(last: usize, before: Option<&str>) -> String {
    let before = before
        .map(|cursor| format!(", before: {cursor}"))
        .unwrap_or_default();
    let event = "label { name } actor { __typename login }";
    format!(
        "timelineItems(last: {last}{before}, itemTypes: [LABELED_EVENT, UNLABELED_EVENT]) \
         {{ pageInfo {{ hasPreviousPage startCursor }} nodes {{ __typename \
         ... on LabeledEvent {{ {event} }} ... on UnlabeledEvent {{ {event} }} }} }}"
    )
}

/// One page of an issue's label events.
pub(crate) struct Events {
    /// The page's changes, newest first.
    pub changes: Vec<LabelChange>,
    /// The cursor the page before this one ends at; `None` when the history starts here.
    pub before: Option<String>,
}

impl Events {
    /// The page `connection` gives, a [`events_connection`]'s value, where the events at the
    /// indexes `refused` each came with an error.
    pub fn of(
        connection: &Value,
        refused: &HashSet<u64>,
        endpoint: &str,
    ) -> Result<Self, ReadError> {
        let nodes = connection
            .get("nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| unexpected(endpoint))?;
        let mut changes = (0u64..)
            .zip(nodes)
            .map(|(index, event)| {
                if refused.contains(&index) {
                    Ok(LabelChange::default())
                } else {
                    change_of(event, endpoint)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        changes.reverse();
        let page = connection
            .get("pageInfo")
            .ok_or_else(|| unexpected(endpoint))?;
        let earlier = page
            .get("hasPreviousPage")
            .and_then(Value::as_bool)
            .ok_or_else(|| unexpected(endpoint))?;
        let before = earlier
            .then(|| str_at(page, "startCursor", endpoint))
            .transpose()?;
        Ok(Self { changes, before })
    }
}

/// One label event; a `null` one, and one whose label has no name, is a change of an unnamed
/// label.
pub(crate) fn change_of(event: &Value, endpoint: &str) -> Result<LabelChange, ReadError> {
    let Some(label) = event.pointer("/label/name").and_then(Value::as_str) else {
        return Ok(LabelChange::default());
    };
    let added = match event.get("__typename").and_then(Value::as_str) {
        Some("LabeledEvent") => true,
        Some("UnlabeledEvent") => false,
        _ => return Err(unexpected(endpoint)),
    };
    let actor = match event.get("actor") {
        None | Some(Value::Null) => None,
        Some(actor) => Some(setter_of(actor, endpoint)?),
    };
    Ok(LabelChange {
        label: Some(label.to_owned()),
        added,
        actor,
    })
}

/// The account of an event's `actor`.
pub(crate) fn setter_of(actor: &Value, endpoint: &str) -> Result<LabelSetter, ReadError> {
    let login = str_at(actor, "login", endpoint)?;
    let kind = actor.get("__typename").and_then(Value::as_str);
    let login = if kind == Some("Bot") && !is_bot(&login, None) {
        format!("{login}[bot]")
    } else {
        login
    };
    Ok(LabelSetter {
        bot: is_bot(&login, kind),
        login: Login(login),
    })
}

/// The index of the event `error` lies inside, when it lies inside one of the events of a
/// single-issue query: this module's or the `issue_text` module's.
pub(crate) fn refused_event(error: &Value) -> Option<u64> {
    let path = error.get("path").and_then(Value::as_array)?;
    let inside = path
        .iter()
        .zip(EVENTS_PATH)
        .all(|(part, name)| part == name);
    path.get(EVENTS_PATH.len())
        .filter(|_| inside)
        .and_then(Value::as_u64)
}

impl GitHubReads {
    /// Who set each of `labels`, which `issue` carries now, as the module documentation says.
    /// Every label asked for is in the answer; with none, nothing is sent. A history that needs
    /// more than [`MAX_PAGES`] pages is [`ReadError::TooManyPages`].
    pub async fn read_label_setters(
        &self,
        token: &Token,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, ReadError> {
        if labels.is_empty() {
            return Ok(LabelSetters::default());
        }
        let mut changes = self.label_changes(token, &issue, labels).await?;
        let lags = labels.iter().any(|label| {
            deciding_change(label, &changes)
                .is_none_or(|change| change.label.is_some() && !change.added)
        });
        if lags {
            tokio::time::sleep(self.rest.policy().base_delay).await;
            changes = self.label_changes(token, &issue, labels).await?;
        }
        let mut setters = LabelSetters::default();
        for label in labels {
            setters.insert(label, SetBy::of(deciding_change(label, &changes)));
        }
        Ok(setters)
    }

    /// The label changes of `issue`, newest first, back to the page that decides the last of
    /// `labels` or to the start of the history.
    async fn label_changes(
        &self,
        token: &Token,
        issue: &IssueNumber,
        labels: &[String],
    ) -> Result<Vec<LabelChange>, ReadError> {
        let query = format!(
            "query($owner: String!, $repo: String!, $number: Int!, $before: String) \
             {{ repository(owner: $owner, name: $repo) {{ issue(number: $number) {{ {} }} }} }}",
            events_connection(PER_PAGE, Some("$before"))
        );
        let mut changes = Vec::new();
        let mut before: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let body = serde_json::json!({
                "query": query,
                "variables": {
                    "owner": self.owner(),
                    "repo": self.repo(),
                    "number": issue.0,
                    "before": before,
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
            let events = data
                .pointer("/repository/issue/timelineItems")
                .ok_or_else(|| unexpected(endpoint))?;
            let refused = errors.iter().filter_map(refused_event).collect();
            let page = Events::of(events, &refused, endpoint)?;
            changes.extend(page.changes);
            let decided = |label: &String| deciding_change(label, &changes).is_some();
            if page.before.is_none() || labels.iter().all(decided) {
                return Ok(changes);
            }
            before = page.before;
        }
        Err(ReadError::TooManyPages {
            endpoint: format!("POST {GRAPHQL_PATH}"),
        })
    }
}
