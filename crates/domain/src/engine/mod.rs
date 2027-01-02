//! The engine's pure model of a pipeline's run: what it reads of a run ([`RunState`]), what it
//! asks the queue and the run's tables to change ([`Plan`]), and the rules of one frame for
//! guards, held resets and passes ([`FrameState::transfer`], [`FrameState::end_exceeded`],
//! [`FrameState::next_pass`]).
//!
//! A step reads the run through a [`RunView`], the state together with the plan built so far. Over
//! it stand the rules that bind a call's inputs ([`bind()`]), that record revisions with the facts
//! the review log reads ([`record_outputs`], [`record_copies`]), and that find the last push, the
//! committed merges and the attempts charged to a call ([`last_push`], [`committed_merges`],
//! [`charged_attempts`]). The rules by which a frame ends, leaves, is abandoned or restarts, and
//! what goes with its jobs, stand over the view too ([`Endings`]), as do the rules that plan an
//! invocation's jobs and advance it as each of them ends ([`Invocations`]), and the rules by which
//! a run ends, by a root exit, a hand-over to an escalation, a `stop` or a `rematch`, and closes
//! ([`run_end`]).
//!
//! The engine step ([`step()`]) composes them: from what has just finished ([`Finished`]) it walks
//! the run to its next wait, and gives one plan ([`Planned`]). An `await_event` call waits on the
//! run's pull request, which the caller gives as a [`Subject`], and its own job carries the
//! [`EventWait`] ([`subject`]). The run entry ([`entry()`]) plans a run's start over the same
//! walk: from a pinned work item and its issue's triggers it gives a run with its root frame and
//! first jobs, an escalation, or no run ([`Entered`]). The due rule of a waiting call's timeouts
//! ([`due`]) says which timeout step the step fires next. When a run has lost its home runner
//! ([`Finished::HomeLost`]), the step plans a failover restart: a new `prepare` from the last
//! pushed head, and the current frame restarted after that push. A person's cancel at an
//! escalation that the run waits for ([`EscalationAnswer::Cancel`]) gives up a failed rewind chain
//! or a kept job and stops the run, and the end of the cancel path's job
//! ([`Finished::CancelPath`]) closes a stopped run behind its `cancelled` interaction.
//!
//! `docs/architecture/pipeline-engine.md` describes the model, and how a plan meets the queue.
//!
//! Nothing here makes an id, reads a clock or draws a random value. Runs, frames, resources and
//! jobs that exist are named by the ids the plane minted for them, as text ([`crate::ids`]);
//! what a plan adds is named by its index in the plan ([`FrameRef`], [`JobRef`]), and the plane
//! mints its id when it writes the plan. A revision is named by its key, and a recorded result
//! by its place in commit order, so neither needs an id. No state or plan holds a time: the due
//! rule takes its two times from the caller, as [`PlaneTime`] values.
//!
//! Calls are named by their [`CallPlace`](crate::pipeline::load::CallPlace), the one place type,
//! and the program's call paths, names and outcomes are the types of [`crate::pipeline`].

pub mod bind;
mod cancel;
mod control;
pub mod ending;
pub mod entry;
mod failover;
pub mod guard;
pub mod invocation;
pub mod plan;
pub mod record;
pub mod results;
pub mod revision;
mod rewind;
pub mod run_end;
pub mod state;
pub mod step;
pub mod subject;
pub mod timeout;
pub mod view;
mod walk;

pub use bind::{BindError, Binding, Bound, BoundInput, BoundRevision, bind};
pub use ending::{EndingError, Endings, RefusedTo, Restarted};
pub use entry::{Entered, EnteredRun, Entry, EntryError, IssueFacts, LineageRun, entry};
pub use guard::{ExceededEnd, GuardError, Guarded, Transfer};
pub use invocation::{Advanced, InvocationError, Invocations, JobEnd, JobResult};
pub use plan::{
    Attempts, Deletion, DeletionReason, EdgeEnd, EdgeReason, Fate, FrameRef, JobRef, NewEdge,
    NewFrame, NewJob, NewResource, PayloadChange, PayloadUpdate, Plan, PlannedResult, PlannedWork,
    Reopening,
};
pub use record::{Ended, RecordError, record_copies, record_outputs};
pub use results::{Push, charged_attempts, committed_merges, last_push};
pub use revision::{
    Judged, PlannedRevision, Revision, RevisionKey, RevisionRef, RevisionSource, Validity,
};
pub use state::{
    Cause, Closing, CounterKey, Counters, CountersError, EnteredBy, Frame, FrameState, FrameStatus,
    Hold, InteractionKind, LiveJob, LiveWork, Owner, PreviousRun, RecordedResult, ReportedFact,
    Resource, ResultEnd, RunEnding, RunState, TimeoutClock,
};
pub use step::{EscalationAnswer, Finished, Planned, StepError, step};
pub use subject::{EventWait, Subject, SubjectPr};
pub use timeout::{PlaneTime, armed, due, next_due};
pub use view::{ResultView, RunView, ViewError};
