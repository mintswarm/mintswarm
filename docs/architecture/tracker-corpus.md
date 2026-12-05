# Tracker corpus

The tracker corpus is an index of a project's issues and pull requests that the planning stages search. A runner keeps one corpus, of its one project, in its runner directory. This document describes the runner corpus: its files, its lock, its schema, how changes are applied to it and its lexical query. The design is §6 and §7 of [#848](https://github.com/mintswarm/mintswarm/issues/848). The corpus documents and their chunks, which both corpus sources share, are the domain model in `crates/domain/src/corpus/`.

## Where it lives

- [`crates/runner/src/corpus.rs`](../../crates/runner/src/corpus.rs): the module root, with the file names and `OWNED_ENTRIES`.
- [`crates/runner/src/corpus/store.rs`](../../crates/runner/src/corpus/store.rs): the schema, `SCHEMA_VERSION`, `SourceKind`, `CorpusError`, `CorpusWriter` and `CorpusReader`.
- [`crates/runner/src/corpus/apply.rs`](../../crates/runner/src/corpus/apply.rs): `Change`, `ItemRecord`, `Edge`, `Applied` and `apply_in`.
- [`crates/runner/src/corpus/lexical.rs`](../../crates/runner/src/corpus/lexical.rs): the lexical query, its `Filters` and `match_expression`.
- [`crates/runner/src/corpus/embed/model_dir.rs`](../../crates/runner/src/corpus/embed/model_dir.rs): `open`, which opens the embedder a runner directory's `runner.yaml` configures, and `ModelDirError`.
- [`crates/runner/tests/corpus_store.rs`](../../crates/runner/tests/corpus_store.rs): the tests.
- [`crates/runner/tests/embed_model_dir.rs`](../../crates/runner/tests/embed_model_dir.rs) and [`crates/runner/tests/embed_local.rs`](../../crates/runner/tests/embed_local.rs): the tests of opening the model, on made-up files and on the real ones.

## One project per runner directory

A runner serves exactly one project: its registration ties it to its token's project ([runner-registry.md](runner-registry.md#the-tables)), and the feed it follows is that project's. Its runner directory therefore holds one corpus, and no file names a project: the directory is the binding. To serve several projects from one machine, set up one runner directory per project, each with its own `mintswarm-runner join`. Nothing is shared between them.

## The files and the lock

The corpus lives at the top of the runner directory under fixed names, which `runner_dir::is_owned` accepts beside the store's entries, so `join` accepts a directory that holds them:

- **`corpus.sqlite`**, with SQLite's `corpus.sqlite-wal` and `corpus.sqlite-shm`. The file runs in write-ahead logging mode.
- **`corpus.lock`**, which a writer holds with an exclusive, non-blocking `flock` for as long as it is open. A second writer is refused with `CorpusError::Locked`. The corpus never touches the runner store's `lock`, and the store neither creates nor opens the corpus entries.
- **`models/`**, reserved for the embedding model files a runner downloads at registration (planned). A runner directory may keep its configured model files there.

`CorpusWriter::open(dir, source)` takes the lock, creates `corpus.sqlite` when it is absent and holds the one read-write connection. `CorpusReader::open(dir)` opens the file read-only without the lock, so the seed and the search tools can read while a writer writes. Each query a reader runs sees the last committed change. A reader with no file is refused with `CorpusError::Missing`, and one with a file of another schema version with `CorpusError::SchemaMismatch`.

## The embedding model

`embedding_model_dir` in `runner.yaml` names the directory that directly holds the embedding model's files: `model.onnx` (the fp32 export of bge-small-en-v1.5), `tokenizer.json`, `config.json`, `special_tokens_map.json` and `tokenizer_config.json`. The key is optional and has no default. A relative path resolves against the runner directory, for example `models/bge-small-en-v1.5`; an absolute one stands as it is. `run` and `add-service` check only that the key, when set, is a non-empty path, and never look at the file system for it, so a key naming a directory that does not exist fails none of `join`, `run` and `add-service`.

`corpus::embed::model_dir::open(dir)` reads the key and loads the files. The model id it records is the model's name and the SHA-256 of `model.onnx` as found. The files load through fastembed with its download feature off, and nothing is ever downloaded. A missing or invalid `runner.yaml`, an unset key, a missing file or an unreadable one gives a `ModelDirError` naming the key, the `runner.yaml` path and, once the key is read, the resolved path, and writes nothing.

## Source kind and rebuild

`meta` records the file's source kind, `github` or `plane`, and its schema version. The two sources number their changes in different sequence spaces, so a file is never merged across them. When a writer opens a file whose `meta.source` is not the kind it was asked for, or whose `meta.schema_version` is not `SCHEMA_VERSION`, it rebuilds the file empty in one transaction: it drops every table, the virtual tables first so their shadow tables go with them, recreates the schema and writes `meta` with `seq` 0. The files are not deleted, since a reader may hold them open. A file with no `meta` is created the same way.

## The schema

Every table is `STRICT`. No table has a project key.

- **`meta`**, one row (`id` 1): `source`, `seq` (the last applied change), `trackers` (the tracker list of the last full pass, as JSON), `full_pass_at` (the time of that pass) and `schema_version`.
- **`items`**, keyed by `(tracker_key, number)`: `role`, `type` (null for an item with none), `state` (`open`, `closed` or `merged`), `title`, `milestone`, `labels` (a JSON array), `author_trusted`, `url`, `first_seq` (the change at which the item first appeared), `seq` (its last change) and `deleted`.
- **`edges`**, keyed by `(tracker_key, number, kind, target_tracker, target_number)`, where `kind` is `parent` or `blocked_by`. Sub-issues and blocking are their reverses. A target need not be in the corpus.
- **`documents`**, keyed by `(tracker_key, number, part)`, where `part` is `item`, `comment:<id>` or `artefact:<kind>`: `text_sha256`, `seq` and `deleted`.
- **`chunks`**: `chunk_id`, the document key, `ordinal`, `text`, `text_sha256` and the filter columns `type`, `state` and `role`, which repeat the item's so that every filter applies to the chunk row. `chunk_id` is `INTEGER PRIMARY KEY AUTOINCREMENT`, so an id is never reused, and other tables can key a chunk by it.
- **`chunks_fts`**: an FTS5 table with external content over `chunks.text`, keyed by `chunk_id`. The triggers `chunks_ai`, `chunks_ad` and `chunks_au` (on an update of `text`) keep it in step with `chunks`.
- **`authors`**, keyed by `(tracker_key, login)`: `trusted` and `read_at`.

The writers of `meta.trackers`, `meta.full_pass_at` and `authors` are the corpus sources (planned).

## Applying a change

A corpus source gives a sequence of `Change`s, each with its own sequence number. `CorpusWriter::apply` applies one change in one transaction together with the advance of `meta.seq`, so a failure partway through leaves the sequence number and every row as they were. A change whose number is not above `meta.seq` is refused with `CorpusError::Stale`. `apply_in` does the work inside a transaction its caller opened and returns the chunk ids it removed and added, so further tables can follow the chunks in the same transaction.

- **Upsert** of a document: its chunks, cut by the domain model, replace those it had, and the triggers replace their FTS rows. Its `documents` row records its text's hash and the change, and is live again. Its item's `seq` is set. A document whose item has no row yet, or whose item is marked `deleted`, is refused with `CorpusError::UnknownItem`: a source sends an item's fields before its documents, and an Item change brings a deleted item back before any of its documents.
- **Tombstone** of a document: its chunks and their FTS rows go, and its `documents` row is kept, marked `deleted`. For the item's own document the `items` row is kept and marked `deleted` too, so the seed can still name a referenced item as gone. A tombstone of a document the corpus never held only advances `meta.seq`.
- **Item** fields and edges: the `items` row is written, keeping its `first_seq`, and is live again. Its edges are replaced, and the filter columns of all its chunks are rewritten. The chunks' text, and so the FTS index, is untouched.

## The lexical query

`lexical(conn, query, filters)`, which both `CorpusWriter` and `CorpusReader` offer, is the first step of search:

- Each whitespace-separated term of the query is quoted, with inner `"` doubled, and the terms are joined with `OR`, so FTS5's own syntax never reaches the match expression. A query with no terms returns nothing.
- One statement matches `chunks_fts`, joins `chunks` and applies the filters: the state (`open`; `closed`, which includes merged pull requests; or all), the types (any of a list, or all) and the tracker.
- It returns at most 50 chunks, ordered by `bm25` and then by `chunk_id`, each with its item and score.

## Planned

- `chunk_vectors`, a sqlite-vec table of 384-dimension vectors with the filter columns as metadata; `embeddings`, the cache from `(model, text_sha256)` to a vector; `meta.model`; and the model download at registration with the plane-held pin.
- Fused search: the semantic query and the reciprocal rank fusion of the two lists.
- The corpus sources: the GitHub source behind `tool corpus sync`, and the plane feed with its snapshot resync into the store's `tmp/`.
- The seed and `msw-tracker`, the tools the planning stages read the corpus with.
- The plane's own corpus, which the plane feed follows.
