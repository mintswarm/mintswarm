//! The `availability.role_changed` event: the roles on a repository may have changed, so the
//! availability clients hold for it may be stale (design #634 §9, W6). [`event`] builds it,
//! naming the repository in `subject.repository` and nothing else, and `append` adds it to the
//! watch log in the transaction that dropped the repository's RepoRole entries, so the drop and
//! its event commit or roll back together.
//!
//! It has no delivery key, and its actor is the plane.

use std::time::SystemTime;

use mintswarm_proto::watch::v1;

use super::github::identifier;
use super::postgres::append_locked;
use crate::auth_store::AuthStoreError;
use crate::ext::PgTx;

/// The kind of a repository's role change event.
pub const ROLE_CHANGED_KIND: &str = "availability.role_changed";

/// The `availability.role_changed` event of `repository`, `owner/name`: the plane as its actor,
/// the subject naming the repository and no item, the summary
/// `availability.role_changed <owner/name>`, and the empty `RoleChanged` body.
pub fn event(repository: &str) -> v1::WatchEvent {
    v1::WatchEvent {
        kind: ROLE_CHANGED_KIND.to_owned(),
        subject: Some(v1::Subject {
            repository: repository.to_owned(),
            item_kind: v1::ItemKind::None.into(),
            ..v1::Subject::default()
        }),
        actor: Some(v1::Actor {
            r#type: v1::ActorType::Plane.into(),
            class: v1::ActorClass::Plane.into(),
            ..v1::Actor::default()
        }),
        summary: format!("{ROLE_CHANGED_KIND} {}", identifier(repository)),
        body: Some(v1::watch_event::Body::RoleChanged(v1::RoleChanged {})),
        ..v1::WatchEvent::default()
    }
}

/// Appends `repository`'s event, at `at`, in `tx`, the transaction of the drop. The watch log's
/// lock is taken last and held to `tx`'s commit or rollback.
pub(crate) async fn append(
    tx: &PgTx,
    repository: &str,
    at: SystemTime,
) -> Result<(), AuthStoreError> {
    append_locked(
        tx.limited().client(),
        event(repository),
        Vec::new(),
        None,
        at,
    )
    .await
    .map_err(AuthStoreError::WatchLog)?;
    Ok(())
}
