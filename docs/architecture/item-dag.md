# Work-item DAG

The work-item DAG is the control plane's record of the tracker issues it tracks and the parent and blocked-by edges between them, which the planner reads instead of the tracker. This document describes its tables, its full and stub rows, the write and deletion rules, the lock, the reads of its store, and the `reconcile` job that writes it from the tracker. The design is in [#831](https://github.com/mintswarm/mintswarm/issues/831).

## Where it lives

- [`crates/domain/src/item_dag.rs`](../../crates/domain/src/item_dag.rs): the model, `ItemKey`, `Depth`, `NodeKind`, `ItemRow` with its `TrackerFields`, `TrackedItem`, `RowWrite`, the pure `diff` that compares a row with a fresh read of its issue, `node_type`, which gives a row's issue type and node kind, the predicates `admissible`, `is_work` and `makes_full_row`, and the coalesce keys and payloads of the `reconcile` and `replan` jobs.
- [`crates/domain/src/item_graph.rs`](../../crates/domain/src/item_graph.rs): `ItemState`, `EdgeKind`, `Edge` and the edge rules.
- [`crates/core/src/item_dag/`](../../crates/core/src/item_dag/): the `TrackedItems`, `LockedItems` and `ItemDag` traits, `PgItemDag`, the store in Postgres, with every SQL text of its own in `sql.rs`, `MemoryItemDag`, the store in memory, and `trigger.rs`, the delivery reduction (`reduce`) and the `reconcile` job a number plans (`reconcile_job`).
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261203193607_plane.up.sql`, `issue_type` from `20261212141759_item_dag_issue_type.up.sql`, and the tracker fields with their two indexes from `20261212162324_item_dag_tracker_fields.up.sql`.
- [`crates/core/src/testing/item_dag.rs`](../../crates/core/src/testing/item_dag.rs): the specification both stores pass.
- [`crates/core/src/executor/reconcile.rs`](../../crates/core/src/executor/reconcile.rs): the `reconcile` handler, with its GitHub reads in `executor/reconcile/github.rs`; [`crates/core/src/executor/replan.rs`](../../crates/core/src/executor/replan.rs): the `replan` stub handler. `crates/core/tests/reconcile_pg.rs` runs them against Postgres.

## The tables

- **`item_dag_nodes`** holds one row per tracked issue, keyed by `(project_id, repository, issue)`. The repository is `owner/name` in lower case, and may be another repository than the project's own. `project_id` references `projects`. A row holds:
  - `depth` (`full` or `stub`) and `state` (`open`, `closed`, `gone` or `unknown`);
  - `issue_type`, the issue's raw type: in issue-types mode GitHub's type name as spelt, mapped or not; in labels mode the lower-case `tracker.kinds` key (`design`, `plan`, `implementation`, `goal` or `idea`) whose label the issue carries, mapped entries only; NULL when the issue is untyped, on a stub and after demotion;
  - `kind`, the node kind `node_type` derives from the issue type in the same write: a work kind (design, plan or implementation) that `tracker.kinds` maps, `goal` or `idea` for the types or labels its optional `goal` and `idea` entries name, or NULL;
  - `labels` and the item provenance: `author`, `author_is_bot`, `surface` and `owner`;
  - `unread_blockers`, how many blockers the read could not list;
  - the admission flags `admissible` and `admitted`;
  - the tracker fields, the values a full row keeps as the tracker shows them, each NULL on a stub and after demotion:
    - `title`, the issue's title, from the issue read;
    - `msw_state`, the `tracker.state` role's value as read: from the issue's labels in labels mode, from the organisation issue field in field mode;
    - `short_title`, the `tracker.short_title` role's value as read, from the labels or the field by its mode;
    - `assignees`, a `jsonb` array of `{login, bot}` from the issue read, sorted by login, each bot flag as `domain::tracker::is_bot` decides;
    - `tracker_updated_at` and `tracker_closed_at`, the tracker's update and close times from the issue read;
    - `msw_state_since` and `waiting_since`, the plane's own stamps of when `msw_state` last changed and since when a person (an assignee that is no bot) has been assigned;
  - the bookkeeping: `inadmissible_since`, `judged_with`, `reconciled_at` and `row_version`.
- **`item_dag_edges`** holds the edges. Each edge has a `kind` (`parent` or `blocked_by`), a source and a target in the same project, and the six columns together are its key. Two composite foreign keys tie the source and the target to their rows, both `ON DELETE CASCADE`, so a deleted row takes every edge from or to it.
- **`item_dag_edges_dst`** indexes the edges by target and kind, for the incoming edges of a row.
- **`item_dag_nodes_tracker_updated`** indexes the rows by `(project_id, repository, tracker_updated_at DESC, issue)`, and **`item_dag_nodes_msw_state`** by `(project_id, msw_state)`, for the read calls.

Edges are not checked for cycles: they mirror the tracker.

**Goals and ideas.** A trusted goal or idea is a full row like any other, with its edges, so people can pick a goal as a target and the UI can show both. A goal is a milestone-tracking issue: it tracks progress towards a target through what it waits on. Neither is work: `is_work` is false for a goal or idea row, true for every other full row, typed or not, and false on a stub. Neither is ever admissible, so neither gets a work item. Without a `goal` or `idea` entry in `tracker.kinds`, such an issue has no node kind and reads as work, as any untyped issue does. Rows written before `20261212141759_item_dag_issue_type` get `issue_type`, and a goal or idea kind, at their next reconcile or sweep. Likewise rows written before `20261212162324_item_dag_tracker_fields` get their tracker fields, and both stamps, at their next reconcile or sweep, so their stamps start then and not at the real change.

## Full rows and stubs

- **A full row** holds the whole read of an issue the plane tracks: trusted, or admitted.
- **A stub** holds only the state of an issue a full row's edge points at, possibly in another repository. It has no edges of its own, no issue type, kind, labels, provenance or tracker fields, no unread blockers, and is neither admissible nor admitted.
- **Edges are owned by their source row** (D6). A `parent` edge goes from the child to its parent, and a `blocked_by` edge from the blocked issue to its blocker. A write replaces a row's outgoing edges whole.
- **A state of `unknown` counts as open**, so a blocker nobody could read keeps blocking; `closed` and `gone` do not.

## Writes

A write is an `ItemWrite`: the key, the row write `diff` gives (`Insert`, `Update`, `Unchanged` or `Demote { state }`), the version the row is expected at, the new outgoing edges or none, the states of the stubs it may create, and the bookkeeping. Both stores apply it in this order, all in the caller's transaction:

1. **Checks.** A malformed write is refused as `Invalid` before anything is written: an `Insert` with an expected version, any other write without one, a row whose key is not the write's, an edge into another project, more than one `parent` edge, edges on a stub or on a demotion, and an `Update` that turns a full row into a stub, which is a `Demote`. A number that does not fit its column is refused as `OutOfRange`.
2. **The row, by version.** An `Insert` of a key that has a row, full or stub, is a `Conflict`. Any other write of a row that is not at the expected version is a `Conflict`, and of a key with no row is `NotFound`, as the store contract in `crates/core/src/store.rs` sets. An `Update` replaces the row and raises its version, and so does an `Unchanged` write that replaces the edges. An `Unchanged` write with no edges records a read that changed nothing: it keeps the version and writes only the bookkeeping below. A conflict leaves the transaction usable.
3. **Edges and stubs.** When the write gives edges, the row's old outgoing edges are deleted, a stub is created for each new target that has no row, in the state the write gives for it or `unknown`, and the new edges are inserted.
4. **Demotion.** A `Demote { state }` deletes the row's outgoing edges. When an edge still points at the row, the row becomes a stub in `state`: every field a stub does not hold is cleared, `issue_type`, `kind` and the eight tracker columns among them, with `judged_with` and `inadmissible_since`, and its version rises. Otherwise the row is deleted. The store demotes when its caller asks; deciding that a full row is left untrusted and not admitted belongs to the caller.
5. **Deletion.** Among the row's old targets and the row itself, every stub that no edge points at any more is deleted in the same transaction.

`Written` reports the row's new version, or none when it was deleted, the stubs the write created and the rows it deleted.

**Bookkeeping.** `reconciled_at` is stamped on every row a write inserts or changes, stubs included, and on the row of every `Unchanged` write. An `Insert` or `Update` writes `judged_with` as given, and sets each of `inadmissible_since`, `msw_state_since` and `waiting_since` by its mark: kept, cleared, or stamped now (`kept` on an insert leaves it NULL). An `Unchanged` write, with or without edges, writes `judged_with` as given and keeps all three marks, whatever they say; a demotion clears them, and a stub the store creates holds none. An `Unchanged` write with no edges does not raise the version, so a run whose read changed nothing commits only the stamp and the commit it judged with. Postgres stamps with the clock the locked transaction keeps, as the job queue does; the memory store reads its own clock once per transaction.

## The lock

Every write runs inside a locked transaction under the job queue's `JOB_QUEUE_LOCK_KEY` (D7), the same lock that serialises the queue's writes.

- In Postgres the transaction is the queue's `LockedTx`, whose `begin` sends `BEGIN`, the lock wait and idle limit, the lock as its first statement that reads or writes, and the clock reading. A write is possible only on a `LockedTx`, so it never touches either table before the lock. A lock wait that runs out fails with the retryable `TrackedItemsError::Lock`. Commit sends `NOTIFY msw_jobs`, as every locked transaction does.
- `PgLockedItems` owns its `LockedTx`. A database error poisons it, and its commit then rolls back and gives `Aborted`. A transaction dropped without commit rolls back.
- In memory, a locked transaction holds the store's writer mutex for its whole life, works on a copy of the committed state, and publishes it at commit.

## The reads

`item(key)` gives a `StoredItem`: the `TrackedItem` with its version, `judged_with`, `inadmissible_since`, `msw_state_since`, `waiting_since` and `reconciled_at`, or `None` when the key has no row. A stub is read too, so its version can be written. The tracked item holds:

- the row's fields;
- `parent`, the target of its outgoing `parent` edge;
- `blockers`, the targets of its outgoing `blocked_by` edges, each with its state and depth, sorted by key;
- `children`, the sources of the incoming `parent` edges;
- `blocking`, the sources of the incoming `blocked_by` edges.

`open_blockers(key)` counts the blockers whose state counts as open and adds `unread_blockers`, or gives `None` when the key has no row, so an item the DAG does not hold never reads as unblocked.

Both reads come in two forms:

- **Locked**, on a `LockedItems` handle, for a caller inside a locked transaction, such as the planner. They see the transaction's own writes.
- **Lock-free**, on the `ItemDag` itself, for a caller outside one. They take no lock and see the last committed state: in Postgres, one `REPEATABLE READ READ ONLY` snapshot on a pooled connection, so a row is never read with another moment's edges; in memory, the committed state. A lock-free read can be stale once it returns, so a caller that writes on its strength reads again under the lock.

## Reconciliation

The `reconcile` job writes the DAG from the tracker, one number at a time. It is a plane-executor service job with no work item, in `crates/core/src/executor/reconcile.rs`.

- **Planning.** Each webhook delivery `serve` relays to a project's hand-off plans a `reconcile` of every number it names, through `item_dag::trigger::reduce`, with no trust filter. `issues` `opened`, `edited`, `labeled`, `unlabeled`, `typed`, `untyped`, `closed`, `reopened`, `deleted` and `transferred` name the issue. `issue_dependencies` and `sub_issues` (`sub_issue_added`, `sub_issue_removed`, `parent_issue_added`, `parent_issue_removed`) name both sides, each in its own repository, and only when at least one side is in the project's repository; a `sub_issues` side comes from the raw payload's `parent_issue` and `sub_issue`, with `parent_issue_repo` and `sub_issue_repo`. Where state-sync acts on the delivery, the number's `reconcile` comes paired with its `evaluate`, which it blocks through a `BLOCK_REASON_PIPELINE` edge, in one transaction ([state-sync.md](state-sync.md#triggers)); otherwise the `reconcile` is planned alone. Either way it is planned at priority 0, raising a held one, and a leased one gets `rerun`. A project without `tracker.state` gets its `reconcile` jobs all the same. `reconcile` never plans `evaluate`, and state-sync never writes the DAG.

- **Keys and payload.** The job of a key is coalesced under `reconcile:<project>:<repository>#<issue>` (`item_dag::reconcile_key`). Its scope holds the project and the number, and its payload names the repository (`item_dag::reconcile_payload`, read back by `item_dag::reconcile_target`). The `replan` jobs it enqueues are keyed `replan:<project>:<repository>#<issue>` (`item_dag::replan_key`). Their payload names the repository and holds one `true` key per cause (`ReplanCause::payload`): `admissible`, `closed`, `blocker_state_changed` and so on, with `blocker_added:<repository>#<issue>` and `blocker_removed:<repository>#<issue>` for each target a changed blocker list names. The queue's coalesce merge is shallow, so two such payloads merge into the union of their causes (`ReplanCause::from_payload` reads them back).
- **Settings.** A run takes the project's loaded admission settings from `ProjectAdmission`: `tracker.ingest`, `tracker.kinds`, the `tracker.state` and `tracker.short_title` roles, and the commit they were read at. Until they load, it fails its attempt as transient before any read or write, so a project is never judged without them and never written `admissible = false` for want of them (D4). The failure carries a host wait of `TRANSIENT_RETRY_MIN` (30 s), the least wait of the trust loop's own retry, so the job's retries outlast a load that is lagging on this instance. Until #802's handling of transient failures lands, the failure still consumes an attempt like any other, so a project whose settings stay unloaded for longer than its retries exhausts the job.
- **Reads.** Every tracker read happens before the lock, through a `ReconcileReads` source; on GitHub, `GitHubReconcileReads` keeps one reads client and one `FieldClient` per repository until the settings' commit changes and asks the keeper App for a read-only token. A project's repository here is the one whose issues it tracks: the GitHub locator of its decision tracker, as its [project record](projects.md) gives it. For a number in that repository, a run reads:
  - the issue itself, without its comments: on GitHub one GET of `issues/{n}`, which gives the title, the assignees and the update and close times;
  - its blockers (`blocked_by` dependencies), possibly in other repositories;
  - its parent, and, when the lock-free `item` read finds no row for the parent, one more issue read for the parent's state;
  - when a `tracker.state` or `tracker.short_title` role is in field mode, the field-mode roles by name, in one read of `issues/{n}/issue-field-values` revalidated with `If-None-Match`, so a 304 serves the values cached. It is read only when the row is predicted full: the run judges the read over the lock-free row and parent row with the same judge the write uses under the lock. A field-class finding, such as a field that no longer exists or a refusal (GitHub's 403 and a deleted field give the same finding), keeps the field-mode values the row holds (the locked row's, or NULL when it has none), so nothing is restamped for an unchanged value; it is logged at warn level with the repository, the issue and the finding's code, and counts as a read made; a rate limit fails the attempt as throttled, and any other field error fails it. A role in labels mode comes from the labels the issue read gave, with no extra request, and a labels conflict reads as NULL.

  It never reads the issues it blocks or its children, and a stub or a number in another repository makes no field request. A lock-free read can be stale; it only decides which extra tracker reads to make, and everything the write depends on is read again under the lock.
- **Errors.** A tracker rate limit fails the attempt as `ATTEMPT_OUTCOME_KIND_THROTTLED`, carrying the host's wait, which the queue turns into the job's `not_before` (see [Retries](job-queue.md#retries)). Any other tracker error fails it as `ATTEMPT_OUTCOME_KIND_FAILED`. Both happen before the transaction, so the DAG and the queue are unchanged.
- **Gone issues.** When the tracker does not find the issue itself, the run reads nothing more and writes its row with the state `gone`, as a state-only read; a full row keeps its depth and edges, and an admitted one gets a `replan` with `Closed`. Any other error on that read fails the attempt, so a token fault never demotes a row.
- **Keys in other repositories.** The project's tracker cannot read an issue in another repository, so a run for such a key reads the blockers of the lowest-keyed row in the project's repository that its stub blocks, and takes the state from that listing. With no such row, or when the listing no longer names it, the run stamps only the stub's `reconciled_at`.
- **Owner and judgement.** Under the lock, the run re-reads the row and its parent row, judges whether the read makes a full row (`makes_full_row`: trusted, or the row admitted), and resolves the owner with `rules::approver::item_owner` (D5). The author counts as the plane's own App when `ProjectSenders` classes it as SELF, and the surface is then `plane`, else `tracker`. For such an issue, the owner is the parent row's owner when that row is full, and otherwise the owner the rule gives the author of the parent read; any other bot gives no owner. A parent read reaches one level only. The trust answer is `Trust::trusts_owner` over the labels and that owner, and `diff` judges `admissible` as a trust answer and a work kind, so never for a goal or an idea, with `has_queue_item` from the queue: a work item of the project with the number, counted only when the key is in the project's repository, since a work item holds no repository.
- **The write.** One `LockedTx` of the job queue holds the whole write and ends through `finish`: an error rolls everything back and keeps a healthy connection, and success sends `NOTIFY msw_jobs` and commits. In order, it:
  1. writes the row as `diff` gives it, its `issue_type` and `kind` from `node_type` over the settings' `tracker.kinds`, its tracker fields as read, with its new edges, the states of the stubs it creates (each blocker's from its dependency listing, a new parent's from its read) and its bookkeeping: `judged_with` is the settings' commit on a full row; `inadmissible_since` is stamped when an admitted row stops being admissible, cleared while it is admissible, and kept otherwise; `msw_state_since` and `waiting_since` are cleared when the written row has no tracker fields (a stub or a demotion), and `waiting_since` also when no person is assigned; otherwise each is stamped when the row had no tracker fields before or its value changed (`msw_state`, or whether a person is assigned), and kept otherwise. An `Unchanged` write keeps both. A full row whose field-mode roles were not read before the lock, because the prediction said it would not be full, fails the attempt as retryable and rolls back, and the retry reads them;
  2. refreshes each existing stub in another repository whose state its blockers listing shows changed;
  3. merges the causes per number: the row's own causes from `diff`; `BlockerStateChanged` for each admitted row whose `parent` or `blocked_by` edge points at the row when its open state changed, and for each admitted row pointing at a refreshed foreign stub whose open state changed; and `ChildrenChanged` for the old and the new parent when the row's parent changed, each one that is admitted;
  4. coalesces one `replan` per number with its causes, through the queue's coalesce in the same transaction.

  So a blocker's close and the `replan` of the rows it blocks commit together (D7). A `replan` upsert the queue refuses, such as a key held by another kind, rolls the DAG write back.
- **Tracker fields plan nothing.** A change in the tracker fields alone is an `Update` with no cause: it raises `row_version` and plans no `replan`. `tracker_updated_at` moves on any issue edit, so most `issues` deliveries now raise the version.
- **Nothing changed.** A read that changes neither the row nor its edges commits only the row's `reconciled_at` and `judged_with` stamp, keeps its version, and enqueues nothing. A read of an issue that is neither trusted, admitted nor an edge's far end writes nothing at all.
- **Coalescing.** Two `reconcile` upserts for one number while its job is leased set `rerun` once, so it runs exactly once more, and that run's read is the one the row keeps.
- **Exhausted jobs.** No escalation is raised for a `reconcile`: its handler gives `reopen_exhausted = PENDING_RETRY`, so the executor re-opens one that ran out of retries five minutes later, as for the [re-opened kinds](job-queue.md#the-plane-executor).
- **The `replan` stub.** Until the `replan` rules land, the executor's `replan` handler (`crates/core/src/executor/replan.rs`) completes every `replan` job with no other effect.
