//! The converters between the engine's pure values and the rows of the queue and of the run's
//! tables, both ways: ids, call places, frame states, revisions, results and resources, a call
//! job's payload ([`CallPayload`]), a `prepare`'s and a `pin`'s payload, the closing value, the
//! subject of an engine escalation's record, and a live job.
//!
//! A run, frame or resource id of the store is a UUID, and the engine's is its hyphenated text.
//! A call place, a closing value and a hold are kept as the JSON the engine writes, and read back
//! by its readers, which refuse any other form.

use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::engine::Bound;
use mintswarm_domain::engine::{
    Cause, Closing, CounterKey, Counters, EnteredBy, Frame, FrameState, FrameStatus, Hold,
    InteractionKind, LiveJob, LiveWork, Owner, PlaneTime, RecordedResult, ReportedFact, Resource,
    ResultEnd, Revision, RevisionKey, RevisionRef, TimeoutClock, Validity,
};
use mintswarm_domain::ids::{FrameId, JobId, RepoKey, ResourceId, RevId, RunId};
use mintswarm_domain::pipeline::builtins::Executor;
use mintswarm_domain::pipeline::load::{CallPlace, PlaceChain, Sha256};
use mintswarm_domain::pipeline::{CallPath, Duration, Name, Outcome, StatusKey};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Edge, Job};
use mintswarm_proto::job::v1::{InteractionKind as QueueInteraction, JobKind, JobStatus};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::runs::{
    self, Counter, FrameRow, ResourceOwner, ResourceRow, ResultRow, RevisionId, RevisionRow,
};

/// A stored value that is not of the form the engine writes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a stored engine value is not of its form: {0}")]
pub(crate) struct ConvertError(pub(crate) String);

/// The error that `what` is not of its form.
fn bad(what: impl Into<String>) -> ConvertError {
    ConvertError(what.into())
}

/// `$value` as JSON; the engine's values always serialise. A macro, so that the crate needs no
/// `serde` of its own to name the trait.
macro_rules! to_json {
    ($value:expr) => {
        serde_json::to_value($value).unwrap_or(Value::Null)
    };
}

/// `$value` read as the type the caller expects, `$what` naming it in the error.
macro_rules! from_json {
    ($value:expr, $what:expr) => {
        serde_json::from_value($value.clone()).map_err(|error| bad(format!("{}: {error}", $what)))
    };
}

// ── Ids ──────────────────────────────────────────────────────────────────────────────────────

/// The engine's id of the stored run `run`.
pub(crate) fn run_id(run: runs::RunId) -> RunId {
    RunId(run.0.hyphenated().to_string())
}

/// The engine's id of the stored frame `frame`.
pub(crate) fn frame_id(frame: runs::FrameId) -> FrameId {
    FrameId(frame.0.hyphenated().to_string())
}

/// The engine's id of the stored resource `resource`.
pub(crate) fn resource_id(resource: runs::ResourceId) -> ResourceId {
    ResourceId(resource.0.hyphenated().to_string())
}

/// The UUID whose hyphenated text is `text`.
fn uuid(text: &str, what: &str) -> Result<Uuid, ConvertError> {
    let id = Uuid::parse_str(text).map_err(|_| bad(format!("{what} {text:?}")))?;
    if id.hyphenated().to_string() == text {
        Ok(id)
    } else {
        Err(bad(format!("{what} {text:?} is not hyphenated")))
    }
}

/// The store's id of the engine's run `run`.
pub(crate) fn stored_run(run: &RunId) -> Result<runs::RunId, ConvertError> {
    uuid(&run.0, "run").map(runs::RunId)
}

/// The store's id of the engine's frame `frame`.
pub(crate) fn stored_frame(frame: &FrameId) -> Result<runs::FrameId, ConvertError> {
    uuid(&frame.0, "frame").map(runs::FrameId)
}

/// The store's id of the engine's resource `resource`.
pub(crate) fn stored_resource(resource: &ResourceId) -> Result<runs::ResourceId, ConvertError> {
    uuid(&resource.0, "resource").map(runs::ResourceId)
}

// ── Places, frames and revisions ─────────────────────────────────────────────────────────────

/// A call place as the opaque JSON the run's tables keep.
pub(crate) fn place_value(place: &CallPlace) -> Value {
    to_json!(place)
}

/// The call place kept as `value`.
pub(crate) fn place_of(value: &Value) -> Result<CallPlace, ConvertError> {
    from_json!(value, "call place")
}

/// The call path `text`.
fn call_path(text: &str) -> Result<CallPath, ConvertError> {
    CallPath::parse(text).map_err(|_| bad(format!("call path {text:?}")))
}

/// The name `text`.
fn name(text: &str, what: &str) -> Result<Name, ConvertError> {
    Name::parse(text).map_err(|_| bad(format!("{what} {text:?}")))
}

/// The store's status of a frame status.
fn stored_status(status: FrameStatus) -> runs::FrameStatus {
    match status {
        FrameStatus::Active => runs::FrameStatus::Active,
        FrameStatus::Left => runs::FrameStatus::Left,
        FrameStatus::Abandoned => runs::FrameStatus::Abandoned,
    }
}

/// The engine's status of a stored frame status.
fn frame_status(status: runs::FrameStatus) -> FrameStatus {
    match status {
        runs::FrameStatus::Active => FrameStatus::Active,
        runs::FrameStatus::Left => FrameStatus::Left,
        runs::FrameStatus::Abandoned => FrameStatus::Abandoned,
    }
}

/// The store's state of the engine's frame state `state`, its hold kept whole as the held resets.
/// Its counters are rows of their own ([`counter_rows`]).
pub(crate) fn stored_state(state: &FrameState) -> runs::FrameState {
    runs::FrameState {
        position: state.position,
        pass: state.pass(),
        pass_targets: state.pass_targets.clone(),
        status: stored_status(state.status),
        held_resets: state.hold.as_ref().map(|value| to_json!(value)),
    }
}

/// Each counter of `counters` as its guarded call, `from` and count.
pub(crate) fn counter_rows(counters: &Counters) -> Vec<(String, String, u32)> {
    counters
        .iter()
        .map(|(key, count)| (key.guarded.to_string(), key.from.to_string(), count))
        .collect()
}

/// The engine's frame of the stored `row` with its `counters`.
pub(crate) fn frame_of(row: &FrameRow, counters: &[Counter]) -> Result<Frame, ConvertError> {
    let entered_by = match (&row.parent, &row.entered_by) {
        (Some(parent), Some(place)) => Some(EnteredBy {
            parent: frame_id(*parent),
            place: place_of(place)?,
        }),
        (None, None) => None,
        _ => return Err(bad("a frame's parent and entering place go together")),
    };
    let counters = Counters::from_entries(
        counters
            .iter()
            .map(|counter| {
                Ok((
                    CounterKey {
                        guarded: name(&counter.guarded_call, "guarded call")?,
                        from: name(&counter.from, "from call")?,
                    },
                    counter.count,
                ))
            })
            .collect::<Result<Vec<_>, ConvertError>>()?,
    )
    .map_err(|error| bad(error.to_string()))?;
    let hold: Option<Hold> = row
        .state
        .held_resets
        .as_ref()
        .filter(|value| !value.is_null())
        .map(|value| from_json!(value, "hold"))
        .transpose()?;
    let state = FrameState {
        position: row.state.position,
        pass_targets: row.state.pass_targets.clone(),
        status: frame_status(row.state.status),
        counters,
        hold,
    };
    if state.pass() != row.state.pass {
        return Err(bad(
            "a frame's pass is not its pass targets' count plus one",
        ));
    }
    Ok(Frame {
        id: frame_id(row.id),
        path: call_path(&row.call_path)?,
        entered_by,
        state,
    })
}

/// The store's validity of a revision's validity.
pub(crate) fn stored_validity(validity: Validity) -> runs::Validity {
    match validity {
        Validity::Valid => runs::Validity::Valid,
        Validity::Superseded => runs::Validity::Superseded,
        Validity::Invalidated => runs::Validity::Invalidated,
    }
}

/// The engine's validity of a stored one.
fn validity(validity: runs::Validity) -> Validity {
    match validity {
        runs::Validity::Valid => Validity::Valid,
        runs::Validity::Superseded => Validity::Superseded,
        runs::Validity::Invalidated => Validity::Invalidated,
    }
}

/// The store's key of the engine's revision key `key`.
pub(crate) fn stored_key(key: &RevisionKey) -> Result<runs::RevisionKey, ConvertError> {
    Ok(runs::RevisionKey {
        frame: stored_frame(&key.frame)?,
        call_path: key.path.to_string(),
        output: key.output.to_string(),
        pass: key.place.pass,
        place: place_value(&key.place),
    })
}

/// The engine's key of the stored key `key`.
pub(crate) fn key_of(key: &runs::RevisionKey) -> Result<RevisionKey, ConvertError> {
    let place = place_of(&key.place)?;
    if place.pass != key.pass {
        return Err(bad("a revision's pass is not its place's"));
    }
    Ok(RevisionKey {
        frame: frame_id(key.frame),
        place,
        path: call_path(&key.call_path)?,
        output: name(&key.output, "output")?,
    })
}

/// The store's reference of the engine's revision reference `reference`.
pub(crate) fn stored_ref(reference: &RevisionRef) -> Result<runs::RevisionRef, ConvertError> {
    Ok(runs::RevisionRef {
        run: stored_run(&reference.run)?,
        key: stored_key(&reference.key)?,
    })
}

/// The store's revision of the engine's revision `revision`.
pub(crate) fn stored_revision(revision: &Revision) -> Result<runs::NewRevision, ConvertError> {
    Ok(runs::NewRevision {
        key: stored_key(&revision.key)?,
        kind: revision.kind.to_string(),
        sha256: revision.sha256.0.clone(),
        validity: stored_validity(revision.validity),
    })
}

/// The engine's revision of the stored `row`.
pub(crate) fn revision_of(row: &RevisionRow) -> Result<Revision, ConvertError> {
    Ok(Revision {
        key: key_of(&row.revision.key)?,
        kind: name(&row.revision.kind, "kind")?,
        sha256: Sha256(row.revision.sha256.clone()),
        validity: validity(row.revision.validity),
    })
}

// ── Revision ids ─────────────────────────────────────────────────────────────────────────────

/// The ids of the stored revisions a write knows, both ways, by their run and key: those of the
/// run, of the runs of its lineage and of its opening run, and those the write inserts.
#[derive(Debug, Clone, Default)]
pub(crate) struct RevisionIds {
    by_ref: HashMap<RevisionRef, RevisionId>,
    by_id: HashMap<RevisionId, RevisionRef>,
}

impl RevisionIds {
    /// Records that the revision `reference` has the id `id`.
    pub(crate) fn insert(&mut self, reference: RevisionRef, id: RevisionId) {
        self.by_id.insert(id, reference.clone());
        self.by_ref.insert(reference, id);
    }

    /// The id of the revision `reference`.
    pub(crate) fn id(&self, reference: &RevisionRef) -> Option<RevisionId> {
        self.by_ref.get(reference).copied()
    }

    /// The revision of id `id`.
    pub(crate) fn reference(&self, id: &RevisionId) -> Option<&RevisionRef> {
        self.by_id.get(id)
    }
}

// ── Results ──────────────────────────────────────────────────────────────────────────────────

/// The status stored for an outcome.
const OK: &str = "ok";
/// The status stored for a lost attempt.
const LOST_ATTEMPT: &str = "lost_attempt";
/// The status stored for a late job's suspension.
const SUSPENDED: &str = "suspended";

/// A result's end as its stored status, outcome and cause.
pub(crate) fn end_columns(end: &ResultEnd) -> (String, Option<String>, Option<Value>) {
    match end {
        ResultEnd::Outcome(outcome) => (OK.to_owned(), Some(outcome.to_string()), None),
        ResultEnd::Status { status, cause } => (
            status_name(*status).to_owned(),
            None,
            cause.as_ref().map(|value| to_json!(value)),
        ),
        ResultEnd::LostAttempt => (LOST_ATTEMPT.to_owned(), None, None),
        ResultEnd::Suspended => (SUSPENDED.to_owned(), None, None),
    }
}

/// The name of a status key.
fn status_name(status: StatusKey) -> &'static str {
    match status {
        StatusKey::Failed => "failed",
        StatusKey::CannotProceed => "cannot_proceed",
    }
}

/// The end of a stored status, outcome and cause.
fn end_of(
    status: &str,
    outcome: Option<&str>,
    cause: Option<&Value>,
) -> Result<ResultEnd, ConvertError> {
    let status_key = |key| {
        Ok(ResultEnd::Status {
            status: key,
            cause: cause.map(|cause| from_json!(cause, "cause")).transpose()?,
        })
    };
    match (status, outcome) {
        (OK, Some(outcome)) => Outcome::parse(outcome)
            .map(ResultEnd::Outcome)
            .map_err(|_| bad(format!("outcome {outcome:?}"))),
        (LOST_ATTEMPT, None) => Ok(ResultEnd::LostAttempt),
        (SUSPENDED, None) => Ok(ResultEnd::Suspended),
        ("failed", None) => status_key(StatusKey::Failed),
        ("cannot_proceed", None) => status_key(StatusKey::CannotProceed),
        (other, _) => Err(bad(format!("result status {other:?}"))),
    }
}

/// The engine's recorded result of the stored `row` of the run `run`, its revisions read through
/// `ids`.
pub(crate) fn result_of(
    row: &ResultRow,
    run: &RunId,
    ids: &RevisionIds,
) -> Result<RecordedResult, ConvertError> {
    let result = &row.result;
    let unknown = |id: &RevisionId| bad(format!("revision {} is not known", id.0));
    let read = result
        .read
        .iter()
        .map(|id| ids.reference(id).cloned().ok_or_else(|| unknown(id)))
        .collect::<Result<Vec<_>, _>>()?;
    let produced = result
        .produced
        .iter()
        .map(|id| match ids.reference(id) {
            Some(reference) if reference.run == *run => Ok(reference.key.clone()),
            _ => Err(unknown(id)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let place = place_of(&result.place)?;
    if place.pass != result.pass {
        return Err(bad("a result's pass is not its place's"));
    }
    Ok(RecordedResult {
        frame: frame_id(result.frame),
        place,
        path: call_path(&result.call_path)?,
        end: end_of(
            &result.status,
            result.outcome.as_deref(),
            result.cause.as_ref(),
        )?,
        read,
        produced,
        made: result.made.iter().map(|id| resource_id(*id)).collect(),
        facts: from_json!(&result.facts, "facts")?,
        late: result.late,
    })
}

/// The facts of a result as the JSON stored with it.
pub(crate) fn facts_value(facts: &[ReportedFact]) -> Value {
    to_json!(&facts)
}

// ── Resources ────────────────────────────────────────────────────────────────────────────────

/// The engine's resource of the stored `row`.
pub(crate) fn resource_of(row: &ResourceRow) -> Resource {
    Resource {
        id: resource_id(row.id),
        effect: row.effect.clone(),
        resource: row.resource.clone(),
        owner: match &row.owner {
            ResourceOwner::Frame(frame) => Owner::Frame(frame_id(*frame)),
            ResourceOwner::Interaction(job) => Owner::Interaction(job.clone()),
            ResourceOwner::WorkItem => Owner::WorkItem,
        },
    }
}

/// The store's owner of the engine's owner `owner`, whose interaction is a job id.
pub(crate) fn stored_owner(owner: &Owner<FrameId, JobId>) -> Result<ResourceOwner, ConvertError> {
    Ok(match owner {
        Owner::Frame(frame) => ResourceOwner::Frame(stored_frame(frame)?),
        Owner::Interaction(job) => ResourceOwner::Interaction(job.clone()),
        Owner::WorkItem => ResourceOwner::WorkItem,
    })
}

// ── Payloads and records ─────────────────────────────────────────────────────────────────────

/// What a call job's payload holds: the job's run, frame and place, its bindings, who takes it,
/// whether it needs the worktree and is an assessment, its timeout clocks and attempt timeout,
/// whether it is late or timed out, the verdict its assessment handed it, and the head commit the
/// run had last pushed when it was planned.
///
/// Its JSON always has every key, and a payload with an unknown or a missing key is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallPayload {
    /// The run.
    pub(crate) run: RunId,
    /// The frame.
    pub(crate) frame: FrameId,
    /// The place in the frame.
    pub(crate) place: CallPlace,
    /// What it runs with.
    pub(crate) bindings: Bound,
    /// Who takes it.
    pub(crate) executor: Executor,
    /// Whether it needs the run's worktree.
    pub(crate) worktree: bool,
    /// Whether it is the assessment of a `check_verdict` call.
    pub(crate) assessment: bool,
    /// A human call's timeout clocks.
    pub(crate) timeouts: Vec<TimeoutClock>,
    /// An agent's or a command's attempt timeout.
    pub(crate) timeout: Option<Duration>,
    /// Whether the job is late.
    pub(crate) late: bool,
    /// Whether a status has left a timeout chain of this human call.
    pub(crate) timed_out: bool,
    /// The verdict its assessment handed a `check_verdict` job, by sha256.
    pub(crate) verdict: Option<Sha256>,
    /// The run's last pushed head when the job was planned.
    pub(crate) head: Option<RevId>,
}

/// The keys of a call job's payload, in order.
const CALL_KEYS: [&str; 13] = [
    "run",
    "frame",
    "place",
    "bindings",
    "executor",
    "worktree",
    "assessment",
    "timeouts",
    "timeout",
    "late",
    "timed_out",
    "verdict",
    "head",
];

/// The stored name of an executor.
fn executor_name(executor: Executor) -> &'static str {
    match executor {
        Executor::Plane => "plane",
        Executor::Runner => "runner",
        Executor::Interactive => "interactive",
        Executor::External => "external",
    }
}

/// The executor of a stored name.
fn executor_of(name: &str) -> Result<Executor, ConvertError> {
    match name {
        "plane" => Ok(Executor::Plane),
        "runner" => Ok(Executor::Runner),
        "interactive" => Ok(Executor::Interactive),
        "external" => Ok(Executor::External),
        other => Err(bad(format!("executor {other:?}"))),
    }
}

impl CallPayload {
    /// The payload's JSON.
    pub(crate) fn to_value(&self) -> Value {
        json!({
            "run": self.run.0,
            "frame": self.frame.0,
            "place": place_value(&self.place),
            "bindings": to_json!(&self.bindings),
            "executor": executor_name(self.executor),
            "worktree": self.worktree,
            "assessment": self.assessment,
            "timeouts": to_json!(&self.timeouts),
            "timeout": self.timeout.map(|timeout| to_json!(&timeout)),
            "late": self.late,
            "timed_out": self.timed_out,
            "verdict": self.verdict.as_ref().map(|verdict| verdict.0.clone()),
            "head": self.head.as_ref().map(|head| head.0.clone()),
        })
    }

    /// The payload `value` holds.
    pub(crate) fn from_value(value: &Value) -> Result<CallPayload, ConvertError> {
        let Value::Object(map) = value else {
            return Err(bad("a call job's payload is no mapping"));
        };
        if let Some(key) = map.keys().find(|key| !CALL_KEYS.contains(&key.as_str())) {
            return Err(bad(format!(
                "a call job's payload has the unknown key {key:?}"
            )));
        }
        let field = |key: &str| {
            map.get(key)
                .ok_or_else(|| bad(format!("a call job's payload has no {key:?}")))
        };
        let text = |key: &str| {
            field(key)?
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| bad(format!("a call job's {key:?} is no text")))
        };
        let flag = |key: &str| {
            field(key)?
                .as_bool()
                .ok_or_else(|| bad(format!("a call job's {key:?} is no flag")))
        };
        let optional = |key: &str| -> Result<Option<String>, ConvertError> {
            match field(key)? {
                Value::Null => Ok(None),
                Value::String(text) => Ok(Some(text.clone())),
                _ => Err(bad(format!("a call job's {key:?} is no text"))),
            }
        };
        let timeout = match field("timeout")? {
            Value::Null => None,
            value => Some(from_json!(value, "timeout")?),
        };
        Ok(CallPayload {
            run: RunId(text("run")?),
            frame: FrameId(text("frame")?),
            place: place_of(field("place")?)?,
            bindings: from_json!(field("bindings")?, "bindings")?,
            executor: executor_of(&text("executor")?)?,
            worktree: flag("worktree")?,
            assessment: flag("assessment")?,
            timeouts: from_json!(field("timeouts")?, "timeouts")?,
            timeout,
            late: flag("late")?,
            timed_out: flag("timed_out")?,
            verdict: optional("verdict")?.map(Sha256),
            head: optional("head")?.map(RevId),
        })
    }

    /// When the next timeout step of a human call with this payload falls, counted from
    /// `unblocked`, when its job became unblocked: the earliest time among its unfired steps,
    /// each the step's duration after the whole seconds of `unblocked`, as the engine's due rule
    /// counts it. `None` for a call that is late, has timed out or is an assessment, and for one
    /// with no unfired step.
    pub(crate) fn next_timeout(&self, unblocked: SystemTime) -> Option<SystemTime> {
        if self.late || self.timed_out || self.assessment {
            return None;
        }
        let from = PlaneTime(
            unblocked
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        );
        self.timeouts
            .iter()
            .filter(|clock| !clock.fired)
            .map(|clock| from.after(clock.after).0)
            .min()
            .map(|seconds| UNIX_EPOCH + std::time::Duration::from_secs(seconds))
    }
}

/// Where a planned `prepare` prepares from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrepareFrom {
    /// The run's last pushed head.
    Head(RevId),
    /// Every pinned base by repository key, for a failover's `prepare` before the first push.
    Bases(BTreeMap<RepoKey, RevId>),
    /// The pins, read when it runs.
    Pins,
}

/// A `prepare`'s payload: `{from: {head}}`, `{from: {bases}}` or `{}`.
pub(crate) fn prepare_payload(from: &PrepareFrom) -> Value {
    match from {
        PrepareFrom::Head(head) => json!({ "from": { "head": head.0 } }),
        PrepareFrom::Bases(bases) => {
            let bases: Map<String, Value> = bases
                .iter()
                .map(|(key, base)| (key.as_str().to_owned(), Value::String(base.0.clone())))
                .collect();
            json!({ "from": { "bases": bases } })
        }
        PrepareFrom::Pins => json!({}),
    }
}

/// A `pin`'s payload: the run a rematch ended, or `{}`.
pub(crate) fn pin_payload(rematched: Option<&RunId>) -> Value {
    match rematched {
        Some(run) => json!({ "rematched": run.0 }),
        None => json!({}),
    }
}

/// The run a `pin`'s payload names, as [`pin_payload`] writes it: the run a rematch ended, or
/// `None` for a payload without one. A `rematched` value that is no hyphenated run id is refused.
pub(crate) fn rematched_of(payload: &Value) -> Result<Option<runs::RunId>, ConvertError> {
    match payload.get("rematched") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(run)) => uuid(run, "rematched run").map(|id| Some(runs::RunId(id))),
        Some(other) => Err(bad(format!("rematched run {other}"))),
    }
}

/// The closing value of `closing` as the run's row keeps it.
pub(crate) fn closing_value(closing: &Closing) -> Value {
    to_json!(closing)
}

/// The closing value kept as `value`; one without `worktree_lost` reads as a kept worktree.
pub(crate) fn closing_of(value: &Value) -> Result<Closing, ConvertError> {
    from_json!(value, "closing value")
}

/// The key of an engine escalation's cause in its record's subject.
const ENGINE_CAUSE: &str = "engine_cause";

/// The subject of the record of an escalation the engine raises, with its cause when it has one.
pub(crate) fn escalation_subject(cause: Option<&Cause>) -> Value {
    match cause {
        Some(cause) => json!({ ENGINE_CAUSE: to_json!(cause) }),
        None => json!({}),
    }
}

/// The engine's cause in the escalation subject `subject`; `None` for a subject without one, such
/// as the table pipeline's `{cause: ESCALATION_CAUSE_…}`.
pub(crate) fn engine_cause(subject: &Value) -> Result<Option<Cause>, ConvertError> {
    subject
        .get(ENGINE_CAUSE)
        .map(|cause| from_json!(cause, "engine cause"))
        .transpose()
}

/// The subject of the record of a `cancelled` interaction: the resources the cancel path could
/// not undo.
pub(crate) fn cancelled_subject(left: &[ResourceId]) -> Value {
    json!({ "left": left.iter().map(|id| id.0.clone()).collect::<Vec<_>>() })
}

/// The subject of the record of a human call: its prompt and what it is bound to.
pub(crate) fn human_subject(prompt: &str, bindings: &Bound) -> Value {
    json!({ "prompt": prompt, "inputs": to_json!(bindings) })
}

/// Whether `place` stands in a rewind chain.
pub(crate) fn in_rewind(place: &CallPlace) -> bool {
    place
        .steps
        .iter()
        .any(|step| matches!(step.chain, PlaceChain::Rewind { .. }))
}

// ── Live jobs ────────────────────────────────────────────────────────────────────────────────

/// Whether `kind` is the kind of a call job of the engine.
pub(crate) fn is_call(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Job(JobKind::AgentCall | JobKind::CommandCall | JobKind::BuiltinCall)
            | Kind::Interaction(QueueInteraction::HumanCall)
    )
}

/// The engine's live job of the stored `job` of the run `run`, with the jobs it blocks by
/// `edges`, and the cause its escalation record's `subject` holds. `opened_by` is the run an
/// interaction's record names, if it names one.
///
/// A call job of another run, and an interaction whose record names another run, are held as
/// any other job of the item.
pub(crate) fn live_job(
    job: &Job,
    run: &RunId,
    opened_by: Option<&RunId>,
    edges: &[Edge],
    subject: Option<&Value>,
) -> Result<LiveJob, ConvertError> {
    let work = match job.kind {
        kind if is_call(kind) => {
            let payload = CallPayload::from_value(&job.payload)?;
            if payload.run == *run {
                LiveWork::Call {
                    frame: payload.frame,
                    place: payload.place,
                    late: payload.late,
                    assessment: payload.assessment,
                    timeouts: payload.timeouts,
                    timed_out: payload.timed_out,
                }
            } else {
                LiveWork::Other
            }
        }
        Kind::Interaction(_) if opened_by.is_some_and(|opened| opened != run) => LiveWork::Other,
        Kind::Interaction(kind) => LiveWork::Interaction(match kind {
            QueueInteraction::Answer => Some(InteractionKind::Answer),
            QueueInteraction::Escalation => Some(InteractionKind::Escalation),
            QueueInteraction::Capacity => Some(InteractionKind::Capacity),
            QueueInteraction::Cancelled => Some(InteractionKind::Cancelled),
            _ => None,
        }),
        Kind::Job(JobKind::Prepare) => LiveWork::Prepare,
        Kind::Job(JobKind::Release) => LiveWork::Release,
        Kind::Job(JobKind::AwaitMerged) => LiveWork::AwaitMerged,
        Kind::Job(JobKind::CancelPath) => LiveWork::CancelPath,
        Kind::Job(_) => LiveWork::Other,
    };
    let cause = match (job.kind, subject) {
        (Kind::Interaction(QueueInteraction::Escalation), Some(subject)) => engine_cause(subject)?,
        _ => None,
    };
    Ok(LiveJob {
        id: job.id.clone(),
        leased: job.status == JobStatus::Leased,
        work,
        cause,
        blocks: edges
            .iter()
            .filter(|edge| edge.blocker == job.id)
            .map(|edge| edge.blocked.clone())
            .collect(),
    })
}
