//! The run state the engine reads: a run's frames with their counters, passes and holds, its
//! revisions, resources and recorded results, how it is closing, the item's live jobs, and the
//! run a rematch ended.
//!
//! The readers refuse an unknown key, a counter named twice and a suspended result that is not
//! late. A key of an `Option` that is left out reads as `None`.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU64;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::revision::{Revision, RevisionKey, RevisionRef};
use crate::ids::{FrameId, JobId, ResourceId, RevId, RunId};
use crate::pipeline::load::CallPlace;
use crate::pipeline::{CallPath, CrossRunRef, Duration, Name, Outcome, StatusKey};

/// What the engine reads of one run.
///
/// The order of its lists: `results` stand in commit order and `resources` oldest first, which
/// the rewinds read backwards. `frames`, `revisions` and `jobs` have no order that means
/// anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunState {
    /// The run.
    pub run: RunId,
    /// How the run is closing, once a step has settled its outcome; `None` while it runs.
    pub closing: Option<Closing>,
    /// Its frames. The root frame's `path` is the pipeline's name.
    pub frames: Vec<Frame>,
    /// Its revisions.
    pub revisions: Vec<Revision>,
    /// The resources its frames, its interactions or its work item own, oldest first.
    pub resources: Vec<Resource>,
    /// Its recorded results, in commit order.
    #[serde(deserialize_with = "read_results")]
    pub results: Vec<RecordedResult>,
    /// The work item's live jobs: the run's call jobs, a human call among them, and every open
    /// interaction, whatever its kind and whoever opened it, and the item's other jobs. It may
    /// hold the job whose end the step handles.
    pub jobs: Vec<LiveJob>,
    /// The run that the rematch which started this run ended; `None` for a run that no rematch
    /// started.
    pub previous: Option<PreviousRun>,
}

/// What `previous_run` reads of the run a rematch ended. The opening run, which `origin_run`
/// reads, has the same form ([`super::RunView::opening`]).
///
/// Its `results` stand in commit order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviousRun {
    /// The run.
    pub run: RunId,
    /// Its frames.
    pub frames: Vec<Frame>,
    /// Its revisions.
    pub revisions: Vec<Revision>,
    /// Its recorded results, in commit order.
    #[serde(deserialize_with = "read_results")]
    pub results: Vec<RecordedResult>,
}

/// Reads recorded results, refusing a suspended one that is not late.
fn read_results<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<RecordedResult>, D::Error> {
    let results = Vec::<RecordedResult>::deserialize(deserializer)?;
    if let Some(at) = results
        .iter()
        .position(|result| result.end == ResultEnd::Suspended && !result.late)
    {
        return Err(D::Error::custom(format!(
            "recorded result {at} ended as suspended, which only a late job does, and is not late"
        )));
    }
    Ok(results)
}

/// One frame of a run: one entry into a pipeline's or a sequence's call list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    /// The frame.
    pub id: FrameId,
    /// The call path of the call list: the pipeline's name for the root frame, else the path of
    /// the sequence call that entered it.
    pub path: CallPath,
    /// The call that entered it; `None` for the root frame.
    pub entered_by: Option<EnteredBy>,
    /// Its position, passes, counters and hold.
    pub state: FrameState,
}

/// The call in a parent frame that entered a frame. A plan names a parent that it adds itself
/// by its index ([`super::FrameRef`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnteredBy<F = FrameId> {
    /// The parent frame.
    pub parent: F,
    /// The place of the sequence call in it.
    pub place: CallPlace,
}

/// What the rules of one frame change: where control is, the frame's passes, its status, its
/// counters and its hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameState {
    /// The index in the call list, counted from 0, of the site where control is.
    pub position: u32,
    /// The target position of each backward transfer that started a pass, in order: the pass
    /// that one started is its index plus 2. Its length decides the current pass, so the two
    /// cannot disagree.
    pub pass_targets: Vec<u32>,
    /// Whether the frame runs.
    pub status: FrameStatus,
    /// Its loop counters.
    pub counters: Counters,
    /// The hold of the `exceeded` chain the frame runs; `None` when it runs none.
    pub hold: Option<Hold>,
}

impl FrameState {
    /// The state of a frame just entered: control at the first site, pass 1, every counter at
    /// zero and no hold.
    pub fn entered() -> FrameState {
        FrameState {
            position: 0,
            pass_targets: Vec::new(),
            status: FrameStatus::Active,
            counters: Counters::default(),
            hold: None,
        }
    }

    /// The current pass, counted from 1.
    pub fn pass(&self) -> u32 {
        u32::try_from(self.pass_targets.len()).map_or(u32::MAX, |passes| passes.saturating_add(1))
    }
}

/// Whether a frame runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameStatus {
    /// It runs.
    Active,
    /// It was left through an exit or by falling off its end, or its resources were handed over,
    /// so that what a late job of it makes goes where they went.
    Left,
    /// It ended with its resources still to be undone, and was neither left nor handed over. Its
    /// valid revisions are invalidated, and the resources it owns stay with it until rewind
    /// chains have undone them.
    Abandoned,
}

/// The key of a loop counter in its frame: the guarded call and the `from` call site of its
/// `rounds` entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CounterKey {
    /// The guarded call site.
    pub guarded: Name,
    /// The `from` call site.
    pub from: Name,
}

/// A frame's loop counters by key. A counter that is absent reads as 0, and a reset keeps its
/// counter with the value 0, so that the writer stores the zero.
///
/// Its JSON is a list of `{ guarded, from, count }` in key order, and a key named twice is
/// refused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counters(BTreeMap<CounterKey, u32>);

impl Counters {
    /// The counters of `entries`, refusing a key named twice.
    pub fn from_entries(
        entries: impl IntoIterator<Item = (CounterKey, u32)>,
    ) -> Result<Counters, CountersError> {
        let mut counters = BTreeMap::new();
        for (key, count) in entries {
            if counters.contains_key(&key) {
                return Err(CountersError(key));
            }
            counters.insert(key, count);
        }
        Ok(Counters(counters))
    }

    /// The value of the counter `key`; 0 when it is absent.
    pub fn get(&self, key: &CounterKey) -> u32 {
        self.0.get(key).copied().unwrap_or(0)
    }

    /// Sets the counter `key` to `count`.
    pub fn set(&mut self, key: CounterKey, count: u32) {
        self.0.insert(key, count);
    }

    /// Every counter that is held, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&CounterKey, u32)> {
        self.0.iter().map(|(key, count)| (key, *count))
    }
}

/// A counter named twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountersError(pub CounterKey);

impl fmt::Display for CountersError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the counter ({}, {}) is named twice",
            self.0.guarded, self.0.from
        )
    }
}

impl std::error::Error for CountersError {}

/// One counter in the JSON of [`Counters`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CounterEntry {
    guarded: Name,
    from: Name,
    count: u32,
}

impl Serialize for Counters {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|(key, count)| CounterEntry {
            guarded: key.guarded.clone(),
            from: key.from.clone(),
            count: *count,
        }))
    }
}

impl<'de> Deserialize<'de> for Counters {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entries = Vec::<CounterEntry>::deserialize(deserializer)?;
        Counters::from_entries(entries.into_iter().map(|entry| {
            let key = CounterKey {
                guarded: entry.guarded,
                from: entry.from,
            };
            (key, entry.count)
        }))
        .map_err(D::Error::custom)
    }
}

/// The hold of a cancelled transfer: what its `exceeded` chain needs until it ends.
///
/// A frame runs at most one `exceeded` chain, so it has at most one hold. A hold exists also
/// when the issuing chain had no reset, since a `do_step` needs its target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    /// The place of the call whose chain issued the cancelled transfer. Its `site` is the
    /// `from` of the guard.
    pub issuer: CallPlace,
    /// The guarded call site, which the `exceeded` chain runs in place of.
    pub guarded: Name,
    /// The index, counted from 0, of the guard's entry in the guarded site's `rounds`.
    pub rounds: usize,
    /// The issuing chain's resets, held; empty when it had none.
    pub resets: Vec<CounterKey>,
}

/// A resource of a run: the record of one effect that a rewind can undo, and its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// The resource.
    pub id: ResourceId,
    /// The effect, such as `open_draft_pr` or `assign`.
    pub effect: String,
    /// What the effect made, as the effect recorded it; the engine does not read it.
    pub resource: Value,
    /// Who owns it.
    pub owner: Owner,
}

/// Who owns a resource: a frame, an interaction job or the work item. A plan names a job that
/// it adds by its index ([`super::JobRef`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner<F = FrameId, J = JobId> {
    /// A frame of the run.
    Frame(F),
    /// An interaction job.
    Interaction(J),
    /// The work item.
    WorkItem,
}

/// How a run is closing: the ending a step settled, who receives what the run's late jobs still
/// make, and whether the run has given up its worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Closing<J = JobId> {
    /// The ending.
    pub ending: RunEnding,
    /// Who receives what a late job makes once its frame and every frame above it have left, the
    /// root frame included; `None` when nothing has gone to an heir. What a late job of an
    /// abandoned frame makes stays with that frame, to be undone, and an `assign` goes to its
    /// call's frame.
    pub heir: Option<Owner<FrameId, J>>,
    /// The run has given up its worktree, so no rewind chain plans a bound job: a person's cancel
    /// gave up the `prepare` that would have made it. A closing value stored without the key
    /// reads as `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub worktree_lost: bool,
}

/// How a run ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunEnding {
    /// The root frame exited with the outcome, `done` when it fell off its end.
    Exit(Outcome),
    /// A status nothing caught, or a `stop` after an `escalate`.
    Failed,
    /// A `stop` without an `escalate`, or a person's `cancel`.
    Stopped,
    /// A `rematch`.
    Rematched,
}

/// What the engine records of one finished invocation. A plan names a frame and resources that
/// it adds itself by their indexes ([`super::PlannedResult`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedResult<F = FrameId, R = ResourceId> {
    /// The frame it ran in.
    pub frame: F,
    /// Its place in the frame.
    pub place: CallPlace,
    /// The call path of its call site.
    pub path: CallPath,
    /// How it ended.
    pub end: ResultEnd,
    /// The revisions it read, each by its run and key: all that the call was bound to
    /// ([`super::Bound::read`]), whether it ended with an outcome or with a status. What a call
    /// ran with is read from here once it has a result, so a revision left out looks like an
    /// input the call ran without.
    pub read: Vec<RevisionRef>,
    /// The revisions it produced.
    pub produced: Vec<RevisionKey>,
    /// The resources it made.
    pub made: Vec<R>,
    /// The facts its built-in reported.
    pub facts: Vec<ReportedFact>,
    /// Whether its job came late: its call was no longer wanted, and it routes nothing.
    pub late: bool,
}

/// How an invocation ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ResultEnd {
    /// With an outcome.
    Outcome(Outcome),
    /// With a status.
    Status {
        /// The status.
        status: StatusKey,
        /// Why, when the engine set the status itself.
        cause: Option<Cause>,
    },
    /// Its attempt was lost, as to a failover, which charges the call an attempt.
    LostAttempt,
    /// A late job suspended, which ends it. Only a late result ends so: it neither charges nor
    /// finishes the call.
    Suspended,
}

/// Why the engine gave a call a status, or raised an escalation for one. It also says why the
/// engine raised an escalation at a run's end, which then holds the run's resources
/// ([`Cause::Uncaught`], [`Cause::HandedOver`]), or for a failed rewind
/// ([`Cause::RewindFailed`]), and why the entry raised one at a run's entry in place of a run,
/// which then holds what the work item owns ([`Cause::Lineage`], [`Cause::Unmatched`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Cause {
    /// A cross-run reference whose revision the origin run lacks.
    ProvidedAbsent {
        /// The provider: `origin_run` or `previous_run`.
        provider: Name,
        /// The origin run; `None` when there is none, as for `previous_run` in a run that no
        /// rematch started.
        run: Option<RunId>,
        /// The reference.
        reference: CrossRunRef,
    },
    /// A `restart` that would cross a committed merge, refused on the call whose chain issued
    /// it.
    CrossesMerge {
        /// The `restart` target.
        restart: Name,
    },
    /// A `check_verdict` call whose assessment the loader does not expand yet: a sequence, an
    /// action with hooks or load-time parameters, or one the program does not define.
    UnexpandedAssessment {
        /// The assessment action.
        action: Name,
    },
    /// A status that nothing caught up to the root, which ends the run as `[escalate, stop]`
    /// would. It stands only on the escalation the engine raises for it.
    Uncaught {
        /// The status.
        status: StatusKey,
    },
    /// A `stop` after an `escalate` whose escalation a person had already answered. It stands
    /// only on the escalation the engine raises in its place, which receives the run's resources.
    HandedOver {
        /// The answered escalation.
        answered: JobId,
    },
    /// A status left a rewind chain, which is a failed rewind. It stands only on the escalation
    /// the engine raises for it, and names the chain by the call that holds it.
    RewindFailed {
        /// The frame of the call that holds the chain.
        frame: FrameId,
        /// The place of that call: the action's call, or, for a default rewind, the built-in's
        /// call that made the resources.
        holder: CallPlace,
    },
    /// The run lost its home runner while the call waited for it, and the attempts that
    /// failovers charged the call reached `ATTEMPT_CAP`, so the call failed in place of a further
    /// restart.
    HomeLost,
    /// After a rematch, the issue's triggers select a pipeline that a run of the run lineage
    /// ran, so no run starts. It stands only on the escalation the entry raises for it
    /// ([`super::entry()`]).
    Lineage {
        /// The selected pipeline.
        pipeline: Name,
        /// The newest run of the lineage that ran it.
        run: RunId,
    },
    /// The issue matches no trigger while the work item still owns something, so no run starts
    /// and the item stays. It stands only on the escalation the entry raises for it
    /// ([`super::entry()`]).
    Unmatched,
    /// An `await_event` call in a run that has no pull request to wait on: the caller gave no
    /// subject ([`super::Subject`]).
    NoSubject,
    /// An `await_event` call names an event that its subject's source does not give.
    UnsupportedEvent {
        /// The first such event, in the call site's order.
        event: Name,
    },
    /// The bound `pr` of an `await_event` call names a pull request other than the run's own.
    ForeignPr {
        /// The repository of the pull request it names, in lower case.
        repository: String,
        /// Its number.
        number: NonZeroU64,
    },
}

/// A fact a built-in reported with its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedFact {
    /// It pushed this commit.
    Pushed(RevId),
    /// It committed a merge.
    MergeCommitted,
    /// It raised this escalation.
    Escalated(JobId),
}

/// A live job of the work item. A human call is a call job, which the queue holds as an
/// interaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveJob {
    /// The job.
    pub id: JobId,
    /// Whether it is leased.
    pub leased: bool,
    /// What it does.
    pub work: LiveWork,
    /// Why the engine raised it, for an escalation the engine raised with a cause, as its
    /// interaction record's subject holds it; `None` for any other job.
    pub cause: Option<Cause>,
    /// The jobs it blocks.
    pub blocks: Vec<JobId>,
}

/// What a live job does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveWork {
    /// A call of the run.
    Call {
        /// Its frame.
        frame: FrameId,
        /// Its place there.
        place: CallPlace,
        /// Whether it is late.
        late: bool,
        /// Whether it is the assessment of a `check_verdict` call, which stands at the call's
        /// place and blocks the call's own job.
        assessment: bool,
        /// The clocks of a waiting call's timeout steps, a human call's or an event wait's, in the
        /// order of its call site's `timeouts`; empty for any other call.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        timeouts: Vec<TimeoutClock>,
        /// Whether a status has left a timeout chain of this waiting call, so that whatever
        /// deletes the call deletes it as `deadline`.
        #[serde(default, skip_serializing_if = "is_false")]
        timed_out: bool,
    },
    /// An open interaction, with its kind where the engine knows one, whoever opened it.
    Interaction(Option<InteractionKind>),
    /// The item's `prepare`.
    Prepare,
    /// The item's `release`.
    Release,
    /// The item's `await_merged`.
    AwaitMerged,
    /// The cancel path's job of a stopped run, which undoes what the work item owns.
    CancelPath,
    /// Any other job of the item.
    Other,
}

/// The kinds of interaction the engine knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionKind {
    /// An `answer` a suspended call waits for.
    Answer,
    /// An escalation.
    Escalation,
    /// A `capacity` interaction.
    Capacity,
    /// The `cancelled` interaction of a stopped run.
    Cancelled,
}

/// The clock of one timeout step of a waiting call: its duration, counted from when the call's
/// own job became unblocked, and whether the step has fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeoutClock {
    /// How long after the unblock the step falls due.
    pub after: Duration,
    /// Whether the step has fired, which it does once.
    pub fired: bool,
}

/// Whether `value` is false, for a flag that is left out of the JSON while it is.
fn is_false(value: &bool) -> bool {
    !*value
}
