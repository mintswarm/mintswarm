//! The registry's calls under the answer limit: each ends with [`RegistryError::Unanswered`] at
//! its limit against a server that never answers, only `prune_offline` takes the longer limit,
//! an unanswered commit may have happened, a long wait for a runner's row is the server's lock
//! error, an ordinary refusal writes nothing and returns its connection, and a call dropped
//! while it waits for a row closes its connection.
//!
//! Against the server that never answers, the registry has a lock wait of 100 ms and a margin
//! of 200 ms, so a statement limit of 300 ms, and a longer limit of 1 s, on the real timer.
//! Through a relay it has the default limits, and the relay's signal ends the one wait that can
//! have no answer.

use std::time::{Duration, Instant};

use mintswarm_domain::ids::{ProjectId, RunnerId};
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::runner::v1::Hello;
use serde_json::json;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

use super::{INSERT_RUNNER, PgRegistry, RECORD_CAPABILITIES, Registration, RegistryError, TokenId};
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds, PgJobQueue};
use crate::runner_link::{LinkSettings, RunnerLink, RunnerLinkError};
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};

/// The lock wait against the server that never answers, and of the held-row tests.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// The statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// The longer limit, for `prune_offline`.
const LONG_LIMIT: Duration = Duration::from_secs(1);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The project every runner here registers to.
const PROJECT: &str = "p";

/// The project's repository remote.
const REMOTE: &str = "https://github.com/owner/repo";

/// Every public call of the registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    CreateToken,
    RevokeToken,
    Register,
    CheckRemotes,
    RunnerRegistration,
    RevokeRunner,
    RecordCapabilities,
    PruneOffline,
}

impl Call {
    const ALL: [Self; 8] = [
        Self::CreateToken,
        Self::RevokeToken,
        Self::Register,
        Self::CheckRemotes,
        Self::RunnerRegistration,
        Self::RevokeRunner,
        Self::RecordCapabilities,
        Self::PruneOffline,
    ];

    /// Whether its missing answer may have committed against a server that never answers: only
    /// a single write's. A transaction's missing answer is its `BEGIN`'s.
    fn single_write(self) -> bool {
        matches!(self, Self::CreateToken | Self::RevokeToken)
    }

    /// Its limit against the server that never answers.
    fn limit(self) -> Duration {
        if self == Self::PruneOffline {
            LONG_LIMIT
        } else {
            STATEMENT_LIMIT
        }
    }
}

fn project() -> ProjectId {
    ProjectId(PROJECT.into())
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

/// The registration of `runner` with `token`, listing `remotes`.
fn registration(runner: &str, token: &str, remotes: &[&str]) -> Registration {
    Registration {
        runner: rid(runner),
        token: token.to_owned(),
        public_key: vec![7; 32],
        host: "host".to_owned(),
        protocol_minor: 0,
        remotes: remotes.iter().map(|remote| (*remote).to_owned()).collect(),
    }
}

/// Makes `call` on `registry`.
async fn call(registry: &PgRegistry, call: Call) -> Result<(), RegistryError> {
    let runner = rid("r");
    match call {
        Call::CreateToken => registry
            .create_token(&project(), "t", Duration::from_secs(60), 1, &[])
            .await
            .map(drop),
        Call::RevokeToken => registry.revoke_token(TokenId(1)).await.map(drop),
        Call::Register => registry
            .register(registration("r", "t", &[]))
            .await
            .map(drop),
        Call::CheckRemotes => registry.check_remotes(&runner, &[]).await.map(drop),
        Call::RunnerRegistration => registry.runner_registration(&runner).await.map(drop),
        Call::RevokeRunner => registry.revoke_runner(&runner).await.map(drop),
        Call::RecordCapabilities => registry
            .record_capabilities(&runner, &json!({}))
            .await
            .map(drop),
        Call::PruneOffline => registry
            .prune_offline(Duration::from_secs(60))
            .await
            .map(drop),
    }
}

#[tokio::test]
async fn every_call_ends_unanswered_at_its_limit() {
    for which in Call::ALL {
        let server = silent_server(GREETING).await;
        let bounds = LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT)
            .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT)
            .with_long_answer_limit(LONG_LIMIT);
        let registry = PgRegistry::new(pool(server.config())).with_bounds(bounds);
        let sent = Instant::now();
        let ended = bounded(call(&registry, which)).await;
        let took = sent.elapsed();
        let error = match ended {
            Err(error @ RegistryError::Unanswered(_)) => error,
            ended => panic!("{which:?}: {ended:?}"),
        };
        assert_eq!(
            error.may_have_committed(),
            which.single_write(),
            "{which:?}: {error:?}"
        );
        assert!(took >= which.limit(), "{which:?}: {took:?}");
        assert!(took <= which.limit() + SLACK, "{which:?}: {took:?}");
        if which != Call::PruneOffline {
            assert!(took < LONG_LIMIT, "{which:?}: {took:?}");
        }
        assert_eq!(registry.pool.status().size, 0, "{which:?}");
    }
}

/// A migrated database with project [`PROJECT`], whose repository is [`REMOTE`]'s, and a
/// connection to it that no relay stands before.
async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1); \
             INSERT INTO mintswarm.project_repositories (project_id, repo_key, host, repository) \
             VALUES ('{PROJECT}', 'main', 'github', 'Owner/Repo')"
        ))
        .await
        .expect("the project is stored");
    (db, admin)
}

/// A registry straight on `db`, under `bounds`.
fn direct(db: &TestDatabase, bounds: LockBounds) -> PgRegistry {
    PgRegistry::new(pool(db.config())).with_bounds(bounds)
}

/// Stores a token `token` for [`PROJECT`] usable `uses` times.
async fn token(registry: &PgRegistry, token: &str, uses: u32) {
    registry
        .create_token(&project(), token, Duration::from_secs(3600), uses, &[])
        .await
        .expect("the token is stored");
}

#[tokio::test]
async fn an_unanswered_commit_of_a_registration_may_have_happened() {
    let (db, _admin) = setup().await;
    let setup = direct(&db, LockBounds::default());
    token(&setup, "twice", 2).await;
    let relay = Relay::start(db.config(), INSERT_RUNNER, "COMMIT", Last::Passed).await;
    let registry = PgRegistry::new(pool(relay.config()))
        .with_bounds(LockBounds::default().with_silence(relay.silence()));
    let ended = bounded(registry.register(registration("blind", "twice", &[REMOTE]))).await;
    let error = match ended {
        Err(error @ RegistryError::Unanswered(_)) => error,
        ended => panic!("{ended:?}"),
    };
    assert!(error.may_have_committed(), "{error:?}");
    assert_eq!(registry.pool.status().size, 0);
    // The commit happened, so a blind second try finds the runner registered.
    let again = setup
        .register(registration("blind", "twice", &[REMOTE]))
        .await;
    assert!(
        matches!(&again, Err(RegistryError::RunnerExists(runner)) if runner.0 == "blind"),
        "{again:?}"
    );
}

#[tokio::test]
async fn an_unanswered_commit_of_capabilities_may_have_happened_through_hello() {
    let (db, _admin) = setup().await;
    let setup = direct(&db, LockBounds::default());
    token(&setup, "once", 1).await;
    setup
        .register(registration("hello", "once", &[]))
        .await
        .expect("the runner registers");
    let relay = Relay::start(db.config(), RECORD_CAPABILITIES, "COMMIT", Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let link = RunnerLink::start(
        queue.clone(),
        db.config().clone(),
        "instance",
        LinkSettings {
            lease: Duration::from_secs(60),
            claim_wait: Duration::from_secs(1),
            poll: Duration::from_millis(100),
        },
        RetrySettings::default(),
        |_| {},
    );
    let hello = Hello::default();
    let answered = bounded(link.hello(&rid("hello"), &hello, &[], "epoch")).await;
    let error = match answered {
        Err(error @ RunnerLinkError::Registry(RegistryError::Unanswered(_))) => error,
        answered => panic!("{answered:?}"),
    };
    assert!(error.may_have_committed(), "{error:?}");
    assert_eq!(queue.pool().status().size, 0);
}

/// Locks the row of runner `runner` in a transaction of `admin`, which the caller ends.
async fn hold_row<'a>(admin: &'a mut Client, runner: &str) -> tokio_postgres::Transaction<'a> {
    let held = admin.transaction().await.expect("a transaction begins");
    held.execute(
        "SELECT 1 FROM mintswarm.runners WHERE runner_id = $1 FOR UPDATE",
        &[&runner],
    )
    .await
    .expect("the row is locked");
    held
}

#[tokio::test]
async fn a_long_wait_for_the_runners_row_is_the_servers_lock_error() {
    let (db, mut admin) = setup().await;
    let setup = direct(&db, LockBounds::default());
    token(&setup, "once", 1).await;
    setup
        .register(registration("held", "once", &[]))
        .await
        .expect("the runner registers");
    let registry = direct(&db, LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT));
    let held = hold_row(&mut admin, "held").await;
    for revoke in [true, false] {
        let sent = Instant::now();
        let ended = if revoke {
            bounded(registry.revoke_runner(&rid("held"))).await
        } else {
            bounded(registry.record_capabilities(&rid("held"), &json!({ "a": 1 }))).await
        };
        let took = sent.elapsed();
        let Err(RegistryError::Query(error)) = &ended else {
            panic!("revoke {revoke}: {ended:?}");
        };
        assert_eq!(
            error.code(),
            Some(&SqlState::LOCK_NOT_AVAILABLE),
            "revoke {revoke}"
        );
        assert!(took < Duration::from_secs(5), "revoke {revoke}: {took:?}");
        let status = registry.pool.status();
        assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    }
    held.rollback().await.expect("the row is unlocked");
}

#[tokio::test]
async fn a_revocation_dropped_while_it_waits_for_the_row_closes_its_connection() {
    let (db, mut admin) = setup().await;
    let setup = direct(&db, LockBounds::default());
    token(&setup, "once", 1).await;
    setup
        .register(registration("held", "once", &[]))
        .await
        .expect("the runner registers");
    let registry = direct(&db, LockBounds::default());
    let held = hold_row(&mut admin, "held").await;
    let dropped = tokio::time::timeout(
        Duration::from_millis(300),
        registry.revoke_runner(&rid("held")),
    )
    .await;
    assert!(dropped.is_err(), "the revocation waits on the row");
    assert_eq!(registry.pool.status().size, 0);
    held.rollback().await.expect("the row is unlocked");
}

/// What the registry has written: runners, capability rows, token uses and job log rows.
async fn written(admin: &Client) -> Vec<i64> {
    let mut counts = Vec::new();
    for sql in [
        "SELECT count(*) FROM mintswarm.runners",
        "SELECT count(*) FROM mintswarm.runner_capabilities",
        "SELECT coalesce(sum(uses), 0)::bigint FROM mintswarm.registration_tokens",
        "SELECT count(*) FROM mintswarm.runners WHERE revoked_at IS NOT NULL",
        "SELECT count(*) FROM mintswarm.job_log",
    ] {
        counts.push(
            admin
                .query_one(sql, &[])
                .await
                .expect("the test database answers")
                .get(0),
        );
    }
    counts
}

#[tokio::test]
async fn an_ordinary_refusal_writes_nothing_and_returns_its_connection() {
    let (db, admin) = setup().await;
    let setup = direct(&db, LockBounds::default());
    token(&setup, "spare", 5).await;
    for runner in ["kept", "gone"] {
        setup
            .register(registration(runner, "spare", &[REMOTE]))
            .await
            .expect("the runner registers");
    }
    setup
        .record_capabilities(&rid("kept"), &json!({ "a": 1 }))
        .await
        .expect("the capabilities are recorded");
    setup
        .revoke_runner(&rid("gone"))
        .await
        .expect("the runner is revoked");
    let registry = direct(&db, LockBounds::default());
    let before = written(&admin).await;
    let check = async |what: &str, ended: Result<(), RegistryError>| {
        assert!(ended.is_err(), "{what}: {ended:?}");
        assert!(
            !matches!(
                ended,
                Err(RegistryError::Query(_) | RegistryError::Unanswered(_))
            ),
            "{what}: {ended:?}"
        );
        assert_eq!(written(&admin).await, before, "{what}");
        let status = registry.pool.status();
        assert_eq!(
            (status.size, status.available),
            (1, 1),
            "{what}: {status:?}"
        );
    };
    let other = ["https://github.com/other/thing"];
    let ended = registry.register(registration("new", "unknown", &[])).await;
    check("unknown token", ended.map(drop)).await;
    let ended = registry.register(registration("kept", "spare", &[])).await;
    check("taken id", ended.map(drop)).await;
    let ended = registry
        .register(registration("new", "spare", &other))
        .await;
    check("remote mismatch", ended.map(drop)).await;
    let ended = registry.revoke_runner(&rid("none")).await;
    check("revoke unknown", ended.map(drop)).await;
    let ended = registry.record_capabilities(&rid("none"), &json!({})).await;
    check("capabilities of an unknown runner", ended.map(drop)).await;
    let ended = registry.record_capabilities(&rid("gone"), &json!({})).await;
    check("capabilities of a revoked runner", ended.map(drop)).await;
    // A write that changes nothing gives false, which `check` reads as a refusal.
    let unchanged = registry
        .record_capabilities(&rid("kept"), &json!({ "a": 1 }))
        .await;
    assert!(matches!(unchanged, Ok(false)), "{unchanged:?}");
    let refused = Err(RegistryError::OutOfRange("nothing recorded"));
    check("unchanged capabilities", refused).await;
    let again = registry.revoke_runner(&rid("gone")).await;
    assert!(matches!(again, Ok(false)), "{again:?}");
    let refused = Err(RegistryError::OutOfRange("nothing revoked"));
    check("revoked already", refused).await;
}
