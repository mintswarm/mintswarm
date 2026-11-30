//! The blob store specification: the cases every [`BlobStore`] passes, whatever its backend.
//!
//! Each case is a `pub async fn` that takes a factory making an empty store with a given size
//! limit, and panics when the store breaks the contract. Every backend's test file runs every
//! case, one test each:
//!
//! - [`a_put_round_trips_by_digest`]
//! - [`a_mismatched_put_is_refused_and_stores_nothing`]
//! - [`a_refused_put_leaves_the_stored_bytes`]
//! - [`a_malformed_claim_is_refused`]
//! - [`a_second_put_of_the_same_bytes_stores_it_once`]
//! - [`an_absent_digest_reads_as_none`]
//! - [`a_put_over_the_limit_is_refused_naming_the_limit`]
//! - [`a_put_of_exactly_the_limit_is_accepted`]
//!
//! How many rows a store keeps is not in its public contract, so each backend's test file checks
//! that beside the suite.

use std::fmt::Debug;
use std::future::Future;

use mintswarm_rules::binding::digest;

use crate::blob::{BlobStore, DEFAULT_MAX_BLOB_BYTES, PutError, Refusal};

/// The bytes the cases put: 16 bytes.
pub const BYTES: &[u8] = b"an approved plan";

/// Other bytes, of the same length as [`BYTES`].
pub const OTHER: &[u8] = b"another artefact";

/// The limit of the size cases, the length of [`BYTES`].
const LIMIT: u64 = 16;

/// Asserts that `outcome` is a refusal matching `expected`.
fn assert_refused<E: std::error::Error + 'static>(
    outcome: Result<(), PutError<E>>,
    expected: impl Fn(&Refusal) -> bool,
) where
    PutError<E>: Debug,
{
    match outcome {
        Err(PutError::Refused(refusal)) if expected(&refusal) => {}
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Asserts that nothing is stored under `sha256`.
async fn assert_absent<S: BlobStore>(store: &S, sha256: &str) {
    assert_eq!(
        store.get(sha256).await.expect("the store reads"),
        None,
        "get {sha256:?}"
    );
    assert!(
        !store.contains(sha256).await.expect("the store answers"),
        "contains {sha256:?}"
    );
}

/// Bytes put under their digest are read back by it, and the store contains them.
pub async fn a_put_round_trips_by_digest<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(DEFAULT_MAX_BLOB_BYTES).await;
    let sha256 = digest(BYTES);
    store
        .put(&sha256, BYTES)
        .await
        .expect("the store accepts the put");
    assert_eq!(
        store
            .get(&sha256)
            .await
            .expect("the store reads")
            .as_deref(),
        Some(BYTES)
    );
    assert!(store.contains(&sha256).await.expect("the store answers"));
}

/// Bytes that do not hash to the claimed digest are refused, and nothing is stored under it.
pub async fn a_mismatched_put_is_refused_and_stores_nothing<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(DEFAULT_MAX_BLOB_BYTES).await;
    let claimed = digest(OTHER);
    assert_refused(store.put(&claimed, BYTES).await, |refusal| {
        *refusal
            == Refusal::Mismatch {
                claimed: claimed.clone(),
                actual: digest(BYTES),
            }
    });
    assert_absent(&store, &claimed).await;
    assert_absent(&store, &digest(BYTES)).await;
}

/// A refused put under a digest already stored leaves the stored bytes as they were.
pub async fn a_refused_put_leaves_the_stored_bytes<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(DEFAULT_MAX_BLOB_BYTES).await;
    let sha256 = digest(BYTES);
    store
        .put(&sha256, BYTES)
        .await
        .expect("the store accepts the put");
    assert_refused(store.put(&sha256, OTHER).await, |refusal| {
        matches!(refusal, Refusal::Mismatch { .. })
    });
    assert_eq!(
        store
            .get(&sha256)
            .await
            .expect("the store reads")
            .as_deref(),
        Some(BYTES)
    );
    assert!(store.contains(&sha256).await.expect("the store answers"));
}

/// A claim that is not 64 lowercase hex characters is refused as malformed, and nothing is
/// stored.
pub async fn a_malformed_claim_is_refused<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(DEFAULT_MAX_BLOB_BYTES).await;
    let upper = digest(BYTES).to_ascii_uppercase();
    assert_refused(store.put(&upper, BYTES).await, |refusal| {
        matches!(refusal, Refusal::Malformed { .. })
    });
    assert_absent(&store, &upper).await;
    assert_absent(&store, &digest(BYTES)).await;
}

/// A second put of the same bytes succeeds; the store contains them and reads them back
/// unchanged.
pub async fn a_second_put_of_the_same_bytes_stores_it_once<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(DEFAULT_MAX_BLOB_BYTES).await;
    let sha256 = digest(BYTES);
    store
        .put(&sha256, BYTES)
        .await
        .expect("the store accepts the put");
    store
        .put(&sha256, BYTES)
        .await
        .expect("the store accepts the put");
    assert!(store.contains(&sha256).await.expect("the store answers"));
    assert_eq!(
        store
            .get(&sha256)
            .await
            .expect("the store reads")
            .as_deref(),
        Some(BYTES)
    );
}

/// A digest nothing is stored under, or a string that is not a digest, reads as `None` and is
/// not contained.
pub async fn an_absent_digest_reads_as_none<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(DEFAULT_MAX_BLOB_BYTES).await;
    assert_absent(&store, &digest(BYTES)).await;
    assert_absent(&store, "not a digest").await;
}

/// Bytes longer than the store's limit are refused with an error naming the limit, and nothing
/// is stored.
pub async fn a_put_over_the_limit_is_refused_naming_the_limit<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(LIMIT).await;
    let bytes = b"an approved plan!";
    let sha256 = digest(bytes);
    match store.put(&sha256, bytes).await {
        Err(PutError::Refused(refusal)) => {
            assert_eq!(
                refusal,
                Refusal::TooLarge {
                    size: LIMIT + 1,
                    limit: LIMIT,
                }
            );
            assert!(
                refusal.to_string().contains(&LIMIT.to_string()),
                "{refusal}"
            );
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_absent(&store, &sha256).await;
}

/// Bytes exactly as long as the store's limit are accepted and read back.
pub async fn a_put_of_exactly_the_limit_is_accepted<S, F, Fut>(make: F)
where
    S: BlobStore,
    F: FnOnce(u64) -> Fut,
    Fut: Future<Output = S>,
{
    let store = make(LIMIT).await;
    assert_eq!(u64::try_from(BYTES.len()), Ok(LIMIT));
    let sha256 = digest(BYTES);
    store
        .put(&sha256, BYTES)
        .await
        .expect("the store accepts the put");
    assert_eq!(
        store
            .get(&sha256)
            .await
            .expect("the store reads")
            .as_deref(),
        Some(BYTES)
    );
    assert!(store.contains(&sha256).await.expect("the store answers"));
}
