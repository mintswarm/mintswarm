# State-sync

State-sync keeps each tracked issue's `msw-state` value in step with what the tracker says of it: its close and its open blockers. It also closes a decomposed parent once its children are done, and reopens it when a child is open again. It runs in `serve`, the process that receives the webhooks, as `evaluate`, `sweep` and `sweep_commit` jobs on the [job queue](job-queue.md#evaluation-jobs), so every plane instance shares the work and none keeps evaluation state in memory. The session sets an issue to `queued` when it picks the issue up and never sets `blocked` or `done`; the plane sets those and releases issues back to `queued`.

The code:

- [`crates/core/src/state_sync.rs`](../../crates/core/src/state_sync.rs) and its modules: the rule (`rule.rs`), one evaluation (`evaluate.rs`), the hand-off and the `evaluate` handler (`queue.rs`), the sweep's checkpoint (`store.rs`) and the blocker notes (`report.rs`). The sweep itself is the work-item DAG's, in [`crates/core/src/item_dag/sweep.rs`](../../crates/core/src/item_dag/sweep.rs) ([item-dag.md](item-dag.md#the-sweep)).
- [`crates/core/src/item_dag/trigger.rs`](../../crates/core/src/item_dag/trigger.rs): the triggers, the delivery reduction shared with the work-item DAG's `reconcile` jobs.
- [`crates/server/src/state_sync.rs`](../../crates/server/src/state_sync.rs): what `serve` builds each project from, the delivery relay, and the `state-sync` subcommand.
- [`crates/core/src/watch/ingest.rs`](../../crates/core/src/watch/ingest.rs): the ingest's hand-off hook.

Approvals and the keeper's evaluations run on the same `evaluate` jobs ([approvals.md](approvals.md)), which `serve` builds with both switched on.

## Triggers

`serve` builds a project's state-sync once its trust loop has read `.mintswarm/config.yaml` at the head of the project's work branch: the same read gives `tracker.ingest`, `tracker.state` and `tracker.actions`. Each delivery the ingest stores for a project, or finds already stored, goes to a bounded relay, never waiting on it, and the relay's task hands it to the project's `StateSync`. The hand-off reduces it with `item_dag::trigger::reduce`, with no tracker call, to the numbers it names, each a `reconcile` target of the [work-item DAG](item-dag.md#reconciliation), some with the entry of an evaluation. Each number with an entry gets **the pair**: its `reconcile` and its `evaluate`, coalesced in one transaction, with the `evaluate` blocked by the `reconcile` through a `BLOCK_REASON_PIPELINE` edge, so the evaluation runs once the number's DAG row is current. A number without one gets its `reconcile` alone. The reductions that give an entry:

- **A close or reopen** (`issues` `closed`, `reopened`) of an issue in the project's repository gives that issue the pair, marked for fan-out: its evaluation first plans an evaluation of each issue it blocks, with the close or reopen as their blocker change, and one of its parent, by the parent's number in the project's repository, with the children mark. The fan-out plans those evaluations alone, with no `reconcile`.
- **A sub-issue change** (`sub_issues` `sub_issue_added`, `sub_issue_removed`, `parent_issue_added`, `parent_issue_removed`) whose parent is in the project's repository gives the parent the pair, with the children mark; the child gets its `reconcile` alone.
- **A dependency change** (`issue_dependencies` `blocked_by_added`, `blocked_by_removed`, `blocking_added`, `blocking_removed`) gives the blocked issue the pair, with the blocker added or removed as its cause; the blocker gets its `reconcile` alone.
- **The pick-up**: a write that sets the issue to `queued`, an `issues` `field_added` delivery whose payload names the state field and the option `queued` in field mode, or a `labeled` delivery of the `queued` label in labels mode, gives the issue the pair. A write by the keeper's own login gives no evaluation, so the plane's own releases to `queued`, and every other field write of the keeper's, plan a `reconcile` alone; the bee's, which are the session's, trigger.

The other `issues` actions the DAG reads (`opened`, `edited`, `labeled`, `unlabeled`, `typed`, `untyped`, `assigned`, `unassigned`, `field_added`, `field_removed`, `deleted`, `transferred`), whoever sent them, and every other side of a `sub_issues` and `issue_dependencies` delivery, plan a `reconcile` of every number they name. Only numbers in the project's repository get an `evaluate`.

A pull request delivery (`pull_request` `opened`, `edited`, `synchronize`, `ready_for_review`, `converted_to_draft`, `review_requested`, `review_request_removed`, `closed`, `reopened`, and `pull_request_review` `submitted`, `dismissed`) of a pull request in one of the project's GitHub code repositories plans its [`reconcile_pull`](item-dag.md#pull-request-reconciliation) at priority 0, beside any `evaluate` approvals give it, with no edge between them. A `check_suite` `completed` or a `push` delivery also plans the `reconcile_pull` of each pull request with an open event listener that the delivery concerns, and of no other ([Pull request reconciliation](item-dag.md#pull-request-reconciliation); planned, [#2413](https://github.com/mintswarm/mintswarm/issues/2413)).

`serve` builds the hand-off for every project with a tracked GitHub repository. A project whose config has no `tracker.state` reports its state-sync `off` and gets a reconcile-only hand-off: its deliveries plan `reconcile` and `reconcile_pull` jobs only, and it has no evaluator, but it is still swept, its sweep planning `reconcile` and `reconcile_pull` jobs and no `evaluate`. A project whose tracker cannot be built reports `off` too and gets a reconcile-only hand-off, with no sweep.

A triggered evaluation repeats once, a minute later, on the same job, to settle a value that moved under it. The repeat keeps the children mark (`settle_children`), so a parent whose sub-issue listing did not yet show a new child is read again. The `mintswarm-server state-sync <issue>…` subcommand plans the pair of each issue it names, keyed by the repository the project tracks, at priority 0, its evaluation with the sweep's cause, so with no repeat and no blocker note; it evaluates nothing itself, and a running `serve` that has loaded the project applies it.

Pull requests, comments and the `plan approved` label are reduced for approvals and the keeper: a pull request gets its `evaluate` alone, and an issue its pair. A pull request's `opened`, `reopened` and retarget (`edited` with a base change) are among them, so the keeper's skipped poster sees every new or retargeted head ([approvals.md](approvals.md#the-keeper-module)). The `mintswarm-server approvals` subcommand plans them the same way ([approvals.md](approvals.md)).

## Rule

One evaluation reads the issue, its blockers and its value afresh, skips an issue that carries no trusted label set by a trusted actor (`tracker.ingest`, [Intake trust](project-trackers.md#intake-trust)) or whose value is not configured, and applies the rule; the first row that matches wins. A blocker the listing does not return counts as open.

A closed issue is done, and the plane leaves it alone outside its own close. Only the evaluation that carries the issue's own close or reopen (its fan-out mark) writes to it, and only when the issue reads closed as completed, or with no reason: it goes through the rule, which sets `done`, and its status is set once. Closed as not planned or as a duplicate (GitHub's `state_reason` `not_planned` or `duplicate`), even that evaluation writes nothing, so its state and close reason stay as they are. Every other evaluation of a closed issue, the sweep's and every other triggered cause, is skipped with the detail `the issue is closed`, but for a decomposed parent under the children mark (below), and writes no value and no status; the approvals evaluation on the same job skips every closed issue too ([approvals.md](approvals.md)). A reopened issue is open again and goes through the rule. The fan-out on a close writes only to the issues the closed issue blocked and, through the children mark, to its decomposed parent.

**The decomposed parent.** The evaluation reads the sub-issues of an issue of kind `Plan` with at least one sub-issue, for its children facts: the children still open, a child the listing does not return counted as open, and the children closed as completed (closed, and not as not planned or as a duplicate). It reads them when the issue is open and `implementing`, or closed, whatever its value, on its own close or under the children mark; any other issue has no children facts. Under the children mark alone a closed issue is evaluated only when it has children facts, and only to reopen it (row 1) or to make it `done` (row 3, which finishes a close whose `done` write failed); any other decision, and a closed issue without children facts, is skipped with the detail `the issue is closed`. Because the issue's own close is in the guard, a parent that a person closes as completed while a child is open is reopened at once by its own close evaluation, in that one evaluation: its value is left `implementing`, and any other value, `blocked` or `planning` for example, becomes `implementing` and is never made `done` first, so a parent never stays `done` while it has open work. A parent closed as not planned or as a duplicate is never read, so it stays closed. A parent whose children were all closed as not planned or as duplicates stays open, for a person to decide.

1. Closed, with children facts and an open child: reopen the issue, and `implementing` when it is not `implementing` already.
2. Open, with children facts, `implementing`, no open child and a completed one: close the issue as completed, and `done`.
3. Closed and not `done`: `done`.
4. Closed: unchanged.
5. `done` (reopened): `blocked` with open blockers, else `queued`.
6. `queued` with open blockers: `blocked`.
7. `blocked` with no open blockers: `queued`.
8. An active value, with a blocker change as its cause: unchanged, and the blocker note on the issue is updated.
9. Anything else: unchanged.

A close goes before the `done` write, and a reopen after the `implementing` write, so the reopen's own evaluation finds an active value and row 5 never makes the parent `queued`. When the `done` write fails after the close, the job queue retries the same entry, which keeps its children mark: the retry reads the parent closed and `implementing` with no open child, and row 3 writes `done`. An evaluation that closed or reopened the issue, or made a closed parent `done` under the children mark, then fans out again after the write, to the issues it blocks and to its parent, so an issue blocked only by the parent is released; a failed fan-out keeps its mark for the settle repeat.

`blocked` means waiting on open blocked-by dependencies only: a decomposed parent is never blocked by its sub-issues, and stays `implementing` while they are worked on. Every value other than `none`, `queued`, `blocked` and `done` is active and never overwritten; `implementing` is active too, and only the parent rows act on it.

## Sweep

The sweep is the work-item DAG's ([item-dag.md](item-dag.md#the-sweep)): one `sweep` job per project, keyed `sweep:<project>`, that plans the `reconcile` and `reconcile_pull` jobs keeping the DAG current and, for a project with `tracker.state`, the evaluations of what deliveries missed on open issues and their links: blockers added or removed, reopens, and approvals. It never writes to a closed issue, so a close whose delivery is lost is not written, and the issue keeps its `msw-state` value and status. A lost close of a decomposed parent's last child is caught when the sweep evaluates the open parent, which then closes; a lost `sub_issue_added` on a closed parent leaves it closed until one of its children changes, since the sweep never reads closed issues. Each project with a tracked repository whose tracker can be built has one `sweep` job, a project without `tracker.state` included, planned when it loads, every hour after, and whenever a delivery answered `202` may not have reached the relay:

- a delivery lost before it was stored, whose project is unknown, marks every loaded project;
- a full relay, or a hand-off that failed, marks the delivery's project.

A mark is cleared once its sweep is planned, and the marks left are tried again every 30 seconds; the mark of a project that is not swept, one whose tracker could not be built, is cleared with no sweep. Marks and relayed deliveries are held in memory only, so a stop drops them; the next start's sweep covers those on open issues and their links, and a dropped close stays unwritten.

The sweep lists the issues that carry a trusted label. With no checkpoint, the first sweep is a full pass over every one, open or closed, which writes nothing to a closed issue. With one, it lists the open ones and every one updated since the checkpoint. It reads them, their blockers and who set the label in batches, a hundred issues a request, compares them with the DAG's rows, and plans jobs only where [its rules](item-dag.md#the-sweeps-rules) ask for them: where an issue differs from its row, where state-sync, the status repair or a decomposed parent's completion would write, where an approval is open, and where the issue was updated since the last sweep's listing. Most get the pair, its `reconcile` and an evaluation with the approvals cause beside the sweep's, blocked by it. It also plans an evaluation of every open pull request, with the pull request cause, so the keeper merges a ready pipeline pull request and its skipped poster marks one into the work branch that no pipeline lands, a delivery lost while the plane was down included. It also reconciles the stubs of the DAG's active set and the code repositories' pull requests ([item-dag.md](item-dag.md#the-sweep)), and logs the GitHub requests it sent and the quota left ([item-dag.md](item-dag.md#the-sweeps-log-line)). Once every `evaluate`, `reconcile` and `reconcile_pull` job it planned has finished, a `sweep_commit` job stores the new checkpoint in `mintswarm.state_sync_checkpoint`.

Every job a sweep plans runs at priority -1, below every other plane job, so the plane's other work takes each freed executor slot ahead of a sweep's backlog. A triggered hand-off that merges into a sweep-planned evaluation, `reconcile` or `reconcile_pull` raises it to priority 0 in the same transaction.

## Write path

Every write goes as the keeper App, through a tracker client built per project over one keeper token client: the value, its GitHub issue status under `tracker.state.status: issue_status`, the blocker note, and a decomposed parent's close as completed or reopen, one PATCH of the issue's state. Each write mints a token of the tracker's write set, the union of the permissions of the clients that token serves: the decision-write set, `issues` and `pull_requests` write and `metadata` read, with `checks` and `statuses` read, for the project's repository only, and the reads ask for read-only tokens. Before writing a new value the evaluation reads it again: when it moved, it starts again once, and when it moved again it defers and is retried. A value is written only when it differs. A read or write that fails ends the evaluation `failed`, and the job queue retries it.

## Reports

- **Evaluation lines.** Each evaluation is one JSON line on `serve`'s stderr: `evaluator` (`state_sync`), `issue`, `cause`, `causes`, `fan_out`, `fan_out_after` (the fan-out after a close or reopen: `done`, `failed` or null), `value_before`, `value_after`, `wrote` (`value`, `status` and `issue_state`), `status_before`, `status_after`, `issue_state` (`closed`, `reopened` or null), `children` (`{open, completed}`, or null without children facts), `reported`, `repeat` and `outcome` (`written`, `unchanged`, `skipped`, `deferred` or `failed`), with a `detail` on a skip, deferral or failure.
- **`state_sync` lines.** `serve` reports each project's state-sync as one JSON line: `{"at":"…","project":"…","state_sync":"loaded"}` once it loads, and `off`, `skipped_poster_off` (no `apps.bee` in the settings, so the keeper's skipped poster posts nothing), `hand_off_failed` or `sweep_failed` with an `error`.
- **Other warnings** of these jobs, such as a sweep's checkpoint that cannot be stored, are lines of [the plane's log](metrics.md#the-planes-log).

## Planned

- The value is derived from the work item's jobs instead of the rule ([#815](https://github.com/mintswarm/mintswarm/issues/815)).

## Decisions

- [#510 decision q1](https://github.com/mintswarm/mintswarm/issues/510#issuecomment-7178638144): the rule's treatment of a decomposed parent, reread by #523 decision q2 below.
- [#510 decision q2](https://github.com/mintswarm/mintswarm/issues/510#issuecomment-7178638144): the sweep lists the open trusted issues and those updated since the stored checkpoint, with a full pass when there is none.
- [#523 decision q1](https://github.com/mintswarm/mintswarm/issues/523): `serve` turns on state-sync; approvals and the keeper run beside it on the same jobs ([#570](https://github.com/mintswarm/mintswarm/issues/570)).
- [#523 decision q2](https://github.com/mintswarm/mintswarm/issues/523): a decomposed issue is never `blocked` because of its children; `blocked` means open blocked-by dependencies only.
- [#523 decision q3](https://github.com/mintswarm/mintswarm/issues/523): `serve` reads each project's config at the head of its work branch.
- [#523 decision q4](https://github.com/mintswarm/mintswarm/issues/523): instances share the evaluations through the job queue's jobs and leases, not a lock of their own.
- [The maintainer's 2026-12-14 ask on #1824](https://github.com/mintswarm/mintswarm/issues/1824): closing a decomposed parent is the keeper's job on the plane; once its last child is done the keeper closes it, and a new open child reopens it.
- [The 2026-12-09 follow-up](https://github.com/mintswarm/mintswarm/issues/523#issuecomment-7550914703): state-sync runs in the process that receives the webhooks, with no manual sync step.
