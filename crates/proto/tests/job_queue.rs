//! The job queue's model: readiness, leases, fences, retries, and the shape of the `JobQueue`
//! contract.

#![cfg(test)]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{
    AttemptId, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId, WorkItemId,
};
use mintswarm_domain::interaction::EndingRule;
use mintswarm_domain::queue::{Retries, RetryClass, RetryDecision};
use mintswarm_proto::job::interaction::{Answer, Answered, EndedInteraction, RecordedJob};
use mintswarm_proto::job::kind::{Kind, Step};
use mintswarm_proto::job::queue::{
    AssignSettings, Assigned, AttemptFailure, AttemptRecord, Carry, CheckpointRef, Coalesced,
    Completed, ContinueFor, Edge, EdgeEnd, Expired, Expiry, Fenced, HeldRenewal, Holder, Job,
    JobFence, JobQueue, JobScope, LoggedOutcome, MoveReason, NewEdge, NewJob, NewJobScope,
    OfferTake, RetrySettings, RuleError, ServiceScope, Successors, SuspendedJob, TakeFilter, Taken,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1;
use mintswarm_proto::job::v1::{
    BlockReason, EscalationCause, Executor, InteractionKind, JobKind, JobState, JobStatus,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};
const TTL: Duration = Duration::from_secs(60);

/// A fixed point in time, so the tests never read the clock.
fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn at(seconds: u64) -> SystemTime {
    t0() + Duration::from_secs(seconds)
}

/// An `open` job of kind `implement`, due at `t0`, never leased.
fn job() -> Job {
    Job {
        id: JobId("1".into()),
        scope: JobScope::Item(WorkItemId("7".into())),
        kind: Kind::Job(JobKind::Implement),
        executor: Executor::Runner,
        status: JobStatus::Open,
        requirements: Value::Null,
        payload: Value::Null,
        priority: 0,
        not_before: t0(),
        open_since: t0(),
        created_at: t0(),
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

fn runner(name: &str) -> Holder {
    Holder::Runner(RunnerId(name.into()))
}

fn attempt(name: &str) -> AttemptId {
    AttemptId(name.into())
}

/// The job, leased at `t0` with the given attempts already counted.
fn leased(attempts: u32) -> (Job, Fence) {
    let mut job = job();
    job.attempts = attempts;
    let fence = job.grant(runner("r1"), attempt("a1"), t0(), TTL).unwrap();
    (job, fence)
}

#[test]
fn ready_when_open_unblocked_and_due() {
    let job = job();
    assert!(job.ready(false, false, RETRIES, t0()));
    assert!(job.ready(false, false, RETRIES, at(1)));
}

#[test]
fn not_ready_when_blocked() {
    assert!(!job().ready(true, false, RETRIES, at(1)));
}

#[test]
fn cancelled_is_never_ready() {
    let mut job = job();
    job.status = JobStatus::Cancelled;
    assert!(!job.ready(false, false, RETRIES, at(1_000_000)));
}

#[test]
fn leased_is_not_ready() {
    let (job, _) = leased(0);
    assert!(!job.ready(false, false, RETRIES, at(1)));
}

#[test]
fn paused_item_is_not_ready() {
    assert!(!job().ready(false, true, RETRIES, at(1)));
}

#[test]
fn future_not_before_is_not_ready() {
    let mut job = job();
    job.not_before = at(10);
    assert!(!job.ready(false, false, RETRIES, at(9)));
    assert!(job.ready(false, false, RETRIES, at(10)));
}

#[test]
fn failed_is_ready_only_after_its_backoff() {
    let (mut job, _) = leased(0);
    let decision = job.fail(RETRIES, at(5)).unwrap();
    assert_eq!(
        decision,
        RetryDecision::Retry {
            delay: Duration::from_secs(30)
        }
    );
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.attempts, 1);
    assert_eq!(job.lease, None);
    assert_eq!(job.not_before, at(35));
    assert!(!job.ready(false, false, RETRIES, at(34)));
    assert!(job.ready(false, false, RETRIES, at(35)));
}

#[test]
fn a_host_wait_longer_than_the_backoff_sets_not_before() {
    let (mut job, _) = leased(0);
    let decision = job
        .fail_after(
            RETRIES,
            AttemptFailure {
                retry_after: Some(Duration::from_secs(3600)),
                ..AttemptFailure::failed()
            },
            at(5),
        )
        .unwrap();
    assert_eq!(
        decision,
        RetryDecision::Retry {
            delay: Duration::from_secs(3600)
        }
    );
    assert_eq!(job.attempts, 1);
    assert_eq!(job.not_before, at(3605));
}

#[test]
fn a_bare_outcome_is_a_failure_with_no_wait() {
    let failure = AttemptFailure::from(AttemptOutcomeKind::Throttled);
    assert_eq!(failure.outcome, AttemptOutcomeKind::Throttled);
    assert_eq!(failure.retry_after, None);
    assert_eq!(AttemptFailure::failed().outcome, AttemptOutcomeKind::Failed);
}

#[test]
fn a_never_retry_failure_refuses_whatever_the_retries() {
    let retries = Retries {
        max_attempts: 10,
        backoff_seconds: 30,
    };
    let (mut job, _) = leased(0);
    let decision = job
        .fail_after(
            retries,
            AttemptFailure::refused(AttemptOutcomeKind::Failed),
            at(5),
        )
        .unwrap();
    assert_eq!(decision, RetryDecision::Refuse);
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.attempts, 1);
    assert_eq!(job.lease, None);
    assert_eq!(job.refused_at, Some(at(5)));
    assert_eq!(job.not_before, t0(), "a refusal leaves not_before alone");
    for later in [at(5), at(35), at(1_000_000)] {
        assert!(!job.ready(false, false, retries, later));
    }
    job.assigned_at = Some(t0());
    assert!(!job.stale(false, false, retries, at(1_000_000), Duration::from_secs(1)));
}

#[test]
fn a_refusal_on_the_last_attempt_refuses() {
    let (mut job, _) = leased(RETRIES.max_attempts - 1);
    let failure = AttemptFailure::refused(AttemptOutcomeKind::Throttled);
    assert_eq!(failure.class, RetryClass::Never);
    assert_eq!(
        failure.decide(RETRIES, RETRIES.max_attempts),
        RetryDecision::Refuse
    );
    assert_eq!(
        job.fail_after(RETRIES, failure, at(5)).unwrap(),
        RetryDecision::Refuse
    );
    assert_eq!(job.attempts, RETRIES.max_attempts);
    assert_eq!(job.refused_at, Some(at(5)));

    job.attempts = 0;
    assert!(
        !job.ready(false, false, RETRIES, at(1_000_000)),
        "resetting the attempts does not revive a refused job"
    );
}

#[test]
fn a_plain_failure_leaves_refused_at_unset() {
    assert_eq!(AttemptFailure::failed().class, RetryClass::Retryable);
    assert_eq!(RetryClass::default(), RetryClass::Retryable);
    assert_eq!(
        AttemptFailure::from(AttemptOutcomeKind::Failed).class,
        RetryClass::Retryable
    );

    let (mut job, _) = leased(0);
    assert!(matches!(
        job.fail(RETRIES, at(5)).unwrap(),
        RetryDecision::Retry { .. }
    ));
    assert_eq!(job.refused_at, None);

    let (mut job, _) = leased(RETRIES.max_attempts - 1);
    assert_eq!(job.fail(RETRIES, at(5)).unwrap(), RetryDecision::Escalate);
    assert_eq!(job.refused_at, None);
}

#[test]
fn retry_escalates_at_max_attempts() {
    assert_eq!(RETRIES.decide(3), RetryDecision::Escalate);
    assert_eq!(RETRIES.decide(4), RetryDecision::Escalate);
    assert!(matches!(RETRIES.decide(2), RetryDecision::Retry { .. }));

    let (mut job, _) = leased(2);
    assert_eq!(job.fail(RETRIES, at(5)).unwrap(), RetryDecision::Escalate);
    assert_eq!(job.attempts, 3);
    assert_eq!(job.status, JobStatus::Failed);
}

#[test]
fn exhausted_failed_job_is_not_ready() {
    let (mut job, _) = leased(RETRIES.max_attempts - 1);
    assert_eq!(job.fail(RETRIES, at(5)).unwrap(), RetryDecision::Escalate);
    assert_eq!(job.not_before, t0(), "escalation leaves not_before alone");

    let later = at(1_000_000);
    assert!(!job.ready(false, false, RETRIES, later));
    job.assigned_at = Some(t0());
    assert!(!job.stale(false, false, RETRIES, later, Duration::from_secs(1)));

    job.attempts = 0;
    assert!(job.ready(false, false, RETRIES, later));
}

#[test]
fn exhausted_open_job_after_expiry_is_not_ready() {
    let (mut job, _) = leased(RETRIES.max_attempts - 1);
    assert_eq!(job.expire(RETRIES, at(60)), Some(Expiry::Exhausted));
    assert_eq!(job.status, JobStatus::Open);
    assert_eq!(job.attempts, RETRIES.max_attempts);
    assert!(!job.ready(false, false, RETRIES, at(1_000)));
}

#[test]
fn retry_settings_fall_back_to_the_default() {
    let review = Retries {
        max_attempts: 5,
        backoff_seconds: 10,
    };
    let settings = RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::from([(JobKind::Review, review)]),
    };
    assert_eq!(settings.for_kind(Kind::Job(JobKind::Review)), review);
    assert_eq!(settings.for_kind(Kind::Job(JobKind::Implement)), RETRIES);
    assert_eq!(
        settings.for_kind(Kind::Interaction(InteractionKind::Answer)),
        RETRIES
    );
}

#[test]
fn earlier_fence_never_matches_after_a_later_grant() {
    // Grant, expire, grant again.
    let (mut job, first) = leased(0);
    assert!(job.expire(RETRIES, at(60)).is_some());
    let second = job.grant(runner("r2"), attempt("a1"), at(61), TTL).unwrap();
    assert_ne!(first, second);
    assert!(!job.fence_matches(&first));
    assert!(!job.renew(&first, at(62), TTL).unwrap());
    assert!(job.fence_matches(&second));
    assert!(job.renew(&second, at(62), TTL).unwrap());

    // Grant, fail, grant again.
    let (mut job, first) = leased(0);
    job.fail(RETRIES, at(5)).unwrap();
    let second = job
        .grant(runner("r1"), attempt("a1"), at(100), TTL)
        .unwrap();
    assert!(!job.fence_matches(&first));
    assert!(!job.renew(&first, at(101), TTL).unwrap());
    assert!(job.fence_matches(&second));
}

#[test]
fn epoch_only_grows() {
    let mut job = job();
    let mut epochs = vec![job.lease_epoch.0];
    let fence = job.grant(runner("r1"), attempt("a1"), t0(), TTL).unwrap();
    epochs.push(job.lease_epoch.0);
    assert!(job.renew(&fence, at(10), TTL).unwrap());
    epochs.push(job.lease_epoch.0);
    assert!(job.expire(RETRIES, at(70)).is_some());
    epochs.push(job.lease_epoch.0);
    job.grant(runner("r1"), attempt("a2"), at(71), TTL).unwrap();
    epochs.push(job.lease_epoch.0);
    job.fail(RETRIES, at(72)).unwrap();
    epochs.push(job.lease_epoch.0);
    job.grant(runner("r1"), attempt("a3"), at(200), TTL)
        .unwrap();
    epochs.push(job.lease_epoch.0);

    assert!(
        epochs.windows(2).all(|pair| pair[0] <= pair[1]),
        "{epochs:?}"
    );
    assert_eq!(epochs, [0, 1, 1, 1, 2, 2, 3]);
}

#[test]
fn renew_refuses_an_expired_lease() {
    let (mut job, fence) = leased(0);
    assert!(!job.renew(&fence, at(60), TTL).unwrap());
    assert!(job.renew(&fence, at(59), TTL).unwrap());
    assert_eq!(
        job.lease.as_ref().map(|lease| lease.expires_at),
        Some(at(119))
    );
}

#[test]
fn grant_refuses_leased_and_cancelled() {
    let (mut job, _) = leased(0);
    assert_eq!(
        job.grant(runner("r2"), attempt("a2"), at(1), TTL),
        Err(RuleError::NotTakeable(JobStatus::Leased))
    );

    let mut job = self::job();
    job.status = JobStatus::Cancelled;
    let before = job.clone();
    assert_eq!(
        job.grant(runner("r1"), attempt("a1"), t0(), TTL),
        Err(RuleError::NotTakeable(JobStatus::Cancelled))
    );
    assert_eq!(job, before, "a refused grant changes nothing");

    let mut job = self::job();
    assert_eq!(
        job.fail(RETRIES, t0()),
        Err(RuleError::NotLeased(JobStatus::Open))
    );
}

#[test]
fn grant_sets_the_lease_and_the_last_executor() {
    let (job, fence) = leased(0);
    assert_eq!(job.status, JobStatus::Leased);
    assert_eq!(fence.lease_epoch, LeaseEpoch(1));
    assert_eq!(fence.attempt, attempt("a1"));
    assert_eq!(job.last_executor, Some(runner("r1")));
    let lease = job.lease.as_ref().unwrap();
    assert_eq!(lease.holder, runner("r1"));
    assert_eq!(lease.expires_at, at(60));
}

#[test]
fn expire_keeps_the_last_executor_and_the_epoch() {
    let (mut job, _) = leased(0);
    assert_eq!(job.expire(RETRIES, at(59)), None, "not yet expired");
    assert_eq!(job.expire(RETRIES, at(60)), Some(Expiry::Reopened));
    assert_eq!(job.lease, None);
    assert_eq!(job.last_executor, Some(runner("r1")));
    assert_eq!(job.open_since, at(60));
    assert_eq!(job.attempts, 1);
    assert_eq!(job.lease_epoch, LeaseEpoch(1));
    assert_eq!(
        job.expire(RETRIES, at(120)),
        None,
        "an open job does not expire"
    );
}

#[test]
fn stale_runs_from_rejoining_the_open_list() {
    let threshold = Duration::from_secs(120);
    let mut job = job();
    job.assigned_at = Some(t0());
    // Suspended for a day, then resumed: the job rejoins the open list long after its
    // assignment.
    job.open_since = at(86_400);
    assert!(
        !job.stale(false, false, RETRIES, at(86_400), threshold),
        "just resumed"
    );
    assert!(!job.stale(false, false, RETRIES, at(86_520), threshold));
    assert!(job.stale(false, false, RETRIES, at(86_521), threshold));
}

#[test]
fn stale_runs_from_the_end_of_a_backoff() {
    // Shorter than the 30 s backoff the first failure sets.
    let threshold = Duration::from_secs(20);
    let (mut job, _) = leased(0);
    job.assigned_at = Some(t0());
    job.fail(RETRIES, at(5)).unwrap();
    assert_eq!(job.not_before, at(35));
    assert!(
        !job.stale(false, false, RETRIES, at(35), threshold),
        "just out of its backoff"
    );
    assert!(!job.stale(false, false, RETRIES, at(55), threshold));
    assert!(job.stale(false, false, RETRIES, at(56), threshold));
}

#[test]
fn suspended_needs_an_interaction_edge_and_a_last_executor() {
    let mut job = job();
    assert!(!job.suspended(&[BlockReason::Interaction]), "never ran");
    job.last_executor = Some(runner("r1"));
    assert!(job.suspended(&[BlockReason::Pipeline, BlockReason::Interaction]));
    assert!(!job.suspended(&[BlockReason::Pipeline]));
    assert!(!job.suspended(&[]));
    job.status = JobStatus::Failed;
    assert!(!job.suspended(&[BlockReason::Interaction]));
}

#[test]
fn stale_needs_an_old_assignment() {
    let threshold = Duration::from_secs(120);
    let mut job = job();
    assert!(
        !job.stale(false, false, RETRIES, at(1_000), threshold),
        "unassigned"
    );
    job.assigned_at = Some(t0());
    assert!(!job.stale(false, false, RETRIES, at(120), threshold));
    assert!(job.stale(false, false, RETRIES, at(121), threshold));
    assert!(
        !job.stale(true, false, RETRIES, at(121), threshold),
        "not ready"
    );
}

#[test]
fn holder_names_plane_instances_and_runners() {
    assert_eq!(Holder::Plane("i-1".into()).to_string(), "plane:i-1");
    assert_eq!(runner("r1").to_string(), "r1");
}

#[test]
fn logged_outcomes_take_the_attempt_names() {
    assert_eq!(
        LoggedOutcome::Attempt(AttemptOutcomeKind::Lost).as_str(),
        "ATTEMPT_OUTCOME_KIND_LOST"
    );
    assert_eq!(LoggedOutcome::Reassigned.to_string(), "reassigned");
}

#[test]
fn attempt_outcome_kinds_round_trip_their_names() {
    let kinds: Vec<AttemptOutcomeKind> = (0..)
        .map_while(|n| AttemptOutcomeKind::try_from(n).ok())
        .collect();
    assert!(kinds.contains(&AttemptOutcomeKind::Unspecified));
    assert!(kinds.contains(&AttemptOutcomeKind::Lost));
    for kind in kinds {
        assert_eq!(
            AttemptOutcomeKind::from_str_name(kind.as_str_name()),
            Some(kind),
            "{kind}"
        );
    }
}

#[test]
fn outcomes_follow_the_retry_rules() {
    for outcome in specified::<AttemptOutcomeKind>() {
        assert_eq!(
            outcome.counts_as_attempt(),
            outcome.event() == Some(v1::Event::AttemptFailed),
            "{outcome}"
        );
    }
    assert!(!AttemptOutcomeKind::Throttled.counts_as_attempt());
    assert!(AttemptOutcomeKind::Throttled.retries());
    assert!(!AttemptOutcomeKind::ModelUnavailable.retries());
    assert_eq!(AttemptOutcomeKind::Succeeded.event(), None);

    let unknown = AttemptOutcomeKind::Unspecified;
    assert_eq!(unknown.event(), AttemptOutcomeKind::Failed.event());
    assert!(unknown.counts_as_attempt());
    assert!(unknown.retries());
}

#[test]
fn logged_outcomes_round_trip_their_names() {
    let own = [
        LoggedOutcome::Suspended,
        LoggedOutcome::Reassigned,
        LoggedOutcome::Dropped,
        LoggedOutcome::Rejected,
        LoggedOutcome::Unread,
    ];
    let attempts = specified::<AttemptOutcomeKind>().map(LoggedOutcome::Attempt);
    for outcome in attempts.chain(own) {
        assert_eq!(
            LoggedOutcome::from_str_name(outcome.as_str()),
            Some(outcome),
            "{outcome}"
        );
    }
    assert_eq!(LoggedOutcome::from_str_name("lost"), None);
    assert_eq!(LoggedOutcome::from_str_name("expired"), None);
}

/// A store that declares exactly the storage primitives, the assigner pass, `suspend` and
/// `answer`. It compiles only while `JobQueue` has no other required method.
struct Primitives;

impl JobQueue for Primitives {
    type Error = std::io::Error;

    async fn insert(
        &self,
        _: Vec<impl Into<RecordedJob> + Send>,
        _: Vec<NewEdge>,
    ) -> Result<Vec<JobId>, Self::Error> {
        unimplemented!()
    }

    async fn coalesce(&self, _: impl Into<RecordedJob> + Send) -> Result<Coalesced, Self::Error> {
        unimplemented!()
    }

    async fn link(&self, _: Edge) -> Result<(), Self::Error> {
        unimplemented!()
    }

    async fn unlink(&self, _: JobId, _: JobId) -> Result<(), Self::Error> {
        unimplemented!()
    }

    async fn take(&self, _: TakeFilter, _: Holder, _: Duration) -> Result<Vec<Taken>, Self::Error> {
        unimplemented!()
    }

    async fn complete(
        &self,
        _: Fence,
        _: LoggedOutcome,
        _: Value,
        _: Successors,
        _: Option<ContinueFor>,
    ) -> Result<Fenced<Completed>, Self::Error> {
        unimplemented!()
    }

    async fn fail(
        &self,
        _: Fence,
        _: impl Into<AttemptFailure> + Send,
        _: Value,
        _: Retries,
    ) -> Result<Fenced<RetryDecision>, Self::Error> {
        unimplemented!()
    }

    async fn suspend(
        &self,
        _: Fence,
        _: Value,
        _: Option<CheckpointRef>,
    ) -> Result<Fenced<SuspendedJob>, Self::Error> {
        unimplemented!()
    }

    async fn answer(
        &self,
        _: InteractionId,
        _: Answer,
    ) -> Result<Answered<EndedInteraction>, Self::Error> {
        unimplemented!()
    }

    async fn renew(&self, _: Vec<Fence>, _: Duration) -> Result<Vec<Fence>, Self::Error> {
        unimplemented!()
    }

    async fn take_offered(
        &self,
        _: JobId,
        _: Holder,
        _: Duration,
        _: RetrySettings,
    ) -> Result<OfferTake, Self::Error> {
        unimplemented!()
    }

    async fn renew_held(
        &self,
        _: Holder,
        _: Vec<JobFence>,
        _: Duration,
    ) -> Result<HeldRenewal, Self::Error> {
        unimplemented!()
    }

    async fn expire(&self, _: RetrySettings) -> Result<Vec<Expired>, Self::Error> {
        unimplemented!()
    }

    async fn delete(
        &self,
        _: Vec<JobId>,
        _: EndingRule,
    ) -> Result<Vec<EndedInteraction>, Self::Error> {
        unimplemented!()
    }

    async fn log_attempt(&self, _: AttemptRecord) -> Result<(), Self::Error> {
        unimplemented!()
    }

    async fn assign(&self, _: AssignSettings) -> Result<Assigned, Self::Error> {
        unimplemented!()
    }
}

fn is_a_job_queue<Q: JobQueue>(_: &Q) -> bool {
    true
}

#[test]
fn a_store_of_the_primitives_implements_job_queue() {
    assert!(is_a_job_queue(&Primitives));

    let filter = TakeFilter {
        executor: Executor::Runner,
        runner: Some(RunnerId("r1".into())),
        kinds: None,
        limit: 4,
        retries: RetrySettings {
            default: RETRIES,
            by_kind: BTreeMap::new(),
        },
    };
    assert_eq!(filter.retries.for_kind(Kind::Job(JobKind::Gates)), RETRIES);
}

/// Every job and interaction kind, in number order.
fn every_kind() -> impl Iterator<Item = Kind> {
    specified::<JobKind>()
        .map(Kind::Job)
        .chain(specified::<InteractionKind>().map(Kind::Interaction))
}

#[test]
fn the_default_settings_apply_to_every_kind() {
    let settings = RetrySettings::default();
    assert!(settings.by_kind.is_empty());
    for kind in every_kind() {
        assert_eq!(settings.for_kind(kind), Retries::default(), "{kind}");
    }
}

#[test]
fn configured_retries_apply_to_every_kind() {
    let configured = Retries {
        max_attempts: 5,
        backoff_seconds: 7,
    };
    let settings = RetrySettings {
        default: configured,
        ..RetrySettings::default()
    };
    assert!(settings.by_kind.is_empty());
    for kind in every_kind() {
        assert_eq!(settings.for_kind(kind), configured, "{kind}");
    }
}

#[test]
fn an_assigner_pass_result_starts_empty_and_move_reasons_take_their_names() {
    assert!(Assigned::default().is_empty());
    assert_eq!(MoveReason::Timeout.to_string(), "timeout");
    assert_eq!(MoveReason::Unseen.as_str(), "unseen");
    assert_eq!(MoveReason::Misfit.as_str(), "misfit");
    assert_eq!(MoveReason::Home.as_str(), "home");
}

#[test]
fn coalesced_names_the_key_holder() {
    let id = JobId("9".into());
    for coalesced in [
        Coalesced::Inserted(id.clone()),
        Coalesced::Merged(id.clone()),
        Coalesced::Rerun(id.clone()),
        Coalesced::Unchanged(id.clone()),
    ] {
        assert_eq!(coalesced.job(), &id);
    }
}

#[test]
fn successors_default_to_none() {
    let none = Successors::default();
    assert!(none.jobs.is_empty());
    assert!(none.edges.is_empty());
    assert_eq!(none.repeat_after, None);
    assert_eq!(none.carry, None);

    // A service job's successor, released at once and blocking an existing job.
    let reconcile = NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId("p".into()),
            issue: Some(IssueNumber(7)),
        }),
        kind: Kind::Job(JobKind::Reconcile),
        executor: Executor::Plane,
        requirements: Value::Null,
        payload: Value::Null,
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let successors = Successors {
        jobs: vec![reconcile.into()],
        edges: vec![NewEdge {
            blocked: EdgeEnd::Job(JobId("1".into())),
            blocker: EdgeEnd::New(0),
            reason: BlockReason::Pipeline,
        }],
        repeat_after: None,
        carry: None,
    };
    assert_ne!(successors, Successors::default());
}

#[test]
fn a_live_edge_end_is_its_own_variant() {
    let id = JobId("1".into());
    assert_ne!(EdgeEnd::Live(id.clone()), EdgeEnd::Job(id));
}

fn carry(taken: Value, base: Value) -> Carry {
    Carry { taken, base }
}

#[test]
fn carry_keeps_the_keys_set_during_the_attempt() {
    let rule = carry(json!({"sweep": {"id": "a"}}), json!({}));
    assert_eq!(
        rule.payload(&json!({"sweep": {"id": "a"}, "triggered": {"id": "b"}})),
        json!({"triggered": {"id": "b"}})
    );
}

#[test]
fn carry_keeps_a_key_whose_value_changed() {
    let rule = carry(json!({"triggered": {"id": "a"}}), json!({}));
    assert_eq!(
        rule.payload(&json!({"triggered": {"id": "b"}})),
        json!({"triggered": {"id": "b"}})
    );
}

#[test]
fn carry_drops_the_unchanged_keys_and_gives_the_base() {
    let base = json!({"triggered": {"repeat": true, "due": 60}});
    let rule = carry(
        json!({"triggered": {"id": "a"}, "pull": {"id": "c"}}),
        base.clone(),
    );
    assert_eq!(
        rule.payload(&json!({"triggered": {"id": "a"}, "pull": {"id": "c"}})),
        base
    );
}

#[test]
fn carry_sets_new_values_over_the_base() {
    let rule = carry(
        json!({"label": {"id": "a"}}),
        json!({"triggered": {"repeat": true}, "commit": "x"}),
    );
    assert_eq!(
        rule.payload(&json!({"label": {"id": "a"}, "triggered": {"id": "b"}})),
        json!({"triggered": {"id": "b"}, "commit": "x"})
    );
}

#[test]
fn carry_reads_a_non_object_as_no_keys() {
    let rule = carry(Value::Null, json!({"a": 1}));
    assert_eq!(rule.payload(&Value::Null), json!({"a": 1}));
    assert_eq!(
        carry(Value::Null, Value::Null).payload(&json!({"b": 2})),
        json!({"b": 2})
    );
}

#[test]
fn only_the_service_jobs_pull_escalations_review_requests_and_notices_may_lack_a_work_item() {
    let lacking: Vec<_> = every_kind()
        .filter(|kind| kind.may_lack_work_item())
        .collect();
    assert_eq!(
        lacking,
        [
            Kind::Job(JobKind::Evaluate),
            Kind::Job(JobKind::Effect),
            Kind::Job(JobKind::Sweep),
            Kind::Job(JobKind::SweepCommit),
            Kind::Job(JobKind::Reconcile),
            Kind::Job(JobKind::Replan),
            Kind::Job(JobKind::PruneAttempts),
            Kind::Job(JobKind::GithubStatusPoll),
            Kind::Job(JobKind::PruneJobLog),
            Kind::Job(JobKind::PruneRunners),
            Kind::Job(JobKind::ReconcilePull),
            Kind::Job(JobKind::PriorityRead),
            Kind::Job(JobKind::InteractionDeadline),
            Kind::Interaction(InteractionKind::Escalation),
            Kind::Interaction(InteractionKind::ReviewRequest),
            Kind::Interaction(InteractionKind::Notice),
        ]
    );
}

#[test]
fn every_interaction_but_capacity_has_a_record() {
    for kind in every_kind() {
        let expected = matches!(kind, Kind::Interaction(_))
            && kind != Kind::Interaction(InteractionKind::Capacity);
        assert_eq!(kind.has_record(), expected, "{kind}");
    }
    assert!(!Kind::Interaction(InteractionKind::Unspecified).has_record());
}

#[test]
fn a_job_alone_carries_no_record() {
    let job = NewJob {
        scope: NewJobScope::Plane,
        kind: Kind::Job(JobKind::PruneAttempts),
        executor: Executor::Plane,
        requirements: Value::Null,
        payload: Value::Null,
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let recorded = RecordedJob::from(job.clone());
    assert_eq!(recorded, RecordedJob { job, record: None });
}

#[test]
fn only_the_prunes_and_the_status_poll_are_plane_wide() {
    let plane_wide: Vec<_> = every_kind().filter(|kind| kind.plane_wide()).collect();
    assert_eq!(
        plane_wide,
        [
            Kind::Job(JobKind::PruneAttempts),
            Kind::Job(JobKind::GithubStatusPoll),
            Kind::Job(JobKind::PruneJobLog),
            Kind::Job(JobKind::PruneRunners),
        ]
    );
    assert!(plane_wide.iter().all(|kind| kind.may_lack_work_item()));
}

#[test]
fn resume_state_is_a_candidate() {
    for cause in specified::<EscalationCause>() {
        let raised_by: &[JobKind] = match cause {
            EscalationCause::Unspecified => unreachable!("specified walks no Unspecified"),
            EscalationCause::ReviewCap => &[JobKind::Review],
            EscalationCause::AttemptsExhausted | EscalationCause::ModelUnavailable => {
                JobKind::STAGES
            }
            EscalationCause::GateCap => &[JobKind::Gates],
            EscalationCause::OutOfFootprint => &[JobKind::Commit],
            EscalationCause::InputUnusable => JobKind::STEPS,
            EscalationCause::MergeRefused | EscalationCause::MergedHeadMismatch => {
                &[JobKind::AwaitMerged]
            }
            EscalationCause::ParentTypeRefused => &[JobKind::FileChildren],
        };
        for &from in raised_by {
            for step in [Step::Implement, Step::Address] {
                let resume = cause.resume_state(Kind::Job(from), step);
                assert!(
                    cause.resume_candidates().contains(&resume),
                    "{cause} {from}"
                );
            }
        }
    }
    let unspecified = EscalationCause::Unspecified;
    assert!(unspecified.resume_candidates().is_empty());
    let from = Kind::Job(JobKind::Review);
    assert_eq!(unspecified.resume_state(from, Step::Address), from);
}

#[test]
fn kind_classes_mirror_the_state_classes() {
    let kind_of = |state: JobState| match state {
        JobState::Analysing => JobKind::Analyse,
        JobState::Designing => JobKind::Design,
        JobState::Decomposing => JobKind::Decompose,
        JobState::Planning => JobKind::Plan,
        JobState::Assessing => JobKind::Assess,
        JobState::Implementing => JobKind::Implement,
        JobState::SummarisingGates => JobKind::SummariseGates,
        JobState::Reviewing => JobKind::Review,
        JobState::Addressing => JobKind::Address,
        JobState::LandingJudging => JobKind::LandingJudge,
        JobState::Preparing => JobKind::Prepare,
        JobState::Reclassifying => JobKind::Reclassify,
        JobState::FilingChildren => JobKind::FileChildren,
        JobState::PlanFloor => JobKind::PlanFloor,
        JobState::Deciding => JobKind::DecidePlan,
        JobState::Committing => JobKind::Commit,
        JobState::Gating => JobKind::Gates,
        JobState::Pushing => JobKind::Push,
        JobState::LandingFloor => JobKind::LandingFloor,
        JobState::LandingDeciding => JobKind::DecideLanding,
        JobState::Releasing => JobKind::Release,
        other => panic!("{other} is neither a stage nor a step"),
    };
    let stages: Vec<_> = JobState::STAGES.iter().map(|s| kind_of(*s)).collect();
    assert_eq!(stages, JobKind::STAGES);
    let steps: Vec<_> = JobState::STEPS.iter().map(|s| kind_of(*s)).collect();
    assert_eq!(steps, JobKind::STEPS);
    for kind in specified::<JobKind>() {
        assert!(!(kind.is_stage() && kind.is_step()), "{kind}");
    }
    assert!(!JobKind::Unspecified.is_stage());
    assert!(!JobKind::Unspecified.is_step());
}

#[test]
fn state_classes_are_disjoint() {
    for state in specified::<JobState>() {
        let classes = [
            state.is_terminal(),
            state.is_human_wait(),
            state.is_stage(),
            state.is_step(),
        ];
        assert!(classes.iter().filter(|c| **c).count() <= 1, "{state}");
    }
    let unspecified = JobState::Unspecified;
    assert!(!unspecified.is_terminal());
    assert!(!unspecified.is_human_wait());
    assert!(!unspecified.is_stage());
    assert!(!unspecified.is_step());
}
