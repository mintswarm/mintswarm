//! [`SecretStore`], the control plane's store of versioned secret entries, such as a GitHub
//! link's refresh token. An entry is named by its [`SecretRef`]; each write adds a version, a
//! read gives the newest, and a delete removes the entry with every version it has. All three
//! run in the caller's [`PgTx`], so a version commits or rolls back together with the rows
//! written beside it, and a read inside that transaction sees its own write. A caller that only
//! reads begins a [`PgTx`] and rolls it back.
//!
//! [`PgSecretStore`] keeps the entries in the `secret_versions` table, encrypted under the key of
//! the server config's `secret_store` settings.

use std::future::Future;

use mintswarm_domain::auth::SecretRef;
use mintswarm_github::SecretBytes;
use uuid::Uuid;

use super::PgTx;

mod postgres;

pub use postgres::{KEY_LEN, OpenError, PgSecretStore, SecretStoreError};

/// A version of a secret entry: a UUIDv7, so versions sort by the time they were written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SecretVersion(pub Uuid);

/// The newest version of a secret entry, and its value. Its `Debug` output never shows the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretEntry {
    /// The version.
    pub version: SecretVersion,
    /// The value.
    pub value: SecretBytes,
}

/// Where the plane keeps its versioned secret entries.
pub trait SecretStore: Send + Sync {
    /// Why a call failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Adds a version of entry `name` holding `value` in `tx`, giving the version.
    fn write(
        &self,
        tx: &PgTx,
        name: &SecretRef,
        value: &[u8],
    ) -> impl Future<Output = Result<SecretVersion, Self::Error>> + Send;

    /// The newest version of entry `name` as `tx` sees it, `None` when it has none.
    fn read(
        &self,
        tx: &PgTx,
        name: &SecretRef,
    ) -> impl Future<Output = Result<Option<SecretEntry>, Self::Error>> + Send;

    /// Deletes entry `name` with every version it has in `tx`, giving whether a version was
    /// deleted.
    fn delete(
        &self,
        tx: &PgTx,
        name: &SecretRef,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}
