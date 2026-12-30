//! The admin window's rules for actions (design #634 §10.2 and §14): which actions are the
//! endpoint table's admin rows, an action's purpose, availability's confirm hook, and the window
//! step an admin action performs under the session's row lock.
//!
//! The window test itself is the domain's
//! [`AdminWindowState::holds`](mintswarm_domain::auth::AdminWindowState::holds). An action's
//! purpose is its auth.v1 `ActionKind` value name, and its scope is [`AdminScope::GitHub`] for
//! the five endpoint admin rows, which only a window a GitHub fresh sign-in opened holds, and
//! [`AdminScope::Plane`] for every other action. The hook and the window step both go through
//! the same test, so they never disagree on the same window at the same time.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::auth::{AdminPurpose, AdminScope};
use mintswarm_domain::ids::SessionId;
use mintswarm_proto::auth::v1::ActionKind;

use crate::auth_store::{AuthStoreError, sessions};
use crate::availability::ConfirmHook;
use crate::ext::PgTx;

/// The endpoint table's admin rows: the admin-level GitHub actions, which only a window a
/// GitHub fresh sign-in opened holds.
pub const ENDPOINT_ADMIN_ROWS: [ActionKind; 5] = [
    ActionKind::BranchProtection,
    ActionKind::Rulesets,
    ActionKind::RepositorySettings,
    ActionKind::IssueTypes,
    ActionKind::IssueFields,
];

/// The scope `action` is tested under: [`AdminScope::GitHub`] for the endpoint admin rows,
/// [`AdminScope::Plane`] otherwise.
#[must_use]
pub fn scope(action: ActionKind) -> AdminScope {
    if ENDPOINT_ADMIN_ROWS.contains(&action) {
        AdminScope::GitHub
    } else {
        AdminScope::Plane
    }
}

/// The purpose of `action`: its auth.v1 `ActionKind` value name.
#[must_use]
pub fn purpose(action: ActionKind) -> AdminPurpose {
    AdminPurpose(action.as_str_name().to_owned())
}

/// The confirm hook the plane serves: `confirm` for an endpoint admin row whose window test is
/// false for the facts' admin window, length and time of the read, and never for any other
/// action.
///
/// Plane administration actions have no endpoint row, so `decide` never reaches the hook for
/// them; their `confirm` comes from their own check, which uses the same window test.
#[must_use]
pub fn confirm_hook() -> ConfirmHook {
    Arc::new(|facts, action| {
        ENDPOINT_ADMIN_ROWS.contains(&action)
            && !facts.admin_window.holds(
                facts.now,
                facts.admin_window_length,
                &purpose(action),
                AdminScope::GitHub,
            )
    })
}

/// What an admin action's window step answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowStep {
    /// The window held the action and was reset to the given time; the caller's write goes on
    /// in the same transaction, under the session's row lock.
    Reset,
    /// The window does not hold the action, or the session is gone: the caller answers
    /// `confirm`, and nothing was written.
    Confirm,
}

/// The window step of an admin action (§14), in the caller's transaction.
///
/// It locks `session`'s row (see [`sessions::lock`]) and re-runs the window test for `purpose`
/// under `scope`, `length` and `now`, so a window that closed since the action's availability
/// was read is caught. A missing session, or a window the test does not hold, answers
/// [`WindowStep::Confirm`] and writes nothing. Otherwise it sets `admin_window_at` to `now` and
/// answers [`WindowStep::Reset`]; the lock is held until the transaction ends.
///
/// It re-checks only the window: the caller's session check is what refuses a revoked or
/// expired session.
///
/// # Errors
///
/// An [`AuthStoreError`] of the lock or the write, [`AuthStoreError::LockTimeout`] when the
/// row lock is not granted in time.
pub async fn perform(
    tx: &PgTx,
    session: &SessionId,
    purpose: &AdminPurpose,
    scope: AdminScope,
    length: Duration,
    now: SystemTime,
) -> Result<WindowStep, AuthStoreError> {
    let Some(locked) = sessions::lock(tx, session).await? else {
        return Ok(WindowStep::Confirm);
    };
    if !locked.admin_window_open(now, length, purpose, scope) {
        return Ok(WindowStep::Confirm);
    }
    sessions::set_admin_window_at(tx, session, now).await?;
    Ok(WindowStep::Reset)
}
