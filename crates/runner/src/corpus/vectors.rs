//! The chunk vectors and the embeddings cache, design #848 §6.2, §6.4 and §6.5 step 2.
//!
//! - [`register`] makes sqlite-vec's `vec0` module known to every connection the process opens
//!   after it;
//! - `sync_model` and `follow` keep `chunk_vectors` in step with `chunks` inside the transaction
//!   that applies a change: one vector row per chunk, of the model `meta.model` names, taken from
//!   the `embeddings` cache where it holds the chunk's text under that model and from the
//!   embedder otherwise;
//! - [`semantic`] is the KNN half of search, with the same filters as the lexical half.

use std::collections::{HashMap, HashSet};

use rusqlite::auto_extension::{RawAutoExtension, register_auto_extension};
use rusqlite::{Connection, OptionalExtension, Transaction};

use super::apply::{Applied, Change};
use super::embed::{EmbedError, Embedder};
use super::lexical::{Filters, filter_sql, item_key};
use super::store::{CorpusError, sql};
use mintswarm_domain::ids::{IssueNumber, TrackerKey};

/// The length of every vector in `chunk_vectors`.
pub const DIMS: usize = 384;

/// The most chunks the semantic query returns.
pub const SEMANTIC_TOP: usize = 50;

/// The most texts passed to the embedder in one call.
const BATCH: usize = 64;

/// The columns of `chunks` a vector row is made from, in [`ChunkRow`]'s order; an item with no
/// type reads as `''`, which vec0 stores where `chunks` holds NULL.
const CHUNK_ROW: &str = "SELECT chunk_id, text, text_sha256, tracker_key, number, \
     coalesce(type, ''), state, role FROM chunks";

/// The table and columns the semantic query reads an item's tracker and number from.
const VECTOR_COLUMNS: (&str, &str) = ("chunk_vectors.tracker_key", "chunk_vectors.number");

/// Make sqlite-vec's `vec0` module known to every SQLite connection this process opens from now
/// on. SQLite keeps one registration of an entry point however often it is asked, so every open
/// calls this first.
#[expect(
    unsafe_code,
    reason = "registering the sqlite-vec C extension with SQLite is one FFI call"
)]
pub fn register() -> Result<(), CorpusError> {
    // SAFETY: `sqlite3_vec_init` is sqlite-vec's SQLite extension entry point, whose C definition
    // has exactly `RawAutoExtension`'s signature `(sqlite3 *, char **, const
    // sqlite3_api_routines *) -> int`; the crate only declares it without arguments. SQLite calls
    // it with those arguments on each connection it opens, and the symbol lives for the whole
    // process, as `sqlite3_auto_extension` requires.
    //
    // It meets the three preconditions `register_auto_extension` documents: it only registers
    // functions and modules on the connection it is given, so it opens no database, closes none,
    // and never touches the auto-extension list. sqlite-vec is built with `SQLITE_CORE`, so it
    // ignores `pApi` and calls the `sqlite3_*` symbols it links against directly; that is sound
    // because the process links one SQLite, the bundled one rusqlite also calls.
    let result = unsafe {
        register_auto_extension(std::mem::transmute::<
            unsafe extern "C" fn(),
            RawAutoExtension,
        >(sqlite_vec::sqlite3_vec_init))
    };
    result.map_err(sql("cannot register sqlite-vec"))
}

/// A chunk as a vector row needs it.
struct ChunkRow {
    chunk_id: i64,
    text: String,
    text_sha256: String,
    tracker_key: String,
    number: i64,
    item_type: String,
    state: String,
    role: String,
}

impl ChunkRow {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<ChunkRow> {
        Ok(ChunkRow {
            chunk_id: row.get(0)?,
            text: row.get(1)?,
            text_sha256: row.get(2)?,
            tracker_key: row.get(3)?,
            number: row.get(4)?,
            item_type: row.get(5)?,
            state: row.get(6)?,
            role: row.get(7)?,
        })
    }
}

/// `meta.model`: the model of every vector in the file, or `None` before the first write.
pub(crate) fn read_model(conn: &Connection) -> Result<Option<String>, CorpusError> {
    conn.query_row("SELECT model FROM meta WHERE id = 1", [], |row| row.get(0))
        .map_err(sql("cannot read the corpus model"))
}

/// When `meta.model` is not the embedder's model, replace every chunk's vector with one of the
/// embedder's model and set `meta.model` to it, inside `tx`.
pub(crate) fn sync_model(
    tx: &Transaction<'_>,
    embedder: &mut dyn Embedder,
) -> Result<(), CorpusError> {
    let model = embedder.model().to_string();
    if read_model(tx)?.as_deref() == Some(model.as_str()) {
        return Ok(());
    }
    let chunks = {
        let mut statement = tx
            .prepare(&format!("{CHUNK_ROW} ORDER BY chunk_id"))
            .map_err(sql("cannot list the corpus chunks"))?;
        let rows = statement
            .query_map([], ChunkRow::read)
            .map_err(sql("cannot list the corpus chunks"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sql("cannot list the corpus chunks"))?
    };
    tx.execute("DELETE FROM chunk_vectors", [])
        .map_err(sql("cannot delete the chunk vectors"))?;
    insert_vectors(tx, &model, &chunks, embedder)?;
    tx.execute("UPDATE meta SET model = ?1 WHERE id = 1", [&model])
        .map_err(sql("cannot write the corpus model"))?;
    Ok(())
}

/// Bring `chunk_vectors` in step with what `change` did to the chunks, inside `tx`: the vectors
/// of the removed chunks go, the added chunks get theirs, and an item change rewrites the filter
/// metadata of the item's vectors. `meta.model` is already the embedder's model.
pub(crate) fn follow(
    tx: &Transaction<'_>,
    change: &Change,
    applied: &Applied,
    embedder: &mut dyn Embedder,
) -> Result<(), CorpusError> {
    {
        let mut delete = tx
            .prepare("DELETE FROM chunk_vectors WHERE chunk_id = ?1")
            .map_err(sql("cannot delete a chunk vector"))?;
        for chunk_id in &applied.removed {
            delete
                .execute([chunk_id])
                .map_err(sql("cannot delete a chunk vector"))?;
        }
    }
    if !applied.added.is_empty() {
        let chunks = {
            let mut statement = tx
                .prepare(&format!("{CHUNK_ROW} WHERE chunk_id = ?1"))
                .map_err(sql("cannot read an added chunk"))?;
            let mut chunks = Vec::with_capacity(applied.added.len());
            for added in &applied.added {
                chunks.push(
                    statement
                        .query_row([added.chunk_id], ChunkRow::read)
                        .map_err(sql("cannot read an added chunk"))?,
                );
            }
            chunks
        };
        let model = embedder.model().to_string();
        insert_vectors(tx, &model, &chunks, embedder)?;
    }
    if let Change::Item { item, .. } = change {
        let number = i64::try_from(item.number.0).map_err(|_| CorpusError::Value {
            column: "items.number",
            value: item.number.0.to_string(),
        })?;
        let metadata = {
            let mut statement = tx
                .prepare(
                    "SELECT chunk_id, coalesce(type, ''), state, role FROM chunks \
                     WHERE tracker_key = ?1 AND number = ?2",
                )
                .map_err(sql("cannot list an item's chunks"))?;
            let rows = statement
                .query_map((item.tracker_key.as_str(), number), |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(sql("cannot list an item's chunks"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(sql("cannot list an item's chunks"))?
        };
        let mut update = tx
            .prepare(
                "UPDATE chunk_vectors SET type = ?2, state = ?3, role = ?4 WHERE chunk_id = ?1",
            )
            .map_err(sql("cannot rewrite an item's chunk vectors"))?;
        for row in metadata {
            update
                .execute(row)
                .map_err(sql("cannot rewrite an item's chunk vectors"))?;
        }
    }
    Ok(())
}

/// Insert one `chunk_vectors` row for each of `chunks`, with its vector under `model`: from the
/// `embeddings` cache, or embedded in batches of at most [`BATCH`] distinct texts and added to
/// the cache.
fn insert_vectors(
    tx: &Transaction<'_>,
    model: &str,
    chunks: &[ChunkRow],
    embedder: &mut dyn Embedder,
) -> Result<(), CorpusError> {
    let mut vectors: HashMap<&str, Vec<u8>> = HashMap::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut missing: Vec<&ChunkRow> = Vec::new();
    {
        let mut lookup = tx
            .prepare("SELECT vector FROM embeddings WHERE model = ?1 AND text_sha256 = ?2")
            .map_err(sql("cannot read the embeddings cache"))?;
        for chunk in chunks {
            let sha = chunk.text_sha256.as_str();
            if !seen.insert(sha) {
                continue;
            }
            match lookup
                .query_row((model, sha), |row| row.get::<_, Vec<u8>>(0))
                .optional()
                .map_err(sql("cannot read the embeddings cache"))?
            {
                Some(vector) => {
                    vectors.insert(sha, vector);
                }
                None => missing.push(chunk),
            }
        }
    }
    {
        let mut cache = tx
            .prepare("INSERT INTO embeddings (model, text_sha256, vector) VALUES (?1, ?2, ?3)")
            .map_err(sql("cannot write the embeddings cache"))?;
        for batch in missing.chunks(BATCH) {
            let texts: Vec<&str> = batch.iter().map(|chunk| chunk.text.as_str()).collect();
            let embedded = embedder.embed_documents(&texts).map_err(embed)?;
            if embedded.len() != batch.len() {
                return Err(embed(EmbedError::Backend(format!(
                    "{} vectors for {} texts",
                    embedded.len(),
                    batch.len()
                ))));
            }
            for (chunk, vector) in batch.iter().zip(embedded) {
                let bytes = to_bytes(&vector).map_err(embed)?;
                cache
                    .execute((model, chunk.text_sha256.as_str(), &bytes))
                    .map_err(sql("cannot write the embeddings cache"))?;
                vectors.insert(chunk.text_sha256.as_str(), bytes);
            }
        }
    }
    let mut insert = tx
        .prepare(
            "INSERT INTO chunk_vectors \
             (chunk_id, embedding, tracker_key, number, type, state, role) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(sql("cannot insert a chunk vector"))?;
    for chunk in chunks {
        let Some(vector) = vectors.get(chunk.text_sha256.as_str()) else {
            return Err(CorpusError::Value {
                column: "embeddings.vector",
                value: chunk.text_sha256.clone(),
            });
        };
        insert
            .execute((
                chunk.chunk_id,
                vector,
                &chunk.tracker_key,
                chunk.number,
                &chunk.item_type,
                &chunk.state,
                &chunk.role,
            ))
            .map_err(sql("cannot insert a chunk vector"))?;
    }
    Ok(())
}

/// Map an embedding error to [`CorpusError::Embed`].
fn embed(source: EmbedError) -> CorpusError {
    CorpusError::Embed {
        context: "cannot embed the corpus chunks".to_owned(),
        source,
    }
}

/// `vector` as vec0 stores it, [`DIMS`] little-endian `f32` values; another length is refused,
/// and the caller says whose vector it was.
pub(crate) fn to_bytes(vector: &[f32]) -> Result<Vec<u8>, EmbedError> {
    if vector.len() != DIMS {
        return Err(EmbedError::WrongDimension {
            expected: DIMS,
            actual: vector.len(),
        });
    }
    Ok(vector
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect())
}

/// One chunk the semantic query found.
#[derive(Clone, Debug, PartialEq)]
pub struct SemanticHit {
    /// The chunk's id.
    pub chunk_id: i64,
    /// The chunk's item's tracker.
    pub tracker_key: TrackerKey,
    /// The chunk's item's number.
    pub number: IssueNumber,
    /// The cosine distance from the query: lower is a better match.
    pub distance: f64,
}

/// The [`SEMANTIC_TOP`] chunks nearest to the query vector `query` under `filters`, nearest
/// first, ties by chunk id. The filters are vec0 metadata constraints, so the nearest chunks are
/// taken among those that pass them.
pub fn semantic(
    conn: &Connection,
    query: &[f32],
    filters: &Filters,
) -> Result<Vec<SemanticHit>, CorpusError> {
    let bytes = to_bytes(query).map_err(|source| CorpusError::Embed {
        context: "cannot embed the search query".to_owned(),
        source,
    })?;
    let (clause, params) = filter_sql(filters, "");
    let statement = format!(
        "SELECT chunk_id, tracker_key, number, distance FROM chunk_vectors \
         WHERE embedding MATCH ? AND k = {SEMANTIC_TOP}{clause} ORDER BY distance"
    );
    let mut prepared = conn
        .prepare(&statement)
        .map_err(sql("cannot prepare the semantic query"))?;
    let mut values: Vec<rusqlite::types::Value> = vec![bytes.into()];
    values.extend(params.into_iter().map(rusqlite::types::Value::from));
    let rows = prepared
        .query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, f64>(3)?,
            ))
        })
        .map_err(sql("cannot run the semantic query"))?;
    let mut hits = Vec::new();
    for row in rows {
        let (chunk_id, tracker_key, number, distance) =
            row.map_err(sql("cannot read a semantic hit"))?;
        let (tracker_key, number) = item_key(tracker_key, number, VECTOR_COLUMNS)?;
        hits.push(SemanticHit {
            chunk_id,
            tracker_key,
            number,
            distance,
        });
    }
    hits.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then(a.chunk_id.cmp(&b.chunk_id))
    });
    Ok(hits)
}
