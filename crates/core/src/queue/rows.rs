//! Checked conversions between the job queue's rows and the domain's values: decimal ids to and
//! from `bigint`, `u64` epochs and numbers, kind, status and executor names, and holder text.
//! Executors, statuses, block reasons, work item kinds and job and interaction kinds are stored by
//! their generated `job/v1` value names; `*_UNSPECIFIED` is never stored. A value out of range is
//! an error, never a panic.

use std::time::SystemTime;

use mintswarm_domain::ids::WorkItemId;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId};
use mintswarm_domain::plane::{HarnessInfo, ProbeSummary, RunnerInfo, RunnerMode, RunnerState};
use mintswarm_domain::priority::{ClassState, Priority, ShareState};
use mintswarm_domain::scale::Scale;
use mintswarm_domain::work::StepKind;
use mintswarm_proto::job::assignment::{RunnerPresence, RunnerStats};
use mintswarm_proto::job::claim_order::{ClaimCandidate, classify, level_of};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Holder, Job, JobScope, Lease, ServiceScope};
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::types::FromSql;

use super::postgres::{PgJobQueueError, pg};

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

/// A holder as its text: the runner id, or `plane:<instance>`. A runner id that would read back
/// as a plane instance is refused.
pub(crate) fn holder_text(holder: &Holder) -> Result<String, PgJobQueueError> {
    if let Holder::Runner(runner) = holder
        && runner.0.starts_with(PLANE_PREFIX)
    {
        return Err(PgJobQueueError::Holder(runner.clone()));
    }
    Ok(holder.to_string())
}

/// A holder from its text.
pub(super) fn holder(text: String) -> Holder {
    match text.strip_prefix(PLANE_PREFIX) {
        Some(instance) => Holder::Plane(instance.to_owned()),
        None => Holder::Runner(RunnerId(text)),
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

/// A JSON value as text, for a `::text::jsonb` parameter.
pub(super) fn json_text(value: &Value) -> String {
    value.to_string()
}

/// A JSON value from its text.
fn json(text: &str, what: &str) -> Result<Value, PgJobQueueError> {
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
            holder: holder(holder_text),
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
        last_executor: get::<Option<String>>(row, 19)?.map(holder),
        lease,
        lease_epoch: LeaseEpoch(from_bigint(get(row, 23)?, "lease_epoch")?),
        refused_at: get(row, 25)?,
    })
}

/// One row of `sql::TAKE_CANDIDATES`: the job's key, the job as the claim order reads it, and
/// its assigned runner.
pub(super) fn take_candidate(
    row: &Row,
) -> Result<(i64, ClaimCandidate, Option<RunnerId>), PgJobQueueError> {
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
    Ok((key, candidate, get::<Option<String>>(row, 6)?.map(RunnerId)))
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

/// A runner's capabilities as the presence row's `capabilities` holds them: its harnesses with
/// their models, its probes' results and its step kinds.
pub(crate) fn capabilities_json(info: &RunnerInfo) -> Value {
    serde_json::json!({
        "harnesses": info.harnesses,
        "probes": info.probes,
        "step_kinds": info.step_kinds,
    })
}

/// The capabilities a presence row's `capabilities` text holds; a missing or unreadable part
/// reads as none.
pub(super) fn capabilities(text: &str) -> (Vec<HarnessInfo>, Vec<ProbeSummary>, Vec<StepKind>) {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let part = |key: &str| value.get(key).cloned().unwrap_or(Value::Null);
    (
        serde_json::from_value(part("harnesses")).unwrap_or_default(),
        serde_json::from_value(part("probes")).unwrap_or_default(),
        serde_json::from_value(part("step_kinds")).unwrap_or_default(),
    )
}

/// A runner's mode from its stored name.
pub(super) fn mode(name: &str) -> Result<RunnerMode, PgJobQueueError> {
    RunnerMode::from_name(name).ok_or_else(|| out_of_range(format!("runner mode {name:?}")))
}

/// A runner's state from its stored name.
pub(super) fn state(name: &str) -> Result<RunnerState, PgJobQueueError> {
    RunnerState::from_name(name).ok_or_else(|| out_of_range(format!("runner state {name:?}")))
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
    use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId, WorkItemId};
    use mintswarm_proto::job::kind::Kind;
    use mintswarm_proto::job::queue::{Holder, JobScope, ServiceScope};
    use mintswarm_proto::job::specified;
    use mintswarm_proto::job::v1::{
        BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
    };

    use super::{
        PgJobQueueError, block_reason_name, executor, executor_name, from_bigint, holder,
        holder_text, job_key, kind, kind_name, scope, status, to_bigint, work_item_kind_name,
    };

    #[test]
    fn holders_round_trip_and_a_plane_like_runner_is_refused() {
        for written in [
            Holder::Plane("i-1".into()),
            Holder::Runner(RunnerId("r1".into())),
        ] {
            assert_eq!(holder(holder_text(&written).unwrap()), written);
        }
        assert!(matches!(
            holder_text(&Holder::Runner(RunnerId("plane:x".into()))),
            Err(PgJobQueueError::Holder(_))
        ));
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
