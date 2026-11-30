# Job queue

The job queue is a live-only DAG of jobs: what the control plane does itself, what it hands to a runner, what waits for a person and what waits for a fact on the tracker. This document describes its model, the rules that decide readiness, leases, fences and retries, and the contract every store of the queue keeps. The design is in [#753](https://github.com/mintswarm/mintswarm/issues/753).

## Where it lives

- [`crates/domain/src/job.rs`](../../crates/domain/src/job.rs): the vocabulary, `WorkItemKind`, `JobKind`, `InteractionKind`, `Executor`, `JobStatus` and `BlockReason`.
- [`crates/domain/src/queue.rs`](../../crates/domain/src/queue.rs): the queued job (`Job`), the pure rules on it, the retry settings, and the `JobQueue` trait with its value types.
- [`api/proto/mintswarm/job/v1/job.proto`](../../api/proto/mintswarm/job/v1/job.proto): the same vocabulary in `job/v1`, the one both stores share. `crates/proto/tests/job_v1.rs` checks that every domain value has its counterpart.

`JobState` in `job.rs` is the older job loop's vocabulary, where one value says where a whole work item stands. It sits beside the job DAG's vocabulary until the loop moves onto the queue.

## Work items and jobs

- **A work item** is one tracker issue the factory works on. Its `WorkItemKind` is `design`, `plan` or `implementation`, from the issue type, or `external` for a blocker outside the factory: an untrusted, hand-worked or foreign issue, which holds one `await_closed` job and is never projected.
- **A job** is one unit of the pipeline model: a stage run, a step, a landing step, a service step, or a wait. It belongs to one work item, except a per-number service job (`reconcile`, `replan`), which has none. Its kind is a `JobKind`, or an `InteractionKind` for an interaction job; both are stored in one `kind` column, and the two name sets are disjoint. `queue::Kind` holds either.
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
| `pipeline` | Order inside one work item, including a work item's `release` waiting on every other job of its own, and an `evaluate` waiting on the `interpret` jobs of its number |
| `blocked_by` | A tracker dependency: this item's entry job waits on the blocker item's `release` |
| `children` | A decomposed parent's `release` waits on each child's `release` |
| `landing_order` | A PR's `land` waits on the `land` ranked before it on the same work branch |
| `interaction` | A suspended or waiting job waits on an interaction job |
| `capacity` | A runner job waits on the empty-pool interaction job raised for it |

Edges never form a cycle: a store refuses an edge that would close one.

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
- **Expiry.** A `leased` job whose lease has expired goes back to `open`: the lease is cleared, the last executor is kept, `open_since` becomes now, the epoch is unchanged, and `attempts` grows by one, since the attempt is lost. The expiry reports whether that exhausted the job, so its caller raises the escalation as it does after a failure that escalates. A lost lease never unblocks anything, because the job is still there.

## Retries

- **The rule.** A counted failure of a leased job raises `attempts` by one, sets status `failed` and clears the lease. Then, with the job's resolved `Retries`:
  - with `attempts` below `max_attempts`, the job is retried after a backoff of `backoff_seconds * 2^(attempts - 1)`, saturating: `not_before` moves to now plus the backoff;
  - with `attempts` at `max_attempts`, the rule returns escalation instead. The job is not ready from then on. An `escalation` interaction job blocks it, and only a person clears that.
- **The settings.** `RetrySettings` holds the resolved settings: a shared default (`pipeline.retries`) and per-kind overrides (`pipeline.<stage>.retries`). A kind with no override, and every interaction kind, gets the default. `take`'s filter carries them, so a store's ready selection applies the same exhaustion rule as `ready`.

## The lock rule

Every insert, update or delete of work items, jobs or edges runs in one transaction under the queue's one transaction-scoped advisory lock, taken as its first statement and released on commit or rollback. Lease renewal is the one exception: it takes no lock, and a grant that raises the epoch under the lock makes a racing renewal match nothing. No tracker, git or runner call runs under the lock: a transaction reads what it needs, decides with a pure rule of `crates/domain`, and writes.

## The live-only rule

The queue holds live work only, never history.

- A finished job is deleted, and its edges go with it.
- **Absent means not blocking.** A job that is not in the queue blocks nothing; every blocker was planned, so absence always means finished.
- Failed and cancelled jobs stay in the queue and keep blocking, until they are retried or a person decides.
- Attempt history goes to the attempt log outside the queue, which is never read for readiness.

A job's work item is optional, for the per-number service jobs that have none, so a store's work-item reference is nullable.

## The `JobQueue` contract

`JobQueue` declares the storage primitives only. Each returns a `Future` that is `Send`, with the store's own `Error`, and each keeps the lock and live-only rules above:

| Primitive | What it does |
| --- | --- |
| `insert` | Inserts jobs and edges in one transaction, creating a job's work item when its project and number have none. Edges may name the same call's new jobs by index. Refuses cycles |
| `link` | Adds an edge; refuses one that would close a cycle |
| `unlink` | Removes an edge; a job left with no blocker gets `open_since` set to now |
| `take` | Selects ready jobs of one executor (for runner jobs, those assigned to the runner), by priority and then age in the open list, applying the retry settings, and grants their leases |
| `complete` | Checks the fence, deletes the job, or re-opens it when `rerun` is set, and logs the attempt in the same transaction |
| `fail` | Checks the fence, applies the retry rule, and logs the attempt in the same transaction |
| `renew` | Renews leases by fence, without the lock, and returns the revoked fences |
| `expire` | Takes back every expired lease under the retry settings, logs each lost attempt, and returns each re-opened job with whether it is exhausted |
| `delete` | Deletes jobs with their edges |
| `log_attempt` | Appends to the attempt log, for the outcomes no other primitive logs, such as `suspended`, `reassigned` and `dropped` |

A fenced write whose fence is not the job's current one changes nothing and returns `Stale`.
