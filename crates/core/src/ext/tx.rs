//! [`PgTx`], a READ COMMITTED transaction of the plane's database that callers outside this crate
//! begin, commit and roll back, and that the SecretStore and core's other stores on it, such as
//! the link store, run their statements in. A secret version therefore commits or rolls back
//! together with the rows written beside it, and a read inside the transaction sees its own
//! writes.
//!
//! Its contract is that of core's limited transactions:
//!
//! - **Answer limit.** Every statement, the commit and the rollback wait for their answer no
//!   longer than the job queue's answer limit, and a row lock no longer than its lock wait. A
//!   statement whose answer is missing is [`PgTxError::Unanswered`], and the connection is
//!   closed.
//! - **Dropped while open.** A transaction dropped before its commit or rollback succeeded takes
//!   its connection out of the pool and closes it, so the server rolls back.
//! - **Commit.** A commit with no answer may have happened ([`PgTxError::may_have_committed`]).

use std::fmt;

use deadpool_postgres::{Pool, PoolError};

use crate::limited::{LimitedTx, SessionFailure, StatementError, Unanswered};
use crate::queue::LockBounds;

/// Why beginning, a statement of, or ending a [`PgTx`] failed.
#[derive(Debug, thiserror::Error)]
pub enum PgTxError {
    /// No connection could be taken from the pool.
    #[error("no connection to the plane's database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed; a lock wait that ran out
    /// too (SQLSTATE `55P03`).
    #[error("the plane's database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit may have
    /// happened all the same ([`PgTxError::may_have_committed`]).
    #[error("the plane's database did not answer")]
    Unanswered(#[source] Unanswered),
}

impl PgTxError {
    /// Whether what was sent may have been committed all the same: a commit that got no answer.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Unanswered(error) => error.may_have_committed(),
            Self::Pool(_) | Self::Query(_) => false,
        }
    }
}

impl From<StatementError> for PgTxError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl SessionFailure for PgTxError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Query(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
        }
    }
}

/// A READ COMMITTED transaction on a pooled connection of the plane's database, under the job
/// queue's lock wait and answer limit.
pub struct PgTx {
    tx: LimitedTx,
}

impl fmt::Debug for PgTx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PgTx")
    }
}

impl PgTx {
    /// Begins a transaction on a connection of `pool`. A failure closes the connection.
    pub async fn begin(pool: &Pool) -> Result<Self, PgTxError> {
        let object = pool.get().await.map_err(PgTxError::Pool)?;
        let tx = LimitedTx::begin(object, &LockBounds::default().tx_limits(false)).await?;
        Ok(Self { tx })
    }

    /// Commits. A commit that fails or gets no answer closes the connection; with no answer it
    /// may have happened.
    pub async fn commit(self) -> Result<(), PgTxError> {
        Ok(self.tx.commit().await?)
    }

    /// Rolls back and returns the connection to the pool. A failed rollback closes the
    /// connection, so the server rolls back.
    pub async fn rollback(self) -> Result<(), PgTxError> {
        Ok(self.tx.rollback().await?)
    }

    /// The limited transaction, which core's stores run their statements through.
    pub(crate) fn limited(&self) -> &LimitedTx {
        &self.tx
    }
}
