//! The extension traits: the parts of the control plane that differ between self-hosted and
//! SaaS installations, each reached through a trait, with the self-hosted implementation beside
//! it.
//!
//! - [`Tenancy`]: which tenant a project belongs to; [`SingleTenant`] gives one tenant for every
//!   project.
//! - [`AuthProvider`]: a login provider, which begins and completes a login.
//! - [`SecretStore`]: versioned secret entries, written and read in the caller's [`PgTx`];
//!   [`PgSecretStore`] keeps them encrypted in Postgres.
//! - `UsageSink`, where usage is reported, is planned.

mod auth;
pub mod secret_store;
mod tenancy;
mod tx;

pub use auth::{AuthError, AuthProvider, VerifiedSubject};
pub use secret_store::{
    OpenError, PgSecretStore, SecretEntry, SecretStore, SecretStoreError, SecretVersion,
};
pub use tenancy::{SingleTenant, Tenancy, TenantId};
pub use tx::{PgTx, PgTxError};
