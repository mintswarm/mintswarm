# Work-item DAG

The work-item DAG is the control plane's record of the tracker issues it tracks and the parent and blocked-by edges between them, which the planner reads instead of the tracker. This document describes its tables, its full and stub rows, the write and deletion rules, the lock, and the reads of its store. The design is in [#831](https://github.com/mintswarm/mintswarm/issues/831).

## Where it lives

- [`crates/domain/src/item_dag.rs`](../../crates/domain/src/item_dag.rs): the model, `ItemKey`, `Depth`, `ItemRow`, `TrackedItem`, `RowWrite`, and the pure `diff` that compares a row with a fresh read of its issue.
- [`crates/domain/src/item_graph.rs`](../../crates/domain/src/item_graph.rs): `ItemState`, `EdgeKind`, `Edge` and the edge rules.
- [`crates/core/src/item_dag/`](../../crates/core/src/item_dag/): the `TrackedItems`, `LockedItems` and `ItemDag` traits, `PgItemDag`, the store in Postgres, with every SQL text of its own in `sql.rs`, and `MemoryItemDag`, the store in memory.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261202000000_item_dag.up.sql`.
- [`crates/core/src/testing/item_dag.rs`](../../crates/core/src/testing/item_dag.rs): the specification both stores pass.

## The tables

- **`item_dag_nodes`** holds one row per tracked issue, keyed by `(project_id, repository, issue)`. The repository is `owner/name` in lower case, and may be another repository than the project's own. `project_id` references `projects`. A row holds:
  - `depth` (`full` or `stub`) and `state` (`open`, `closed`, `gone` or `unknown`);
  - `kind`, the issue type mapped under `tracker.kinds`, or NULL;
  - `labels` and the item provenance: `author`, `author_is_bot`, `surface` and `owner`;
  - `unread_blockers`, how many blockers the read could not list;
  - the admission flags `admissible` and `admitted`;
  - the bookkeeping: `inadmissible_since`, `judged_with`, `reconciled_at` and `row_version`.
- **`item_dag_edges`** holds the edges. Each edge has a `kind` (`parent` or `blocked_by`), a source and a target in the same project, and the six columns together are its key. Two composite foreign keys tie the source and the target to their rows, both `ON DELETE CASCADE`, so a deleted row takes every edge from or to it.
- **`item_dag_edges_dst`** indexes the edges by target and kind, for the incoming edges of a row.

Edges are not checked for cycles: they mirror the tracker.

## Full rows and stubs

- **A full row** holds the whole read of an issue the plane tracks: trusted, or admitted.
- **A stub** holds only the state of an issue a full row's edge points at, possibly in another repository. It has no edges of its own, no kind, labels or provenance, no unread blockers, and is neither admissible nor admitted.
- **Edges are owned by their source row** (D6). A `parent` edge goes from the child to its parent, and a `blocked_by` edge from the blocked issue to its blocker. A write replaces a row's outgoing edges whole.
- **A state of `unknown` counts as open**, so a blocker nobody could read keeps blocking; `closed` and `gone` do not.

## Writes

A write is an `ItemWrite`: the key, the row write `diff` gives (`Insert`, `Update`, `Unchanged` or `Demote { state }`), the version the row is expected at, the new outgoing edges or none, the states of the stubs it may create, and the bookkeeping. Both stores apply it in this order, all in the caller's transaction:

1. **Checks.** A malformed write is refused as `Invalid` before anything is written: an `Insert` with an expected version, any other write without one, a row whose key is not the write's, an edge into another project, more than one `parent` edge, edges on a stub or on a demotion, and an `Update` that turns a full row into a stub, which is a `Demote`. A number that does not fit its column is refused as `OutOfRange`.
2. **The row, by version.** An `Insert` of a key that has a row, full or stub, is a `Conflict`. Any other write of a row that is not at the expected version is a `Conflict`, and of a key with no row is `NotFound`, as the store contract in `crates/core/src/store.rs` sets. An `Update` replaces the row and raises its version, and so does an `Unchanged` write that replaces the edges. An `Unchanged` write with no edges records a read that changed nothing: it keeps the version and writes only the bookkeeping below. A conflict leaves the transaction usable.
3. **Edges and stubs.** When the write gives edges, the row's old outgoing edges are deleted, a stub is created for each new target that has no row, in the state the write gives for it or `unknown`, and the new edges are inserted.
4. **Demotion.** A `Demote { state }` deletes the row's outgoing edges. When an edge still points at the row, the row becomes a stub in `state`: every field a stub does not hold is cleared, with `judged_with` and `inadmissible_since`, and its version rises. Otherwise the row is deleted. The store demotes when its caller asks; deciding that a full row is left untrusted and not admitted belongs to the caller.
5. **Deletion.** Among the row's old targets and the row itself, every stub that no edge points at any more is deleted in the same transaction.

`Written` reports the row's new version, or none when it was deleted, the stubs the write created and the rows it deleted.

**Bookkeeping.** `reconciled_at` is stamped on every row a write inserts or changes, stubs included, and on the row of every `Unchanged` write. An `Insert` or `Update` writes `judged_with` as given, and sets `inadmissible_since` by its mark: kept, cleared, or stamped now. An `Unchanged` write, with or without edges, writes `judged_with` as given and keeps `inadmissible_since`, whatever its mark; with no edges it does not raise the version, so a run whose read changed nothing commits only the stamp and the commit it judged with. Postgres stamps with the clock the locked transaction keeps, as the job queue does; the memory store reads its own clock once per transaction.

## The lock

Every write runs inside a locked transaction under the job queue's `JOB_QUEUE_LOCK_KEY` (D7), the same lock that serialises the queue's writes.

- In Postgres the transaction is the queue's `LockedTx`, whose `begin` sends `BEGIN`, the lock wait and idle limit, the lock as its first statement that reads or writes, and the clock reading. A write is possible only on a `LockedTx`, so it never touches either table before the lock. A lock wait that runs out fails with the retryable `TrackedItemsError::Lock`. Commit sends `NOTIFY msw_jobs`, as every locked transaction does.
- `PgLockedItems` owns its `LockedTx`. A database error poisons it, and its commit then rolls back and gives `Aborted`. A transaction dropped without commit rolls back.
- In memory, a locked transaction holds the store's writer mutex for its whole life, works on a copy of the committed state, and publishes it at commit.

## The reads

`item(key)` gives a `StoredItem`: the `TrackedItem` with its version, `judged_with`, `inadmissible_since` and `reconciled_at`, or `None` when the key has no row. A stub is read too, so its version can be written. The tracked item holds:

- the row's fields;
- `parent`, the target of its outgoing `parent` edge;
- `blockers`, the targets of its outgoing `blocked_by` edges, each with its state and depth, sorted by key;
- `children`, the sources of the incoming `parent` edges;
- `blocking`, the sources of the incoming `blocked_by` edges.

`open_blockers(key)` counts the blockers whose state counts as open and adds `unread_blockers`, or gives `None` when the key has no row, so an item the DAG does not hold never reads as unblocked.

Both reads come in two forms:

- **Locked**, on a `LockedItems` handle, for a caller inside a locked transaction, such as the planner. They see the transaction's own writes.
- **Lock-free**, on the `ItemDag` itself, for a caller outside one. They take no lock and see the last committed state: in Postgres, one `REPEATABLE READ READ ONLY` snapshot on a pooled connection, so a row is never read with another moment's edges; in memory, the committed state. A lock-free read can be stale once it returns, so a caller that writes on its strength reads again under the lock.
