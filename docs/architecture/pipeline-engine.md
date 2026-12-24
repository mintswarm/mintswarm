# Pipeline engine

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The engine that runs a [compiled program](pipelines.md#the-check-tool) is planned. Its pure model is in `domain::engine`: the run state, the plan, the rules of one frame, the rules that bind a call, record its revisions and read the recorded results, the rules by which a frame ends ([How a frame ends](#how-a-frame-ends)), the rules that plan an invocation's jobs and advance it as each ends ([How an invocation runs](#how-an-invocation-runs)), the rules by which a run ends and closes ([How a run ends](#how-a-run-ends)), `engine::step`, the step that walks a run from what has just finished to its next wait ([How a step walks](#how-a-step-walks)), and `engine::entry`, which plans a run's start from a pinned work item ([How a run enters](#how-a-run-enters)). The step also runs the rewind chains and the assignment releases, and closes a run after its last rewind ([Rewinds](#rewinds)), fires a human call's timeout steps ([Timeouts](#timeouts)), plans the failover restart of a run that has lost its home runner ([Failover](#failover)), gives up what a person's `cancel` gives up ([Answers to an escalation](#answers-to-an-escalation)), and ends a stopped run through the cancel path ([The cancel path](#the-cancel-path)). The engine writer in `crates/core/src/engine_writer/` loads a run, calls the step and writes its plan, and ends a `pin` with what the entry gives ([The engine writer](#the-engine-writer)); only tests call it before [#1253](https://github.com/mintswarm/mintswarm/issues/1253). The language it interprets is [pipelines.md](pipelines.md), and the queue a plan is written to is [job-queue.md](job-queue.md).

The engine is a pure function. A step takes the compiled program, a run's state, the run that opened it, when there is one, and what has just finished: a job's end, an interaction's answer, a spent job, an escalation's answer, a due timeout step or a lost home runner. It gives a plan, everything the queue and the run's tables have to change, or the closing refusal instead ([How a step walks](#how-a-step-walks)). It makes no id, reads no clock and draws no random value, so the same state always gives the same plan. The plane loads the state and writes the plan in one transaction.

## Where it lives

- [`crates/domain/src/engine/state.rs`](../../crates/domain/src/engine/state.rs): `RunState`, what the engine reads of one run, and its parts.
- [`crates/domain/src/engine/revision.rs`](../../crates/domain/src/engine/revision.rs): `RevisionKey`, `Revision` and `PlannedRevision`, with what the review log reads of a revision.
- [`crates/domain/src/engine/plan.rs`](../../crates/domain/src/engine/plan.rs): `Plan`, what one step changes.
- [`crates/domain/src/engine/guard.rs`](../../crates/domain/src/engine/guard.rs): the rules of one frame, `FrameState::transfer`, `FrameState::end_exceeded` and `FrameState::next_pass`.
- [`crates/domain/src/engine/view.rs`](../../crates/domain/src/engine/view.rs): `RunView`, the state and the plan so far as one run.
- [`crates/domain/src/engine/bind.rs`](../../crates/domain/src/engine/bind.rs): `bind`, what each input of a call reads.
- [`crates/domain/src/engine/record.rs`](../../crates/domain/src/engine/record.rs): `record_outputs` and `record_copies`, which build every planned revision.
- [`crates/domain/src/engine/results.rs`](../../crates/domain/src/engine/results.rs): `last_push`, `committed_merges` and `charged_attempts`.
- [`crates/domain/src/engine/ending.rs`](../../crates/domain/src/engine/ending.rs): `Endings`, the rules by which a frame leaves, is abandoned or restarts, and what goes with its jobs.
- [`crates/domain/src/engine/run_end.rs`](../../crates/domain/src/engine/run_end.rs): the rules of `Endings` by which a run ends, by a root exit, a hand-over, a `stop`, a `rematch` or a person's `cancel`, and closes, the end of the cancel path included.
- [`crates/domain/src/engine/invocation.rs`](../../crates/domain/src/engine/invocation.rs): `Invocations`, the rules that plan an invocation's hook batches and own work, and advance it as each of its jobs ends.
- [`crates/domain/src/engine/step.rs`](../../crates/domain/src/engine/step.rs): `step`, with `Finished`, what has just finished, and `Planned`, a plan or the closing refusal.
- [`crates/domain/src/engine/entry.rs`](../../crates/domain/src/engine/entry.rs): `entry`, with `Entry`, what it reads, and `Entered`, a run, an escalation or no run.
- [`crates/domain/src/engine/walk.rs`](../../crates/domain/src/engine/walk.rs): the walk of the call lists from a place: routing, statuses, chains and sequence frames.
- [`crates/domain/src/engine/control.rs`](../../crates/domain/src/engine/control.rs): the seven control expressions of a chain.
- [`crates/domain/src/engine/rewind.rs`](../../crates/domain/src/engine/rewind.rs): the rewind chains: which runs next, which escalation is a failed rewind's, the due assignment releases and the next run number.
- [`crates/domain/src/engine/failover.rs`](../../crates/domain/src/engine/failover.rs): the failover restart of a run that has lost its home runner, the step's input `Finished::HomeLost`.
- [`crates/domain/src/engine/cancel.rs`](../../crates/domain/src/engine/cancel.rs): a person's `cancel` at an escalation that the run waits for, the chain give-up rule, and the end of the cancel path's job, the step's input `Finished::CancelPath`.
- [`crates/domain/src/engine/timeout.rs`](../../crates/domain/src/engine/timeout.rs): `due`, the rule that says which timeout step of a waiting human call is due, over `PlaneTime` values the caller gives, and which human call a timeout chain belongs to.
- Ids are text in the engine: `RunId`, `FrameId`, `ResourceId` and `JobId` of [`crates/domain/src/ids.rs`](../../crates/domain/src/ids.rs). The plane mints them, and the writer converts them to its own.

## The run state

`RunState` holds one run:

- **Frames.** Each frame is one entry into a pipeline's or a sequence's call list: its call path, the `CallPlace` in its parent that entered it (none for the root frame, whose path is the pipeline's name), and its `FrameState`. A frame's program key follows from the place that entered it.
- **A frame's state.** The position of control, as the site's index in the call list, counted from 0; the target position of each backward transfer that started a pass, as the same index counted from 0, so that the pass is their number plus one; whether the frame is active, left or abandoned; its counters, keyed by guarded call and `from`, where an absent counter reads as 0; and at most one hold.
- **Revisions,** each named by its key: its frame, the place of the call that produced it, its call path and its output. Its pass is that of its place. A revision holds its kind, its sha256 and its validity.
- **Resources,** oldest first, each with its effect, what the effect made, and its owner: a frame, an interaction job or the work item. A resource that an idempotent built-in finds again gets no new row and keeps its owner.
- **Recorded results,** in commit order. A recorded result is what the engine records of one finished invocation: its frame and place, its call path, how it ended, the revisions it read and produced, the resources it made, the facts its built-in reported (a push, a committed merge, an escalation raised) and whether its job came late. It ended with an outcome, with a status and perhaps its cause, with a lost attempt, or, for a late job only, by suspending.
- **The closing value:** the ending a step settled, who receives what late jobs still make, and whether the run has given up its worktree (`worktree_lost`), as a person's `cancel` of a `prepare` does ([Answers to an escalation](#answers-to-an-escalation)). It is absent while the run runs, and a closing value stored without `worktree_lost` reads as a kept worktree.
- **Live jobs:** every live job of the work item, whether it is leased, and the jobs it blocks. A call job holds its frame, its place, whether it is late and whether it is the assessment of a `check_verdict` call. A human call's own job also holds the clock of each of its timeout steps, the step's duration and whether it has fired, and whether a status has left one of its timeout chains (`timed_out`); a job stored without them reads as having none. An interaction holds its kind where the engine knows one (`answer`, escalation, `capacity`, `cancelled`), and is held without one otherwise, whoever opened it. An escalation the engine raised holds the cause its interaction record's subject holds under `engine_cause`. The item's `prepare`, `release` and `await_merged`, and the cancel path's job of a stopped run, are told apart, and every other job is held as such.
- **The previous run,** for a run that a rematch started: the frames, revisions and results of the run it ended, which `previous_run` reads.

The state's reader refuses an unknown key, a counter named twice and a suspended result that is not late.

## The plan

A `Plan` says, for one step:

- what happens to the finished job: it ends, or it is kept;
- the jobs it inserts, each with its starting attempts. A planned call job carries its frame and place, its bindings, its executor, whether it needs the run's worktree, whether it is an assessment, and its call site's timeouts: a human call the duration of each of its timeout steps, in order, and an agent or a command call its attempt `timeout`, none when the site sets none ([Timeouts](#timeouts));
- the edges it adds, each with its reason, `pipeline` or `interaction`. An edge's end is a job the plan inserts, by its index, a live job, the kept job, or the item's `prepare` or `release`;
- the changes to live jobs' payloads, which the writer applies to the payload it has read, such as marking a job late, handing a waiting `check_verdict` job its assessment's verdict by sha256, marking a human call's timeout step fired, or marking the call timed out;
- the kept jobs it re-opens, with their attempts kept or reset;
- the live jobs it deletes, each with its reason ([point 5](#how-a-plan-meets-the-queue));
- the frames it enters, the new state of frames that exist, the revisions it records, the new validity of revisions that exist, the resources it records, moves and retires, and the results it records;
- how the run is closing, its `worktree_lost` mark included, and the ending it closes with;
- the cancel path's job, a plane job with no call site and no worktree, and the `cancelled` interaction, with `left`, the resources that the cancel path could not undo, which stay the work item's and which the writer names in the interaction's record ([The cancel path](#the-cancel-path));
- whether it clears the work item's pins. A `pin` it inserts may name the run that a rematch ended, from whose lineage and artefacts the entry that follows goes on;
- the commit a `prepare` it inserts prepares from: the run's last pushed head, as a failover gives it, or none, for the commit the run's entry started from, which the writer fills in: the pinned base for a run from an issue, and the PR's head for a recovery run ([#1250](https://github.com/mintswarm/mintswarm/issues/1250));
- whether it clears the run's home runner (`clear_home`), as every failover plan does, and the live jobs whose wait for a home starts afresh (`home_waits`), as the rewind jobs a failover keeps ([Failover](#failover)).

Whatever a plan adds, jobs, frames and resources, it names by their index in its own lists, and the plane mints their ids. Revisions, resources and results are inserted in the plan's order. A revision is recorded with where it comes from: a job produced it, with whether the call was made because a review's loop ran out, what it judged (nothing, an artefact by its kind and sha256, `pr_diff` or `pr_delta` by name, to which the writer adds the head commit, or what the review it refers to judged) and the review it responds to; or it is a copy, a sequence's declared output that repeats another revision. A reference names its revision by run and key, never by an id, so an original stands before its copies.

## The rules of one frame

[pipelines.md §6.4](pipelines.md#64-loops-and-termination) and [§6.6](pipelines.md#66-passes-revisions-and-evidence) are the rules. Each is a method on a frame's state that takes the frame's call list in the compiled program and gives a new state, which the step puts into its plan unchanged.

- **The guard** (`transfer`) decides a guarded backward transfer from the target's `rounds` entry whose `from` is the issuing chain's root. It first drops a hold in place, since a frame runs at most one `exceeded` chain and a transfer ends it. Below the counter's `max` the transfer goes ahead: the issuing chain's resets apply, the counter is raised, and the next pass starts at the target. At `max` it is cancelled: counters, pass and position stay, and a hold keeps the issuing call's place, the guarded call, the index of its `rounds` entry and the resets. A hold exists also when the chain had no reset, since a `do_step` needs its target.
- **How an `exceeded` chain ends** (`end_exceeded`). A person's `do_step` applies the held resets, clears the hold and starts the next pass at the guarded call, raising no counter. `skip`, a fall-through, `skip_to`, `exit`, `stop`, `rematch`, a status that leaves the chain and an end from outside it, such as a failover or the frame's abandonment, drop the hold and change nothing else. A `restart` of another call is a transfer, which drops the hold itself.
- **The pass rule** (`next_pass`) records the target and moves control there.

A rule refuses what the loader refuses anyway, before it changes anything: an unknown site or counter, a transfer without a guard, a `do_step` without a hold, and a reset of a counter that does not rank strictly below the counter the transfer consumes. A reset keeps its counter with the value 0, so the writer stores the zero.

A place is resolved through `CompiledProgram::resolve_place` to its call, with the call's occurrence and the entries that follow it in its chain. It refuses a place that names no frame, site, chain step or occurrence of the program. In a compiled program every call of a defined action holds that action, since the loader cuts only a call that closes a cycle of the invocation graph, and phase 6 refuses those definitions ([Load-time parameters](pipelines.md#load-time-parameters)).

## The view and the bindings

A step reads a run through a **view** (`RunView`): the compiled program, the stored state and the plan built so far. What the plan adds or changes, frames and their states, revisions, validities, resources with the owners the plan gives them, and results, is seen as if it were stored. A rule that records something appends it to the plan, and the next rule finds it there, so a copy of a copy works within one plan.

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

**The duty of `read`.** Every step that records an outcome or a status of a call puts into the result's `read` all that the call was bound to (`Bound::read`), so this holds for a call whose hook or assessment failed, for a human call that a timeout ends, for a sequence call, and for the call that a failover fails at `ATTEMPT_CAP`. Where no job's bindings are at hand, the step binds the call again before its plan records an output of the call or moves the frame. The result stands in the plan before the chains of the call are bound, and a call that has a result and is then given a status keeps the `read` of the first. A lost attempt, a `provided_absent` failure, and a refused `restart` or a failover's `failed` at `ATTEMPT_CAP` whose `read` is empty, are no result for this: the call was never bound, or read no revision, and binding it now gives the same. A refused `restart` that names revisions counts like any other result. When a call has an output and no result that counts, `bind` gives an error.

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

## How a frame ends

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rules are in `engine::ending`, and those by which a run ends in `engine::run_end` ([How a run ends](#how-a-run-ends)); `engine::step` calls them ([How a step walks](#how-a-step-walks)), and runs the rewinds after them ([Rewinds](#rewinds)). [pipelines.md §6.3](pipelines.md#63-control-expressions), [§6.4](pipelines.md#64-loops-and-termination) and [§6.7](pipelines.md#67-effects-scopes-and-rewind) are the language's rules.

`Endings` holds the compiled program, the stored state and the job whose end the step handles. Each rule appends to the step's plan and reads the run through the view, so it sees what the same plan has already added. The finished job may still stand among the live jobs, and no rule deletes it or marks it late.

| Rule | What it does |
| --- | --- |
| `settle` | A control expression has taken effect at a call site of the frame: the active frames below it are abandoned |
| `clear` | `settle`, and the call jobs of the frame itself end. A `restart` that goes ahead and the failover restart clear the frame they go back in |
| `restart` | The barrier, then the guard, then `clear`. It gives `Ahead`, `Cancelled` with the guarded call and its `rounds` entry, or `Refused` with where the refusal's status goes |
| `leave` | `settle`, then the frame's resources but an assignment go to its parent frame, and the frame is marked left. Nothing is undone. It refuses a root frame, whose exit is how a run ends, and leaves the frame's own live jobs to its caller |
| `abandon` | The frame and the active frames below it are marked abandoned |
| `end_job` | An unleased call job is deleted with the interactions that block it, and a leased one is marked late |
| `withdraw_blockers` | The interactions that block a job which itself ends are deleted, as for a late job that suspends |
| `end_interaction` | Everything an interaction owns goes to its call's frame |
| `late_owner` | Who owns what a late job of a frame made |
| `crosses_merge` | Whether going back to a site of a frame would cross a committed merge |

**What an abandonment does.** It covers the active frames from the abandoned one down, collected from the top down. A frame entered through a `rewind` step stays with everything below it, and so does a frame that has already ended. Each abandoned frame drops its hold (`ExceededEnd::CutOff`), each of its revisions that has no successor is marked `invalidated`, a superseded one stays as it is, and its resources stay with it until rewind chains have undone them. Frames that had left below it keep their valid revisions. Its call jobs end as `end_job` ends them, bound and unbound alike, the finished job and a job whose place holds a `rewind` step excepted. A planned call job in a frame that ends is an error, since jobs are planned after the endings.

**What goes with a deleted job.** `end_job` and `withdraw_blockers` follow the blocking jobs up, each once:

- every open interaction, except an escalation, a `cancelled` one and the finished job, is deleted as `withdrawn`, whatever its kind;
- so is every blocking call job whose call is a human action, since the queue holds a human call as an interaction. A human call of a rewind chain stays: its place, or the place that entered its frame or a frame above it, holds a `rewind` step;
- a leased job and any other job are not followed.

Each deleted interaction gives what it owns to its call's frame (`end_interaction`): a human call to its own frame, any other interaction to the frame of the call it blocks. A deleted human call does the same. A job that one plan deletes twice is listed once, and `deadline` wins over `withdrawn` in either order.

**Ownership.** A normal leave hands every resource of the frame to its parent frame, except an `assign` resource, which the frame owns once its interaction has ended and which is then due for release ([point 10](#how-a-plan-meets-the-queue)). A resource that the same plan recorded changes its owner in place, and each moved resource has one entry in the plan. A resource that an idempotent built-in finds again keeps its owner.

**What a late job made** (`late_owner`). An assignment goes to the job's own frame, where it is due for release. Anything else goes up from the job's frame while the frame has left: the first frame that is active or abandoned owns it, so an abandoned frame has it undone. Above a root frame that has left, the heir of the closing value owns it, the plan's before the state's, and without one the rule gives an error. A frame whose resources were handed over is therefore marked left, never abandoned ([How a run ends](#how-a-run-ends)).

**The barrier** (`crosses_merge`). A merge counts when a result in the restarted frame, or in any frame below it whatever that frame's status, reports a committed merge, late or not, in the state or in the plan. Following the entering calls up gives its call site in the restarted frame. The restart crosses the merge when that site stands at or after the target, in whatever pass. A refused merge reports no fact, so it sets no barrier, and a merge still leased is no barrier until its result is recorded. Only a `restart` is refused here; the check stays callable for the other transfers that go backwards.

### Where a refused restart's status goes

A refused `restart` records `failed` at the issuing call, `Transfer::issuer`, and the rule decides in this order:

1. **`CallList`, when the frame's hold was issued by the same call.** The refused `restart` ends the `exceeded` chain of that call's own cancelled transfer, and a status that leaves an `exceeded` chain leaves the call list that holds its root.
2. **`Up`, when the call already has a `failed` result at that place that is not late.** Its `failed` handler has had its turn. A late result routed nothing, so it does not count.
3. **`Handler`, otherwise:** the issuing call's own routing of `failed`, as any status of that call. A handler of `cannot_proceed` whose `restart` is refused therefore still reaches the `failed` handler, once.

The hold comes first because both can be true: a `failed` handler restarts a guarded call, that transfer is cancelled, and the `exceeded` chain's own `restart` is refused. The loader's graph (`report.rs`) has no edge for a refusal itself, and each destination is a node it already reaches: a hook's uncaught status goes to the status dispatch of the call site that holds the hook (`Up::Holder`), and that of a call in an outcome, status, timeout or `exceeded` chain to the status exit of the call list that holds the root (`Up::List`), also below a hook. The status exit of a sequence's call list is the status dispatch of the sequence call, and that of a pipeline's list is the end of the run.

| Chain that ends in the `restart` | First refusal | Why |
| --- | --- | --- |
| `before` of the call | `Handler` | The call has not run and has no result |
| `after` of the call | `Handler` | It has an outcome and no `failed` result. The outcome still to be dispatched is dropped |
| Outcome chain | `Handler` | The same |
| `on_status`, `cannot_proceed` | `Handler` | Its `failed` handler has not run |
| `on_status`, `failed` | `Up` | It has a `failed` result |
| A timeout step of a human call | `Handler` | The refusal ends the wait and is the call's status |
| `exceeded`, also one nested by a further cancelled `restart` | `CallList` | The hold names the issuing call, and a nested transfer keeps the issuer |
| `rewind`, an action's own chain, a trigger's limit chain | Cannot occur | These have no call list, and the loader refuses a `restart` in them |

In the `exceeded` row the issuing call is the one whose transfer was cancelled; in every other row it holds the chain. `Handler` is the issuing call's own dispatch, and without a handler of `failed` the status goes on as `Up` does.

| Issuing call | `Up` | `CallList` |
| --- | --- | --- |
| A site of a pipeline's call list | Out of the list, to the engine's escalation | The same |
| A site of a sequence's call list | Out of the frame, to the status dispatch of the sequence call in the parent frame | The same |
| A `before` or `after` hook | To the status dispatch of the call site that holds the hook. A hold around it stays | Out of the list, past that call site |
| A call in an outcome, status, timeout or `exceeded` chain, also below a hook | Out of the list | The same |

A sequence call that receives the status of its frame treats it as its own: its handler has its turn, then its own `Up` applies. The frame it entered stays active until a control expression takes effect in the parent.

**Why every program ends:**

- A refusal starts no pass, raises no counter and applies no reset. Between two passes there are therefore only the chains of the calls of this pass.
- **At one place, each chain starts at most once in a pass.** A call ends once, so its hooks, its outcome chain or the handler of its status start once. A hook's status is recorded on its call site as the status it is, and it is the first status that call site gets. Only a refusal can then start a second handler there, that of `failed`, and it does so once: the step records each refusal as `failed`, so `Up` applies to the next one. An `exceeded` chain starts from a cancelled transfer of that call; another cancelled `restart` in it starts a further `exceeded` chain, which the acyclic `exceeded` graph bounds, and a refused one goes out of the call list.
- **`Up` from a hook reaches its call site at most once.** A status ends the hook batch, and the call site has then not ended, or has ended with an outcome, so it has no status yet.
- **`Up` from another call, and `CallList`, end all work in the call list for this pass.** The sequence call gets one status from its frame, and the same argument holds in the parent. At the root nothing is left to catch it.
- **There are finitely many places,** since the invocation graph and the `exceeded` graph are acyclic, and the passes stay bounded by the measure of [§6.4](pipelines.md#termination), which a refusal does not change.

**Why a `do_step` always finds its hold.** While a hold is in place, control is in the `exceeded` chain it was made for, hooks and handlers below it included. A transfer issued in that chain replaces the hold, and control never comes back to what ran before: the new chain ends by a new pass, past the root, out of the frame, or with a status out of the call list. `Handler`, and `Up` from a hook, happen only when no transfer of the issuing call was cancelled, so they leave the surrounding hold in place for a `do_step` there. The one way back would be a human call whose timeout chain issued the transfer, answered afterwards; contract 5 rules it out.

### What the later steps rely on

1. **When a frame leaves,** the sequence call is bound again. An exit that also ends its call site then marks that site's revisions. `record_copies` follows, then the sequence's result, with the bound `read` and the keys that `record_copies` returned as `produced`, and then `leave`. Inner frames go before outer ones.
2. **When a status is caught,** the sequence call is bound again and its status recorded before its handler starts. The calls of the handler are bound before the rule that abandons, because an abandonment invalidates what they read. A handler's own sequence that leaves settles nothing for the frame the status left.
3. **In a restart,** the barrier comes before the guard. A refused restart therefore raises no counter, drops no hold and starts no `exceeded` chain. A cancelled one changes only the frame's hold.
4. **A refusal's result** stands at `Transfer::issuer`, with the status `failed` and the cause `crosses_merge`, which names the target.
   - Its `read` is that of the call's first result that is not late and ended with an outcome or a status. When the call has none, as for a `restart` that ends its `before` chain or a timeout chain, it is what the caller gives as `ran_with`: the bindings of the call's job, else a new binding, or nothing when that binding fails with `provided_absent`. Giving none when the call has no result is an error.
   - Its routing follows `RefusedTo`. The step records every status of a call before it starts the handler, the status that a hook gives its call site included, as the status it is, since `Up` relies on it.
   - The call's waiting jobs, such as the rest of a `before` batch, are ended by the caller through `end_job`, as after a failed hook.
5. **The hold.**
   - After a refusal, `restart` leaves it in place. The step ends it (`ExceededEnd::Status`) when a status leaves the call list, which `CallList` always means and `Up` means for every call but a hook, and not before.
   - A `restart` issued from a timeout chain, written in the chain or issued by a call in it, ends the human call's wait as soon as it acts, also when it is cancelled or refused. Before the `exceeded` chain or the handler starts, the step ends the human call through `end_job` as `deadline`. No answer can then reach the call, and nothing comes back to it.
   - An `exceeded` chain that is cut off from outside, as by a failover or by its frame's abandonment, has its hold ended then (`ExceededEnd::CutOff`).
6. **Endings come before new work:** a step calls these rules before it plans the next job.
7. **An error leaves the plan as it was.**

### Which ending records a result

| Ending | Records a result | Its `read` | Recorded by |
| --- | --- | --- | --- |
| A frame leaves with `done` or an `exit` | The sequence call's outcome, with the keys of its copies as `produced` | The sequence call bound again | `engine::step`, when it ends the frame, in the order of contract 1 |
| A status leaves a frame | The sequence call's status | The sequence call bound again | The same step, before the handler starts (contract 2) |
| A status leaves the root frame uncaught | None; the escalation's cause names the status | | [How a run ends](#how-a-run-ends) |
| A frame is abandoned or settled | None | | |
| A `restart` goes ahead or is cancelled | None | | |
| A `restart` is refused | `failed` with `crosses_merge` at the issuing call | Contract 4 | `restart` itself |
| An unleased call job is deleted | None | | |
| A late job ends or suspends | Its own, marked late | What its job carried | The step that handles its end |

## How a run ends

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rules are in `engine::run_end`, as rules of `Endings` over the helpers of `engine::ending`. `engine::step` decides which one applies, by walking the chains ([How a step walks](#how-a-step-walks)). [pipelines.md §6.3](pipelines.md#63-control-expressions) and [§6.7](pipelines.md#67-effects-scopes-and-rewind) are the language's rules.

| Rule | What it does |
| --- | --- |
| `exit_root` | The active frames below the root are settled, the root's own call jobs end as `end_job` ends them, and the root is marked left with its revisions as they are. Its resources but an assignment go to the work item. The closing value is `Exit` with the outcome and the work item as heir. Then the `await_merged` below, and `close` |
| `hand_over` | A `stop` after an `escalate`, given the escalation of the chain's latest `escalate` call. The root and every active frame below it, those of a rewind chain excepted, are marked left: their holds drop, their valid revisions are invalidated and their call jobs end as `end_job` ends them, as in an abandonment, but nothing is rewound. The heir is that escalation while it is open, else a new escalation of the engine's with the cause `handed_over`, which blocks `release` |
| `escalate_uncaught` | A status that nothing caught up to the root: as `hand_over`, to a new escalation with the cause `uncaught`, which names the status |
| `stop` | A `stop` without an `escalate`: the root and every active frame below it are abandoned, and the closing value is `Stopped` with no heir. It never closes the run, since the cancel path follows the rewinds ([The cancel path](#the-cancel-path)) |
| `rematch` | The root and every active frame below it are abandoned, the work item keeps its own resources, and the closing value is `Rematched` with no heir. Then `close` |
| `cancel` | A person's `cancel` at an escalation that the run waits for: a run that is not closing is abandoned as by `stop`, a run closing as `Rematched` gets the closing value `Stopped` with no heir, and a run closing as `Exit`, `Failed` or `Stopped` keeps its ending and heir. It may mark the worktree as given up, and refuses nothing that `close` takes |
| `close` | Closes the run when nothing is left to undo or await, and says whether it did. A `Stopped` run plans the cancel path's job instead |
| `cancelled` | The end of the cancel path's job, done or given up: the `cancelled` interaction, and the close as `Stopped` |

Each of the five endings refuses a run that is closing already, in the state or in the plan, and a run without a root frame, and a refusing rule leaves the plan as it was. `close` refuses a run with no closing value, the plan's before the state's, so a later step closes a run whose closing value is stored, once its last rewind has ended ([Rewinds](#rewinds)). `cancelled` refuses a run with no closing value in the same way (`EndingError::NotClosing`), and `cancel` refuses nothing that `close` takes.

**What a hand-over gives the escalation.** The frames and their jobs end first, so a deleted human call's assignment has gone to its own frame. Then the heir receives every resource of the run and of the work item, including those of frames that an earlier restart abandoned, except an assignment that a frame owns, which is due for release ([point 10](#how-a-plan-meets-the-queue)), a resource that an interaction owns, a resource of a rewind chain's frame, and the resources of the rewind chain that is running. That is the chain of a live job at a rewind place other than an assignment release; its resources are those that the chain undoes as a whole ([Rewinds](#rewinds)). The closing value is `Failed` with the heir.

**A PR left for recovery.** After a root exit, when the work item owns a PR of `open_draft_pr`, the run's results report no committed merge, and no `await_merged` of the item is live or planned, the plan inserts one, blocking `release`. One wait covers the item, so a second exit for the same PR plans none. The PR of `propose_glossary` carries a glossary change, never the work item's own, so nothing waits for it. The engine does not know whether the PR is still open; whoever ends the wait judges its state, also when it was closed without a merge ([#1253](https://github.com/mintswarm/mintswarm/issues/1253)).

**The closing rule** (`close`). Something is left to undo or await while an abandoned frame owns a resource, a frame owns an assignment, a live call job of the run other than the finished one is not deleted by the plan, such as a late job or a rewind job, the plan inserts a call job, or a live `prepare` is leased. A run closing as `Stopped` with nothing left goes through the cancel path, which blocks `release` until its own end closes the run ([The cancel path](#the-cancel-path)). Otherwise the plan closes the run with its ending, which stores the outcome and releases the ownership ([point 11](#how-a-plan-meets-the-queue)), and deletes an unleased live `prepare` as `withdrawn`. After `Rematched` the same plan clears the item's pins and inserts a `pin` that names the ended run and a `prepare` that waits for it through a `pipeline` edge, as at a first entry, both blocking `release`.

| Ending | Closing value | Outcome stored | Recorded by core as | Frames | Resources | What blocks `release` | What ends that |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Root exit | `Exit` | The outcome, `done` when the root falls off its end | `EndedBy::Exit` | Inner active frames abandoned, the root left | The root's to the work item, but an assignment | The `await_merged` for a PR of `open_draft_pr` without a committed merge; none without one | The PR's merge or close ([#1253](https://github.com/mintswarm/mintswarm/issues/1253)) |
| `stop` after an `escalate` | `Failed` | `failed` | `EndedBy::Engine` | Every frame left, none abandoned | Everything of the run and the item to the open escalation, but a due assignment | That escalation, live and undeleted | A person's answer ([#1253](https://github.com/mintswarm/mintswarm/issues/1253)) |
| The same, the escalation answered | `Failed` | `failed` | `EndedBy::Engine` | The same | Everything to a new escalation | The new escalation, by an `interaction` edge | A person's answer |
| A status uncaught at the root | `Failed` | `failed` | `EndedBy::Engine` | The same | Everything to a new escalation, whose cause names the status | The new escalation, by an `interaction` edge | A person's answer |
| `stop` without an `escalate`, or a person's `cancel` | `Stopped` | `stopped` | `EndedBy::Engine` | Every frame abandoned | Kept, to be undone; the item's by the cancel path | While the run stays open, the rewinds and then the cancel path's job, by a `pipeline` edge; after the close, the `cancelled` interaction, by an `interaction` edge | A person's decision on the `cancelled` interaction ([#812](https://github.com/mintswarm/mintswarm/issues/812)) |
| `rematch` | `Rematched` | `rematched` | `EndedBy::Engine` | Every frame abandoned | Kept, to be undone; the item keeps its own | The new `pin` and `prepare`, by `pipeline` edges. While the run stays open, the rewind jobs that the step's end phase plans ([Rewinds](#rewinds)), until the plan that closes it inserts the `pin` and `prepare` | The new entry |

Every job a plan inserts blocks `release` ([point 6](#how-a-plan-meets-the-queue)): an escalation by an `interaction` edge, an `await_merged`, a `pin` and a `prepare` by a `pipeline` edge. A root exit that settles inner frames, and a hand-over that waits for an assignment's release, leave the run closing; the rewinds and releases that the same step plans block `release` until the run closes.

### The cancel path

A run closing as `Stopped`, after a `stop` without an `escalate` or a person's `cancel`, is ended by the lifecycle cancel path, while it still holds its fence:

- **Its planning.** Once nothing is left to undo or await, `close` inserts the cancel path's job (`PlannedWork::CancelPath`), a plane job with no call site that blocks `release` by a `pipeline` edge, and leaves the run open. It is planned also when the work item owns nothing, so every stopped run ends the same way, and never a second time while one is live or planned. Its kind in the queue is `JOB_KIND_CANCEL_PATH`, and what it does, undoing what the work item owns with the default rewinds, is the built-ins' ([#1249](https://github.com/mintswarm/mintswarm/issues/1249)). The step knows it by its live work, `LiveWork::CancelPath`.
- **Its end** (`Finished::CancelPath`, through `cancelled`). The job ends, every stored resource the work item owns is retired, each live `await_merged` of the item is deleted as `withdrawn`, the plan inserts the `cancelled` interaction with nothing `left`, blocking `release` by an `interaction` edge, and closes the run as `Stopped`, deleting an unleased `prepare` as `close` does. The work item then owns nothing, and the interaction blocks `release` until a person decides ([#812](https://github.com/mintswarm/mintswarm/issues/812)).
- **Its give-up.** A cancel path's job that spends its retries is kept behind an escalation as any job outside a call. A `continue` or a `steer` re-opens it. A `cancel` deletes it and ends the cancel path as given up: nothing is retired, the resources keep their rows and stay the work item's, the `await_merged` goes as at its end, and the `cancelled` interaction names in `left` every resource the item still owns, since a job that spent its retries reports nothing of what it undid. The run closes as `Stopped`.

**Telling a root exit from the engine's ending.** A root exit's outcome is a name from the definitions, so it can be `failed`, `stopped` or `rematched` too. The closing value tells them apart: a root exit is `Exit` with its outcome, whatever the outcome's name, and the engine's endings are `Failed`, `Stopped` and `Rematched`. Core stores the difference as `EndedBy::Exit` against `EndedBy::Engine`, and the `pin` after a rematch names the run it ended, so an exit named `rematched` never reads as a rematch.

## How an invocation runs

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rules are in `engine::invocation`, and `engine::step` calls them ([How a step walks](#how-a-step-walks)). [pipelines.md §6.2](pipelines.md#62-routing) gives the hook order.

An invocation is one call at one place in one frame: its hooks and its own work. `Invocations` holds the compiled program, the stored state, the opening run and the job whose end the step handles. Each rule appends to the step's plan, reads the run through the view, and leaves the plan as it was when it refuses.

| Rule | What it does |
| --- | --- |
| `plan_call` | Plans a call's `before` batch and its own work |
| `advance` | A call job has ended with an outcome, a status or a suspension: it records what it must, plans what follows, and says how the invocation goes on |
| `go_on` | Goes on with a hook's batch after the hook |
| `ended_with` | Plans the `after` batch of a call whose own work ended outside a job: a sequence whose frame has left |
| `fail_batch` | A hook's status that its routing does not catch ends its batch and becomes its holder's status |
| `answered` | An `answer` interaction has been answered: the jobs it blocks are re-opened with their attempts kept |

A rule gives `Goes` when the invocation goes on by itself, `Enter` when the next element is a sequence whose frame the step enters, `Outcome` or `Status` when a call has a recorded result whose routing the step runs, and `Kept` for a suspended job.

**The batch order.** For a call at place `P`:

- its `before` batch is the call site's `before` chain, then the action's, then the call's own work;
- its `after` batch for the outcome `o` is the action's `after` chain, then the call site's, then the dispatch of `o`.

Only the calls of a chain are hooks. A hook's place is `P` with one step more, whose index tells two hooks of one action apart, and an `after` hook's step holds the outcome still to be dispatched.

**Planning ahead.** A batch is planned as jobs together, each blocked by the one before it through a `pipeline` edge, a hook's own `before` hooks before it. The walk goes on past a hook's own work to the next element of the batch around it, and stops:

- before the own work of a sequence, a sequence hook included;
- before a call whose binding fails with `provided_absent`;
- at a dispatch, and after the own work of a call that is no hook.

It resumes at the stop once the jobs before it have ended. When nothing could be planned before the stop, the rule gives `Enter` for a sequence, and records `failed` at a call that cannot be made, which then goes where that call's routing sends it. Each hook is bound when it is planned. A hook reads call sites' outputs, never another hook's, so nothing it reads changes while it waits.

**What a planned call job carries:** its frame and place, its bindings, its executor and whether it needs the run's worktree, whether it is an assessment, its call site's timeouts ([Timeouts](#timeouts)), and as its starting attempts those that failovers have charged to its call (`charged_attempts`). An agent or a command call runs on the runner in the worktree, a human call is a person's, and a built-in runs where its signature says: `commit`, `push` and `merge_work_branch` on the runner in the worktree, `index_corpus` on the runner without it, `await_children` as an observed fact, and every other on the plane. A runner job that does not need the worktree, such as `index_corpus`, which syncs the runner's own corpus, must still run on the run's home runner, where that corpus lives: the writer binds it there, as it binds every runner job but a read-only agent's ([point 16](#how-a-plan-meets-the-queue)).

**The queue around it.** Every planned job blocks the item's `release`. The first job of a batch, the one with no predecessor in the plan, also waits for a `prepare`: the newest one the plan inserts, by its index, as a failover inserts one, else a live one that the plan does not delete, so the first jobs of an entry wait for it and later ones do not.

**The assessment** ([point 15](#how-a-plan-meets-the-queue)). In the mode `judged` or `shadow`, a `check_verdict` call's own work is two jobs at its place: the assessment's, with the executor and worktree need of the action its `assessment` param names and the call's bindings, whose inputs are the assessment's, and, blocked by it, the call's plane job. Both start with the call's charged attempts. In any other mode, and without one, the own work is the plane job alone.

- **The assessment ends with an outcome.** Nothing is recorded, and the waiting plane job gets the verdict's sha256 in its payload. An outcome without a `verdict` output is refused. The plane job's own end records the call's one result and its one `verdict` revision.
- **It ends with a status.** The status is the call's: the waiting plane job is deleted as `withdrawn`, the status is recorded once at the call's place with the call's bindings as its `read`, and the call's routing applies.
- **It is not expanded yet.** An assessment that is a sequence, has hooks or load-time params, or that the program does not define, fails the call with the cause `unexpanded_assessment` before any of its hooks, until [#1249](https://github.com/mintswarm/mintswarm/issues/1249) has the loader expand it.

**Advancing** (`advance`), with the bindings the job carried, which the writer reads from its payload:

- **The own job ends with an outcome.** Its revisions are recorded, then its result with the `read` of its bindings, what it produced, its facts and the resources it made, with the owners the caller gives. The `after` batch is planned, bound to the revisions just recorded, and its last job blocks each live job that the finished job blocked but `release`, so a hook's `after` hooks run before the next element of the batch around it. With no `after` hook, the outcome is dispatched at once.
- **The dispatch of an outcome.** At a hook whose routing for the outcome is empty, the batch goes on by itself. At any other hook, and at a call that is no hook, the rule gives `Outcome`. The last `after` hook's end dispatches the outcome its batch holds at the call that holds it.
- **A job ends with a status.** It is recorded at the job's place. When its routing catches it, the rule gives `Status`; otherwise a hook's status goes to `fail_batch` of its holder, and any other call's is given as `Status`.
- **`fail_batch`** deletes, through `end_job`, every live unleased call job of the holder's batch, its own work included, so a deleted human call gives its assignment to its frame. It records the holder's status, with the `read` of its first result, else of binding it again, and the holder's routing applies, one level up again when it is itself a hook. In an `after` batch the outcome still to be dispatched is dropped.
- **A job suspends.** It is kept, nothing is recorded and nothing behind it is deleted. It stays blocked by the interactions still open on it, which their opener links; each of them that does not block `release` gets that edge. The step plans no interaction, and with none open the kept job is ready at once.
- **The answer** (`answered`) ends the interaction, gives what it owns to its call's frame, and re-opens each unleased call job it blocks with `Attempts::Keep`. The same job, with its payload and bindings, then reaches its next attempt. Neither the suspension nor the answer charges an attempt.

### What the step relies on

`engine::step` relies on these rules as follows:

1. **A hook's own routing.** When a hook's outcome has a chain, or its routing catches its status, the rule gives `Outcome` or `Status` for the hook. The step plans that chain, links it before the live jobs that the hook's ended or deleted job blocked but `release`, and calls `go_on` when the chain has ended. The same holds for the work it plans after `Enter`, and for a handler of a call whose batch `fail_batch` ended. When a handler passes a hook's status up, the step calls `fail_batch` for the hook's holder.
2. **A sequence hook.** Once its frame has left and its result is recorded, the step calls `ended_with` with its outcome.
3. **Late jobs.** `advance` refuses a late job's end. The step that handles it records its result, marked late, from what its job carried ([Which ending records a result](#which-ending-records-a-result)).
4. **Resources.** The step gives the resources a job made with their owners, as [the owner rule](#owners) says, since the built-ins that make them are [#1249](https://github.com/mintswarm/mintswarm/issues/1249)'s.
5. **Assignments.** The step's end phase adds the edges of [point 10](#how-a-plan-meets-the-queue) into each `assign` job a plan inserts ([Rewinds](#rewinds)).

## How a step walks

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The step is `engine::step` in `engine::step`, `engine::walk`, `engine::control`, `engine::rewind`, `engine::timeout` and `engine::failover`. Only the tests of [the engine writer](#the-engine-writer) call it before [#1253](https://github.com/mintswarm/mintswarm/issues/1253).

`step` takes the compiled program, the run's state, the run that opened it, when there is one, and what has just finished, and gives `Planned`: a plan, or `Closing`, the refusal of an input the closing run no longer takes. It changes nothing itself.

### What has finished

- **A job's end** (`Finished::Job`), with its bindings and its result. A late job's end records its result, marked late, gives what it made to [the owner](#owners) of its frame's resources by `late_owner`, and plans no call, but its step runs the end phase, which may plan rewind and release jobs ([Rewinds](#rewinds)). A default rewind job's end does not go through `advance` either ([Rewinds](#rewinds)). Any other end goes through `advance` ([How an invocation runs](#how-an-invocation-runs)), whose refusal of a job with no verdict is the step's own error.
- **An interaction's answer** (`Finished::Answered`), which goes through `answered`.
- **A spent job** (`Finished::Spent`), a prepare, an await or another plane job that spent its attempts. It is kept, and an escalation that it and `release` wait on is inserted.
- **A due timeout step** (`Finished::Timeout`) of a waiting human call, which runs the step's chain ([Timeouts](#timeouts)).
- **A lost home runner** (`Finished::HomeLost`), naming the call job or the `prepare` that waited for it, which plans the failover restart ([Failover](#failover)). No job ends.
- **An escalation's answer** (`Finished::Escalation`), `continue`, `steer` or `cancel`. The escalation ends. A `continue` or a `steer` re-opens each kept job it blocks with `Attempts::Reset`, and a `cancel` gives them up. When nothing waits on it, every answer ends only it, and while the run is closing the step gives the closing refusal instead. A failed rewind's escalation is told apart from the others by its cause, `rewind_failed`: a `continue` or a `steer` runs the chain again, also while the run is closing ([Rewinds](#rewinds)), and a `cancel` gives it up ([Answers to an escalation](#answers-to-an-escalation)).
- **The end of the cancel path's job** (`Finished::CancelPath`), which closes a stopped run ([The cancel path](#the-cancel-path)). A job that is not a live cancel path's job is refused with `UnknownJob`.

### Routing

An own job's outcome routes by its call's routing: the site's chain for it, else the action's, else the `default` chain. An outcome the call does not declare is the status `failed`; the resources and facts the job reported with it are kept, the resources owned as for any outcome and the escalations blocking `release`. An outcome with no chain, or an empty one, goes on from the place. A default rewind job's outcome never routes by the making call's routing: it declares only `done` ([Rewinds](#rewinds)).

### Going on from a place

After a call, the walk goes on from its place: at a call site, to the next site, or, past the last, to the frame's leaving with `done`; in a hook batch, by `go_on`; in a chain, to the chain's next entry. An exhausted chain that an outcome started goes on after its holder, one that a status started passes the status up, and an exhausted `exceeded` chain goes on past its root site. An exhausted rewind chain retires its resources instead of going on after its holder ([Rewinds](#rewinds)).

### Owners

The resources a job made go to the call's frame. Those an `assign` hook made go to the own job of the human call whose `before` batch holds it, an interaction that holds them while it waits. A human call's own job that ends with an outcome or a status gives its assignments to the call's frame. A late job's go to the owner `late_owner` gives. What a job of a rewind chain or a default rewind makes goes to the work item, an `assign` resource excepted ([Rewinds](#rewinds)).

### Statuses and chains

A status routes by the site's `on_status`, else the action's. A hook's status that nothing catches goes to `fail_batch` of its holder. Any other call's leaves its call list: a sequence frame's is recorded at the place that entered it, in the parent, and routed there; at the root it goes to `escalate_uncaught`. A status that leaves a rewind chain is a failed rewind instead: it never leaves the abandoned frame's call list and never reaches `fail_batch`'s holder or `escalate_uncaught` ([Rewinds](#rewinds)). A frame stays active until a control expression ends it.

A chain plans its calls one at a time, and acts on its control expressions. In a rewind chain each of them, `stop` and `rematch` included, ends that chain only and changes no frame, hold or run; in a sequence frame that a rewind chain's call entered, `stop` and `rematch` do the same, and the other expressions act on that frame ([Rewinds](#rewinds)).

- **`skip`** settles the frame and goes on past the root site; in an `exceeded` chain, the hold ends as `skip`.
- **`skip_to`** settles the frame and goes on at the target site.
- **`restart`** transfers control backward through the guard. Ahead, the walk goes on at the target. Cancelled, the `exceeded` chain of the guarded call starts and the hold keeps the resets. Refused, the status `failed` routes as `RefusedTo` says.
- **`exit`** settles the frame and leaves it with the outcome.
- **`stop`** stops the run, or hands it over to the escalation of the latest `escalate` before it in the chain.
- **`do_step`** ends the hold as `do_step`, applying its resets, and goes on at the guarded site.
- **`rematch`** rematches the run.

### Sequence frames

Calling a sequence pushes a frame, entered at pass 1 with no counters, and plans its first site. When it leaves, the sequence call is bound again, its declared outputs are copied to its place, its outcome is recorded there, and the outcome routes at that place in the parent. A sequence hook's leaving goes on by `ended_with`.

### Rewinds

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rules are in `engine::rewind` and the end phase of `engine::step`. [pipelines.md §6.7](pipelines.md#67-effects-scopes-and-rewind) is the language's rule.

**The end phase.** After the walk, after a late job's end and after an escalation's answer, the step runs one end phase over the run view: the state and the plan so far, without the resources the plan retires. Every ending of the step has taken effect by then, so the endings still come before new work. In order, it escalates a failed rewind, starts the next chain when none is running, holds back the jobs that wait for the rewinds, plans the due assignment releases, adds the edges into each new `assign` job, and calls `close` while the run is closing.

**Which chain undoes a resource.** A chain is named by its frame, the place of the call that holds it, and whether it is a default rewind. A resource's chain is found from the result that made it:

- an `assign` resource is undone by its own default rewind, its assignment release;
- a resource whose making call's action has a `rewind` chain is undone by that chain;
- otherwise by the chain of the innermost action in the making place's steps (its outcome, status, `before` or `after` chain) that has one, else by the default rewind of the making call;
- a resource made at a site of a sequence frame is undone by the chain of the sequence call that entered the frame, when it has one, else by the default rewind of the making call.

The resources that one invocation made share one chain and are retired together. Two invocations of one action, from two hooks of one call site or in two passes, are two chains. What is still owed is read from the state: the resources that an abandoned frame owns, and every `assign` resource that a frame owns. The next chain is the one of the newest resource still owed, an assignment excepted, and one chain runs at a time.

**The walk and the ends of a chain.** A rewind chain is walked as a chain of its holder, at the holder's place with a `rewind { run }` step, in the holder's frame, by the step's own rules for calls, hooks, routing, sequence frames and bindings. When it runs out, or a control expression in it takes effect, its resources are retired in that plan, and the end phase starts the next chain in the same plan. A control expression in a rewind chain ends that chain only; no frame, hold or run changes. So do `stop` and `rematch` in a sequence frame that a call of the chain entered, below it at any depth; that frame's other expressions act on it as in any frame. While a chain runs, each job that waits for the rewinds is blocked by its jobs, and the next chain's first jobs take over those edges.

**The default rewind job.** A resource whose chain is a default rewind is undone by one call job that the end phase inserts itself, never through `plan_call`, so the making site's hooks never apply. It is a `PlannedWork::Call` in the making result's frame, at the making call's place with a `rewind { run }` step at index 0 ([point 14](#how-a-plan-meets-the-queue)), with empty bindings, executor `Plane`, no worktree, no assessment and 0 attempts, and one `pipeline` edge into `release`. The built-in decides what the rewind does. Its end is handled before the owners, the unknown outcome and `advance`, so the making call's routing and `after` hooks never apply to it. It declares only `done`, which retires its resource; any other outcome is the status `failed`, which is a failed rewind.

**Failed rewinds.** A status that leaves a rewind chain, from a call whose retries are spent or from a handler that passes it up, is a failed rewind. In that step the plan inserts an escalation with the cause `rewind_failed`, which names the chain by the frame and place of the call that holds it. The escalation blocks `release`, the jobs that wait for the rewinds and the first job of the chain's rerun, planned at the next run number. The resources stay until the rerun has ended. Only the escalation that carries this cause is a failed rewind's: an `escalate` call's escalation, a hand-over's heir or any other is never taken for one. Answering it with `continue` or `steer` ends it, also while the run is closing, and the rerun becomes ready. When the rerun's first entry fails at once too, as when it cannot bind, no rerun is planned and no further escalation is raised; the escalation then also blocks the first call jobs the plan inserts outside a rewind chain, which no rerun holds back. Only its answer lets the chain run again. Until then, an end phase that reaches the chain as the next one owed, after a late job, a release or any other job has ended, stops there: it neither starts the chain nor raises another escalation, the older chains wait behind it, and the escalation holds back the calls that wait for the rewinds. A newer chain, such as the chain of what a late job has made since, still runs. The answer ends the escalation, and the end phase plans the chain again once no newer chain runs or is owed; the chain that runs holds back the calls the escalation blocked, so they wait for the failed chain too. Answering any other escalation never reruns a chain. A call of the chain with an output has a revision of its own in each run.

**Assignment releases.** An `assign` resource that a frame owns is due for release when no release of it is live or planned; the end phase plans its default rewind, the assignment release, whatever the frame's status. A release holds back no call and no other chain, and a failed release's escalation blocks only `release` and its rerun; when a release reruns, the rerun takes over the failed release's edges. Every `assign` job a plan inserts is blocked by each live or planned assignment release, and by each late `assign`, whose release takes over that edge when it ends.

**Closing.** A run that is closing stays active while an abandoned frame owns a resource, a frame owns an `assign` resource, or a rewind, release or late job is live or planned. The step whose end phase finds none closes it with its ending, as [the closing rule](#how-a-run-ends) says; after a `rematch` that plan inserts the new `pin` and `prepare`.

### Timeouts

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rules are in `engine::timeout`, `engine::step`, `engine::control`, `engine::walk` and `engine::ending`. Nothing finds a step due in the live plane before [#1253](https://github.com/mintswarm/mintswarm/issues/1253), which also reads when an interaction job became unblocked, and [the engine writer](#the-engine-writer) stores the clocks and marks in the human call's payload. [pipelines.md §6.9](pipelines.md#69-timeouts-and-interpolation) is the language's rule.

**The due rule.** `due` takes the run's state, the human call's own job, the time its interaction job became unblocked and the time now, both as `PlaneTime` values the caller gives, since the engine reads no clock. It gives the lowest step that has not fired and whose duration has passed since the unblock, or none. No step is due while the unblock time is unknown, while a live job blocks the call, as its `before` hooks do, for a call that is late, has timed out or is an assessment, or while a timeout chain of the call runs: a live job that is not late stands at a place below the call's through a `timeout` step, in its frame or in a frame entered from such a place. A step that falls due while an earlier step's chain runs therefore fires late, once that chain has ended.

**Firing a step.** `Finished::Timeout` names the call's own job and the step. The step checks everything `due` checks but the time, and refuses a step that is not due by the state with `NotDue`, so a wrong input never fires a step twice. The plan marks the step fired on the waiting job, ends no job, and runs the step's chain from its start at the call's place, with no finished job; the end phase follows. A chain that runs out leaves the call waiting, as after an `escalate`.

**Every wait a timeout chain ends is `deadline`.** The human call's deletion has the reason `deadline` whatever ends the chain, and its outputs stay absent:

- **A control expression in the chain**, at any depth below the call's place in its frame, ends the call through `end_job` as `deadline` before it acts: its assignment goes to its frame, where it is released, and the interactions that block it are withdrawn. This holds for `skip`, `skip_to`, `restart`, also when the guard cancels it or the barrier refuses it (contract 5), `exit`, `stop` and `rematch`. A `stop` or a `rematch` in a frame that a call of the chain entered, at any depth, ends the call the same way, since it ends the run.
- **A status that leaves the chain** marks the call timed out in the same plan, before the status leaves the call list. Handlers above may run first, so the call stays; whatever deletes it later, in that plan or a later one, an enclosing restart, an uncaught status's end of the run or any other ending, deletes it as `deadline`.
- Everything else that the same plan deletes is `withdrawn`, and so is a human call deleted by an abandonment that no timeout led to, or because its `before` hook failed.

The `deadline` end relies on a human call's own job never being leased, so that `end_job` deletes it rather than marking it late.

**The answer ends the wait.** A person's answer to a call whose timeout chain runs ends that chain before the answer advances the call: each active frame that a call of the chain entered is abandoned, and each live job of the chain ends through `end_job`, so an unleased one is deleted as `withdrawn` and a leased one is marked late, which ends without routing anything. An escalation that the chain raised stays for a person. An escalation that a timeout raised and that outlives an answered approval blocks `release` until it is answered too. An answer to a call that has timed out comes late: its result is recorded, marked late, and routes nothing, its assignment goes to its frame and is released, and the call jobs it held back in the frame the status left end through `end_job`, as that frame's ending would end them.

**The attempt timeout.** A planned agent or command job carries its call site's `timeout`, and none when the site sets none. The runner stops an attempt at it ([#1248](https://github.com/mintswarm/mintswarm/issues/1248)), and an attempt that runs out is an ordinary failed attempt, retried like any other.

### Failover

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rule is in `engine::failover`. `PgJobQueue::lost_homes` reports a lost home: a run with a bound job whose home has been away past the [affinity grace](job-queue.md#assignment) while another runner fits it, one job per run; its live caller is planned with [#1253](https://github.com/mintswarm/mintswarm/issues/1253). [The engine writer](#the-engine-writer) clears the home, writes an edge from a new `prepare` into a leased rewind job, and clears the `home_away_since` stamps of the marked jobs (`home_waits`), so their wait for a home starts afresh. [pipelines.md §6.6](pipelines.md#66-passes-revisions-and-evidence) is the language's rule.

`Finished::HomeLost` names the job that waited for the run's home runner when the home was lost, with the run's worktree and unpushed commits. The step refuses with `UnknownJob` a job that is not live, is leased, or is neither a call job nor a `prepare`: only those wait for a home, and a job that waits holds no lease. The plan ends no job, and holds, in this order:

1. **The home is cleared** (`clear_home`), in every case, so that nothing the plan plans is bound to the runner that is gone. The runner that takes the new `prepare` becomes the next home.
2. **Every live unleased `prepare` is replaced.** It is deleted as `withdrawn`, the waiting job included when it is one, with the unleased interactions that block it but an escalation and a `cancelled` one. The engine does not tell a failover's `prepare` from the entry's or a rematch's: each prepared the worktree on the home that is gone, so no flag marks one. Before the first push the replacement starts from the commit an entry's `prepare` would use, so replacing that one loses nothing. A leased `prepare` is left alone and waited for at the close, as a late job is.
3. **The charged call.** A call job that is not late charges its own call. A `prepare` charges the first call job of no rewind chain that it blocks, else the first rewind job it blocks, else nothing. A late job is deleted with the interactions that block it, and charges nothing.
4. **The current frame** is the waiting job's, for a call job of no rewind chain that is not late, and otherwise the deepest active frame of no rewind chain. A run with none, as a closing run, restarts nothing.
5. **The target.** After the last push that is not late, the target is the lowest position of a site with a result that is not late in the frame's current pass, recorded after that push. With no such push, it is the lowest position of a site with any result that is not late, in any pass. With neither, it is the frame's own position. A result of a frame below counts at the site that entered it, and one of a rewind chain does not count.
6. **A new `prepare`** from the last push, late or not, or with no head before the first push. It blocks `release`, and the redone call and every other first job of a batch the plan inserts wait for it, by its index.
7. **The charge.** One more than the attempts charged so far (`charged_attempts`). Below `ATTEMPT_CAP` the plan records a lost attempt at the charged call's frame and place, before the frame restarts, so the redone call's job starts with it. At the cap it records `failed` with the cause `home_lost` and the `read` of binding the call again, deletes the call's live job with what blocks it, and routes the status as the call's statuses go. What that status leads to waits for the new `prepare` too.
8. **The restart,** unless the cap was reached and the charged call stands in the current frame: the frame is cleared as a `restart` clears it, its hold dropped (`ExceededEnd::CutOff`), and its next pass started at the target, as a backward transfer that raises no counter, and the walk plans the target. Unlike a `restart`, it crosses a committed merge: one after the last push is lost with the worktree, and is redone.
9. **The rewind chains go on.** Each live rewind job that the plan does not delete and whose call runs on the runner, a leased one included, is blocked by the new `prepare`; the `capacity` interactions that block it are deleted, and it is marked so that its wait for a home starts afresh (`home_waits`). It keeps its own queue attempts: the engine's cap counts the charges in the results.
10. **The end phase** runs with no finished job. It holds the redone call back behind the running chain, escalates a chain that the cap has failed with `rewind_failed` and plans its rerun at the next run number, where the charge does not follow, and closes a closing run once nothing is left ([Rewinds](#rewinds)).

**A failover that closes the run.** A `failed` at the cap that nothing catches can close the run in the failover's own plan. That plan is built again without the new `prepare`, so no `prepare` outlives the closed run, and every other failover plan holds exactly one, but in a run that has given up its worktree: its closing value's `worktree_lost` mark plans no new `prepare` at all ([Answers to an escalation](#answers-to-an-escalation)).

**Only reported pushes.** The engine knows the pushes that recorded results report (`last_push`). A push that went through but was not reported when the failover was planned, by the waiting job or by a late job, leaves the remote ahead of the new `prepare`'s head. The redone push then meets a stale lease and is refused; the remedy is the push built-in's ([#1248](https://github.com/mintswarm/mintswarm/issues/1248)).

**Before the first push.** Section 8.2 of the design of [#952](https://github.com/mintswarm/mintswarm/issues/952) restarts at the first call site of the current pass. Before the first push nothing the frame committed has survived, in whichever pass, so the failover restarts at the first call site that ran in any pass instead.

### Answers to an escalation

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The rules are in `engine::cancel`, with the run-ending rule `cancel` in `engine::run_end`. An escalation that no active run takes is answered under [#1253](https://github.com/mintswarm/mintswarm/issues/1253), and a `cancel` of a work item given anywhere else under [#812](https://github.com/mintswarm/mintswarm/issues/812).

A person answers an escalation with `continue`, `steer` or `cancel`. What the answer does depends on what waits for the escalation:

| The escalation | `continue` or `steer` | `cancel` |
| --- | --- | --- |
| A failed rewind's, whose cause `rewind_failed` names its chain | It ends, and the chain runs again from its start, its rerun planned behind it or by the end phase, also while the run is closing ([Rewinds](#rewinds)) | It ends, the run ends by the `cancel` rule, the chain is given up with its rerun, and the call jobs it held back end through `end_job`. The end phase runs the other rewinds and the releases, and the run closes, a stopped one after the cancel path |
| A kept `prepare`'s, the entry's or a failover's | It ends, and the `prepare` is re-opened with its attempts reset | It ends, the `prepare` is deleted with the interactions that block it, and the run has given up its worktree: the closing value is marked `worktree_lost`. Each rewind chain whose job on the runner the `prepare` blocks is given up, and the run ends by the `cancel` rule |
| The cancel path's kept job's | It ends, and the job is re-opened with its attempts reset | It ends, the job is deleted, and the cancel path ends as given up: the run closes as `Stopped` ([The cancel path](#the-cancel-path)) |
| Any other kept job's, such as an `await_merged` | It ends, and the job is re-opened with its attempts reset | It ends, the job is deleted with the interactions that block it, and the run ends by the `cancel` rule |
| One that nothing waits for: an `escalate` call's, or a hand-over's heir | It ends, and what it owns goes to the frame of the `escalate` call that raised it; while the run is closing, the step gives the closing refusal instead | The same |

**The `cancel` rule** ends the run as a `stop` without an `escalate` would. In a run that is not closing, the active frames, those of a rewind chain excepted, are abandoned and their unleased call jobs deleted, the waiting call included, and the closing value is `Stopped`. A run closing as `Rematched` becomes `Stopped`, so no `pin` is planned. A run closing with any other ending keeps it, and its heir: what a cancel gives up goes to the work item after a root exit, and to the escalation that received the rest after a hand-over.

**The chain give-up rule** (`give_up_chain`) is the one way a chain is given up. Every live job of the chain that the plan does not delete ends through `end_job`: an unleased one is deleted, and a leased one is marked late, so that the run closes only once it has ended, as a late job. Every active frame that a call of the chain entered, at any depth, is abandoned, the deepest first, so that its assignment is released; the chain's holder frame has already been abandoned. The resources that the chain still owes go to the receiver of the closing value, its heir or else the work item, so that no rewind plans the chain again.

**A run without a worktree.** Once the closing value marks the worktree as given up, a rewind chain that comes to a bound job is given up wherever the step plans call jobs: a call's `before` batch and own work, an `after` batch, the next element of a hook batch, a batch's failure, a sequence's `after` batch once its frame has left, and an answered suspension. Each such rule runs on a draft first (`or_give_up`), and when the jobs it planned include one of a rewind chain that runs on the runner, every job it planned is dropped with its edges, whatever else it did, such as recording the finished job's result, stays, and the chain give-up rule applies, the frame the walk stands in among the frames it abandons. A chain whose jobs run on the plane, such as a default rewind, still undoes its resources. A failover in such a run plans no new `prepare`; a late bound job that waits for the lost home is deleted as before.

## How a run enters

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The entry is `engine::entry` in `engine::entry`, and its writer is `EngineWriter::enter` ([The engine writer](#the-engine-writer)), which only tests call before [#1253](https://github.com/mintswarm/mintswarm/issues/1253). [pipelines.md §6.3](pipelines.md#63-control-expressions) gives the `rematch` and its lineage, and [§6.8](pipelines.md#68-triggers) the trigger precedence.

`entry` turns a pinned work item into a run of the pipeline that its issue's triggers select, into an escalation, or into no run. It is pure, as the step is: it makes no id, reads no clock and does no I/O.

**What it reads** (`Entry`):

- the new run's id, which the caller mints, since a plan that settles the run in its first steps names it, as a `rematch`'s `pin` does;
- the issue's type, its labels and whether intake trust holds for it (`IssueFacts`);
- after a rematch, the rematched run, as `previous_run` reads it, and that run's stored run lineage, each run with its pipeline name. The stored lineage holds the runs the rematched run was rematched from, never the run itself, and the entry appends it, with the pipeline it reads from that run's root frame. The writer reads the rematched run from the `pin`'s payload: a `pin` that names no run gives no rematched run and an empty lineage, also when an earlier run of the item ended by an exit named `rematched`;
- the `pin` whose end it handles, the item's live jobs, its `prepare` and `release` among them, and what the item and its interactions own.

**The selection.** The `issue` triggers of the program's pipelines select by `select_issue`: the matching trigger whose label set strictly contains every other matching one's. Each of the three results ends the `pin`: the plan's `finished` is `Ended`.

- **No match.** The earlier run is not the entry's to change: the plan that closed it as `Rematched` inserted the `pin`, and it closed only when no abandoned frame owned a resource, so its frames' resources were undone. Entry leaves it as it is. When the item owns no resource and no live job but its `prepare`, its `release` and the `pin` blocks its `release`, the plan deletes the `prepare` and the `release` as `withdrawn`, and no run starts (`NoRun`). Otherwise it inserts an escalation with the cause `unmatched` that blocks `prepare` and `release` through `interaction` edges and receives what the work item owns, and deletes nothing (`Escalation`). The item stays in the queue until the person's answer frees it ([#1253](https://github.com/mintswarm/mintswarm/issues/1253)).
- **A match in the lineage.** When the selected pipeline is that of a run of the lineage with the rematched run appended, no run starts. The plan inserts an escalation with the cause `lineage`, naming the pipeline and the newest run of the lineage that ran it, with the same edges, and it receives what the work item owns, as the `unmatched` one does (`Escalation`).
- **Any other match** starts a run (`Run`), with its pipeline and its run lineage: the stored lineage's runs followed by the rematched run, which the writer stores as the new run's. The plan enters the root frame at pass 1 and plans its first site with the step's own walk, with no opening run and the rematched run as `previous_run`. Every planned job blocks `release`, and the first of the batch waits for `prepare` ([How an invocation runs](#how-an-invocation-runs)).

**The first call reads the rematched run.** Its bindings, those of its hooks and the inputs of a first call that is a sequence resolve `previous_run` by the rule of [the bindings](#the-view-and-the-bindings), so they read the rematched run's latest revision. A reference whose revision the rematched run lacks gives the call `failed` with `provided_absent`, and that status goes where the step sends it, in the same plan: to a handler, or up to the escalation of a status that nothing catches ([How a run ends](#how-a-run-ends)).

**A run that settles in its first plan.** An uncaught status, a `stop`, an `exit` or a `rematch` reached at entry settles the run in the plan that admits it, and may close it. A run that closes there deletes the entry's own unleased `prepare` as `withdrawn` in that plan, as every closing deletes an unleased `prepare` (points 5 and 7 of [How a plan meets the queue](#how-a-plan-meets-the-queue)). The writer admits and closes such a run in one transaction.

**Pins that do not cover the program.** Before it calls the entry, the writer checks that the item's pin rows cover the program they record (`pins::rows_cover_program`, [Pins](projects.md#pins)): pins taken before every pipeline document and referenced file had a row do not. Such pins would give the run a definitions digest that misses those files, so the writer re-pins the item instead: in the transaction that ends the `pin` it clears the pins and inserts a new `pin` that names the same rematched run and blocks `prepare` and `release`, and calls no entry. The new `pin` takes pins that cover the program.

**What it refuses** (`EntryError`): a lineage without a rematched run, a rematched run without a single root frame that names its pipeline, a run that stands in the lineage twice (the rematched run included, so a writer that appends it itself is refused), a selected pipeline with no root call list, an item with no live `prepare` or no live `release`, and whatever the walk refuses.

## How a plan meets the queue

Every step follows this model. It says how a pure plan acts on jobs that are already in the queue, through the operations of [Writes in a caller's transaction](job-queue.md#the-postgres-store) in `crates/core/src/queue/`.

1. **One transaction.** The writer takes the queue's lock, loads the run and its live jobs (`item_jobs_in`), calls the step, and writes the finished job's end and the whole plan together.
2. **How a job ends.** A leased job ends under its fence (`end_leased_in`). An observed fact, and a job that is refused or has spent its retries, hold no lease, and end by id (`end_unleased_in`), which refuses a job that is gone, leased, cancelled or blocked, and an interaction with a [record](job-queue.md#interaction-records). A person's answer ends an interaction by the interaction's id (`answer_in`). It refuses a held interaction and a blocked one, such as a human call whose `before` hooks are unfinished, as a value, on which the writer rolls back ([How an answer is decided](job-queue.md#interaction-records)). A review seen on the tracker at a human call is answered the same way, with the ending `observed` ([approvals.md](approvals.md#reviews-that-end-an-approve_pr-call)), so a call behind its `before` hooks refuses it too. Any other ending that is not a person's answer, such as another observed one, goes by the job's id with its outcome (`end_interaction_in`), which also ends a held or a blocked interaction.
3. **What happens to the finished job.** It is deleted, or kept:
   - a suspended invocation, behind the interactions still open on it, whose opener writes their edges, since `suspend_in` writes none. The plan adds only their edges into `release` that are missing, and with none open the job is ready at once. An answer re-opens it with its attempts kept (`reopen_in` with `Attempts::Keep`);
   - a job outside any call that has spent its retries, such as a `prepare` or the cancel path's job, blocked by an escalation through an interaction edge that the same plan writes. A `continue` or a `steer` re-opens it with its attempts reset, and a `cancel` gives it up (point 12). `reopen_in` refuses a job whose `refused_at` is set, so only a job that spent its retries is kept: a refused job can be ended but not re-opened. What a refused `prepare` does instead is planned with the step.
4. **What else a plan may do to jobs.** It inserts jobs with their starting attempts (`insert_in`), adds edges (`link_in`) between new jobs, live jobs of the run, the kept job and the item's `prepare` and `release`, updates a live job's payload, and deletes live jobs as point 5 allows. The successors given to an end start at 0 attempts, so the writer inserts the plan's jobs first and ends the finished job after them. `replace_payload_in` replaces a whole payload, so a plan names the change and the writer applies it to the payload it read.
5. **What a plan may delete.** The list is closed, and each deletion says why: `deadline` for a human call whose wait a timeout chain has ended, however that chain ended it, and `withdrawn` in every other case.
   - The unleased call jobs, bound or not, of a frame that is abandoned or restarted, of a batch whose hook failed, and of a timeout chain whose wait is over. The `check_verdict` job behind a failed assessment is one of them.
   - An unleased `prepare` that a failover replaces, whether a failover, the entry or a rematch planned it, and an unleased `prepare` of the run when the run closes, the entry's own included when the run closes in the plan that admits it ([How a run enters](#how-a-run-enters)).
   - The late job that waits for a lost home, and the waiting call job, a rewind job included, whose call a failover fails at `ATTEMPT_CAP` ([Failover](#failover)).
   - A kept job that a person's `cancel` gives up, the cancel path's job among them, and the unleased jobs of a rewind chain that a `cancel` or a lost worktree gives up ([Answers to an escalation](#answers-to-an-escalation)).
   - With each of them, every open interaction that blocks it, whatever its kind and whoever opened it, as `withdrawn`, except an escalation, a `cancelled` interaction and a job of a rewind chain, which stay. The plan names each of them, a human call that blocks the job included, since the queue holds a human call as an interaction ([How a frame ends](#how-a-frame-ends)). `delete_unleased_in` would also withdraw them by itself with the jobs they block, so naming them is harmless. It leaves an escalation and a `cancelled` interaction open, and never takes a blocker that is not an interaction. It does not tell a rewind chain's human call from any other, and would withdraw it with a job that waits for the rewinds (point 9), so the writer deletes through `delete_unleased_keeping_in`, which keeps the live jobs of a rewind chain that the plan does not name. The writer passes the jobs of each reason in a call of its own. A plan that ends a human call as `deadline` names that call with that reason, since a named interaction gets the rule's ending, and the interactions that block the call go as `withdrawn`.
   - The `capacity` interaction that blocks a rewind job which a failover keeps. The job itself stays.
   - On entry without a match, the item's `prepare` and `release`, when the item owns no resource and no live job but its `prepare`, its `release` and the `pin` blocks its `release` ([How a run enters](#how-a-run-enters)). When the cancel path has ended, the item's `await_merged`.
   - Never any other rewind job, an escalation, a `cancelled` interaction or a leased job: `delete_unleased_in` refuses the whole call when one job is leased.
   - **A late job** is a leased job whose call is no longer wanted. It runs to its end, which records its result as late and routes nothing. What it made goes where its frame's resources went (`Endings::late_owner`), and an assignment it made goes to its call's frame. When it suspends instead, that is its end too: its result is recorded as suspended and late, the job ends, and the interactions that block it are withdrawn or stay as those of a deleted job.
6. **`release` waits for everything.** Every job a plan inserts blocks the item's `release` until it ends, interactions, rewinds and a new `pin` included, and so does the interaction that an `escalate` result names. New jobs and edges are written before anything ends or is deleted, so `release` never has a moment without a blocker, and the work item and its pins stay. No operation on a caller's transaction removes an edge, and none is needed: an edge goes with its blocker.
7. **`prepare` runs once per entry.** The first jobs of a run wait for it, and later jobs do not. Each job carries its own bindings, and `prepare` writes none. A failover replaces every live unleased `prepare` with a new one, from the last pushed head or, before the first push, from the entry's commit; the run's next call waits for it, and so does every first job of a batch planned while it is live, and every rewind job on the runner that the failover keeps. That `prepare` is deleted only in the plan that closes the run, or by a further failover; a failover plan that closes the run holds none, and one that is leased by then is waited for, as a late job is. The same holds for the entry's `prepare`: when the run settles and closes in the plan that admits it, that plan deletes it while it is still unleased, as it deletes a failover's `prepare` in the plan that closes the run ([How a run enters](#how-a-run-enters)).
8. **A status decides nothing until it is settled.** A frame that a status leaves stays active and keeps its resources while handlers run. It is abandoned only when a control expression takes effect at an enclosing call site; a `restart` whose guard cancels it, or that the barrier refuses, has not taken effect, so the end of the `exceeded` chain or of the next handler decides. A handler that runs calls and then passes the status up settles nothing. At the root, uncaught, or at a `stop` after an `escalate`, no frame has been abandoned for that status, so nothing is rewound and the escalation receives everything. The rules are in [How a frame ends](#how-a-frame-ends).
9. **Rewinds.** A resource is undone by a chain, and retired, its row deleted, when the whole chain has ended. What is still to be undone is read from the state: the resources that abandoned frames still own, run one at a time, the newest first. A job that waits for the rewinds is blocked by the running one, and each further rewind job takes over that edge. A rewind chain that a status leaves escalates; a `continue` or a `steer` runs it again from its start, and a `cancel` gives it up. A resource whose rewind is running is never moved, handed over or undone twice. A failover keeps a rewind chain: its live jobs on the runner wait for the new `prepare`, a leased one included, their `capacity` interactions go and their wait for a home starts afresh. The loss is charged to the chain's call, and at `ATTEMPT_CAP` the chain fails and escalates, and its rerun starts with no charge.
10. **An assignment belongs to its interaction.** When an interaction ends or is deleted, the same plan moves its assignments to the call's frame and starts their release. An `assign` resource that a frame owns is due for release, and nothing else records it; no leave, hand-over or root exit moves it, and it is not among the resources of point 9. What a late `assign` made goes to its call's frame too. Every `assign` job a plan inserts is blocked by each assignment release of the run that is still live, and by each late `assign`, whose release takes over its edge.
11. **Closing a run** is one write: it stores the outcome and releases the ownership, in the step that finds no rewind, late job or cancel path still running. Until then the run stays active, and the closing value keeps the outcome it will have.
12. **An escalation that received the run's resources keeps them.** A hand-over goes to the latest open escalation of the chain, or to a new one that the same plan inserts, and sets the closing value. An escalation that something waits for, a failed rewind chain or a kept job, is answered also while the run is closing: `continue` and `steer` run the work again, and `cancel` gives it up and ends the run as a `stop` without an `escalate` does, keeping a closing outcome other than `rematched`, so that no run is left without a way out ([Answers to an escalation](#answers-to-an-escalation)).
13. **A session's continued grants come last.** The writer makes them (`continue_in`) after the plan's last edge, payload change and deletion, just before the commit, and gives it the ids of the jobs the plan inserted.
14. **A call is known by its place,** never by its call path or its occurrence. A `CallPlace` holds the frame's pass, the call-list site and one step per chain between that site and the call. Together with its frame, a place names one invocation, and a planned job, a recorded result, a revision and an entered frame each carry one. The pass in a place is the pass of the frame. The place of a rewind chain's job adds a `rewind { run }` step to the place of the call that holds the chain; a default rewind's place is the making call's place with a `rewind { run }` step at index 0, which resolves to the making built-in itself.
15. **An assessment is part of its `check_verdict` call,** not an invocation of its own. In the modes `judged` and `shadow` the call has two jobs, the assessment's and behind it the call's plane job, both at the call's place; otherwise it has the plane job alone. The end of the plane job records the call's one result.
16. **Bound jobs.** The writer binds to the run (`jobs.bound_run`, through `bind_run_in`) each job it stores with the runner executor that must stay with the run's worktree: a command job, a runner built-in, `index_corpus` among them, and an agent job whose agent declares the `edit` capability, for an assessment the agent of the action its `assessment` param names. A read-only agent job, a plane built-in and a human call are not bound. It binds a failover's `prepare` only in a plan that keeps the run open: a closing plan's `prepare`, a rematch's or a failover's that rematches, belongs to the next run and is stored unbound. The entry's and a rematch's `prepare` are bound by the admission of their run: the entry write calls `bind_run_in` on the item's newest live `prepare` right after it admits the run. The first runner that claims a bound job of the active run becomes its home, and from then on the queue serves the run's bound jobs to the home alone ([Bound jobs](job-queue.md#assignment)). After a failover, which clears the home, the runner that takes the new `prepare` is the next home. An ended run keeps its home as a record, and that home binds nothing.

How each ending of a run closes it, and what blocks `release` after it, is in [How a run ends](#how-a-run-ends).

## The engine writer

**Status** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The writer is `crates/core/src/engine_writer/`. Only its tests call it: the assigner and the executors would pick up the jobs it inserts, so the production callers, the live `pin` handler's call of `enter` among them, and expiry calling it, come with [#1253](https://github.com/mintswarm/mintswarm/issues/1253).

The writer follows [How a plan meets the queue](#how-a-plan-meets-the-queue). `EngineWriter::write` takes a work item and what has finished, and in one locked transaction finds the item's active run and its fence from the owner row, loads the run, calls `engine::step`, and writes the finished job's end with the whole plan. It binds the plan's bound jobs to the run in the transaction of their insert ([point 16](#how-a-plan-meets-the-queue)). Every error rolls the transaction back.

| Input | The step's input | How the job ends |
| --- | --- | --- |
| `Leased`: a leased job's end under its fence, a call job's or the cancel path's | `Job`, or `CancelPath` | `end_leased_in`, or `suspend_in` when the plan keeps it |
| `Observed`: a call job's end that an observed fact gives | `Job` | `end_unleased_in` |
| `Exhausted`: a job that has spent its retries | `Job` with `failed` for a call job, `Spent` for any other | `end_unleased_in`, unless the plan keeps it |
| `Refused`: a job refused never to run again | `Job` with `failed` for a call job | `end_unleased_in` |
| `Answer`: a person's answer to an interaction, with what a human call produced | `Job` for a human call, `Answered` or `Escalation` | `answer_in` |
| `Timeout`: a human call's timeout step, checked due by `engine::due` | `Timeout` | none |
| `HomeLost`: a job that waits for a lost home | `HomeLost` | none |

A job outside a call that is refused is the writer's error `RefusedOutsideCall`, and what a refused `prepare` does is left to the step. The end of a `prepare` or of any other job that is no input of the step is the error `NotAStepInput`. An exhausted call job that is late ends as `failed`: its result is recorded late and routes nothing. The writer answers without writing anything `NoActiveRun` when the item has no active run, as after a run has ended with an escalation or through the cancel path, and for an answer to an interaction whose record names a run other than the active one, which outlived its run. An interaction of that kind is held in the active run's state as any other job of the item, and an answer to the interaction of another work item is the error `OtherItem`. It answers `Closing` when the step does not take an answer while the run is closing, and `Refused` when the queue refuses an answer, such as one to a human call whose `before` hooks are unfinished, which it checks before it writes anything.

The body of a write is two parts, so that the run is loaded once: `active_in` finds the item's active run and its fence, reads its program and loads it, or gives none, and `step_in` turns the input into the step's, calls the step and writes its plan. `write_in` is the two in a row.

`EngineWriter::answer_in` and `EngineWriter::answer` end a human call or an escalation of the active run by an outcome that a person gives ([How an answer ends by an outcome](job-queue.md#interaction-records)), in the caller's locked transaction or in one of their own. They read the interaction's record with `answerable_in`, run `active_in`, find a human call's action in the pinned program through the resolver's `placed`, decide the answer with `interaction::outcome::decide`, put a text that goes to the action's `steer` output in the blob store as a steer document of kind `answer`, and run `step_in` on the loaded run with an `Answer`. A refusal of the decision rolls back as `Refused`, and the caller of `answer_in` rolls its transaction back on `Ending::Rollback`. An interaction of a kind that no outcome answers, such as a question set, is the error `NoOutcomes`. The caller gives the answer's ending, `answered` or `observed`, which goes with `Finish::Answer` to `answer_in`.

**Reviews on the tracker** ([approvals.md](approvals.md#reviews-that-end-an-approve_pr-call)). The writer is `reconcile_pull`'s `ReviewedCalls` (`crates/core/src/engine_writer/observed.rs`): it finds a work item's answerable `approve_pr` call for a pull request number, a human call whose action's `who` names `approve_pr` and declares `approves`, with its bound `candidate` read through the blob store, in a locked transaction that writes nothing, and ends it through `answer` with the ending `observed`. Every write of a plan, once applied, also plans the `reconcile_pull` that finds a review given while such a call was blocked: for each `approve_pr` call the write made answerable, freed of its last blocker, as when its last `before` hook ends, or opened with none, it coalesces one `reconcile_pull` for each pull row linked to the item with the candidate's number (`linked_pulls`), in the same transaction. The calls made answerable are those `LockedTx::answerable_now` gives from the transaction's kept interaction changes.

- **Resolve, then apply.** The writer turns the plan into ordered writes and checks them before the first: the frames, the plan's jobs with their records and edges, the finished job's end, payloads and re-openings, frame states and counters, revisions and validities, resources and moves, results, retirements, the deletions by reason, the stamp clearing of the failover's `home_waits` jobs, the dangling-owner guard, the closing value and the run's end, the pins, and the continued grants last. Moves come before deletions, so an assignment has left its interaction before the interaction goes.
- **Symbolic references.** A write names a frame or a job the plan adds by its index, a resource by its index in the plan, and a revision by its run and key. The apply phase maps each through the ids the store's inserts return. Its id table of revisions holds those of the run, of every run of its lineage and of its opening run, and those the write records, so a result's read revisions are found whichever run they are of; after a rematch the rematched run is the last of the lineage, which `previous_run` reads.
- **Documents.** The writer opens only the documents of the data kinds with a summary, `review_result`, `gate_report` and `approval_record`, through the blob store. One that does not read stores nothing of the plan, and fails the attempt as `ATTEMPT_OUTCOME_KIND_INVALID_OUTPUT` under the writer's retry settings for the job's kind. A plan, an address or any other document is never opened.
- **Payloads and records.** A call job's payload holds its run, frame and place, its bindings, its executor, whether it needs the worktree and is an assessment, its timeout clocks and attempt timeout, whether it is late or timed out, the verdict its assessment handed it, and the head commit the run had last pushed when it was planned, which a diff review's judged revision names. A call job of another run is held as any other job of the item. A `prepare` holds where it prepares from: `{from: {head}}` after a push, `{from: {bases}}` with the pinned bases for a failover's before the first push, and `{}` otherwise. A `pin` names the run a rematch ended. An escalation the engine raises has its cause in its record's subject under `engine_cause`, a `cancelled` interaction the resources the cancel path left, and a human call's record its run, call path, prompt and bindings, with no assigned logins. What a person answered is read from the record, never put in a payload.
- **Deletions.** The writer deletes each reason's jobs in a call of its own, `deadline` and then `withdrawn`, through `delete_unleased_keeping_in`, which keeps the live jobs of a rewind chain that the plan does not name, so a rewind chain's human call stays when the job it blocks goes.
- **The dangling-owner guard.** After the deletions, no resource of the item may be owned by an interaction whose job the write has removed, the interactions withdrawn with the finished job or with an answered one included; a plan that would leave one is the error `DanglingOwner`, and nothing is committed. A row that names a job some other write removed does not block the item.
- **Closing.** A plan that closes a run stores its outcome and releases its ownership in the same write: a root exit ends it by `exit` with the exit's outcome, and `failed`, `stopped` and `rematched` end it by `engine`. Its home runner is kept, unless the plan clears it, as a failover that closes the run does. A plan that clears the home without closing the run clears only the home, and one that closes a run as `rematched` also clears the item's pins and adds the new `pin` in the same transaction.

**The entry write.** `EngineWriter::enter` ends a work item's leased `pin` with what [the entry](#how-a-run-enters) gives, in one locked transaction of its own beside `write`. It takes the issue's facts as a value (`IssueFacts`): its caller reads the issue's type, labels and intake trust from the tracker outside the lock, beside the pin's other reads, with `tracker::issue_facts`, which matches on the tracker's raw type name, empty when the issue has none, and judges trust by the intake rule. The stored work-item row is never the source, so after `set_issue_type` and a rematch the entry matches the new type. The writer holds no tracker and no repository host, so no tracker or repository read happens under the lock. In order:

1. It reads the item's live jobs, and refuses a `pin` that is not a live `pin` of the item (`UnknownJob`, `NotAStepInput`) or whose lease does not match the given fence (the queue's `Stale`).
2. It reads the item's pins in the transaction (`PgPins::get_in`), refusing an item without pins (`NoPins`), and the program they record through the blob store, or the empty program when they record none.
3. It re-pins the item when the rows do not cover the program ([How a run enters](#how-a-run-enters)), and writes nothing else (`Repinned`).
4. It mints the new run's id, a UUIDv7, and loads the entry's state under it: the item's resources and live jobs, the run the `pin` names as the rematched run, with its frames, revisions and results, and that run's stored lineage, each run with its stored pipeline, whose revision ids it seeds, so that the first call reads `previous_run` and a result reads its revisions back.
5. It calls `engine::entry`; a refusal is `Entry`.
6. On a run, it admits it under the minted id (`admit_in`) with its pipeline, its run lineage, the trigger kind `issue` with the issue's type, labels and trust as the trigger subject, the program's sha256 from the pins and the [definitions digest](job-queue.md#the-postgres-store) computed from the pin rows, under the work item's ownership key at a raised epoch. A key that another run owns is `Owned`, and nothing is written. It binds the item's newest live `prepare` to the run ([point 16](#how-a-plan-meets-the-queue)) and writes the plan under the run's fence, as `write` writes a step's (`Run`).
7. On an escalation or no run, it writes the plan under the **item authority** in place of a run's fence: it allows the queue's writes, the deletions, the guard and the pins' clearing, and the item-scoped move of a work item's resource to the escalation (`move_item_resource_in`), refused while any run owns the item's key; every other write, which only a run makes, is `NoRun`. The escalation's record names no run (`Escalation`, `NoRun`).

Every error rolls the transaction back, so the `pin` ends in the commit that writes the result, or stays leased.
