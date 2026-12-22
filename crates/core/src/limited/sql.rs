//! The transaction control a [`LimitedClient`](super::LimitedClient) and its transactions send:
//! the READ COMMITTED `BEGIN`, `COMMIT`, `ROLLBACK` and the local lock wait. The job queue's
//! `sql.rs` re-exports the first three, so its list of every text it sends still holds them.

/// Opens a READ COMMITTED transaction: a locking one, or a [`LimitedTx`](super::LimitedTx).
pub(crate) const BEGIN: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// Ends a transaction.
pub(crate) const COMMIT: &str = "COMMIT";

/// Abandons a transaction, or ends a snapshot.
pub(crate) const ROLLBACK: &str = "ROLLBACK";

/// The transaction's local lock wait, in milliseconds, as `$1`: the same as
/// `SET LOCAL lock_timeout`, with the value bound.
pub(crate) const LOCK_TIMEOUT: &str = "SELECT set_config('lock_timeout', $1, true)";
