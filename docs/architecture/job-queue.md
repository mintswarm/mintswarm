# Job queue

The job queue is a live-only DAG of jobs: what the control plane does itself, what it hands to a runner, what waits for a person and what waits for a fact on the tracker. This document describes its model, the rules that decide readiness, leases, fences and retries, and the contract every store of the queue keeps. The design is in [#753](https://github.com/mintswarm/mintswarm/issues/753).

## Where it lives

- [`crates/domain/src/job.rs`](../../crates/domain/src/job.rs): the vocabulary, `WorkItemKind`, `JobKind`, `InteractionKind`, `Executor`, `JobStatus` and `BlockReason`.
- [`crates/domain/src/job/table.rs`](../../crates/domain/src/job/table.rs) and [`crates/domain/src/job/planner.rs`](../../crates/domain/src/job/planner.rs): the pipeline table and the planner, which decide what a work item's next jobs are (see [The pipeline table and the planner](#the-pipeline-table-and-the-planner)).
- [`crates/domain/src/queue.rs`](../../crates/domain/src/queue.rs): the queued job (`Job`), the pure rules on it, the retry settings, and the `JobQueue` trait with its value types.
- [`crates/domain/src/assignment.rs`](../../crates/domain/src/assignment.rs): the assigner pass's pure rules, `fits`, `misfit`, `score` and `decide`, over `Requirements`, `RunnerPresence` and `Candidate` (see [Assignment](#assignment)).
- [`api/proto/mintswarm/job/v1/job.proto`](../../api/proto/mintswarm/job/v1/job.proto): the same vocabulary in `job/v1`, the one both stores share. `crates/proto/tests/job_v1.rs` checks that every domain value has its counterpart.
- [`crates/core/src/queue/`](../../crates/core/src/queue/): `PgJobQueue`, the plane's store in Postgres, with every SQL text it sends in `sql.rs`; its tables come from the migration `crates/core/migrations/mintswarm/migrations/20261201000000_job_queue.up.sql`, widened for plane-wide jobs by `20261203000000_plane_jobs.up.sql` and for the GitHub status poll by `20261204000000_github_status.up.sql`, which also creates the poll's `github_status_components` and `github_outages` tables, and with the runners' `project_id` and `mode` by `20261208000000_runner_presence.up.sql`. The runner presence writes are in `queue/presence.rs`.
- [`crates/core/src/assigner.rs`](../../crates/core/src/assigner.rs) and [`crates/core/src/runner_link.rs`](../../crates/core/src/runner_link.rs): the `Assigner` loop every instance runs, and `RunnerLink`, which answers a runner's `Hello`, `Claim` and `Heartbeat`.
- [`crates/core/src/executor.rs`](../../crates/core/src/executor.rs): `PlaneExecutor`, the per-instance loop that runs `plane` jobs, with the `LISTEN` connection in `executor/listen.rs`, the `prune_attempts` handler in `executor/prune.rs` and the `github_status_poll` handler in `executor/github_status.rs`, over the GitHub status store in [`crates/core/src/github_status.rs`](../../crates/core/src/github_status.rs) and the status-page client in `crates/github/src/status_page.rs`.
- [`crates/config/src/schema.rs`](../../crates/config/src/schema.rs): `pipeline.retries`, parsed and resolved into `Retries` and `RetrySettings`.

`JobState` in `job.rs` is the `job/v1` vocabulary the pipeline table's base rows were written in, where one value says where a whole work item stands. The table is keyed by job and interaction kinds instead; `JobState` stays as vocabulary.

## Work items and jobs

- **A work item** is one tracker issue the factory works on. Its `WorkItemKind` is `design`, `plan` or `implementation`, from the issue type, or `external` for a blocker outside the factory: an untrusted, hand-worked or foreign issue, which holds one `await_closed` job and is never projected.
- **A job** is one unit of the pipeline model: a stage run, a step, a landing step, a service step, or a wait. It belongs to one work item, except a service job, which has none: a `reconcile`, `replan` or `sweep` job carries its project, and for `reconcile` and `replan` its tracker number, instead, and the plane-wide `prune_attempts` and `github_status_poll` jobs have no project either (`queue::JobScope::Service` and `queue::JobScope::Plane`). Its kind is a `JobKind`, or an `InteractionKind` for an interaction job; both are stored in one `kind` column, and the two name sets are disjoint. `queue::Kind` holds either.
- **An interaction job** waits for a person: an answer, an approval, a PR review, external steps, an escalation, a cancelled job's decision, or an empty runner pool (`capacity`). The UI, an MCP session or a tracker command completes it, and the first answer wins. The open interaction jobs are the attention list.
- **The executor.** Each job has exactly one `Executor`:

  | `executor` | Who takes it | Lease |
  | --- | --- | --- |
  | `plane` | any plane instance | yes |
  | `runner` | the runner the plane assigned it to; `requirements` holds the capability filters | yes |
  | `interactive` | the UI, an MCP session or a tracker command | no |
  | `external` | an observed fact, such as an issue closed or a PR merged | no |

- **The status.** A job's stored `JobStatus` is `open`, `leased`, `failed` or `cancelled`. A finished job has none, because it is deleted. `failed` and `cancelled` are not terminal: the job stays and keeps blocking, until it is retried or a person decides.

## Edge reasons

A blocking edge says that one job (the blocked) waits on another (the blocker). Each edge has a `BlockReason`:

| `reason` | Meaning |
| --- | --- |
| `pipeline` | Order inside one work item, including a work item's `release` waiting on every other job of its own, except the post-release jobs planned as it completes, and an `evaluate` waiting on the `interpret` jobs of its number. When the finished job that stays, and is blocked, is the release job itself, its interaction blocks it with an `interaction` edge instead; an interaction whose blocked job does not remain keeps its `pipeline` edge |
| `blocked_by` | A tracker dependency: this item's entry job waits on the blocker item's `release` |
| `children` | A decomposed parent's `release` waits on each child's `release` |
| `landing_order` | A PR's `land` waits on the `land` ranked before it on the same work branch |
| `interaction` | A suspended or waiting job waits on an interaction job |
| `capacity` | A runner job waits on the empty-pool interaction job raised for it |

Edges never form a cycle: a store refuses an edge that would close one.

## The pipeline table and the planner

The pipeline table (`crates/domain/src/job/table.rs`) decides what comes next for a work item, and the planner (`crates/domain/src/job/planner.rs`) turns its decision into jobs and edges. The planner is pure: `planner::plan` reads a `PlanInput` and returns a `Planned` value, which a store writes in the locked transaction that completes the finished job, so `release` is never unblocked early. The store does not call the planner yet.

- **The key.** Each row is keyed by the finished job's `queue::Kind` (a job kind or an interaction kind), `running`, an `Event` and a `Guard`. `running` is true for an outcome of a running stage or step, and false for an event that finds the job waiting: a waiting `prepare` is taken on `dispatch`, a waiting `release` completes on `children_done`, and both have `cancel` rows of their own. The base rows were written in `JobState`; each state maps to one (kind, `running`) pair, and `crates/domain/tests/fixtures/job-table/base-rows.tsv` holds them as they were, which `crates/domain/tests/job_loop.rs` checks the table against.
- **The targets.** A row's `Target` is one of:
  - `Job(kind)` or `CurrentStep` (`implement` or `address`, the step that produced the change): a new job, with a `pipeline` edge into `release`;
  - `Interaction(kind)`: a new interaction job, with a `pipeline` edge into `release`. An `answer` also blocks the asking stage job, which stays, with an `interaction` edge, and records its kind in `ItemCounters.resume`. An `escalation`, whose payload holds the cause and the kind to resume, blocks the finished job with an `interaction` edge when the job stays (an attempt outcome or `input_unusable`). When that job is `release` itself, the interaction edge is its only edge into `release`;
  - `Start`: nothing new; the waiting job of the row's own kind is taken. A start row carries no effect;
  - `Retry`: nothing new; the finished job stays, for another attempt or for a decision applied outside a completion, such as a throttle's pause;
  - `Resume`: the job the completed interaction blocked is re-opened. When none remains, a new job of the fallback kind is planned with a `pipeline` edge into `release`: the recorded `ItemCounters.resume` for an `answer`, and the escalation's resume kind for an `escalation`. A resume kind of `release` plans nothing, since the item's release job always remains;
  - on the rows of an `answer` or `escalation`, `Planned.blocked` says what becomes of the job the interaction blocked, when it remains: `Reopen` on a `Resume` row, and `Drop` on every other row but a lifecycle one, such as `replan` or `accept`, whose own target supersedes it; the store deletes a dropped job in the same transaction, so it never runs again beside the new job. The item's release job is never dropped: such a row re-opens it (`Reopen`, with the row's counter write in `Planned.resume`, so `replan` resets its attempts), and the jobs the row plans block it again through their `pipeline` edges;
  - `Release`: nothing new; the item's `release` is left to run. `End`: the item's work is done;
  - `Lifecycle(cancel)` or `Lifecycle(restart)`: named only; the lifecycle work carries them out.

  No row targets its own kind: progress within one kind goes only through `Start`, `Retry` or `Resume`. `merging` became the `await_merged` job, run by an observed fact.
- **The action classes.** `Action::class` sorts the row's actions:
  - job counters (`count_attempt`, `reset_attempts`, `count_gate_round`, `reset_gate_rounds`), written as a `JobCounterWrite` of `Keep`, `Reset` or `Count` per counter;
  - item counters (`start_review_round`, `reset_review_rounds`, `raise_review_cap`, `set_step`, `set_human_round`, `clear_human_round`, `force_plan_approval`, `clear_forced_plan_approval`) and item writes (`pause`, `set_kind_plan`), applied to the work item in `Planned.item`, whose counters are stored in `work_items.counters`;
  - structural (`escalate`, `clear_escalation`, `record_resume`, `clear_resume`), which shape the plan;
  - every other action, which is I/O: one idempotent `effect` plane job each, with payload `{"action": <name>, "args": …}` holding only the action's own inputs, run outside the transaction with the action's record as its commit point. No effect writes an `msw-state` value.
- **The job-counter output.** Each planned job carries its own `JobCounters`: a new job starts with `attempts` 0 and inherits the finished job's `gate_rounds` under the row's write. When the finished job stays, `Planned.kept` holds its counter write; `Planned.resume` names the job to re-open with its write. `continue` and `steer` on an escalation reset both counters of the resumed job.
- **The release job's completion.** An ordinary release job is leased and run, and completes on `released`. The `file_children` row plans `Planned.release_write = CompletesOnUnblock` for a decomposed parent, which the store keeps as the flag `completes_on_unblock` in the payload of the parent's release job. When a release job with the flag becomes ready, the store completes it in the same transaction without an attempt and reports `children_done` for the waiting `release`; it never runs the release step.
- **Post-release jobs.** The rows that fire as `release` completes (the release step's `released` rows, the waiting release's `children_done` row and the `external_steps` interaction's rows) plan post-release jobs: the `external_steps` interaction and the rows' effects. They get no edge into `release`, which is finishing; the item lives until they finish, under the store's rule that a job is deleted with its work item when it was the item's last.
- **The effect edges.** One end of each effect's edges is the item's `release`, the other the row's target job, by the row's target class, in this order:
  - a lifecycle target, which wins over every other class, post-release included: no edges, and `Planned.lifecycle` names the target;
  - a post-release row: no `release` edge; each effect blocks the row's interaction when there is one, and otherwise nothing;
  - `Job`, `CurrentStep`, `Interaction` and `Resume`: each effect blocks `release` and the target job (for `Resume`, the re-opened or newly planned job);
  - `Retry`: each effect blocks `release` and the kept job;
  - `Release` and `End`: each effect blocks only `release`.
- **Entering work.** `planner::enter` plans a work item's entry job `prepare` and its release job, with `release` blocked by `prepare` through a `pipeline` edge.
- **Filing children.** The `file_children` row plans each filed child with its `prepare` and `release`, a `children` edge from the parent's `release` to each child's `release`, and one `blocked_by` edge on each child's `prepare` per filed dependency: a sibling's `release`, or an issue number the store resolves to its work item's `release`.
- **Exhaustion.** `planner::exhausted` plans the escalation of a job whose retries ran out, as `fail` or `expire` reports it: the `attempts_exhausted` row's escalation and effects, or the same actions for a kind with no such row, `release` among them. The escalation blocks the failed job, which stays.
- **Admission.** A work item that is not admitted gets an empty plan.

## Derived predicates

`ready`, `suspended` and `stale` are never stored. They are methods on `queue::Job`, pure functions of the job, `now` and plain inputs, so a store can mirror them in its own query language and stay the only clock.

- **`ready`:** status `open` or `failed`; retries not exhausted; no edge with the job as the blocked one; its work item not paused; and `not_before <= now`.
- **Exhaustion.** A job, `open` or `failed`, whose `attempts` has reached its kind's `max_attempts` is never ready. It becomes ready again only when a person clears its escalation, which resets `attempts`. A lost lease counts against attempts, as `AttemptOutcome::Lost` does, so an expiry can exhaust a job too.
- **`suspended`:** `open`, blocked by an `interaction` edge, and with a last executor to resume on.
- **`stale`:** ready, assigned to a runner, and left untaken by it for longer than the reassignment threshold. The wait runs from the latest of the assignment, the job's last joining the open list (`open_since`) and the end of its retry backoff (`not_before`), so a resumed or re-opened job, or one coming out of a backoff, gives its runner the whole threshold again.

## Leases and fences

- **Grant.** Only an `open` or `failed` job can be granted a lease. The grant sets status `leased`, raises `lease_epoch` by one, sets the lease's holder, attempt and expiry (`now` plus the lease's length), and makes the holder the job's last executor. A holder is a runner id, or `plane:<instance>` for a plane instance.
- **The fence** is `(attempt, lease_epoch)`, the runner protocol's pair (see [Fencing](runner-protocol.md#fencing)). It matches only while the job is `leased` with that attempt and that epoch. **The epoch only grows**, so a fence from an earlier grant never matches after a later one.
- **Renewal** extends a lease whose fence matches and which has not expired. A renewal that matches nothing tells the holder its lease is revoked.
- **Expiry.** A `leased` job whose lease has expired goes back to `open`: the lease is cleared, the last executor is kept, `open_since` becomes now, the epoch is unchanged, and `attempts` grows by one, since the attempt is lost. The attempt log records it with the outcome `lost`. The expiry reports whether that exhausted the job, so its caller raises the escalation as it does after a failure that escalates. A lost lease never unblocks anything, because the job is still there.

## Retries

- **The rule.** A counted failure of a leased job raises `attempts` by one, sets status `failed` and clears the lease. Then, with the job's resolved `Retries`:
  - with `attempts` below `max_attempts`, the job is retried after a backoff of `backoff_seconds * 2^(attempts - 1)`, saturating: `not_before` moves to now plus the backoff;
  - with `attempts` at `max_attempts`, the rule returns escalation instead. The job is not ready from then on. An `escalation` interaction job blocks it, and only a person clears that.
- **The settings.** `RetrySettings` holds the resolved settings: a shared default (`pipeline.retries`) and per-kind overrides (`pipeline.<stage>.retries`). A kind with no override, and every interaction kind, gets the default. `take`'s filter carries them, so a store's ready selection applies the same exhaustion rule as `ready`.
- **`pipeline.retries`** in the repository config holds `max_attempts`, an integer of 1 or more, and `backoff_seconds`, a non-negative integer. Each key it lacks, or the whole block when absent, falls back to `Retries::default()`: `ATTEMPT_CAP` (3) attempts and `DEFAULT_BACKOFF_SECONDS` (30). `RepoConfig::retries` gives the resolved pair and `RepoConfig::retry_settings` the settings with it as the default and no overrides yet, so it applies to every job kind. `RetrySettings::default()` is `Retries::default()` for every kind. The plane executor runs under `RetrySettings::default()` until project-scoped plane jobs load their project's settings. `GATE_ROUND_CAP` stays a constant.

## The lock rule

Every insert, update or delete of work items, jobs or edges runs in one transaction under the queue's one transaction-scoped advisory lock, taken as its first statement and released on commit or rollback. Lease renewal is the one exception: it takes no lock, and a grant that raises the epoch under the lock makes a racing renewal match nothing. No tracker, git or runner call runs under the lock: a transaction reads what it needs, decides with a pure rule of `crates/domain`, and writes.

## The live-only rule

The queue holds live work only, never history.

- A finished job is deleted, and its edges go with it.
- **Absent means not blocking.** A job that is not in the queue blocks nothing; every blocker was planned, so absence always means finished.
- Failed and cancelled jobs stay in the queue and keep blocking, until they are retried or a person decides.
- Attempt history goes to the attempt log outside the queue, which is never read for readiness.

A job's work item is optional, for the service jobs that have none (`queue::Kind::may_lack_work_item`): `reconcile`, `replan` and `sweep`, and the plane-wide `prune_attempts` and `github_status_poll` (`queue::Kind::plane_wide`), so a store's work-item reference is nullable.

The attempt log is append-only and pruned by age: the `prune_attempts` job deletes every row whose attempt ended more than `ATTEMPT_LOG_RETENTION` (30 days) before the plane's clock.

## The `JobQueue` contract

`JobQueue` declares the storage primitives only. Each returns a `Future` that is `Send`, with the store's own `Error`, and each keeps the lock and live-only rules above:

| Primitive | What it does |
| --- | --- |
| `insert` | Inserts jobs and edges in one transaction, creating a job's work item when its project and number have none. A new job's `delay` is how long after the store's clock reads at insert it becomes takeable. Edges may name the same call's new jobs by index. Refuses cycles |
| `coalesce` | Plans a job under its `coalesce_key`, so at most one job holds the key. A free key inserts the job. Otherwise the merge rule applies to the job that holds it: an `open` or `failed` one has the new payload merged into its own, key by key, the new values winning; a `leased` one is merged too and gets `rerun`, so it runs once more when its attempt completes; a `cancelled` one is left unchanged, since a person decides on it. Only the payload merges. Refuses a job with no key, and a key held by another kind |
| `link` | Adds an edge; refuses one that would close a cycle |
| `unlink` | Removes an edge; a job left with no blocker gets `open_since` set to now |
| `take` | Selects ready jobs of one executor (for runner jobs, those assigned to the runner), of the filter's `kinds` when it names any, by priority and then age in the open list, applying the retry settings, and grants their leases |
| `complete` | Checks the fence, inserts the caller's successor jobs and edges, and ends the job: it re-opens at once when `rerun` is set; otherwise, when the successors carry `repeat_after`, it re-opens with the same id and key, `attempts` reset to 0 so each repeat starts with all its retries, and `not_before` that long after the store's clock; otherwise it is deleted, with its work item when it was the item's last job, and `open_since` is refreshed on jobs left with no blocker. It logs the attempt, all in one transaction, and returns the successors' ids. The successors are written before the job goes, so a job they block, such as `release`, never has a moment with no blocker |
| `fail` | Checks the fence, applies the retry rule, and logs the attempt in the same transaction |
| `renew` | Renews leases by fence, without the lock, and returns the revoked fences |
| `expire` | Takes back every expired lease under the retry settings, logs each lost attempt, and returns each re-opened job with whether it is exhausted |
| `delete` | Deletes jobs with their edges, and every work item left with no job; a job left with no blocker gets `open_since` set to now |
| `log_attempt` | Appends to the attempt log, for the outcomes no other primitive logs, such as `suspended`, `reassigned` and `dropped` |
| `assign` | The assigner pass: assigns ready runner jobs, moves stale assignments and logs each move as `reassigned`, and raises and deletes `capacity` jobs, in one transaction; a pass that decides nothing writes nothing (see [Assignment](#assignment)) |

A fenced write whose fence is not the job's current one changes nothing and returns `Stale`.

## The Postgres store

`PgJobQueue` in `crates/core/src/queue/` keeps the queue in the plane's Postgres, so every plane instance shares it.

- **Tables.** The migration `20261201000000_job_queue` creates:
  - `work_items`, unique by project and number, deleted by the transaction that deletes its last job;
  - `jobs`, with the lease kept on the row (`lease_holder`, `lease_attempt`, `lease_granted_at`, `lease_expires_at`, set exactly while `status` is `leased`) and `lease_epoch`, which only grows;
  - `job_blocks`, the edges, which go with either job by `ON DELETE CASCADE`;
  - `job_attempts`, the attempt log, with no foreign key, since its job may be gone;
  - `runners`, `job_checkpoints` and `checkpoint_files`, the last two deleted with their job. The migration `20261208000000_runner_presence` adds `runners.project_id`, the project a runner registered to, and `runners.mode`, `worker` or `observer`.
- **Jobs with no work item.** `jobs.work_item_id` is nullable, and a CHECK allows a NULL only for the kinds `reconcile`, `replan`, `sweep`, `prune_attempts` and `github_status_poll`. The `jobs_scope` CHECK, added by the migration `20261203000000_plane_jobs` and widened by `20261204000000_github_status`, allows a job a work item or a project, never both, an `issue` only with a project, and neither only for `prune_attempts` and `github_status_poll`, the plane-wide jobs. A `reconcile`, `replan` or `sweep` job keeps its own `project_id`, and its `issue` when it has one. `job_attempts.project_id` is nullable, for the plane-wide jobs' attempts. A job with no work item is never paused.
- **The lock.** Every primitive except `renew` is one READ COMMITTED transaction, a `LockedTx` in `crates/core/src/queue/locked.rs`, which the [work-item DAG](item-dag.md) store opens for its writes too. Its prologue sets a local `lock_timeout` and `idle_in_transaction_session_timeout`; then its first statement that reads or writes is `SELECT pg_advisory_xact_lock(JOB_QUEUE_LOCK_KEY)`, with `JOB_QUEUE_LOCK_KEY = 0x6d73_776d_6a6f_6271` (`mswmjobq`). A wait that runs out fails with a retryable lock error. `log_attempt` takes the lock too. `renew` is one statement on its own, without the lock. `expire` checks the lapse again on each row as it updates it, so a lease that a concurrent `renew` has just renewed is kept, and is neither logged nor returned.
- **The notification.** Every locking transaction sends `NOTIFY msw_jobs` before it commits. An assigner pass that decides nothing rolls back instead, so it wakes no one.
- **One clock.** The Postgres clock is the only clock. Every stamp of `lease_granted_at`, `lease_expires_at`, `not_before`, `open_since`, `assigned_at` and `last_seen`, and every comparison with them, is computed in SQL; the store binds only durations, as `… + make_interval(secs => …)`. A locking transaction reads `statement_timestamp()` once, in the statement right after the lock, keeps that reading as the transaction-local setting `mintswarm.clock`, in whole microseconds since the Unix epoch, and stamps and compares with that one instant, read back as `timestamptz 'epoch'` plus that many microseconds. The reading is kept as a number, not as the timestamp's text, because that text depends on the session's `TimeZone` and `DateStyle` and does not always read back as the same instant. A primitive's stamps are therefore one instant, and a wait for the lock neither shortens a lease nor back-dates a stamp, as `now()`, the transaction's start, would. The lock-free `renew`, expiry probe, assigner probe, presence writes and attempt-log prune read `statement_timestamp()`; the presence writes stamp `last_seen` with it. A window, such as the liveness window or the assignment timeout, is written `<clock> + make_interval(secs => -$n::double precision) < column`, with the bound duration in seconds as an `f64`. A runner-supplied time, `throttled_until` or a budget limit's `resets_at`, is compared only with the clock, in SQL, and read only after it matches the RFC 3339 pattern and `pg_input_is_valid(…, 'timestamptz')` holds, inside a `CASE`, so an unreadable value never fails a statement; `pg_input_is_valid` needs Postgres 16 or later. The prune compares `ended_at`, which is not a stamped column, with a cut-off computed without `make_interval`. `PgJobQueue::plane_time` returns `now()` from a statement on its own, the same clock, the time the plane reports to runners as `HeartbeatAck.plane_time`. Unit tests in `sql.rs` check every statement for a bound time, check which clock each statement reads and that only `plane_time` reads `now()` or another transaction clock, and check that no SQL text is written outside `sql.rs`.
- **Attempt ids** are minted by Postgres, `gen_random_uuid()`, in the statement that grants the lease.
- **Mirrored rules.** The ready selection, the grant, the expiry and the backoff are single SQL statements that mirror `Job::ready`, `Job::grant`, `Job::expire` and `Retries::decide`, with `take` refusing exhausted jobs per kind. The assigner's probe and candidate selection mirror `Job::ready` (with a job's own `capacity` edge left out), `Job::stale`, `assignment::seen_within` and the misfits SQL can see. `crates/core/tests/job_queue_parity_pg.rs` runs shared fixtures through both and requires them to agree, and a unit test prepares every SQL text on a migrated database.

## Assignment

The plane assigns each ready runner job to one runner it picks, and the runner claims only its own assignments (design §8.2 and §8.3 of #753).

- **Runner presence.** The `runners` row of each runner holds its project, mode, latest state (`online`, `draining` or `paused`), free and total workers, load, throttle, kept workers (`suspended_kept`), budget limits, capabilities (harnesses with their models, probes and step kinds), the instance holding its stream and `last_seen`. The instance holding the stream writes it, without the lock, since presence is not queue state: a `Hello` writes the project, mode, workers and capabilities, and a new row starts `online` with every worker free; each `Heartbeat` writes the state, workers, load, throttle, kept workers and budget, so the budget is always the latest heartbeat's. A `Hello` keeps the state, throttle and budget. Each write is one statement that notifies `msw_jobs` only when an input of `fits` changed (state, project, mode, capabilities, throttle or budget) or the runner was not live before, so a steady heartbeat wakes no one. A `throttled_until` that does not read is stored as throttled until a heartbeat with a readable one.
- **Requirements.** A runner job's `requirements` read as `assignment::Requirements`, which refuses unknown keys: an optional `work` (`{"kind": "stage", "stage": …}` or `{"kind": "step", "step": …}`), `harness`, `model` and `probes`. An empty object asks for nothing. Requirements that do not read fit no runner.
- **`fits`.** A runner fits a job when it is live (seen within the liveness window, the lease's length, 60 s), in worker mode, `online`, of the job's project, not throttled, with no budget limit at or above 100 % that has not reset by the plane's clock, and with the capabilities the requirements name: the step kind, a harness for a stage, the named harness, the model on it, and every probe passed. `misfit` names the first reason a live runner does not fit.
- **`score`.** Among the fitting runners, the best is, in order: a kept last executor (the job's `last_executor` is the runner, and the runner lists the job in `suspended_kept`); then more free capacity; then lower load; then the better smoothed success rate on the job's kind, `(successes + 1) / (attempts + 2)` from the attempt log; then the shorter mean success duration; then the lower runner id, so the order is total.
- **The pass.** `JobQueue::assign` first runs a lock-free probe. With nothing to do it stops; otherwise it takes the lock and reads the candidates, each with its staleness and its `capacity` blocker, the live runners with their throttle and budget flags computed against the kept clock, each runner's assignments it could claim now, and the statistics. `assignment::decide` chooses, and the pass writes. A pass that decides nothing rolls back, so it sends no notification.
- **Candidates.** A candidate is a runner job, `open` or `failed`, ready but for its own `capacity` edge, that is unassigned, has a `capacity` blocker, or has an assignment that may move. The probe counts the same jobs. They go by priority, then age in the open list, then id, a numeric id by its value as the store orders it. A runner's free capacity starts at its free workers less its assignments it could claim now, those `take` would grant it (so not blocked, in backoff, in a paused work item or exhausted), goes down with each job the pass gives it, so one pass does not pile every job on one runner, and goes up with each such assignment the pass moves away. A fitting runner with no free worker can still be assigned a job, to claim when it has room.
- **The lifecycle.** `take`, `fail` and `expire` keep `assigned_runner`, and a completed job is deleted. A leased job is never a candidate. A failed job past its backoff, an expired one and a resumed one are candidates again with their assignment kept, and their staleness runs from the latest of `assigned_at`, `open_since` and `not_before`, so a re-opened job gives its runner the whole timeout again.
- **Moves.** An assignment moves to the best other fitting runner, logged in the attempt log as `reassigned` with the old runner as executor and the new runner and the reason in its usage, when:
  - its runner is not live (`unseen`), on the next pass;
  - its runner is live but does not fit (`misfit`). The probe sees a runner that is not `online`, not in worker mode, of another project, throttled or out of budget, so that moves on the next pass. A capability misfit needs the requirements, which the probe does not read: it moves on the next pass something else lets through, and at the latest once the assignment is stale;
  - it is stale under `queue.assignment_timeout` (`timeout`).

  With no other fitting runner, the assignment stays.
- **`capacity` jobs.** A job no runner fits gets exactly one `capacity` interaction job, under the coalesce key `capacity:<job>`, in its work item, at its priority, blocking it with a `capacity` edge; its payload names the job, its requirements and each live runner's misfit. The first pass that finds a fitting runner deletes it and assigns the job. A person may also clear it; the next pass raises it again while no runner fits. Until a runner stream is served, every runner job gets one.
- **Claims.** `RunnerLink::claim` refuses an observer, a draining or paused runner, a throttled one, and one with a budget limit at or above 100 % that has not reset by the plane's clock. Otherwise it takes up to `slots` of the jobs assigned to the runner with `take`, under a lease of the lease's length, and maps each to an `Assignment`: the work from the payload's `work` (`{"kind": "stage" | "step", "job": {…}}`, with the job and attempt ids filled in), and the lease's epoch and expiry in whole seconds of plane time. A job whose payload gives no work fails its attempt as `failed` and is left out. With nothing taken it waits outside the lock, woken by any `msw_jobs` notification on the link's own `LISTEN` connection or every poll, until its claim wait runs out, and answers `NoWork`.
- **Heartbeats.** `RunnerLink::heartbeat` reads the plane's clock, renews every held attempt with `renew`, then writes presence. It answers one lease state per held attempt, `Renewed` until the plane's clock plus the lease, never later than the stored expiry, or `Revoked`, and the plane's clock. No presence field stops the renewal: an unreadable `throttled_until` is listed as unreadable, and a failed presence write is reported in the answer.
- **The loop.** Every instance runs an `Assigner`, which calls `assign` at start, on each `msw_jobs` notification and every `ASSIGN_TICK` (10 s), the fallback that also moves an assignment once its timeout or its runner's liveness runs out.
- **`queue.assignment_timeout`** in `mintswarm.yaml` is whole seconds from 1 to one day, 120 when absent (`DEFAULT_ASSIGNMENT_TIMEOUT`).

## The plane executor

Every plane instance, leader or standby, runs one `PlaneExecutor` (`crates/core/src/executor.rs`). `serve` opens the job queue with `plane::open_job_queue`, which waits until the leader has applied the migrations, and starts the executor with the `prune_attempts` and `github_status_poll` handlers, both as repeating jobs, `RetrySettings::default()` and `Timings::default()`: a 60 s lease renewed every 10 s, a 10 s expiry tick, a 5 s poll and at most four running jobs. Dropping the executor aborts every task, handlers included.

- **Identity.** The executor holds its leases as `plane:<uuid>`, a UUIDv7 minted at start and kept only in memory.
- **The take loop.** Each pass takes up to its free slots of the `plane` jobs whose kinds it has a `PlaneJobHandler` for, so it never takes, and never burns an attempt of, a job it cannot run. A pass runs on a `NOTIFY msw_jobs`, on a finished job, or every poll, the fallback when a notification is lost. The notifications come on a connection of its own (`executor/listen.rs`), opened again a poll after it fails.
- **Running a job.** Each taken job runs in its own task, outside the lock. A handler's `Done` completes the job with its usage and successors; an error or a panic fails it under its kind's `Retries`. A `Stale` answer means another holder owns the job, and is only reported.
- **Renewal and cancellation.** Every renewal interval it renews all its running leases without the lock. A revoked fence aborts its handler at once. A renewal that has not answered within the renewal interval is given up, reported as `timed_out`, and counts as failed, so a hanging call never holds up the next one. On a timer of its own, independent of the renewals, it aborts each job that has gone `lease − renew` without a successful renewal, at that deadline, before any other instance can take it over once its lease lapses, so two instances never run one job at once, even when the renewals hang.
- **The expiry tick.** Every expiry tick, the first a tick after the start, it calls `expire`: a lock-free probe, then the lock and a re-check. It reports each job the lost attempt exhausted; raising the escalation is the planner's.
- **Repeating plane-wide jobs.** `PlaneExecutor::start` takes a list of `RepeatingJob`s, each a plane-wide kind, a coalesce key and an interval: `prune_attempts` under the key `prune_attempts`, every `PRUNE_INTERVAL` (one day), and `github_status_poll` under the key `github_status_poll`, every `github_status.interval` of `mintswarm.yaml` (60 s by default). At start it plans each entry on its own; a duplicate key means another instance has already planned that one, so exactly one of each exists, and one already planned never keeps the other from being planned. Each handler completes with `repeat_after` of its entry's interval, which re-opens the same job for its next run. No escalation can be raised for a plane-wide job, since every interaction belongs to a work item, so when one's retries run out the executor re-opens it with `PgJobQueue::repeat_exhausted`, `attempts` back to 0, its entry's interval later. That statement matches the job exhausted either way: `failed` by its last attempt, or `open` with its retries spent after an expiry took back its lease; it leaves a leased or cancelled job alone, so trying it on every key is safe. The executor asks for it when it fails a repeating job for the last time and after an expiry that exhausted a job, and a task of its own makes the call for every entry, trying again every `poll` until the queue answers. At start it re-opens an exhausted one at once.
- **Attempt-log pruning.** The `prune_attempts` handler deletes the attempt log's rows older than `ATTEMPT_LOG_RETENTION` (30 days).
- **GitHub status poll.** The `github_status_poll` handler watches the GitHub components the plane depends on: Actions, Webhooks, API Requests and Pull Requests. Its steps, in order:
  1. It reads `github_status.endpoint` (GitHub's status page components, `https://www.githubstatus.com/api/v2/components.json`, by default) once, with a 5 s connect and 10 s total timeout and no retry: the next poll is the retry.
  2. On a good read it stores each component's reading: `status`, `since` moved only when the status changes, `last_polled_at`, and `last_poll_ok = true` with `unreachable_since` cleared. A component missing from a good body is flagged alone. An unreachable endpoint (no answer, a timeout or a status other than a success) or an unreadable body (not JSON, or no `components` array) instead sets the unreachable flag on every component: `last_poll_ok = false`, and `unreachable_since` unless already set. The flag never moves `status` or `since` and never opens or closes an outage; readers treat a flagged component as unknown.
  3. Comparing a reading with the stored last known status, it opens an outage record (`began_at`) when a component leaves `operational`, or is first read in another status, and closes the open one (`ended_at`) when it returns to `operational`, whatever unreachable span lies between. Every status other than `operational` counts as not operational, and a partial unique index keeps one open outage per component.

  A good read is written in one transaction: it seeds the missing component rows, locks the four rows `FOR UPDATE` in one bytewise order (`COLLATE "C"`), then reads the clock once as `statement_timestamp()` in its own statement after the lock and stamps every write of the transaction with that reading, as "One clock" describes, so of two instances polling one change exactly one sees the edge, and one that waited on the other's lock stamps later than it. The unreachable flag is written the same way, seed, lock and one clock reading after the lock, then every component flagged, so `last_polled_at` never goes back when an unreachable write waits on a good one. The store reads no `now()` and writes nothing outside Postgres. The handler fails the attempt only when the store write fails, and completes with a usage of `{"reachable": …}`.
