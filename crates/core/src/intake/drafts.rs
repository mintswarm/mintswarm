//! The ticket drafts in Postgres, `mintswarm.ticket_drafts`, and the two facts of a project a
//! draft is checked against: whether it exists and which issue numbers its work-item DAG holds.
//!
//! [`insert`] and [`update`] write in the caller's [`LockedTx`], which also records the action.
//! [`draft`] and [`known_issues`] take a connection, so they read in a `LockedTx` or in a
//! `Snapshot` alike. Every statement is in `intake/sql.rs`.

use std::collections::BTreeSet;
use std::time::SystemTime;

use deadpool_postgres::Object;
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::watch::v1::UntrustedText;
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql};
use uuid::Uuid;

use super::sql;
use super::ticket::TicketContent;
use crate::observe::timestamp;
use crate::queue::{LockedTx, PgJobQueueError, tx_error};

/// A draft's key: its project's id and its own, which make up its resource name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftKey {
    pub(super) project: String,
    pub(super) id: Uuid,
}

impl DraftKey {
    /// The draft's resource name, `projects/{project}/ticketDrafts/{draft}`, the id in its
    /// canonical text.
    pub(super) fn name(&self) -> String {
        format!(
            "projects/{}/ticketDrafts/{}",
            self.project,
            self.id.hyphenated()
        )
    }
}

/// A stored draft.
#[derive(Clone, Debug)]
pub(super) struct StoredDraft {
    key: DraftKey,
    version: i64,
    pub(super) state: pb::TicketDraftState,
    requester: String,
    pub(super) content: TicketContent,
    issue: u64,
    created_at: SystemTime,
    updated_at: SystemTime,
}

/// `text` whole, as untrusted text.
fn whole(text: String) -> UntrustedText {
    UntrustedText {
        truncated: false,
        original_length: u32::try_from(text.len()).unwrap_or(u32::MAX),
        text,
    }
}

impl StoredDraft {
    /// The draft's etag: its version in decimal.
    pub(super) fn etag(&self) -> String {
        self.version.to_string()
    }

    /// The draft as the Control API serves it, its text whole.
    pub(super) fn resource(self) -> pb::TicketDraft {
        let content = self.content;
        pb::TicketDraft {
            name: self.key.name(),
            etag: self.version.to_string(),
            kind: content.kind,
            title: Some(whole(content.title)),
            problem: Some(whole(content.problem)),
            suggested_approach: Some(whole(content.suggested_approach)),
            non_goals: Some(whole(content.non_goals)),
            acceptance_criteria: content.acceptance_criteria.into_iter().map(whole).collect(),
            components: content.components,
            parent: content.parent,
            blocked_by: content.blocked_by,
            labels: content.labels,
            mintswarm_label: content.mintswarm_label,
            state: self.state.into(),
            issue: self.issue,
            requester: self.requester,
            created_at: Some(timestamp(self.created_at)),
            updated_at: Some(timestamp(self.updated_at)),
        }
    }
}

/// Column `index` of `row`.
pub(super) fn get<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, PgJobQueueError> {
    row.try_get(index).map_err(PgJobQueueError::Postgres)
}

/// An issue number as a `bigint`. Intake refuses a larger one before it writes.
fn bigint(number: u64) -> Result<i64, PgJobQueueError> {
    i64::try_from(number).map_err(|_| PgJobQueueError::OutOfRange(format!("issue number {number}")))
}

fn number(stored: i64) -> Result<u64, PgJobQueueError> {
    u64::try_from(stored).map_err(|_| PgJobQueueError::OutOfRange(format!("issue number {stored}")))
}

/// The draft of `row`, in the order of `sql.rs`'s `draft_columns!()`.
fn stored(row: &Row) -> Result<StoredDraft, PgJobQueueError> {
    let state: &str = get(row, 3)?;
    Ok(StoredDraft {
        key: DraftKey {
            project: get(row, 0)?,
            id: get(row, 1)?,
        },
        version: get(row, 2)?,
        state: match state {
            "draft" => pb::TicketDraftState::Draft,
            "submitting" => pb::TicketDraftState::Submitting,
            "submitted" => pb::TicketDraftState::Submitted,
            other => {
                return Err(PgJobQueueError::OutOfRange(format!("draft state {other}")));
            }
        },
        requester: get(row, 4)?,
        content: TicketContent {
            kind: get(row, 5)?,
            title: get(row, 6)?,
            problem: get(row, 7)?,
            suggested_approach: get(row, 8)?,
            non_goals: get(row, 9)?,
            acceptance_criteria: get(row, 10)?,
            components: get(row, 11)?,
            parent: get::<Option<i64>>(row, 12)?.map(number).transpose()?,
            blocked_by: get::<Vec<i64>>(row, 13)?
                .into_iter()
                .map(number)
                .collect::<Result<_, _>>()?,
            labels: get(row, 14)?,
            mintswarm_label: get(row, 15)?,
        },
        issue: get::<Option<i64>>(row, 16)?
            .map(number)
            .transpose()?
            .unwrap_or_default(),
        created_at: get(row, 17)?,
        updated_at: get(row, 18)?,
    })
}

/// Runs the write `text` of draft `key` in `tx`, with `content` as `$3` to `$13` and then
/// `rest`, and gives the row it returns.
async fn write(
    tx: &LockedTx,
    text: &str,
    key: &DraftKey,
    content: &TicketContent,
    rest: &[&(dyn ToSql + Sync)],
) -> Result<StoredDraft, PgJobQueueError> {
    let parent = content.parent.map(bigint).transpose()?;
    let blocked_by: Vec<i64> = content
        .blocked_by
        .iter()
        .copied()
        .map(bigint)
        .collect::<Result<_, _>>()?;
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![
        &key.project,
        &key.id,
        &content.kind,
        &content.title,
        &content.problem,
        &content.suggested_approach,
        &content.non_goals,
        &content.acceptance_criteria,
        &content.components,
        &parent,
        &blocked_by,
        &content.labels,
        &content.mintswarm_label,
    ];
    params.extend_from_slice(rest);
    stored(&tx.query_one(text, &params).await?)
}

/// Stores the new draft `key` with `content`, created by `requester`, at the kept clock, in the
/// caller's locked transaction `tx`.
pub(super) async fn insert(
    tx: &LockedTx,
    key: &DraftKey,
    content: &TicketContent,
    requester: &str,
) -> Result<StoredDraft, PgJobQueueError> {
    write(tx, sql::INSERT, key, content, &[&requester]).await
}

/// Replaces the whole content of draft `key` with `content` and raises its version, at the kept
/// clock, in the caller's locked transaction `tx`, in which the caller has read the draft and
/// checked its state and etag.
pub(super) async fn update(
    tx: &LockedTx,
    key: &DraftKey,
    content: &TicketContent,
) -> Result<StoredDraft, PgJobQueueError> {
    write(tx, sql::UPDATE, key, content, &[]).await
}

/// Runs the read `text` on `client`, the connection of a locked transaction or a snapshot.
pub(super) async fn rows(
    client: &Object,
    text: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Vec<Row>, PgJobQueueError> {
    let read = async {
        let statement = client.prepare_cached(text).await?;
        client.query(&statement, params).await
    };
    Ok(read.await.map_err(tx_error)?)
}

/// The draft `key`, read on `client`; `None` when there is none.
pub(super) async fn draft(
    client: &Object,
    key: &DraftKey,
) -> Result<Option<StoredDraft>, PgJobQueueError> {
    rows(client, sql::DRAFT, &[&key.project, &key.id])
        .await?
        .first()
        .map(stored)
        .transpose()
}

/// Whether `project` exists, read in the caller's locked transaction `tx`.
pub(super) async fn project_exists(tx: &LockedTx, project: &str) -> Result<bool, PgJobQueueError> {
    get(&tx.query_one(sql::PROJECT_EXISTS, &[&project]).await?, 0)
}

/// The issue numbers `content` names, as its parent or a blocker, that have a full row in the
/// tracker repository of `project`'s work-item DAG, read on `client`.
pub(super) async fn known_issues(
    client: &Object,
    project: &str,
    content: &TicketContent,
) -> Result<BTreeSet<u64>, PgJobQueueError> {
    let named: Vec<i64> = content
        .parent
        .iter()
        .chain(&content.blocked_by)
        .copied()
        .map(bigint)
        .collect::<Result<_, _>>()?;
    rows(client, sql::KNOWN_ISSUES, &[&project, &named])
        .await?
        .iter()
        .map(|row| get(row, 0).and_then(number))
        .collect()
}
