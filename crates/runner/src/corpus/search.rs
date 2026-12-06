//! Corpus search, design #848 §6.5: the lexical and the semantic top 50 under the same filters,
//! fused by reciprocal rank fusion.
//!
//! Each chunk scores `1/(RRF_K + rank)` in each list it appears in, ranks counted from 1, and
//! the sum over the two lists. An item scores the best of its chunks, and keeps that chunk's id
//! (the lowest id among equal scores) for its snippet. Items are ordered by score, highest first,
//! then by tracker key and number.

use std::cmp::Ordering;
use std::collections::HashMap;

use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use rusqlite::Connection;

use super::embed::Embedder;
use super::lexical::{Filters, LexicalHit, lexical, match_expression};
use super::store::CorpusError;
use super::vectors::{SemanticHit, read_model, semantic};

/// The constant of reciprocal rank fusion.
pub const RRF_K: f64 = 60.0;

/// The number of items a search returns when no limit is given.
pub const DEFAULT_LIMIT: usize = 10;

/// The most items a search returns, whatever limit is given.
pub const MAX_LIMIT: usize = 50;

/// One item a search found.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// The item's tracker.
    pub tracker_key: TrackerKey,
    /// The item's number.
    pub number: IssueNumber,
    /// The item's fused score, the best of its chunks': higher is a better match.
    pub score: f64,
    /// The item's best chunk, the one whose score is the item's; of chunks with equal scores, the
    /// lowest id.
    pub chunk_id: i64,
}

/// Search the corpus for `query` under `filters`, at most `limit` items, [`DEFAULT_LIMIT`] when
/// `None`; the limit is clamped to `1..=MAX_LIMIT`.
///
/// It refuses with [`CorpusError::ModelMismatch`] when the corpus's vectors are of another model
/// than `embedder`'s, and serves nothing then. It returns no items, without embedding the query,
/// when the corpus has no model yet (nothing has been written) or the query has no terms.
pub fn search(
    conn: &Connection,
    query: &str,
    filters: &Filters,
    limit: Option<usize>,
    embedder: &mut dyn Embedder,
) -> Result<Vec<SearchHit>, CorpusError> {
    let embedder_model = embedder.model().to_string();
    let Some(corpus_model) = read_model(conn)? else {
        return Ok(Vec::new());
    };
    if corpus_model != embedder_model {
        return Err(CorpusError::ModelMismatch {
            corpus: corpus_model,
            embedder: embedder_model,
        });
    }
    if match_expression(query).is_none() {
        return Ok(Vec::new());
    }
    let lexical_hits = lexical(conn, query, filters)?;
    let vector = embedder
        .embed_query(query)
        .map_err(|source| CorpusError::Embed {
            context: "cannot embed the search query".to_owned(),
            source,
        })?;
    let semantic_hits = semantic(conn, &vector, filters)?;
    Ok(fuse(&lexical_hits, &semantic_hits, limit))
}

/// Fuse the two ranked lists into items, best first, at most `limit` of them, as [`search`]
/// describes.
pub(crate) fn fuse(
    lexical_hits: &[LexicalHit],
    semantic_hits: &[SemanticHit],
    limit: Option<usize>,
) -> Vec<SearchHit> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let lexical_ranked = lexical_hits
        .iter()
        .map(|hit| (hit.chunk_id, &hit.tracker_key, &hit.number));
    let semantic_ranked = semantic_hits
        .iter()
        .map(|hit| (hit.chunk_id, &hit.tracker_key, &hit.number));
    let mut chunks: HashMap<i64, (&TrackerKey, &IssueNumber, f64)> = HashMap::new();
    for list in [
        lexical_ranked.collect::<Vec<_>>(),
        semantic_ranked.collect::<Vec<_>>(),
    ] {
        for (rank, (chunk_id, tracker_key, number)) in (1_u32..).zip(list) {
            let contribution = 1.0 / (RRF_K + f64::from(rank));
            chunks
                .entry(chunk_id)
                .or_insert((tracker_key, number, 0.0))
                .2 += contribution;
        }
    }
    let mut items: HashMap<(&TrackerKey, &IssueNumber), (f64, i64)> = HashMap::new();
    for (chunk_id, (tracker_key, number, score)) in chunks {
        let best = items
            .entry((tracker_key, number))
            .or_insert((score, chunk_id));
        if score > best.0 || (score == best.0 && chunk_id < best.1) {
            *best = (score, chunk_id);
        }
    }
    let mut hits: Vec<SearchHit> = items
        .into_iter()
        .map(|((tracker_key, number), (score, chunk_id))| SearchHit {
            tracker_key: tracker_key.clone(),
            number: number.clone(),
            score,
            chunk_id,
        })
        .collect();
    hits.sort_by(order);
    hits.truncate(limit);
    hits
}

/// Score descending, then tracker key and number ascending.
fn order(a: &SearchHit, b: &SearchHit) -> Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| a.tracker_key.cmp(&b.tracker_key))
        .then_with(|| a.number.cmp(&b.number))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> TrackerKey {
        TrackerKey::new(name).unwrap()
    }

    fn lexical_hit(chunk_id: i64, tracker: &str, number: u64) -> LexicalHit {
        LexicalHit {
            chunk_id,
            tracker_key: key(tracker),
            number: IssueNumber(number),
            score: 0.0,
        }
    }

    fn semantic_hit(chunk_id: i64, tracker: &str, number: u64) -> SemanticHit {
        SemanticHit {
            chunk_id,
            tracker_key: key(tracker),
            number: IssueNumber(number),
            distance: 0.0,
        }
    }

    fn rrf(rank: u32) -> f64 {
        1.0 / (RRF_K + f64::from(rank))
    }

    fn numbers(hits: &[SearchHit]) -> Vec<(String, u64)> {
        hits.iter()
            .map(|hit| (hit.tracker_key.to_string(), hit.number.0))
            .collect()
    }

    #[test]
    fn ranks_follow_each_list_from_one() {
        let hits = fuse(&[lexical_hit(1, "a", 1), lexical_hit(2, "a", 2)], &[], None);
        assert_eq!(numbers(&hits), [("a".into(), 1), ("a".into(), 2)]);
        assert_eq!(hits[0].score, rrf(1));
        assert_eq!(hits[1].score, rrf(2));
    }

    #[test]
    fn a_chunk_in_both_lists_sums_its_scores() {
        let hits = fuse(
            &[lexical_hit(1, "a", 1), lexical_hit(2, "a", 2)],
            &[semantic_hit(3, "a", 3), semantic_hit(2, "a", 2)],
            None,
        );
        assert_eq!(
            numbers(&hits),
            [("a".into(), 2), ("a".into(), 1), ("a".into(), 3)]
        );
        assert_eq!(hits[0].score, rrf(2) + rrf(2));
        assert_eq!(hits[1].score, rrf(1));
        assert_eq!(hits[2].score, rrf(1));
    }

    #[test]
    fn an_item_scores_the_best_of_its_chunks() {
        let hits = fuse(
            &[
                lexical_hit(1, "a", 1),
                lexical_hit(2, "a", 2),
                lexical_hit(3, "a", 1),
            ],
            &[semantic_hit(3, "a", 1)],
            None,
        );
        assert_eq!(numbers(&hits), [("a".into(), 1), ("a".into(), 2)]);
        assert_eq!(hits[0].score, rrf(3) + rrf(1));
        assert_eq!(hits[1].score, rrf(2));
    }

    #[test]
    fn the_best_chunk_is_kept() {
        let hits = fuse(
            &[
                lexical_hit(4, "a", 1),
                lexical_hit(2, "a", 2),
                lexical_hit(3, "a", 1),
            ],
            &[semantic_hit(3, "a", 1), semantic_hit(7, "a", 2)],
            None,
        );
        assert_eq!(numbers(&hits), [("a".into(), 1), ("a".into(), 2)]);
        // chunk 3 is in both lists, so it beats chunk 4
        assert_eq!(hits[0].chunk_id, 3);
        // chunks 2 and 7 both rank 2 in one list: the lower id is kept
        assert_eq!(hits[1].chunk_id, 2);
        assert_eq!(hits[1].score, rrf(2));
    }

    #[test]
    fn ties_go_by_tracker_key_then_number() {
        let hits = fuse(
            &[lexical_hit(1, "b", 1), lexical_hit(2, "a", 9)],
            &[semantic_hit(3, "a", 5), semantic_hit(4, "b", 0)],
            None,
        );
        // Two pairs of equal scores: rank 1 in either list, then rank 2 in either list.
        assert_eq!(
            numbers(&hits),
            [
                ("a".into(), 5),
                ("b".into(), 1),
                ("a".into(), 9),
                ("b".into(), 0)
            ]
        );
    }

    #[test]
    fn the_limit_defaults_to_ten_and_is_clamped() {
        let many: Vec<LexicalHit> = (1..=60).map(|n| lexical_hit(n, "a", n as u64)).collect();
        assert_eq!(fuse(&many, &[], None).len(), DEFAULT_LIMIT);
        assert_eq!(fuse(&many, &[], Some(100)).len(), MAX_LIMIT);
        assert_eq!(fuse(&many, &[], Some(0)).len(), 1);
        assert_eq!(fuse(&many, &[], Some(3)).len(), 3);
        assert!(fuse(&[], &[], Some(3)).is_empty());
    }
}
