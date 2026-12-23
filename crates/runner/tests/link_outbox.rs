//! The daemon's session sending its link outbox to a `FakePlane` in development mode: reported
//! events in seq order from the store's next seq and the plane's `Ack`, a replay of every
//! unacknowledged event after a reconnect, a directive and a heartbeat passing a full event
//! window, the `DELIVERED` receipt of each directive handed over, and `put_record`.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test.

#![cfg(test)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mintswarm_domain::ids::Seq;
use mintswarm_proto::fakes::plane::{DEV_RUNNER_ID, FakePlane, RunningFakePlane};
use mintswarm_proto::link::PlaneLink;
use mintswarm_proto::prost_types;
use mintswarm_proto::runner::v1::{
    self as wire, MemoryStoreLocation, ProjectRepository, directive, runner_event,
};
use mintswarm_runner::daemon::session::{Backoff, Link, Session, SessionConfig};
use mintswarm_runner::exec::store::{BlobId, OutboxMode, Store, SystemClock};
use mintswarm_runner::probe;
use prost::Message;
use tempfile::TempDir;

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(30);

/// An hour: the ack delay that holds every `Ack` back for the length of a test.
const HOUR: Duration = Duration::from_secs(3600);

/// Every plane in these tests: a project, one repository, a memory store, development mode.
fn seeded() -> FakePlane {
    FakePlane::new(
        "acme",
        vec![ProjectRepository {
            repo_key: "app".to_owned(),
            remote: "git@github.com:o/app.git".to_owned(),
            work_branch: "main".to_owned(),
        }],
    )
    .memory_store(MemoryStoreLocation {
        remote: "git@github.com:o/memory.git".to_owned(),
        branch: "memory".to_owned(),
    })
    .development()
}

/// A runner store in a fresh directory under `tmp`.
fn store(tmp: &Path) -> Arc<Mutex<Store>> {
    let store = Store::open(&tmp.join("runner"), SystemClock, OutboxMode::Suppressed).unwrap();
    Arc::new(Mutex::new(store))
}

/// A config for `plane` with `store` and a backoff of milliseconds.
fn config(plane: &RunningFakePlane, store: &Arc<Mutex<Store>>) -> SessionConfig {
    let mut config = SessionConfig::new(plane.url());
    config.backoff = Backoff::new(Duration::from_millis(10), Duration::from_millis(50));
    config.store = Some(Arc::clone(store));
    config
}

/// Starts a session with `config` and waits until it connects.
async fn connected(config: SessionConfig) -> Session {
    let session = Session::spawn(config, std::io::sink());
    tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session connects within the bound")
        .expect("the session connects");
    session
}

/// A runner-level warning saying `message`.
fn warning(message: &str) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        body: Some(runner_event::Body::Warning(wire::Warning {
            message: message.to_owned(),
        })),
        ..wire::RunnerEvent::default()
    }
}

/// A heartbeat that passes its receive check, with `workers` workers, all free.
fn heartbeat(workers: u32) -> wire::Heartbeat {
    wire::Heartbeat {
        state: wire::RunnerState::Online.into(),
        workers_free: workers,
        workers_total: workers,
        load: Some(wire::LoadSummary::default()),
        capabilities_digest: probe::digest(&[]),
        ..wire::Heartbeat::default()
    }
}

fn cancel() -> directive::Kind {
    directive::Kind::Cancel(directive::Cancel {
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 1,
    })
}

/// Waits, at most [`BOUND`], until `done` holds.
async fn wait_for(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} within the bound"));
}

/// Waits, at most [`BOUND`], until the link's `acked()` is `seq`.
async fn wait_acked(link: &Link, seq: u64) {
    tokio::time::timeout(BOUND, async {
        while PlaneLink::acked(link).await.unwrap() != Seq(seq) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("acked reaches {seq} within the bound"));
}

/// The seqs of the runner's events the plane stored, in arrival order.
fn plane_seqs(plane: &RunningFakePlane) -> Vec<u64> {
    plane
        .events(DEV_RUNNER_ID)
        .iter()
        .map(|stored| stored.seq)
        .collect()
}

/// The store's unacknowledged rows, decoded, with their seqs.
fn unacked(store: &Arc<Mutex<Store>>) -> Vec<wire::RunnerEvent> {
    let rows = store
        .lock()
        .unwrap()
        .unacked_link_events(1, 10_000)
        .unwrap();
    rows.into_iter()
        .map(|row| wire::RunnerEvent {
            seq: row.seq,
            ..wire::RunnerEvent::decode(row.payload.as_slice()).unwrap()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reported_events_reach_the_plane_in_order_from_the_next_seq() {
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    {
        let mut store = store.lock().unwrap();
        for n in 1..=3 {
            store
                .append_link_event(&warning(&format!("old {n}")))
                .unwrap();
        }
        store.ack_link_events(3).unwrap();
    }
    let plane = seeded().start().await.unwrap();
    let session = connected(config(&plane, &store)).await;
    let link = session.link();

    for n in 1..=5 {
        PlaneLink::report(&*link, warning(&format!("new {n}")))
            .await
            .unwrap();
    }
    wait_for("the plane stores 5 events", || {
        plane_seqs(&plane).len() == 5
    })
    .await;
    assert_eq!(plane_seqs(&plane), [4, 5, 6, 7, 8]);
    let messages: Vec<_> = plane
        .events(DEV_RUNNER_ID)
        .into_iter()
        .map(|stored| match stored.event.body {
            Some(runner_event::Body::Warning(warning)) => warning.message,
            other => panic!("a warning, not {other:?}"),
        })
        .collect();
    assert_eq!(messages, ["new 1", "new 2", "new 3", "new 4", "new 5"]);
    wait_acked(&link, 8).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_replays_every_unacknowledged_event() {
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    let plane = seeded().start().await.unwrap();
    let session = connected(config(&plane, &store)).await;
    let link = session.link();
    plane.withhold_acks(DEV_RUNNER_ID);

    for n in 1..=20 {
        link.report(warning(&format!("event {n}"))).await.unwrap();
    }
    wait_for("the plane stores 20 events", || {
        plane_seqs(&plane).len() == 20
    })
    .await;
    assert_eq!(link.acked().await.unwrap(), Seq(0), "no ack was sent");
    assert_eq!(plane.counters().duplicates, 0);

    let accepted = tokio::time::timeout(
        BOUND,
        link.hello(wire::Hello {
            runner_version: env!("CARGO_PKG_VERSION").to_owned(),
            mode: wire::RunnerMode::Observer.into(),
            workers_total: 1,
            ..wire::Hello::default()
        }),
    )
    .await
    .expect("the hello is answered within the bound")
    .unwrap();
    assert_eq!(accepted.acked_seq, 0);
    wait_for("the plane sees each seq again", || {
        plane.counters().duplicates == 20
    })
    .await;
    assert_eq!(plane_seqs(&plane), (1..=20).collect::<Vec<_>>());
    wait_acked(&link, 20).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directive_and_a_heartbeat_pass_a_full_window() {
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    {
        // 1000 events of about 4.5 KiB: about 4.4 MiB, past the 4 MiB byte window.
        let filler = "x".repeat(4500);
        let mut store = store.lock().unwrap();
        for n in 1..=1000 {
            store
                .append_link_event(&warning(&format!("{n} {filler}")))
                .unwrap();
        }
    }
    let interval = Duration::from_secs(10);
    let plane = seeded()
        .heartbeat_seconds(u32::try_from(interval.as_secs()).unwrap())
        .start()
        .await
        .unwrap();
    // Held across the Hello, which would end `withhold_acks`.
    plane.delay_acks(DEV_RUNNER_ID, HOUR);
    let session = connected(config(&plane, &store)).await;
    let link = session.link();
    wait_for("the replay reaches the plane", || {
        !plane_seqs(&plane).is_empty()
    })
    .await;

    let id = plane.issue_directive(DEV_RUNNER_ID, cancel());
    tokio::time::timeout(BOUND, link.directive_notify().notified())
        .await
        .expect("the directive fires the notify within the bound");
    let sent_at = Instant::now();
    let directives = link.heartbeat(heartbeat(9)).await.unwrap();
    let ids: Vec<_> = directives.iter().map(|d| d.directive_id.as_str()).collect();
    assert_eq!(ids, [id.as_str()]);
    tokio::time::timeout(interval, async {
        while plane
            .last_heartbeat(DEV_RUNNER_ID)
            .is_none_or(|(_, last)| last.workers_total != 9)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the plane receives the heartbeat within its interval");
    assert!(sent_at.elapsed() < interval);

    // the window is full: the plane holds fewer than the 1000, and none is acknowledged
    assert!(
        plane_seqs(&plane).len() < 1000,
        "the byte window holds the rest back"
    );
    assert_eq!(link.acked().await.unwrap(), Seq(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handed_directive_is_receipted_as_delivered() {
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    let plane = seeded().start().await.unwrap();
    plane.delay_acks(DEV_RUNNER_ID, HOUR);
    let session = connected(config(&plane, &store)).await;
    let link = session.link();

    let id = plane.issue_directive(DEV_RUNNER_ID, cancel());
    tokio::time::timeout(BOUND, link.directive_notify().notified())
        .await
        .expect("the directive fires the notify within the bound");
    let directives = link.heartbeat(heartbeat(1)).await.unwrap();
    assert_eq!(directives.len(), 1);

    // the receipt is in the outbox, unacknowledged, as soon as heartbeat returns
    let receipts: Vec<_> = unacked(&store)
        .into_iter()
        .filter_map(|event| match event.body {
            Some(runner_event::Body::Receipt(receipt)) => Some(receipt),
            _ => None,
        })
        .collect();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].directive_id, id);
    assert_eq!(
        receipts[0].disposition(),
        wire::DirectiveDisposition::Delivered
    );

    // the plane stores it and lists the directive no more
    wait_for("the plane clears the directive", || {
        plane.pending_directives(DEV_RUNNER_ID).is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn put_record_stores_the_blob_and_reports_the_record() {
    let tmp = TempDir::new().unwrap();
    let store = store(tmp.path());
    let plane = seeded().start().await.unwrap();
    let session = connected(config(&plane, &store)).await;
    let link = session.link();
    link.report(warning("before the record")).await.unwrap();

    let bytes = br#"{"kind":"floor","version":1}"#.to_vec();
    let id = BlobId::of(&bytes);
    let record = wire::RunnerEvent {
        at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        body: Some(runner_event::Body::Record(wire::RecordPut {
            kind: "floor".to_owned(),
            version: 1,
            sha256: id.as_str().to_owned(),
            size: bytes.len() as u64,
        })),
        ..wire::RunnerEvent::default()
    };
    PlaneLink::put_record(&*link, record.clone(), bytes.clone())
        .await
        .unwrap();

    assert_eq!(store.lock().unwrap().get_blob(&id).unwrap(), bytes);
    let rows = unacked(&store);
    let last = rows.last().expect("the record is in the outbox");
    assert_eq!(last.seq, 2);
    assert_eq!(last.body, record.body);
    // The plane acknowledges the warning before it; it holds the record until its blob is
    // uploaded, and a FakePlane in development mode refuses the blob calls, which carry no
    // bearer, so the record stays held.
    wait_acked(&link, 1).await;
    assert_eq!(plane_seqs(&plane), [1]);
}
