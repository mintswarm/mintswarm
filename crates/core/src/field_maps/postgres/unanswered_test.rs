//! The field maps under the answer limit: each call ends with
//! [`PgFieldMapsError::Unanswered`] at its limit against a server that never answers, and an
//! observation with [`Recorded::Failed`]; an unanswered commit may have happened, and an
//! observation whose commit got no answer, on the locked path or the clean one, is
//! [`Recorded::Unconfirmed`]; a long wait for the row is the server's lock error; and every
//! transaction that now rolls back, because it records or changes nothing or finds its row gone
//! or under another sha256, a failing operator check's among them, writes no row and returns its
//! connection.
//!
//! Against the server that never answers, the store has a lock wait of 100 ms and a margin of
//! 200 ms, so a limit of 300 ms, on the real timer. Through a relay it has the default limits,
//! and the relay's signal ends the one wait that can have no answer.

use std::time::{Duration, Instant, SystemTime};

use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldMap, FieldMapSpec, FieldRead, OptionSpec, SourceSpec,
};
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RevId, TrackerKey};
use mintswarm_domain::role::SizeRole;
use mintswarm_domain::scale::Size;
use tokio_postgres::{Client, NoTls};

use super::{PgFieldMaps, PgFieldMapsError, Recorded};
use crate::field_maps::{FieldMapKey, Observation, ObservingJob, OperatorFinding, sql};
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds};
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};

/// The lock wait against the server that never answers, and of the held-row test.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// The limit: the lock wait and a margin of 200 ms.
const LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The entry the row tracks.
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Another entry.
const OTHER_SHA: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

/// The project of the rows.
const PROJECT: &str = "p";

/// Counts every row written to the field maps and the job log in a sequence, which a rollback
/// does not undo, so a transaction that rolled back shows whether it wrote a row.
const COUNT_WRITES: &str = "CREATE SEQUENCE public.writes_seen; \
     CREATE FUNCTION public.count_write() RETURNS trigger LANGUAGE plpgsql AS \
     $$ BEGIN PERFORM nextval('public.writes_seen'); RETURN NULL; END $$; \
     CREATE TRIGGER counted AFTER INSERT OR UPDATE OR DELETE ON mintswarm.field_maps \
     FOR EACH ROW EXECUTE FUNCTION public.count_write(); \
     CREATE TRIGGER counted AFTER INSERT OR UPDATE OR DELETE ON mintswarm.job_log \
     FOR EACH ROW EXECUTE FUNCTION public.count_write()";

/// The rows [`COUNT_WRITES`] has seen written.
const WRITES_SEEN: &str =
    "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM public.writes_seen";

fn key(role_tracker: &str) -> FieldMapKey {
    FieldMapKey::of::<SizeRole>(
        ProjectId(PROJECT.into()),
        TrackerKey::new(role_tracker).expect("a valid tracker key"),
    )
}

fn job() -> ObservingJob {
    ObservingJob {
        id: JobId("1".into()),
        project: ProjectId(PROJECT.into()),
        issue: IssueNumber(1),
    }
}

fn map() -> FieldMap<Size> {
    FieldMap::new(FieldMapSpec {
        source: SourceSpec::Field {
            name: "Effort".into(),
        },
        default: "M".into(),
        options: vec![OptionSpec {
            name: "M".into(),
            range: "M".into(),
            write: false,
            reads_as: None,
        }],
    })
    .expect("the map is valid")
}

/// A read that finds the field gone: a new finding, so the locked path writes.
fn drift() -> Observation {
    Observation::Read {
        issue: IssueNumber(1),
        result: Err(FieldError::Field(FieldFinding::FieldMissing)),
    }
}

/// A read of an unset field: on a fresh row it records and changes nothing.
fn clean() -> Observation {
    Observation::Read {
        issue: IssueNumber(1),
        result: Ok(FieldRead::Unset),
    }
}

/// One public call of the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Clock,
    Get,
    TrackConfig,
    CheckPassed,
    CheckFailed,
    Scope,
}

impl Call {
    const ALL: [Self; 6] = [
        Self::Clock,
        Self::Get,
        Self::TrackConfig,
        Self::CheckPassed,
        Self::CheckFailed,
        Self::Scope,
    ];
}

/// The findings of a failing check: the field is gone.
fn findings() -> Vec<OperatorFinding> {
    vec![OperatorFinding {
        finding: FieldFinding::FieldMissing,
        option: None,
    }]
}

/// Makes `call` on `maps`.
async fn call(maps: &PgFieldMaps, call: Call) -> Result<(), PgFieldMapsError> {
    let key = key("t");
    match call {
        Call::Clock => maps.clock().await.map(drop),
        Call::Get => maps.get(&key, None).await.map(drop),
        Call::TrackConfig => track(maps, &key, SHA, "1").await.map(drop),
        Call::CheckPassed => maps
            .check_passed(&key, SHA, Default::default())
            .await
            .map(drop),
        Call::CheckFailed => maps
            .check_failed(&key, SHA, Default::default(), &findings())
            .await
            .map(drop),
        Call::Scope => maps.scope(&key, &IssueNumber(1), None).await.map(drop),
    }
}

/// Tracks `sha256` at the commit whose id is `commit` forty times, now.
async fn track(
    maps: &PgFieldMaps,
    key: &FieldMapKey,
    sha256: &str,
    commit: &str,
) -> Result<Option<u64>, PgFieldMapsError> {
    maps.track_config(
        key,
        sha256,
        "o/a::mappings/default",
        &RevId(commit.repeat(40)),
        SystemTime::now(),
    )
    .await
}

/// A store against `config` with the short limits.
fn short(config: &tokio_postgres::Config) -> PgFieldMaps {
    let bounds =
        LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT).with_answer_margin(LIMIT - LOCK_WAIT);
    PgFieldMaps::new(pool(config)).with_bounds(bounds)
}

#[tokio::test]
async fn every_call_ends_unanswered_at_its_limit() {
    for which in Call::ALL {
        let server = silent_server(GREETING).await;
        let maps = short(server.config());
        let sent = Instant::now();
        let ended = bounded(call(&maps, which)).await;
        let took = sent.elapsed();
        let error = match ended {
            Err(error @ PgFieldMapsError::Unanswered(_)) => error,
            ended => panic!("{which:?}: {ended:?}"),
        };
        assert!(!error.may_have_committed(), "{which:?}: {error:?}");
        assert!(took >= LIMIT, "{which:?}: {took:?}");
        assert!(took <= LIMIT + SLACK, "{which:?}: {took:?}");
        assert_eq!(maps.pool.status().size, 0, "{which:?}");
    }
}

#[tokio::test]
async fn an_observation_fails_at_the_limit() {
    let server = silent_server(GREETING).await;
    let maps = short(server.config());
    let sent = Instant::now();
    let observed = bounded(maps.observe(&key("t"), SHA, 0, &job(), &drift(), &map(), None)).await;
    let took = sent.elapsed();
    assert_eq!(observed.recorded, Recorded::Failed);
    assert!(observed.reported.is_empty());
    assert!(took >= LIMIT, "{took:?}");
    assert!(took <= LIMIT + SLACK, "{took:?}");
    assert_eq!(maps.pool.status().size, 0);
}

/// A migrated database with project [`PROJECT`] and a connection to it that no relay stands
/// before.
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
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    (db, admin)
}

/// A store straight on `db`, under the default limits.
fn direct(db: &TestDatabase) -> PgFieldMaps {
    PgFieldMaps::new(pool(db.config()))
}

/// A store through `relay`, under the default limits and its silence.
fn relayed(relay: &Relay) -> PgFieldMaps {
    PgFieldMaps::new(pool(relay.config())).with_bounds(
        LockBounds::new(super::FIELD_MAPS_LOCK_WAIT, LOCK_IDLE_DEFAULT)
            .with_silence(relay.silence()),
    )
}

#[tokio::test]
async fn an_observation_whose_commit_got_no_answer_is_unconfirmed() {
    let (db, admin) = setup().await;
    track(&direct(&db), &key("t"), SHA, "1")
        .await
        .expect("the row is tracked");
    let relay = Relay::start(db.config(), sql::RECORD, "COMMIT", Last::Passed).await;
    let maps = relayed(&relay);
    let observed = bounded(maps.observe(&key("t"), SHA, 1, &job(), &drift(), &map(), None)).await;
    assert_eq!(observed.recorded, Recorded::Unconfirmed);
    assert!(observed.reported.is_empty(), "{:?}", observed.reported);
    assert_eq!(maps.pool.status().size, 0);
    // The relay passed the commit on, so the observation and its event are recorded.
    let events: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.job_log", &[])
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(events, 1);
}

#[tokio::test]
async fn a_clean_observation_whose_commit_got_no_answer_is_unconfirmed() {
    let (db, admin) = setup().await;
    let revision = track(&direct(&db), &key("t"), SHA, "1")
        .await
        .expect("the row is tracked")
        .expect("a new row");
    let relay = Relay::start(db.config(), sql::CHECKED, "COMMIT", Last::Passed).await;
    let maps = relayed(&relay);
    let observed =
        bounded(maps.observe(&key("t"), SHA, revision, &job(), &clean(), &map(), None)).await;
    assert_eq!(observed.recorded, Recorded::Unconfirmed);
    assert!(observed.reported.is_empty(), "{:?}", observed.reported);
    assert_eq!(maps.pool.status().size, 0);
    // The relay passed the commit on, so the stamp is recorded.
    let stamped: Option<SystemTime> = admin
        .query_one(
            "SELECT checked_at FROM mintswarm.field_maps WHERE project_id = $1",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert!(stamped.is_some());
}

#[tokio::test]
async fn an_unanswered_commit_of_a_write_may_have_happened() {
    for call in [Call::TrackConfig, Call::CheckPassed, Call::CheckFailed] {
        let (db, _admin) = setup().await;
        track(&direct(&db), &key("t"), SHA, "1")
            .await
            .expect("the row is tracked");
        let arming = match call {
            Call::CheckPassed => sql::CHECK_PASSED,
            Call::CheckFailed => sql::CHECK_FAILED,
            _ => sql::TRACK_CONFIG,
        };
        let relay = Relay::start(db.config(), arming, "COMMIT", Last::Passed).await;
        let maps = relayed(&relay);
        let ended = match call {
            Call::CheckPassed => bounded(maps.check_passed(&key("t"), SHA, Default::default()))
                .await
                .map(drop),
            Call::CheckFailed => {
                bounded(maps.check_failed(&key("t"), SHA, Default::default(), &findings()))
                    .await
                    .map(drop)
            }
            _ => bounded(track(&maps, &key("t"), OTHER_SHA, "2"))
                .await
                .map(drop),
        };
        let error = match ended {
            Err(error @ PgFieldMapsError::Unanswered(_)) => error,
            ended => panic!("{call:?}: {ended:?}"),
        };
        assert!(error.may_have_committed(), "{call:?}: {error:?}");
        assert_eq!(maps.pool.status().size, 0, "{call:?}");
    }
}

#[tokio::test]
async fn a_long_wait_for_the_row_is_the_lock_error() {
    let (db, mut admin) = setup().await;
    track(&direct(&db), &key("t"), SHA, "1")
        .await
        .expect("the row is tracked");
    let held = admin.transaction().await.expect("a transaction begins");
    held.execute(
        "SELECT 1 FROM mintswarm.field_maps WHERE project_id = $1 FOR UPDATE",
        &[&PROJECT],
    )
    .await
    .expect("the row is locked");
    let maps = PgFieldMaps::new(pool(db.config()))
        .with_bounds(LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT));
    let sent = Instant::now();
    let ended = bounded(maps.check_passed(&key("t"), SHA, Default::default())).await;
    assert!(matches!(ended, Err(PgFieldMapsError::Lock(_))), "{ended:?}");
    assert!(sent.elapsed() < Duration::from_secs(5));
    let status = maps.pool.status();
    assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    held.rollback().await.expect("the row is unlocked");
}

/// The rows written so far, as [`COUNT_WRITES`] counts them.
async fn writes(admin: &Client) -> i64 {
    admin
        .query_one(WRITES_SEEN, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn every_transaction_that_rolls_back_writes_no_row_and_returns_its_connection() {
    let (db, admin) = setup().await;
    admin
        .batch_execute(COUNT_WRITES)
        .await
        .expect("the writes are counted");
    let maps = direct(&db);
    let tracked = track(&maps, &key("t"), SHA, "1")
        .await
        .expect("the row is tracked")
        .expect("a new row");
    let pooled = |what: &str| {
        let status = maps.pool.status();
        assert_eq!(
            (status.size, status.available),
            (1, 1),
            "{what}: {status:?}"
        );
    };
    let start = writes(&admin).await;
    assert_eq!(start, 1, "the tracked row is counted");

    // An observation that records but changes nothing, in the locked path.
    let outcome = maps
        .locked(&key("t"), SHA, tracked, &job(), &clean(), &map(), None)
        .await
        .expect("the database answers")
        .expect("the row is there");
    assert!(outcome.records && !outcome.changed, "{outcome:?}");
    assert_eq!(writes(&admin).await, start, "changes nothing");
    pooled("changes nothing");

    // A clean observation whose conditional update matches nothing.
    let matched = maps
        .checked(&key("t"), SHA, tracked + 1)
        .await
        .expect("the database answers");
    assert!(!matched);
    assert_eq!(writes(&admin).await, start, "matched nothing");
    pooled("matched nothing");

    // A tracking that moves nothing.
    let moved = track(&maps, &key("t"), SHA, "1")
        .await
        .expect("the database answers");
    assert_eq!(moved, None);
    assert_eq!(writes(&admin).await, start, "tracked nothing");
    pooled("tracked nothing");

    // A row under another sha256, and a row that is gone, in the locked path and the check.
    for (which, sha256) in [("t", OTHER_SHA), ("gone", SHA)] {
        let locked = maps
            .locked(&key(which), sha256, tracked, &job(), &drift(), &map(), None)
            .await
            .expect("the database answers");
        assert!(locked.is_none(), "{which}: {locked:?}");
        let passed = maps
            .check_passed(&key(which), sha256, Default::default())
            .await
            .expect("the database answers");
        assert!(!passed, "{which}");
        let failed = maps
            .check_failed(&key(which), sha256, Default::default(), &findings())
            .await
            .expect("the database answers");
        assert!(!failed, "{which}");
        assert_eq!(writes(&admin).await, start, "{which}");
        pooled(which);
    }

    // An observation that records nothing: read below the last operator check.
    assert!(
        maps.check_passed(&key("t"), SHA, Default::default())
            .await
            .expect("the database answers")
    );
    let checked = writes(&admin).await;
    assert_eq!(checked, start + 1, "the check is counted");
    let outcome = maps
        .locked(&key("t"), SHA, 0, &job(), &drift(), &map(), None)
        .await
        .expect("the database answers")
        .expect("the row is there");
    assert!(!outcome.records, "{outcome:?}");
    assert_eq!(writes(&admin).await, checked, "records nothing");
    pooled("records nothing");

    // The count sees the locked path's writes: the row and its event.
    let revision = checked_revision(&admin).await;
    let outcome = maps
        .locked(&key("t"), SHA, revision, &job(), &drift(), &map(), None)
        .await
        .expect("the database answers")
        .expect("the row is there");
    assert!(outcome.records && outcome.changed, "{outcome:?}");
    assert_eq!(writes(&admin).await, checked + 2, "the row and its event");
    pooled("written");
}

/// The row's `checked_revision`.
async fn checked_revision(admin: &Client) -> u64 {
    let revision: i64 = admin
        .query_one(
            "SELECT checked_revision FROM mintswarm.field_maps WHERE project_id = $1",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers")
        .get(0);
    u64::try_from(revision).expect("a revision is not negative")
}
