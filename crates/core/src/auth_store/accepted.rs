//! Accepted ownership states, in `accepted_states`: one per project and branch, added or
//! replaced with [`upsert`], read with [`find`] and dropped with [`remove`]. A recompute takes
//! the project's [`lock`] before it writes, so two plane instances never write an older state
//! over a newer one.

use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, OwnershipChanges,
};
use mintswarm_domain::ids::{IdentityId, ProjectId, RevId};
use tokio_postgres::Row;

use super::AuthStoreError;
use crate::ext::PgTx;

/// Adds the accepted state of project `$1` and branch `$2`, or replaces it, every column in
/// order.
const UPSERT: &str = "INSERT INTO mintswarm.accepted_states (project, branch, commit_id, \
     origin_kind, origin_operator, origin_by, policy_changes, bypass_by_owner, drift) \
     VALUES ($1::text, $2::text, $3::text, $4::text, $5::text, $6::text, $7::text, $8::boolean, \
     $9::text) \
     ON CONFLICT (project, branch) DO UPDATE SET commit_id = EXCLUDED.commit_id, \
     origin_kind = EXCLUDED.origin_kind, origin_operator = EXCLUDED.origin_operator, \
     origin_by = EXCLUDED.origin_by, policy_changes = EXCLUDED.policy_changes, \
     bypass_by_owner = EXCLUDED.bypass_by_owner, drift = EXCLUDED.drift";

/// The accepted state of project `$1` and branch `$2`, every column in order.
const FIND: &str = "SELECT project, branch, commit_id, origin_kind, origin_operator, origin_by, \
     policy_changes, bypass_by_owner, drift FROM mintswarm.accepted_states \
     WHERE project = $1::text AND branch = $2::text";

/// Drops the accepted state of project `$1` and branch `$2`.
const REMOVE: &str =
    "DELETE FROM mintswarm.accepted_states WHERE project = $1::text AND branch = $2::text";

/// Takes the transaction-level advisory lock of project `$1`'s accepted states.
const LOCK: &str = "SELECT pg_advisory_xact_lock($1::integer, hashtext($2::text))";

/// The class of the accepted states' advisory locks, the first key of [`lock`]: the ASCII bytes
/// `msac`, apart from the `mswm` keys of the leader, migration, job-queue and watch-log locks.
pub const ACCEPTED_LOCK_CLASS: i32 = 0x6d73_6163;

/// Takes the advisory lock of `project`'s accepted states until `tx` ends, waiting for a
/// transaction that holds it, within the transaction's lock wait.
pub async fn lock(tx: &PgTx, project: &ProjectId) -> Result<(), AuthStoreError> {
    tx.limited()
        .execute(LOCK, &[&ACCEPTED_LOCK_CLASS, &project.0])
        .await?;
    Ok(())
}

/// Drops the accepted state of `project`'s `branch`, and says whether there was one.
pub async fn remove(
    tx: &PgTx,
    project: &ProjectId,
    branch: AcceptedBranch,
) -> Result<bool, AuthStoreError> {
    let removed = tx
        .limited()
        .execute(REMOVE, &[&project.0, &branch_name(branch)])
        .await?;
    Ok(removed > 0)
}

/// Adds `state`, or replaces the state of its project and branch.
pub async fn upsert(tx: &PgTx, state: &AcceptedState) -> Result<(), AuthStoreError> {
    let (kind, operator, by) = match &state.origin {
        AcceptanceOrigin::Onboarding { operator } => ("onboarding", Some(operator.as_str()), None),
        AcceptanceOrigin::AcceptOwners { by } => ("accept_owners", None, Some(by.0.as_str())),
    };
    tx.limited()
        .execute(
            UPSERT,
            &[
                &state.project.0,
                &branch_name(state.branch),
                &state.commit.0,
                &kind,
                &operator,
                &by,
                &changes_name(state.policy.changes),
                &state.policy.bypass_by_owner,
                &state.drift.as_ref().map(|drift| &drift.0),
            ],
        )
        .await?;
    Ok(())
}

/// The accepted state of `project`'s `branch`, if there is one.
pub async fn find(
    tx: &PgTx,
    project: &ProjectId,
    branch: AcceptedBranch,
) -> Result<Option<AcceptedState>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(FIND, &[&project.0, &branch_name(branch)])
        .await?;
    row.map(|row| accepted_state(&row)).transpose()
}

/// The stored name of `branch`.
fn branch_name(branch: AcceptedBranch) -> &'static str {
    match branch {
        AcceptedBranch::Default => "default",
        AcceptedBranch::Settings => "settings",
    }
}

/// The stored name of `changes`.
fn changes_name(changes: OwnershipChanges) -> &'static str {
    match changes {
        OwnershipChanges::Github => "github",
        OwnershipChanges::Reviewed => "reviewed",
    }
}

/// The accepted state of `row`, in the columns' order.
fn accepted_state(row: &Row) -> Result<AcceptedState, AuthStoreError> {
    let corrupt = |column| AuthStoreError::Corrupt { column };
    let branch = match row.get::<_, &str>(1) {
        "default" => AcceptedBranch::Default,
        "settings" => AcceptedBranch::Settings,
        _ => return Err(corrupt("accepted_states.branch")),
    };
    let operator: Option<String> = row.get(4);
    let by: Option<String> = row.get(5);
    let origin = match (row.get::<_, &str>(3), operator, by) {
        ("onboarding", Some(operator), None) => AcceptanceOrigin::Onboarding { operator },
        ("accept_owners", None, Some(by)) => AcceptanceOrigin::AcceptOwners { by: IdentityId(by) },
        _ => return Err(corrupt("accepted_states.origin_kind")),
    };
    let changes = match row.get::<_, &str>(6) {
        "github" => OwnershipChanges::Github,
        "reviewed" => OwnershipChanges::Reviewed,
        _ => return Err(corrupt("accepted_states.policy_changes")),
    };
    Ok(AcceptedState {
        project: ProjectId(row.get(0)),
        branch,
        commit: RevId(row.get(2)),
        origin,
        policy: AcceptancePolicy {
            changes,
            bypass_by_owner: row.get(7),
        },
        drift: row.get::<_, Option<String>>(8).map(RevId),
    })
}
