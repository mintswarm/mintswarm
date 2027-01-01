//! Down against real databases: the reverts above the named version in reverse order, the
//! refusals before anything runs, no-transaction down files, the partial-revert warning, and a
//! failing down. Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use mintswarm_core::migrations::{
    self, ApplyError, DownError, DownEvent, DownOutcome, DownWarning, LEDGER_SCHEMA, LEDGER_TABLE,
    MIGRATION_LOCK_KEY, Outcome, OutsideFailure, down,
};
use mintswarm_core::testing::merge_reads::unscripted_floors;
use mintswarm_core::testing::pg;
use tokio_postgres::{Client, Config, NoTls};

/// Applies `tree` with code floors that have nothing scripted and strict mode off.
async fn apply(config: &Config, tree: &[(&str, &[u8])]) -> Result<Outcome, ApplyError> {
    migrations::apply(config, tree, &unscripted_floors()).await
}

const V1: &str = "20260101000000";
const V2: &str = "20260102000000";
const V3: &str = "20260103000000";
const V4: &str = "20260104000000";

/// The path of an up file of the `mintswarm` schema.
fn up(version: &str, name: &str) -> String {
    format!("mintswarm/migrations/{version}_{name}.up.sql")
}

/// The path of a down file of the `mintswarm` schema.
fn down_file(version: &str, name: &str) -> String {
    format!("mintswarm/migrations/{version}_{name}.down.sql")
}

/// A tree of `(path, text)` pairs as the runner takes it.
fn tree(files: &[(String, String)]) -> Vec<(&str, &[u8])> {
    files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_bytes()))
        .collect()
}

/// Four migrations, `t1` to `t4`, each creating its table, with a down file dropping it.
fn four() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for (version, name) in [(V1, "t1"), (V2, "t2"), (V3, "t3"), (V4, "t4")] {
        files.push((up(version, name), format!("CREATE TABLE {name} (id int);")));
        files.push((down_file(version, name), format!("DROP TABLE {name};")));
    }
    files
}

/// `files` with the text of `path` replaced.
fn with(mut files: Vec<(String, String)>, path: &str, text: &str) -> Vec<(String, String)> {
    for file in &mut files {
        if file.0 == path {
            file.1 = text.to_owned();
        }
    }
    files
}

async fn connect(config: &Config) -> Client {
    let (client, connection) = config
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// The versions the migration ledger records.
async fn versions(client: &Client) -> Vec<String> {
    client
        .query(
            &format!("SELECT version FROM {LEDGER_SCHEMA}.{LEDGER_TABLE} ORDER BY schema, version"),
            &[],
        )
        .await
        .expect("the migration ledger is readable")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// Whether a relation exists, by a name `to_regclass` reads.
async fn exists(client: &Client, relation: &str) -> bool {
    client
        .query_one("SELECT to_regclass($1) IS NOT NULL", &[&relation])
        .await
        .expect("the catalogue is readable")
        .get(0)
}

/// Whether a fresh session can take the migration lock; it releases it again at once.
async fn lock_is_free(config: &Config) -> bool {
    let probe = connect(config).await;
    let free: bool = probe
        .query_one("SELECT pg_try_advisory_lock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .expect("the probe can try the lock")
        .get(0);
    if free {
        probe
            .execute("SELECT pg_advisory_unlock($1)", &[&MIGRATION_LOCK_KEY])
            .await
            .expect("the probe can release the lock");
    }
    free
}

/// Runs down to `to`, collecting its events.
async fn run(
    config: &Config,
    files: &[(String, String)],
    to: &str,
) -> (Result<DownOutcome, DownError>, Vec<DownEvent>) {
    let mut events = Vec::new();
    let result = down(config, &tree(files), to, |event| events.push(event.clone())).await;
    (result, events)
}

/// The down files of the `Reverting` events, in order.
fn reverting(events: &[DownEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            DownEvent::Reverting { file } => Some(file.clone()),
            DownEvent::Warning(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn down_reverts_every_migration_above_the_target_newest_first() {
    let db = pg::database().await.expect("the test database is created");
    let files = four();
    apply(db.config(), &tree(&files)).await.expect("applied");

    let (result, events) = run(db.config(), &files, V2).await;
    let outcome = result.expect("reverted");
    assert_eq!(
        reverting(&events),
        [down_file(V4, "t4"), down_file(V3, "t3")]
    );
    let reverted: Vec<&str> = outcome
        .reverted
        .iter()
        .map(|migration| migration.version.as_str())
        .collect();
    assert_eq!(reverted, [V4, V3]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(exists(&client, "mintswarm.t1").await);
    assert!(exists(&client, "mintswarm.t2").await);
    assert!(!exists(&client, "mintswarm.t3").await);
    assert!(!exists(&client, "mintswarm.t4").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn down_to_a_version_without_a_row_is_refused_before_anything_runs() {
    let db = pg::database().await.expect("the test database is created");
    let files = four();
    apply(db.config(), &tree(&files)).await.expect("applied");

    let (result, events) = run(db.config(), &files, "20260105000000").await;
    assert!(
        matches!(&result, Err(DownError::NoTarget { version }) if version == "20260105000000"),
        "{result:?}"
    );
    assert!(events.is_empty(), "{events:?}");
    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2, V3, V4]);
    assert!(exists(&client, "mintswarm.t4").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn down_on_a_database_without_a_migration_ledger_is_refused_and_creates_none() {
    let db = pg::database().await.expect("the test database is created");
    let (result, _) = run(db.config(), &four(), V1).await;
    assert!(
        matches!(result, Err(DownError::NoTarget { .. })),
        "{result:?}"
    );
    let client = connect(db.config()).await;
    assert!(!exists(&client, &format!("{LEDGER_SCHEMA}.{LEDGER_TABLE}")).await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_migration_without_a_down_stays_applied_with_a_warning() {
    let db = pg::database().await.expect("the test database is created");
    let files: Vec<(String, String)> = four()
        .into_iter()
        .filter(|(path, _)| *path != down_file(V3, "t3"))
        .collect();
    apply(db.config(), &tree(&files)).await.expect("applied");

    let (result, events) = run(db.config(), &files, V1).await;
    let outcome = result.expect("reverted");
    let warning = DownWarning::MissingDown { file: up(V3, "t3") };
    assert!(
        events.contains(&DownEvent::Warning(warning.clone())),
        "{events:?}"
    );
    assert!(outcome.warnings.contains(&warning), "{outcome:?}");
    assert_eq!(
        reverting(&events),
        [down_file(V4, "t4"), down_file(V2, "t2")]
    );

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V3]);
    assert!(exists(&client, "mintswarm.t3").await);
    assert!(!exists(&client, "mintswarm.t2").await);
}

#[tokio::test]
async fn a_no_transaction_down_runs_outside_a_transaction_and_deletes_its_row_after() {
    let db = pg::database().await.expect("the test database is created");
    let files = vec![
        (up(V1, "base"), "CREATE TABLE base (id int);".to_owned()),
        (
            up(V2, "base_idx"),
            "-- migrate: no-transaction\nCREATE INDEX CONCURRENTLY base_idx ON base (id);\n"
                .to_owned(),
        ),
        (
            down_file(V2, "base_idx"),
            "-- migrate: no-transaction\nDROP INDEX CONCURRENTLY base_idx;\n".to_owned(),
        ),
    ];
    apply(db.config(), &tree(&files)).await.expect("applied");
    let client = connect(db.config()).await;
    assert!(exists(&client, "mintswarm.base_idx").await);

    let (result, _) = run(db.config(), &files, V1).await;
    result.expect("reverted");
    assert!(!exists(&client, "mintswarm.base_idx").await);
    assert_eq!(versions(&client).await, [V1]);
}

#[tokio::test]
async fn a_failing_no_transaction_down_keeps_its_row_and_says_the_revert_may_be_partial() {
    let db = pg::database().await.expect("the test database is created");
    let files = vec![
        (up(V1, "base"), "CREATE TABLE base (id int);".to_owned()),
        (
            up(V2, "pair"),
            "CREATE TABLE left_side (id int); CREATE TABLE right_side (id int);".to_owned(),
        ),
        (
            down_file(V2, "pair"),
            "-- migrate: no-transaction\nDROP TABLE left_side;\nSELECT 1/0;\n".to_owned(),
        ),
    ];
    apply(db.config(), &tree(&files)).await.expect("applied");

    let (result, _) = run(db.config(), &files, V1).await;
    let Err(error) = result else {
        panic!("the down fails: {result:?}");
    };
    let DownError::OutsideTransaction { file, reason, .. } = &error else {
        panic!("outside a transaction: {error:?}");
    };
    assert_eq!(*file, down_file(V2, "pair"));
    assert_eq!(*reason, OutsideFailure::Statement { line: 3 });

    let text = error.to_string();
    let phrase = "the revert may be partly applied";
    assert!(text.contains(phrase), "{text}");
    let rest = text.replace(phrase, "");
    assert!(!rest.contains("applied"), "{text}");
    for failure in [
        OutsideFailure::TransactionControl,
        OutsideFailure::Statement { line: 3 },
        OutsideFailure::Reset,
        OutsideFailure::Record,
    ] {
        assert!(!text.contains(&failure.to_string()), "{text}");
    }

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(!exists(&client, "mintswarm.left_side").await);
    assert!(exists(&client, "mintswarm.right_side").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn the_partial_revert_warning_comes_before_the_first_down_runs() {
    let db = pg::database().await.expect("the test database is created");
    let files =
        vec![
        (up(V1, "kind"), "CREATE TYPE kind AS ENUM ('old');".to_owned()),
        (
            up(V2, "kind_new"),
            "-- migrate: irreversible-enum mintswarm.kind.new\nALTER TYPE kind ADD VALUE 'new';\n"
                .to_owned(),
        ),
        (
            down_file(V2, "kind_new"),
            "-- The value stays.\nSELECT 1;\n".to_owned(),
        ),
        (up(V3, "uses"), "CREATE TABLE uses (k kind);".to_owned()),
        (down_file(V3, "uses"), "DROP TABLE uses;".to_owned()),
    ];
    apply(db.config(), &tree(&files)).await.expect("applied");

    let (result, events) = run(db.config(), &files, V1).await;
    result.expect("reverted");
    let warning = events
        .iter()
        .position(|event| {
            *event
                == DownEvent::Warning(DownWarning::PartialEnum {
                    file: up(V2, "kind_new"),
                    schema: "mintswarm".to_owned(),
                    type_name: "kind".to_owned(),
                    value: "new".to_owned(),
                })
        })
        .expect("the partial-revert warning is given");
    let first = events
        .iter()
        .position(|event| matches!(event, DownEvent::Reverting { .. }))
        .expect("a down file runs");
    assert!(warning < first, "{events:?}");
}

#[tokio::test]
async fn a_malformed_irreversible_enum_header_refuses_the_tree() {
    let db = pg::database().await.expect("the test database is created");
    let files = four();
    apply(db.config(), &tree(&files)).await.expect("applied");

    let bad = with(
        four(),
        &up(V4, "t4"),
        "-- migrate: irreversible-enum mintswarm.kind\nCREATE TABLE t4 (id int);",
    );
    let (result, events) = run(db.config(), &bad, V2).await;
    assert!(matches!(result, Err(DownError::Tree { .. })), "{result:?}");
    assert!(events.is_empty(), "{events:?}");
    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2, V3, V4]);
}

#[tokio::test]
async fn down_across_a_code_floor_or_a_baseline_is_refused_with_the_rebuild_advice() {
    let db = pg::database().await.expect("the test database is created");
    let files = four();
    apply(db.config(), &tree(&files)).await.expect("applied");
    let client = connect(db.config()).await;
    let ledger = format!("{LEDGER_SCHEMA}.{LEDGER_TABLE}");

    for (set, reset) in [
        ("floor_change = 455", "floor_change = NULL"),
        ("floor_commit = 'abc'", "floor_commit = NULL"),
        ("floor_source = 'main'", "floor_source = NULL"),
        ("kind = 'baseline'", "kind = 'migration'"),
    ] {
        client
            .execute(
                &format!("UPDATE {ledger} SET {set} WHERE version = $1"),
                &[&V3],
            )
            .await
            .expect("the row is marked");
        let (result, events) = run(db.config(), &files, V2).await;
        let Err(error) = result else {
            panic!("{set}: refused: {result:?}");
        };
        assert!(
            matches!(error, DownError::Crossing { .. }),
            "{set}: {error:?}"
        );
        assert!(
            error.to_string().contains("rebuild the database"),
            "{error}"
        );
        assert!(events.is_empty(), "{set}: {events:?}");
        assert_eq!(versions(&client).await, [V1, V2, V3, V4], "{set}");
        assert!(exists(&client, "mintswarm.t4").await, "{set}");
        client
            .execute(
                &format!("UPDATE {ledger} SET {reset} WHERE version = $1"),
                &[&V3],
            )
            .await
            .expect("the row is reset");
    }

    // A baseline row on the target is not crossed.
    client
        .execute(
            &format!("UPDATE {ledger} SET kind = 'baseline' WHERE version = $1"),
            &[&V2],
        )
        .await
        .expect("the target is marked");
    let (result, _) = run(db.config(), &files, V2).await;
    result.expect("reverted");
    assert_eq!(versions(&client).await, [V1, V2]);
}

#[tokio::test]
async fn a_failing_down_keeps_its_migration_and_stops_the_run() {
    let db = pg::database().await.expect("the test database is created");
    let files = with(four(), &down_file(V3, "t3"), "DROP TABLE t3; SELECT 1/0;");
    apply(db.config(), &tree(&files)).await.expect("applied");

    let (result, events) = run(db.config(), &files, V1).await;
    let Err(error) = result else {
        panic!("the down fails: {result:?}");
    };
    assert!(
        matches!(&error, DownError::Failed { file, .. } if *file == down_file(V3, "t3")),
        "{error:?}"
    );
    assert!(error.to_string().contains(&down_file(V3, "t3")), "{error}");
    assert_eq!(
        reverting(&events),
        [down_file(V4, "t4"), down_file(V3, "t3")]
    );

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2, V3]);
    assert!(exists(&client, "mintswarm.t3").await);
    assert!(exists(&client, "mintswarm.t2").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_delete_that_affects_no_row_stops_the_run() {
    let db = pg::database().await.expect("the test database is created");
    let steal = format!("DELETE FROM {LEDGER_SCHEMA}.{LEDGER_TABLE} WHERE version = '{V2}';");

    // Inside the transaction, the revert is rolled back with the delete.
    let files = with(
        four(),
        &down_file(V2, "t2"),
        &format!("{steal}\nDROP TABLE t2;"),
    );
    apply(db.config(), &tree(&files)).await.expect("applied");
    let (result, _) = run(db.config(), &files, V1).await;
    assert!(
        matches!(&result, Err(DownError::RowCount { file, rows: 0 }) if *file == down_file(V2, "t2")),
        "{result:?}"
    );
    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(exists(&client, "mintswarm.t2").await);
    assert!(lock_is_free(db.config()).await);

    // Outside a transaction, the file stops with the record reason.
    let db = pg::database().await.expect("the test database is created");
    let files = with(
        four(),
        &down_file(V2, "t2"),
        &format!("-- migrate: no-transaction\n{steal}\nDROP TABLE t2;\n"),
    );
    apply(db.config(), &tree(&files)).await.expect("applied");
    let (result, _) = run(db.config(), &files, V1).await;
    assert!(
        matches!(
            &result,
            Err(DownError::OutsideTransaction {
                reason: OutsideFailure::Record,
                ..
            })
        ),
        "{result:?}"
    );
    assert!(lock_is_free(db.config()).await);
}
