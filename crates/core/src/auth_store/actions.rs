//! User action records, in `user_actions`: one row for each GitHub write the plane makes as a
//! person, distinct from the Control API's `actions`.
//!
//! Beside [`insert`], [`find`] and [`update`], the echo linker's lookups match the webhook
//! delivery that echoes a write to its record, within the delivery's project ([`linked_by`],
//! [`claim_by_object`], [`linked_by_object`], [`claim_edit`] and [`claim_by_tuple`]). Each claim
//! is one statement: an `UPDATE` of the row a plain `FOR UPDATE` subquery picks, so a claim that
//! meets the write path's outcome transaction waits for it and then rechecks the row, and a
//! claim never takes a record another delivery claimed. Every claim skips `refused` and `failed`
//! records and compares targets and values ignoring case. A second claim by one delivery breaks
//! the unique `echo_delivery_id` index: [`Uniqueness::EchoDelivery`](super::Uniqueness).

use std::time::{Duration, SystemTime};

use mintswarm_domain::auth::{ActionKindName, ActionOutcome, ActionRecord, ActionTarget};
use mintswarm_domain::ids::{ActionId, GitHubUserId, IdentityId, ProjectId, SessionId};
use tokio_postgres::Row;

use super::{AuthStoreError, names};
use crate::ext::PgTx;

/// Adds a user action record, every column in order.
const INSERT: &str = "INSERT INTO mintswarm.user_actions (id, identity, session, github_user, \
     action_kind, target, requested_at, outcome, github_object_id, echo_delivery_id, project, \
     value, echo_object_id) \
     VALUES ($1::text, $2::text, $3::text, $4::bigint, $5::text, $6::text, $7::timestamptz, \
     $8::text, $9::text, $10::text, $11::text, $12::text, $13::text)";

/// User action record `$1`, every column in order.
const FIND: &str = "SELECT id, identity, session, github_user, action_kind, target, \
     requested_at, outcome, github_object_id, echo_delivery_id, project, value, echo_object_id \
     FROM mintswarm.user_actions WHERE id = $1::text";

/// Sets the outcome and the GitHub object id of record `$1`, and clears its echo claim when the
/// claim's object is not object `$3`: the pending rule took the record for another write's echo.
const UPDATE: &str = "UPDATE mintswarm.user_actions SET outcome = $2::text, \
     github_object_id = $3::text, \
     echo_delivery_id = CASE WHEN echo_object_id <> $3::text THEN NULL \
         ELSE echo_delivery_id END, \
     echo_object_id = CASE WHEN echo_object_id <> $3::text THEN NULL ELSE echo_object_id END \
     WHERE id = $1::text";

/// The record of project `$1` that delivery `$2` claimed.
const LINKED_BY: &str = "SELECT id FROM mintswarm.user_actions \
     WHERE project = $1::text AND echo_delivery_id = $2::text";

/// Claims for delivery `$2`, echoing object `$6`, the unclaimed record of project `$1`, one of
/// kinds `$3`, on target `$4`, by GitHub user `$5`, that either holds object id `$6`, or, when
/// `$9` allows the pending rule, is still `started` with no object id, was requested from `$8` to
/// `$7`, holds value `$10` when it is given, and no record of the project, kinds and target
/// names `$6` as its echo's object. An object-id match comes first, then the oldest request.
const CLAIM_BY_OBJECT: &str = "UPDATE mintswarm.user_actions \
     SET echo_delivery_id = $2::text, echo_object_id = $6::text \
     WHERE id = (SELECT u.id FROM mintswarm.user_actions u \
         WHERE u.project = $1::text AND u.echo_delivery_id IS NULL \
         AND u.action_kind = ANY($3::text[]) AND lower(u.target) = lower($4::text) \
         AND u.github_user = $5::bigint AND u.outcome IN ('started', 'done') \
         AND (u.github_object_id = $6::text \
             OR ($9::boolean AND u.github_object_id IS NULL AND u.outcome = 'started' \
                 AND u.requested_at >= $8::timestamptz AND u.requested_at <= $7::timestamptz \
                 AND ($10::text IS NULL OR lower(u.value) = lower($10::text)) \
                 AND NOT EXISTS (SELECT 1 FROM mintswarm.user_actions c \
                     WHERE c.project = $1::text AND c.echo_object_id = $6::text \
                     AND c.action_kind = ANY($3::text[]) \
                     AND lower(c.target) = lower($4::text)))) \
         ORDER BY (u.github_object_id IS NOT DISTINCT FROM $6::text) DESC, u.requested_at, u.id \
         LIMIT 1 FOR UPDATE) \
     AND echo_delivery_id IS NULL \
     RETURNING id";

/// The record of project `$1`, one of kinds `$3`, on target `$4`, whose echo's object is `$2`,
/// the oldest first.
const LINKED_BY_OBJECT: &str = "SELECT id FROM mintswarm.user_actions \
     WHERE project = $1::text AND echo_object_id = $2::text \
     AND action_kind = ANY($3::text[]) AND lower(target) = lower($4::text) \
     ORDER BY requested_at, id LIMIT 1";

/// Claims for delivery `$2` the oldest unclaimed `started` or `done` record of project `$1`, one
/// of kinds `$3`, on target `$4`, by GitHub user `$5`, requested from `$7` to `$6`, holding value
/// `$8` when it is given.
const CLAIM_BY_WINDOW: &str = "UPDATE mintswarm.user_actions SET echo_delivery_id = $2::text \
     WHERE id = (SELECT u.id FROM mintswarm.user_actions u \
         WHERE u.project = $1::text AND u.echo_delivery_id IS NULL \
         AND u.action_kind = ANY($3::text[]) AND lower(u.target) = lower($4::text) \
         AND u.github_user = $5::bigint AND u.outcome IN ('started', 'done') \
         AND u.requested_at >= $7::timestamptz AND u.requested_at <= $6::timestamptz \
         AND ($8::text IS NULL OR lower(u.value) = lower($8::text)) \
         ORDER BY u.requested_at, u.id \
         LIMIT 1 FOR UPDATE) \
     AND echo_delivery_id IS NULL \
     RETURNING id";

/// What an echo claim matches on beside its rule's own key: the delivery's project and id, the
/// action kinds' value names, the record's target, the sender's GitHub user id, when the
/// delivery was received, and the window a request must fall in before that.
#[derive(Clone, Copy, Debug)]
pub struct EchoClaim<'a> {
    /// The project the delivery was routed to.
    pub project: &'a ProjectId,
    /// The delivery's id.
    pub delivery: &'a str,
    /// The `ActionKind` value names the record may have.
    pub kinds: &'a [&'a str],
    /// The record's target: `owner/name#N`, or `owner/name#N/comments/ID` for an edit.
    pub target: &'a str,
    /// The sender's GitHub user id.
    pub github_user: &'a GitHubUserId,
    /// When the delivery was received.
    pub received_at: SystemTime,
    /// How long after a request its echo may be received.
    pub window: Duration,
}

impl EchoClaim<'_> {
    /// The earliest request time the window admits.
    fn earliest(&self) -> SystemTime {
        self.received_at
            .checked_sub(self.window)
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }
}

/// Adds `record`. Its action kind is checked before any statement is sent.
pub async fn insert(tx: &PgTx, record: &ActionRecord) -> Result<(), AuthStoreError> {
    names::action_kind(&record.action_kind.0)?;
    let project = record.project.as_ref().map(|project| project.0.as_str());
    tx.limited()
        .execute(
            INSERT,
            &[
                &record.id.0,
                &record.identity.0,
                &record.session.0,
                &record.github_user.0,
                &record.action_kind.0,
                &record.target.0,
                &record.requested_at,
                &outcome_name(record.outcome),
                &record.github_object_id,
                &record.echo_delivery_id,
                &project,
                &record.value,
                &record.echo_object_id,
            ],
        )
        .await?;
    Ok(())
}

/// The record `id`, if there is one. Its action kind is checked as it is read.
pub async fn find(tx: &PgTx, id: &ActionId) -> Result<Option<ActionRecord>, AuthStoreError> {
    let row = tx.limited().query_opt(FIND, &[&id.0]).await?;
    row.map(|row| record(&row)).transpose()
}

/// Sets the outcome and the GitHub object id of `record.id` to `record`'s; false when there is
/// no such record. The other fields are kept as stored, but for a claim the outcome shows to be
/// another write's: when the record's echo object id is set and differs from `record`'s object
/// id, both echo columns are cleared, so the record's own echo can still claim it.
pub async fn update(tx: &PgTx, record: &ActionRecord) -> Result<bool, AuthStoreError> {
    let updated = tx
        .limited()
        .execute(
            UPDATE,
            &[
                &record.id.0,
                &outcome_name(record.outcome),
                &record.github_object_id,
            ],
        )
        .await?;
    Ok(updated == 1)
}

/// The record of `project` that `delivery` claimed, if any.
pub async fn linked_by(
    tx: &PgTx,
    project: &ProjectId,
    delivery: &str,
) -> Result<Option<ActionId>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(LINKED_BY, &[&project.0, &delivery])
        .await?;
    Ok(row.map(|row| ActionId(row.get(0))))
}

/// Claims for `claim`'s delivery, echoing the GitHub object `object_id`, the record that holds
/// that object id, or, when `pending` allows it, a record still `started` with no object id,
/// requested within the window, holding `commit` as its value when one is given, while no record
/// of the project, `claim`'s kinds and its target names `object_id` as its echo's object. An object-id match comes first, then
/// the oldest request. The claim sets the record's echo delivery id and echo object id.
///
/// # Errors
///
/// [`AuthStoreError::Conflict`] with [`Uniqueness::EchoDelivery`](super::Uniqueness) when the
/// delivery already claimed a record; [`AuthStoreError::Tx`] when the statement fails.
pub async fn claim_by_object(
    tx: &PgTx,
    claim: &EchoClaim<'_>,
    object_id: &str,
    pending: bool,
    commit: Option<&str>,
) -> Result<Option<ActionId>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(
            CLAIM_BY_OBJECT,
            &[
                &claim.project.0,
                &claim.delivery,
                &claim.kinds,
                &claim.target,
                &claim.github_user.0,
                &object_id,
                &claim.received_at,
                &claim.earliest(),
                &pending,
                &commit,
            ],
        )
        .await?;
    Ok(row.map(|row| ActionId(row.get(0))))
}

/// The record of `claim`'s project, one of its kinds, on its target, whose echo's object is
/// `object_id`, whatever its own object id: the record another copy of that object claimed. It
/// reads only.
pub async fn linked_by_object(
    tx: &PgTx,
    claim: &EchoClaim<'_>,
    object_id: &str,
) -> Result<Option<ActionId>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(
            LINKED_BY_OBJECT,
            &[&claim.project.0, &object_id, &claim.kinds, &claim.target],
        )
        .await?;
    Ok(row.map(|row| ActionId(row.get(0))))
}

/// Claims for `claim`'s delivery the oldest unclaimed `started` or `done` record of a comment
/// edit on `claim`'s comment target, requested within the window.
///
/// # Errors
///
/// As [`claim_by_object`].
pub async fn claim_edit(
    tx: &PgTx,
    claim: &EchoClaim<'_>,
) -> Result<Option<ActionId>, AuthStoreError> {
    claim_by_window(tx, claim, None).await
}

/// Claims for `claim`'s delivery the oldest unclaimed `started` or `done` record holding
/// `value`, requested within the window: the tuple rule of labels and fields.
///
/// # Errors
///
/// As [`claim_by_object`].
pub async fn claim_by_tuple(
    tx: &PgTx,
    claim: &EchoClaim<'_>,
    value: &str,
) -> Result<Option<ActionId>, AuthStoreError> {
    claim_by_window(tx, claim, Some(value)).await
}

/// [`CLAIM_BY_WINDOW`] for `claim`, with `value` when given.
async fn claim_by_window(
    tx: &PgTx,
    claim: &EchoClaim<'_>,
    value: Option<&str>,
) -> Result<Option<ActionId>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(
            CLAIM_BY_WINDOW,
            &[
                &claim.project.0,
                &claim.delivery,
                &claim.kinds,
                &claim.target,
                &claim.github_user.0,
                &claim.received_at,
                &claim.earliest(),
                &value,
            ],
        )
        .await?;
    Ok(row.map(|row| ActionId(row.get(0))))
}

/// The stored name of `outcome`.
fn outcome_name(outcome: ActionOutcome) -> &'static str {
    match outcome {
        ActionOutcome::Started => "started",
        ActionOutcome::Done => "done",
        ActionOutcome::Refused => "refused",
        ActionOutcome::Failed => "failed",
    }
}

/// The record of `row`, in the columns' order.
fn record(row: &Row) -> Result<ActionRecord, AuthStoreError> {
    let action_kind: String = row.get(4);
    names::action_kind(&action_kind)?;
    let outcome = match row.get::<_, &str>(7) {
        "started" => ActionOutcome::Started,
        "done" => ActionOutcome::Done,
        "refused" => ActionOutcome::Refused,
        "failed" => ActionOutcome::Failed,
        _ => {
            return Err(AuthStoreError::Corrupt {
                column: "user_actions.outcome",
            });
        }
    };
    Ok(ActionRecord {
        id: ActionId(row.get(0)),
        identity: IdentityId(row.get(1)),
        session: SessionId(row.get(2)),
        github_user: GitHubUserId(row.get(3)),
        action_kind: ActionKindName(action_kind),
        target: ActionTarget(row.get(5)),
        requested_at: row.get(6),
        outcome,
        github_object_id: row.get(8),
        echo_delivery_id: row.get(9),
        project: row.get::<_, Option<String>>(10).map(ProjectId),
        value: row.get(11),
        echo_object_id: row.get(12),
    })
}
