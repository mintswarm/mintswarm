//! The runner's tracker corpus, design #848 §6: the one corpus of the runner's one project,
//! kept at the top of the runner directory.
//!
//! - [`embed`]: the embedding facade that turns corpus chunks and search queries into vectors,
//!   and its local bge-small backend;
//! - [`store`]: the files, the writer's lock, the schema, the locked [`store::CorpusWriter`]
//!   and the lock-free read-only [`store::CorpusReader`] (§6.1, §6.2);
//! - [`apply`]: the changes a corpus source gives, each applied in one transaction with the
//!   advance of `meta.seq` (§6.2, §7);
//! - [`lexical`]: the FTS5 half of search (§6.5);
//! - [`vectors`]: the sqlite-vec registration, the chunk vectors and the embeddings cache kept in
//!   step with the chunks, and the KNN half of search (§6.2, §6.4, §6.5);
//! - [`search`]: the two halves fused by reciprocal rank fusion (§6.5);
//! - [`source`]: the corpus sources, the [`source::CorpusSource`] trait and the GitHub source's
//!   incremental and full passes (§7, §7.1);
//! - [`stored`]: what the corpus holds, read back for a source's change detection and for the
//!   seed;
//! - [`served`]: the further reads `msw-tracker` serves from: the source kind, an item's
//!   `first_seq`, one chunk by id and an item's comment authors and times (§11);
//! - [`rebuild`]: an item's body and comments rebuilt from its stored chunks, for the seed (§10),
//!   and one chunk's or an item's artefacts' text, for `msw-tracker` (§11);
//! - [`trackers`]: the format of `meta.trackers`, the trackers the corpus was last synced with;
//! - [`OWNED_ENTRIES`]: the top-level names the corpus may hold in a runner directory, which
//!   [`crate::runner_dir::is_owned`] accepts. The runner store neither creates nor opens them.

pub mod apply;
pub mod embed;
pub mod lexical;
pub mod rebuild;
pub mod search;
pub mod served;
pub mod source;
pub mod store;
pub mod stored;
pub mod trackers;
pub mod vectors;

/// The corpus database, at the top of the runner directory.
pub const CORPUS_FILE: &str = "corpus.sqlite";

/// The lock a corpus writer holds, never the runner store's own `lock`.
pub const LOCK_FILE: &str = "corpus.lock";

/// The directory of the embedding model files.
pub const MODELS_DIR: &str = "models";

/// Every top-level entry the corpus may hold in a runner directory: the database with SQLite's
/// write-ahead log and shared memory files, the writer's lock and the model files.
pub const OWNED_ENTRIES: [&str; 5] = [
    CORPUS_FILE,
    "corpus.sqlite-wal",
    "corpus.sqlite-shm",
    LOCK_FILE,
    MODELS_DIR,
];
