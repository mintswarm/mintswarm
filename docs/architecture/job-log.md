# Job log

The job log is the control plane's append-only log of job events, from runners and from the plane itself. One UUIDv7 sequence orders it across the whole log, in commit order. A runner's events are deduplicated on their outbox position, every stored event is notified on `msw_job_log`, and each attempt's events are folded into one summary row 90 days after its newest one. This document describes its tables, the sequencing, the `append_in` contract, dedupe, the acknowledgement watermark, the notification and the retention. The design is §5.3 of [#155](https://github.com/mintswarm/mintswarm/issues/155).

## Where it lives

- [`crates/core/src/job_log.rs`](../../crates/core/src/job_log.rs): `PgJobLog`, the store in Postgres, with every SQL text it sends, `NewEvent`, `Source`, `Appended`, `Pruned`, `Notification` and `PgJobLogError`.
- [`crates/core/src/executor/prune.rs`](../../crates/core/src/executor/prune.rs): the `prune_job_log` handler and `JOB_LOG_RETENTION`.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261203193607_plane.up.sql`, whose `jobs_service_kind` and `jobs_scope` CHECKs on `jobs` admit `prune_job_log`, a job with neither a work item nor a project.
- [`crates/core/tests/job_log_pg.rs`](../../crates/core/tests/job_log_pg.rs): the Postgres tests.

## The tables

- **`job_log`**, one row per event:
  - `item_seq`, a UUIDv7, the primary key and the event's place in the log;
  - `job_id`, the job queue's `jobs.id`, with no foreign key, since the log outlives the job;
  - `project_id`, `issue`, `attempt` (never empty) and `lease_epoch`, each optional;
  - `runner_id`, `outbox_epoch` and `runner_seq` (from 1), the runner's outbox position, all three set for a runner's event and none for a plane event, unique together;
  - `at`, when the source says the event happened; `recorded_at`, the plane's `statement_timestamp()` at the insert; `kind`; and `body`, the bytes as received.
- **`job_log_head`**, one seeded row holding the newest `item_seq` ever given, null before the first. It is never pruned.
- **`job_log_acks`**, per `runner_id` and `outbox_epoch`, `acked_seq`: the acknowledgement watermark.
- **`job_log_summaries`**, one row per folded (`job_id`, `attempt`), unique on `job_id` and `coalesce(attempt, '')`: `events`, `kinds` (the count of each kind, as a JSON object), the first and last `item_seq` and `recorded_at` among the folded events, `project_id`, `issue` and `folded_at`.

## Sequencing

Every append locks `job_log_head` `FOR UPDATE`, takes the id after the head's (a fresh UUIDv7, or the value just after the head's when the fresh one does not sort after it), inserts and advances the head in the same transaction. A second appender waits on the row until the first commits, then reads the advanced head and gets a later id, so `item_seq` order is commit order. A reader orders and resumes by `item_seq` alone; `recorded_at` drives only retention. A rolled-back append leaves the head as it was, and since the head is never pruned, the sequence stays monotonic after retention empties the log.

The one row serialises every append in the plane: the price of one commit-ordered sequence. The lock is taken last, so it is held only from the append to the commit.

## The `append_in` contract

`PgJobLog::append_in(tx, event)` appends in the caller's transaction:

1. `tx` must be READ COMMITTED. The first statement reads `transaction_isolation` and returns `PgJobLogError::Isolation` for any other level, without writing: under REPEATABLE READ the head lock would fail whenever another append committed first, and the duplicate check would read a stale snapshot.
2. A `runner_seq`, `issue` or `lease_epoch` above `i64::MAX`, and an empty attempt, return `PgJobLogError::OutOfRange` before any statement runs.
3. The head lock is the last lock `tx` takes. A caller that also takes the job queue's advisory lock takes that one first, then calls `append_in`, and takes no further lock before it commits. The lock order is therefore always queue lock, then head row, and neither can deadlock against the other. Only the isolation level is enforced in code.
4. Commit or rollback is the caller's.

`PgJobLog::append` runs `append_in` in a READ COMMITTED transaction of its own, with a local `lock_timeout` (5 s by default), and commits it.

`PgJobLog::mark_handled_in(tx, runner_id, outbox_epoch, runner_seq)` records a runner's event that gets no row (fenced, ignored or runner-level). It has the same isolation check, conversion and lock rule, takes the head lock, and only moves the watermark.

## Dedupe

The insert is `ON CONFLICT (runner_id, outbox_epoch, runner_seq) DO NOTHING`. Under the head lock no other append is in flight, so the check sees only committed rows. A conflict reads the stored row's `item_seq` and reports `Appended::Duplicate`: nothing is written, the head is left alone and nothing is notified. A plane event has no position and is never deduplicated. A new `outbox_epoch` starts a new set of positions.

## The acknowledgement watermark

`acked_seq` is the highest `runner_seq` of a runner's outbox epoch below which every seq is committed. For a runner's event, stored or duplicate, and for `mark_handled_in`, one conditional upsert moves it to the event's seq only when that is the next one: a missing row counts as 0, so a row is inserted only for seq 1, and an existing row moves only from seq − 1. It runs in the applying transaction, so the watermark moves only when that transaction commits and never covers a rolled-back event; every caller holds the head lock, so watermark writes are serialised too. A seq that rolled back leaves a gap the watermark does not pass; the runner resending from its last acknowledgement closes it, as a duplicate moves the watermark like a new event. `PgJobLog::acked_seq(runner_id, outbox_epoch)` reads the committed watermark, `None` for nothing acknowledged.

## The notification

A stored event runs `pg_notify('msw_job_log', '<job_id>:<item_seq>')` in the appending transaction: the decimal job id and the hyphenated `item_seq`, read back by `Notification::parse`. Postgres delivers it only when the transaction commits, in commit order, and drops it on rollback. A duplicate sends nothing.

## Retention

The plane-wide `prune_job_log` job runs every `PRUNE_INTERVAL` (one day), as a repeating job of the [plane executor](job-queue.md#the-plane-executor). Its handler reads the plane's clock and calls `PgJobLog::prune(now, JOB_LOG_RETENTION)`, 90 days, and completes with a usage of `{"deleted": …, "summaries": …}`.

`prune` is one statement. It finds each (`job_id`, `attempt`) whose newest event was recorded before the cut, deletes those events, and folds exactly the deleted rows into the group's `job_log_summaries` row: inserted, or merged into an earlier one by adding `events`, adding `kinds` per key, and widening the first and last `item_seq` and `recorded_at`. Folding whole attempts keeps each attempt either in the log or in its summary. Nothing is deleted without being counted: an append committed after the statement's snapshot is neither deleted nor counted, and a later run merges it into the same row. `attempt` is never empty, so the `coalesce(attempt, '')` key never merges an attempt-less group with another. The head, the watermarks, the job queue's tables and every other table are untouched.

A runner resending a position whose row was already pruned would store it again; a runner prunes acknowledged items long before 90 days, and the watermark row is never pruned.

## Decisions

- One table, `job_log`, named apart from the watch log, with `NOTIFY msw_job_log` and `job_log_summaries`: [#231](https://github.com/mintswarm/mintswarm/issues/231).
- `item_seq` is a UUIDv7 sequenced across the whole log, not per job or per work item: [#231, maintainer decision of 2026-12-03](https://github.com/mintswarm/mintswarm/issues/231#issuecomment-7372233524).
- The 90-day retention folded into summaries: design §5.3 of [#155](https://github.com/mintswarm/mintswarm/issues/155).
