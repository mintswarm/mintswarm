//! The plane's job queue in Postgres: [`PgJobQueue`], the [`JobQueue`] store of the live-only
//! job DAG in `mintswarm.work_items`, `mintswarm.jobs` and `mintswarm.job_blocks`, with the
//! attempt log in `mintswarm.job_attempts` beside it (design §5 and §6 of #753).
//!
//! - **One lock.** Every primitive that writes work items, jobs or edges runs as one READ
//!   COMMITTED transaction. After its prologue (`BEGIN` and the local lock wait and idle limit),
//!   its first statement that reads or writes takes `pg_advisory_xact_lock` on
//!   [`JOB_QUEUE_LOCK_KEY`], and commit or rollback releases it. `log_attempt` takes it too.
//!   `renew` is the one exception: a single statement without the lock, fenced by attempt,
//!   epoch and an unexpired lease, which a grant under the lock makes match nothing.
//! - **One clock.** The Postgres clock is the only clock for leases, retry backoff and the open
//!   list. Every stamp of `lease_granted_at`, `lease_expires_at`, `not_before`, `open_since`,
//!   `assigned_at` and `last_seen`, and every comparison with them, is computed in SQL; the store
//!   binds only durations. A locking transaction reads `statement_timestamp()` once, in the
//!   statement right after the lock, keeps it as the transaction-local setting `mintswarm.clock`,
//!   in microseconds since the Unix epoch so that it reads back exactly whatever the session's
//!   `TimeZone` and `DateStyle`, and stamps and compares with that one instant, so a wait for the
//!   lock neither shortens a lease nor back-dates a stamp, as `now()`, the transaction's start,
//!   would. The lock-free `renew` and expiry probe read `statement_timestamp()`.
//!   [`PgJobQueue::plane_time`] reads `now()` in a statement on its own, the same clock, the source
//!   of `HeartbeatAck.plane_time`. Attempt ids are minted by Postgres in the grant.
//! - **One notification.** Every locking transaction sends `NOTIFY msw_jobs` before it commits,
//!   so listeners wake once the change is visible. An assigner pass that decides nothing rolls
//!   back instead, so it wakes no one.
//! - **Presence without the lock.** The runner presence writes and reads (`presence.rs`) are
//!   single statements on registered runners' rows that take no lock, since presence is not
//!   queue state. They stamp
//!   `last_seen` with `statement_timestamp()`, and notify `msw_jobs` only when an input of `fits`
//!   changed or the runner was not live before.
//!
//! [`JobQueue`]: mintswarm_proto::job::queue::JobQueue

mod locked;
mod postgres;
mod presence;
mod rows;
mod sql;

use std::time::Duration;

pub(crate) use locked::{LockBounds, LockedTx, Snapshot, TxError, TxFailure};
pub use postgres::{PgJobQueue, PgJobQueueError};
pub use presence::{PresenceWritten, StoredPresence};
pub(crate) use rows::{capabilities_json, holder_text};

/// The transaction-level advisory lock of the job queue: `b"mswmjobq"`, distinct from the
/// leader, migration and watch-log locks.
pub const JOB_QUEUE_LOCK_KEY: i64 = 0x6d73_776d_6a6f_6271;

/// How long a locking transaction waits for [`JOB_QUEUE_LOCK_KEY`] before it fails with
/// [`PgJobQueueError::Lock`].
pub const LOCK_WAIT_DEFAULT: Duration = Duration::from_secs(10);

/// How long a transaction may sit idle between statements before the server ends its session.
pub const LOCK_IDLE_DEFAULT: Duration = Duration::from_secs(5);

/// The longest delay the store writes: a longer retry backoff or start delay is written as this,
/// about 31,700 years, within the range of a Postgres timestamp.
pub const DELAY_MAX: Duration = Duration::from_secs(1_000_000_000_000);
