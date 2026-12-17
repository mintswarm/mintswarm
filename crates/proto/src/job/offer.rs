//! The offer rule of the session executor's directives (design #577, §5): which runner jobs a
//! console session may take while no runner fits them.
//!
//! A pending directive is a runner job that [`offered`] accepts: a runner job of a work item,
//! ready as [`Job::ready`] judges it with its own `capacity` edge left out and no other edge,
//! whose requirements a Claude Code session meets. The rule is a pure function of the job and
//! plain inputs, with `now` passed in, so the directive read, the take and the pending event
//! share it.

use std::time::SystemTime;

use mintswarm_domain::queue::Retries;

use crate::job::assignment::Requirements;
use crate::job::planner::job_executor;
use crate::job::queue::{Job, JobScope};
use crate::job::v1::Executor;

/// The id of the Claude Code harness, the one harness a console session runs on: a job that
/// requires any other harness is never offered.
pub const SESSION_HARNESS: &str = "claude";

/// The requirements of `job` when a console session may take it at `now`, `None` when it may
/// not. `paused` says whether its work item is paused, `capacity_only` whether its blockers are
/// its own `capacity` job and nothing else, and `retries` the retry settings of its kind.
///
/// A job is offered when:
///
/// - it is taken by a runner, by its kind or, for a built-in call, by the executor stored with it
///   ([`job_executor`]), and it belongs to a work item;
/// - `capacity_only` holds, and it is ready as [`Job::ready`] judges it with that edge left
///   out: `open` or `failed`, not refused, with retries left, its work item not paused and its
///   `not_before` passed;
/// - its requirements read as [`Requirements`], ask for no probe, and name no harness other
///   than [`SESSION_HARNESS`].
///
/// The answer carries the job's `model` requirement, which the directive passes on.
pub fn offered(
    job: &Job,
    paused: bool,
    capacity_only: bool,
    retries: Retries,
    now: SystemTime,
) -> Option<Requirements> {
    if job_executor(job) != Executor::Runner || !matches!(job.scope, JobScope::Item(_)) {
        return None;
    }
    if !capacity_only || !job.ready(false, paused, retries, now) {
        return None;
    }
    let requirements = Requirements::read(&job.requirements)?;
    let harness_fits = requirements
        .harness
        .as_deref()
        .is_none_or(|harness| harness == SESSION_HARNESS);
    (requirements.probes.is_empty() && harness_fits).then_some(requirements)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use mintswarm_domain::ids::{JobId, LeaseEpoch, ProjectId, WorkItemId};
    use mintswarm_domain::queue::Retries;
    use serde_json::{Value, json};

    use super::{SESSION_HARNESS, offered};
    use crate::job::kind::Kind;
    use crate::job::queue::{Job, JobScope, ServiceScope};
    use crate::job::v1::{Executor, JobKind, JobStatus};

    const RETRIES: Retries = Retries {
        max_attempts: 3,
        backoff_seconds: 30,
    };

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
    }

    /// An open implement job of a work item, ready at [`now`], with `requirements`.
    fn job(requirements: Value) -> Job {
        let at = now() - Duration::from_secs(60);
        Job {
            id: JobId("1".to_owned()),
            scope: JobScope::Item(WorkItemId("7".to_owned())),
            kind: Kind::Job(JobKind::Implement),
            executor: Executor::Runner,
            status: JobStatus::Open,
            requirements,
            payload: json!({}),
            priority: 1,
            not_before: at,
            open_since: at,
            created_at: at,
            attempts: 0,
            gate_rounds: 0,
            coalesce_key: None,
            rerun: false,
            assigned_runner: None,
            assigned_at: None,
            last_executor: None,
            lease: None,
            lease_epoch: LeaseEpoch(0),
            refused_at: None,
        }
    }

    fn offers(job: &Job) -> bool {
        offered(job, false, true, RETRIES, now()).is_some()
    }

    #[test]
    fn a_ready_runner_job_held_back_only_by_capacity_is_offered() {
        let requirements = offered(&job(json!({})), false, true, RETRIES, now());
        assert_eq!(requirements.map(|r| r.model), Some(None));
        assert!(offers(&job(Value::Null)));
        assert!(offers(&job(json!({ "harness": SESSION_HARNESS }))));
    }

    #[test]
    fn a_job_with_other_blockers_is_not_offered() {
        assert!(offered(&job(json!({})), false, false, RETRIES, now()).is_none());
    }

    #[test]
    fn a_paused_item_is_not_offered() {
        assert!(offered(&job(json!({})), true, true, RETRIES, now()).is_none());
    }

    #[test]
    fn a_job_in_backoff_is_not_offered() {
        let mut waiting = job(json!({}));
        waiting.not_before = now() + Duration::from_secs(1);
        assert!(!offers(&waiting));
    }

    #[test]
    fn a_refused_job_is_not_offered() {
        let mut refused = job(json!({}));
        refused.refused_at = Some(now());
        assert!(!offers(&refused));
    }

    #[test]
    fn an_exhausted_job_is_not_offered() {
        let mut exhausted = job(json!({}));
        exhausted.status = JobStatus::Failed;
        exhausted.attempts = RETRIES.max_attempts;
        assert!(!offers(&exhausted));
        exhausted.attempts = RETRIES.max_attempts - 1;
        assert!(
            offers(&exhausted),
            "a failed job with retries left is offered"
        );
    }

    #[test]
    fn a_leased_job_is_not_offered() {
        let mut leased = job(json!({}));
        leased.status = JobStatus::Leased;
        assert!(!offers(&leased));
    }

    #[test]
    fn a_job_requiring_probes_is_not_offered() {
        assert!(!offers(&job(json!({ "probes": ["gpu"] }))));
    }

    #[test]
    fn a_job_requiring_another_harness_is_not_offered() {
        assert!(!offers(&job(json!({ "harness": "codex" }))));
    }

    #[test]
    fn unreadable_requirements_are_not_offered() {
        assert!(!offers(&job(json!({ "unknown": true }))));
        assert!(!offers(&job(json!("claude"))));
    }

    #[test]
    fn a_service_or_plane_job_is_not_offered() {
        let mut service = job(json!({}));
        service.scope = JobScope::Service(ServiceScope {
            project: ProjectId("p".to_owned()),
            issue: None,
        });
        assert!(!offers(&service), "a runner kind with no work item");
        let mut plane = job(json!({}));
        plane.kind = Kind::Job(JobKind::Land);
        plane.executor = Executor::Plane;
        assert!(!offers(&plane), "a plane kind");
    }

    /// [`job`] as a job of `kind` stored with `executor`.
    fn call(kind: JobKind, executor: Executor) -> Job {
        Job {
            kind: Kind::Job(kind),
            executor,
            ..job(json!({}))
        }
    }

    #[test]
    fn a_ready_agent_or_command_call_is_offered() {
        assert!(offers(&call(JobKind::AgentCall, Executor::Runner)));
        assert!(offers(&call(JobKind::CommandCall, Executor::Runner)));
    }

    #[test]
    fn a_built_in_call_is_offered_by_its_stored_executor() {
        assert!(offers(&call(JobKind::BuiltinCall, Executor::Runner)));
        for executor in [Executor::Plane, Executor::External, Executor::Interactive] {
            assert!(!offers(&call(JobKind::BuiltinCall, executor)), "{executor}");
        }
    }

    #[test]
    fn a_runner_built_in_call_keeps_the_other_conditions() {
        let ready = call(JobKind::BuiltinCall, Executor::Runner);
        assert!(
            offered(&ready, true, true, RETRIES, now()).is_none(),
            "paused"
        );
        assert!(
            offered(&ready, false, false, RETRIES, now()).is_none(),
            "another blocker"
        );
        let mut waiting = ready.clone();
        waiting.not_before = now() + Duration::from_secs(1);
        assert!(!offers(&waiting), "in backoff");
        let mut service = ready;
        service.scope = JobScope::Service(ServiceScope {
            project: ProjectId("p".to_owned()),
            issue: None,
        });
        assert!(!offers(&service), "no work item");
    }

    #[test]
    fn the_model_is_passed_on() {
        let requirements = offered(
            &job(json!({ "harness": SESSION_HARNESS, "model": "opus" })),
            false,
            true,
            RETRIES,
            now(),
        );
        assert_eq!(requirements.and_then(|r| r.model), Some("opus".to_owned()));
    }
}
