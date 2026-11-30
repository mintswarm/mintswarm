//! The blob store specification, `mintswarm_core::testing::blob`, run against `MemoryBlobs`.

#![cfg(test)]

use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::testing::blob as spec;

async fn memory(limit: u64) -> MemoryBlobs {
    MemoryBlobs::with_limit(limit)
}

#[tokio::test]
async fn a_put_round_trips_by_digest() {
    spec::a_put_round_trips_by_digest(memory).await;
}

#[tokio::test]
async fn a_mismatched_put_is_refused_and_stores_nothing() {
    spec::a_mismatched_put_is_refused_and_stores_nothing(memory).await;
}

#[tokio::test]
async fn a_refused_put_leaves_the_stored_bytes() {
    spec::a_refused_put_leaves_the_stored_bytes(memory).await;
}

#[tokio::test]
async fn a_malformed_claim_is_refused() {
    spec::a_malformed_claim_is_refused(memory).await;
}

#[tokio::test]
async fn a_second_put_of_the_same_bytes_stores_it_once() {
    spec::a_second_put_of_the_same_bytes_stores_it_once(memory).await;
}

#[tokio::test]
async fn an_absent_digest_reads_as_none() {
    spec::an_absent_digest_reads_as_none(memory).await;
}

#[tokio::test]
async fn a_put_over_the_limit_is_refused_naming_the_limit() {
    spec::a_put_over_the_limit_is_refused_naming_the_limit(memory).await;
}

#[tokio::test]
async fn a_put_of_exactly_the_limit_is_accepted() {
    spec::a_put_of_exactly_the_limit_is_accepted(memory).await;
}
