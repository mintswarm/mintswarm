//! The lexical half of corpus search, design #848 §6.5 step 1: an FTS5 `MATCH` of the query's
//! terms, each quoted and joined by `OR`, ranked by `bm25`, the top [`LEXICAL_TOP`] chunks, with
//! the state, type and tracker filters applied in the same statement.

use mintswarm_domain::corpus::ItemType;
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use rusqlite::Connection;

use super::store::{CorpusError, sql};

/// The most chunks the lexical query returns.
pub const LEXICAL_TOP: usize = 50;

/// Which items' states a search keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StateFilter {
    /// Open items only.
    Open,
    /// Closed items, merged pull requests included.
    Closed,
    /// Every state.
    #[default]
    All,
}

/// The filters of a search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    /// Which states are kept.
    pub state: StateFilter,
    /// The types kept; empty keeps every type, and items with none.
    pub types: Vec<ItemType>,
    /// The one tracker kept; `None` keeps every tracker.
    pub tracker: Option<TrackerKey>,
}

/// One chunk the lexical query found.
#[derive(Clone, Debug, PartialEq)]
pub struct LexicalHit {
    /// The chunk's id.
    pub chunk_id: i64,
    /// The chunk's item's tracker.
    pub tracker_key: TrackerKey,
    /// The chunk's item's number.
    pub number: IssueNumber,
    /// The chunk's `bm25` score: lower is a better match.
    pub score: f64,
}

/// The table and columns the lexical query reads an item's tracker and number from.
const CHUNK_COLUMNS: (&str, &str) = ("chunks.tracker_key", "chunks.number");

/// The state, type and tracker clauses of `filters` on the columns prefixed by `qualifier`
/// (`chunks.` or none), each starting with ` AND `, and their parameters in order. The lexical
/// and the semantic query both take their filters from here, so they filter alike; a type
/// filter never matches an item with no type, stored as NULL in `chunks` and `''` in vec0.
pub(crate) fn filter_sql(filters: &Filters, qualifier: &str) -> (String, Vec<String>) {
    let mut clause = String::new();
    let mut params = Vec::new();
    match filters.state {
        StateFilter::Open => clause.push_str(&format!(" AND {qualifier}state = 'open'")),
        StateFilter::Closed => {
            clause.push_str(&format!(" AND {qualifier}state IN ('closed', 'merged')"));
        }
        StateFilter::All => {}
    }
    if !filters.types.is_empty() {
        let placeholders = vec!["?"; filters.types.len()].join(", ");
        clause.push_str(&format!(" AND {qualifier}type IN ({placeholders})"));
        params.extend(filters.types.iter().map(|item_type| item_type.to_string()));
    }
    if let Some(tracker) = &filters.tracker {
        clause.push_str(&format!(" AND {qualifier}tracker_key = ?"));
        params.push(tracker.to_string());
    }
    (clause, params)
}

/// An item's tracker and number as stored, checked; `columns` names the two columns for
/// [`CorpusError::Value`].
pub(crate) fn item_key(
    tracker_key: String,
    number: i64,
    columns: (&'static str, &'static str),
) -> Result<(TrackerKey, IssueNumber), CorpusError> {
    let tracker_key = TrackerKey::new(tracker_key).map_err(|err| CorpusError::Value {
        column: columns.0,
        value: err.key,
    })?;
    let number = u64::try_from(number).map_err(|_| CorpusError::Value {
        column: columns.1,
        value: number.to_string(),
    })?;
    Ok((tracker_key, IssueNumber(number)))
}

/// The FTS5 match expression of `query`: each whitespace-separated term in `"`, with inner `"`
/// doubled, joined by ` OR `; `None` when the query has no terms. Quoting keeps FTS5's own
/// syntax, such as `-`, `*`, `NEAR(` and `OR`, out of the expression.
pub fn match_expression(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// The top [`LEXICAL_TOP`] chunks matching `query` under `filters`, best first, ties by chunk
/// id; no chunks for a query with no terms.
pub fn lexical(
    conn: &Connection,
    query: &str,
    filters: &Filters,
) -> Result<Vec<LexicalHit>, CorpusError> {
    let Some(expression) = match_expression(query) else {
        return Ok(Vec::new());
    };
    let mut statement = String::from(
        "SELECT chunks.chunk_id, chunks.tracker_key, chunks.number, bm25(chunks_fts) \
         FROM chunks_fts JOIN chunks ON chunks.chunk_id = chunks_fts.rowid \
         WHERE chunks_fts MATCH ?",
    );
    let (clause, filter_params) = filter_sql(filters, "chunks.");
    statement.push_str(&clause);
    let mut params = vec![expression];
    params.extend(filter_params);
    statement.push_str(&format!(
        " ORDER BY bm25(chunks_fts), chunks.chunk_id LIMIT {LEXICAL_TOP}"
    ));
    let mut prepared = conn
        .prepare(&statement)
        .map_err(sql("cannot prepare the lexical query"))?;
    let rows = prepared
        .query_map(rusqlite::params_from_iter(params), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, f64>(3)?,
            ))
        })
        .map_err(sql("cannot run the lexical query"))?;
    let mut hits = Vec::new();
    for row in rows {
        let (chunk_id, tracker_key, number, score) =
            row.map_err(sql("cannot read a lexical hit"))?;
        let (tracker_key, number) = item_key(tracker_key, number, CHUNK_COLUMNS)?;
        hits.push(LexicalHit {
            chunk_id,
            tracker_key,
            number,
            score,
        });
    }
    Ok(hits)
}
