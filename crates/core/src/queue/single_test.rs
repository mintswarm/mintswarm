//! The job queue's single statements and `renew_unless_revoked` under the answer limit: each
//! ends with [`PgJobQueueError::Unanswered`] at its limit against a server that never answers,
//! only a write may have happened, only `prune_attempts` takes the longer limit, and the
//! transaction of `renew_unless_revoked` waits for a runner's row only as long as its lock wait.
//!
//! Against the server that never answers, the queue has a lock wait of 100 ms and a margin of
//! 200 ms, so a statement limit of 300 ms, on the real timer. Through a relay every call has the
//! default limits, and the relay's signal ends the one wait that can have no answer.

use std::time::{Duration, Instant, SystemTime};

use mintswarm_domain::ids::{AttemptId, Fence, InteractionId, LeaseEpoch, RunnerId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, Holder, JobFence, JobQueue, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::{Heartbeat, Hello};
use tokio_postgres::{Client, NoTls};

use super::{LOCK_IDLE_DEFAULT, PgJobQueue, PgJobQueueError, Unanswered, sql};
use crate::executor::RepeatingJob;
use crate::migrations;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};

/// The lock wait of the queues against the server that never answers.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Their statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// Their longer limit, for `prune_attempts`.
const LONG_LIMIT: Duration = Duration::from_secs(1);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The project of the registered runner.
const PROJECT: &str = "single";

/// The registered runner.
const RUNNER: &str = "single-runner";

/// A retention whose whole seconds, as the eight big-endian bytes `prune_attempts` binds, hold
/// [`PRUNE_TRIGGER`] as text: `00 00 00 'Z' 'q' '7' '#' 'k'`, within the store's longest delay.
const PRUNE_RETENTION: Duration = Duration::from_secs(u64::from_be_bytes(*b"\0\0\0Zq7#k"));

/// The text of [`PRUNE_RETENTION`]'s bound bytes.
const PRUNE_TRIGGER: &str = "Zq7#k";

/// One of the calls this change puts under the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Expire,
    Assign,
    NextPlaneDue,
    Renew,
    RenewHeld,
    RenewUnlessRevoked,
    Interaction,
    PlaneTime,
    SchemaReady,
    PruneAttempts,
    HelloPresence,
    HeartbeatPresence,
    RunnerPresence,
}

impl Call {
    const ALL: [Self; 13] = [
        Self::Expire,
        Self::Assign,
        Self::NextPlaneDue,
        Self::Renew,
        Self::RenewHeld,
        Self::RenewUnlessRevoked,
        Self::Interaction,
        Self::PlaneTime,
        Self::SchemaReady,
        Self::PruneAttempts,
        Self::HelloPresence,
        Self::HeartbeatPresence,
        Self::RunnerPresence,
    ];

    /// Whether the call only reads: its missing answer committed nothing.
    fn reads(self) -> bool {
        matches!(
            self,
            Self::Expire
                | Self::Assign
                | Self::NextPlaneDue
                | Self::Interaction
                | Self::PlaneTime
                | Self::SchemaReady
                | Self::RunnerPresence
        )
    }

    /// Its limit against the server that never answers.
    fn limit(self) -> Duration {
        if self == Self::PruneAttempts {
            LONG_LIMIT
        } else {
            STATEMENT_LIMIT
        }
    }
}

/// A fence of attempt `attempt`.
fn fence(attempt: &str) -> Fence {
    Fence {
        attempt: AttemptId(attempt.to_owned()),
        lease_epoch: LeaseEpoch(1),
    }
}

/// Makes `call` on `queue`, with the trigger values the relay tests go silent on.
async fn call(queue: &PgJobQueue, call: Call) -> Result<(), PgJobQueueError> {
    let runner = RunnerId(RUNNER.to_owned());
    let lease = Duration::from_secs(60);
    let liveness = Duration::from_secs(60);
    match call {
        Call::Expire => queue.expire(RetrySettings::default()).await.map(drop),
        Call::Assign => queue
            .assign(AssignSettings {
                assignment_timeout: Duration::from_secs(60),
                liveness,
                retries: RetrySettings::default(),
                affinity_grace: AffinityGraces::default(),
            })
            .await
            .map(drop),
        Call::NextPlaneDue => queue
            .next_plane_due(
                &[Kind::Job(JobKind::PruneAttempts)],
                &RetrySettings::default(),
            )
            .await
            .map(drop),
        Call::Renew => queue
            .renew(vec![fence("renew-trigger")], lease)
            .await
            .map(drop),
        Call::RenewHeld => queue
            .renew_held(
                Holder::Plane("held-trigger".to_owned()),
                Vec::<JobFence>::new(),
                lease,
            )
            .await
            .map(drop),
        Call::RenewUnlessRevoked => queue
            .renew_unless_revoked(&runner, vec![fence("revocable")], lease)
            .await
            .map(drop),
        Call::Interaction => queue
            .interaction(&InteractionId(uuid::Uuid::nil().to_string()))
            .await
            .map(drop),
        Call::PlaneTime => queue.plane_time().await.map(drop),
        Call::SchemaReady => queue.schema_ready().await,
        Call::PruneAttempts => queue.prune_attempts(PRUNE_RETENTION).await.map(drop),
        Call::HelloPresence => queue
            .hello_presence(
                &RunnerId("hello-trigger".to_owned()),
                &Hello::default(),
                "instance",
                liveness,
            )
            .await
            .map(drop),
        Call::HeartbeatPresence => queue
            .heartbeat_presence(
                &RunnerId("heartbeat-trigger".to_owned()),
                &Heartbeat::default(),
                "instance",
                liveness,
            )
            .await
            .map(drop),
        Call::RunnerPresence => queue.runner_presence(&runner).await.map(drop),
    }
}

/// A queue against `server` with the short limits: the statement limit of 300 ms, and the
/// longer limit of 1 s.
fn short_queue(config: &tokio_postgres::Config) -> PgJobQueue {
    PgJobQueue::new(pool(config))
        .with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT)
        .with_long_answer_limit(LONG_LIMIT)
}

/// Makes `which` against a server that never answers, and checks that it ends unanswered within
/// its limit and its slack. Gives how long it took.
async fn unanswered(which: Call) -> Duration {
    let server = silent_server(GREETING).await;
    let queue = short_queue(server.config());
    let sent = Instant::now();
    let ended = bounded(call(&queue, which)).await;
    let took = sent.elapsed();
    let Err(PgJobQueueError::Unanswered(error)) = ended else {
        panic!("{which:?}: {ended:?}");
    };
    assert!(
        matches!(error, Unanswered::Statement(_)),
        "{which:?}: {error:?}"
    );
    if which.reads() {
        assert!(!error.may_have_committed(), "{which:?}");
    }
    assert!(took >= which.limit(), "{which:?}: {took:?}");
    assert!(took <= which.limit() + SLACK, "{which:?}: {took:?}");
    assert_eq!(queue.pool().status().size, 0, "{which:?}");
    took
}

macro_rules! unanswered_at_the_limit {
    ($($name:ident: $call:expr;)*) => {
        $(
            #[tokio::test]
            async fn $name() {
                unanswered($call).await;
            }
        )*
    };
}

unanswered_at_the_limit! {
    an_unanswered_expiry_probe_ends_at_the_limit: Call::Expire;
    an_unanswered_assign_probe_ends_at_the_limit: Call::Assign;
    an_unanswered_next_plane_due_ends_at_the_limit: Call::NextPlaneDue;
    an_unanswered_renew_ends_at_the_limit: Call::Renew;
    an_unanswered_renew_held_ends_at_the_limit: Call::RenewHeld;
    an_unanswered_renew_unless_revoked_ends_at_the_limit: Call::RenewUnlessRevoked;
    an_unanswered_interaction_ends_at_the_limit: Call::Interaction;
    an_unanswered_plane_time_ends_at_the_limit: Call::PlaneTime;
    an_unanswered_schema_ready_ends_at_the_limit: Call::SchemaReady;
    an_unanswered_prune_ends_at_the_longer_limit: Call::PruneAttempts;
    an_unanswered_hello_presence_ends_at_the_limit: Call::HelloPresence;
    an_unanswered_heartbeat_presence_ends_at_the_limit: Call::HeartbeatPresence;
    an_unanswered_runner_presence_ends_at_the_limit: Call::RunnerPresence;
}

#[tokio::test]
async fn only_the_prune_takes_the_longer_limit() {
    for which in Call::ALL {
        let took = unanswered(which).await;
        if which == Call::PruneAttempts {
            assert!(took >= LONG_LIMIT, "{which:?}: {took:?}");
        } else {
            assert!(took < LONG_LIMIT, "{which:?}: {took:?}");
        }
    }
}

/// A migrated database and a connection to it that no relay stands before.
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
    (db, admin)
}

#[tokio::test]
async fn an_unanswered_write_may_have_happened() {
    for (which, arming, trigger) in [
        (Call::Renew, sql::RENEW, "renew-trigger"),
        (Call::RenewHeld, sql::RENEW_HELD, "held-trigger"),
        (Call::RenewUnlessRevoked, sql::SHARE_RUNNER, sql::COMMIT),
        (Call::HelloPresence, sql::PRESENCE_HELLO, "hello-trigger"),
        (
            Call::HeartbeatPresence,
            sql::PRESENCE_HEARTBEAT,
            "heartbeat-trigger",
        ),
        (Call::PruneAttempts, sql::PRUNE_ATTEMPTS, PRUNE_TRIGGER),
    ] {
        let (db, _) = setup().await;
        let relay = Relay::start(db.config(), arming, trigger, Last::Passed).await;
        let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
        let ended = bounded(call(&queue, which)).await;
        let Err(PgJobQueueError::Unanswered(error)) = ended else {
            panic!("{which:?}: {ended:?}");
        };
        assert!(error.may_have_committed(), "{which:?}: {error:?}");
        assert_eq!(queue.pool().status().size, 0, "{which:?}");
    }
}

/// Registers [`RUNNER`] in [`PROJECT`].
async fn register(admin: &Client) {
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1); \
             INSERT INTO mintswarm.runners (runner_id, project_id, state, public_key) \
             VALUES ('{RUNNER}', '{PROJECT}', 'online', decode(repeat('ab', 32), 'hex'))"
        ))
        .await
        .expect("the runner is registered");
}

#[tokio::test]
async fn a_long_wait_for_the_runners_row_is_the_retryable_lock_error() {
    let (db, mut admin) = setup().await;
    register(&admin).await;
    let queue = PgJobQueue::new(pool(db.config())).with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT);
    let held = admin.transaction().await.expect("a transaction begins");
    held.execute(
        "SELECT 1 FROM mintswarm.runners WHERE runner_id = $1 FOR UPDATE",
        &[&RUNNER],
    )
    .await
    .expect("the row is locked");
    let sent = Instant::now();
    let renewed = bounded(queue.renew_unless_revoked(
        &RunnerId(RUNNER.to_owned()),
        vec![fence("locked-out")],
        Duration::from_secs(60),
    ))
    .await;
    let took = sent.elapsed();
    let Err(error) = renewed else {
        panic!("{renewed:?}");
    };
    assert!(matches!(error, PgJobQueueError::Lock(_)), "{error:?}");
    assert!(error.is_retryable());
    assert!(took < Duration::from_secs(5), "{took:?}");
    let status = queue.pool().status();
    assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    held.rollback().await.expect("the row is unlocked");
}

/// When the lease of attempt `attempt` expires.
async fn lease_expiry(admin: &Client, attempt: &str) -> SystemTime {
    admin
        .query_one(
            "SELECT lease_expires_at FROM mintswarm.jobs WHERE lease_attempt = $1",
            &[&attempt],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn a_revoked_runner_renews_nothing_and_returns_its_connection() {
    let (db, admin) = setup().await;
    register(&admin).await;
    admin
        .execute(
            "UPDATE mintswarm.runners SET revoked_at = now() WHERE runner_id = $1",
            &[&RUNNER],
        )
        .await
        .expect("the runner is revoked");
    let direct = PgJobQueue::new(pool(db.config()));
    direct
        .insert(vec![RepeatingJob::prune_attempts().new_job()], Vec::new())
        .await
        .expect("the job is planned");
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: None,
        limit: 1,
        retries: RetrySettings::default(),
    };
    let taken = direct
        .take(
            filter,
            Holder::Plane("holder".to_owned()),
            Duration::from_secs(60),
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1);
    let attempt = &taken[0].fence.attempt.0;
    let before = lease_expiry(&admin, attempt).await;
    let queue = PgJobQueue::new(pool(db.config()));
    let renewed = bounded(queue.renew_unless_revoked(
        &RunnerId(RUNNER.to_owned()),
        vec![taken[0].fence.clone()],
        Duration::from_secs(600),
    ))
    .await;
    assert!(matches!(renewed, Ok(None)), "{renewed:?}");
    assert_eq!(lease_expiry(&admin, attempt).await, before);
    let status = queue.pool().status();
    assert_eq!((status.size, status.available), (1, 1), "{status:?}");
}
