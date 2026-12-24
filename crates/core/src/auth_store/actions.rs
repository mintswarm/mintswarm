//! User action records, in `user_actions`: one row for each GitHub write the plane makes as a
//! person, distinct from the Control API's `actions`.

use mintswarm_domain::auth::{ActionKindName, ActionOutcome, ActionRecord, ActionTarget};
use mintswarm_domain::ids::{ActionId, GitHubUserId, IdentityId, SessionId};
use tokio_postgres::Row;

use super::{AuthStoreError, names};
use crate::ext::PgTx;

/// Adds a user action record, every column in order.
const INSERT: &str = "INSERT INTO mintswarm.user_actions (id, identity, session, github_user, \
     action_kind, target, requested_at, outcome, github_object_id, echo_delivery_id) \
     VALUES ($1::text, $2::text, $3::text, $4::bigint, $5::text, $6::text, $7::timestamptz, \
     $8::text, $9::text, $10::text)";

/// User action record `$1`, every column in order.
const FIND: &str = "SELECT id, identity, session, github_user, action_kind, target, \
     requested_at, outcome, github_object_id, echo_delivery_id \
     FROM mintswarm.user_actions WHERE id = $1::text";

/// Sets the outcome, the GitHub object id and the echo's delivery id of record `$1`.
const UPDATE: &str = "UPDATE mintswarm.user_actions SET outcome = $2::text, \
     github_object_id = $3::text, echo_delivery_id = $4::text WHERE id = $1::text";

/// Adds `record`. Its action kind is checked before any statement is sent.
pub async fn insert(tx: &PgTx, record: &ActionRecord) -> Result<(), AuthStoreError> {
    names::action_kind(&record.action_kind.0)?;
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

/// Sets the outcome, the GitHub object id and the echo's delivery id of `record.id` to
/// `record`'s; false when there is no such record. The other fields are kept as stored.
pub async fn update(tx: &PgTx, record: &ActionRecord) -> Result<bool, AuthStoreError> {
    let updated = tx
        .limited()
        .execute(
            UPDATE,
            &[
                &record.id.0,
                &outcome_name(record.outcome),
                &record.github_object_id,
                &record.echo_delivery_id,
            ],
        )
        .await?;
    Ok(updated == 1)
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
    })
}
