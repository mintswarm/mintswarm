//! The changes of a role's field on one issue, read from its timeline with a token the caller
//! passes in.
//!
//! [`GitHubReads::read_label_history`] pages the REST `issues/{n}/timeline` and keeps the
//! `labeled` and `unlabeled` events whose label a [`LabelPattern`] reads, in labels mode.
//! [`GitHubReads::read_field_history`] reads the issue's `timelineItems` of the three issue
//! field event types through a read-only GraphQL query, in field mode, and keeps the events of
//! the single-select field of the name asked for: an `IssueFieldAddedEvent` is an add, an
//! `IssueFieldChangedEvent` a removal of its previous value and an add of its new one at the same
//! time, and an `IssueFieldRemovedEvent` a clear. An event of another field type, which carries
//! no name under the single-select fragment, or of a field of another name, is skipped.
//!
//! Both list the changes in timeline order, and a timeline longer than
//! [`MAX_PAGES`](crate::MAX_PAGES) pages is [`ReadError::TooManyPages`].

use mintswarm_domain::field::{FieldChange, FieldChangeKind, LabelPattern};
use mintswarm_domain::ids::IssueNumber;
use serde_json::Value;

use crate::edit_history::not_found_errors;
use crate::pulls::graphql_data;
use crate::reads::{GitHubReads, MAX_PAGES, ReadError, str_at, unexpected, utc_at};
use crate::rest::GRAPHQL_PATH;
use crate::secret::Token;

/// Timeline items asked for per page.
const ITEMS_PER_PAGE: usize = 100;

/// The fields read of an issue field event's field: its type, and a single select's name.
const FIELD: &str = "issueField { __typename ... on IssueFieldSingleSelect { name } }";

/// The read-only query for one page of an issue's field events after `$after`.
fn history_query() -> String {
    format!(
        "query($owner: String!, $repo: String!, $number: Int!, $after: String) \
         {{ repository(owner: $owner, name: $repo) {{ issue(number: $number) \
         {{ timelineItems(first: {ITEMS_PER_PAGE}, after: $after, itemTypes: \
         [ISSUE_FIELD_ADDED_EVENT, ISSUE_FIELD_CHANGED_EVENT, ISSUE_FIELD_REMOVED_EVENT]) \
         {{ pageInfo {{ hasNextPage endCursor }} nodes {{ __typename \
         ... on IssueFieldAddedEvent {{ createdAt {FIELD} value }} \
         ... on IssueFieldChangedEvent {{ createdAt {FIELD} previousValue newValue }} \
         ... on IssueFieldRemovedEvent {{ createdAt {FIELD} }} }} }} }} }} }}"
    )
}

impl GitHubReads {
    /// The changes of the labels `pattern` reads on `issue`, in the order the timeline lists
    /// them: a `labeled` event is an add of the option its label names, an `unlabeled` event its
    /// removal. Other labels and every other timeline entry are left out. A label event without
    /// its label or time is [`ReadError::Unexpected`]; a pattern without exactly one
    /// `{option}` reads no change.
    pub async fn read_label_history(
        &self,
        token: &Token,
        issue: IssueNumber,
        pattern: &str,
    ) -> Result<Vec<FieldChange>, ReadError> {
        let path = format!("{}/timeline", self.issue_path(issue.0));
        let endpoint = format!("GET {path}");
        let entries = self.get_paged(token, &path, None).await?;
        let Some(pattern) = LabelPattern::new(pattern) else {
            return Ok(Vec::new());
        };
        let mut changes = Vec::new();
        for entry in &entries {
            let added = match entry.get("event").and_then(Value::as_str) {
                Some("labeled") => true,
                Some("unlabeled") => false,
                _ => continue,
            };
            let label = entry.get("label").ok_or_else(|| unexpected(&endpoint))?;
            let name = str_at(label, "name", &endpoint)?;
            let Some(option) = pattern.option_of(&name) else {
                continue;
            };
            let option = option.to_owned();
            changes.push(FieldChange {
                at: utc_at(entry, "created_at", &endpoint)?,
                kind: if added {
                    FieldChangeKind::Added(option)
                } else {
                    FieldChangeKind::Removed(Some(option))
                },
            });
        }
        Ok(changes)
    }

    /// The changes of the single-select issue field named `field_name` on `issue`, in the
    /// order the timeline lists them, read page by page. A missing issue is
    /// [`ReadError::NotFound`], a GraphQL error [`ReadError::GraphQl`], and a kept event without
    /// its time or value [`ReadError::Unexpected`].
    pub async fn read_field_history(
        &self,
        token: &Token,
        issue: IssueNumber,
        field_name: &str,
    ) -> Result<Vec<FieldChange>, ReadError> {
        let mut changes = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let body = serde_json::json!({
                "query": history_query(),
                "variables": {
                    "owner": self.owner(),
                    "repo": self.repo(),
                    "number": issue.0,
                    "after": after,
                },
            });
            // A query changes nothing on GitHub.
            let reply = self
                .rest
                .post_idempotent(GRAPHQL_PATH, token, &body)
                .await?;
            let endpoint = &reply.endpoint;
            let data = graphql_data(&reply).map_err(not_found_errors)?;
            let items = match data.pointer("/repository/issue") {
                None | Some(Value::Null) => {
                    return Err(ReadError::NotFound {
                        endpoint: endpoint.clone(),
                    });
                }
                Some(issue) => issue
                    .get("timelineItems")
                    .ok_or_else(|| unexpected(endpoint))?,
            };
            let nodes = items
                .get("nodes")
                .and_then(Value::as_array)
                .ok_or_else(|| unexpected(endpoint))?;
            for node in nodes {
                field_changes(node, field_name, endpoint, &mut changes)?;
            }
            let page = items.get("pageInfo").ok_or_else(|| unexpected(endpoint))?;
            let more = page
                .get("hasNextPage")
                .and_then(Value::as_bool)
                .ok_or_else(|| unexpected(endpoint))?;
            if !more {
                return Ok(changes);
            }
            after = Some(str_at(page, "endCursor", endpoint)?);
        }
        Err(ReadError::TooManyPages {
            endpoint: format!("POST {GRAPHQL_PATH}"),
        })
    }
}

/// The changes `node`, one issue field event, makes to the field named `field_name`, pushed
/// onto `changes`; nothing for an event of another field.
fn field_changes(
    node: &Value,
    field_name: &str,
    endpoint: &str,
    changes: &mut Vec<FieldChange>,
) -> Result<(), ReadError> {
    let name = node.pointer("/issueField/name").and_then(Value::as_str);
    if name != Some(field_name) {
        return Ok(());
    }
    let at = utc_at(node, "createdAt", endpoint)?;
    let change = |kind| FieldChange {
        at: at.clone(),
        kind,
    };
    match node.get("__typename").and_then(Value::as_str) {
        Some("IssueFieldAddedEvent") => {
            changes.push(change(FieldChangeKind::Added(str_at(
                node, "value", endpoint,
            )?)));
        }
        Some("IssueFieldChangedEvent") => {
            let previous = str_at(node, "previousValue", endpoint)?;
            let new = str_at(node, "newValue", endpoint)?;
            changes.push(change(FieldChangeKind::Removed(Some(previous))));
            changes.push(change(FieldChangeKind::Added(new)));
        }
        Some("IssueFieldRemovedEvent") => changes.push(change(FieldChangeKind::Removed(None))),
        _ => return Err(unexpected(endpoint)),
    }
    Ok(())
}
