//! The plane's blobs: bytes kept by the lowercase hex sha256 of their content.
//!
//! A put names the digest it claims for its bytes. The store hashes the bytes first and refuses
//! a claim that is not 64 lowercase hex characters ([`Refusal::Malformed`]) or that the bytes do
//! not hash to ([`Refusal::Mismatch`]), so nothing is ever stored under a digest it does not
//! match. A put of bytes already stored succeeds and leaves the stored row as it was, so puts are
//! idempotent across callers and plane instances. Blobs are never changed once stored.
//!
//! [`MemoryBlobs`] keeps them in memory, for tests; [`PgBlobs`] keeps them in the `blobs` table.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_rules::binding::digest;

/// Why a put's claimed digest was refused before anything was stored.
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
}

/// Why a [`BlobStore::put`] failed.
#[derive(Debug, thiserror::Error)]
pub enum PutError<E: std::error::Error + 'static> {
    /// The claimed digest was refused; nothing was stored.
    #[error("the blob was refused")]
    Refused(#[source] Refusal),
    /// The store failed.
    #[error("the blob store failed")]
    Store(#[source] E),
}

/// Whether `sha256` has the form of a digest: 64 lowercase hex characters.
fn well_formed(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Checks that `bytes` may be stored under `sha256`: the claim is well formed and the bytes
/// hash to it.
pub fn check(sha256: &str, bytes: &[u8]) -> Result<(), Refusal> {
    if !well_formed(sha256) {
        return Err(Refusal::Malformed {
            claimed: sha256.to_owned(),
        });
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

    /// Stores `bytes` under `sha256` once [`check`] accepts them; a put of bytes already stored
    /// succeeds and changes nothing.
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
#[derive(Debug, Default)]
pub struct MemoryBlobs {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryBlobs {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn blobs(&self) -> MutexGuard<'_, HashMap<String, Vec<u8>>> {
        // The map holds plain values, so a panic elsewhere leaves nothing half-written.
        self.blobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BlobStore for MemoryBlobs {
    type Error = Infallible;

    async fn put(&self, sha256: &str, bytes: &[u8]) -> Result<(), PutError<Self::Error>> {
        check(sha256, bytes).map_err(PutError::Refused)?;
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
}

/// Blobs in the `blobs` table, which the embedded migration tree creates.
#[derive(Clone, Debug)]
pub struct PgBlobs {
    pool: Pool,
}

impl PgBlobs {
    /// The store over `pool`'s database.
    pub fn new(pool: Pool) -> Self {
        Self { pool }
    }
}

impl BlobStore for PgBlobs {
    type Error = PgBlobError;

    async fn put(&self, sha256: &str, bytes: &[u8]) -> Result<(), PutError<Self::Error>> {
        check(sha256, bytes).map_err(PutError::Refused)?;
        let client = self
            .pool
            .get()
            .await
            .map_err(|error| PutError::Store(PgBlobError::Pool(error)))?;
        client
            .execute(PUT, &[&sha256, &bytes])
            .await
            .map_err(|error| PutError::Store(PgBlobError::Query(error)))?;
        Ok(())
    }

    async fn get(&self, sha256: &str) -> Result<Option<Vec<u8>>, Self::Error> {
        if !well_formed(sha256) {
            return Ok(None);
        }
        let client = self.pool.get().await.map_err(PgBlobError::Pool)?;
        let row = client
            .query_opt(GET, &[&sha256])
            .await
            .map_err(PgBlobError::Query)?;
        Ok(row.map(|row| row.get(0)))
    }

    async fn contains(&self, sha256: &str) -> Result<bool, Self::Error> {
        if !well_formed(sha256) {
            return Ok(false);
        }
        let client = self.pool.get().await.map_err(PgBlobError::Pool)?;
        let row = client
            .query_one(CONTAINS, &[&sha256])
            .await
            .map_err(PgBlobError::Query)?;
        Ok(row.get(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BYTES: &[u8] = b"an approved plan";

    #[test]
    fn check_accepts_bytes_under_their_digest() {
        assert_eq!(check(&digest(BYTES), BYTES), Ok(()));
    }

    #[test]
    fn check_refuses_a_malformed_claim() {
        let upper = digest(BYTES).to_ascii_uppercase();
        assert!(matches!(
            check(&upper, BYTES),
            Err(Refusal::Malformed { .. })
        ));
        let short = &digest(BYTES)[..63];
        assert!(matches!(
            check(short, BYTES),
            Err(Refusal::Malformed { .. })
        ));
        let long = format!("{}0", digest(BYTES));
        assert!(matches!(
            check(&long, BYTES),
            Err(Refusal::Malformed { .. })
        ));
    }

    #[test]
    fn check_refuses_bytes_that_do_not_hash_to_the_claim() {
        let claimed = digest(b"other bytes");
        assert_eq!(
            check(&claimed, BYTES),
            Err(Refusal::Mismatch {
                claimed: claimed.clone(),
                actual: digest(BYTES),
            })
        );
    }

    #[tokio::test]
    async fn memory_blobs_round_trip_by_digest() {
        let store = MemoryBlobs::new();
        let sha256 = digest(BYTES);
        store.put(&sha256, BYTES).await.unwrap();
        assert_eq!(store.get(&sha256).await.unwrap().as_deref(), Some(BYTES));
        assert!(store.contains(&sha256).await.unwrap());
    }

    #[tokio::test]
    async fn memory_blobs_store_nothing_on_a_refusal() {
        let store = MemoryBlobs::new();
        let claimed = digest(b"other bytes");
        assert!(matches!(
            store.put(&claimed, BYTES).await,
            Err(PutError::Refused(Refusal::Mismatch { .. }))
        ));
        assert_eq!(store.get(&claimed).await.unwrap(), None);
        assert!(!store.contains(&claimed).await.unwrap());

        // A refused put over stored bytes leaves them.
        let sha256 = digest(BYTES);
        store.put(&sha256, BYTES).await.unwrap();
        assert!(matches!(
            store.put(&sha256, b"other bytes").await,
            Err(PutError::Refused(Refusal::Mismatch { .. }))
        ));
        assert_eq!(store.get(&sha256).await.unwrap().as_deref(), Some(BYTES));
    }

    #[tokio::test]
    async fn memory_blobs_accept_a_second_put_of_the_same_bytes() {
        let store = MemoryBlobs::new();
        let sha256 = digest(BYTES);
        store.put(&sha256, BYTES).await.unwrap();
        store.put(&sha256, BYTES).await.unwrap();
        assert_eq!(store.blobs().len(), 1);
        assert_eq!(store.get(&sha256).await.unwrap().as_deref(), Some(BYTES));
    }

    #[tokio::test]
    async fn memory_blobs_read_an_absent_digest_as_none() {
        let store = MemoryBlobs::new();
        let sha256 = digest(BYTES);
        assert_eq!(store.get(&sha256).await.unwrap(), None);
        assert!(!store.contains(&sha256).await.unwrap());
        assert_eq!(store.get("not a digest").await.unwrap(), None);
        assert!(!store.contains("not a digest").await.unwrap());
    }
}
