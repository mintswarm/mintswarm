//! Parity between `PgJobQueue`'s SQL and the queue model's pure rules: each fixture runs through the
//! store and through `Job::ready`, `Job::grant`, `Job::expire`, `AttemptFailure::decide` and
//! `Carry::payload`, and the assigner's probe and candidates through `Job::ready`, `Job::stale`,
//! `seen_within` and `misfit`, and the results must agree. Rows are read with a reader local to
//! this file, so the store gains no read method.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::{PgJobQueue, StoredPresence};
use mintswarm_core::runs::RunId;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{
    AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId, WorkItemId,
};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::queue::{Retries, RetryDecision};
use mintswarm_proto::job::assignment::{
    Candidate, Requirements, RunnerPresence, decide, misfit, seen_within,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AssignSettings, AttemptFailure, Carry, EdgeEnd, Expiry, Fenced, Holder, Job, JobQueue,
    JobScope, Lease, LoggedOutcome, NewEdge, NewJob, NewJobScope, NewWorkItem, RetrySettings,
    ServiceScope, Successors, TakeFilter,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use mintswarm_proto::runner::v1::{Heartbeat, Hello, RunnerMode, RunnerState};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const SHORT_LEASE: Duration = Duration::from_millis(50);
const LAPSE: Duration = Duration::from_millis(200);
const DEFAULT: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};
const REVIEW: Retries = Retries {
    max_attempts: 5,
    backoff_seconds: 10,
};

/// The ending a test's deletions give.
fn withdrawn() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Run,
    }
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database is migrated");
    tokio::spawn(connection);
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let queue = PgJobQueue::new(pool_on(&db));
    (db, queue, admin)
}

fn job_of(issue: u64, kind: JobKind) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Plane,
        requirements: json!({"needs": issue}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

fn settings() -> RetrySettings {
    RetrySettings {
        default: DEFAULT,
        by_kind: BTreeMap::from([(JobKind::Review, REVIEW)]),
    }
}

fn filter(limit: u32) -> TakeFilter {
    TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: None,
        limit,
        retries: settings(),
    }
}

fn holder() -> Holder {
    Holder::Plane("i-1".into())
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

fn holder_of(text: String) -> Holder {
    match text.strip_prefix("plane:") {
        Some(instance) => Holder::Plane(instance.to_owned()),
        None => Holder::Runner(RunnerId(text)),
    }
}

/// A job row as this file reads it, with its lease grant time and whether it is blocked and
/// paused.
struct Read {
    job: Job,
    granted_at: Option<SystemTime>,
    blocked: bool,
    paused: bool,
}

/// Reads job `id`.
async fn read(admin: &Client, id: &JobId) -> Read {
    let row = admin
        .query_one(
            "SELECT j.work_item_id, j.project_id, j.issue, j.kind, j.executor, j.status, \
             j.requirements::text, j.payload::text, j.priority, j.not_before, j.open_since, \
             j.created_at, j.attempts, j.gate_rounds, j.coalesce_key, j.rerun, \
             j.assigned_runner, j.assigned_at, j.last_executor, j.lease_holder, j.lease_attempt, \
             j.lease_expires_at, j.lease_epoch, j.lease_granted_at, \
             EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id), \
             coalesce(w.paused, false), j.refused_at \
             FROM mintswarm.jobs j LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
             WHERE j.id = $1",
            &[&key(id)],
        )
        .await
        .expect("the test database answers");
    let scope = match (
        row.get::<_, Option<i64>>(0),
        row.get::<_, Option<String>>(1),
    ) {
        (Some(item), None) => JobScope::Item(WorkItemId(item.to_string())),
        (None, Some(project)) => JobScope::Service(ServiceScope {
            project: ProjectId(project),
            issue: row
                .get::<_, Option<i64>>(2)
                .map(|issue| IssueNumber(issue as u64)),
        }),
        other => panic!("job {id:?} has scope {other:?}"),
    };
    let status = row.get::<_, String>(5);
    let executor = row.get::<_, String>(4);
    let lease = match (
        row.get::<_, Option<String>>(19),
        row.get::<_, Option<String>>(20),
        row.get::<_, Option<SystemTime>>(21),
    ) {
        (Some(holder), Some(attempt), Some(expires_at)) => Some(Lease {
            holder: holder_of(holder),
            attempt: AttemptId(attempt),
            expires_at,
        }),
        (None, None, None) => None,
        other => panic!("job {id:?} has a partial lease {other:?}"),
    };
    let job = Job {
        id: id.clone(),
        scope,
        kind: Kind::from_str_name(&row.get::<_, String>(3)).expect("the stored kind is known"),
        executor: specified::<Executor>()
            .find(|value| value.as_str_name() == executor)
            .expect("the stored name is known"),
        status: specified::<JobStatus>()
            .find(|value| value.as_str_name() == status)
            .expect("the stored name is known"),
        requirements: serde_json::from_str(&row.get::<_, String>(6))
            .expect("the stored value is JSON"),
        payload: serde_json::from_str(&row.get::<_, String>(7)).expect("the stored value is JSON"),
        priority: row.get(8),
        not_before: row.get(9),
        open_since: row.get(10),
        created_at: row.get(11),
        attempts: row.get::<_, i32>(12) as u32,
        gate_rounds: row.get::<_, i32>(13) as u32,
        coalesce_key: row.get(14),
        rerun: row.get(15),
        assigned_runner: row.get::<_, Option<String>>(16).map(RunnerId),
        assigned_at: row.get(17),
        last_executor: row.get::<_, Option<String>>(18).map(holder_of),
        lease,
        lease_epoch: LeaseEpoch(row.get::<_, i64>(22) as u64),
        refused_at: row.get(26),
    };
    Read {
        job,
        granted_at: row.get(23),
        blocked: row.get(24),
        paused: row.get(25),
    }
}

#[tokio::test]
async fn ready_selection_matches_job_ready() {
    let (_db, queue, admin) = setup().await;
    let mut fixtures = Vec::new();
    // 0: open and due. 1: open, due later. 2: failed and due. 3: failed below the review
    // override but at the default. 4: open at the default maximum. 5: blocked. 6: on a paused
    // item. 7: cancelled. 8: leased. 9: a sweep with no work item. 10: the blocker of 5.
    // 11: failed, due and below the maximum, but refused.
    for (issue, kind) in [
        (1, JobKind::Implement),
        (2, JobKind::Implement),
        (3, JobKind::Implement),
        (4, JobKind::Review),
        (5, JobKind::Implement),
        (6, JobKind::Implement),
        (7, JobKind::Implement),
        (8, JobKind::Implement),
        (9, JobKind::Implement),
        (10, JobKind::Sweep),
        (11, JobKind::Implement),
        (12, JobKind::Implement),
    ] {
        fixtures.push(job_of(issue, kind));
    }
    fixtures[9].scope = NewJobScope::Service(ServiceScope {
        project: ProjectId(PROJECT.into()),
        issue: None,
    });
    let ids = queue
        .insert(
            fixtures,
            vec![NewEdge {
                blocked: EdgeEnd::New(5),
                blocker: EdgeEnd::New(10),
                reason: BlockReason::Pipeline,
            }],
        )
        .await
        .unwrap();
    // Lease 8 and 10 first, so they are not part of the selection below.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET priority = 10 WHERE id = ANY($1)",
            &[&vec![key(&ids[8]), key(&ids[10])]],
        )
        .await
        .unwrap();
    let leased = queue.take(filter(2), holder(), LEASE).await.unwrap();
    let leased: BTreeSet<_> = leased.into_iter().map(|taken| taken.job.id).collect();
    assert_eq!(leased, BTreeSet::from([ids[8].clone(), ids[10].clone()]));

    let now = queue.plane_time().await.unwrap();
    let later = now + Duration::from_secs(3600);
    let set = |sql: &'static str, id: usize| {
        let admin = &admin;
        let id = key(&ids[id]);
        async move { admin.execute(sql, &[&id]).await.unwrap() }
    };
    for (id, not_before) in [
        (0, now),
        (1, later),
        (2, now),
        (3, now),
        (4, now),
        (11, now),
    ] {
        admin
            .execute(
                "UPDATE mintswarm.jobs SET not_before = $2 WHERE id = $1",
                &[&key(&ids[id]), &not_before],
            )
            .await
            .unwrap();
    }
    set(
        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1 WHERE id = $1",
        2,
    )
    .await;
    set(
        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 3 WHERE id = $1",
        3,
    )
    .await;
    set("UPDATE mintswarm.jobs SET attempts = 3 WHERE id = $1", 4).await;
    set(
        "UPDATE mintswarm.work_items SET paused = true \
         WHERE id = (SELECT work_item_id FROM mintswarm.jobs WHERE id = $1)",
        6,
    )
    .await;
    set(
        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
        7,
    )
    .await;
    set(
        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1, refused_at = now() \
         WHERE id = $1",
        11,
    )
    .await;

    let retries = settings();
    let mut expected = BTreeSet::new();
    for id in &ids {
        let row = read(&admin, id).await;
        if row
            .job
            .ready(row.blocked, row.paused, retries.for_kind(row.job.kind), now)
        {
            expected.insert(id.clone());
        }
    }
    let taken: BTreeSet<_> = queue
        .take(filter(100), holder(), LEASE)
        .await
        .unwrap()
        .into_iter()
        .map(|taken| taken.job.id)
        .collect();
    assert_eq!(taken, expected);
    assert_eq!(
        expected,
        BTreeSet::from([
            ids[0].clone(),
            ids[2].clone(),
            ids[3].clone(),
            ids[9].clone()
        ]),
        "the fixtures cover both answers of each condition"
    );
}

#[tokio::test]
async fn grant_matches_job_grant() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .insert(vec![job_of(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let before = read(&admin, &id).await.job;
    let taken = queue
        .take(filter(1), holder(), LEASE)
        .await
        .unwrap()
        .remove(0);
    let after = read(&admin, &id).await;
    let mut expected = before;
    let fence = expected
        .grant(
            holder(),
            taken.fence.attempt.clone(),
            after.granted_at.unwrap(),
            LEASE,
        )
        .unwrap();
    assert_eq!(after.job, expected);
    assert_eq!(taken.job, expected);
    assert_eq!(taken.fence, fence);
}

/// Takes the job with a short lease after setting its attempts, lets the lease lapse, expires
/// it, and compares with `Job::expire`.
async fn expiry_matches(attempts: i32, expiry: Expiry) {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .insert(vec![job_of(1, JobKind::Implement)], vec![])
        .await
        .expect("the queue answers")
        .remove(0);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET attempts = $2 WHERE id = $1",
            &[&key(&id), &attempts],
        )
        .await
        .expect("the test database answers");
    queue
        .take(filter(1), holder(), SHORT_LEASE)
        .await
        .expect("the queue answers");
    let leased = read(&admin, &id).await.job;
    tokio::time::sleep(LAPSE).await;
    let expired = queue.expire(settings()).await.expect("the queue answers");
    let after = read(&admin, &id).await.job;
    let mut expected = leased;
    let rule = expected.expire(settings().for_kind(expected.kind), after.open_since);
    assert_eq!(rule, Some(expiry));
    assert_eq!(after, expected);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].job, id);
    assert_eq!(expired[0].expiry, expiry);
    let outcomes: Vec<String> = admin
        .query(
            "SELECT outcome FROM mintswarm.job_attempts WHERE job_id = $1",
            &[&key(&id)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(outcomes, [AttemptOutcomeKind::Lost.as_str_name()]);
}

#[tokio::test]
async fn expiry_with_retries_left_matches_job_expire() {
    expiry_matches(0, Expiry::Reopened).await;
}

#[tokio::test]
async fn expiry_at_the_last_attempt_matches_job_expire() {
    expiry_matches(DEFAULT.max_attempts as i32 - 1, Expiry::Exhausted).await;
}

#[tokio::test]
async fn fail_matches_retries_decide() {
    let (_db, queue, admin) = setup().await;
    let refused = AttemptFailure::refused(AttemptOutcomeKind::Failed);
    for (issue, attempts, failure) in [
        (1u64, 0i32, AttemptFailure::failed()),
        (2, 1, AttemptFailure::failed()),
        (3, 2, AttemptFailure::failed()),
        (4, 0, refused),
        (5, 2, refused),
    ] {
        let id = queue
            .insert(vec![job_of(issue, JobKind::Implement)], vec![])
            .await
            .unwrap()
            .remove(0);
        admin
            .execute(
                "UPDATE mintswarm.jobs SET attempts = $2 WHERE id = $1",
                &[&key(&id), &attempts],
            )
            .await
            .unwrap();
        let taken = queue
            .take(filter(1), holder(), LEASE)
            .await
            .unwrap()
            .remove(0);
        let before = read(&admin, &id).await.job;
        let decision = queue
            .fail(taken.fence, failure, serde_json::Value::Null, DEFAULT)
            .await
            .unwrap();
        let expected = failure.decide(DEFAULT, attempts as u32 + 1);
        assert_eq!(decision, Fenced::Accepted(expected));
        let after = read(&admin, &id).await.job;
        let ended: SystemTime = admin
            .query_one(
                "SELECT ended_at FROM mintswarm.job_attempts WHERE job_id = $1",
                &[&key(&id)],
            )
            .await
            .unwrap()
            .get(0);
        let mut rule = before.clone();
        assert_eq!(rule.fail_after(DEFAULT, failure, ended).unwrap(), expected);
        assert_eq!(after, rule);
        assert_eq!(after.refused_at.is_some(), failure == refused);
        match expected {
            RetryDecision::Retry { delay } => {
                assert_eq!(after.not_before.duration_since(ended).unwrap(), delay);
            }
            RetryDecision::Escalate | RetryDecision::Refuse => {
                assert_eq!(after.not_before, before.not_before)
            }
        }
    }
}

/// A runner job of issue `issue`, unassigned and due at once.
fn runner_job(issue: u64) -> NewJob {
    NewJob {
        executor: Executor::Runner,
        requirements: json!({}),
        ..job_of(issue, JobKind::Implement)
    }
}

fn hello() -> Hello {
    Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        workers_total: 2,
        mode: RunnerMode::Worker.into(),
        ..Hello::default()
    }
}

fn heartbeat(state: RunnerState) -> Heartbeat {
    Heartbeat {
        state: state.into(),
        workers_free: 2,
        workers_total: 2,
        ..Heartbeat::default()
    }
}

/// A stored presence row as the domain's live runner, with no budget limit used up.
fn as_presence(stored: StoredPresence) -> RunnerPresence {
    RunnerPresence {
        runner: stored.runner,
        project: stored.project,
        mode: stored.mode,
        state: stored.state,
        workers_free: stored.workers_free,
        workers_total: stored.workers_total,
        load: stored.load,
        suspended_kept: stored.suspended_kept,
        harnesses: stored.harnesses,
        probes: stored.probes,
        step_kinds: stored.step_kinds,
        throttled: stored.throttled,
        budget_exhausted: false,
    }
}

/// The assigner's probe and candidate selection agree with `Job::ready` (with a job's own
/// `capacity` edge left out), `Job::stale`, `seen_within` and the SQL-visible `misfit`s, row by
/// row.
#[tokio::test]
async fn assign_candidates_match_the_domain_rules() {
    let (_db, queue, admin) = setup().await;
    let timeout = Duration::from_secs(120);
    let liveness = Duration::from_secs(60);
    let assign = AssignSettings {
        assignment_timeout: timeout,
        liveness,
        retries: settings(),
    };
    let project = ProjectId(PROJECT.into());
    for runner in ["live", "draining", "dead"] {
        register_runner(queue.pool(), &project, &RunnerId(runner.into()))
            .await
            .expect("the runner registers");
        queue
            .hello_presence(&RunnerId(runner.into()), &hello(), "i-1", liveness)
            .await
            .unwrap()
            .expect("the runner is registered");
    }
    queue
        .heartbeat_presence(
            &RunnerId("draining".into()),
            &heartbeat(RunnerState::Draining),
            "i-1",
            liveness,
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.runners SET last_seen = now() - interval '1 hour' \
             WHERE runner_id = 'dead'",
            &[],
        )
        .await
        .unwrap();
    // 0 unassigned. 1 fresh on live. 2-7 on live, fresh then stale by each of assigned_at,
    // open_since and not_before being the latest. 8 on a dead runner. 9 on a live draining
    // runner. 10 only its own capacity edge. 11 another edge. 12 on a paused item.
    // 13 exhausted. 14 the capacity job of 10. 15 the plane blocker of 11.
    let mut jobs: Vec<NewJob> = (1..=14).map(runner_job).collect();
    jobs.push(NewJob {
        kind: Kind::Interaction(InteractionKind::Capacity),
        executor: Executor::Interactive,
        ..job_of(11, JobKind::Implement)
    });
    jobs.push(job_of(12, JobKind::Gates));
    let ids = queue
        .insert(
            jobs,
            vec![
                NewEdge {
                    blocked: EdgeEnd::New(10),
                    blocker: EdgeEnd::New(14),
                    reason: BlockReason::Capacity,
                },
                NewEdge {
                    blocked: EdgeEnd::New(11),
                    blocker: EdgeEnd::New(15),
                    reason: BlockReason::Pipeline,
                },
            ],
        )
        .await
        .unwrap();
    // Everything in the past, so only the cases below set the latest.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET open_since = now() - interval '1000 seconds', \
             not_before = now() - interval '1000 seconds'",
            &[],
        )
        .await
        .unwrap();
    let assign_to = |id: usize, runner: &'static str, ago: i64| {
        let admin = &admin;
        let key = key(&ids[id]);
        async move {
            admin
                .execute(
                    "UPDATE mintswarm.jobs SET assigned_runner = $2, \
                     assigned_at = now() - make_interval(secs => $3::double precision) \
                     WHERE id = $1",
                    &[&key, &runner, &(ago as f64)],
                )
                .await
                .unwrap();
        }
    };
    assign_to(1, "live", 10).await;
    for (id, ago) in [(2, 60), (3, 300)] {
        assign_to(id, "live", ago).await;
    }
    for (id, column, ago) in [
        (4, "open_since", 60),
        (5, "open_since", 300),
        (6, "not_before", 60),
        (7, "not_before", 300),
    ] {
        assign_to(id, "live", 900).await;
        admin
            .execute(
                &format!(
                    "UPDATE mintswarm.jobs \
                     SET {column} = now() - make_interval(secs => $2::double precision) \
                     WHERE id = $1"
                ),
                &[&key(&ids[id]), &(ago as f64)],
            )
            .await
            .unwrap();
    }
    assign_to(8, "dead", 10).await;
    assign_to(9, "draining", 10).await;
    assign_to(10, "live", 10).await;
    assign_to(11, "dead", 10).await;
    assign_to(12, "dead", 10).await;
    assign_to(13, "dead", 10).await;
    admin
        .execute(
            "UPDATE mintswarm.work_items SET paused = true \
             WHERE id = (SELECT work_item_id FROM mintswarm.jobs WHERE id = $1)",
            &[&key(&ids[12])],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET attempts = 3 WHERE id = $1",
            &[&key(&ids[13])],
        )
        .await
        .unwrap();

    let now = queue.plane_time().await.unwrap();
    let mut runners = BTreeMap::new();
    for runner in ["live", "draining", "dead"] {
        let stored = queue
            .runner_presence(&RunnerId(runner.into()))
            .await
            .unwrap()
            .unwrap();
        runners.insert(runner.to_owned(), stored);
    }
    let retries = settings();
    let mut expected = BTreeMap::new();
    for id in &ids {
        let row = read(&admin, id).await;
        if row.job.executor != Executor::Runner {
            continue;
        }
        let reasons: Vec<String> = admin
            .query(
                "SELECT reason FROM mintswarm.job_blocks WHERE blocked_id = $1",
                &[&key(id)],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        let blocked = reasons
            .iter()
            .any(|reason| reason != BlockReason::Capacity.as_str_name());
        let has_capacity = reasons
            .iter()
            .any(|reason| reason == BlockReason::Capacity.as_str_name());
        let kind_retries: Retries = retries.for_kind(row.job.kind);
        if !row.job.ready(blocked, row.paused, kind_retries, now) {
            continue;
        }
        let stale = row
            .job
            .stale(blocked, row.paused, kind_retries, now, timeout);
        let counts = match &row.job.assigned_runner {
            None => true,
            Some(runner) => {
                let stored = runners[&runner.0].clone();
                let live = seen_within(stored.last_seen, now, liveness);
                has_capacity
                    || !live
                    || misfit(
                        Some(&Requirements::default()),
                        Some(&project),
                        &as_presence(stored),
                    )
                    .is_some()
                    || stale
            }
        };
        if counts {
            expected.insert(id.clone(), stale);
        }
    }
    let selected: BTreeMap<JobId, bool> = queue
        .assign_candidates(&assign)
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(selected, expected);
    let index = |i: usize| ids[i].clone();
    assert_eq!(
        expected,
        BTreeMap::from([
            (index(0), false),
            (index(3), true),
            (index(5), true),
            (index(7), true),
            (index(8), false),
            (index(9), false),
            (index(10), false),
        ]),
        "the fixtures cover both answers of each condition"
    );
    // The probe agrees: true while any candidate is left, false once none is.
    let mut left: Vec<JobId> = expected.into_keys().collect();
    while let Some(next) = left.pop() {
        assert!(queue.assign_probe(&assign).await.unwrap());
        queue.delete(vec![next], withdrawn()).await.unwrap();
    }
    assert!(!queue.assign_probe(&assign).await.unwrap());
}

/// Inserts a run of the project for issue `issue`, active or ended, with the home `home`, and
/// gives its id.
async fn engine_run(admin: &Client, issue: u64, home: Option<&str>, active: bool) -> RunId {
    let status = if active { "active" } else { "ended" };
    let outcome = (!active).then_some("done");
    let row = admin
        .query_one(
            "INSERT INTO mintswarm.pipeline_runs \
             (run_id, project_id, issue, pipeline, definitions_digest, program_sha256, \
             trigger_kind, trigger_subject, home_runner, status, outcome, admitted_at, ended_at, \
             ended_by) \
             VALUES (gen_random_uuid(), $1, $2, 'implement', repeat('1', 64), repeat('2', 64), \
             'issue', '{}', $3, $4, $5, now(), CASE WHEN $4 = 'ended' THEN now() END, \
             CASE WHEN $4 = 'ended' THEN 'exit' END) \
             RETURNING run_id",
            &[&PROJECT, &(issue as i64), &home, &status, &outcome],
        )
        .await
        .expect("the run is stored");
    RunId(row.get(0))
}

/// A bound-job fixture: its issue, the run it is bound to, and its assignment, a runner and how
/// many seconds ago.
type Fixture = (u64, Option<RunId>, Option<(&'static str, i64)>);

/// The assigner's probe and candidate selection agree with the domain rules on bound jobs: a
/// job bound to an active run with a home counts when it holds a `capacity` blocker, or when it
/// is not on the home and the home fits as far as SQL sees; any other job, one of an ended run
/// or of a run with no home included, counts as an unbound job does. `decide` acts on every
/// selected homed candidate, and on none of those left out.
#[tokio::test]
async fn assign_candidates_match_the_domain_rules_on_bound_jobs() {
    let (_db, queue, admin) = setup().await;
    let timeout = Duration::from_secs(120);
    let liveness = Duration::from_secs(60);
    let assign = AssignSettings {
        assignment_timeout: timeout,
        liveness,
        retries: settings(),
    };
    let project = ProjectId(PROJECT.into());
    for runner in ["live", "other", "draining", "dead"] {
        register_runner(queue.pool(), &project, &RunnerId(runner.into()))
            .await
            .expect("the runner registers");
        queue
            .hello_presence(&RunnerId(runner.into()), &hello(), "i-1", liveness)
            .await
            .unwrap()
            .expect("the runner is registered");
    }
    queue
        .heartbeat_presence(
            &RunnerId("draining".into()),
            &heartbeat(RunnerState::Draining),
            "i-1",
            liveness,
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.runners SET last_seen = now() - interval '1 hour' \
             WHERE runner_id = 'dead'",
            &[],
        )
        .await
        .unwrap();
    // One homed run on each runner, one with no home, and one ended run whose home is set.
    let on_live = engine_run(&admin, 1, Some("live"), true).await;
    let on_other = engine_run(&admin, 2, Some("other"), true).await;
    let on_draining = engine_run(&admin, 3, Some("draining"), true).await;
    let on_dead = engine_run(&admin, 4, Some("dead"), true).await;
    let homeless = engine_run(&admin, 5, None, true).await;
    let ended = engine_run(&admin, 6, Some("live"), false).await;
    // Each job: its issue, the run it is bound to, and its assignment (runner, seconds ago).
    // 0 homed unassigned. 1 homed on the home, fresh. 2 homed on the home, stale. 3 homed on
    // another runner. 4 homed with a dead home, on another runner. 5 homed with a draining home,
    // on the home. 6 homed with a draining home, unassigned. 7 homed with a capacity blocker.
    // 8 homed with a draining home and a capacity blocker. 9 bound with no home, unassigned.
    // 10 bound with no home, on a dead runner. 11 bound to the ended run, unassigned. 12 bound
    // to the ended run, on another runner, fresh. 13 unbound, of the homed run's item, on
    // another runner, fresh. 14 and 15 the capacity jobs of 7 and 8.
    let fixtures: [Fixture; 14] = [
        (1, Some(on_live), None),
        (1, Some(on_live), Some(("live", 10))),
        (1, Some(on_live), Some(("live", 300))),
        (1, Some(on_live), Some(("other", 10))),
        (4, Some(on_dead), Some(("other", 10))),
        (3, Some(on_draining), Some(("draining", 10))),
        (3, Some(on_draining), None),
        (1, Some(on_live), None),
        (3, Some(on_draining), None),
        (5, Some(homeless), None),
        (5, Some(homeless), Some(("dead", 10))),
        (6, Some(ended), None),
        (6, Some(ended), Some(("other", 10))),
        (1, None, Some(("other", 10))),
    ];
    let mut jobs: Vec<NewJob> = fixtures
        .iter()
        .map(|(issue, _, _)| runner_job(*issue))
        .collect();
    for issue in [1, 3] {
        jobs.push(NewJob {
            kind: Kind::Interaction(InteractionKind::Capacity),
            executor: Executor::Interactive,
            ..job_of(issue, JobKind::Implement)
        });
    }
    let ids = queue
        .insert(
            jobs,
            vec![
                NewEdge {
                    blocked: EdgeEnd::New(7),
                    blocker: EdgeEnd::New(14),
                    reason: BlockReason::Capacity,
                },
                NewEdge {
                    blocked: EdgeEnd::New(8),
                    blocker: EdgeEnd::New(15),
                    reason: BlockReason::Capacity,
                },
            ],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET open_since = now() - interval '1000 seconds', \
             not_before = now() - interval '1000 seconds'",
            &[],
        )
        .await
        .unwrap();
    let mut bound_to = BTreeMap::new();
    for (index, (_, run, assigned)) in fixtures.iter().enumerate() {
        if let Some(run) = run {
            let bound = queue.bind_run(&[ids[index].clone()], run).await.unwrap();
            assert_eq!(bound, 1);
            bound_to.insert(ids[index].clone(), *run);
        }
        if let Some((runner, ago)) = assigned {
            admin
                .execute(
                    "UPDATE mintswarm.jobs SET assigned_runner = $2, \
                     assigned_at = now() - make_interval(secs => $3::double precision) \
                     WHERE id = $1",
                    &[&key(&ids[index]), runner, &(*ago as f64)],
                )
                .await
                .unwrap();
        }
    }

    let now = queue.plane_time().await.unwrap();
    let mut runners = BTreeMap::new();
    for runner in ["live", "other", "draining", "dead"] {
        let stored = queue
            .runner_presence(&RunnerId(runner.into()))
            .await
            .unwrap()
            .unwrap();
        runners.insert(runner.to_owned(), stored);
    }
    let fits_as_sql_sees = |runner: &str| {
        let stored = runners[runner].clone();
        seen_within(stored.last_seen, now, liveness)
            && misfit(
                Some(&Requirements::default()),
                Some(&project),
                &as_presence(stored),
            )
            .is_none()
    };
    // The home each job's run gives it: only an active run's home binds.
    let mut homes: BTreeMap<RunId, Option<RunnerId>> = BTreeMap::new();
    for run in [on_live, on_other, on_draining, on_dead, homeless, ended] {
        let row = admin
            .query_one(
                "SELECT CASE WHEN status = 'active' THEN home_runner END \
                 FROM mintswarm.pipeline_runs WHERE run_id = $1",
                &[&run.0],
            )
            .await
            .unwrap();
        homes.insert(run, row.get::<_, Option<String>>(0).map(RunnerId));
    }
    let home_of = |id: &JobId| {
        bound_to
            .get(id)
            .and_then(|run| homes.get(run).cloned().flatten())
    };
    let retries = settings();
    let mut expected = BTreeMap::new();
    let mut left_out = Vec::new();
    for id in &ids {
        let row = read(&admin, id).await;
        if row.job.executor != Executor::Runner {
            continue;
        }
        let reasons: Vec<String> = admin
            .query(
                "SELECT reason FROM mintswarm.job_blocks WHERE blocked_id = $1",
                &[&key(id)],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        let blocked = reasons
            .iter()
            .any(|reason| reason != BlockReason::Capacity.as_str_name());
        let has_capacity = reasons
            .iter()
            .any(|reason| reason == BlockReason::Capacity.as_str_name());
        let kind_retries: Retries = retries.for_kind(row.job.kind);
        if !row.job.ready(blocked, row.paused, kind_retries, now) {
            continue;
        }
        let stale = row
            .job
            .stale(blocked, row.paused, kind_retries, now, timeout);
        let home = home_of(id);
        let counts = match (&home, &row.job.assigned_runner) {
            (Some(home), assigned) => {
                has_capacity || (assigned.as_ref() != Some(home) && fits_as_sql_sees(&home.0))
            }
            (None, None) => true,
            (None, Some(runner)) => has_capacity || !fits_as_sql_sees(&runner.0) || stale,
        };
        if counts {
            expected.insert(id.clone(), stale);
        } else if let Some(home) = home {
            left_out.push(Candidate {
                job: row.job.clone(),
                project: Some(project.clone()),
                issue: None,
                stale,
                capacity: None,
                home: Some(home),
            });
        }
    }
    let selected: BTreeMap<JobId, bool> = queue
        .assign_candidates(&assign)
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(selected, expected);
    let index = |i: usize| ids[i].clone();
    assert_eq!(
        expected,
        BTreeMap::from([
            (index(0), false),
            (index(3), false),
            (index(7), false),
            (index(8), false),
            (index(9), false),
            (index(10), false),
            (index(11), false),
        ]),
        "the fixtures cover both answers of each condition"
    );
    assert_eq!(
        left_out
            .iter()
            .map(|c| c.job.id.clone())
            .collect::<Vec<_>>(),
        [index(1), index(2), index(4), index(5), index(6)],
        "every homed job left out is checked against decide"
    );

    // `decide` acts on every selected homed candidate, and on none left out.
    let live: Vec<RunnerPresence> = runners
        .values()
        .filter(|stored| seen_within(stored.last_seen, now, liveness))
        .cloned()
        .map(as_presence)
        .collect();
    let candidates = queue.assign_candidate_rows(&assign).await.unwrap();
    let homed: Vec<&Candidate> = candidates.iter().filter(|c| c.home.is_some()).collect();
    assert_eq!(
        homed
            .iter()
            .map(|c| c.job.id.clone())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([index(0), index(3), index(7), index(8)]),
        "the store reads the home of an active run only"
    );
    for candidate in &homed {
        assert_eq!(candidate.home, home_of(&candidate.job.id));
        let decision = decide(
            std::slice::from_ref(*candidate),
            &live,
            &BTreeMap::new(),
            &HashMap::new(),
        );
        let assigned = decision
            .assign
            .iter()
            .any(|a| a.job == candidate.job.id && Some(&a.runner) == candidate.home.as_ref());
        let deleted = candidate
            .capacity
            .as_ref()
            .is_some_and(|capacity| decision.delete.contains(capacity));
        assert!(assigned || deleted, "{:?}: {decision:?}", candidate.job.id);
        assert!(decision.raise.is_empty(), "{:?}", candidate.job.id);
    }
    for candidate in &left_out {
        let decision = decide(
            std::slice::from_ref(candidate),
            &live,
            &BTreeMap::new(),
            &HashMap::new(),
        );
        assert!(decision.is_empty(), "{:?}: {decision:?}", candidate.job.id);
    }

    // The probe agrees: true while any candidate is left, false once none is.
    let mut left: Vec<JobId> = expected.into_keys().collect();
    while let Some(next) = left.pop() {
        assert!(queue.assign_probe(&assign).await.unwrap());
        queue.delete(vec![next], withdrawn()).await.unwrap();
    }
    assert!(!queue.assign_probe(&assign).await.unwrap());
}

/// Ends an attempt that took `taken` with `current` as the payload by then, carried with `base`
/// on a rerun or a repeat, and checks the stored payload against `Carry::payload`.
async fn carry_matches(taken: Value, current: Value, base: Value, repeat: bool) {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .insert(
            vec![NewJob {
                payload: taken.clone(),
                ..job_of(1, JobKind::Evaluate)
            }],
            vec![],
        )
        .await
        .expect("the queue answers")
        .remove(0);
    let leased = queue
        .take(filter(1), holder(), LEASE)
        .await
        .expect("the queue answers")
        .remove(0);
    assert_eq!(leased.job.payload, taken);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET payload = $2::text::jsonb, rerun = NOT $3 WHERE id = $1",
            &[&key(&id), &current.to_string(), &repeat],
        )
        .await
        .expect("the queue answers");
    let carry = Carry {
        taken: taken.clone(),
        base,
    };
    let expected = carry.payload(&current);
    let accepted = queue
        .complete(
            leased.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                repeat_after: repeat.then_some(Duration::from_secs(60)),
                carry: Some(carry),
                ..Successors::default()
            },
            None,
        )
        .await
        .expect("the queue answers");
    assert!(matches!(accepted, Fenced::Accepted(_)));
    let text: String = admin
        .query_one(
            "SELECT payload::text FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .expect("the queue answers")
        .get(0);
    let stored: Value = serde_json::from_str(&text).expect("a stored payload is JSON");
    assert_eq!(stored, expected, "taken {taken}, current {current}");
}

#[tokio::test]
async fn carry_matches_carry_payload() {
    let cases = [
        // No key changed: exactly the base, on a repeat and on a rerun.
        (
            json!({"a": {"id": 1}}),
            json!({"a": {"id": 1}}),
            json!({}),
            true,
        ),
        (
            json!({"a": {"id": 1}}),
            json!({"a": {"id": 1}}),
            json!({"t": {"due": 5}}),
            false,
        ),
        // A new key and a changed key are kept; an unchanged one is dropped.
        (
            json!({"a": {"id": 1}, "b": {"id": 2}}),
            json!({"a": {"id": 1}, "b": {"id": 3}, "c": {"id": 4}}),
            json!({}),
            false,
        ),
        // A new value wins over the base's.
        (
            json!({"t": {"id": 1}}),
            json!({"t": {"id": 2}}),
            json!({"t": {"repeat": true}, "f": {"id": 0}}),
            true,
        ),
        // Values compare deeply, nested key order aside.
        (
            json!({"x": {"a": 1, "b": [1, 2]}}),
            json!({"x": {"b": [1, 2], "a": 1}}),
            json!({}),
            true,
        ),
        // A null value counts as a value.
        (
            json!({"n": null}),
            json!({"n": null, "m": null}),
            json!({}),
            true,
        ),
    ];
    for (taken, current, base, repeat) in cases {
        carry_matches(taken, current, base, repeat).await;
    }
}
