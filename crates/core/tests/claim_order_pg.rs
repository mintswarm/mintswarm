//! The claim order on the Postgres harness: runner takes serve continuations, then phase-1
//! stages by score, then phase-2 entries by the knee-weighted stride, charge the stride only at
//! the grant, keep `phase2_ready_at`, honour the phase-2 guard in both dispatch steps and charge
//! each pass once under concurrent claims. A take reads only its runner's own project, and an
//! assigner pass decides each project against that project's runners.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::PrioritySettings;
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::registry::RegistryError;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::plane::{Heartbeat, RunnerInfo, RunnerMode, RunnerState};
use mintswarm_domain::priority::{Priority, STRIDE_SCALE};
use mintswarm_domain::queue::DEFAULT_ASSIGNMENT_TIMEOUT;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AssignSettings, Holder, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const OTHER_PROJECT: &str = "q";
const LEASE: Duration = Duration::from_secs(60);

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A migrated database with projects `p` and `q`, a queue on it with the default priority
/// settings for `p`, and an admin client.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    for project in [PROJECT, OTHER_PROJECT] {
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&project],
            )
            .await
            .expect("the test database answers");
    }
    let priority = BTreeMap::from([(ProjectId(PROJECT.into()), PrioritySettings::default())]);
    let queue = PgJobQueue::new(pool_on(&db)).with_priority(priority);
    (db, queue, admin)
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

/// The stored priority of `level`: low 0 up to urgent 3.
fn stored(level: Priority) -> i32 {
    match level {
        Priority::Low => 0,
        Priority::Medium => 1,
        Priority::High => 2,
        Priority::Urgent => 3,
    }
}

/// A runner job of `kind` at `level` in the work item of `issue` in `project`.
fn job_in(project: &str, issue: u64, kind: JobKind, level: Priority) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(project.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Runner,
        requirements: json!({}),
        payload: json!({}),
        priority: stored(level),
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

async fn insert_in(
    queue: &PgJobQueue,
    project: &str,
    issue: u64,
    kind: JobKind,
    level: Priority,
) -> JobId {
    queue
        .insert(vec![job_in(project, issue, kind, level)], vec![])
        .await
        .expect("the queue answers")
        .remove(0)
}

/// Inserts a job of project `p` and assigns it to `runner`.
async fn insert_for(
    queue: &PgJobQueue,
    admin: &Client,
    runner: &str,
    issue: u64,
    kind: JobKind,
    level: Priority,
) -> JobId {
    let job = insert_in(queue, PROJECT, issue, kind, level).await;
    set_assigned(admin, &job, runner).await;
    job
}

async fn set_assigned(admin: &Client, job: &JobId, runner: &str) {
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() WHERE id = $1",
            &[&key(job), &runner],
        )
        .await
        .expect("the test database answers");
}

async fn assigned_to(admin: &Client, job: &JobId) -> Option<String> {
    admin
        .query_one(
            "SELECT assigned_runner FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

async fn ready_at(admin: &Client, job: &JobId) -> Option<SystemTime> {
    admin
        .query_one(
            "SELECT phase2_ready_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// Sets the entry's `phase2_ready_at` `minutes` before the database clock.
async fn backdate(admin: &Client, job: &JobId, minutes: i32) {
    admin
        .execute(
            "UPDATE mintswarm.jobs \
             SET phase2_ready_at = now() - make_interval(mins => $2::integer) \
             WHERE id = $1",
            &[&key(job), &minutes],
        )
        .await
        .expect("the test database answers");
}

/// Registers `runner` to `project` unless it is registered already.
async fn register(queue: &PgJobQueue, project: &str, runner: &str) {
    let known = queue
        .pool()
        .get()
        .await
        .expect("the pool gives a connection")
        .query_opt(
            "SELECT 1 FROM mintswarm.runners WHERE runner_id = $1",
            &[&runner],
        )
        .await
        .expect("the test database answers")
        .is_some();
    if known {
        return;
    }
    match register_runner(queue.pool(), &ProjectId(project.into()), &rid(runner)).await {
        Ok(_) | Err(RegistryError::RunnerExists(_)) => {}
        Err(error) => panic!("the runner registers: {error:?}"),
    }
}

/// One take of up to `limit` of `runner`'s assignments, the runner registered to project `p`
/// unless it is registered already: the granted jobs, in claim order.
async fn claim(queue: &PgJobQueue, runner: &str, limit: u32) -> Vec<JobId> {
    register(queue, PROJECT, runner).await;
    queue
        .take(
            TakeFilter {
                executor: Executor::Runner,
                runner: Some(rid(runner)),
                kinds: None,
                limit,
                retries: RetrySettings::default(),
            },
            Holder::Runner(rid(runner)),
            LEASE,
        )
        .await
        .expect("the queue answers")
        .into_iter()
        .map(|taken| taken.job.id)
        .collect()
}

/// Project `project`'s stored stride schedule: each level's name, pass, active flag and row
/// version, by level name.
async fn share_rows(admin: &Client, project: &str) -> Vec<(String, i64, bool, i64)> {
    admin
        .query(
            "SELECT level, pass, active, row_version FROM mintswarm.priority_share \
             WHERE project_id = $1 ORDER BY level",
            &[&project],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect()
}

/// The stored pass of `level` in project `p`, 0 when it has no row.
async fn pass_of(admin: &Client, level: Priority) -> i64 {
    share_rows(admin, PROJECT)
        .await
        .into_iter()
        .find(|(name, ..)| name == level.as_str())
        .map_or(0, |(_, pass, ..)| pass)
}

fn stride(score: u64) -> i64 {
    i64::try_from(STRIDE_SCALE / score).expect("a stride fits a bigint")
}

/// A worker runner of project `p` with `free` free workers, registered, said hello and
/// heartbeating.
async fn join(queue: &PgJobQueue, runner: &str, free: u32) {
    join_in(queue, PROJECT, runner, free).await;
}

/// A worker runner of `project` with `free` free workers, registered, said hello and
/// heartbeating.
async fn join_in(queue: &PgJobQueue, project: &str, runner: &str, free: u32) {
    register(queue, project, runner).await;
    let info = RunnerInfo {
        runner: rid(runner),
        version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![],
        probes: vec![],
        account: None,
        workers: free.max(1),
        repository: "o/r".into(),
        mode: RunnerMode::Worker,
        features: vec![],
        step_kinds: vec![],
        protocol_minor: 0,
        held_attempts: vec![],
    };
    let written = queue
        .hello_presence(&info, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner is registered");
    let heartbeat = Heartbeat {
        runner: rid(runner),
        state: RunnerState::Online,
        workers_free: free,
        workers_total: free.max(1),
        load: 0.0,
        throttled_until: None,
        held: vec![],
        suspended_kept: vec![],
        budget: vec![],
    };
    let written = queue
        .heartbeat_presence(&heartbeat, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner said hello");
}

fn assign_settings() -> AssignSettings {
    AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: LEASE,
        retries: RetrySettings::default(),
    }
}

#[tokio::test]
async fn continuation_goes_before_phase_one_and_entries() {
    let (_db, queue, admin) = setup().await;
    let stage = insert_for(&queue, &admin, "a", 1, JobKind::Analyse, Priority::Urgent).await;
    let entry = insert_for(&queue, &admin, "a", 2, JobKind::Implement, Priority::Urgent).await;
    // Item 3 holds a gates job and no implement job that was never leased: it has started.
    let gates = insert_for(&queue, &admin, "a", 3, JobKind::Gates, Priority::Low).await;
    assert_eq!(claim(&queue, "a", 1).await, [gates]);
    assert_eq!(claim(&queue, "a", 1).await, [stage]);
    assert_eq!(claim(&queue, "a", 1).await, [entry]);
}

#[tokio::test]
async fn phase_one_goes_by_score_then_readiness_then_id() {
    let (_db, queue, admin) = setup().await;
    let mut medium = Vec::new();
    for issue in 1..=10 {
        medium.push(
            insert_for(
                &queue,
                &admin,
                "z",
                issue,
                JobKind::Analyse,
                Priority::Medium,
            )
            .await,
        );
    }
    let earlier = insert_for(&queue, &admin, "a", 11, JobKind::Plan, Priority::Medium).await;
    let high = insert_for(&queue, &admin, "a", 12, JobKind::Analyse, Priority::High).await;
    let (nine, ten) = (JobId("9".into()), JobId("10".into()));
    assert!(medium.contains(&nine) && medium.contains(&ten));
    set_assigned(&admin, &nine, "a").await;
    set_assigned(&admin, &ten, "a").await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET open_since = now() - interval '1 minute'",
            &[],
        )
        .await
        .expect("the test database answers");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET open_since = now() - interval '2 minutes' WHERE id = $1",
            &[&key(&earlier)],
        )
        .await
        .expect("the test database answers");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET open_since = now() WHERE id = $1",
            &[&key(&high)],
        )
        .await
        .expect("the test database answers");
    assert_eq!(claim(&queue, "a", 1).await, [high]);
    assert_eq!(claim(&queue, "a", 1).await, [earlier]);
    assert_eq!(claim(&queue, "a", 2).await, [nine, ten]);
}

#[tokio::test]
async fn phase_one_takes_leave_priority_share_unchanged() {
    let (_db, queue, admin) = setup().await;
    for (issue, &level) in (1..).zip(Priority::ALL) {
        insert_for(&queue, &admin, "a", issue, JobKind::Analyse, level).await;
    }
    assert_eq!(claim(&queue, "a", 4).await.len(), 4);
    assert!(share_rows(&admin, PROJECT).await.is_empty());

    let entry = insert_for(&queue, &admin, "a", 10, JobKind::Implement, Priority::High).await;
    assert_eq!(claim(&queue, "a", 1).await, [entry]);
    let seeded = share_rows(&admin, PROJECT).await;
    assert_eq!(seeded.len(), 4);
    for (issue, &level) in (20..).zip(Priority::ALL) {
        insert_for(&queue, &admin, "a", issue, JobKind::Plan, level).await;
    }
    for _ in 0..4 {
        assert_eq!(claim(&queue, "a", 1).await.len(), 1);
    }
    assert_eq!(share_rows(&admin, PROJECT).await, seeded);
}

#[tokio::test]
async fn entries_over_fifteen_claims_follow_shares() {
    let (_db, queue, admin) = setup().await;
    let mut levels = BTreeMap::new();
    let mut issue = 0;
    for &level in Priority::ALL {
        for _ in 0..10 {
            issue += 1;
            let job = insert_for(&queue, &admin, "a", issue, JobKind::Implement, level).await;
            levels.insert(job, level);
        }
    }
    let mut sequence = String::new();
    for _ in 0..15 {
        let taken = claim(&queue, "a", 1).await;
        assert_eq!(taken.len(), 1);
        sequence.push(match levels[&taken[0]] {
            Priority::Low => 'l',
            Priority::Medium => 'm',
            Priority::High => 'h',
            Priority::Urgent => 'u',
        });
    }
    assert_eq!(sequence, "uhmluuhuuhmuuhu");
}

#[tokio::test]
async fn skipped_entry_is_uncharged_and_first_next_claim() {
    let (_db, queue, admin) = setup().await;
    let head = insert_for(&queue, &admin, "a", 1, JobKind::Implement, Priority::Urgent).await;
    let own = insert_for(&queue, &admin, "b", 2, JobKind::Implement, Priority::High).await;
    let later = insert_for(&queue, &admin, "a", 3, JobKind::Implement, Priority::High).await;
    assert_eq!(claim(&queue, "b", 1).await, [own]);
    assert_eq!(pass_of(&admin, Priority::Urgent).await, 0);
    assert_eq!(pass_of(&admin, Priority::High).await, stride(4));
    assert_eq!(claim(&queue, "a", 1).await, [head]);
    assert_eq!(pass_of(&admin, Priority::Urgent).await, stride(8));
    assert_eq!(claim(&queue, "a", 1).await, [later]);
}

#[tokio::test]
async fn level_change_charges_new_level_keeps_ready_at() {
    let (_db, queue, admin) = setup().await;
    let entry = insert_for(&queue, &admin, "a", 1, JobKind::Implement, Priority::Low).await;
    // A take by another runner stamps the entry and grants nothing.
    assert!(claim(&queue, "b", 1).await.is_empty());
    let stamped = ready_at(&admin, &entry)
        .await
        .expect("the take stamped the entry");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET priority = $2 WHERE id = $1",
            &[&key(&entry), &stored(Priority::High)],
        )
        .await
        .expect("the test database answers");
    assert_eq!(claim(&queue, "a", 1).await, std::slice::from_ref(&entry));
    assert_eq!(pass_of(&admin, Priority::High).await, stride(4));
    assert_eq!(pass_of(&admin, Priority::Low).await, 0);
    assert_eq!(ready_at(&admin, &entry).await, Some(stamped));
}

#[tokio::test]
async fn overdue_phase_two_head_goes_to_next_free_worker() {
    for (minutes, overdue) in [(31, true), (29, false)] {
        let (_db, queue, admin) = setup().await;
        join(&queue, "busy", 0).await;
        join(&queue, "free", 1).await;
        let stage = insert_in(&queue, PROJECT, 1, JobKind::Analyse, Priority::Urgent).await;
        let head = insert_in(&queue, PROJECT, 2, JobKind::Implement, Priority::Low).await;
        backdate(&admin, &head, minutes).await;
        queue
            .assign(assign_settings())
            .await
            .expect("the queue answers");
        let first = if overdue { &head } else { &stage };
        assert_eq!(
            assigned_to(&admin, first).await.as_deref(),
            Some("free"),
            "{minutes} minutes"
        );
        set_assigned(&admin, &stage, "free").await;
        set_assigned(&admin, &head, "free").await;
        assert_eq!(
            claim(&queue, "free", 1).await,
            std::slice::from_ref(first),
            "{minutes} minutes"
        );
    }
}

#[tokio::test]
async fn concurrent_claims_charge_each_pass_once() {
    let (_db, queue, admin) = setup().await;
    let first = insert_for(&queue, &admin, "a", 1, JobKind::Implement, Priority::Urgent).await;
    assert_eq!(claim(&queue, "a", 1).await, [first]);
    let before = share_rows(&admin, PROJECT).await;
    assert!(before.iter().all(|(.., version)| *version == 1));
    insert_for(&queue, &admin, "a", 2, JobKind::Implement, Priority::Urgent).await;
    insert_for(&queue, &admin, "b", 3, JobKind::Implement, Priority::Urgent).await;
    let (a, b) = tokio::join!(claim(&queue, "a", 1), claim(&queue, "b", 1));
    assert_eq!((a.len(), b.len()), (1, 1));
    assert_ne!(a, b);
    assert_eq!(pass_of(&admin, Priority::Urgent).await, 3 * stride(8));
    let after = share_rows(&admin, PROJECT).await;
    for ((level, .., was), (.., now)) in before.iter().zip(&after) {
        assert_eq!(*now, was + 2, "{level}");
    }
}

#[tokio::test]
async fn a_take_reads_only_its_own_projects_ready_jobs() {
    let (_db, queue, admin) = setup().await;
    let own = insert_for(&queue, &admin, "a", 1, JobKind::Implement, Priority::Low).await;
    let other = insert_in(
        &queue,
        OTHER_PROJECT,
        1,
        JobKind::Implement,
        Priority::Urgent,
    )
    .await;
    set_assigned(&admin, &other, "a").await;
    // Runner a serves p: q's urgent entry, though assigned to a, is not granted, stamped or
    // charged.
    assert_eq!(claim(&queue, "a", 2).await, std::slice::from_ref(&own));
    assert_eq!(pass_of(&admin, Priority::Low).await, stride(1));
    let leased: Option<String> = admin
        .query_one(
            "SELECT lease_holder FROM mintswarm.jobs WHERE id = $1",
            &[&key(&other)],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(leased, None);
    assert_eq!(ready_at(&admin, &other).await, None);
    assert!(share_rows(&admin, OTHER_PROJECT).await.is_empty());
}

#[tokio::test]
async fn an_assigner_pass_decides_each_project_against_its_own_runners() {
    let (_db, queue, admin) = setup().await;
    join_in(&queue, PROJECT, "a", 1).await;
    join_in(&queue, OTHER_PROJECT, "b", 1).await;
    let own = insert_in(&queue, PROJECT, 1, JobKind::Implement, Priority::Low).await;
    let other = insert_in(
        &queue,
        OTHER_PROJECT,
        1,
        JobKind::Implement,
        Priority::Urgent,
    )
    .await;
    let p = share_rows(&admin, PROJECT).await;
    let q = share_rows(&admin, OTHER_PROJECT).await;
    queue
        .assign(assign_settings())
        .await
        .expect("the queue answers");
    assert_eq!(assigned_to(&admin, &own).await.as_deref(), Some("a"));
    assert_eq!(assigned_to(&admin, &other).await.as_deref(), Some("b"));
    // The pass reads both projects' schedules and writes neither.
    assert_eq!(share_rows(&admin, PROJECT).await, p);
    assert_eq!(share_rows(&admin, OTHER_PROJECT).await, q);
}
