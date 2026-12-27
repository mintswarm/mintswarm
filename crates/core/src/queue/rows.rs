//! Checked conversions between the job queue's rows and the domain's values: decimal ids to and
//! from `bigint`, `u64` epochs and numbers, kind, status and executor names, and holder text.
//! Executors, statuses, block reasons, work item kinds and job and interaction kinds are stored by
//! their generated `job/v1` value names; `*_UNSPECIFIED` is never stored. A holder is stored as
//! a runner id, `plane:<instance>` or `session:<uuid>`, the console session's id in its one
//! canonical text, the lower-case hyphenated UUID. A pull row's phase is
//! read by its stored name. A value out of range is an error, never a panic.

use std::time::SystemTime;

use mintswarm_domain::ids::WorkItemId;
use mintswarm_domain::ids::{
    AskId, AttemptId, ConsoleSessionId, IdentityId, InteractionId, IssueNumber, JobId, LeaseEpoch,
    PrNumber, ProjectId, RunId, RunnerId,
};
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::interaction::notice::{NoticeHeader, NoticeKey, Recipients};
use mintswarm_domain::item_dag::pull::PullPhase;
use mintswarm_domain::ownership::Client;
use mintswarm_domain::priority::{ClassState, Priority, ShareState};
use mintswarm_domain::scale::Scale;
use mintswarm_proto::job::assignment::{ProbeSummary, RunnerPresence, RunnerStats};
use mintswarm_proto::job::claim_order::{ClaimCandidate, classify, level_of};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Holder, Job, JobScope, Lease, ServiceScope};
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{
    AttemptOutcomeKind, Harness, Hello, RunnerMode, RunnerState, StepKind, probe_result,
};
use mintswarm_proto::serde_naming::{self, Read};
use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::types::FromSql;
use uuid::Uuid;

use super::postgres::{PgJobQueueError, pg};
use super::{DirectiveRow, InteractionOutcome, InteractionRecord, ListedJob, RunRow};

/// The prefix of a plane instance's holder text.
const PLANE_PREFIX: &str = "plane:";

/// The error for a stored value out of the domain's range.
fn out_of_range(what: impl Into<String>) -> PgJobQueueError {
    PgJobQueueError::OutOfRange(what.into())
}

/// Column `index` of `row`.
pub(super) fn get<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, PgJobQueueError> {
    row.try_get(index).map_err(pg)
}

/// A job's id as its `bigint`; an id that is not one names no job.
pub(super) fn job_key(id: &JobId) -> Result<i64, PgJobQueueError> {
    id.0.parse()
        .map_err(|_| PgJobQueueError::UnknownJob(id.clone()))
}

/// A job's id from its `bigint`.
pub(super) fn job_id(key: i64) -> JobId {
    JobId(key.to_string())
}

/// A `u64` number as a `bigint`.
pub(super) fn to_bigint(value: u64, what: &str) -> Result<i64, PgJobQueueError> {
    i64::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// A `bigint` as a `u64` number.
pub(super) fn from_bigint(value: i64, what: &str) -> Result<u64, PgJobQueueError> {
    u64::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// The prefix of a console session's holder text.
const SESSION_PREFIX: &str = "session:";

/// Whether `text` is a console session id in its canonical text: a UUID, written as its
/// lower-case hyphenated form.
pub(crate) fn canonical_session(text: &str) -> bool {
    uuid::Uuid::parse_str(text).is_ok_and(|id| id.hyphenated().to_string() == text)
}

/// A holder as its text: the runner id, `plane:<instance>` or `session:<uuid>`. A runner id that
/// would read back as a plane instance or a console session is refused, and so is a console
/// session id that is not in its canonical text.
pub(crate) fn holder_text(holder: &Holder) -> Result<String, PgJobQueueError> {
    match holder {
        Holder::Runner(runner)
            if runner.0.starts_with(PLANE_PREFIX) || runner.0.starts_with(SESSION_PREFIX) =>
        {
            Err(PgJobQueueError::Holder(runner.clone()))
        }
        Holder::Session(session) if !canonical_session(&session.0) => Err(out_of_range(format!(
            "console session id {:?} is not a canonical UUID",
            session.0
        ))),
        Holder::Plane(_) | Holder::Runner(_) | Holder::Session(_) => Ok(holder.to_string()),
    }
}

/// A holder from its text. A `session:` text whose id is not in its canonical text is out of
/// range, since the store writes none.
pub(super) fn holder(text: String) -> Result<Holder, PgJobQueueError> {
    if let Some(instance) = text.strip_prefix(PLANE_PREFIX) {
        return Ok(Holder::Plane(instance.to_owned()));
    }
    match text.strip_prefix(SESSION_PREFIX) {
        Some(session) if canonical_session(session) => {
            Ok(Holder::Session(ConsoleSessionId(session.to_owned())))
        }
        Some(_) => Err(out_of_range(format!("holder {text:?}"))),
        None => Ok(Holder::Runner(RunnerId(text))),
    }
}

/// A kind from its stored name; a `*_UNSPECIFIED` name is out of range.
pub(super) fn kind(name: &str) -> Result<Kind, PgJobQueueError> {
    Kind::from_str_name(name).ok_or_else(|| out_of_range(format!("kind {name:?}")))
}

/// A kind's stored name; `Unspecified`, of either a job or an interaction kind, is out of range
/// and never stored.
pub(super) fn kind_name(kind: Kind) -> Result<&'static str, PgJobQueueError> {
    match kind {
        Kind::Job(JobKind::Unspecified) => Err(out_of_range("kind JOB_KIND_UNSPECIFIED")),
        Kind::Interaction(InteractionKind::Unspecified) => {
            Err(out_of_range("kind INTERACTION_KIND_UNSPECIFIED"))
        }
        Kind::Job(_) | Kind::Interaction(_) => Ok(kind.as_str_name()),
    }
}

/// An executor from its stored name; `EXECUTOR_UNSPECIFIED` is out of range.
pub(super) fn executor(name: &str) -> Result<Executor, PgJobQueueError> {
    Executor::from_str_name(name)
        .filter(|executor| *executor != Executor::Unspecified)
        .ok_or_else(|| out_of_range(format!("executor {name:?}")))
}

/// A status from its stored name; `JOB_STATUS_UNSPECIFIED` is out of range.
pub(super) fn status(name: &str) -> Result<JobStatus, PgJobQueueError> {
    JobStatus::from_str_name(name)
        .filter(|status| *status != JobStatus::Unspecified)
        .ok_or_else(|| out_of_range(format!("status {name:?}")))
}

/// An executor's stored name; `Unspecified` is out of range and never stored.
pub(super) fn executor_name(executor: Executor) -> Result<&'static str, PgJobQueueError> {
    match executor {
        Executor::Unspecified => Err(out_of_range("executor EXECUTOR_UNSPECIFIED")),
        Executor::Plane | Executor::Runner | Executor::Interactive | Executor::External => {
            Ok(executor.as_str_name())
        }
    }
}

/// A work item kind's stored name; `Unspecified` is out of range and never stored.
pub(super) fn work_item_kind_name(kind: WorkItemKind) -> Result<&'static str, PgJobQueueError> {
    match kind {
        WorkItemKind::Unspecified => Err(out_of_range("work item kind WORK_ITEM_KIND_UNSPECIFIED")),
        WorkItemKind::Design
        | WorkItemKind::Plan
        | WorkItemKind::Implementation
        | WorkItemKind::External => Ok(kind.as_str_name()),
    }
}

/// A block reason's stored name; `Unspecified` is out of range and never stored.
pub(super) fn block_reason_name(reason: BlockReason) -> Result<&'static str, PgJobQueueError> {
    match reason {
        BlockReason::Unspecified => Err(out_of_range("block reason BLOCK_REASON_UNSPECIFIED")),
        BlockReason::Pipeline
        | BlockReason::BlockedBy
        | BlockReason::Children
        | BlockReason::LandingOrder
        | BlockReason::Interaction
        | BlockReason::Capacity => Ok(reason.as_str_name()),
    }
}

/// A block reason from its stored name; `BLOCK_REASON_UNSPECIFIED` is out of range.
pub(super) fn block_reason(name: &str) -> Result<BlockReason, PgJobQueueError> {
    BlockReason::from_str_name(name)
        .filter(|reason| *reason != BlockReason::Unspecified)
        .ok_or_else(|| out_of_range(format!("block reason {name:?}")))
}

/// A JSON value as text, for a `::text::jsonb` parameter.
pub(super) fn json_text(value: &Value) -> String {
    value.to_string()
}

/// A JSON value from its text.
pub(super) fn json(text: &str, what: &str) -> Result<Value, PgJobQueueError> {
    serde_json::from_str(text).map_err(|_| out_of_range(format!("{what} is not JSON")))
}

/// A counter from its `integer`.
fn count(value: i32, what: &str) -> Result<u32, PgJobQueueError> {
    u32::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// A job's scope from its work item, project and number columns.
pub(super) fn scope(
    work_item: Option<i64>,
    project: Option<String>,
    issue: Option<i64>,
) -> Result<JobScope, PgJobQueueError> {
    match (work_item, project) {
        (None, None) if issue.is_none() => Ok(JobScope::Plane),
        (Some(item), None) => Ok(JobScope::Item(WorkItemId(item.to_string()))),
        (None, Some(project)) => Ok(JobScope::Service(ServiceScope {
            project: ProjectId(project),
            issue: issue
                .map(|issue| from_bigint(issue, "issue").map(IssueNumber))
                .transpose()?,
        })),
        _ => Err(out_of_range(
            "a job with both a work item and a project, or a number and no project",
        )),
    }
}

/// How many columns `sql::job_columns!` gives; the columns a statement selects after them are
/// read from this index on.
pub(super) const JOB_COLUMNS: usize = 26;

/// The job of a row whose first columns are the job columns of `sql::job_columns!`.
pub(super) fn job(row: &Row) -> Result<Job, PgJobQueueError> {
    let id: i64 = get(row, 0)?;
    let kind_name: String = get(row, 4)?;
    let executor_name: String = get(row, 5)?;
    let status_name: String = get(row, 6)?;
    let requirements: String = get(row, 7)?;
    let payload: String = get(row, 8)?;
    let lease_holder: Option<String> = get(row, 20)?;
    let lease_attempt: Option<String> = get(row, 21)?;
    let lease_expires_at: Option<SystemTime> = get(row, 22)?;
    let lease = match (lease_holder, lease_attempt, lease_expires_at) {
        (Some(holder_text), Some(attempt), Some(expires_at)) => Some(Lease {
            holder: holder(holder_text)?,
            attempt: AttemptId(attempt),
            expires_at,
        }),
        (None, None, None) => None,
        _ => return Err(out_of_range(format!("job {id} has a partial lease"))),
    };
    Ok(Job {
        id: job_id(id),
        scope: scope(get(row, 1)?, get(row, 2)?, get(row, 3)?)?,
        kind: kind(&kind_name)?,
        executor: executor(&executor_name)?,
        status: status(&status_name)?,
        requirements: json(&requirements, "requirements")?,
        payload: json(&payload, "payload")?,
        priority: get(row, 9)?,
        not_before: get(row, 10)?,
        open_since: get(row, 11)?,
        created_at: get(row, 12)?,
        attempts: count(get(row, 13)?, "attempts")?,
        gate_rounds: count(get(row, 14)?, "gate_rounds")?,
        coalesce_key: get(row, 15)?,
        rerun: get(row, 16)?,
        assigned_runner: get::<Option<String>>(row, 17)?.map(RunnerId),
        assigned_at: get(row, 18)?,
        last_executor: get::<Option<String>>(row, 19)?.map(holder).transpose()?,
        lease,
        lease_epoch: LeaseEpoch(from_bigint(get(row, 23)?, "lease_epoch")?),
        refused_at: get(row, 25)?,
    })
}

/// One row of `sql::TAKE_CANDIDATES`: the job's key, the job as the claim order reads it, its
/// assigned runner and the home runner of the active run it is bound to.
pub(super) fn take_candidate(
    row: &Row,
) -> Result<(i64, ClaimCandidate, Option<RunnerId>, Option<RunnerId>), PgJobQueueError> {
    let key: i64 = get(row, 0)?;
    let kind = kind(&get::<String>(row, 1)?)?;
    let started: bool = get(row, 7)?;
    let candidate = ClaimCandidate {
        job: job_id(key),
        project: get::<Option<String>>(row, 2)?.map(ProjectId),
        class: classify(kind, started),
        level: level_of(get(row, 3)?),
        open_since: get(row, 4)?,
        phase2_ready_at: get(row, 5)?,
    };
    Ok((
        key,
        candidate,
        get::<Option<String>>(row, 6)?.map(RunnerId),
        get::<Option<String>>(row, 8)?.map(RunnerId),
    ))
}

/// `base` with each level of the rows of `sql::LOAD_PRIORITY_SHARE` laid over its own: a level
/// with no row keeps `base`'s pass and active flag.
pub(super) fn share_over(base: &ShareState, rows: &[Row]) -> Result<ShareState, PgJobQueueError> {
    let mut classes = [ClassState::default(); 4];
    for (class, &level) in classes.iter_mut().zip(Priority::ALL) {
        *class = base.class(level);
    }
    for row in rows {
        let name: String = get(row, 0)?;
        let level = <Priority as Scale>::parse(&name)
            .ok_or_else(|| out_of_range(format!("priority level {name:?}")))?;
        let i = Priority::ALL
            .iter()
            .position(|&known| known == level)
            .ok_or_else(|| out_of_range(format!("priority level {name:?}")))?;
        classes[i] = ClassState {
            pass: from_bigint(get(row, 1)?, "pass")?,
            active: get(row, 2)?,
        };
    }
    Ok(base.clone().with_classes(classes))
}

/// The arrays `sql::SAVE_PRIORITY_SHARE` unnests: each level's name, pass and active flag.
pub(super) type ShareArrays = (Vec<&'static str>, Vec<i64>, Vec<bool>);

/// The three arrays `sql::SAVE_PRIORITY_SHARE` unnests for `state`: each level's name, pass and
/// active flag, in `Priority::ALL` order.
pub(super) fn share_arrays(state: &ShareState) -> Result<ShareArrays, PgJobQueueError> {
    let mut names = Vec::with_capacity(4);
    let mut passes = Vec::with_capacity(4);
    let mut active = Vec::with_capacity(4);
    for &level in Priority::ALL {
        let class = state.class(level);
        names.push(level.as_str());
        passes.push(to_bigint(class.pass, "pass")?);
        active.push(class.active);
    }
    Ok((names, passes, active))
}

/// The lease grant time of a job row: its `lease_granted_at` job column, index 24.
pub(super) fn granted_at(row: &Row) -> Result<Option<SystemTime>, PgJobQueueError> {
    get(row, 24)
}

/// A pull row's phase from its stored name.
pub(super) fn pull_phase(name: &str) -> Result<PullPhase, PgJobQueueError> {
    PullPhase::ALL
        .iter()
        .copied()
        .find(|phase| phase.as_str() == name)
        .ok_or_else(|| out_of_range(format!("pull phase {name:?}")))
}

/// How many columns `sql::listed_job_columns!` gives: the job columns and five more.
pub(super) const LISTED_JOB_COLUMNS: usize = JOB_COLUMNS + 5;

/// The listed job of a row whose first columns are those of `sql::listed_job_columns!`, in
/// the project whose tracker repository is `tracker_repository`.
pub(super) fn listed_job(
    row: &Row,
    tracker_repository: String,
) -> Result<ListedJob, PgJobQueueError> {
    let job = job(row)?;
    let project: Option<String> = get(row, JOB_COLUMNS)?;
    let issue: Option<i64> = get(row, JOB_COLUMNS + 1)?;
    let blockers: Vec<i64> = get(row, JOB_COLUMNS + 3)?;
    let phase: Option<String> = get(row, JOB_COLUMNS + 4)?;
    Ok(ListedJob {
        job,
        project: project.map(ProjectId),
        issue: issue
            .map(|issue| from_bigint(issue, "issue").map(IssueNumber))
            .transpose()?,
        paused: get(row, JOB_COLUMNS + 2)?,
        blocked_by: blockers.into_iter().map(job_id).collect(),
        tracker_repository,
        pull_phase: phase.as_deref().map(pull_phase).transpose()?,
    })
}

/// The interaction record of a row whose columns from `at` on are those of
/// `sql::interaction_columns!`, with its outcome when it has one; `None` when the row has no
/// record.
pub(super) fn interaction(
    row: &Row,
    at: usize,
) -> Result<Option<InteractionRecord>, PgJobQueueError> {
    let Some(id) = get::<Option<Uuid>>(row, at)? else {
        return Ok(None);
    };
    let kind_name: String = get(row, at + 5)?;
    let Kind::Interaction(kind) = kind(&kind_name)? else {
        return Err(out_of_range(format!(
            "interaction {id} of kind {kind_name:?}"
        )));
    };
    Ok(Some(InteractionRecord {
        id: InteractionId(id.to_string()),
        project: ProjectId(get(row, at + 1)?),
        issue: get::<Option<i64>>(row, at + 2)?
            .map(|issue| from_bigint(issue, "issue").map(IssueNumber))
            .transpose()?,
        repository: get(row, at + 3)?,
        pull: get::<Option<i64>>(row, at + 4)?
            .map(|pull| from_bigint(pull, "pull").map(PrNumber))
            .transpose()?,
        kind,
        job: job_id(get(row, at + 6)?),
        run: get::<Option<Uuid>>(row, at + 7)?.map(|run| RunId(run.to_string())),
        call_path: get(row, at + 8)?,
        ask: get::<Option<Uuid>>(row, at + 9)?.map(|ask| AskId(ask.to_string())),
        question: get(row, at + 10)?,
        subject: json(&get::<String>(row, at + 11)?, "subject")?,
        assigned_logins: get(row, at + 12)?,
        deadline_at: get(row, at + 13)?,
        opened_at: get(row, at + 14)?,
        closed_at: get(row, at + 15)?,
        ended: outcome(row, at + 16)?,
        notice: notice(row, at + 25)?,
    }))
}

/// The notice columns of `sql::interaction_columns!`, which start at `at`: the key and the
/// recipients of a notice, or `None` for a record with no key.
fn notice(row: &Row, at: usize) -> Result<Option<NoticeHeader>, PgJobQueueError> {
    let Some(key) = get::<Option<String>>(row, at)? else {
        return Ok(None);
    };
    let invalid = |error| out_of_range(format!("notice {key:?}: {error}"));
    let recipients = Recipients::from_parts(get(row, at + 1)?, get(row, at + 2)?)
        .map_err(|error| invalid(error.to_string()))?;
    Ok(Some(NoticeHeader {
        key: NoticeKey::new(key.clone()).map_err(|error| invalid(error.to_string()))?,
        recipients,
    }))
}

/// The outcome columns of `sql::interaction_columns!`, which start at `at`: when the interaction
/// ended and how, or `None` while it is open.
fn outcome(
    row: &Row,
    at: usize,
) -> Result<Option<(SystemTime, InteractionOutcome)>, PgJobQueueError> {
    let Some(ending) = get::<Option<String>>(row, at)? else {
        return Ok(None);
    };
    let client: Option<String> = get(row, at + 6)?;
    let outcome = InteractionOutcome {
        ending: InteractionEnding::parse(&ending)
            .ok_or_else(|| out_of_range(format!("ending {ending:?}")))?,
        outcome: get(row, at + 1)?,
        answer: json(&get::<String>(row, at + 2)?, "answer")?,
        reason: get(row, at + 3)?,
        identity: get::<Option<String>>(row, at + 4)?.map(IdentityId),
        login: get(row, at + 5)?,
        client: client
            .map(|client| {
                Client::parse(&client).ok_or_else(|| out_of_range(format!("client {client:?}")))
            })
            .transpose()?,
        source_url: get(row, at + 7)?,
    };
    Ok(Some((get(row, at + 8)?, outcome)))
}

/// The directive row of a row of `sql::DIRECTIVES_OF_PROJECT`, in the project whose tracker
/// repository is `tracker_repository`.
pub(super) fn directive_row(
    row: &Row,
    tracker_repository: String,
) -> Result<DirectiveRow, PgJobQueueError> {
    let listed = listed_job(row, tracker_repository)?;
    let capacity: Option<i64> = get(row, LISTED_JOB_COLUMNS)?;
    let other_edges: i64 = get(row, LISTED_JOB_COLUMNS + 1)?;
    Ok(DirectiveRow {
        capacity: capacity.map(job_id),
        other_edges: from_bigint(other_edges, "edge count")?,
        phase2_ready_at: get(row, LISTED_JOB_COLUMNS + 2)?,
        item_started: get(row, LISTED_JOB_COLUMNS + 3)?,
        home_runner: get::<Option<String>>(row, LISTED_JOB_COLUMNS + 4)?.map(RunnerId),
        granted_at: granted_at(row)?,
        listed,
    })
}

/// A stage run from a row of `sql::STAGE_RUNS`. A row of a kind that is not a stage kind, an
/// outcome that is not an attempt outcome, or a leased job without its attempt or grant time is
/// out of range.
pub(super) fn run_row(row: &Row) -> Result<RunRow, PgJobQueueError> {
    let attempt: Option<String> = get(row, 0)?;
    let job: i64 = get(row, 1)?;
    let project: Option<String> = get(row, 2)?;
    let issue: Option<i64> = get(row, 3)?;
    let kind_text: String = get(row, 4)?;
    let holder_text: Option<String> = get(row, 5)?;
    let started_at: Option<SystemTime> = get(row, 6)?;
    let ended_at: Option<SystemTime> = get(row, 7)?;
    let outcome: Option<String> = get(row, 8)?;
    let partial = || out_of_range(format!("the stage run of job {job} is partial"));
    let kind = match kind(&kind_text)? {
        Kind::Job(stage) if stage.is_stage() => stage,
        other => return Err(out_of_range(format!("stage run of kind {other}"))),
    };
    let ended = match (ended_at, outcome) {
        (Some(ended_at), Some(outcome)) => Some((
            ended_at,
            AttemptOutcomeKind::from_str_name(&outcome)
                .filter(|outcome| *outcome != AttemptOutcomeKind::Unspecified)
                .ok_or_else(|| out_of_range(format!("attempt outcome {outcome:?}")))?,
        )),
        (None, None) => None,
        _ => return Err(partial()),
    };
    Ok(RunRow {
        attempt: AttemptId(attempt.ok_or_else(partial)?),
        job: job_id(job),
        project: ProjectId(project.ok_or_else(partial)?),
        item: issue
            .map(|issue| from_bigint(issue, "issue").map(IssueNumber))
            .transpose()?,
        kind,
        holder: holder(holder_text.ok_or_else(partial)?)?,
        started_at: started_at.ok_or_else(partial)?,
        ended,
    })
}

/// The full name of the generated step kind enum.
const STEP_KIND: &str = "mintswarm.runner.v1.StepKind";

/// The full name of the generated runner mode enum.
const RUNNER_MODE: &str = "mintswarm.runner.v1.RunnerMode";

/// The full name of the generated runner state enum.
const RUNNER_STATE: &str = "mintswarm.runner.v1.RunnerState";

/// The first second RFC 3339 can write, 0001-01-01T00:00:00Z.
const FIRST_WRITABLE: i64 = -62_135_596_800;

/// The last second RFC 3339 can write, 9999-12-31T23:59:59Z.
const LAST_WRITABLE: i64 = 253_402_300_799;

/// `time` as RFC 3339 text when its seconds lie within 0001-01-01T00:00:00Z to
/// 9999-12-31T23:59:59Z, tested before the text is formatted; `None` outside that range.
pub(crate) fn rfc3339_within_range(time: &Timestamp) -> Option<String> {
    (FIRST_WRITABLE..=LAST_WRITABLE)
        .contains(&time.seconds)
        .then(|| time.to_string())
}

/// A runner's capabilities as the presence row's `capabilities` holds them, from its `hello`:
/// its harnesses in serde naming, each probe's id with whether its result is known, and its
/// step kinds by their serde names, an unspecified one left out.
pub(crate) fn capabilities_json(hello: &Hello) -> Value {
    let harnesses: Vec<Value> = hello
        .harnesses
        .iter()
        .filter_map(|harness| serde_naming::to_value(harness).ok())
        .collect();
    let probes: Vec<ProbeSummary> = hello
        .capabilities
        .iter()
        .map(|probe| ProbeSummary {
            id: probe.id.clone(),
            passed: matches!(probe.result, Some(probe_result::Result::Known(_))),
        })
        .collect();
    let step_kinds: Vec<Value> = hello
        .step_kinds
        .iter()
        .filter_map(|step| serde_naming::enum_to_value(STEP_KIND, *step).ok())
        .collect();
    serde_json::json!({
        "harnesses": harnesses,
        "probes": probes,
        "step_kinds": step_kinds,
    })
}

/// A stored harness: an object holding its `id` and `version`, as the hand-written harness it
/// was written from required, read leniently in serde naming.
fn harness(value: &Value) -> Option<Harness> {
    let object = value.as_object()?;
    if ["id", "version"]
        .iter()
        .any(|key| object.get(*key).is_none_or(Value::is_null))
    {
        return None;
    }
    serde_naming::from_value(value, Read::Lenient).ok()
}

/// A stored step kind, by its serde name.
fn step_kind(value: &Value) -> Option<StepKind> {
    let number = serde_naming::enum_from_value(STEP_KIND, value).ok()?;
    StepKind::try_from(number).ok()
}

/// Each of `part`'s items read by `read`, or none at all when `part` is not a list or one of
/// its items does not read.
fn all_or_none<T>(part: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    part.and_then(Value::as_array)
        .and_then(|items| items.iter().map(read).collect::<Option<Vec<T>>>())
        .unwrap_or_default()
}

/// The capabilities a presence row's `capabilities` text holds; a missing or unreadable part,
/// one with an item that does not read, reads as none.
pub(super) fn capabilities(text: &str) -> (Vec<Harness>, Vec<ProbeSummary>, Vec<StepKind>) {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let probes = value
        .get("probes")
        .cloned()
        .and_then(|part| serde_json::from_value(part).ok())
        .unwrap_or_default();
    (
        all_or_none(value.get("harnesses"), harness),
        probes,
        all_or_none(value.get("step_kinds"), step_kind),
    )
}

/// The serde name of the value numbered `number` of `enum_full_name`, or `default` for one
/// that has none, such as the unspecified value.
fn enum_name(enum_full_name: &str, number: i32, default: &str) -> String {
    match serde_naming::enum_to_value(enum_full_name, number) {
        Ok(Value::String(name)) => name,
        _ => default.to_owned(),
    }
}

/// A runner mode's stored name, such as `observer`; an unspecified mode is stored as `worker`.
pub(crate) fn mode_name(mode: RunnerMode) -> String {
    enum_name(RUNNER_MODE, i32::from(mode), "worker")
}

/// A runner state's stored name, such as `draining`; an unspecified state is stored as
/// `online`.
pub(crate) fn state_name(state: RunnerState) -> String {
    enum_name(RUNNER_STATE, i32::from(state), "online")
}

/// The number of `enum_full_name`'s value stored as `name`.
fn stored_enum(enum_full_name: &str, name: &str, what: &str) -> Result<i32, PgJobQueueError> {
    serde_naming::enum_from_value(enum_full_name, &Value::String(name.to_owned()))
        .map_err(|_| out_of_range(format!("{what} {name:?}")))
}

/// A runner's mode from its stored name.
pub(super) fn mode(name: &str) -> Result<RunnerMode, PgJobQueueError> {
    RunnerMode::try_from(stored_enum(RUNNER_MODE, name, "runner mode")?)
        .map_err(|_| out_of_range(format!("runner mode {name:?}")))
}

/// A runner's state from its stored name.
pub(super) fn state(name: &str) -> Result<RunnerState, PgJobQueueError> {
    RunnerState::try_from(stored_enum(RUNNER_STATE, name, "runner state")?)
        .map_err(|_| out_of_range(format!("runner state {name:?}")))
}

/// A load from its stored JSON text; anything but a number reads as 0.
pub(super) fn load(text: &str) -> f64 {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0)
}

/// A live runner from a row of `sql::LIVE_RUNNERS`.
pub(super) fn presence(row: &Row) -> Result<RunnerPresence, PgJobQueueError> {
    let (harnesses, probes, step_kinds) = capabilities(&get::<String>(row, 8)?);
    Ok(RunnerPresence {
        runner: RunnerId(get(row, 0)?),
        project: get::<Option<String>>(row, 1)?.map(ProjectId),
        mode: mode(&get::<String>(row, 2)?)?,
        state: state(&get::<String>(row, 3)?)?,
        workers_free: count(get(row, 4)?, "workers_free")?,
        workers_total: count(get(row, 5)?, "workers_total")?,
        load: load(&get::<String>(row, 6)?),
        suspended_kept: get::<Vec<i64>>(row, 7)?.into_iter().map(job_id).collect(),
        harnesses,
        probes,
        step_kinds,
        throttled: get(row, 9)?,
        budget_exhausted: get(row, 10)?,
    })
}

/// A runner's record on one kind from a row of `sql::RUNNER_STATS`.
pub(super) fn stats(row: &Row) -> Result<((RunnerId, Kind), RunnerStats), PgJobQueueError> {
    let attempts = from_bigint(get(row, 2)?, "attempts")?;
    let successes = from_bigint(get(row, 3)?, "successes")?;
    Ok((
        (RunnerId(get(row, 0)?), kind(&get::<String>(row, 1)?)?),
        RunnerStats {
            attempts,
            successes,
            mean_success_seconds: get(row, 4)?,
        },
    ))
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::ids::{
        ConsoleSessionId, IssueNumber, JobId, ProjectId, RunnerId, WorkItemId,
    };
    use mintswarm_proto::job::kind::Kind;
    use mintswarm_proto::job::queue::{Holder, JobScope, ServiceScope};
    use mintswarm_proto::job::specified;
    use mintswarm_proto::job::v1::{
        BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
    };

    use mintswarm_domain::item_dag::pull::PullPhase;

    use super::{
        PgJobQueueError, block_reason_name, executor, executor_name, from_bigint, holder,
        holder_text, job_key, kind, kind_name, pull_phase, scope, status, to_bigint,
        work_item_kind_name,
    };

    #[test]
    fn pull_phases_read_by_their_stored_names() {
        for phase in PullPhase::ALL {
            assert_eq!(pull_phase(phase.as_str()).unwrap(), *phase);
        }
        assert!(pull_phase("PULL_PHASE_READY").is_err());
    }

    /// A console session id in its canonical text.
    const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

    #[test]
    fn holders_round_trip_and_a_plane_or_session_like_runner_is_refused() {
        for written in [
            Holder::Plane("i-1".into()),
            Holder::Runner(RunnerId("r1".into())),
            Holder::Session(ConsoleSessionId(SESSION.into())),
        ] {
            assert_eq!(holder(holder_text(&written).unwrap()).unwrap(), written);
        }
        assert_eq!(
            holder_text(&Holder::Session(ConsoleSessionId(SESSION.into()))).unwrap(),
            format!("session:{SESSION}")
        );
        for runner in ["plane:x", "session:x", &format!("session:{SESSION}")] {
            assert!(
                matches!(
                    holder_text(&Holder::Runner(RunnerId(runner.to_owned()))),
                    Err(PgJobQueueError::Holder(_))
                ),
                "{runner}"
            );
        }
    }

    #[test]
    fn a_session_id_that_is_not_canonical_is_refused_on_write_and_on_read() {
        for id in [
            SESSION.to_uppercase(),
            format!("{{{SESSION}}}"),
            SESSION.replace('-', ""),
            format!("urn:uuid:{SESSION}"),
            "not-a-uuid".to_owned(),
            String::new(),
        ] {
            assert!(
                matches!(
                    holder_text(&Holder::Session(ConsoleSessionId(id.clone()))),
                    Err(PgJobQueueError::OutOfRange(_))
                ),
                "write {id:?}"
            );
            assert!(
                matches!(
                    holder(format!("session:{id}")),
                    Err(PgJobQueueError::OutOfRange(_))
                ),
                "read {id:?}"
            );
        }
    }

    #[test]
    fn ids_and_numbers_are_range_checked() {
        assert_eq!(job_key(&JobId("42".into())).unwrap(), 42);
        assert!(matches!(
            job_key(&JobId("x".into())),
            Err(PgJobQueueError::UnknownJob(_))
        ));
        assert!(matches!(
            to_bigint(u64::MAX, "issue"),
            Err(PgJobQueueError::OutOfRange(_))
        ));
        assert!(matches!(
            from_bigint(-1, "lease_epoch"),
            Err(PgJobQueueError::OutOfRange(_))
        ));
        assert_eq!(from_bigint(i64::MAX, "issue").unwrap(), i64::MAX as u64);
    }

    #[test]
    fn names_are_checked() {
        for value in specified::<Executor>() {
            assert_eq!(executor(executor_name(value).unwrap()).unwrap(), value);
        }
        for value in specified::<JobStatus>() {
            assert_eq!(status(value.as_str_name()).unwrap(), value);
        }
        for value in specified::<WorkItemKind>() {
            assert_eq!(work_item_kind_name(value).unwrap(), value.as_str_name());
        }
        for value in specified::<BlockReason>() {
            assert_eq!(block_reason_name(value).unwrap(), value.as_str_name());
        }
        assert!(executor("nobody").is_err());
        assert!(status("done").is_err());
        assert!(executor("EXECUTOR_UNSPECIFIED").is_err());
        assert!(status("JOB_STATUS_UNSPECIFIED").is_err());
        assert!(executor("plane").is_err());
        assert!(status("open").is_err());
        assert!(executor_name(Executor::Unspecified).is_err());
        assert!(work_item_kind_name(WorkItemKind::Unspecified).is_err());
        assert!(block_reason_name(BlockReason::Unspecified).is_err());
        assert!(kind("no_such_kind").is_err());
    }

    #[test]
    fn kind_names_are_checked() {
        let kinds = specified::<JobKind>()
            .map(Kind::Job)
            .chain(specified::<InteractionKind>().map(Kind::Interaction));
        for value in kinds {
            let name = kind_name(value).unwrap();
            assert_eq!(name, value.as_str_name());
            assert_eq!(kind(name).unwrap(), value);
        }
        assert!(kind_name(Kind::Job(JobKind::Unspecified)).is_err());
        assert!(kind_name(Kind::Interaction(InteractionKind::Unspecified)).is_err());
        assert!(kind("JOB_KIND_UNSPECIFIED").is_err());
        assert!(kind("INTERACTION_KIND_UNSPECIFIED").is_err());
        assert!(kind("evaluate").is_err());
    }

    #[test]
    fn scopes_need_exactly_one_owner() {
        assert_eq!(
            scope(Some(7), None, None).unwrap(),
            JobScope::Item(WorkItemId("7".into()))
        );
        assert_eq!(
            scope(None, Some("p".into()), Some(3)).unwrap(),
            JobScope::Service(ServiceScope {
                project: ProjectId("p".into()),
                issue: Some(IssueNumber(3)),
            })
        );
        assert_eq!(scope(None, None, None).unwrap(), JobScope::Plane);
        assert!(scope(None, None, Some(3)).is_err());
        assert!(scope(Some(7), Some("p".into()), None).is_err());
        assert!(scope(None, Some("p".into()), Some(-3)).is_err());
    }
}
