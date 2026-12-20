# Pipeline engine

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The engine that runs a [compiled program](pipelines.md#the-check-tool) is planned. Its pure model is in `domain::engine`: the run state, the plan, the rules of one frame, and the rules that bind a call, record its revisions and read the recorded results. Nothing calls it yet. The step that walks a call list, how frames and runs end, and the writer that loads a run and writes a plan are planned under [#1247](https://github.com/mintswarm/mintswarm/issues/1247). The language it interprets is [pipelines.md](pipelines.md), and the queue a plan is written to is [job-queue.md](job-queue.md).

The engine is a pure function. A step takes a run's state, the compiled program and the job that has just finished, and gives a plan: everything the queue and the run's tables have to change. It makes no id, reads no clock and draws no random value, so the same state always gives the same plan. The plane loads the state and writes the plan in one transaction.

## Where it lives

- [`crates/domain/src/engine/state.rs`](../../crates/domain/src/engine/state.rs): `RunState`, what the engine reads of one run, and its parts.
- [`crates/domain/src/engine/revision.rs`](../../crates/domain/src/engine/revision.rs): `RevisionKey`, `Revision` and `PlannedRevision`, with what the review log reads of a revision.
- [`crates/domain/src/engine/plan.rs`](../../crates/domain/src/engine/plan.rs): `Plan`, what one step changes.
- [`crates/domain/src/engine/guard.rs`](../../crates/domain/src/engine/guard.rs): the rules of one frame, `FrameState::transfer`, `FrameState::end_exceeded` and `FrameState::next_pass`.
- [`crates/domain/src/engine/view.rs`](../../crates/domain/src/engine/view.rs): `RunView`, the state and the plan so far as one run.
- [`crates/domain/src/engine/bind.rs`](../../crates/domain/src/engine/bind.rs): `bind`, what each input of a call reads.
- [`crates/domain/src/engine/record.rs`](../../crates/domain/src/engine/record.rs): `record_outputs` and `record_copies`, which build every planned revision.
- [`crates/domain/src/engine/results.rs`](../../crates/domain/src/engine/results.rs): `last_push`, `committed_merges` and `charged_attempts`.
- Ids are text in the engine: `RunId`, `FrameId`, `ResourceId` and `JobId` of [`crates/domain/src/ids.rs`](../../crates/domain/src/ids.rs). The plane mints them, and the writer converts them to its own.

## The run state

`RunState` holds one run:

- **Frames.** Each frame is one entry into a pipeline's or a sequence's call list: its call path, the `CallPlace` in its parent that entered it (none for the root frame, whose path is the pipeline's name), and its `FrameState`. A frame's program key follows from the place that entered it.
- **A frame's state.** The position of control, as the site's index in the call list, counted from 0; the target position of each backward transfer that started a pass, as the same index counted from 0, so that the pass is their number plus one; whether the frame is active, left or abandoned; its counters, keyed by guarded call and `from`, where an absent counter reads as 0; and at most one hold.
- **Revisions,** each named by its key: its frame, the place of the call that produced it, its call path and its output. Its pass is that of its place. A revision holds its kind, its sha256 and its validity.
- **Resources,** oldest first, each with its effect, what the effect made, and its owner: a frame, an interaction job or the work item.
- **Recorded results,** in commit order. A recorded result is what the engine records of one finished invocation: its frame and place, its call path, how it ended, the revisions it read and produced, the resources it made, the facts its built-in reported (a push, a committed merge, an escalation raised) and whether its job came late. It ended with an outcome, with a status and perhaps its cause, with a lost attempt, or, for a late job only, by suspending.
- **The closing value:** the ending a step settled and who receives what late jobs still make. It is absent while the run runs.
- **Live jobs:** every live job of the work item, whether it is leased, and the jobs it blocks. A call job holds its frame, its place and whether it is late. An interaction holds its kind where the engine knows one (`answer`, escalation, `capacity`, `cancelled`), and is held without one otherwise, whoever opened it. The item's `prepare`, `release` and `await_merged` are told apart, and every other job is held as such.
- **The previous run,** for a run that a rematch started: the frames, revisions and results of the run it ended, which `previous_run` reads.

The state's reader refuses an unknown key, a counter named twice and a suspended result that is not late.

## The plan

A `Plan` says, for one step:

- what happens to the finished job: it ends, or it is kept;
- the jobs it inserts, each with its starting attempts, and the edges it adds, each with its reason, `pipeline` or `interaction`. An edge's end is a job the plan inserts, by its index, a live job, the kept job, or the item's `prepare` or `release`;
- the changes to live jobs' payloads, which the writer applies to the payload it has read, such as marking a job late;
- the kept jobs it re-opens, with their attempts kept or reset;
- the live jobs it deletes, each with its reason ([point 5](#how-a-plan-meets-the-queue));
- the frames it enters, the new state of frames that exist, the revisions it records, the new validity of revisions that exist, the resources it records, moves and retires, and the results it records;
- how the run is closing, and the ending it closes with.

Whatever a plan adds, jobs, frames and resources, it names by their index in its own lists, and the plane mints their ids. Revisions, resources and results are inserted in the plan's order. A revision is recorded with where it comes from: a job produced it, with whether the call was made because a review's loop ran out, what it judged (nothing, an artefact by its kind and sha256, `pr_diff` or `pr_delta` by name, to which the writer adds the head commit, or what the review it refers to judged) and the review it responds to; or it is a copy, a sequence's declared output that repeats another revision. A reference names its revision by run and key, never by an id, so an original stands before its copies.

## The rules of one frame

[pipelines.md §6.4](pipelines.md#64-loops-and-termination) and [§6.6](pipelines.md#66-passes-revisions-and-evidence) are the rules. Each is a method on a frame's state that takes the frame's call list in the compiled program and gives a new state, which the step puts into its plan unchanged.

- **The guard** (`transfer`) decides a guarded backward transfer from the target's `rounds` entry whose `from` is the issuing chain's root. It first drops a hold in place, since a frame runs at most one `exceeded` chain and a transfer ends it. Below the counter's `max` the transfer goes ahead: the issuing chain's resets apply, the counter is raised, and the next pass starts at the target. At `max` it is cancelled: counters, pass and position stay, and a hold keeps the issuing call's place, the guarded call, the index of its `rounds` entry and the resets. A hold exists also when the chain had no reset, since a `do_step` needs its target.
- **How an `exceeded` chain ends** (`end_exceeded`). A person's `do_step` applies the held resets, clears the hold and starts the next pass at the guarded call, raising no counter. `skip`, a fall-through, `skip_to`, `exit`, `stop`, `rematch`, a status that leaves the chain and an end from outside it, such as a failover or the frame's abandonment, drop the hold and change nothing else. A `restart` of another call is a transfer, which drops the hold itself.
- **The pass rule** (`next_pass`) records the target and moves control there.

A rule refuses what the loader refuses anyway, before it changes anything: an unknown site or counter, a transfer without a guard, a `do_step` without a hold, and a reset of a counter that does not rank strictly below the counter the transfer consumes. A reset keeps its counter with the value 0, so the writer stores the zero.

A place is resolved through `CompiledProgram::resolve_place` to its call, with the call's occurrence and the entries that follow it in its chain. It refuses a place that names no frame, site, chain step or occurrence of the program. In a compiled program every call of a defined action holds that action, since the loader cuts only a call that closes a cycle of the invocation graph, and phase 6 refuses those definitions ([Load-time parameters](pipelines.md#load-time-parameters)).

## The view and the bindings

A step reads a run through a **view** (`RunView`): the compiled program, the stored state and the plan built so far. What the plan adds or changes, frames, revisions, validities and results, is seen as if it were stored. A rule that records something appends it to the plan, and the next rule finds it there, so a copy of a copy works within one plan.

`bind` gives what a call runs with: each input that is present, as a revision with its kind and sha256, a provider's name, or the placeholders of a template with what each is bound to; and the outputs the call must then produce, `required_when` included. An absent optional input is left out. An absent cross-run reference fails the call with the cause `provided_absent`, which names the provider, the run and the reference. An absent required input is an error, since the loader refuses such a definition.

**The place of the reader decides what it may read.** `CompiledProgram::read_scope` gives the call list and the inputs that a call at a place reads, and from which position, as the loader's definite-assignment check decides it. [pipelines.md §6.6](pipelines.md#66-passes-revisions-and-evidence) says which revision a forward reference, a backward one, one in a `rewind` chain and a cross-run one then reads. The chains of a sequence action read the frame that the sequence call entered, whatever that frame's status. When the call has entered none, as in the action's `before` chain or after a failed `before` hook, the reference is absent, and that is no error. An `on_status` chain of a sequence reads valid revisions only, so it is bound before the frame is abandoned.

**`$in.<name>`** gives what the holder ran with: the call whose action's chain, or whose sequence's call list, the reader stands in. The holder's own `with` is read for it, and its references name sites of the frame that the holder itself reads, which for a hook in a sequence action's own chain is the frame that sequence entered. A `$in` in the holder's `with` goes one holder further up, and each holder is read in one of three ways:

1. **A call on the way has a result:** the holder itself, or a call below it that the `$in` has come through, such as a finished call of a sequence that still runs. Of these the result nearest to the reader counts. Its `read` names the revisions that call ran with, whatever has happened to them since, and whatever a sequence around it has read. When none of them fits the reference, the call ran without the input.
2. **None has, and no `rewind` chain leads to the holder.** Its `with` is bound as that of a call bound now. The holder has not run yet, or it is a sequence that still runs, so nothing it reads in its own run has moved.
3. **None has, and a `rewind` chain leads to the holder.** Its `with` is bound as of the moment the holder was reached: only what stood before it in its pass counts, a forward reference reads what was current in that pass, and the output of a late job never counts. A holder that itself stands in a `rewind` chain reads by that chain's rule. An `origin_run` reference is resolved at the time of the rewind instead.

The opening run can still go on, so without a result an `origin_run` reference gives what that run has when the reader is bound, in case 2 as in case 3: another revision than an earlier reader got, or none, which fails the reader with `provided_absent`.

Three limits remain. The first two belong to case 3, and neither makes a required input absent:

- An output that an ordinary `skip` or a status had invalidated before the holder was reached looks like one that an abandonment invalidated, so an optional input can appear although the holder was reached without it.
- While a sequence that a `rewind` chain calls still runs, a late job of the undone frame can end, and a call of the sequence that is bound later then reads that job's output through `$in`.
- A result does not say which input read which revision. A call can read two revisions of one output of the opening run, one through `$in` and one by an `origin_run` reference of its own, when that run has gone on in between. Its own chains then get the same one for both inputs: the first in the order of the revisions' keys, which within one frame is that of the earlier pass.

**The duty of `read`.** Every step that records an outcome or a status of a call puts into the result's `read` all that the call was bound to (`Bound::read`), so this holds for a call whose hook or assessment failed, for a human call that a timeout ends, for a sequence call, and for the call that a failover fails at `ATTEMPT_CAP`. Where no job's bindings are at hand, the step binds the call again before its plan records an output of the call or moves the frame. The result stands in the plan before the chains of the call are bound, and a call that has a result and is then given a status keeps the `read` of the first. A lost attempt and a `provided_absent` failure are no result for this. When a call has an output and no result that counts, `bind` gives an error.

**A sequence that reads the opening run** is bound again when it ends, and no stored fact says what it was bound to before. Its `origin_run` references are therefore resolved at its end:

- **The revision has been redone.** The sequence's `read` names the new one, and so do the sequence's own chains. The chains of the calls that finished in it keep what those calls ran with.
- **The revision has been invalidated, and no valid one has taken its place.** The sequence can then not be bound again. What its result's `read` holds is open to the step that ends a sequence, and to [#1250](https://github.com/mintswarm/mintswarm/issues/1250), which decides whether `origin_run` reads an invalidated revision. The sequence's result, its outcome and its outputs, must not be lost for it: the sequence was bound when it was entered, and its calls have done their work. Two ways keep the outcome:
  - The `read` of the sequence is fixed when its frame is entered.
  - Only a chain that reads the missing input fails, with `provided_absent`. When the opening run has made a new revision by then, the chain gets that one.

## Recording and the review facts

One rule builds every planned revision. `record_outputs` records the outputs of a job that has ended, with the kinds their action declares, and `record_copies` the declared outputs of a sequence whose frame leaves.

- **Superseding.** A new revision supersedes every valid one of its frame, call path and output, at whatever place. A late output is recorded as `invalidated` and supersedes nothing.
- **The facts for the review log** come from the action's declarations and from the bindings that the job carried, never from a new binding, so a late review still names the plan it read. A review result is a revision of the built-in kind `review_result`, or of a custom kind whose frontmatter is that built-in. No name of an action, an outcome or a custom kind decides a fact.
  - **The review it refers to** is the one bound to the input that `evidence.subject` names, else the one bound to the only input that holds a review, else none. A late output refers to none.
  - **At the review cap** is a call that stands in an `exceeded` chain and refers to a review that its place's own call site made in the same frame. In nested `exceeded` chains every step has that site as its `from`.
  - **What it judged** follows from the evidence subject: an artefact by its kind and sha256, `pr_diff` or `pr_delta` by name, whether bound or declared, or, for a review, what that review judged. It is nothing for a late output whose subject is a review, for any other provider and without an `evidence` declaration.
- **Copies.** A copy refers to the revision it repeats and has no other fact. An inner frame leaves before the frame around it, so an original always stands before its copies.
- **The order at an exit.** When an ordinary `skip` or a status ends a call site that has already produced, the step marks that site's revisions of the pass `invalidated`. When the same chain also leaves the frame, the marking comes first, then the copies, and only then does control go on in the parent. An accepting `skip` of an `exceeded` chain marks nothing.

## Facts from the results

Three facts are read from the recorded results alone, those of the plan included:

- **The last push** (`last_push`): its position among the results, its head, and whether it came late; or none when the run has not pushed.
- **The committed merges** (`committed_merges`): each result that reports one. A refused merge reports none.
- **The attempts charged to a call** (`charged_attempts`): the lost attempts of the same frame, site and steps, in whatever pass, since that call last ended with an outcome or a status. Late results neither charge nor clear.

A push and a merge of a late job count, since they changed the branch. The position of a late push orders its report only: the branch may have moved earlier, so a call recorded before it is not known to be on the pushed head.

## How a plan meets the queue

Every step follows this model. It says how a pure plan acts on jobs that are already in the queue, through the operations of [Writes in a caller's transaction](job-queue.md#the-postgres-store) in `crates/core/src/queue/`.

1. **One transaction.** The writer takes the queue's lock, loads the run and its live jobs (`item_jobs_in`), calls the step, and writes the finished job's end and the whole plan together.
2. **How a job ends.** A leased job ends under its fence (`end_leased_in`). An observed fact, and a job that is refused or has spent its retries, hold no lease, and end by id (`end_unleased_in`), which refuses a job that is gone, leased, cancelled or blocked, and an interaction with a [record](job-queue.md#interaction-records). A person's answer ends an interaction by the interaction's id (`answer_in`). It refuses a held interaction and a blocked one, such as a human call whose `before` hooks are unfinished, as a value, on which the writer rolls back ([How an answer is decided](job-queue.md#interaction-records)). An ending that is not a person's answer, such as an observed one, goes by the job's id with its outcome (`end_interaction_in`), which also ends a held or a blocked interaction.
3. **What happens to the finished job.** It is deleted, or kept, blocked by an interaction edge that the same plan writes, since `suspend_in` writes none:
   - a suspended invocation, by the interaction it waits for. Its answer re-opens it with its attempts kept (`reopen_in` with `Attempts::Keep`);
   - a job outside any call that has spent its retries, such as a `prepare` or the cancel path's job, by an escalation. A `continue` or a `steer` re-opens it with its attempts reset, and a `cancel` gives it up (point 12). `reopen_in` refuses a job whose `refused_at` is set, so only a job that spent its retries is kept: a refused job can be ended but not re-opened. What a refused `prepare` does instead is planned with the step.
4. **What else a plan may do to jobs.** It inserts jobs with their starting attempts (`insert_in`), adds edges (`link_in`) between new jobs, live jobs of the run, the kept job and the item's `prepare` and `release`, updates a live job's payload, and deletes live jobs as point 5 allows. The successors given to an end start at 0 attempts, so the writer inserts the plan's jobs first and ends the finished job after them. `replace_payload_in` replaces a whole payload, so a plan names the change and the writer applies it to the payload it read.
5. **What a plan may delete.** The list is closed, and each deletion says why: `deadline` for a human call whose wait a timeout chain has ended, however that chain ended it, and `withdrawn` in every other case.
   - The unleased call jobs, bound or not, of a frame that is abandoned or restarted, of a batch whose hook failed, and of a timeout chain whose wait is over. The `check_verdict` job behind a failed assessment is one of them.
   - A failover's own `prepare`, when a further failover replaces it or the run closes.
   - A kept job that a person's `cancel` gives up, and the unleased jobs of a rewind chain that it gives up.
   - With each of them, every open interaction that blocks it, whatever its kind and whoever opened it, as `withdrawn`, except an escalation, a `cancelled` interaction and a job of a rewind chain, which stay. `delete_unleased_in` withdraws them by itself with the jobs they block, so the plan names none of them; naming one too is harmless. It leaves an escalation and a `cancelled` interaction open, and never takes a blocker that is not an interaction. It does not tell a rewind chain's human call from any other, and would withdraw it with a job that waits for the rewinds (point 9); how the plan's writer keeps that call is planned ([#1944](https://github.com/mintswarm/mintswarm/issues/1944)). A plan that ends a human call as `deadline` names that call alone, since a named interaction gets the rule's ending, and the interactions that block the call go as `withdrawn`.
   - The `capacity` interaction that blocks a rewind job which a failover keeps. The job itself stays.
   - On entry without a match, the item's `prepare` and `release`. When the cancel path has ended, the item's `await_merged`.
   - Never any other rewind job, an escalation, a `cancelled` interaction or a leased job: `delete_unleased_in` refuses the whole call when one job is leased.
   - **A late job** is a leased job whose call is no longer wanted. It runs to its end, which records its result as late and routes nothing. What it made goes where its frame's resources went. When it suspends instead, that is its end too: its result is recorded as suspended and late, the job ends, and the interactions that block it are withdrawn or stay as those of a deleted job.
6. **`release` waits for everything.** Every job a plan inserts blocks the item's `release` until it ends, interactions, rewinds and a new `pin` included, and so does the interaction that an `escalate` result names. New jobs and edges are written before anything ends or is deleted, so `release` never has a moment without a blocker, and the work item and its pins stay. No operation on a caller's transaction removes an edge, and none is needed: an edge goes with its blocker.
7. **`prepare` runs once per entry.** The first jobs of a run wait for it, and later jobs carry their own bindings. A failover plans a new `prepare`; the run's next call waits for it, and so does every bound job that is live or planned while it is. That `prepare` is deleted only in the plan that closes the run, and one that is leased by then is waited for, as a late job is.
8. **A status decides nothing until it is settled.** A frame that a status leaves stays active and keeps its resources while handlers run. It is abandoned only when a control expression takes effect at an enclosing call site; a `restart` whose guard cancels it has not taken effect, so the end of the `exceeded` chain decides. A handler that runs calls and then passes the status up settles nothing. At the root, uncaught, or at a `stop` after an `escalate`, no frame has been abandoned for that status, so nothing is rewound and the escalation receives everything.
9. **Rewinds.** A resource is undone by a chain, and retired, its row deleted, when the whole chain has ended. What is still to be undone is read from the state: the resources that abandoned frames still own, run one at a time, the newest first. A job that waits for the rewinds is blocked by the running one, and each further rewind job takes over that edge. A rewind chain that a status leaves escalates; a `continue` or a `steer` runs it again from its start, and a `cancel` gives it up. A resource whose rewind is running is never moved, handed over or undone twice. A failover keeps a rewind chain: its live bound jobs wait for the new `prepare`, and the loss is charged to the chain's call.
10. **An assignment belongs to its interaction.** When an interaction ends or is deleted, the same plan moves its assignments to the call's frame and starts their release. An `assign` resource that a frame owns is due for release, and nothing else records it; no leave, hand-over or root exit moves it, and it is not among the resources of point 9. What a late `assign` made goes to its call's frame too. Every `assign` job a plan inserts is blocked by each assignment release of the run that is still live, and by each late `assign`, whose release takes over its edge.
11. **Closing a run** is one write: it stores the outcome and releases the ownership, in the step that finds no rewind, late job or cancel path still running. Until then the run stays active, and the closing value keeps the outcome it will have.
12. **An escalation that received the run's resources keeps them.** A hand-over goes to the latest open escalation of the chain, or to a new one that the same plan inserts, and sets the closing value. An escalation that something waits for, a failed rewind chain or a kept job, is answered also while the run is closing: `continue` and `steer` run the work again, and `cancel` gives it up and stops the run, so that no run is left without a way out.
13. **A session's continued grants come last.** The writer makes them (`continue_in`) after the plan's last edge, payload change and deletion, just before the commit, and gives it the ids of the jobs the plan inserted.
14. **A call is known by its place,** never by its call path or its occurrence. A `CallPlace` holds the frame's pass, the call-list site and one step per chain between that site and the call. Together with its frame, a place names one invocation, and a planned job, a recorded result, a revision and an entered frame each carry one. The pass in a place is the pass of the frame.
15. **An assessment is part of its `check_verdict` call,** not an invocation of its own. In the modes `judged` and `shadow` the call has two jobs, the assessment's and behind it the call's plane job, both at the call's place; otherwise it has the plane job alone. The end of the plane job records the call's one result.

How each ending of a run closes it, and what blocks `release` after it, is planned with how runs end ([#1936](https://github.com/mintswarm/mintswarm/issues/1936)).
