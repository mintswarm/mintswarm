---
status: complete
artefact: decomposition
questions: []
reason: ""
children:
  - key: model
    kind: implementation
    title: "feat(domain): work-item DAG domain model, the one trust predicate and the owner rule"
    components: [domain]
    depends_on: []
    external_waits: []
  - key: settings
    kind: implementation
    title: "feat(core,domain): admission settings: `pipeline.deadmission_grace_seconds` and loading `tracker.kinds` with trust"
    components: [core, domain]
    depends_on: [model]
    external_waits: []
  - key: storage
    kind: implementation
    title: "feat(core,docs): work-item DAG storage: `item_dag_nodes`, `item_dag_edges` and the `TrackedItems` store"
    components: [core, docs]
    depends_on: [model]
    external_waits: [801]
  - key: reconcile
    kind: implementation
    title: "feat(core,domain,docs): the `reconcile` job: re-read an issue, write the DAG and enqueue `replan`"
    components: [core, domain, docs]
    depends_on: [settings, storage]
    external_waits: []
  - key: trigger
    kind: implementation
    title: "feat(core,domain,docs): deliveries plan `reconcile` jobs: `item_dag::trigger::reduce`, `sub_issues` subjects and the one-shot subcommand"
    components: [core, domain, docs]
    depends_on: [reconcile]
    external_waits: []
  - key: replan-rules
    kind: implementation
    title: "feat(domain): the pure `replan` rules: from a tracked item and the queue to queue operations"
    components: [domain]
    depends_on: [model]
    external_waits: []
  - key: replan
    kind: implementation
    title: "feat(core,docs): the `replan` handler: apply the rules under the queue lock"
    components: [core, docs]
    depends_on: [replan-rules, reconcile, settings]
    external_waits: []
  - key: sweep
    kind: implementation
    title: "feat(core,docs): the DAG's sweep: trusted listings plus the active set, committed by `sweep_commit`"
    components: [core, docs]
    depends_on: [reconcile]
    external_waits: []
related: []
---
# Decomposition: The control plane tracks work items and their relationships, and admits them to work

Eight implementation children in two milestones. M1 keeps the work-item DAG current: model, settings, storage, reconcile, then trigger. M2 makes admission drive work: replan rules, the replan handler, and the sweep. A tracker step first edits #753's open children as design §9 lists. Those edits own the job kinds, #811's `admitted` read, #813's `admitted` rule, and #815's retirement of the tracker read in `state_sync/evaluate.rs`.

## Children

### model

#### Problem

The plane has no types for tracked issues, their edges or their admission (design §4.2, WP1).
The admission predicate needs the trust check on an owner rather than the literal author
(D5, B15), and must stay one predicate (§6.1).

#### Suggested approach

Add `crates/domain/src/item_dag.rs`, with these types and functions:
- `ItemKey`;
- `Depth` and `ItemState`, with `counts_open()`;
- `Surface`;
- `ItemProvenance`;
- `TrackedItem` and `Observed`;
- `ReplanCause` (the §7.2 set);
- `admissible(trust_answer, kind)`;
- `diff`, which gives the row and edge writes and the `ReplanCause`s for the row.

`diff` takes the current row (or none), the `Observed` read, and whether the number has a queue
work item, an `external` one included, because §7.2's enqueue rule depends on it.

In `crates/config/src/trust.rs`, add `Trust::trusts_owner(labels, owner)` and make `Trust::trusts`
call it. In `crates/rules`, express the D5 owner rule on `approver::OwnerWalk`:
- a person author is the owner;
- a SELF-classed author takes its parent's owner;
- any other bot has none.

All of it is pure, with unit tests beside the code. The exact signatures are this child's to
settle (§6.1).

#### Non-goals

- No storage, no I/O and no job kinds.
- No change to who calls `Trust::trusts` today (`state_sync/evaluate.rs`, the sweep listings).
- The design's glossary terms go through the glossary process, not this child.

#### Acceptance criteria

1. For every combination of labels, author and `match: any`/`all` covered by the existing trust tests, `Trust::trusts(issue)` returns the same answer as before, and equals `trusts_owner(&issue.labels, Some(&issue.author))`.
2. `admissible(true, None)` and `admissible(false, Some(kind))` are false; `admissible(true, Some(kind))` is true.
3. The owner rule gives the author for a person-filed issue, the parent's owner for a SELF-classed author, and `None` for any other bot author; unit tests cover each case.
4. `diff` with no current row, for a trusted, typed open issue, yields an insert of a full row with `admissible` true and a `ReplanCause::Admissible`.
5. `diff` against an unchanged `Observed` yields no row or edge write and no `ReplanCause`.
6. A label change that leaves `admissible` unchanged yields no `ReplanCause`; a change of `state`, `kind`, `admissible` or the outgoing edges of a row that is admissible, admitted or has a queue work item yields the matching cause.
7. A change of open state on a stub row that is neither admissible nor admitted, but whose number has a queue work item (an `external` one), yields `ReplanCause::BlockerStateChanged`; the same change without a queue work item yields none for the row itself.
8. `diff` replaces only the row's outgoing edges (D6): a `parent` edge goes from the child, a `blocked_by` edge from the blocked issue, and incoming edges are never written.
9. `ItemState::Gone` counts as closed and `ItemState::Unknown` counts as open in `counts_open()`.

### settings

#### Problem

`reconcile` and `replan` judge against admission settings that no instance loads today (§6.2, WP2):
- `tracker.ingest`;
- `tracker.kinds`;
- the de-admission grace (D3, B14);
- the work-branch commit they were read at.

#761's trust loop builds its reads with `Kinds::issue_types([])`, and it does not tell "not loaded"
apart from "untrusted" for admission (D4).

#### Suggested approach

In `crates/config`:
- add `deadmission_grace_seconds` to `SHARED_KEYS` in `schema.rs`;
- type it as a `Duration`, 600 s when absent, with validation as a non-negative integer that the
  loader rejects at its key path otherwise;
- update the module docs that list the shared keys.

Extend `crates/core/src/watch/trust.rs` to load, from the one `.mintswarm/config.yaml` at the
work-branch head, the project's admission settings: `Trust`, `Kinds`, the grace and that commit. It
builds the project's reads with the real `Kinds`, and exposes the settings so a caller can tell
"not loaded" from a loaded answer.

#### Non-goals

- Reloading on a push to the work branch (#761's non-goal).
- Using the settings in `reconcile` or `replan`; those are later children.

#### Acceptance criteria

1. A config without `pipeline.deadmission_grace_seconds` loads with a grace of 600 seconds.
2. `pipeline.deadmission_grace_seconds: 0` and `: 30` load as 0 s and 30 s.
3. A negative or non-integer `pipeline.deadmission_grace_seconds` is rejected with an error at that key path.
4. `pipeline.deadmission_grace_seconds` is accepted as a shared `pipeline` key and is not taken for a stage block.
5. After the trust loop loads a project, its admission settings carry `Trust`, the `Kinds` from `tracker.kinds`, the grace and the commit, all read from the same work-branch commit.
6. The project's tracker reads use the loaded `Kinds`, so an issue typed Design, Plan or Task in this repository resolves to a kind, and an Idea or an untyped issue resolves to none.
7. For a project whose settings have not loaded, the lookup returns a distinct not-loaded result, never an untrusted or inadmissible answer.

### storage

#### Problem

The DAG needs its Postgres tables, and the planner needs a read interface over them (§4.1, §4.3,
§7.1, WP3). The tables use #801's `projects` table and `JOB_QUEUE_LOCK_KEY`, so this child is
blocked by #801 as well as by `model`.

#### Suggested approach

Add one migration after #801's under `crates/core/migrations/mintswarm/migrations/`, with
`item_dag_nodes`, `item_dag_edges` and the `item_dag_edges_dst` index as §4.1 gives them. Add a
`TrackedItems` trait in `crates/core`, with a Postgres and a memory implementation:
- reads: `item(&ItemKey) -> Option<TrackedItem>` and `open_blockers(&ItemKey)`, which takes over
  the B17 rule now in `state_sync::rule::open_blockers`;
- writes: the row upsert by `row_version`, replacing a row's outgoing edges, stub creation, and
  the §4.3 downgrade and deletion rule.

The copy in `state_sync/rule.rs` is removed by #815 (see Order).

Every write runs in a transaction that has taken `pg_advisory_xact_lock(JOB_QUEUE_LOCK_KEY)`
first (D7). Postgres tests go on `crates/core/src/testing/pg.rs`. Add
`docs/architecture/item-dag.md`, and the crate brief in `docs/architecture/repository-layout.md`
if one changes.

#### Non-goals

- No job, no trigger and no sweep.
- `state_sync_checkpoint` is neither renamed nor changed.
- No API, proto or UI over the DAG.
- Edges are not checked for cycles.

#### Acceptance criteria

1. The migration applies on a database with #801's migrations, and creates `item_dag_nodes` and `item_dag_edges` with the primary keys, foreign keys with cascade, and `item_dag_edges_dst` index of design §4.1.
2. `item(key)` returns the row's fields, `parent`, `children` from incoming `parent` edges, `blockers` with each blocker's state and depth, `unread_blockers`, and `blocking` from incoming `blocked_by` edges; Postgres and memory implementations pass the same test suite.
3. `open_blockers(key)` counts `open` and `unknown` blockers and adds `unread_blockers`; `closed` and `gone` blockers are not counted.
4. Writing a full row whose edge points at an absent issue creates a stub row for it, other repositories included.
5. A stub that no edge points at any more is deleted in the same transaction, and its edges go by cascade.
6. A full row left untrusted and not admitted becomes a stub when an edge points at it, and is deleted otherwise.
7. A row write with a stale `row_version` is refused as a conflict, as the store contract in `crates/core/src/store.rs` sets.
8. Every write path takes `JOB_QUEUE_LOCK_KEY` before touching either table; a Postgres test shows that a writer blocks while another transaction holds the key.
9. `docs/architecture/item-dag.md` describes the two tables, full and stub rows, the deletion rule and the `TrackedItems` reads.

### reconcile

#### Problem

Nothing yet writes the DAG from the tracker (§5.2), and nothing enqueues the planner's event (§7.2).
This child is the reconcile half of WP4.

It is blocked by:
- #802, for coalescing with `rerun` and `pipeline.retries`;
- the §9 edits to #800 and #801, which add the `reconcile` and `replan` job kinds and a
  `work_item_id` that may be NULL for service jobs (B11, B12).

#### Suggested approach

Add a plane-executor handler for `reconcile`, keyed by
`coalesce_key = reconcile:<project>:<repository>#<issue>`:
- **Settings.** It takes the project's loaded admission settings. When they have not loaded, it
  fails as transient (D4).
- **Reads, outside any lock:** `read_issue` with no comments, `read_dependencies(BlockedBy)` and
  `read_parent`. A stub gets one `read_issue`, or takes its state from `Dependency.open` when the
  plane cannot read it, and is `unknown` without one.
- **Owner.** It resolves the owner (D5) from the DAG's parent row, or from `read_parent` when that
  row is missing.
- **Judgement.** `admissible = kind.is_some() && trusts_owner(labels, owner)`.
- **Write.** One transaction under `JOB_QUEUE_LOCK_KEY`:
  - re-read the row and apply `diff`, passing whether the number has a queue work item;
  - write the row, its edges and stubs, and `judged_with`;
  - set or clear `inadmissible_since`;
  - upsert `replan:<project>:<repository>#<issue>` with merged causes for the row, and for each
    admitted row pointing at it when its open state changed;
  - `NOTIFY msw_jobs`.
- **Nothing changed.** Only `reconciled_at` is written, and nothing is enqueued.

Until the `replan` child lands, the `replan` handler only completes its job (M1). Update
`docs/architecture/item-dag.md`.

Retries are #802's shared behaviour under `pipeline.retries` (§5.4). On a tracker error, this
handler only fails the attempt. A rate limit is reported as such, with the host's `retry_after`,
and #802 sets `not_before` from it.

The fan-out to pointing rows stays in this child rather than its own. It must commit in the same
transaction as the row change, under the same lock (D7), or a blocker close could slip past without
a `replan`. Splitting it out would ship a `reconcile` that breaks §7.2.

The sweep-cause `evaluate` upsert is not here: only a sweep run gives that cause, so it lives in
`sweep`, which already waits on #815.

#### Non-goals

- What `replan` does beyond completing (`replan-rules`, `replan`).
- Planning `reconcile` jobs from deliveries (`trigger`) or from the sweep (`sweep`).
- The `evaluate` upsert on cause `sweep` (`sweep`).
- Deleting `state_sync/evaluate.rs`'s tracker read and trust skip, which the #815 edit owns.
- The retry schedule, `not_before` and escalation after exhausted retries, which are #802's.
- Reading blocking dependents or children.

#### Acceptance criteria

1. A `reconcile` run for a trusted, typed open issue writes a full row with its kind, labels, state, item provenance, owner, `admissible` true and `judged_with` set to the loaded commit, and enqueues one `replan` job with cause `Admissible`.
2. A `reconcile` run for an issue that is neither trusted, admitted, nor an edge's far end writes no row and enqueues nothing.
3. A trusted Idea or an untyped trusted issue gets a full row with `kind` NULL and `admissible` false.
4. A stub row whose issue becomes trusted is upgraded in place to a full row by its own `reconcile` run, keeping the edges that point at it.
5. An issue filed by a SELF-classed App under a trusted person's parent gets that person as owner; an issue filed by any other bot gets no owner and fails the author half.
6. A run whose project settings have not loaded fails as transient and leaves the DAG unchanged; it never writes `admissible = false`.
7. A rate-limited tracker read fails the attempt as a rate limit carrying the host's `retry_after`, which #802's retry handling turns into the job's `not_before`; the DAG is unchanged and nothing is enqueued.
8. Its blockers become `blocked_by` edges, other repositories' included, with stubs carrying their open state; its parent becomes a `parent` edge; edges it no longer reports are removed.
9. When `admissible` goes false on an admitted row, `inadmissible_since` is set; when it comes back true, `inadmissible_since` is cleared.
10. A run that finds nothing changed updates only `reconciled_at` and enqueues no job.
11. Closing a blocker that an admitted open row is blocked by enqueues a `replan` for the blocked row; a label change that leaves `admissible` unchanged enqueues none.
12. A change of open state on a row whose number has an `external` queue work item enqueues that number's `replan`, in the same transaction as the row write.
13. Two `reconcile` upserts for one number while one is leased produce exactly one further run, and the final row reflects the last read.
14. A run that fails before commit leaves `item_dag_nodes` and `item_dag_edges` unchanged, and enqueues nothing.
15. Until the `replan` child lands, an enqueued `replan` job is completed by its handler without other effects.

### trigger

#### Problem

Deliveries must name the numbers to re-read (§5.1). There are two gaps today:
- `state_sync/trigger.rs` reads only closed or reopened `issues` deliveries and `issue_dependencies`
  deliveries;
- the watch normaliser extracts no subject for `sub_issues`.

Design §9 replaces `trigger.rs` with `item_dag::trigger`. #523's one-shot
`mintswarm-server state-sync <issue>…` must plan `reconcile` jobs. This is the trigger half of WP4.
It lands after `reconcile`, so that no `reconcile` job is queued before a handler can run it.

#### Suggested approach

- Add the pure reduction `item_dag::trigger::reduce(event, repository) -> Vec<(ItemKey, ReconcileCause)>`
  over the table in §5.1, with no trust filter.
- Teach `crates/core/src/watch/github.rs` the `sub_issues` subject.
- After each append to the watch log, the ingest path calls `reduce` and upserts each number's
  `reconcile` job, merging causes, with `rerun` while it is leased.
- Delete `crates/core/src/state_sync/trigger.rs`. State-sync's in-memory queue is fed from
  `reduce`'s output for the deliveries it reads today, until #815 removes that queue.
- Point `mintswarm-server state-sync <issue>…` at planning one `reconcile` per issue.
- Update `docs/architecture/item-dag.md`.

#### Non-goals

- Removing `state_sync/queue.rs`, `state_sync/evaluate.rs`'s tracker read, or the approvals path on
  the queue (#815).
- The sweep (`sweep`).
- Changing `KEEPER_SUBSCRIBED`, which already lists the three events.

#### Acceptance criteria

1. `reduce` names the issue for each `issues` action listed in design §5.1 (opened, edited, labeled, unlabeled, typed, untyped, closed, reopened, deleted, transferred).
2. `reduce` names the blocked issue for each `issue_dependencies` action, and also the blocker when the blocker is in the project's repository.
3. `reduce` names the child for each `sub_issues` action (sub_issue_added, sub_issue_removed, parent_issue_added, parent_issue_removed).
4. The watch normaliser yields a subject for `sub_issues` deliveries; a test with a recorded `sub_issues` payload shows it.
5. A delivery for an untrusted issue still plans a `reconcile` job.
6. Two deliveries for one number before its `reconcile` job is leased leave one job with both causes merged.
7. `mintswarm-server state-sync 12 34` enqueues one `reconcile` job for each of #12 and #34.
8. `crates/core/src/state_sync/trigger.rs` and its reduction no longer exist, and state-sync's in-memory queue is fed from `reduce`'s output; for closed, reopened and `issue_dependencies` deliveries it receives the same issue numbers as before, as the moved trigger tests show.
9. The watch normaliser's subject extraction for every event other than `sub_issues`, and the approvals delivery path, are unchanged; their existing tests pass unmodified.

### replan-rules

#### Problem

`replan` must turn the DAG's row and the queue's state into queue changes, by the eight ordered
rules of design §7.3 and the admission table of §6.3 (WP5, its pure half). It calls #811's entry
and #812's close-drop and re-entry, and uses #800's queue model. So it is blocked by #800, #811
and #812, edited as §9 lists.

#### Suggested approach

- Add `replan(&TrackedItem, &QueueView, grace, now) -> Vec<QueueOp>` in `crates/domain`, as a pure
  function.
- It applies, in order:
  - close-drop;
  - admission and de-admission with the grace;
  - entry or re-entry;
  - `blocked_by` linking before the entry job starts, and B19's note after;
  - `external` `await_closed`;
  - `children` edges for admitted children (B16);
  - the kind-change rule (B13);
  - the `evaluate` upsert on any queue change.
- Table-driven tests cover each rule.

#### Non-goals

- Applying the operations, locking or reading settings (`replan`).
- Successor planning and the projection rule, which the #811 and #813 edits own.
- Planning an item's pipeline jobs beyond calling #811's entry.

#### Acceptance criteria

1. With `admissible` true and `admitted` false on an open item with no queue work item, the result sets `admitted` and enters the item with `prepare` and `release`, with one `blocked_by` edge per open blocker: to the blocker's `release` when it has a work item, otherwise to a planned `external` `await_closed` job.
2. With `admissible` true on a closed item, the result sets `admitted` and enters nothing.
3. With `admissible` false, `admitted` true and `now - inadmissible_since < grace`, the result is only a re-plan of itself with `not_before = inadmissible_since + grace`.
4. With `admissible` false, `admitted` true and the grace elapsed, the result clears `admitted`, drops every own job that is not leased except `release` (each logged as `dropped`), keeps `release` and plans nothing new.
5. With a grace of 0, de-admission happens at the first `replan`.
6. A re-admitted item that still has `release` and no entry job is re-entered with a fresh `prepare`, `blocked_by` edges from the DAG's open blockers, and the existing `release` kept.
7. A reopened, admitted open item whose queue work item has only `release` left is re-entered through #812, with a fresh `prepare` and `blocked_by` edges from its open blockers, keeping `release`.
8. A closed or gone item with live own jobs gets #812's close-drop.
9. An added blocker before the entry job starts yields a `blocked_by` link; after it has started, an `effect` job posting B19's note and no link; a removed blocker's edge is unlinked in both cases.
10. For a number whose queue work item is `external`, a closed or gone row completes `await_closed`, and an open-again row re-plans it.
11. For an admitted parent with a `release`, the result links one `children` edge per admitted child's `release` and unlinks those of children no longer in the DAG's `parent` edges, hand-made sub-issues included.
12. A kind change on an admitted item re-enters it with the new kind while the entry job has not started, and afterwards yields only an `effect` job posting a note.
13. Any result that changes the queue also contains the number's `evaluate` upsert; a result with no queue change contains none.

### replan

#### Problem

M2 needs `replan` to act. The handler must:
- read the row and the queue under `JOB_QUEUE_LOCK_KEY`;
- apply the rules with the grace this instance loaded (§6.2);
- write `admitted`.

This is WP5's handler half. It is blocked by #811, #812, #813 and #815, edited as §9 lists. By the
Order section's choice, successor planning's read of `admitted` lives in #811 and the
`ItemView.admitted` rule and unprojected kinds in #813. This child only calls them.

#### Suggested approach

- Replace M1's complete-only `replan` handler. In one transaction under `JOB_QUEUE_LOCK_KEY`, it:
  - reads the `TrackedItem` and the queue view;
  - calls `replan` with the loaded grace (failing as transient when settings have not loaded);
  - applies the `QueueOp`s through #811's and #812's calls;
  - writes `admitted`;
  - runs the §4.3 deletion rule after de-admission.
- B19's notes go through `report::post_if_changed` as `effect` jobs.
- Update `docs/architecture/item-dag.md`.

#### Non-goals

- Successor planning's read of `admitted` (the #811 edit).
- `ItemView.admitted`, the `none` mapping and the not-projected kinds (the #813 edit).
- The sweep (`sweep`).
- #815's commands, `restart` and `await_merged`.

#### Acceptance criteria

1. An admitted open issue with no queue work item gets `prepare` and `release` on the queue after its `replan` runs, and its row has `admitted` true.
2. Removing the trusted label from an admitted issue whose `prepare` is queued and not leased leaves `prepare` queued until the loaded grace has passed, then deletes it, keeps `release` and clears `admitted`.
3. Removing and re-adding the trusted label within the grace leaves the item's jobs and `admitted` unchanged.
4. On an instance whose admission settings have not loaded, a `replan` that has to apply the grace fails as transient and changes nothing.
5. A de-admitted row that is no longer trusted becomes a stub or is deleted, by the §4.3 rule, in the same transaction.
6. A `replan` for a number writes nothing outside `JOB_QUEUE_LOCK_KEY`; a Postgres test with two instances running `replan` for different numbers ends with both applied.
7. Closing an admitted parent drops its `release` and its `children` edges, and leaves its children admitted.
8. End-to-end check, with #811 and #813 as edited: after de-admission, a leased job of the item completes with no successor planned, and the projection gives `none` for the item.

### sweep

#### Problem

Missed deliveries must still reach the DAG (B4, §5.3, WP6). Today's sweep in
`crates/core/src/state_sync/sweep.rs` and `store.rs` plans state-sync evaluations of trusted
issues only. It never revisits a de-labelled admitted item, or a blocker in a repository that sends
no deliveries (D8). The sweep must also keep its set-back of hand edits (#753 D7, §5.2): a
sweep-cause `reconcile` upserts the number's `evaluate` job. It is blocked by #815, whose sweep the
§9 edit hands over to `reconcile` jobs and whose `evaluate` handler that upsert needs.

#### Suggested approach

- Turn the sweep into the `sweep` plane job (`coalesce_key = sweep:<project>`), planned at plane
  start and on a watch-log gap.
- It plans a `reconcile` job with cause `sweep` for each number in:
  - the union of `queries(trust, since)`;
  - every row with `admitted` or `admissible` set;
  - every stub blocking an admitted open row.
- It also plans a `sweep_commit` job, blocked by them with `pipeline` edges, that stores
  `state_sync_checkpoint.since`.
- Extend `reconcile`'s write transaction: with cause `sweep` and a queue work item for the number,
  it upserts that number's `evaluate` job.
- Delete `crates/core/src/state_sync/sweep.rs` and the sweep part of `store.rs`.
- Update `docs/architecture/state-sync.md` (created if absent) for the split, and
  `docs/architecture/item-dag.md`.

#### Non-goals

- Changing the checkpoint table.
- Changing what `match` means for the listings.
- Reloading trust on a push.

#### Acceptance criteria

1. A sweep plans one `reconcile` job with cause `sweep` for each trusted issue updated since the checkpoint, each row with `admitted` or `admissible` set, and each stub blocking an admitted open row, with no number planned twice.
2. Under `match: any` the listings include each trusted author's issues; under `match: all` they do not list by author alone.
3. An admitted item whose trusted label was removed while no delivery arrived is reconciled by the next sweep and its row gets `admissible` false.
4. A blocker in another repository that closed without a delivery is seen as closed after the next sweep reconciles the blocked row.
5. A `reconcile` with cause `sweep` on a number that has a queue work item upserts that number's `evaluate` job; a `reconcile` with any other cause does not.
6. `state_sync_checkpoint.since` moves only after every `reconcile` of that sweep has completed; with one `reconcile` failed, it stays where it was.
7. A watch-log gap plans a `sweep` job, and two gaps before it is leased leave one job.
8. `crates/core/src/state_sync/sweep.rs` no longer exists.
9. `docs/architecture/state-sync.md` describes the split: the reconciler and sweep in the DAG, the rule and `msw-state` writes in #813 and #815.

## Coverage

#831 has no list of acceptance criteria. The rows are the issue's Goal, Convergence and Scope statements, the maintainer's decisions Q2–Q6, and the #815 criteria that §9 moves here.

| Acceptance criterion of the issue | Covered by |
| --- | --- |
| Items: each issue's type, labels, state and provenance (author, surface) | model, storage, reconcile |
| Relationships: parent and child, and blocked-by edges | model, storage, reconcile, trigger |
| Admission: required labels and trusted provenance (#761's author rule), plus a known kind (B9) | model, settings, reconcile, replan-rules |
| Kept current from webhooks | trigger, reconcile |
| A sweep catches missed deliveries | sweep |
| Stored in the plane's Postgres, no local state, correct with several instances | storage, reconcile, replan, sweep |
| An admitted item has its jobs planned by #811 and queued; the queue stays agnostic to job sources | replan-rules, replan (both call #811's entry) |
| Changes to an admitted item (a blocked-by edge, a closed parent, a removed label) reach the job DAG only through planner jobs | reconcile (the `replan` enqueue, external numbers included), replan-rules, replan |
| What happens on de-admission, with the configured grace | settings, replan-rules, replan; successor planning and the `none` projection by the #811 and #813 edits |
| The interface the planner reads, and the event that tells it an item changed | storage (`TrackedItems`), reconcile (`replan` enqueue) |
| #523's state-sync re-scoped onto this model | trigger (`trigger.rs` retired, one-shot subcommand), reconcile (the tracker read moves here), sweep (`sweep.rs` retired, `state-sync.md`); `evaluate.rs`'s tracker read and trust skip and `rule::open_blockers` retired by the #815 edit |
| Q1 (B11): #753's open children re-scoped | Tracker step before reconcile and replan-rules (see Order); not a child |
| Q2 (B12): per-number service jobs have a nullable `work_item_id` with a CHECK | Tracker step: the #800 and #801 edits; reconcile and replan run as such jobs |
| Q3 (B13): a kind change on an admitted item re-enters before the entry job starts, else a note | replan-rules (kind-change criterion), replan |
| Q4 (B14): the de-admission grace is `pipeline.deadmission_grace_seconds`, default 600 s | settings (key, default, validation, load), replan-rules (grace criteria), replan (loaded grace) |
| Q5 (B15): plane-filed issues are trusted through their parent's owner, SELF-classed authors only | model (owner rule), reconcile (owner resolution criterion) |
| Q6 (B16): hand-made sub-issue changes join or leave the parent's `release` once the child is admitted | trigger (`sub_issues` deliveries), reconcile (`parent` edges), replan-rules (children criterion) |
| #815 AC3, moved here (§9): a late blocker gets an edge before the entry job starts, otherwise a note | replan-rules (added-blocker criterion) |
| #815 AC7, moved here (§9): `sweep_commit` stores `state_sync_checkpoint.since` only after every job its sweep planned has finished | sweep (checkpoint criterion) |

## Order

**Where the shared pieces live.** Each piece design §9 assigns to one of #753's open children stays there, as the tracker step below records. Children here only call these pieces:
- the job kinds (#800, #801);
- successor planning's read of `admitted` (#811);
- `ItemView.admitted` and the not-projected kinds (#813);
- the retirement of `evaluate.rs`'s tracker read (#815);
- tracker-read retries and `not_before` from `retry_after` (#802's `pipeline.retries`).

**First, a tracker step and no child.** Before any child that needs them starts, edit #753's open children as design §9 lists (B11, B12):
- **#815:**
  - its tracker-into-DAG bullets move to `replan`;
  - its sweep plans `reconcile` jobs;
  - AC3 and AC7 move to the `replan-rules` and `sweep` children;
  - it deletes the tracker read and the trust skip in `crates/core/src/state_sync/evaluate.rs`, and `state_sync::rule::open_blockers`, reading the DAG through `TrackedItems` instead;
  - it becomes blocked by `reconcile` and `trigger`. Until #815 removes state-sync's in-memory queue, `trigger` feeds that queue from `reduce`, and #815's `evaluate` must not read a DAG that deliveries do not yet update.
- **#811:**
  - entry is called from `replan`;
  - successor planning reads `admitted` and plans nothing for a de-admitted item;
  - its blocked-by #831 is replaced by blocked-by `storage`, the one child of #831 it needs.
- **#812:** close-drop and re-entry are called from `replan`.
- **#813:**
  - `ItemView` gains `admitted`, and its first rule maps a de-admitted item to `none`;
  - `reconcile` and `replan` are listed as not projected;
  - it becomes blocked by `storage`.
- **#800 and #801:**
  - `reconcile` and `replan` join `JobKind` and `job/v1`;
  - `jobs.work_item_id` may be NULL, with a CHECK that ties NULL to a service kind;
  - #801's lock-wait measurement includes a burst of `reconcile` commits (design §11).
- **#523:** it becomes blocked by `trigger` and `reconcile` as well as #815.

The tracker-step edits that go beyond design §9's list need the maintainer's confirmation together with this decomposition's approval:
- the #815 deletions in `evaluate.rs` and `rule.rs`;
- #811's swap of #831 for `storage`;
- #813 ← `storage`;
- #815 ← `reconcile` and `trigger`;
- #801's lock-wait burst.

**M1, the DAG is kept current.**
1. `model` first.
2. Then `settings` and `storage` in parallel. `storage` also waits for #801.
3. `reconcile` after both. It also waits for #802 and the edited #800 and #801.
4. `trigger` last.

**M2, admission drives work.**
- `replan-rules` can start as soon as `model` and the edited #800, #811 and #812 are in, in parallel with M1.
- `replan` follows `replan-rules`, `reconcile` and `settings`, and waits for the edited #811, #812, #813 and #815.
- `sweep` follows `reconcile` and #815, in parallel with `replan-rules` and `replan`.

**No cycle.** The existing blocked-by edges are:
- #800 ← #799, #801 ← #800, #802 ← #801;
- #811 ← #800, #802, #831;
- #812 ← #811, #813 ← #811;
- #815 ← #802, #807, #812, #813, #814.

The new edges are #811 ← `storage`, #813 ← `storage` and #815 ← `reconcile` and `trigger`:
- `storage` waits only on `model` and #801.
- `reconcile` waits only on `settings`, `storage`, #800, #801 and #802.
- `trigger` waits only on `reconcile`.
- None of those waits on #811, #812, #813 or #815, so the new edges close no loop.
- #811's edge to #831 is the one that would close a loop: `replan-rules` and `replan` wait on #811, and #831 is done only when its children are. The #811 edit replaces that edge with `storage`.
