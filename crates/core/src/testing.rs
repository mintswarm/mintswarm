//! Support for tests of core and of the crates that build on it: an in-memory tracker, the
//! watch store specification every [`WatchLog`](crate::watch::WatchLog) passes, the store
//! specification every [`Store`](crate::store::Store) passes, the blob store specification every
//! [`BlobStore`](crate::blob::BlobStore) passes, the work-item DAG specification every
//! [`ItemDag`](crate::item_dag::ItemDag) passes, valid project records, handle registries of one tracker, registered runners, a
//! scripted [`PinHost`](crate::pins::PinHost) and
//! [`ProjectProbeHost`](crate::probe::ProjectProbeHost) in [`host`], a scripted
//! [`PermissionSource`](crate::trust_permissions::PermissionSource) in [`permissions`], a
//! scripted [`OwnershipReads`](crate::accepted_states::OwnershipReads) in [`ownership`], a
//! scripted [`MergeReads`](mintswarm_domain::hosting::MergeReads) in [`merge_reads`], and,
//! behind the `pg-tests`
//! feature, pinned permission policies and short-lived Postgres instances, and, behind the
//! `test-fixtures` feature, a fake OpenID Connect issuer in `oidc_issuer`.

pub mod blob;
pub mod handles;
pub mod host;
pub mod item_dag;
pub mod merge_reads;
#[cfg(feature = "test-fixtures")]
pub mod oidc_issuer;
pub mod ownership;
pub mod permissions;
#[cfg(feature = "pg-tests")]
pub mod pg;
#[cfg(feature = "pg-tests")]
pub mod policy;
pub mod project;
pub mod registry;
pub mod store;
pub mod tracker;
pub mod watch_log;
