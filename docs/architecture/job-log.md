# Job log

The job log is the control plane's single append-only history log: every event about a job or a runner, from runners' outboxes and from the plane itself. One UUIDv7 sequence orders it across the whole log, in commit order. A runner's events are deduplicated on their outbox position, every stored event is notified on `msw_job_log`, and each attempt's events are folded into one summary row 90 days after its newest one; a runner's own events are kept. This document describes its tables, the subjects of its rows, the sequencing, the `append_in` contract and the batch append of the interaction rows, dedupe, the acknowledgement watermark, the notification, the job-log follower, the retention and the records an observer puts. The design is §5.3 of [#155](https://github.com/mintswarm/mintswarm/issues/155). Facts live apart from the job log, in the plane's [facts table](metrics.md#the-planes-facts-table): neither the log's retention nor its head touches them.

## Where it lives

- [`crates/core/src/job_log.rs`](../../crates/core/src/job_log.rs): `PgJobLog`, the store in Postgres, with every SQL text it sends, `NewEvent`, `Source`, `Appended`, `Pruned`, `Notification`, `LoggedEvent` and `PgJobLogError`. `PgJobLog::events` reads a job's events of one kind back, in `item_seq` order.
- [`crates/core/src/executor/prune.rs`](../../crates/core/src/executor/prune.rs): the `prune_job_log` handler and `JOB_LOG_RETENTION`.
- [`crates/core/src/watch/job_log_follower.rs`](../../crates/core/src/watch/job_log_follower.rs): the [job-log follower](#the-job-log-follower), with every SQL text it sends.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261203193607_plane.up.sql`, whose `jobs_service_kind` and `jobs_scope` CHECKs on `jobs` admit `JOB_KIND_PRUNE_JOB_LOG`, as `20261205104047_job_kind_names` names it, a job with neither a work item nor a project. The migration `20261203221632_runner_registry` makes `job_id` optional and adds the subject CHECK. The migration `20261204014144_runner_service` adds `runner_job` with its index, and the `records` table. The migration `20261216104722_job_log_follower` adds the follower's checkpoint.
- [`crates/core/src/runner_link/ingest.rs`](../../crates/core/src/runner_link/ingest.rs): observe-mode ingest, which appends an observer's events and writes its records ([runner-protocol.md](runner-protocol.md#events-and-acknowledgement)).
- [`crates/core/src/registry.rs`](../../crates/core/src/registry.rs): the runner registry, which appends the plane's runner events ([runner-registry.md](runner-registry.md)).
- [`crates/core/tests/job_log_pg.rs`](../../crates/core/tests/job_log_pg.rs): the Postgres tests, including the `priority_changed` read-back by job and kind. The tests of an append in the caller's transaction are inside the crate, in [`crates/core/src/job_log/in_tx_test.rs`](../../crates/core/src/job_log/in_tx_test.rs), and those of the answer limit in [`crates/core/src/job_log/unanswered_test.rs`](../../crates/core/src/job_log/unanswered_test.rs).

## The tables

- **`job_log`**, one row per event:
  - `item_seq`, a UUIDv7, the primary key and the event's place in the log;
  - `job_id`, the job queue's `jobs.id`, with no foreign key, since the log outlives the job; null for a runner-level event;
  - `project_id`, `issue`, `attempt` (never empty) and `lease_epoch`, each optional;
  - `runner_job`, the runner's own job id for an observed event, which has no plane job; optional, never empty;
  - `runner_id`, the runner the event comes from or is about;
  - `outbox_epoch` and `runner_seq` (from 1), with `runner_id` the runner's outbox position: both set, with the runner, for a runner's event, and neither for a plane event; unique together;
  - the CHECK `job_log_subject`: a row names a job, a runner or both;
  - `at`, when the source says the event happened; `recorded_at`, the plane's `statement_timestamp()` at the insert; `kind`; and `body`, the bytes as received.
- **`job_log_head`**, one seeded row holding the newest `item_seq` ever given, null before the first. It is never pruned.
- **`job_log_acks`**, per `runner_id` and `outbox_epoch`, `acked_seq`: the acknowledgement watermark.
- **`job_log_follower`**, one seeded row holding the checkpoint of the [job-log follower](#the-job-log-follower): the `item_seq` of the last row it passed, null before the first.
- **`records`**, one row per record ([Records](#records)).
- **`job_log_summaries`**, one row per folded (`job_id`, `attempt`), unique on `job_id` and `coalesce(attempt, '')`: `events`, `kinds` (the count of each kind, as a JSON object), the first and last `item_seq` and `recorded_at` among the folded events, `project_id`, `issue` and `folded_at`.

## Subjects

Every row is about a job, a runner or both:

- **A job event** names its job: a runner's event about an attempt, or a plane event about a job, such as `field_map_drift`, which the [field maps](field-maps.md#findings-and-fallback) append for a new drift finding, with the job that read or wrote the field as subject. Another is `priority_changed`, with the job, its level before and after and the level's source (`crates/core/src/priority.rs`). The job queue writes four more itself, with an interaction's job, its record's project and issue, no body and no `at`:
  - `interaction_opened`, when an interaction is inserted with its [record](job-queue.md#interaction-records);
  - `interaction_unblocked`, when a deletion or `unlink` removed the last blocker of an interaction that was open before the transaction and still is when it ends, a held one included. One that another job blocks by then gives none;
  - `interaction_changed`, when the content of an open interaction is replaced, as a [notice](job-queue.md#notices)'s is when its key is raised again with other content;
  - `interaction_ended`, when its outcome is written, whatever the ending.

  A `capacity` job has no record, so it gives none of the four.
- **A runner-level event from an outbox** names its runner and its outbox position and no job, such as a change of the runner's state. It is stored, deduplicated and acknowledged like any runner event.
- **An observed event** is an observer's outbox event. The plane has no job for it, so it is a runner-level row with the runner's own job id in `runner_job`, never folded. Its attempt and lease epoch are stored as given.
- **A plane event about a runner** names the runner and no job or position. The [runner registry](runner-registry.md) appends `runner_registered` at registration, `capabilities_changed` when a `Hello`'s capabilities differ from the latest stored ones, `runner_revoked` when it revokes a runner, and `runner_removed` for each runner the cleanup deletes.

`NewEvent.job_id` is optional, and `Source::Plane { runner }` names the runner a plane event is about. An event that names neither a job nor a runner is refused with `PgJobLogError::NoSubject` before any statement runs; the CHECK is the backstop. `job_log_runner`, a partial index on `(runner_id, item_seq)` of the rows with no job, reads a runner's history. `job_log_runner_job`, a partial index on `(runner_id, runner_job, item_seq)` of the rows with a `runner_job`, reads an observed job's events.

## Sequencing

Every append locks `job_log_head` `FOR UPDATE`, takes the id after the head's (a fresh UUIDv7, or the value just after the head's when the fresh one does not sort after it), inserts and advances the head in the same transaction. A second appender waits on the row until the first commits, then reads the advanced head and gets a later id, so `item_seq` order is commit order. A reader orders and resumes by `item_seq` alone; `recorded_at` drives only retention. A rolled-back append leaves the head as it was, and since the head is never pruned, the sequence stays monotonic after retention empties the log.

The one row serialises every append in the plane: the price of one commit-ordered sequence. The lock is taken last, after the facts table's `facts_head` when the transaction appends facts ([rule 3](#the-append_in-contract)), so it is held only from the append to the commit.

## The `append_in` contract

`PgJobLog::append_in(tx, event)` is crate-internal and appends in the caller's transaction, a [`LimitedTx`](job-queue.md#the-postgres-store):

1. `tx` must be READ COMMITTED. The first statement reads `transaction_isolation` and returns `PgJobLogError::Isolation` for any other level, without writing: under REPEATABLE READ the head lock would fail whenever another append committed first, and the duplicate check would read a stale snapshot.
2. A `runner_seq`, `issue` or `lease_epoch` above `i64::MAX`, and an empty attempt or `runner_job`, return `PgJobLogError::OutOfRange`, and an event with neither a job nor a runner `PgJobLogError::NoSubject`, before any statement runs.
3. The job-log head lock is the last lock `tx` takes, and `facts_head` the only one that may come just before it. A transaction takes the job queue's advisory lock and its row locks first. If it appends facts, it does so after every other locking statement and immediately before its first call that takes the job-log head (`append_in`, `append_plane_in`, `mark_handled_in`, or a locked transaction's finish, which calls `append_interactions_in`), with no other lock between them. It takes no further lock before it commits. The lock order is therefore the queue lock and any row locks, then `facts_head`, then the job-log head. Only the isolation level is enforced in code. The job queue's appenders of facts are `PgJobQueue::complete_with_facts` and `PgJobQueue::fail_with_facts`, which append a plane job's facts as the last statement of the locked transaction's body, after `end_leased_in` and `continue_in`, or `fail_in` and its withdrawal of the attempt's assumptions, and before the finish appends the interaction rows.
4. Commit or rollback is the caller's.

`PgJobLog::append` runs `append_in` in a READ COMMITTED transaction of its own, a `LimitedTx` with a local `lock_timeout` (5 s by default), and commits it.

`PgJobLog::mark_handled_in(tx, runner_id, outbox_epoch, runner_seq)`, crate-internal too and on a `LimitedTx`, records a runner's event that gets no row (fenced or ignored). It has the same isolation check, conversion and lock rule ([rule 3](#the-append_in-contract)), takes the head lock, and only moves the watermark.

### The answer limit

Every call of `PgJobLog` waits for each of the server's answers no longer than its lock wait and the queue's [answer margin](job-queue.md#the-postgres-store), 25 s by default: each statement and the commit of `append`, and the single statements of `acked_seq` and `events`. A missing answer is `PgJobLogError::Unanswered`, and the connection is closed, never returned to the pool.

- **An unanswered commit.** When the commit of `append` gets no answer, the error's `may_have_committed()` is true: the event may be stored. A caller that appends again stores a runner's event once, deduplicated by its outbox position; a plane event has no position, so it would be stored twice. The [priority pass](job-queue.md#the-postgres-store) and the `pin` handler's `pin_failed` event say so in their warnings, and the priority pass appends no more events after an append with no answer.
- **The prune.** `prune` waits the [longer limit](job-queue.md#the-postgres-store) for its one statement. It commits by itself, so its missing answer may have committed.

### The batch append

`append_interactions_in` is crate-internal and has one caller, the `finish` of a [locked transaction of the job queue](job-queue.md#the-postgres-store), which appends the interaction rows with it just before the commit. The contract is that of `append_in`, the head lock last as [rule 3](#the-append_in-contract) orders it included, with these differences:

- It runs on the connection of a `LockedTx`, which sends its own `BEGIN` at READ COMMITTED, so no isolation check is sent.
- It locks the head row, makes the ids in Rust, each after the one before, and sends one statement, which stores every row, reads each one's project and issue from `interactions`, moves the head to the last id and notifies each row in `item_seq` order. The head row is therefore locked for two round trips, however many rows there are. Both statements are prepared before the lock.
- With no rows it sends nothing and leaves the head row alone.

`PgJobLog::append_plane_in(client, events)`, crate-internal too, appends any number of plane events, each with a kind and a body, about one job. Its caller is `PgPins::insert_with`, which appends the [`grant_dropped` events](projects.md#pins) of a pin in the transaction that writes the pins. It appends as `append_interactions_in` does, in one statement after the head lock, and keeps the contract of `append_in`, the isolation check and [rule 3](#the-append_in-contract)'s lock order included.

## Dedupe

The insert is `ON CONFLICT (runner_id, outbox_epoch, runner_seq) DO NOTHING`. Under the head lock no other append is in flight, so the check sees only committed rows. A conflict reads the stored row's `item_seq` and reports `Appended::Duplicate`: nothing is written, the head is left alone and nothing is notified. A plane event has no position and is never deduplicated. A new `outbox_epoch` starts a new set of positions.

## The acknowledgement watermark

`acked_seq` is the highest `runner_seq` of a runner's outbox epoch below which every seq is committed. For a runner's event, stored or duplicate, and for `mark_handled_in`, one conditional upsert moves it to the event's seq only when that is the next one: a missing row counts as 0, so a row is inserted only for seq 1, and an existing row moves only from seq − 1. It runs in the applying transaction, so the watermark moves only when that transaction commits and never covers a rolled-back event; every caller holds the head lock, so watermark writes are serialised too. A seq that rolled back leaves a gap the watermark does not pass; the runner resending from its last acknowledgement closes it, as a duplicate moves the watermark like a new event. `PgJobLog::acked_seq(runner_id, outbox_epoch)` reads the committed watermark, `None` for nothing acknowledged.

## The notification

A stored event runs `pg_notify('msw_job_log', '<job_id>:<item_seq>')` in the appending transaction: the decimal job id and the hyphenated `item_seq`, read back by `Notification::parse`. A runner-level row has no job id, so its payload is `:<item_seq>` and `Notification.job_id` is `None`; a listener reads the row for its runner. Postgres delivers it only when the transaction commits, in commit order, and drops it on rollback. A duplicate sends nothing.

Its consumer is the job-log follower, which takes a notification only as a wakeup and reads the rows after its checkpoint.

## The job-log follower

Every instance runs a `JobLogFollower`, which appends a [`plane.job_changed`](control-api.md#the-watch-stream) event to the plane's watch log for each row that names a plane job. Once the watch log has opened it runs a pass, then one on each `msw_job_log` notification and every `JOB_LOG_TICK` (10 s), the fallback for a lost notification and what tries a failed pass again. While a pass reads a full batch the next follows at once.

A pass, `PgWatchLog::follow_job_log`, is one READ COMMITTED transaction:

1. It locks the checkpoint row `FOR UPDATE`, in a statement of its own, so the next statement's snapshot is taken once the lock is granted.
2. It reads the next rows after the checkpoint in `item_seq` order, at most `JOB_LOG_BATCH` (4), runner-level rows included, each with its job's kind and item: from an interaction's [record](job-queue.md#interaction-records), which names an issue or a pull request and outlives the job, or else from the live job, or else from the job's newest row in the attempt log.
3. It appends the events of the rows that name a job, then moves the checkpoint to the last row read, and commits.

- **Exactly once.** The events and the checkpoint commit together, so a crash repeats a whole batch or none of it, and the follower of a second instance waits on the row and then reads on from there. `item_seq` order is commit order, so no row is skipped. The event's delivery key, `plane.job_changed:<item_seq>`, is a second guard while the first copy is stored.
- **The start.** The migration seeds the checkpoint from `job_log_head`, so only rows stored after it give events.
- **The time.** An event's `at` is the time of its append, never the row's `at` or `recorded_at`: the watch log prunes by `at` a prefix of its ids, so an old time on a new event would take every event before it along.
- **The limit.** A row [folded](#retention) after 90 days is gone, so it gives no event when no follower ran in that time. The attempt log keeps 30 days, so a row older than that whose job is gone can give an event with only the job id. Only this second limit does not apply to an interaction, whose record is kept: a folded row gives no event for an interaction either.
- **Locks.** It takes the checkpoint row, then the watch log's lock, and never the queue's lock or `job_log_head` ([the lock rule](job-queue.md#the-lock-rule)).

## Retention

The plane-wide `prune_job_log` job runs every `PRUNE_INTERVAL` (one day), as a repeating job of the [plane executor](job-queue.md#the-plane-executor). Its handler reads the plane's clock and calls `PgJobLog::prune(now, JOB_LOG_RETENTION)`, 90 days, and completes with a usage of `{"deleted": …, "summaries": …}`.

`prune` is one statement. It finds each (`job_id`, `attempt`) of the rows with a job whose newest event was recorded before the cut, deletes those events, and folds exactly the deleted rows into the group's `job_log_summaries` row: inserted, or merged into an earlier one by adding `events`, adding `kinds` per key, and widening the first and last `item_seq` and `recorded_at`. Folding whole attempts keeps each attempt either in the log or in its summary. Nothing is deleted without being counted: an append committed after the statement's snapshot is neither deleted nor counted, and a later run merges it into the same row. `attempt` is never empty, so the `coalesce(attempt, '')` key never merges an attempt-less group with another. The head, the watermarks, the job queue's tables and every other table are untouched.

Runner-level events, the rows with no job, are never folded: they are kept, so a runner's registration, capability changes and removal survive the deletion of its row. Their retention is a later decision.

A runner resending a position whose row was already pruned would store it again; a runner prunes acknowledged items long before 90 days, and the watermark row is never pruned.

## Records

A record is indexed in `records`, with its bytes kept by their sha256 in the `blobs` table, which `PgBlobs` in [`crates/core/src/blob.rs`](../../crates/core/src/blob.rs) writes. Each row holds:

- `sha256`, referencing `blobs`;
- `job_id`, the plane's job, and `runner_job`, the runner's own job id, each optional;
- `project_id`, `kind` (never empty), `version` (any `uint32`) and `source`, `runner` or `plane`;
- `runner_id`, `outbox_epoch` and `runner_seq`, the runner's outbox position: all three set exactly for a runner's record, and unique together;
- `attempt` and `lease_epoch`, as given;
- `recorded_at`, the plane's `statement_timestamp()` at the insert.

There is no foreign key to `runners` or `job_log`, since records outlive both. `records_runner_job`, an index on `(runner_id, runner_job, kind)`, reads an observed job's records.

Observe-mode ingest writes a record put's row with `ON CONFLICT (runner_id, outbox_epoch, runner_seq) DO NOTHING`, then appends its event, in one transaction, so the row and the event commit or roll back together and a replayed position stores neither again. The record's bindings stay in its bytes.

## Decisions

- One table, `job_log`, named apart from the watch log, with `NOTIFY msw_job_log` and `job_log_summaries`: [#231](https://github.com/mintswarm/mintswarm/issues/231).
- `item_seq` is a UUIDv7 sequenced across the whole log, not per job or per work item: [#231, maintainer decision of 2026-12-03](https://github.com/mintswarm/mintswarm/issues/231#issuecomment-7372233524).
- The 90-day retention folded into summaries: design §5.3 of [#155](https://github.com/mintswarm/mintswarm/issues/155).
- Observed events are runner-level rows with the runner's own job id in `runner_job`, and records are indexed in `records`, written in the same transaction as their event: [#235](https://github.com/mintswarm/mintswarm/issues/235).
- `job_log` is the plane's single history log: `job_id` is optional, each row names a job or a runner, runner-level events get a row in the same sequence as job events, and they are exempt from the fold. `runner_capabilities` stays beside it, so runner selection never searches the log: [#234, maintainer decision on the AC3 event](https://github.com/mintswarm/mintswarm/issues/234).
