//! Runner directive feeds, receipts and the delivery read on a real database: a Cancel reaches an
//! in-process fake runner that claimed its attempt with no heartbeat, a new feed yields every
//! unsettled directive once, a directive issued through one link reaches a feed of another, the
//! poll feeds a directive when no notification comes, a directive reads as delivered only once
//! settled, a receipt settles its directive once, and a memory removal directive is stored and fed
//! back whole. Every test runs on a database of its own.

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_domain::ids::{DirectiveId, IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    Directive, DirectiveDisposition, DirectiveReceipt, Harness, Hello, MemoryStoreTarget,
    ProbeResult, RunnerMode, StepKind, directive, probe_result,
};
use serde_json::json;
use tokio_postgres::{Client, Config, NoTls};

use super::{
    ClaimAnswer, LinkReport, LinkSettings, RunnerDirectiveFeed, RunnerLink, RunnerLinkError,
};
use crate::migrations;
use crate::queue::{PgJobQueue, PgJobQueueError, RunnerDirectiveDelivery, RunnerReceiptSettled};
use crate::registry::PgRegistry;
use crate::testing::pg::{self, TestDatabase};
use crate::testing::registry::register_runner;
use crate::tracker::sources::ResolvedSources;

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const OTHER: &str = "s";
const EPOCH: &str = "epoch-1";
const LEASE: Duration = Duration::from_secs(60);
/// A short poll, for the tests that wait for a directive that must not come.
const POLL: Duration = Duration::from_millis(200);
/// A poll so long that only a notification can wake a feed within a test's deadline.
const LONG_POLL: Duration = Duration::from_secs(60);
/// The bound on a wait for a directive that must come.
const DEADLINE: Duration = Duration::from_secs(5);

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A migrated database holding [`PROJECT`] with the registered runners [`RUNNER`] and [`OTHER`],
/// the queue on it and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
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
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    let queue = PgJobQueue::new(pool_on(&db));
    for name in [RUNNER, OTHER] {
        register_runner(queue.pool(), &ProjectId(PROJECT.to_owned()), &rid(name))
            .await
            .expect("the runner registers");
    }
    (db, queue, admin)
}

/// A link on `queue` listening on the database of `listen`, polling every `poll`, with every
/// report given to `report`.
fn link_with(
    queue: &PgJobQueue,
    listen: Config,
    poll: Duration,
    report: impl Fn(&LinkReport<'_>) + Send + Sync + 'static,
) -> RunnerLink {
    RunnerLink::start(
        queue.clone(),
        listen,
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: Duration::from_millis(100),
            poll,
        },
        RetrySettings::default(),
        report,
    )
    .with_sources(
        [(ProjectId(PROJECT.into()), Ok(ResolvedSources::default()))]
            .into_iter()
            .collect(),
    )
}

fn link_on(db: &TestDatabase, queue: &PgJobQueue, poll: Duration) -> RunnerLink {
    link_with(queue, db.config().clone(), poll, |_| {})
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.to_owned())
}

fn runner() -> RunnerId {
    rid(RUNNER)
}

/// The `Hello` of a worker runner that runs `gates` steps.
fn hello() -> Hello {
    Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![Harness {
            id: "claude".into(),
            version: "2.0".into(),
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

/// Issues `kind` to `runner` through `queue` in a locked transaction of its own, and commits.
async fn issue_to(queue: &PgJobQueue, runner: &RunnerId, kind: directive::Kind) -> DirectiveId {
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let issued = PgJobQueue::issue_runner_directive_in(&tx, runner, kind).await;
    tx.finish(issued).await.expect("the directive is issued")
}

async fn issue(queue: &PgJobQueue, kind: directive::Kind) -> DirectiveId {
    issue_to(queue, &runner(), kind).await
}

fn drain() -> directive::Kind {
    directive::Kind::Drain(directive::Drain { deadline: None })
}

fn upgrade(minor: u32) -> directive::Kind {
    directive::Kind::Upgrade(directive::UpgradeRequired {
        min_protocol_minor: minor,
        detail: "upgrade".to_owned(),
    })
}

fn cancel(attempt: &str, epoch: u64) -> directive::Kind {
    directive::Kind::Cancel(directive::Cancel {
        attempt_id: attempt.to_owned(),
        lease_epoch: epoch,
    })
}

async fn feed(link: &RunnerLink) -> RunnerDirectiveFeed {
    link.directive_feed(&runner())
        .await
        .expect("the runner is admitted")
}

/// The next directive of `feed`, or `None` when none comes within `wait`.
async fn next_within(feed: &mut RunnerDirectiveFeed, wait: Duration) -> Option<Directive> {
    tokio::time::timeout(wait, feed.next())
        .await
        .ok()
        .map(|next| next.expect("the feed reads"))
}

fn receipt(id: &DirectiveId, disposition: DirectiveDisposition) -> DirectiveReceipt {
    DirectiveReceipt {
        directive_id: id.0.clone(),
        disposition: disposition.into(),
        detail: String::new(),
    }
}

async fn settle(
    link: &RunnerLink,
    id: &DirectiveId,
    disposition: DirectiveDisposition,
) -> RunnerReceiptSettled {
    link.settle_directive(&runner(), &receipt(id, disposition))
        .await
        .expect("the receipt is answered")
}

async fn delivery(link: &RunnerLink, id: &DirectiveId) -> Option<RunnerDirectiveDelivery> {
    link.directive_delivery(&runner(), id)
        .await
        .expect("the delivery is read")
}

/// The stored settlement of directive `id`: when it settled and with which disposition.
async fn settlement(admin: &Client, id: &DirectiveId) -> (Option<SystemTime>, Option<String>) {
    let row = admin
        .query_one(
            "SELECT settled_at, disposition FROM mintswarm.directives \
             WHERE directive_id = $1::text::uuid",
            &[&id.0],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
}

/// A runner `gates` job assigned to [`RUNNER`], with the work a claim gives in its payload.
async fn assigned_job(queue: &PgJobQueue, admin: &Client) -> JobId {
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(1),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Gates),
        executor: Executor::Runner,
        requirements: json!({"work": {"kind": "step", "step": "gates"}, "harness": "claude"}),
        payload: json!({"work": {"kind": "step", "job": {
            "step": "gates", "base": "a".repeat(40), "head": null, "inputs": []}}}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let id = queue
        .insert(vec![job], vec![])
        .await
        .expect("the job is inserted")
        .remove(0);
    let key: i64 = id.0.parse().expect("a stored id is a decimal");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() WHERE id = $1",
            &[&key, &RUNNER],
        )
        .await
        .expect("the job is assigned");
    id
}

/// The job's stored lease expiry.
async fn lease_expiry(admin: &Client, job: &JobId) -> Option<SystemTime> {
    let key: i64 = job.0.parse().expect("a stored id is a decimal");
    admin
        .query_one(
            "SELECT lease_expires_at FROM mintswarm.jobs WHERE id = $1",
            &[&key],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// AC2: an in-process fake runner says hello and claims its assigned job; a Cancel the plane
/// issues for that attempt reaches the runner's feed with no heartbeat in between, long before
/// the poll would wake it.
#[tokio::test]
async fn a_cancel_reaches_the_fake_runner_that_claimed_the_attempt_without_a_heartbeat() {
    let (db, queue, admin) = setup().await;
    let link = link_on(&db, &queue, LONG_POLL);
    let job = assigned_job(&queue, &admin).await;
    // The fake runner: hello, claim, then only its feed.
    link.hello(&runner(), &hello(), &[], EPOCH)
        .await
        .expect("the hello is answered");
    let ClaimAnswer::Assignments(mut assignments) = link
        .claim(&runner(), 1)
        .await
        .expect("the claim is answered")
    else {
        panic!("the runner takes its assigned job");
    };
    assert_eq!(assignments.len(), 1);
    let assignment = assignments.remove(0);
    let Some(Work::Step(step)) = assignment.work else {
        panic!("the job is a step job");
    };
    let epoch = assignment.lease.expect("the assignment has a lease").epoch;
    let expiry = lease_expiry(&admin, &job).await;
    let mut feed = feed(&link).await;
    let waiting = tokio::spawn(async move {
        let fed = feed.next().await.expect("the feed reads");
        (fed, Instant::now())
    });
    // The feed has read nothing and waits on its 60 s poll or a notification.
    tokio::time::sleep(POLL).await;
    let kind = cancel(&step.attempt_id, epoch);
    let issued = issue(&queue, kind.clone()).await;
    let committed = Instant::now();
    let (fed, at) = tokio::time::timeout(DEADLINE, waiting)
        .await
        .expect("the Cancel is fed within 5 s")
        .expect("the feed task ends");
    assert!(at.duration_since(committed) < DEADLINE);
    assert_eq!(fed.directive_id, issued.0);
    assert_eq!(fed.kind, Some(kind));
    // No heartbeat renewed the lease.
    assert_eq!(lease_expiry(&admin, &job).await, expiry);
}

/// A `ProposeMemoryRemoval` directive, which carries no fence, is stored under its kind's name
/// and fed back whole.
#[tokio::test]
async fn a_memory_removal_directive_is_stored_and_fed_whole() {
    let (db, queue, admin) = setup().await;
    let link = link_on(&db, &queue, POLL);
    let kind = directive::Kind::ProposeMemoryRemoval(directive::ProposeMemoryRemoval {
        store: Some(MemoryStoreTarget {}),
        path: "stage/implement/leak.md".to_owned(),
        text_sha256: "ab".repeat(32),
        record_id: "0194c1a2-0000-7000-8000-000000000001".to_owned(),
    });
    let id = issue(&queue, kind.clone()).await;
    let row = admin
        .query_one(
            "SELECT kind, attempt FROM mintswarm.directives WHERE directive_id = $1::text::uuid",
            &[&id.0],
        )
        .await
        .expect("the directive is stored");
    assert_eq!(row.get::<_, String>(0), "propose_memory_removal");
    assert_eq!(row.get::<_, Option<String>>(1), None);
    let mut feed = feed(&link).await;
    let fed = next_within(&mut feed, DEADLINE)
        .await
        .expect("the directive is fed");
    assert_eq!(
        fed,
        Directive {
            directive_id: id.0,
            kind: Some(kind),
        }
    );
}

/// AC4: a feed opened after directives were issued yields every unsettled one, in issue order,
/// once; a second feed yields them all once more.
#[tokio::test]
async fn a_new_feed_yields_every_unsettled_directive_once() {
    let (db, queue, _admin) = setup().await;
    let link = link_on(&db, &queue, POLL);
    let mut issued = Vec::new();
    for minor in 1..=3 {
        issued.push(issue(&queue, upgrade(minor)).await);
    }
    for _ in 0..2 {
        let mut feed = feed(&link).await;
        let mut fed = Vec::new();
        for _ in 0..3 {
            let directive = next_within(&mut feed, DEADLINE)
                .await
                .expect("an unsettled directive is fed");
            fed.push(DirectiveId(directive.directive_id));
        }
        assert_eq!(fed, issued);
        assert_eq!(next_within(&mut feed, POLL * 3).await, None);
    }
}

/// AC5: a directive issued through one link's queue reaches a feed of another link, with a pool
/// and a listener of its own, on the same database, before its poll could.
#[tokio::test]
async fn a_directive_issued_on_one_instance_reaches_a_feed_on_another() {
    let (db, queue_a, _admin) = setup().await;
    let _link_a = link_on(&db, &queue_a, LONG_POLL);
    let queue_b = PgJobQueue::new(pool_on(&db));
    let link_b = link_on(&db, &queue_b, LONG_POLL);
    let mut feed = feed(&link_b).await;
    let waiting = tokio::spawn(async move { feed.next().await.expect("the feed reads") });
    tokio::time::sleep(POLL).await;
    let issued = issue(&queue_a, drain()).await;
    let fed = tokio::time::timeout(DEADLINE, waiting)
        .await
        .expect("the directive is fed within 5 s")
        .expect("the feed task ends");
    assert_eq!(fed.directive_id, issued.0);
}

/// AC6: with a listener that never connects, so no notification ever comes, the poll feeds a
/// pending directive within one poll of its commit, and the link reports the failed listener.
#[tokio::test]
async fn the_poll_feeds_a_directive_when_notifications_are_lost() {
    /// The poll: the only wake-up the feed gets.
    const ONE_POLL: Duration = Duration::from_secs(1);
    /// The time a reread and the `sent_at` stamp may take beyond the poll.
    const MARGIN: Duration = Duration::from_millis(500);
    let (_db, queue, _admin) = setup().await;
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("a port is free")
        .local_addr()
        .expect("the port is known")
        .port();
    let mut nowhere = Config::new();
    nowhere
        .host("127.0.0.1")
        .port(port)
        .user("nobody")
        .dbname("nothing")
        .connect_timeout(Duration::from_millis(200));
    let failed = Arc::new(AtomicUsize::new(0));
    let link = link_with(&queue, nowhere, ONE_POLL, {
        let failed = Arc::clone(&failed);
        move |report| {
            if matches!(report, LinkReport::ListenFailed(_)) {
                failed.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let mut feed = feed(&link).await;
    let waiting = tokio::spawn(async move {
        let fed = feed.next().await.expect("the feed reads");
        (fed, Instant::now())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let issued = issue(&queue, drain()).await;
    let committed = Instant::now();
    let (fed, at) = tokio::time::timeout(DEADLINE, waiting)
        .await
        .expect("the directive is fed")
        .expect("the feed task ends");
    assert_eq!(fed.directive_id, issued.0);
    let took = at.duration_since(committed);
    assert!(took <= ONE_POLL + MARGIN, "fed {took:?} after the commit");
    assert!(
        failed.load(Ordering::SeqCst) > 0,
        "the listener failure is reported"
    );
}

/// AC7: a directive a feed handed over, with no receipt, is pending, not delivered; it reads as
/// delivered once a receipt settles it; a directive never fed is pending and not sent.
#[tokio::test]
async fn a_directive_reads_as_delivered_only_once_settled() {
    let (db, queue, _admin) = setup().await;
    let link = link_on(&db, &queue, POLL);
    let first = issue(&queue, drain()).await;
    let second = issue(&queue, upgrade(1)).await;
    assert_eq!(
        delivery(&link, &first).await,
        Some(RunnerDirectiveDelivery::Pending { sent: false })
    );
    let mut feed = feed(&link).await;
    let fed = next_within(&mut feed, DEADLINE).await.expect("it is fed");
    assert_eq!(fed.directive_id, first.0);
    assert_eq!(
        delivery(&link, &first).await,
        Some(RunnerDirectiveDelivery::Pending { sent: true })
    );
    assert_eq!(
        settle(&link, &first, DirectiveDisposition::Delivered).await,
        RunnerReceiptSettled::Settled
    );
    assert_eq!(
        delivery(&link, &first).await,
        Some(RunnerDirectiveDelivery::Delivered(
            DirectiveDisposition::Delivered
        ))
    );
    assert_eq!(
        delivery(&link, &second).await,
        Some(RunnerDirectiveDelivery::Pending { sent: false })
    );
}

/// AC8: a receipt settles its directive with its disposition; a replay, and a later receipt with
/// another disposition, change nothing; a settled directive is fed neither by a new feed nor by
/// an open one; a receipt for another runner's directive, or for an id never issued, is unknown.
#[tokio::test]
async fn a_receipt_settles_its_directive_once() {
    let (db, queue, admin) = setup().await;
    let link = link_on(&db, &queue, POLL);
    let id = issue(&queue, drain()).await;
    let mut feed_one = feed(&link).await;
    next_within(&mut feed_one, DEADLINE)
        .await
        .expect("it is fed");
    let applied = DirectiveDisposition::AppliedInSession;
    assert_eq!(
        settle(&link, &id, applied).await,
        RunnerReceiptSettled::Settled
    );
    assert_eq!(
        delivery(&link, &id).await,
        Some(RunnerDirectiveDelivery::Delivered(applied))
    );
    let settled = settlement(&admin, &id).await;
    assert!(settled.0.is_some());
    assert_eq!(settled.1.as_deref(), Some(applied.as_str_name()));
    assert_eq!(
        settle(&link, &id, applied).await,
        RunnerReceiptSettled::AlreadySettled
    );
    assert_eq!(settlement(&admin, &id).await, settled);
    assert_eq!(
        settle(&link, &id, DirectiveDisposition::Cancelled).await,
        RunnerReceiptSettled::AlreadySettled
    );
    assert_eq!(settlement(&admin, &id).await, settled);
    let mut after = feed(&link).await;
    assert_eq!(next_within(&mut after, POLL * 3).await, None);

    // An open feed whose directive is settled before its next call does not yield it.
    let mut open = feed(&link).await;
    let later = issue(&queue, upgrade(2)).await;
    assert_eq!(
        settle(&link, &later, DirectiveDisposition::Delivered).await,
        RunnerReceiptSettled::Settled
    );
    assert_eq!(next_within(&mut open, POLL * 3).await, None);

    let theirs = issue_to(&queue, &rid(OTHER), drain()).await;
    assert_eq!(
        settle(&link, &theirs, applied).await,
        RunnerReceiptSettled::Unknown
    );
    let never = DirectiveId(uuid::Uuid::now_v7().to_string());
    assert_eq!(
        settle(&link, &never, applied).await,
        RunnerReceiptSettled::Unknown
    );
    let malformed = DirectiveId("not-a-uuid".to_owned());
    assert_eq!(
        settle(&link, &malformed, applied).await,
        RunnerReceiptSettled::Unknown
    );
    assert_eq!(
        delivery(&link, &theirs).await,
        None,
        "another runner's directive is not this runner's"
    );
    let unspecified = link
        .settle_directive(
            &runner(),
            &receipt(&theirs, DirectiveDisposition::Unspecified),
        )
        .await;
    assert!(
        matches!(
            unspecified,
            Err(RunnerLinkError::Queue(PgJobQueueError::OutOfRange(_)))
        ),
        "{unspecified:?}"
    );
}

/// A directive whose stored body does not decode is the feed's error once, is not stamped as
/// sent, and is skipped from then on, while the directives after it are still fed.
#[tokio::test]
async fn an_undecodable_directive_is_an_error_once_and_then_skipped() {
    let (db, queue, admin) = setup().await;
    let link = link_on(&db, &queue, POLL);
    let broken = issue(&queue, drain()).await;
    let fine = issue(&queue, upgrade(1)).await;
    // Field 1 with wire type 7, which no protobuf message decodes.
    admin
        .execute(
            "UPDATE mintswarm.directives SET body = '\\x0f'::bytea \
             WHERE directive_id = $1::text::uuid",
            &[&broken.0],
        )
        .await
        .expect("the body is overwritten");
    let mut feed = feed(&link).await;
    let first = tokio::time::timeout(DEADLINE, feed.next())
        .await
        .expect("the feed answers");
    assert!(
        matches!(&first, Err(RunnerLinkError::UndecodableRunnerDirective(id)) if *id == broken),
        "{first:?}"
    );
    assert_eq!(
        delivery(&link, &broken).await,
        Some(RunnerDirectiveDelivery::Pending { sent: false })
    );
    let next = next_within(&mut feed, DEADLINE)
        .await
        .expect("the next is fed");
    assert_eq!(next.directive_id, fine.0);
    assert_eq!(next_within(&mut feed, POLL * 3).await, None);
}

/// A revoked runner gets no feed and settles nothing.
#[tokio::test]
async fn a_revoked_runner_gets_no_feed_and_settles_nothing() {
    let (db, queue, _admin) = setup().await;
    let link = link_on(&db, &queue, POLL);
    let id = issue(&queue, drain()).await;
    let revoked = PgRegistry::new(queue.pool().clone())
        .revoke_runner(&runner())
        .await
        .expect("the registry answers");
    assert!(revoked);
    assert!(matches!(
        link.directive_feed(&runner()).await,
        Err(RunnerLinkError::Revoked(_))
    ));
    assert!(matches!(
        link.settle_directive(&runner(), &receipt(&id, DirectiveDisposition::Delivered))
            .await,
        Err(RunnerLinkError::Revoked(_))
    ));
}
