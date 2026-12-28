//! The `availability.link_changed` event: an identity's GitHub link changed, so what it may see
//! or do may have changed (design #634 §8.4, W6). [`event`] builds it, carrying the identity's id
//! and nothing else, and `append` adds it to the watch log in the transaction of the link write
//! that changed the link, so the change and its event commit or roll back together.
//!
//! The watch service shows the event only to its identity's sessions (see
//! [`Filter`](super::Filter)). It has no subject and no delivery key, and its actor is the
//! plane.

use std::time::SystemTime;

use mintswarm_domain::ids::IdentityId;
use mintswarm_proto::watch::v1;

use super::postgres::append_locked;
use crate::auth_store::AuthStoreError;
use crate::ext::PgTx;

/// The kind of a link change's event.
pub const LINK_CHANGED_KIND: &str = "availability.link_changed";

/// The `availability.link_changed` event of `identity`: the plane as its actor, no subject, the
/// summary `availability.link_changed`, and the body `LinkChanged` naming the identity.
pub fn event(identity: &IdentityId) -> v1::WatchEvent {
    v1::WatchEvent {
        kind: LINK_CHANGED_KIND.to_owned(),
        actor: Some(v1::Actor {
            r#type: v1::ActorType::Plane.into(),
            class: v1::ActorClass::Plane.into(),
            ..v1::Actor::default()
        }),
        summary: LINK_CHANGED_KIND.to_owned(),
        body: Some(v1::watch_event::Body::LinkChanged(v1::LinkChanged {
            identity_id: identity.0.clone(),
        })),
        ..v1::WatchEvent::default()
    }
}

/// Appends `identity`'s event, at `at`, in `tx`, the transaction of the link write. The watch
/// log's lock is taken last, after the link's row lock, and held to `tx`'s commit or rollback.
pub(crate) async fn append(
    tx: &PgTx,
    identity: &IdentityId,
    at: SystemTime,
) -> Result<(), AuthStoreError> {
    append_locked(
        tx.limited().client(),
        event(identity),
        Vec::new(),
        None,
        at,
    )
    .await
    .map_err(AuthStoreError::WatchLog)?;
    Ok(())
}
