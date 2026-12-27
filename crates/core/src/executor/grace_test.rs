//! The lease grace of the executor's expiry tick: at the start, and again after its own database
//! probe has failed, every leased job's expiry moves to at least the grace past the plane's
//! clock before another expiry pass runs, and a grace that fails is tried again with no pass in
//! between.
//!
//! Each test starts an executor with no handlers and no repeating jobs, so only its expiry tick
//! uses the queue's pool, and starts nothing else beside it, so the order it shows is the expiry
//! tick's alone.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::Fence;
use mintswarm_proto::job::queue::Holder;
use tokio_postgres::Client;

use super::unanswered_test::{Reports, STARTUP, one_attempt, setup, taken};
use super::{ExecutorReport, Handlers, PlaneExecutor, RepeatingJob, Timings};
use crate::queue::PgJobQueue;
use crate::testing::pg::TestDatabase;
use crate::testing::pg::silent::{Last, Relay, bounded, pool};

/// What only the lease grace's statement holds, which its preparation sends.
const GRACE: &str = "make_interval(secs => $1) WHERE status = 'JOB_STATUS_LEASED'";

/// What only the expiry pass's own lock-free probe holds.
const EXPIRY_PROBE: &str = "lease_expires_at <= statement_timestamp())";

/// What only the executor's database probe holds, which every probe sends.
const PROBE: &str = "SELECT 1 AS alive";

/// The lost outcome the expiry pass logs.
const LOST: &str = "ATTEMPT_OUTCOME_KIND_LOST";

/// A grace of `grace` and an expiry tick of `tick`, with renewals and takes that never matter.
fn timings(grace: Duration, tick: Duration) -> Timings {
    Timings {
        lease: Duration::from_secs(600),
        renew: Duration::from_secs(120),
        expiry_tick: tick,
        grace,
        poll: Duration::from_millis(100),
        max_running: 4,
    }
}

/// Starts an executor on `queue` with no handlers and no repeating jobs, under `timings`, and
/// gives what it reported and the count of every grace it applied.
fn start(
    db: &TestDatabase,
    queue: PgJobQueue,
    timings: Timings,
) -> (PlaneExecutor, Reports, Arc<Mutex<Vec<u64>>>) {
    let reports = Reports::default();
    let moved = Arc::new(Mutex::new(Vec::new()));
    let sink = reports.clone();
    let counts = Arc::clone(&moved);
    let executor = PlaneExecutor::start(
        queue,
        db.config().clone(),
        Handlers::new(),
        Vec::new(),
        one_attempt(),
        timings,
        move |report: &ExecutorReport<'_>| {
            if let ExecutorReport::Graced(count) = report {
                counts.lock().expect("unpoisoned").push(*count);
            }
            sink.add(report);
        },
    );
    (executor, reports, moved)
}

/// How many times `text` is among the reports.
fn count(reports: &Reports, text: &str) -> usize {
    reports
        .0
        .lock()
        .expect("unpoisoned")
        .iter()
        .filter(|report| *report == text)
        .count()
}

/// Where `text` is among the reports, in order.
fn positions(reports: &Reports, text: &str) -> Vec<usize> {
    reports
        .0
        .lock()
        .expect("unpoisoned")
        .iter()
        .enumerate()
        .filter(|(_, report)| *report == text)
        .map(|(at, _)| at)
        .collect()
}

/// Waits until `text` is among the reports `times` times.
async fn until(reports: &Reports, text: &str, times: usize) {
    while count(reports, text) < times {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The plane's clock.
async fn now(admin: &Client) -> SystemTime {
    admin
        .query_one("SELECT now()", &[])
        .await
        .expect("the test database answers")
        .get(0)
}

/// The expiry of the lease `fence` fences.
async fn expiry(admin: &Client, fence: &Fence) -> SystemTime {
    admin
        .query_one(
            "SELECT lease_expires_at FROM mintswarm.jobs WHERE lease_attempt = $1",
            &[&fence.attempt.0],
        )
        .await
        .expect("the lease is held")
        .get(0)
}

/// Whether the job of `fence` is still leased under it.
async fn still_leased(admin: &Client, fence: &Fence) -> bool {
    admin
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs \
             WHERE lease_attempt = $1 AND status = 'JOB_STATUS_LEASED')",
            &[&fence.attempt.0],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// When the attempt of `fence` was logged lost, if it was.
async fn lost_at(admin: &Client, fence: &Fence) -> Option<SystemTime> {
    admin
        .query_opt(
            "SELECT ended_at FROM mintswarm.job_attempts WHERE attempt = $1 AND outcome = $2",
            &[&fence.attempt.0, &LOST],
        )
        .await
        .expect("the test database answers")
        .map(|row| row.get(0))
}

fn gone() -> Holder {
    Holder::Plane("gone".to_owned())
}

#[tokio::test]
async fn the_start_grace_extends_every_shorter_lease_and_keeps_a_longer_one() {
    let (db, admin) = setup().await;
    let lapsed = taken(
        &db,
        gone(),
        Duration::from_millis(1),
        RepeatingJob::prune_attempts(),
    )
    .await;
    let sooner = taken(
        &db,
        gone(),
        Duration::from_secs(30),
        RepeatingJob::prune_job_log(),
    )
    .await;
    let later = taken(
        &db,
        gone(),
        Duration::from_secs(600),
        RepeatingJob::prune_runners(),
    )
    .await;
    let later_expiry = expiry(&admin, &later).await;
    let grace = Duration::from_secs(120);
    let before = now(&admin).await;
    let queue = PgJobQueue::new(pool(db.config()));
    let (_executor, reports, moved) = start(&db, queue, timings(grace, Duration::from_millis(200)));
    bounded(until(&reports, "graced", 1)).await;
    let after = now(&admin).await;
    let lapsed_expiry = expiry(&admin, &lapsed).await;
    assert_eq!(lapsed_expiry, expiry(&admin, &sooner).await);
    assert!(
        before + grace <= lapsed_expiry && lapsed_expiry <= after + grace,
        "{before:?} {lapsed_expiry:?} {after:?}"
    );
    assert_eq!(expiry(&admin, &later).await, later_expiry);
    assert_eq!(moved.lock().expect("unpoisoned").first(), Some(&2));
}

#[tokio::test]
async fn no_expiry_pass_runs_before_the_start_grace() {
    let (db, admin) = setup().await;
    let fence = taken(
        &db,
        gone(),
        Duration::from_millis(1),
        RepeatingJob::prune_attempts(),
    )
    .await;
    let tick = Duration::from_millis(200);
    let queue = PgJobQueue::new(pool(db.config()));
    let (_executor, reports, _) = start(&db, queue, timings(Duration::from_secs(120), tick));
    bounded(until(&reports, "graced", 1)).await;
    tokio::time::sleep(tick * 5).await;
    assert!(still_leased(&admin, &fence).await);
    assert_eq!(lost_at(&admin, &fence).await, None);
    assert!(!reports.hold("exhausted"), "{:?}", reports.0);
}

#[tokio::test]
async fn a_probe_that_fails_and_answers_again_graces_before_the_next_pass() {
    let (db, admin) = setup().await;
    let fence = taken(
        &db,
        gone(),
        Duration::from_secs(600),
        RepeatingJob::prune_attempts(),
    )
    .await;
    // The start grace's preparation arms the connection, and the probe a tick later goes
    // unanswered on it.
    let relay = Relay::start(db.config(), GRACE, PROBE, Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let tick = Duration::from_millis(500);
    let (_executor, reports, _) = start(&db, queue, timings(Duration::from_secs(120), tick));
    bounded(until(&reports, "graced", 1)).await;
    // The lease lapses during the outage.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
             WHERE lease_attempt = $1",
            &[&fence.attempt.0],
        )
        .await
        .expect("the test database answers");
    bounded(until(&reports, "graced", 2)).await;
    let failed = reports.first("unanswered statement of probe");
    let graced = reports.first("graced");
    assert!(
        matches!((graced, failed), (Some(graced), Some(failed)) if graced < failed),
        "{:?}",
        reports.0
    );
    tokio::time::sleep(tick * 3).await;
    assert!(still_leased(&admin, &fence).await);
    assert_eq!(lost_at(&admin, &fence).await, None);
    assert!(expiry(&admin, &fence).await >= now(&admin).await + Duration::from_secs(115));
    assert!(!reports.hold("exhausted"), "{:?}", reports.0);
}

#[tokio::test]
async fn a_failed_grace_runs_no_expiry_pass_and_is_retried() {
    let (db, admin) = setup().await;
    let fence = taken(
        &db,
        gone(),
        Duration::from_millis(1),
        RepeatingJob::prune_attempts(),
    )
    .await;
    // On a fresh connection the grace's text travels in its first preparation, which the relay
    // holds, so the grace fails before it could commit.
    let relay = Relay::start(db.config(), STARTUP, GRACE, Last::Held).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let (_executor, reports, _) = start(
        &db,
        queue,
        timings(Duration::ZERO, Duration::from_millis(200)),
    );
    bounded(until(&reports, "exhausted", 1)).await;
    let failed = reports.first("unanswered statement of grace");
    let graced = reports.first("graced");
    let exhausted = reports.first("exhausted");
    assert!(
        matches!(
            (failed, graced, exhausted),
            (Some(failed), Some(graced), Some(exhausted)) if failed < graced && graced < exhausted
        ),
        "{:?}",
        reports.0
    );
    assert!(lost_at(&admin, &fence).await.is_some());
}

#[tokio::test]
async fn an_expiry_pass_that_got_no_answer_owes_a_grace_before_the_next_pass() {
    let (db, _admin) = setup().await;
    taken(
        &db,
        gone(),
        Duration::from_millis(1),
        RepeatingJob::prune_attempts(),
    )
    .await;
    // The first expiry pass's own probe goes unanswered; the executor's probe on the next tick
    // answers on a fresh connection.
    let relay = Relay::start(db.config(), STARTUP, EXPIRY_PROBE, Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let (_executor, reports, _) = start(
        &db,
        queue,
        timings(Duration::ZERO, Duration::from_millis(200)),
    );
    bounded(until(&reports, "exhausted", 1)).await;
    let graced = positions(&reports, "graced");
    let failed = reports.first("unanswered statement of expire");
    let exhausted = reports.first("exhausted");
    assert!(
        matches!(
            (graced.as_slice(), failed, exhausted),
            ([start, again, ..], Some(failed), Some(exhausted))
                if start < &failed && &failed < again && again < &exhausted
        ),
        "{:?}",
        reports.0
    );
}

#[tokio::test]
async fn a_lease_not_renewed_after_the_grace_is_lost_at_the_next_pass() {
    let (db, admin) = setup().await;
    let fence = taken(
        &db,
        gone(),
        Duration::from_millis(1),
        RepeatingJob::prune_attempts(),
    )
    .await;
    let grace = Duration::from_millis(500);
    let tick = Duration::from_millis(200);
    let queue = PgJobQueue::new(pool(db.config()));
    let (_executor, reports, _) = start(&db, queue, timings(grace, tick));
    bounded(until(&reports, "graced", 1)).await;
    // Read before the lease can lapse, half a grace away at least.
    let graced_expiry = expiry(&admin, &fence).await;
    bounded(until(&reports, "exhausted", 1)).await;
    let graced = reports.first("graced");
    let exhausted = reports.first("exhausted");
    assert!(
        matches!((graced, exhausted), (Some(graced), Some(exhausted)) if graced < exhausted),
        "{:?}",
        reports.0
    );
    let lost = lost_at(&admin, &fence).await.expect("the attempt is lost");
    // The first pass after the lapse takes it back: a tick later at most, with room for the
    // pass's own statements.
    let slack = Duration::from_millis(300);
    assert!(
        graced_expiry <= lost && lost <= graced_expiry + tick + slack,
        "{graced_expiry:?} {lost:?}"
    );
}
