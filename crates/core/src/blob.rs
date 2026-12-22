//! The plane's blobs: bytes kept by the lowercase hex sha256 of their content.
//!
//! A put names the digest it claims for its bytes. The store checks the put first and refuses a
//! claim that is not 64 lowercase hex characters ([`Refusal::Malformed`]), bytes longer than the
//! store's size limit ([`Refusal::TooLarge`]), and bytes that do not hash to the claim
//! ([`Refusal::Mismatch`]), so nothing is ever stored under a digest it does not match. Each store
//! takes its limit when it is made, [`DEFAULT_MAX_BLOB_BYTES`] unless set otherwise. A put of bytes
//! already stored succeeds and leaves the stored row as it was, so puts are idempotent across
//! callers and plane instances. Blobs are never changed once stored.
//!
//! [`MemoryBlobs`] keeps them in memory, for tests; [`PgBlobs`] keeps them in the `blobs` table.
//! Its put and its read carry up to the size limit, so each waits for its answer as long as the
//! longer limit; its presence check waits the statement limit. A put whose answer is missing
//! may have stored the bytes ([`PgBlobError::may_have_committed`]); putting them again is safe.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_rules::binding::digest;

use crate::limited::{AnswerLimit, LimitedClient, StatementError, Unanswered};
use crate::queue::LockBounds;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// The size limit of a store made with `new`: 64 MiB.
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// Why a put was refused before anything was stored.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The claim is not 64 lowercase hex characters.
    #[error("the claimed digest {claimed:?} is not 64 lowercase hex characters")]
    Malformed {
        /// The digest the put claimed.
        claimed: String,
    },
    /// The bytes do not hash to the claim.
    #[error("the bytes hash to {actual}, not to the claimed digest {claimed}")]
    Mismatch {
        /// The digest the put claimed.
        claimed: String,
        /// The sha256 of the bytes put.
        actual: String,
    },
    /// The bytes are longer than the store's size limit.
    #[error("the blob is {size} bytes, over the limit of {limit} bytes")]
    TooLarge {
        /// The length of the bytes put.
        size: u64,
        /// The store's size limit in bytes.
        limit: u64,
    },
}

/// Why a [`BlobStore::put`] failed.
#[derive(Debug, thiserror::Error)]
pub enum PutError<E: std::error::Error + 'static> {
    /// The put was refused; nothing was stored.
    #[error("the blob was refused")]
    Refused(#[source] Refusal),
    /// The store failed.
    #[error("the blob store failed")]
    Store(#[source] E),
}

/// Whether `sha256` has the form of a digest: 64 lowercase hex characters.
pub(crate) fn well_formed(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Checks that `bytes` may be stored under `sha256` by a store whose size limit is `limit`: the
/// claim is well formed, the bytes are no longer than `limit`, and they hash to the claim. Bytes
/// over the limit are refused before they are hashed.
pub fn check(sha256: &str, bytes: &[u8], limit: u64) -> Result<(), Refusal> {
    if !well_formed(sha256) {
        return Err(Refusal::Malformed {
            claimed: sha256.to_owned(),
        });
    }
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if size > limit {
        return Err(Refusal::TooLarge { size, limit });
    }
    let actual = digest(bytes);
    if actual != sha256 {
        return Err(Refusal::Mismatch {
            claimed: sha256.to_owned(),
            actual,
        });
    }
    Ok(())
}

/// Where the plane keeps its blobs.
pub trait BlobStore: Send + Sync {
    /// Why a call failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Stores `bytes` under `sha256` once [`check`] accepts them under the store's size limit; a
    /// put of bytes already stored succeeds and changes nothing.
    fn put(
        &self,
        sha256: &str,
        bytes: &[u8],
    ) -> impl Future<Output = Result<(), PutError<Self::Error>>> + Send;

    /// The bytes stored under `sha256`, `None` when there are none or the digest is malformed.
    fn get(
        &self,
        sha256: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send;

    /// Whether bytes are stored under `sha256`; `false` for a malformed digest.
    fn contains(&self, sha256: &str) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// Blobs in memory, for tests.
#[derive(Debug)]
pub struct MemoryBlobs {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    limit: u64,
}

impl Default for MemoryBlobs {
    fn default() -> Self {
        Self::with_limit(DEFAULT_MAX_BLOB_BYTES)
    }
}

impl MemoryBlobs {
    /// An empty store whose size limit is [`DEFAULT_MAX_BLOB_BYTES`].
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store that refuses bytes longer than `limit`.
    pub fn with_limit(limit: u64) -> Self {
        Self {
            blobs: Mutex::default(),
            limit,
        }
    }

    /// The store's size limit in bytes.
    pub fn max_bytes(&self) -> u64 {
        self.limit
    }

    fn blobs(&self) -> MutexGuard<'_, HashMap<String, Vec<u8>>> {
        // The map holds plain values, so a panic elsewhere leaves nothing half-written.
        self.blobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BlobStore for MemoryBlobs {
    type Error = Infallible;

    async fn put(&self, sha256: &str, bytes: &[u8]) -> Result<(), PutError<Self::Error>> {
        check(sha256, bytes, self.limit).map_err(PutError::Refused)?;
        self.blobs()
            .entry(sha256.to_owned())
            .or_insert_with(|| bytes.to_vec());
        Ok(())
    }

    async fn get(&self, sha256: &str) -> Result<Option<Vec<u8>>, Self::Error> {
        Ok(self.blobs().get(sha256).cloned())
    }

    async fn contains(&self, sha256: &str) -> Result<bool, Self::Error> {
        Ok(self.blobs().contains_key(sha256))
    }
}

/// The `blobs` table's write: a digest already stored keeps its row.
const PUT: &str = "INSERT INTO mintswarm.blobs (sha256, content) VALUES ($1, $2) \
     ON CONFLICT (sha256) DO NOTHING";

/// The `blobs` table's read by digest.
const GET: &str = "SELECT content FROM mintswarm.blobs WHERE sha256 = $1";

/// The `blobs` table's presence check by digest.
const CONTAINS: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.blobs WHERE sha256 = $1)";

/// Why a [`PgBlobs`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgBlobError {
    /// No connection could be taken from the pool.
    #[error("no connection to the blobs' database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the blobs' database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A put may have stored
    /// the bytes all the same.
    #[error(transparent)]
    Unanswered(Unanswered),
}

impl PgBlobError {
    /// Whether a put that failed this way may have stored its bytes all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for PgBlobError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// Blobs in the `blobs` table, which the embedded migration tree creates.
#[derive(Clone, Debug)]
pub struct PgBlobs {
    pool: Pool,
    limit: u64,
    bounds: LockBounds,
}

impl PgBlobs {
    /// The store over `pool`'s database, whose size limit is [`DEFAULT_MAX_BLOB_BYTES`].
    pub fn new(pool: Pool) -> Self {
        Self::with_limit(pool, DEFAULT_MAX_BLOB_BYTES)
    }

    /// The store over `pool`'s database that refuses bytes longer than `limit`.
    pub fn with_limit(pool: Pool, limit: u64) -> Self {
        Self {
            pool,
            limit,
            bounds: LockBounds::default(),
        }
    }

    /// The store waiting for each answer as `bounds` say: the longer limit for a put and a read,
    /// the statement limit for a presence check.
    #[must_use]
    pub(crate) fn with_bounds(self, bounds: LockBounds) -> Self {
        Self { bounds, ..self }
    }

    /// A pooled connection that waits for each answer no longer than `limit`.
    async fn client(&self, limit: AnswerLimit) -> Result<LimitedClient, PgBlobError> {
        let object = self.pool.get().await.map_err(PgBlobError::Pool)?;
        Ok(LimitedClient::new(object, limit))
    }

    /// The store's size limit in bytes.
    pub fn max_bytes(&self) -> u64 {
        self.limit
    }
}

impl BlobStore for PgBlobs {
    type Error = PgBlobError;

    async fn put(&self, sha256: &str, bytes: &[u8]) -> Result<(), PutError<Self::Error>> {
        check(sha256, bytes, self.limit).map_err(PutError::Refused)?;
        let client = self
            .client(self.bounds.long_limit())
            .await
            .map_err(PutError::Store)?;
        client
            .autocommit(async {
                let statement = client.prepare_cached(PUT).await?;
                client.execute(&statement, &[&sha256, &bytes]).await
            })
            .await
            .map_err(|error| PutError::Store(error.into()))?;
        Ok(())
    }

    async fn get(&self, sha256: &str) -> Result<Option<Vec<u8>>, Self::Error> {
        if !well_formed(sha256) {
            return Ok(None);
        }
        let client = self.client(self.bounds.long_limit()).await?;
        let statement = client.prepare_cached(GET).await?;
        let row = client.query_opt(&statement, &[&sha256]).await?;
        Ok(row.map(|row| row.get(0)))
    }

    async fn contains(&self, sha256: &str) -> Result<bool, Self::Error> {
        if !well_formed(sha256) {
            return Ok(false);
        }
        let client = self.client(self.bounds.statement_limit()).await?;
        let statement = client.prepare_cached(CONTAINS).await?;
        let row = client.query_one(&statement, &[&sha256]).await?;
        Ok(row.get(0))
    }
}

#[cfg(test)]
mod tests {
    use deadpool_postgres::{Manager, Runtime};
    use tokio_postgres::NoTls;

    use super::*;

    const BYTES: &[u8] = b"an approved plan";

    /// The length of `BYTES`, as a limit.
    const BYTES_LEN: u64 = 16;

    #[test]
    fn check_accepts_bytes_under_their_digest() {
        assert_eq!(check(&digest(BYTES), BYTES, DEFAULT_MAX_BLOB_BYTES), Ok(()));
    }

    #[test]
    fn check_refuses_a_malformed_claim() {
        let upper = digest(BYTES).to_ascii_uppercase();
        assert!(matches!(
            check(&upper, BYTES, DEFAULT_MAX_BLOB_BYTES),
            Err(Refusal::Malformed { .. })
        ));
        let short = &digest(BYTES)[..63];
        assert!(matches!(
            check(short, BYTES, DEFAULT_MAX_BLOB_BYTES),
            Err(Refusal::Malformed { .. })
        ));
        let long = format!("{}0", digest(BYTES));
        assert!(matches!(
            check(&long, BYTES, DEFAULT_MAX_BLOB_BYTES),
            Err(Refusal::Malformed { .. })
        ));
    }

    #[test]
    fn check_refuses_bytes_that_do_not_hash_to_the_claim() {
        let claimed = digest(b"other bytes");
        assert_eq!(
            check(&claimed, BYTES, DEFAULT_MAX_BLOB_BYTES),
            Err(Refusal::Mismatch {
                claimed: claimed.clone(),
                actual: digest(BYTES),
            })
        );
    }

    #[test]
    fn check_refuses_bytes_over_the_limit() {
        assert_eq!(BYTES.len(), 16);
        let sha256 = digest(BYTES);
        assert_eq!(
            check(&sha256, BYTES, BYTES_LEN - 1),
            Err(Refusal::TooLarge {
                size: BYTES_LEN,
                limit: BYTES_LEN - 1,
            })
        );
        assert_eq!(check(&sha256, BYTES, BYTES_LEN), Ok(()));

        // Bytes over the limit are refused for their size, whatever digest they claim.
        let claimed = digest(b"other bytes");
        assert_eq!(
            check(&claimed, BYTES, BYTES_LEN - 1),
            Err(Refusal::TooLarge {
                size: BYTES_LEN,
                limit: BYTES_LEN - 1,
            })
        );

        // A malformed claim is refused as malformed first.
        let upper = sha256.to_ascii_uppercase();
        assert!(matches!(
            check(&upper, BYTES, BYTES_LEN - 1),
            Err(Refusal::Malformed { .. })
        ));
    }

    #[test]
    fn the_default_limit_is_64_mib() {
        assert_eq!(DEFAULT_MAX_BLOB_BYTES, 64 * 1024 * 1024);
        assert_eq!(MemoryBlobs::new().max_bytes(), DEFAULT_MAX_BLOB_BYTES);
        assert_eq!(MemoryBlobs::default().max_bytes(), DEFAULT_MAX_BLOB_BYTES);
        // Building a pool does not connect.
        let pool = Pool::builder(Manager::new(tokio_postgres::Config::new(), NoTls))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        assert_eq!(PgBlobs::new(pool).max_bytes(), DEFAULT_MAX_BLOB_BYTES);
    }

    #[test]
    fn with_limit_sets_the_limit() {
        assert_eq!(MemoryBlobs::with_limit(16).max_bytes(), 16);
        let pool = Pool::builder(Manager::new(tokio_postgres::Config::new(), NoTls))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        assert_eq!(PgBlobs::with_limit(pool, 16).max_bytes(), 16);
    }

    #[test]
    fn a_put_with_no_answer_may_have_happened() {
        let error = PgBlobError::Unanswered(Unanswered::Commit(None));
        assert!(error.may_have_committed());
        assert!(error.to_string().contains("may have happened"), "{error}");
        let error = PgBlobError::Unanswered(Unanswered::Statement(std::time::Duration::ZERO));
        assert!(!error.may_have_committed());
    }

    #[tokio::test]
    async fn memory_blobs_keep_one_entry_for_a_second_put() {
        let store = MemoryBlobs::new();
        let sha256 = digest(BYTES);
        store.put(&sha256, BYTES).await.unwrap();
        store.put(&sha256, BYTES).await.unwrap();
        assert_eq!(store.blobs().len(), 1);
        assert_eq!(store.get(&sha256).await.unwrap().as_deref(), Some(BYTES));
    }
}
