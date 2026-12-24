//! Identities, in `identities`, and their login bindings, in `login_bindings`
//! ([`bindings`]).

use mintswarm_domain::auth::Identity;
use mintswarm_domain::ids::IdentityId;

use super::AuthStoreError;
use crate::ext::PgTx;

/// Adds identity `$1`.
const INSERT: &str = "INSERT INTO mintswarm.identities (id, display_name, created_at, disabled) \
     VALUES ($1::text, $2::text, $3::timestamptz, $4::boolean)";

/// Identity `$1`.
const FIND: &str = "SELECT id, display_name, created_at, disabled \
     FROM mintswarm.identities WHERE id = $1::text";

/// Adds `identity`.
pub async fn insert(tx: &PgTx, identity: &Identity) -> Result<(), AuthStoreError> {
    tx.limited()
        .execute(
            INSERT,
            &[
                &identity.id.0,
                &identity.display_name,
                &identity.created_at,
                &identity.disabled,
            ],
        )
        .await?;
    Ok(())
}

/// The identity `id`, if there is one.
pub async fn find(tx: &PgTx, id: &IdentityId) -> Result<Option<Identity>, AuthStoreError> {
    let row = tx.limited().query_opt(FIND, &[&id.0]).await?;
    Ok(row.map(|row| Identity {
        id: IdentityId(row.get(0)),
        display_name: row.get(1),
        created_at: row.get(2),
        disabled: row.get(3),
    }))
}

/// Login bindings, one per provider and subject.
pub mod bindings {
    use mintswarm_domain::auth::LoginBinding;
    use mintswarm_domain::ids::{IdentityId, ProviderId};

    use crate::auth_store::AuthStoreError;
    use crate::ext::PgTx;

    /// Adds the binding of provider `$1` and subject `$2` to identity `$3`.
    const INSERT: &str = "INSERT INTO mintswarm.login_bindings (provider, subject, identity) \
         VALUES ($1::text, $2::text, $3::text)";

    /// The binding of provider `$1` and subject `$2`.
    const FIND: &str = "SELECT identity FROM mintswarm.login_bindings \
         WHERE provider = $1::text AND subject = $2::text";

    /// Adds `binding`. A binding of the same provider and subject is
    /// [`AuthStoreError::Conflict`] with [`Uniqueness::Binding`](crate::auth_store::Uniqueness::Binding).
    pub async fn insert(tx: &PgTx, binding: &LoginBinding) -> Result<(), AuthStoreError> {
        tx.limited()
            .execute(
                INSERT,
                &[&binding.provider.0, &binding.subject, &binding.identity.0],
            )
            .await?;
        Ok(())
    }

    /// The binding of `provider` and `subject`, if there is one.
    pub async fn find(
        tx: &PgTx,
        provider: &ProviderId,
        subject: &str,
    ) -> Result<Option<LoginBinding>, AuthStoreError> {
        let row = tx
            .limited()
            .query_opt(FIND, &[&provider.0, &subject])
            .await?;
        Ok(row.map(|row| LoginBinding {
            provider: provider.clone(),
            subject: subject.to_owned(),
            identity: IdentityId(row.get(0)),
        }))
    }
}
