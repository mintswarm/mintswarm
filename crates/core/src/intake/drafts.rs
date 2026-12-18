//! The ticket drafts in Postgres, `mintswarm.ticket_drafts`, and the two facts of a project a
//! draft is checked against: whether it exists and which issue numbers its work-item DAG holds.
//!
//! [`insert`] and [`update`] write in the caller's [`LockedTx`], which also records the action.
//! [`draft`] and [`known_issues`] take a connection, so they read in a `LockedTx` or in a
//! `Snapshot` alike. Every statement is in `intake/sql.rs`.
//!
//! A submit holds a draft through its submit claim, a [`Claim`]. [`claim`], [`take_over`],
//! [`append_orphan`], [`release`] and [`commit`] write it in the caller's `LockedTx`, each a
//! single statement under a fence that changes no row when the fence does not hold, and each
//! answers whether a row matched.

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

#[cfg(all(test, feature = "pg-tests"))]
mod claim_test;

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
    /// The submit claim, set exactly while a submit holds the draft or once it has filed it.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(dead_code, reason = "SubmitTicket's flow is the caller")
    )]
    claim: Option<Claim>,
}

/// A draft's submit claim: a submit's hold on the draft while it files the draft's ticket.
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "SubmitTicket's flow is the caller")
)]
#[derive(Clone, Debug)]
pub(super) struct Claim {
    /// The claimer's identity.
    pub(super) identity: String,
    /// The claimer's request id.
    pub(super) request_id: String,
    /// The plane's clock when the claim was taken, or last taken over.
    pub(super) claimed_at: SystemTime,
    /// The tracker-clock time the claimer's lookup lists issues from, as text.
    pub(super) since: String,
    /// The issues filed by the claimers this claim took over from, in the order they were added.
    pub(super) orphans: Vec<u64>,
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
        claim: stored_claim(row)?,
    })
}

/// The submit claim of `row`, at indices 19 to 23 of `sql.rs`'s `draft_columns!()`: `None` when
/// all five columns are null, and an error when only some are.
fn stored_claim(row: &Row) -> Result<Option<Claim>, PgJobQueueError> {
    let identity: Option<String> = get(row, 19)?;
    let request_id: Option<String> = get(row, 20)?;
    let claimed_at: Option<SystemTime> = get(row, 21)?;
    let since: Option<String> = get(row, 22)?;
    let orphans: Option<Vec<i64>> = get(row, 23)?;
    match (identity, request_id, claimed_at, since, orphans) {
        (Some(identity), Some(request_id), Some(claimed_at), Some(since), Some(orphans)) => {
            Ok(Some(Claim {
                identity,
                request_id,
                claimed_at,
                since,
                orphans: orphans.into_iter().map(number).collect::<Result<_, _>>()?,
            }))
        }
        (None, None, None, None, None) => Ok(None),
        _ => Err(PgJobQueueError::OutOfRange(
            "a partial draft claim".to_owned(),
        )),
    }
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

/// Runs the fenced claim statement `text` in `tx` with `params`, and answers whether it changed
/// the row.
async fn fenced(
    tx: &LockedTx,
    text: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<bool, PgJobQueueError> {
    Ok(tx.execute(text, params).await? == 1)
}

/// Claims draft `key` for a submit, in the caller's locked transaction `tx`: the draft becomes
/// `submitting`, held by `identity` with `request_id` from the kept clock, with the lookup's
/// `since` and no orphans. Fence: the draft is a `draft` at `version`. Answers whether it matched.
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "SubmitTicket's flow is the caller")
)]
pub(super) async fn claim(
    tx: &LockedTx,
    key: &DraftKey,
    version: i64,
    identity: &str,
    request_id: &str,
    since: &str,
) -> Result<bool, PgJobQueueError> {
    fenced(
        tx,
        sql::CLAIM,
        &[
            &key.project,
            &key.id,
            &version,
            &identity,
            &request_id,
            &since,
        ],
    )
    .await
}

/// Takes over draft `key`'s claim, in the caller's locked transaction `tx`: `identity` and
/// `request_id` replace the held claimer and the claim restarts at the kept clock, keeping the
/// version, `since` and the orphans. Fence: the draft is `submitting`, held by `held_identity`
/// with `held_request_id`, and the claim is at least 15 minutes old. Answers whether it matched.
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "SubmitTicket's flow is the caller")
)]
pub(super) async fn take_over(
    tx: &LockedTx,
    key: &DraftKey,
    held_identity: &str,
    held_request_id: &str,
    identity: &str,
    request_id: &str,
) -> Result<bool, PgJobQueueError> {
    fenced(
        tx,
        sql::TAKEOVER,
        &[
            &key.project,
            &key.id,
            &held_identity,
            &held_request_id,
            &identity,
            &request_id,
        ],
    )
    .await
}

/// Adds `issue` to draft `key`'s orphans, in the caller's locked transaction `tx`. Fence: the
/// draft is `submitting`. Answers whether it matched.
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "SubmitTicket's flow is the caller")
)]
pub(super) async fn append_orphan(
    tx: &LockedTx,
    key: &DraftKey,
    issue: u64,
) -> Result<bool, PgJobQueueError> {
    let issue = bigint(issue)?;
    fenced(tx, sql::APPEND_ORPHANS, &[&key.project, &key.id, &issue]).await
}

/// Releases draft `key`'s claim, in the caller's locked transaction `tx`: the draft goes back to
/// `draft` with no claim, at its version. Fence: the draft is `submitting`, held by `identity`
/// with `request_id`, with no orphans. Answers whether it matched.
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "SubmitTicket's flow is the caller")
)]
pub(super) async fn release(
    tx: &LockedTx,
    key: &DraftKey,
    identity: &str,
    request_id: &str,
) -> Result<bool, PgJobQueueError> {
    fenced(
        tx,
        sql::RELEASE,
        &[&key.project, &key.id, &identity, &request_id],
    )
    .await
}

/// Commits draft `key`'s submit, in the caller's locked transaction `tx`: the draft becomes
/// `submitted` as `issue`, keeping its claim and version. Fence: the draft is `submitting`, held by
/// `identity` with `request_id`, and its orphans are exactly `orphans`, the set the caller read.
/// Answers whether it matched.
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "SubmitTicket's flow is the caller")
)]
pub(super) async fn commit(
    tx: &LockedTx,
    key: &DraftKey,
    identity: &str,
    request_id: &str,
    orphans: &[u64],
    issue: u64,
) -> Result<bool, PgJobQueueError> {
    let orphans: Vec<i64> = orphans
        .iter()
        .copied()
        .map(bigint)
        .collect::<Result<_, _>>()?;
    let issue = bigint(issue)?;
    fenced(
        tx,
        sql::COMMIT,
        &[
            &key.project,
            &key.id,
            &identity,
            &request_id,
            &orphans,
            &issue,
        ],
    )
    .await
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
