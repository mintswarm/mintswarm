//! The runner registry against a real database: registration tokens kept only as their hash and
//! refused past expiry, after revocation or beyond their use limit; the remote rule at
//! registration and at every `Hello`; `Hello` answered only for registered runners; the
//! capability history with its runner events; the cleanup of runners offline for more than 14
//! days, directly and as the plane-wide `prune_runners` job; and runner revocation, refused at
//! every call, skipped by the presence writes and kept by the cleanup.
//!
//! Every wait is bounded. Runs only with `--features pg-tests` and a local Postgres or container
//! image.

#![cfg(all(test, feature = "pg-tests"))]

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::executor::prune::{PruneRunners, RUNNER_OFFLINE_RETENTION};
use mintswarm_core::executor::{
    ExecutorReport, Handlers, PRUNE_RUNNERS_KEY, PlaneExecutor, RepeatingJob, Timings,
};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::registry::{
    CAPABILITIES_CHANGED, PgRegistry, RUNNER_REGISTERED, RUNNER_REMOVED, RUNNER_REVOKED,
    Registration, RegistryError, RunnerRegistration,
};
use mintswarm_core::runner_link::{HelloOutcome, LinkSettings, RunnerLink, RunnerLinkError};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, ProjectId, RunnerId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Holder, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus, WorkItemKind};
use mintswarm_proto::runner::v1::{
    Harness, Heartbeat, HeldAttempt, Hello, LoadSummary, ProbeResult, RunnerMode, RunnerState,
    StepKind, probe_result,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_postgres::{AsyncMessage, Client, NoTls};

const PROJECT: &str = "p";
const OTHER_PROJECT: &str = "q";
const LEASE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

/// The outbox epoch every runner here says hello from.
const EPOCH: &str = "epoch-1";

/// Short timings: a 1 s lease renewed every 200 ms, a 200 ms expiry tick and a 100 ms poll.
const TIMINGS: Timings = Timings {
    lease: Duration::from_secs(1),
    renew: Duration::from_millis(200),
    expiry_tick: Duration::from_millis(200),
    grace: Duration::ZERO,
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

/// How long a listener waits for a notification that must not come.
const QUIET: Duration = Duration::from_millis(500);

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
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

/// A migrated database with project [`PROJECT`], whose repository is `github` `Owner/Repo`,
/// and project [`OTHER_PROJECT`], whose repository is `github` `other/thing`; its registry and
/// an admin connection.
async fn setup() -> (TestDatabase, PgRegistry, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    for (project, repository) in [(PROJECT, "Owner/Repo"), (OTHER_PROJECT, "other/thing")] {
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&project],
            )
            .await
            .expect("the test database answers");
        admin
            .execute(
                "INSERT INTO mintswarm.project_repositories \
                 (project_id, repo_key, host, repository) VALUES ($1, 'main', 'github', $2)",
                &[&project, &repository],
            )
            .await
            .expect("the test database answers");
    }
    let registry = PgRegistry::new(pool_on(&db));
    (db, registry, admin)
}

fn project() -> ProjectId {
    ProjectId(PROJECT.into())
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(admin: &Client, sql: &str) -> T {
    admin
        .query_one(sql, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn runners(admin: &Client) -> Vec<String> {
    admin
        .query(
            "SELECT runner_id FROM mintswarm.runners ORDER BY runner_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

async fn uses(admin: &Client) -> i32 {
    scalar(admin, "SELECT uses FROM mintswarm.registration_tokens").await
}

/// A registration of `runner` with token `token` and `remotes`.
fn registration(runner: &str, token: &str, remotes: &[&str]) -> Registration {
    Registration {
        runner: rid(runner),
        token: token.to_owned(),
        public_key: vec![1; 32],
        host: "host".into(),
        protocol_minor: 0,
        remotes: remotes.iter().map(|remote| (*remote).to_owned()).collect(),
    }
}

/// Stores token `token` for [`PROJECT`], valid an hour, usable `max_uses` times.
async fn token(registry: &PgRegistry, token: &str, max_uses: u32) {
    registry
        .create_token(&project(), token, HOUR, max_uses, &["gpu".to_owned()])
        .await
        .expect("the token is stored");
}

/// Registers `runner` to [`PROJECT`] with a one-use token of its own and no remotes.
async fn register(registry: &PgRegistry, runner: &str) {
    let plaintext = format!("token-{runner}");
    token(registry, &plaintext, 1).await;
    registry
        .register(registration(runner, &plaintext, &[]))
        .await
        .expect("the runner registers");
}

/// The `Hello` of a worker runner with harness `claude` at `version`.
fn hello(version: &str) -> Hello {
    Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![Harness {
            id: "claude".into(),
            version: version.into(),
            models: vec!["opus".into()],
            ..Harness::default()
        }],
        capabilities: vec![ProbeResult {
            id: "git".into(),
            result: Some(probe_result::Result::Known(probe_result::Known::default())),
            ..ProbeResult::default()
        }],
        workers_total: 2,
        mode: RunnerMode::Worker.into(),
        step_kinds: vec![StepKind::Gates.into()],
        ..Hello::default()
    }
}

fn link_on(db: &TestDatabase) -> RunnerLink {
    RunnerLink::start(
        PgJobQueue::new(pool_on(db)),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: Duration::from_millis(50),
            poll: Duration::from_millis(50),
        },
        RetrySettings::default(),
        |_| {},
    )
    .with_sources(
        [PROJECT, OTHER_PROJECT]
            .into_iter()
            .map(|project| (ProjectId(project.into()), Ok(ResolvedSources::default())))
            .collect(),
    )
}

/// The job log's rows about runner `runner` with no job, as their kinds in order.
async fn runner_events(admin: &Client, runner: &str) -> Vec<String> {
    admin
        .query(
            "SELECT kind FROM mintswarm.job_log \
             WHERE runner_id = $1 AND job_id IS NULL ORDER BY item_seq",
            &[&runner],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

async fn capability_rows(admin: &Client, runner: &str) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.runner_capabilities WHERE runner_id = $1",
            &[&runner],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

// Tokens.

#[tokio::test]
async fn a_token_is_stored_only_as_its_hash() {
    let (_db, registry, admin) = setup().await;
    let plaintext = "msw-secret-plaintext-0123456789";
    token(&registry, plaintext, 1).await;
    let stored: String = scalar(
        &admin,
        "SELECT token_sha256 FROM mintswarm.registration_tokens",
    )
    .await;
    assert_eq!(stored, sha256_hex(plaintext.as_bytes()));
    let row: String = scalar(
        &admin,
        "SELECT row_to_json(t)::text FROM mintswarm.registration_tokens t",
    )
    .await;
    assert!(!row.contains(plaintext), "{row}");
    let registered = registry
        .register(registration("a", plaintext, &[]))
        .await
        .expect("the token registers a runner");
    assert_eq!(registered.project, project());
    assert_eq!(registered.tags, ["gpu"]);
    assert_eq!(runner_events(&admin, "a").await, [RUNNER_REGISTERED]);
}

#[tokio::test]
async fn an_expired_token_is_refused() {
    let (_db, registry, admin) = setup().await;
    token(&registry, "t", 5).await;
    admin
        .execute(
            "UPDATE mintswarm.registration_tokens \
             SET expires_at = statement_timestamp() - interval '1 second'",
            &[],
        )
        .await
        .unwrap();
    let refused = registry.register(registration("a", "t", &[])).await;
    assert!(
        matches!(refused, Err(RegistryError::InvalidToken)),
        "{refused:?}"
    );
    assert!(runners(&admin).await.is_empty());
    assert_eq!(uses(&admin).await, 0);
}

#[tokio::test]
async fn a_revoked_token_is_refused() {
    let (_db, registry, admin) = setup().await;
    let id = registry
        .create_token(&project(), "t", HOUR, 5, &[])
        .await
        .unwrap();
    assert!(registry.revoke_token(id).await.unwrap());
    assert!(!registry.revoke_token(id).await.unwrap(), "revoked once");
    let refused = registry.register(registration("a", "t", &[])).await;
    assert!(
        matches!(refused, Err(RegistryError::InvalidToken)),
        "{refused:?}"
    );
    let unknown = registry
        .register(registration("a", "never-made", &[]))
        .await;
    assert!(
        matches!(unknown, Err(RegistryError::InvalidToken)),
        "{unknown:?}"
    );
    assert!(runners(&admin).await.is_empty());
}

#[tokio::test]
async fn a_token_beyond_max_uses_is_refused() {
    let (_db, registry, admin) = setup().await;
    token(&registry, "t", 2).await;
    for runner in ["a", "b"] {
        registry
            .register(registration(runner, "t", &[]))
            .await
            .expect("the token has a use left");
    }
    let refused = registry.register(registration("c", "t", &[])).await;
    assert!(
        matches!(refused, Err(RegistryError::InvalidToken)),
        "{refused:?}"
    );
    assert_eq!(uses(&admin).await, 2);
    assert_eq!(runners(&admin).await, ["a", "b"]);
}

// Remotes.

#[tokio::test]
async fn a_register_with_a_foreign_remote_fails_stores_no_runner_and_uses_nothing() {
    let (_db, registry, admin) = setup().await;
    token(&registry, "t", 1).await;
    let refused = registry
        .register(registration(
            "a",
            "t",
            &[
                "https://github.com/Owner/Repo",
                "https://github.com/other/thing",
            ],
        ))
        .await;
    assert!(
        matches!(&refused, Err(RegistryError::RepositoryMismatch { remote })
            if remote == "https://github.com/other/thing"),
        "{refused:?}"
    );
    assert!(runners(&admin).await.is_empty());
    assert_eq!(uses(&admin).await, 0);
    assert!(runner_events(&admin, "a").await.is_empty());
    let log: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log").await;
    assert_eq!(log, 0);
}

#[tokio::test]
async fn remotes_match_in_any_form_and_case() {
    let (_db, registry, admin) = setup().await;
    token(&registry, "t", 1).await;
    registry
        .register(registration(
            "a",
            "t",
            &[
                "https://github.com/Owner/Repo",
                "https://GitHub.com/owner/repo.git",
                "ssh://git@github.com/OWNER/REPO",
                "ssh://git@github.com:22/owner/Repo.git/",
                "git@github.com:owner/repo.git",
            ],
        ))
        .await
        .expect("every form names the project's repository");
    assert_eq!(runners(&admin).await, ["a"]);
}

#[tokio::test]
async fn a_hello_with_a_foreign_remote_is_rejected() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    let link = link_on(&db);
    let outcome = link
        .hello(
            &rid("a"),
            &hello("1"),
            &["git@github.com:other/thing.git".to_owned()],
            EPOCH,
        )
        .await
        .expect("the hello is answered");
    assert_eq!(
        outcome,
        HelloOutcome::RepositoryMismatch {
            remote: "git@github.com:other/thing.git".to_owned()
        }
    );
    let instance: Option<String> = scalar(
        &admin,
        "SELECT connected_instance FROM mintswarm.runners WHERE runner_id = 'a'",
    )
    .await;
    assert_eq!(instance, None, "no presence was written");
    assert_eq!(capability_rows(&admin, "a").await, 0);
    let accepted = link
        .hello(
            &rid("a"),
            &hello("1"),
            &["https://github.com/owner/repo".to_owned()],
            EPOCH,
        )
        .await
        .expect("the hello is answered");
    assert!(
        matches!(accepted, HelloOutcome::Accepted { .. }),
        "{accepted:?}"
    );
}

#[tokio::test]
async fn a_configured_git_host_is_matched_at_register_and_hello_in_any_case() {
    let (db, _registry, admin) = setup().await;
    let git = GitHost::parse("git.example.test:8443").unwrap();
    let registry = PgRegistry::new(pool_on(&db)).with_git_host(git.clone());
    token(&registry, "t", 2).await;
    let refused = registry
        .register(registration("b", "t", &["https://github.com/Owner/Repo"]))
        .await;
    assert!(
        matches!(&refused, Err(RegistryError::RepositoryMismatch { .. })),
        "{refused:?}"
    );
    registry
        .register(registration(
            "a",
            "t",
            &["https://Git.Example.TEST:8443/Owner/Repo"],
        ))
        .await
        .expect("a remote on the configured host names the project's repository");
    assert_eq!(runners(&admin).await, ["a"]);

    let link = link_on(&db).with_git_host(git);
    for foreign in [
        "https://github.com/owner/repo",
        "https://other.example.test:8443/owner/repo",
    ] {
        let outcome = link
            .hello(&rid("a"), &hello("1"), &[foreign.to_owned()], EPOCH)
            .await
            .expect("the hello is answered");
        assert_eq!(
            outcome,
            HelloOutcome::RepositoryMismatch {
                remote: foreign.to_owned()
            }
        );
    }
    let accepted = link
        .hello(
            &rid("a"),
            &hello("1"),
            &["https://GIT.example.test:8443/owner/repo.git".to_owned()],
            EPOCH,
        )
        .await
        .expect("the hello is answered");
    assert!(
        matches!(accepted, HelloOutcome::Accepted { .. }),
        "{accepted:?}"
    );
}

#[tokio::test]
async fn an_unregistered_hello_is_refused() {
    let (db, _registry, admin) = setup().await;
    let link = link_on(&db);
    let refused = link.hello(&rid("nobody"), &hello("1"), &[], EPOCH).await;
    assert!(
        matches!(&refused, Err(RunnerLinkError::UnknownRunner(runner)) if runner.0 == "nobody"),
        "{refused:?}"
    );
    assert!(runners(&admin).await.is_empty());
}

// Presence.

/// A connection listening on `msw_jobs`, with the channel of each notification on the receiver.
async fn jobs_listener(db: &TestDatabase) -> (Client, mpsc::UnboundedReceiver<String>) {
    let (listen, mut connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    let (send, notes) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            if let AsyncMessage::Notification(note) = message
                && send.send(note.channel().to_owned()).is_err()
            {
                return;
            }
        }
    });
    listen
        .batch_execute("LISTEN msw_jobs")
        .await
        .expect("the listener listens");
    (listen, notes)
}

/// Asserts no notification arrives within [`QUIET`].
async fn quiet(notes: &mut mpsc::UnboundedReceiver<String>) {
    if let Ok(Some(channel)) = tokio::time::timeout(QUIET, notes.recv()).await {
        panic!("an unexpected notification on {channel}");
    }
}

#[tokio::test]
async fn hello_presence_for_an_unregistered_runner_writes_and_notifies_nothing() {
    let (db, _registry, admin) = setup().await;
    let (_listen, mut notes) = jobs_listener(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    let written = queue
        .hello_presence(&rid("nobody"), &hello("1"), "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert_eq!(written, None);
    assert!(runners(&admin).await.is_empty());
    quiet(&mut notes).await;
}

/// `runner`'s row as (instance, state, free workers, last_seen as text), and whether it is
/// live within [`LEASE`] as `runner_live` counts it.
async fn presence_row(admin: &Client, runner: &str) -> (Option<String>, String, i32, String, bool) {
    let row = admin
        .query_one(
            "SELECT connected_instance, state, workers_free, last_seen::text, \
             connected_instance IS NOT NULL \
             AND last_seen > statement_timestamp() - make_interval(secs => $2::double precision) \
             FROM mintswarm.runners WHERE runner_id = $1",
            &[&runner, &LEASE.as_secs_f64()],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4))
}

#[tokio::test]
async fn a_heartbeat_before_the_first_hello_writes_and_notifies_nothing() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    let before = presence_row(&admin, "a").await;
    assert!(
        !before.4,
        "a registered runner is not live before its hello"
    );
    let (_listen, mut notes) = jobs_listener(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    let heartbeat = Heartbeat {
        state: RunnerState::Draining.into(),
        workers_free: 2,
        workers_total: 2,
        load: Some(LoadSummary {
            load_1m: 0.5,
            ..LoadSummary::default()
        }),
        ..Heartbeat::default()
    };
    let written = queue
        .heartbeat_presence(&rid("a"), &heartbeat, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert_eq!(written, None);
    assert_eq!(
        presence_row(&admin, "a").await,
        before,
        "nothing is written"
    );
    quiet(&mut notes).await;
    // After its hello, the same heartbeat is written.
    link_on(&db)
        .hello(&rid("a"), &hello("1"), &[], EPOCH)
        .await
        .unwrap();
    assert!(
        queue
            .heartbeat_presence(&rid("a"), &heartbeat, "i-1", LEASE)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(presence_row(&admin, "a").await.1, "draining");
}

// Capabilities.

#[tokio::test]
async fn a_changed_hello_adds_one_capabilities_row_and_one_runner_event() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    let link = link_on(&db);
    for (round, version) in ["1", "2"].into_iter().enumerate() {
        let outcome = link
            .hello(&rid("a"), &hello(version), &[], EPOCH)
            .await
            .unwrap();
        assert!(
            matches!(outcome, HelloOutcome::Accepted { .. }),
            "{outcome:?}"
        );
        let expected = i64::try_from(round).unwrap() + 1;
        assert_eq!(capability_rows(&admin, "a").await, expected);
        let changes = runner_events(&admin, "a")
            .await
            .into_iter()
            .filter(|kind| kind == CAPABILITIES_CHANGED)
            .count();
        assert_eq!(i64::try_from(changes).unwrap(), expected);
    }
    let body: Vec<u8> = scalar(
        &admin,
        "SELECT body FROM mintswarm.job_log WHERE kind = 'capabilities_changed' \
         ORDER BY item_seq DESC LIMIT 1",
    )
    .await;
    let body: Value = serde_json::from_slice(&body).expect("the body is JSON");
    let latest: String = scalar(
        &admin,
        "SELECT hello_sha256 FROM mintswarm.runner_capabilities ORDER BY id DESC LIMIT 1",
    )
    .await;
    assert_eq!(body["hello_sha256"], Value::String(latest));
    assert_eq!(body["capabilities"]["harnesses"][0]["version"], "2");
    let project_of_event: Option<String> = scalar(
        &admin,
        "SELECT project_id FROM mintswarm.job_log WHERE kind = 'capabilities_changed' LIMIT 1",
    )
    .await;
    assert_eq!(project_of_event.as_deref(), Some(PROJECT));
}

#[tokio::test]
async fn an_identical_hello_adds_neither() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    let link = link_on(&db);
    link.hello(&rid("a"), &hello("1"), &[], EPOCH)
        .await
        .unwrap();
    let rows = capability_rows(&admin, "a").await;
    let events = runner_events(&admin, "a").await;
    link.hello(&rid("a"), &hello("1"), &[], EPOCH)
        .await
        .unwrap();
    assert_eq!(capability_rows(&admin, "a").await, rows);
    assert_eq!(runner_events(&admin, "a").await, events);
}

// Cleanup.

/// Sets `runner`'s `last_seen` `ago` seconds before the database's clock.
async fn last_seen_ago(admin: &Client, runner: &str, ago: f64) {
    admin
        .execute(
            "UPDATE mintswarm.runners \
             SET last_seen = statement_timestamp() - make_interval(secs => $2::double precision) \
             WHERE runner_id = $1",
            &[&runner, &ago],
        )
        .await
        .expect("the test database answers");
}

const DAY_SECONDS: f64 = 86_400.0;

#[tokio::test]
async fn a_runner_offline_over_fourteen_days_is_removed_and_one_of_thirteen_is_not() {
    let (db, registry, admin) = setup().await;
    register(&registry, "gone").await;
    register(&registry, "kept").await;
    link_on(&db)
        .hello(&rid("gone"), &hello("1"), &[], EPOCH)
        .await
        .unwrap();
    assert_eq!(capability_rows(&admin, "gone").await, 1);
    last_seen_ago(&admin, "gone", 14.0 * DAY_SECONDS + 60.0).await;
    last_seen_ago(&admin, "kept", 13.0 * DAY_SECONDS).await;
    let deleted = registry
        .prune_offline(RUNNER_OFFLINE_RETENTION)
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(runners(&admin).await, ["kept"]);
    assert_eq!(capability_rows(&admin, "gone").await, 0);
    let gone = runner_events(&admin, "gone").await;
    assert_eq!(gone.last().map(String::as_str), Some(RUNNER_REMOVED));
    assert_eq!(
        gone.iter().filter(|kind| *kind == RUNNER_REMOVED).count(),
        1
    );
    assert!(
        !runner_events(&admin, "kept")
            .await
            .contains(&RUNNER_REMOVED.to_owned())
    );
}

#[tokio::test]
async fn the_cleanup_keeps_an_assigned_runner() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    last_seen_ago(&admin, "a", 30.0 * DAY_SECONDS).await;
    let queue = PgJobQueue::new(pool_on(&db));
    let job = queue
        .insert(vec![RepeatingJob::prune_runners().new_job()], vec![])
        .await
        .unwrap()
        .remove(0);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = 'a' WHERE id = $1",
            &[&job.0.parse::<i64>().unwrap()],
        )
        .await
        .unwrap();
    assert_eq!(
        registry
            .prune_offline(RUNNER_OFFLINE_RETENTION)
            .await
            .unwrap(),
        0
    );
    assert_eq!(runners(&admin).await, ["a"]);
}

/// Polls `check` every 20 ms until it holds, failing the test after [`DEADLINE`].
async fn until<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_prune_runners_job_runs_and_repeats() {
    let (db, registry, admin) = setup().await;
    register(&registry, "gone").await;
    last_seen_ago(&admin, "gone", 15.0 * DAY_SECONDS).await;
    let queue = PgJobQueue::new(pool_on(&db));
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::PruneRunners),
        Arc::new(PruneRunners::new(registry.clone())),
    );
    let executor = PlaneExecutor::start(
        queue,
        db.config().clone(),
        handlers,
        vec![RepeatingJob::prune_runners()],
        RetrySettings::default(),
        TIMINGS,
        |_: &ExecutorReport<'_>| {},
    );
    until("the cleanup to run", async || {
        let done: i64 = scalar(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_PRUNE_RUNNERS' AND outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'",
        )
        .await;
        done >= 1
    })
    .await;
    assert!(runners(&admin).await.is_empty());
    let usage: String = scalar(
        &admin,
        "SELECT usage::text FROM mintswarm.job_attempts WHERE kind = 'JOB_KIND_PRUNE_RUNNERS' LIMIT 1",
    )
    .await;
    let usage: Value = serde_json::from_str(&usage).expect("usage is JSON");
    assert_eq!(usage, serde_json::json!({"deleted": 1}));
    let jobs = admin
        .query(
            "SELECT coalesce_key, status, not_before > statement_timestamp() + interval '23 hours' \
             FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRUNE_RUNNERS'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1, "exactly one prune_runners job stays queued");
    assert_eq!(jobs[0].get::<_, String>(0), PRUNE_RUNNERS_KEY);
    assert_eq!(jobs[0].get::<_, String>(1), JobStatus::Open.as_str_name());
    assert!(jobs[0].get::<_, bool>(2), "it repeats a day later");
    drop(executor);
}

#[tokio::test]
async fn a_failed_capability_record_leaves_the_runner_not_live() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    admin
        .batch_execute(
            "CREATE FUNCTION mintswarm.refuse_capabilities() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected'; END $$; \
             CREATE TRIGGER refuse BEFORE INSERT ON mintswarm.runner_capabilities \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.refuse_capabilities();",
        )
        .await
        .expect("the fault is injected");
    let link = link_on(&db);
    let failed = link.hello(&rid("a"), &hello("1"), &[], EPOCH).await;
    assert!(
        matches!(failed, Err(RunnerLinkError::Registry(_))),
        "{failed:?}"
    );
    let (instance, _, _, _, live) = presence_row(&admin, "a").await;
    assert_eq!(instance, None, "no presence was written");
    assert!(!live);
    assert!(
        runner_events(&admin, "a")
            .await
            .ends_with(&[RUNNER_REGISTERED.to_owned()])
    );
    admin
        .batch_execute("DROP TRIGGER refuse ON mintswarm.runner_capabilities")
        .await
        .expect("the fault is removed");
    let accepted = link
        .hello(&rid("a"), &hello("1"), &[], EPOCH)
        .await
        .unwrap();
    assert!(
        matches!(accepted, HelloOutcome::Accepted { .. }),
        "{accepted:?}"
    );
    assert!(
        presence_row(&admin, "a").await.4,
        "the retried hello makes it live"
    );
    assert_eq!(capability_rows(&admin, "a").await, 1);
}

// Revocation.

/// Whether `result` is [`RunnerLinkError::Revoked`] for runner `runner`.
fn revoked(result: &Result<(), RunnerLinkError>, runner: &str) -> bool {
    matches!(result, Err(RunnerLinkError::Revoked(revoked)) if revoked.0 == runner)
}

/// Runs `call` while a revocation of `runner` holds the runner's row in an open transaction on a
/// connection of its own, and commits the revocation once `call` waits on that row's lock, so
/// the revocation commits after `call` began and before it can lock the row.
async fn revoked_while_waiting<T>(
    db: &TestDatabase,
    admin: &Client,
    runner: &str,
    call: impl Future<Output = T>,
) -> T {
    let revoker = connect(db).await;
    revoker
        .execute("BEGIN", &[])
        .await
        .expect("the test database answers");
    revoker
        .execute(
            "UPDATE mintswarm.runners \
             SET revoked_at = statement_timestamp(), connected_instance = NULL \
             WHERE runner_id = $1",
            &[&runner],
        )
        .await
        .expect("the revocation is written");
    let commit = async {
        until("a call waiting on the runner's row", async || {
            let waiting: i64 = scalar(
                admin,
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await;
            waiting > 0
        })
        .await;
        revoker
            .execute("COMMIT", &[])
            .await
            .expect("the revocation commits");
    };
    let (result, ()) = tokio::join!(call, commit);
    result
}

#[tokio::test]
async fn a_revocation_racing_the_capability_write_writes_nothing() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    let link = link_on(&db);
    let outcome = revoked_while_waiting(
        &db,
        &admin,
        "a",
        link.hello(&rid("a"), &hello("1"), &[], EPOCH),
    )
    .await
    .expect("the hello is answered");
    assert_eq!(outcome, HelloOutcome::Revoked);
    assert_eq!(capability_rows(&admin, "a").await, 0);
    assert!(
        !runner_events(&admin, "a")
            .await
            .contains(&CAPABILITIES_CHANGED.to_owned()),
        "no capabilities_changed event"
    );
    assert_eq!(presence_row(&admin, "a").await.0, None);
    let direct = registry
        .record_capabilities(&rid("a"), &serde_json::json!({"x": 1}))
        .await;
    assert!(
        matches!(&direct, Err(RegistryError::Revoked(runner)) if runner.0 == "a"),
        "{direct:?}"
    );
    assert_eq!(capability_rows(&admin, "a").await, 0);
}

#[tokio::test]
async fn a_revocation_racing_a_claim_or_a_heartbeat_takes_and_renews_nothing() {
    let (db, registry, admin) = setup().await;
    let queue = PgJobQueue::new(pool_on(&db));
    for runner in ["a", "b"] {
        register(&registry, runner).await;
    }
    let link = link_on(&db);
    for runner in ["a", "b"] {
        link.hello(&rid(runner), &hello("1"), &[], EPOCH)
            .await
            .unwrap();
    }
    // Runner a holds a leased job, so its heartbeat has an attempt to renew.
    let job = queue
        .insert(
            vec![NewJob {
                scope: NewJobScope::Item(NewWorkItem {
                    project: project(),
                    issue: IssueNumber(1),
                    kind: WorkItemKind::Implementation,
                    parent: None,
                }),
                kind: Kind::Job(JobKind::Gates),
                executor: Executor::Runner,
                requirements: serde_json::json!({}),
                payload: serde_json::json!({}),
                priority: 0,
                delay: Duration::ZERO,
                coalesce_key: None,
            }],
            vec![],
        )
        .await
        .unwrap()
        .remove(0);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = 'a' WHERE id = $1",
            &[&job.0.parse::<i64>().unwrap()],
        )
        .await
        .unwrap();
    let claim = revoked_while_waiting(&db, &admin, "b", link.claim(&rid("b"), 1)).await;
    assert!(revoked(&claim.map(|_| ()), "b"), "claim");

    let taken = queue
        .take(
            TakeFilter {
                executor: Executor::Runner,
                runner: Some(rid("a")),
                kinds: None,
                limit: 1,
                retries: RetrySettings::default(),
            },
            Holder::Runner(rid("a")),
            LEASE,
        )
        .await
        .unwrap()
        .remove(0);
    let expires = || async {
        scalar::<SystemTime>(
            &admin,
            "SELECT lease_expires_at FROM mintswarm.jobs WHERE status = 'JOB_STATUS_LEASED'",
        )
        .await
    };
    let before = expires().await;
    let heartbeat = Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 1,
        workers_total: 2,
        held: vec![HeldAttempt {
            attempt_id: taken.fence.attempt.0.clone(),
            lease_epoch: taken.fence.lease_epoch.0,
            phase: "started".into(),
        }],
        ..Heartbeat::default()
    };
    let beat = revoked_while_waiting(&db, &admin, "a", link.heartbeat(&rid("a"), &heartbeat)).await;
    assert!(revoked(&beat.map(|_| ()), "a"), "heartbeat");
    assert_eq!(expires().await, before, "nothing was renewed");
}

#[tokio::test]
async fn a_revoked_runners_hello_is_refused_and_writes_nothing() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    assert!(registry.revoke_runner(&rid("a")).await.unwrap());
    let outcome = link_on(&db)
        .hello(&rid("a"), &hello("1"), &[], EPOCH)
        .await
        .expect("the hello is answered");
    assert_eq!(outcome, HelloOutcome::Revoked);
    let (instance, _, _, _, live) = presence_row(&admin, "a").await;
    assert_eq!(instance, None, "no presence was written");
    assert!(!live);
    assert_eq!(capability_rows(&admin, "a").await, 0);
}

#[tokio::test]
async fn a_revoked_runner_is_refused_on_an_open_stream() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    let link = link_on(&db);
    let accepted = link
        .hello(&rid("a"), &hello("1"), &[], EPOCH)
        .await
        .unwrap();
    assert!(
        matches!(accepted, HelloOutcome::Accepted { acked_seq: 0, .. }),
        "{accepted:?}"
    );
    assert!(presence_row(&admin, "a").await.4, "the runner is live");

    assert!(registry.revoke_runner(&rid("a")).await.unwrap());
    assert_eq!(
        runner_events(&admin, "a").await.last().map(String::as_str),
        Some(RUNNER_REVOKED)
    );
    let (instance, _, _, _, live) = presence_row(&admin, "a").await;
    assert_eq!(instance, None, "the revocation clears the instance");
    assert!(!live);
    assert!(
        !registry.revoke_runner(&rid("a")).await.unwrap(),
        "a second revocation changes nothing"
    );
    assert_eq!(
        runner_events(&admin, "a")
            .await
            .iter()
            .filter(|kind| *kind == RUNNER_REVOKED)
            .count(),
        1
    );
    assert!(matches!(
        registry.revoke_runner(&rid("nobody")).await,
        Err(RegistryError::UnknownRunner(_))
    ));
    assert_eq!(
        registry.runner_registration(&rid("a")).await.unwrap(),
        Some(RunnerRegistration {
            project: project(),
            revoked: true
        })
    );

    let claim = link.claim(&rid("a"), 1).await;
    assert!(revoked(&claim.map(|_| ()), "a"), "claim");
    let heartbeat = Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 2,
        workers_total: 2,
        ..Heartbeat::default()
    };
    let beat = link.heartbeat(&rid("a"), &heartbeat).await;
    assert!(revoked(&beat.map(|_| ()), "a"), "heartbeat");
    let ingest = link.ingest(&rid("a"), EPOCH, Vec::new()).await;
    assert!(revoked(&ingest.map(|_| ()), "a"), "ingest");
    let bytes = b"bytes";
    let put = link.put_blob(&rid("a"), &sha256_hex(bytes), bytes).await;
    assert!(revoked(&put, "a"), "put_blob");

    // The presence writes skip a revoked runner, so it never becomes live again.
    let queue = PgJobQueue::new(pool_on(&db));
    assert_eq!(
        queue
            .hello_presence(&rid("a"), &hello("1"), "i-1", LEASE)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        queue
            .heartbeat_presence(&rid("a"), &heartbeat, "i-1", LEASE)
            .await
            .unwrap(),
        None
    );
    assert!(!presence_row(&admin, "a").await.4);
    assert_eq!(
        link.hello(&rid("a"), &hello("1"), &[], EPOCH)
            .await
            .unwrap(),
        HelloOutcome::Revoked
    );
}

#[tokio::test]
async fn cleanup_keeps_a_revoked_runner() {
    let (db, registry, admin) = setup().await;
    register(&registry, "a").await;
    assert!(registry.revoke_runner(&rid("a")).await.unwrap());
    last_seen_ago(&admin, "a", 30.0 * DAY_SECONDS).await;
    assert_eq!(
        registry
            .prune_offline(RUNNER_OFFLINE_RETENTION)
            .await
            .unwrap(),
        0
    );
    assert_eq!(runners(&admin).await, ["a"]);
    assert_eq!(
        link_on(&db)
            .hello(&rid("a"), &hello("1"), &[], EPOCH)
            .await
            .unwrap(),
        HelloOutcome::Revoked
    );
    token(&registry, "token-again", 1).await;
    let again = registry
        .register(registration("a", "token-again", &[]))
        .await;
    assert!(
        matches!(&again, Err(RegistryError::RunnerExists(runner)) if runner.0 == "a"),
        "{again:?}"
    );
}
