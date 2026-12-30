//! The ticket search's reads of the work-item DAG: a project's tracker repository, and a page of
//! its full rows by title, under a [`TicketFilter`].
//!
//! Both read on the caller's snapshot connection, so a page agrees with the project it was read
//! for. The components filter is resolved before the read, in memory, from the project's loaded
//! settings ([`Components`]). Every statement is in `intake/sql.rs`.

use std::time::SystemTime;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::item_dag::{ItemState, NodeKind};

use super::drafts::{get, rows};
use super::sql;
use crate::item_dag::{ItemCursor, micros};
use crate::queue::{LimitedClient, PgJobQueueError};
use crate::watch::AdmissionLookup;

/// A `SearchTickets` request's filters, checked: AND across fields, OR within one; an empty
/// list, an empty query or `None` matches every row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TicketFilter {
    /// The text a title or short title holds, as sent; the store folds its case.
    pub(crate) query: String,
    pub(crate) kinds: Vec<NodeKind>,
    /// `msw-state` values.
    pub(crate) states: Vec<String>,
    /// Whether the state counts as open ([`ItemState::counts_open`]).
    pub(crate) open: Option<bool>,
    /// Component names of the project's config.
    pub(crate) components: Vec<String>,
}

/// The labels a components filter matches, resolved from the project's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Components {
    /// No components filter: every row.
    Any,
    /// The rows that carry any of these labels: the label `tracker.components` builds for each
    /// name of the project config's `components`, its per-name label or its template's,
    /// compared exactly. A name the config does not have gives no label, and none do outside
    /// labels mode, so such a filter matches nothing.
    Labels(Vec<String>),
    /// A components filter the project's settings, not loaded yet, cannot resolve.
    Unavailable,
}

impl Components {
    /// The components filter `names` under the settings `lookup` finds.
    pub(super) fn resolve(names: &[String], lookup: &AdmissionLookup) -> Self {
        if names.is_empty() {
            return Self::Any;
        }
        let AdmissionLookup::Loaded(settings) = lookup else {
            return Self::Unavailable;
        };
        Self::Labels(match &settings.components {
            Some(components) if components.reads_labels() => names
                .iter()
                .filter(|name| settings.component_names.contains(name.as_str()))
                .map(|name| components.label(name))
                .collect(),
            _ => Vec::new(),
        })
    }
}

/// A full row the search found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TicketRow {
    pub(super) issue: IssueNumber,
    pub(super) kind: Option<NodeKind>,
    pub(super) state: ItemState,
    pub(super) msw_state: Option<String>,
    pub(super) msw_state_since: Option<SystemTime>,
    /// NULL on a row not reconciled since the tracker fields were added.
    pub(super) title: Option<String>,
    pub(super) short_title: Option<String>,
    pub(super) labels: Vec<String>,
    /// Where the page after this row starts.
    pub(super) cursor: ItemCursor,
}

/// A page of the search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TicketPage {
    pub(super) rows: Vec<TicketRow>,
    /// Whether more rows follow the page.
    pub(super) more: bool,
}

/// The value of `all` named `text`, as `as_str` names it.
fn named<T: Copy>(
    all: &[T],
    as_str: fn(T) -> &'static str,
    text: &str,
) -> Result<T, PgJobQueueError> {
    all.iter()
        .copied()
        .find(|value| as_str(*value) == text)
        .ok_or_else(|| PgJobQueueError::OutOfRange(format!("item {text:?}")))
}

/// An issue number as a `bigint`; a token never holds a larger one.
fn bigint(issue: &IssueNumber) -> Result<i64, PgJobQueueError> {
    i64::try_from(issue.0).map_err(|_| PgJobQueueError::OutOfRange(format!("issue {}", issue.0)))
}

/// The tracker repository of `project`, in ASCII lower case and empty when it has none, read on
/// `client`; `None` when there is no such project.
pub(super) async fn project(
    client: &LimitedClient,
    project: &str,
) -> Result<Option<String>, PgJobQueueError> {
    rows(client, sql::SEARCH_PROJECT, &[&project])
        .await?
        .first()
        .map(|row| get(row, 0))
        .transpose()
}

/// The page of `project`'s full rows in `repository` that `filter` and `components` pass, after
/// `after` (from the first row when `None`), at most `limit` rows, read on `client`.
pub(super) async fn page(
    client: &LimitedClient,
    project: &str,
    repository: &str,
    filter: &TicketFilter,
    components: &Components,
    after: Option<&ItemCursor>,
    limit: usize,
) -> Result<TicketPage, PgJobQueueError> {
    let kinds: Option<Vec<&str>> =
        (!filter.kinds.is_empty()).then(|| filter.kinds.iter().map(|kind| kind.as_str()).collect());
    let states: Option<&[String]> = (!filter.states.is_empty()).then_some(&filter.states[..]);
    let labels: Option<&[String]> = match components {
        Components::Labels(labels) => Some(labels),
        Components::Any | Components::Unavailable => None,
    };
    let after_time = after.and_then(|cursor| cursor.updated_at);
    let after_issue = after.map(|cursor| bigint(&cursor.issue)).transpose()?;
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);
    let mut rows = rows(
        client,
        sql::SEARCH_PAGE,
        &[
            &project,
            &repository,
            &filter.query,
            &kinds,
            &states,
            &filter.open,
            &labels,
            &after_time,
            &after_issue,
            &fetch,
        ],
    )
    .await?
    .iter()
    .map(ticket_row)
    .collect::<Result<Vec<_>, _>>()?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(TicketPage { rows, more })
}

/// The row of `row`, in the order of `sql.rs`'s `SEARCH_PAGE`.
fn ticket_row(row: &tokio_postgres::Row) -> Result<TicketRow, PgJobQueueError> {
    let issue: i64 = get(row, 0)?;
    let issue = u64::try_from(issue)
        .map(IssueNumber)
        .map_err(|_| PgJobQueueError::OutOfRange(format!("issue {issue}")))?;
    let updated_at: Option<SystemTime> = get(row, 8)?;
    Ok(TicketRow {
        kind: get::<Option<&str>>(row, 1)?
            .map(|kind| named(NodeKind::ALL, NodeKind::as_str, kind))
            .transpose()?,
        state: named(ItemState::ALL, ItemState::as_str, get(row, 2)?)?,
        msw_state: get(row, 3)?,
        msw_state_since: get(row, 4)?,
        title: get(row, 5)?,
        short_title: get(row, 6)?,
        labels: get(row, 7)?,
        cursor: ItemCursor {
            updated_at: updated_at.map(micros),
            issue: issue.clone(),
        },
        issue,
    })
}
