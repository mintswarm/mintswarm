//! The plan: everything one step asks the queue and the run's tables to change, written by the
//! plane in the transaction that ends the finished job.
//!
//! A plan holds no id that does not exist yet. What it adds, jobs, frames and resources, it
//! names by their index in its own lists, and the plane mints their ids when it writes them.
//! Nothing stores a plan, so its types are not serialised.

use serde_json::Value;

use super::bind::Bound;
use super::revision::{PlannedRevision, RevisionKey, Validity};
use super::state::{Cause, Closing, EnteredBy, FrameState, Owner, RecordedResult, RunEnding};
use super::subject::EventWait;
use crate::ids::{FrameId, JobId, ResourceId, RevId, RunId};
use crate::pipeline::builtins::Executor;
use crate::pipeline::load::{CallPlace, Sha256};
use crate::pipeline::{CallPath, Duration};

/// What one step changes.
///
/// The writer applies it in the order that `docs/architecture/pipeline-engine.md` gives: new
/// jobs and edges before anything ends or is deleted, whatever order the lists suggest. The
/// order of `results`, `resources` and `revisions` is the order they are inserted in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// What happens to the finished job; `None` when the step ended no job.
    pub finished: Option<Fate>,
    /// The jobs it inserts; a [`JobRef::New`] is an index here.
    pub jobs: Vec<NewJob>,
    /// The edges it adds.
    pub edges: Vec<NewEdge>,
    /// The changes to live jobs' payloads.
    pub payloads: Vec<PayloadUpdate>,
    /// The kept jobs it re-opens.
    pub reopened: Vec<Reopening>,
    /// The live jobs it deletes.
    pub deletions: Vec<Deletion>,
    /// The frames it enters; a [`FrameRef::New`] is an index here.
    pub frames: Vec<NewFrame>,
    /// The new state of frames that exist.
    pub frame_states: Vec<(FrameId, FrameState)>,
    /// The revisions it records, an original before its copies.
    pub revisions: Vec<PlannedRevision>,
    /// The new validity of revisions that exist.
    pub validities: Vec<(RevisionKey, Validity)>,
    /// The resources it records, in order; a planned result's `made` indexes here.
    pub resources: Vec<NewResource>,
    /// Resources that exist and get a new owner.
    pub moved: Vec<(ResourceId, Owner<FrameId, JobRef>)>,
    /// Resources whose rewind has ended, whose rows go.
    pub retired: Vec<ResourceId>,
    /// The results it records, in commit order.
    pub results: Vec<PlannedResult>,
    /// How the run is closing, when this step settles it.
    pub closing: Option<Closing<JobRef>>,
    /// The ending the run closes with, when this step closes it.
    pub closed: Option<RunEnding>,
    /// The plan clears the work item's pins, as the plan that closes a rematched run does.
    pub clear_pins: bool,
    /// The plan clears the run's home runner, as every failover plan does, so that nothing it
    /// plans is bound to the runner that is gone. The runner that takes the run's next `prepare`
    /// becomes its home.
    pub clear_home: bool,
    /// The live jobs whose wait for a home starts afresh, as a failover marks the rewind jobs it
    /// keeps.
    pub home_waits: Vec<JobId>,
}

/// What happens to the finished job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// It ends and is deleted.
    Ended,
    /// It stays: a suspended invocation, blocked by the interactions still open on it, which
    /// their opener links and which leave it ready at once when there are none, or a job outside
    /// any call that has spent its retries, blocked by an interaction edge of the same plan.
    Kept,
}

/// A frame of the run, or one the plan enters, by its index in [`Plan::frames`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameRef {
    /// A frame that exists.
    Stored(FrameId),
    /// A frame the plan enters.
    New(usize),
}

/// A live job, or one the plan inserts, by its index in [`Plan::jobs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobRef {
    /// A live job.
    Live(JobId),
    /// A job the plan inserts.
    New(usize),
}

/// One end of a new edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeEnd {
    /// A live job or one the plan inserts.
    Job(JobRef),
    /// The finished job, which the plan keeps.
    Kept,
    /// The item's newest live `prepare`.
    Prepare,
    /// The item's newest live `release`.
    Release,
}

/// An edge the plan adds: `blocker` blocks `blocked`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEdge {
    /// The job that waits.
    pub blocked: EdgeEnd,
    /// The job it waits for.
    pub blocker: EdgeEnd,
    /// Why it waits.
    pub reason: EdgeReason,
}

/// Why a new edge's job waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeReason {
    /// The pipeline's order.
    Pipeline,
    /// An interaction it waits for.
    Interaction,
}

/// A job the plan inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJob {
    /// What it does.
    pub work: PlannedWork,
    /// Its starting attempts.
    pub attempts: u32,
}

/// What a planned job does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedWork {
    /// A call of the run, or the assessment of a `check_verdict` call, which is part of that
    /// call and stands at its place.
    Call {
        /// Its frame.
        frame: FrameRef,
        /// Its place there.
        place: CallPlace,
        /// What it runs with: the call's binding at its place. An assessment's job carries the
        /// call's, whose inputs are the assessment's.
        bindings: Bound,
        /// Who takes it: the runner for an agent or a command, a person for a human call, and
        /// for a built-in what its signature names.
        executor: Executor,
        /// Whether it needs the run's worktree.
        worktree: bool,
        /// Whether it is the assessment of a `check_verdict` call.
        assessment: bool,
        /// The durations of a waiting call's timeout steps, a human call's or an event wait's, in
        /// the order of its call site's `timeouts`, each step unfired; empty for any other call.
        timeouts: Vec<Duration>,
        /// The attempt timeout of an agent or a command call, its call site's `timeout`; `None`
        /// when the site sets none, and for any other call.
        timeout: Option<Duration>,
        /// What the own job of an `await_event` call waits for: its source, its subject and its
        /// events in the call site's order; `None` for any other job.
        wait: Option<EventWait>,
    },
    /// An `answer` interaction.
    Answer,
    /// An escalation.
    Escalation {
        /// Why the engine raised it, when it did so for a status it gave.
        cause: Option<Cause>,
    },
    /// The `cancelled` interaction of a stopped run, which blocks `release` until a person
    /// decides.
    Cancelled {
        /// The resources the cancel path could not undo, which stay the work item's and which the
        /// writer names in the interaction's record; empty when its job undid them all.
        left: Vec<ResourceId>,
    },
    /// The cancel path's job of a stopped run: a plane job, with no worktree, that undoes what the
    /// work item owns and blocks `release`. It has no call site.
    CancelPath,
    /// A `prepare` of the run's worktree.
    Prepare {
        /// The commit it prepares from: the run's last pushed head, as a failover gives it;
        /// `None` for the commit the run's entry started from, which the writer fills in.
        head: Option<RevId>,
    },
    /// A `pin`.
    Pin {
        /// The run a rematch ended, from whose lineage and artefacts the entry that follows the
        /// pin goes on; `None` for a pin that no rematch planned.
        rematched: Option<RunId>,
    },
    /// An `await_merged`.
    AwaitMerged,
}

/// A change to a live job's payload, which the writer applies to the payload it read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadUpdate {
    /// The job.
    pub job: JobId,
    /// The change.
    pub change: PayloadChange,
}

/// A change to a payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadChange {
    /// The job's call is no longer wanted: it runs to its end, which is recorded as late.
    Late,
    /// The assessment of the job's `check_verdict` call has ended with a verdict, by its sha256.
    Verdict(Sha256),
    /// The timeout step at this index, counted from 0, of the job's waiting call has fired, and
    /// is never due again.
    Fired(usize),
    /// A status has left a timeout chain of the job's waiting call: whatever deletes the call
    /// deletes it as `deadline`.
    TimedOut,
}

/// A kept job the plan re-opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reopening {
    /// The job.
    pub job: JobId,
    /// What happens to its attempts.
    pub attempts: Attempts,
}

/// What re-opening does to a job's attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attempts {
    /// They stay, as for an answered suspension.
    Keep,
    /// They start again from 0, as for a `continue` or a `steer`.
    Reset,
}

/// A live job the plan deletes, and why. There is no deletion without a reason:
///
/// ```compile_fail
/// use mintswarm_domain::engine::Deletion;
/// use mintswarm_domain::ids::JobId;
/// let _deletion = Deletion { job: JobId("j-1".to_owned()) };
/// ```
///
/// and the reason is one of two:
///
/// ```
/// use mintswarm_domain::engine::{Deletion, DeletionReason};
/// use mintswarm_domain::ids::JobId;
/// for reason in [DeletionReason::Deadline, DeletionReason::Withdrawn] {
///     let _deletion = Deletion { job: JobId("j-1".to_owned()), reason };
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    /// The job.
    pub job: JobId,
    /// Why it goes.
    pub reason: DeletionReason,
}

/// Why a live job is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionReason {
    /// A timeout chain ended the wait of a waiting call, however the chain ended it.
    Deadline,
    /// Every other case, the interactions that go with a deleted job included.
    Withdrawn,
}

/// A frame the plan enters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFrame {
    /// The call path of its call list.
    pub path: CallPath,
    /// The call that enters it; `None` for a root frame.
    pub entered_by: Option<EnteredBy<FrameRef>>,
    /// Its state.
    pub state: FrameState,
}

/// A resource the plan records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewResource {
    /// The effect.
    pub effect: String,
    /// What the effect made.
    pub resource: Value,
    /// Who owns it.
    pub owner: Owner<FrameId, JobRef>,
}

/// A result the plan records. Its `frame` may be one the plan enters, and its `made` are
/// indexes into [`Plan::resources`].
///
/// Only a result that the engine gives a call itself, such as a `failed` status with the cause
/// `provided_absent` when the call's binding cannot be made, stands in a frame the plan enters.
/// No job has run there, so such a result produces no revision, and its `produced` is empty. A
/// revision comes from a job's end or is a copy in the parent of the frame it repeats, and both
/// stand in frames that exist, which is why [`RevisionKey`] names its frame by a [`FrameId`].
///
/// As in the state, it ends as [`super::ResultEnd::Suspended`] only when it is late.
pub type PlannedResult = RecordedResult<FrameRef, usize>;
