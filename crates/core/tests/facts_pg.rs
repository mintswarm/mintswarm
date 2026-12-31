//! The plane's facts table, `PgFacts`, against a real database: the tables after migrations and
//! untouched by the job log's retention, an exact copy stored once, copies that differ stored
//! apart, a record that does not decode refused while the rest of its request is stored, a
//! reader paging by feed id that sees every row of concurrent appenders once, in order, the full
//! read `PgFacts::every` giving every row past its first page, the item read `PgFacts::item`
//! giving one item's facts in feed order, and the stored bytes decoding to the facts appended.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::facts::{PgFacts, StoredFact};
use mintswarm_core::job_log::{NewEvent, PgJobLog, Source};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::facts::{Fact, FactKind, Signal};
use mintswarm_proto::otlp::{self, Error, Export, Origin, json};
use mintswarm_proto::test_fixtures::JOURNAL_LINES;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// The bound on the paging test.
const DEADLINE: Duration = Duration::from_secs(60);

/// A pool of up to 16 connections on `db`. A checkout waits at most 5 seconds, so a lost permit
/// fails instead of hanging.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(16)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A fresh database with the embedded tree applied, the store on it and an admin connection.
async fn setup() -> (TestDatabase, PgFacts, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let facts = PgFacts::new(pool_on(&db));
    (db, facts, admin)
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(admin: &Client, sql: &str) -> T {
    admin
        .query_one(sql, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn rows(admin: &Client) -> i64 {
    scalar(admin, "SELECT count(*) FROM mintswarm.facts").await
}

async fn head(admin: &Client) -> Option<Uuid> {
    scalar(admin, "SELECT feed_id FROM mintswarm.facts_head").await
}

/// Every stored row, read through the store, in feed order.
async fn every_row(facts: &PgFacts) -> Vec<StoredFact> {
    facts.page(None, 10_000).await.expect("the store answers")
}

/// The golden log lines, in their order.
fn log_lines() -> Vec<&'static str> {
    JOURNAL_LINES
        .lines()
        .filter(|line| line.starts_with(r#"{"resourceLogs""#))
        .collect()
}

/// One request holding the records of `lines`, all log lines of one resource and scope.
fn joined(lines: &[String]) -> Export {
    let mut request: Value = serde_json::from_str(&lines[0]).expect("a line is JSON");
    let records = request["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array_mut()
        .expect("a log line holds records");
    records.clear();
    for line in lines {
        let tree: Value = serde_json::from_str(line).expect("a line is JSON");
        records.push(tree["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone());
    }
    json::from_json(&request.to_string()).expect("the joined request reads")
}

fn origin(instance_id: String) -> Origin {
    Origin {
        service_name: "mintswarm-test".into(),
        service_version: "0.1.0".into(),
        instance_id,
        host_name: "host.example".into(),
    }
}

/// The first golden log line's fact.
fn golden_fact() -> Fact {
    otlp::decode_line(log_lines()[0]).expect("a golden line decodes")
}

/// A record no other call of the test appends: the first golden log line's fact, written by an
/// origin with a fresh `service.instance.id`. Every such record decodes to the same fact, while
/// its bytes and hash differ.
fn record() -> Export {
    otlp::encode(&golden_fact(), &origin(Uuid::now_v7().to_string()))
        .expect("a golden fact encodes")
}

#[tokio::test]
async fn the_tables_exist_and_retention_leaves_them() {
    let (db, facts, admin) = setup().await;
    let present: bool = scalar(
        &admin,
        "SELECT to_regclass('mintswarm.facts') IS NOT NULL \
         AND to_regclass('mintswarm.facts_head') IS NOT NULL",
    )
    .await;
    assert!(present);
    assert_eq!(head(&admin).await, None);
    let appended = facts.append(&[record(), record()]).await.unwrap();
    assert_eq!(appended.stored, 2);
    let log = PgJobLog::new(pool_on(&db));
    log.append(NewEvent {
        job_id: Some(1),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: "k".into(),
        body: Vec::new(),
        runner_job: None,
    })
    .await
    .unwrap();
    let before = every_row(&facts).await;
    let kept_head = head(&admin).await;
    let pruned = log
        .prune(
            SystemTime::now() + Duration::from_secs(86_400),
            Duration::ZERO,
        )
        .await
        .unwrap();
    assert_eq!(pruned.deleted, 1, "the cut is after every row");
    assert_eq!(every_row(&facts).await, before);
    assert_eq!(head(&admin).await, kept_head);
}

#[tokio::test]
async fn the_same_request_twice_is_stored_once() {
    let (_db, facts, admin) = setup().await;
    let lines: Vec<String> = log_lines().into_iter().map(str::to_owned).collect();
    let kinds = FactKind::ALL
        .iter()
        .filter(|kind| kind.otlp().signal == Signal::Log)
        .count();
    assert_eq!(lines.len(), kinds, "one golden line per log kind");
    let count = u64::try_from(kinds).unwrap();
    let request = joined(&lines);
    let first = facts.append(std::slice::from_ref(&request)).await.unwrap();
    assert_eq!((first.stored, first.already), (count, 0));
    assert!(first.refused.is_empty());
    let second = facts.append(&[request]).await.unwrap();
    assert_eq!((second.stored, second.already), (0, count));
    assert!(second.refused.is_empty());
    assert_eq!(rows(&admin).await, i64::try_from(kinds).unwrap());

    let expected: Vec<Fact> = lines
        .iter()
        .map(|line| otlp::decode_line(line).unwrap())
        .collect();
    let stored = every_row(&facts).await;
    assert_eq!(stored.len(), kinds);
    for row in &stored {
        assert_eq!(row.signal, Signal::Log);
        let fact = otlp::decode_bytes(row.signal, &row.bytes).expect("the stored bytes decode");
        assert!(expected.contains(&fact), "{fact:?}");
    }

    let twice = record();
    let appended = facts.append(&[twice.clone(), twice]).await.unwrap();
    assert_eq!((appended.stored, appended.already), (1, 1));
    assert_eq!(rows(&admin).await, i64::try_from(kinds).unwrap() + 1);
}

#[tokio::test]
async fn copies_that_differ_are_stored_apart() {
    let (_db, facts, admin) = setup().await;
    let live = golden_fact();
    let mut form = serde_json::to_value(&live).unwrap();
    let provenance = &mut form["attributes"]["mintswarm.provenance"];
    *provenance = if *provenance == "live" {
        json!("reconstructed")
    } else {
        json!("live")
    };
    let other: Fact = serde_json::from_value(form).unwrap();
    let writer = origin("00000000-0000-4000-8000-000000000001".into());
    let copies = [
        otlp::encode(&live, &writer).unwrap(),
        otlp::encode(&other, &writer).unwrap(),
    ];
    let appended = facts.append(&copies).await.unwrap();
    assert_eq!((appended.stored, appended.already), (2, 0));
    assert_eq!(rows(&admin).await, 2);
    let hashes: i64 = scalar(&admin, "SELECT count(DISTINCT sha256) FROM mintswarm.facts").await;
    assert_eq!(hashes, 2);
    let stored: Vec<Fact> = every_row(&facts)
        .await
        .iter()
        .map(|row| otlp::decode_bytes(row.signal, &row.bytes).unwrap())
        .collect();
    assert_eq!(stored, vec![live, other]);
}

/// A plane `state_changed` of issue `number`, at second `second` after a fixed time.
fn state_changed(number: u64, second: u64) -> Export {
    use mintswarm_core::facts::plane::{plane_fact, plane_item_at, plane_origin};
    use mintswarm_domain::facts::{LogFact, kinds};
    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::ids::IssueNumber;
    use mintswarm_domain::tracker::IssueType;
    let item = plane_item_at(
        Host::Github,
        "mintswarm/mintswarm",
        IssueNumber(number),
        IssueType::Implementation,
        Vec::new(),
    )
    .expect("an item");
    plane_fact(&plane_origin("i", "h"), item, |item, provenance| {
        Fact::StateChanged(LogFact {
            item,
            time: 1_767_000_000_000_000_000 + second * 1_000_000_000,
            concerns: None,
            attributes: kinds::StateChanged {
                provenance,
                from: "queued".to_owned(),
                to: "implementing".to_owned(),
                cause: None,
                delivery: None,
            },
        })
    })
    .expect("a plane fact")
}

#[tokio::test]
async fn the_item_read_gives_one_items_facts_in_feed_order() {
    let (_db, facts, _admin) = setup().await;
    let key: mintswarm_domain::facts::ids::ItemKey =
        "github.com/mintswarm/mintswarm#7".parse().unwrap();
    assert!(facts.item(&key).await.unwrap().is_empty());
    // Appended out of time order, so feed order is told apart from time order.
    for (number, second) in [(7, 3), (8, 1), (7, 1), (8, 2), (7, 2)] {
        facts
            .append(&[state_changed(number, second)])
            .await
            .unwrap();
    }
    let read = facts.item(&key).await.unwrap();
    let seconds: Vec<u64> = read
        .iter()
        .map(|fact| {
            assert_eq!(fact.item().key(), &key);
            (fact.instant() - 1_767_000_000_000_000_000) / 1_000_000_000
        })
        .collect();
    assert_eq!(seconds, [3, 1, 2]);
}

#[tokio::test]
async fn every_reads_all_rows_across_pages() {
    let (_db, facts, _admin) = setup().await;
    assert!(facts.every(3).await.unwrap().is_empty());
    let copies: Vec<Export> = (0..11).map(|_| record()).collect();
    let appended = facts.append(&copies).await.unwrap();
    assert_eq!(appended.stored, 11);
    let all = every_row(&facts).await;
    assert_eq!(all.len(), 11);
    let exact = u32::try_from(all.len()).unwrap();
    for page_rows in [0, 1, 3, exact, 10_000] {
        assert_eq!(facts.every(page_rows).await.unwrap(), all, "{page_rows}");
    }
}

#[tokio::test]
async fn a_record_that_does_not_decode_is_refused_alone() {
    let (_db, facts, admin) = setup().await;
    let lines: Vec<String> = log_lines()[..2].iter().map(|l| (*l).to_owned()).collect();
    let mut broken: Value = serde_json::from_str(&lines[1]).unwrap();
    broken["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0]["eventName"] =
        json!("mintswarm.no.such.event");
    let request = joined(&[lines[0].clone(), broken.to_string()]);
    let appended = facts.append(&[record(), request]).await.unwrap();
    assert_eq!((appended.stored, appended.already), (2, 0));
    assert_eq!(appended.refused.len(), 1);
    let refusal = &appended.refused[0];
    assert_eq!((refusal.request, refusal.record), (1, 1));
    assert!(matches!(refusal.error, Error::Fact(_)), "{refusal:?}");
    assert_eq!(rows(&admin).await, 2);
    let kept = otlp::decode_line(&lines[0]).unwrap();
    let stored: Vec<Fact> = every_row(&facts)
        .await
        .iter()
        .map(|row| otlp::decode_bytes(row.signal, &row.bytes).unwrap())
        .collect();
    assert!(stored.contains(&kept));
}

#[tokio::test]
async fn a_pager_sees_every_row_of_concurrent_appenders_once_in_order() {
    const APPENDERS: usize = 8;
    const EACH: usize = 25;
    let (_db, facts, admin) = setup().await;
    let appenders: Vec<_> = (0..APPENDERS)
        .map(|_| {
            let facts = facts.clone();
            tokio::spawn(async move {
                for _ in 0..EACH {
                    let appended = facts.append(&[record()]).await.expect("the append commits");
                    assert_eq!(appended.stored, 1);
                }
            })
        })
        .collect();
    let mut seen: Vec<Uuid> = Vec::new();
    tokio::time::timeout(DEADLINE, async {
        while seen.len() < APPENDERS * EACH {
            let page = facts.page(seen.last().copied(), 7).await.unwrap();
            assert!(page.len() <= 7);
            if page.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            seen.extend(page.iter().map(|row| row.feed_id));
        }
    })
    .await
    .expect("the pager sees every row");
    for appender in appenders {
        appender.await.unwrap();
    }
    assert_eq!(seen.len(), APPENDERS * EACH);
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "ascending");
    let distinct: BTreeSet<Uuid> = seen.iter().copied().collect();
    assert_eq!(distinct.len(), seen.len());
    let table: BTreeSet<Uuid> = admin
        .query("SELECT feed_id FROM mintswarm.facts", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(table, distinct);
    assert!(
        facts
            .page(seen.last().copied(), 7)
            .await
            .unwrap()
            .is_empty()
    );
    let first = facts.page(None, 1).await.unwrap();
    assert_eq!(first.first().map(|row| row.feed_id), seen.first().copied());
    assert_eq!(head(&admin).await, seen.last().copied());
    let fact = golden_fact();
    for row in every_row(&facts).await {
        assert_eq!(otlp::decode_bytes(row.signal, &row.bytes).unwrap(), fact);
    }
}
