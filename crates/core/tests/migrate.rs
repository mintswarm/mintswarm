//! The migration runner against real databases: the ledger, the checks before any write, each
//! file in its own transaction or, with the no-transaction header, outside one, the session
//! lock, the code floors of code-floor headers with and without strict mode, and the read-only
//! plan. Runs only with `--features pg-tests` and a local Postgres or
//! container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Object, Pool, Runtime};
use mintswarm_core::migrations::{
    self, ApplyError, ApplyWarning, CODE_FLOOR_CUT_OVER, CodeFloors, Drift, LEDGER_SCHEMA,
    LEDGER_TABLE, MIGRATION_LOCK_KEY, NarrowingRefusal, Outcome, OutsideFailure, UnresolvedFloor,
    UnresolvedReason, plan, plan_database, recorded, validate,
};
use mintswarm_core::testing::merge_reads::{FAKE_SOURCE, FakeMergeReads, unscripted_floors};
use mintswarm_core::testing::pg;
use mintswarm_domain::hosting::{MergeReads, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};
use tokio_postgres::{Client, Config, NoTls};

/// Applies `tree` with code floors that have nothing scripted and strict mode off.
async fn apply(config: &Config, tree: &[(&str, &[u8])]) -> Result<Outcome, ApplyError> {
    apply_with(config, tree, &unscripted_floors()).await
}

/// Applies `tree` with the code floors `floors`.
async fn apply_with<M: MergeReads>(
    config: &Config,
    tree: &[(&str, &[u8])],
    floors: &CodeFloors<M>,
) -> Result<Outcome, ApplyError> {
    migrations::apply(config, tree, floors).await
}

/// A code floor as the migration ledger records it: `floor_change`, `floor_commit` and
/// `floor_source`.
type Floor = (Option<i64>, Option<String>, Option<String>);

/// Each migration ledger row's version and code floor, in version order.
async fn code_floors(client: &Client) -> Vec<(String, Floor)> {
    client
        .query(
            &format!(
                "SELECT version, floor_change, floor_commit, floor_source \
                 FROM {LEDGER_SCHEMA}.{LEDGER_TABLE} ORDER BY schema, version"
            ),
            &[],
        )
        .await
        .expect("the ledger is readable")
        .iter()
        .map(|row| (row.get(0), (row.get(1), row.get(2), row.get(3))))
        .collect()
}

/// A full commit id of one repeated character.
fn rev(c: char) -> RevId {
    RevId(c.to_string().repeat(40))
}

/// A ledger row as the tests compare it: schema, version, name, kind, sha256 in hex,
/// applied_at as text, compacted.
type Row = (String, String, String, String, String, String, bool);

/// The path of an up file of the `mintswarm` schema.
fn up(version: &str, name: &str) -> String {
    format!("mintswarm/migrations/{version}_{name}.up.sql")
}

/// A tree of `(path, text)` pairs as the runner takes it.
fn tree<'a>(files: &'a [(String, &'a str)]) -> Vec<(&'a str, &'a [u8])> {
    files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_bytes()))
        .collect()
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

/// The answer limit of the database plans.
const LIMIT: Duration = Duration::from_secs(30);

/// A pooled connection to the database of `config`.
async fn pooled(config: &Config) -> Object {
    Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(1)
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
        .get()
        .await
        .expect("the test database accepts connections")
}

async fn ledger(client: &Client) -> Vec<Row> {
    client
        .query(
            &format!(
                "SELECT schema, version, name, kind, encode(sha256, 'hex'), applied_at::text, \
                 compacted FROM {LEDGER_SCHEMA}.{LEDGER_TABLE} ORDER BY schema, version"
            ),
            &[],
        )
        .await
        .expect("the ledger is readable")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
                row.get(6),
            )
        })
        .collect()
}

/// The versions the ledger records.
async fn versions(client: &Client) -> Vec<String> {
    ledger(client).await.into_iter().map(|row| row.1).collect()
}

/// Whether a relation exists, by a name `to_regclass` reads.
async fn exists(client: &Client, relation: &str) -> bool {
    client
        .query_one("SELECT to_regclass($1) IS NOT NULL", &[&relation])
        .await
        .expect("the catalogue is readable")
        .get(0)
}

/// Whether a schema exists.
async fn schema_exists(client: &Client, schema: &str) -> bool {
    client
        .query_one("SELECT to_regnamespace($1) IS NOT NULL", &[&schema])
        .await
        .expect("the catalogue is readable")
        .get(0)
}

/// Whether an index exists and is valid, by a name `to_regclass` reads.
async fn index_is_valid(client: &Client, index: &str) -> bool {
    client
        .query_opt(
            "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass($1)",
            &[&index],
        )
        .await
        .expect("the catalogue is readable")
        .is_some_and(|row| row.get(0))
}

/// The pending up files of a plan.
fn pending_files(plan: &mintswarm_core::migrations::Plan<'_>) -> Vec<String> {
    plan.pending
        .iter()
        .map(|migration| migration.up.clone())
        .collect()
}

/// Adds a trigger to the ledger that runs `body` before each insert.
async fn ledger_trigger(client: &Client, body: &str) {
    client
        .batch_execute(&format!(
            "CREATE FUNCTION public.ledger_trigger() RETURNS trigger LANGUAGE plpgsql AS \
             $body$ BEGIN {body} RETURN NEW; END $body$;
             CREATE TRIGGER ledger_trigger BEFORE INSERT ON {LEDGER_SCHEMA}.{LEDGER_TABLE} \
             FOR EACH ROW EXECUTE FUNCTION public.ledger_trigger();"
        ))
        .await
        .expect("the trigger is created");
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

const V1: &str = "20260101000000";
const V2: &str = "20260102000000";
const V3: &str = "20260103000000";
const V4: &str = "20260104000000";

/// The header that runs a file outside a transaction.
const NO_TRANSACTION: &str = "-- migrate: no-transaction\n";

#[tokio::test]
async fn a_second_run_applies_nothing_and_keeps_the_ledger() {
    let db = pg::database().await.unwrap();
    let files = [
        (up(V1, "first"), "CREATE TABLE first (id int);"),
        (up(V2, "second"), "INSERT INTO first VALUES (1);"),
    ];
    let first = apply(db.config(), &tree(&files)).await.unwrap();
    let applied: Vec<&str> = first.applied.iter().map(|a| a.file.as_str()).collect();
    assert_eq!(applied, [files[0].0.as_str(), files[1].0.as_str()]);

    let client = connect(db.config()).await;
    let before = ledger(&client).await;
    let second = apply(db.config(), &tree(&files)).await.unwrap();
    assert!(second.applied.is_empty());
    assert_eq!(ledger(&client).await, before);
    let rows: i64 = client
        .query_one("SELECT count(*) FROM mintswarm.first", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn concurrent_runs_apply_each_file_once() {
    let db = pg::database().await.unwrap();
    let files = [
        (
            up(V1, "effects"),
            "CREATE TABLE effects (id int); SELECT pg_sleep(0.3);",
        ),
        (up(V2, "effect"), "INSERT INTO effects VALUES (1);"),
    ];
    let files = tree(&files);
    let (one, two) = tokio::join!(apply(db.config(), &files), apply(db.config(), &files));
    let (one, two) = (one.unwrap(), two.unwrap());
    let mut applied: Vec<String> = one
        .applied
        .iter()
        .chain(&two.applied)
        .map(|a| a.version.clone())
        .collect();
    applied.sort();
    assert_eq!(applied, [V1, V2]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    let rows: i64 = client
        .query_one("SELECT count(*) FROM mintswarm.effects", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn an_edited_file_refuses_the_run() {
    let db = pg::database().await.unwrap();
    let a = up(V1, "a");
    apply(
        db.config(),
        &tree(&[(a.clone(), "CREATE TABLE a (id int);")]),
    )
    .await
    .unwrap();

    let edited = [
        (a.clone(), "CREATE TABLE a (id bigint);"),
        (up(V2, "b"), "CREATE TABLE b (id int);"),
    ];
    let error = apply(db.config(), &tree(&edited)).await.unwrap_err();
    let ApplyError::Drift { drifts } = error else {
        panic!("expected a drift, got {error:?}");
    };
    assert_eq!(drifts, [Drift::Edited { file: a }]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1]);
    assert!(!exists(&client, "mintswarm.b").await);
}

#[tokio::test]
async fn a_renamed_file_refuses_the_run() {
    let db = pg::database().await.unwrap();
    let text = "CREATE TABLE a (id int);";
    apply(db.config(), &tree(&[(up(V1, "old_name"), text)]))
        .await
        .unwrap();

    let renamed = up(V1, "new_name");
    let files = [
        (renamed.clone(), text),
        (up(V2, "c"), "CREATE TABLE c (id int);"),
    ];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    let ApplyError::Drift { drifts } = error else {
        panic!("expected a drift, got {error:?}");
    };
    assert!(
        matches!(drifts.as_slice(), [Drift::Renamed { file, recorded_name, .. }]
            if *file == renamed && recorded_name == "old_name"),
        "{drifts:?}"
    );

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1]);
    assert!(!exists(&client, "mintswarm.c").await);
}

#[tokio::test]
async fn an_orphan_row_warns_and_the_run_proceeds() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "a"), "CREATE TABLE a (id int);");
    let b = (up(V2, "b"), "CREATE TABLE b (id int);");
    let c = (up(V3, "c"), "CREATE TABLE c (id int);");
    apply(db.config(), &tree(&[a.clone(), b])).await.unwrap();

    let outcome = apply(db.config(), &tree(&[a, c.clone()])).await.unwrap();
    assert!(
        outcome.warnings.contains(&ApplyWarning::Orphan {
            schema: "mintswarm".to_owned(),
            version: V2.to_owned(),
            name: "b".to_owned(),
        }),
        "{:?}",
        outcome.warnings
    );
    let applied: Vec<&str> = outcome.applied.iter().map(|a| a.file.as_str()).collect();
    assert_eq!(applied, [c.0.as_str()]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2, V3]);
    assert!(exists(&client, "mintswarm.c").await);
}

#[tokio::test]
async fn a_lower_unapplied_version_is_applied() {
    let db = pg::database().await.unwrap();
    let earlier = (up(V1, "earlier"), "CREATE TABLE earlier (id int);");
    let later = (up(V2, "later"), "CREATE TABLE later (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&later)))
        .await
        .unwrap();

    let outcome = apply(db.config(), &tree(&[earlier.clone(), later]))
        .await
        .unwrap();
    let applied: Vec<&str> = outcome.applied.iter().map(|a| a.file.as_str()).collect();
    assert_eq!(applied, [earlier.0.as_str()]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(exists(&client, "mintswarm.earlier").await);
}

#[tokio::test]
async fn a_failing_file_stops_the_run_and_applies_nothing_of_itself() {
    let db = pg::database().await.unwrap();
    let second = up(V2, "second");
    let files = [
        (up(V1, "first"), "CREATE TABLE a (id int);"),
        (second.clone(), "CREATE TABLE b (id int); SELECT 1/0;"),
        (up(V3, "third"), "CREATE TABLE c (id int);"),
    ];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    assert!(
        error.to_string().contains("nothing of it was applied"),
        "{error}"
    );
    let ApplyError::Failed { file, .. } = error else {
        panic!("expected a failed file, got {error:?}");
    };
    assert_eq!(file, second);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1]);
    assert!(exists(&client, "mintswarm.a").await);
    assert!(!exists(&client, "mintswarm.b").await);
    assert!(!exists(&client, "mintswarm.c").await);
}

/// Versions above the code floor cut-over that no real migration reaches.
const ABOVE_1: &str = "29990101000000";
const ABOVE_2: &str = "29990101000001";

#[test]
fn the_test_versions_are_above_the_cut_over() {
    assert!(ABOVE_1 > CODE_FLOOR_CUT_OVER);
    assert!(ABOVE_2 > CODE_FLOOR_CUT_OVER);
}

/// The objects of the code floor rule's headerless refusals, as displayed.
fn headerless(error: ApplyError) -> Vec<(String, String)> {
    let ApplyError::Narrowing { refusals } = error else {
        panic!("expected a code floor rule refusal, got {error:?}");
    };
    refusals
        .into_iter()
        .map(|refusal| match refusal {
            NarrowingRefusal::Headerless { file, object, .. } => (file, object.to_string()),
            NarrowingRefusal::Unsplit { .. } => panic!("expected a headerless refusal"),
        })
        .collect()
}

/// Code floors that resolve change 7 to `a…a`, strict.
fn floors_7() -> CodeFloors<FakeMergeReads> {
    FakeMergeReads::default()
        .merged(PrNumber(7), rev('a'))
        .floors(true)
}

#[tokio::test]
async fn a_headerless_narrowing_of_an_applied_table_above_the_cut_over_is_refused() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let drop = up(ABOVE_1, "drop_t");
    let files = [
        a,
        (up(V2, "additive"), "CREATE TABLE c (id int);"),
        (drop.clone(), "DROP TABLE t;"),
    ];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains("nothing was applied"), "{message}");
    let ApplyError::Narrowing { refusals } = error else {
        panic!("expected a code floor rule refusal, got {error:?}");
    };
    let [refusal @ NarrowingRefusal::Headerless { .. }] = refusals.as_slice() else {
        panic!("one headerless refusal: {refusals:?}");
    };
    let message = refusal.to_string();
    assert!(message.starts_with(&drop), "{message}");
    assert!(message.contains(CODE_FLOOR_CUT_OVER), "{message}");
    assert!(message.contains("-- migrate: code-floor #N"), "{message}");

    assert_eq!(ledger(&client).await, before);
    assert!(!exists(&client, "mintswarm.c").await);
    assert!(exists(&client, "mintswarm.t").await);
}

#[tokio::test]
async fn a_headerless_drop_above_the_cut_over_of_a_table_a_pending_file_renamed_is_refused() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let rename = format!("{FLOOR_7}ALTER TABLE t RENAME TO u;\n");
    let drop = up(ABOVE_1, "drop_u");
    let files = [
        a,
        (up(V2, "rename_t"), rename.as_str()),
        (drop.clone(), "DROP TABLE u;"),
    ];
    let floors = floors_7();
    let error = apply_with(db.config(), &tree(&files), &floors)
        .await
        .unwrap_err();
    assert_eq!(
        headerless(error),
        [(drop, "relation mintswarm.u".to_owned())]
    );
    assert_eq!(floors.reads().merge_commit_calls(), 0);
    assert_eq!(ledger(&client).await, before);
    assert!(exists(&client, "mintswarm.t").await);
    assert!(!exists(&client, "mintswarm.u").await);
}

#[tokio::test]
async fn a_headerless_drop_above_the_cut_over_in_a_schema_a_pending_file_renamed_is_refused() {
    let db = pg::database().await.unwrap();
    let a = (
        up(V1, "other"),
        "CREATE SCHEMA other; CREATE TABLE other.t (id int);",
    );
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let rename = format!("{FLOOR_7}ALTER SCHEMA other RENAME TO moved;\n");
    let drop = up(ABOVE_1, "drop_moved_t");
    let files = [
        a,
        (up(V2, "move_other"), rename.as_str()),
        (drop.clone(), "DROP TABLE moved.t;"),
    ];
    let error = apply_with(db.config(), &tree(&files), &floors_7())
        .await
        .unwrap_err();
    assert_eq!(headerless(error), [(drop, "relation moved.t".to_owned())]);
    assert_eq!(ledger(&client).await, before);
    assert!(exists(&client, "other.t").await);
    assert!(!schema_exists(&client, "moved").await);
}

/// A 70-byte name whose first 63 bytes are `prefix` repeated, then `tail`.
fn long_name(prefix: char, tail: &str) -> String {
    let name = format!("{}{tail}", prefix.to_string().repeat(63));
    assert_eq!(name.len(), 70);
    name
}

#[tokio::test]
async fn a_headerless_drop_above_the_cut_over_of_a_long_named_table_is_refused() {
    let db = pg::database().await.unwrap();
    let long = long_name('l', "_tailed");
    let create = format!("CREATE TABLE {long} (id int);");
    let a = (up(V1, "create_long"), create.as_str());
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;
    let stored = format!("mintswarm.{}", &long[..63]);
    assert!(exists(&client, &stored).await);

    let drop_text = format!("DROP TABLE {long};");
    let drop = up(ABOVE_1, "drop_long");
    let files = [a, (drop.clone(), drop_text.as_str())];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    assert_eq!(
        headerless(error),
        [(drop, format!("relation mintswarm.{long}"))]
    );
    assert_eq!(ledger(&client).await, before);
    assert!(exists(&client, &stored).await);
}

#[tokio::test]
async fn a_headerless_drop_above_the_cut_over_of_a_long_rename_target_is_refused() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let target = long_name('r', "_aaaaaa");
    let other = long_name('r', "_bbbbbb");
    let rename = format!("{FLOOR_7}ALTER TABLE t RENAME TO {target};\n");
    let drop_text = format!("DROP TABLE {other};");
    let drop = up(ABOVE_1, "drop_long");
    let files = [
        a,
        (up(V2, "rename_t"), rename.as_str()),
        (drop.clone(), drop_text.as_str()),
    ];
    let error = apply_with(db.config(), &tree(&files), &floors_7())
        .await
        .unwrap_err();
    assert_eq!(
        headerless(error),
        [(drop, format!("relation mintswarm.{other}"))]
    );
    assert_eq!(ledger(&client).await, before);
    assert!(exists(&client, "mintswarm.t").await);
}

#[tokio::test]
async fn a_headerless_cascade_drop_above_the_cut_over_of_a_schema_a_pending_file_moved_a_table_into_is_refused()
 {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let moved = format!("{FLOOR_7}CREATE SCHEMA s; ALTER TABLE t SET SCHEMA s;\n");
    let drop = up(ABOVE_2, "drop_s");
    let files = [
        a,
        (up(ABOVE_1, "move_t"), moved.as_str()),
        (drop.clone(), "DROP SCHEMA s CASCADE;"),
    ];
    let error = apply_with(db.config(), &tree(&files), &floors_7())
        .await
        .unwrap_err();
    assert_eq!(
        headerless(error),
        [(drop, "the objects DROP SCHEMA CASCADE reaches".to_owned())]
    );
    assert_eq!(ledger(&client).await, before);
    assert!(exists(&client, "mintswarm.t").await);
    assert!(!schema_exists(&client, "s").await);
}

#[tokio::test]
async fn a_headerless_narrowing_above_the_cut_over_of_each_applied_class_is_refused() {
    let db = pg::database().await.unwrap();
    let a = (
        up(V1, "objects"),
        "CREATE TABLE t (id int, name text);\n\
         CREATE TYPE d AS ENUM ('a');\n\
         CREATE DOMAIN dm AS int CONSTRAINT p CHECK (VALUE > 0);\n\
         CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$;\n\
         CREATE SCHEMA s;\n\
         CREATE EXTENSION pgcrypto;",
    );
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let narrow = up(ABOVE_1, "narrow_each");
    let files = [
        a,
        (
            narrow.clone(),
            "ALTER TABLE t DROP COLUMN id;\n\
             DROP TYPE d;\n\
             ALTER DOMAIN dm RENAME CONSTRAINT p TO q;\n\
             DROP FUNCTION f();\n\
             DROP SCHEMA s;\n\
             DROP EXTENSION pgcrypto;",
        ),
    ];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    let objects: Vec<String> = headerless(error)
        .into_iter()
        .map(|(file, object)| {
            assert_eq!(file, narrow);
            object
        })
        .collect();
    assert_eq!(
        objects,
        [
            "column mintswarm.t.id",
            "type mintswarm.d",
            "constraint p on mintswarm.dm",
            "function mintswarm.f",
            "schema s",
            "extension pgcrypto",
        ]
    );
    assert_eq!(ledger(&client).await, before);
    assert!(exists(&client, "mintswarm.t").await);
    assert!(schema_exists(&client, "s").await);
}

#[tokio::test]
async fn a_headerless_narrowing_of_an_applied_table_at_the_cut_over_is_applied() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();

    let files = [a, (up(CODE_FLOOR_CUT_OVER, "drop_t"), "DROP TABLE t;")];
    let outcome = apply(db.config(), &tree(&files)).await.unwrap();
    assert_eq!(outcome.applied.len(), 1);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, CODE_FLOOR_CUT_OVER]);
    assert!(!exists(&client, "mintswarm.t").await);
}

#[tokio::test]
async fn narrowing_a_table_created_in_the_same_run_is_applied() {
    let db = pg::database().await.unwrap();
    let files = [
        (up(ABOVE_1, "create_t"), "CREATE TABLE t (id int);"),
        (up(ABOVE_2, "drop_t"), "DROP TABLE t;"),
    ];
    let outcome = apply(db.config(), &tree(&files)).await.unwrap();
    assert_eq!(outcome.applied.len(), 2);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [ABOVE_1, ABOVE_2]);
    assert!(!exists(&client, "mintswarm.t").await);

    let db = pg::database().await.unwrap();
    let files = [(
        up(ABOVE_1, "create_t2"),
        "CREATE TABLE t2 (id int); CREATE UNIQUE INDEX t2_id ON t2 (id);",
    )];
    let outcome = apply(db.config(), &tree(&files)).await.unwrap();
    assert_eq!(outcome.applied.len(), 1);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [ABOVE_1]);
    assert!(exists(&client, "mintswarm.t2_id").await);
}

#[tokio::test]
async fn an_advisory_on_an_applied_table_is_a_warning() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();
    let check = "ALTER TABLE t ADD CONSTRAINT c CHECK (id > 0);";
    let files = [a.clone(), (up(V2, "check_t"), check)];
    let outcome = apply(db.config(), &tree(&files)).await.unwrap();
    let advisories: Vec<String> = outcome
        .warnings
        .iter()
        .filter_map(|warning| match warning {
            ApplyWarning::Advisory(notice) => Some(notice.to_string()),
            _ => None,
        })
        .collect();
    let [advisory] = advisories.as_slice() else {
        panic!("one advisory: {:?}", outcome.warnings);
    };
    assert!(advisory.starts_with(&up(V2, "check_t")), "{advisory}");
    assert!(advisory.contains("relation mintswarm.t"), "{advisory}");

    let db = pg::database().await.unwrap();
    let files = [a, (up(V2, "check_t"), check)];
    let outcome = apply(db.config(), &tree(&files)).await.unwrap();
    assert_eq!(outcome.applied.len(), 2);
    assert!(
        !outcome
            .warnings
            .iter()
            .any(|warning| matches!(warning, ApplyWarning::Advisory(_))),
        "{:?}",
        outcome.warnings
    );
}

#[tokio::test]
async fn a_pending_file_that_cannot_be_split_is_refused_below_the_cut_over() {
    let db = pg::database().await.unwrap();
    let unsplit = up(V2, "unsplit");
    let files = [
        (up(V1, "create_a"), "CREATE TABLE a (id int);"),
        (unsplit.clone(), "CREATE TABLE b (id int); SELECT 'open"),
    ];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    let ApplyError::Narrowing { refusals } = error else {
        panic!("expected a code floor rule refusal, got {error:?}");
    };
    let [NarrowingRefusal::Unsplit { file, .. }] = refusals.as_slice() else {
        panic!("one unsplit refusal: {refusals:?}");
    };
    assert_eq!(file, &unsplit);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(!exists(&client, "mintswarm.a").await);
    assert!(!exists(&client, "mintswarm.b").await);
}

#[tokio::test]
async fn files_land_in_their_schema_and_the_ledger_has_its_shape() {
    let db = pg::database().await.unwrap();
    apply(
        db.config(),
        &tree(&[(up(V1, "plain"), "CREATE TABLE plain (id int);")]),
    )
    .await
    .unwrap();

    let client = connect(db.config()).await;
    assert!(exists(&client, "mintswarm.plain").await);
    assert!(!exists(&client, "public.plain").await);

    let columns: Vec<String> = client
        .query(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
            &[&LEDGER_SCHEMA, &LEDGER_TABLE],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        columns,
        [
            "schema",
            "version",
            "name",
            "kind",
            "sha256",
            "applied_at",
            "compacted",
            "floor_change",
            "floor_commit",
            "floor_source",
        ]
    );
    assert!(!columns.iter().any(|column| column == "adopted"));

    let checks: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_constraint \
             WHERE conrelid = to_regclass($1) AND contype = 'c'",
            &[&format!("{LEDGER_SCHEMA}.{LEDGER_TABLE}")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(checks, 0);

    let row = &ledger(&client).await[0];
    assert_eq!(
        (
            row.0.as_str(),
            row.1.as_str(),
            row.2.as_str(),
            row.3.as_str()
        ),
        ("mintswarm", V1, "plain", "migration")
    );
    assert!(!row.6);
    assert_eq!(
        code_floors(&client).await,
        [(V1.to_owned(), (None, None, None))]
    );
}

#[tokio::test]
async fn another_key_does_not_block_and_the_lock_is_released() {
    let db = pg::database().await.unwrap();
    let config = db.config();

    let holder = connect(config).await;
    holder
        .execute("SELECT pg_advisory_lock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .unwrap();
    assert!(!lock_is_free(config).await);
    holder
        .execute("SELECT pg_advisory_unlock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .unwrap();

    holder
        .execute("SELECT pg_advisory_lock($1)", &[&(MIGRATION_LOCK_KEY ^ 1)])
        .await
        .unwrap();
    let files = [(up(V1, "a"), "CREATE TABLE a (id int);")];
    let run = tokio::time::timeout(Duration::from_secs(10), apply(config, &tree(&files))).await;
    assert!(matches!(run, Ok(Ok(_))), "{run:?}");
    assert!(lock_is_free(config).await);

    let failing = [
        files[0].clone(),
        (up(V2, "bad"), "SELECT * FROM no_such_table;"),
    ];
    let error = apply(config, &tree(&failing)).await.unwrap_err();
    assert!(matches!(error, ApplyError::Failed { .. }), "{error:?}");
    assert!(lock_is_free(config).await);
}

#[tokio::test]
async fn the_helper_builds_through_apply() {
    let files = [
        (up(V1, "a"), "CREATE TABLE a (id int);"),
        (up(V2, "b"), "CREATE TABLE b (id int);"),
    ];
    let (db, outcome) = pg::migrated_database(&tree(&files)).await.unwrap();
    let applied: Vec<&str> = outcome.applied.iter().map(|a| a.file.as_str()).collect();
    assert_eq!(applied, [files[0].0.as_str(), files[1].0.as_str()]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(exists(&client, "mintswarm.a").await);
    assert!(exists(&client, "mintswarm.b").await);
}

#[tokio::test]
async fn a_file_ending_in_rollback_gets_no_ledger_row() {
    let db = pg::database().await.unwrap();
    let file = up(V1, "rolls_back");
    let files = [(file.clone(), "CREATE TABLE x (id int); ROLLBACK;")];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("part of it may have been applied"),
        "{error}"
    );
    let ApplyError::Escaped { file: named, .. } = error else {
        panic!("expected an escaped transaction, got {error:?}");
    };
    assert_eq!(named, file);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(!exists(&client, "mintswarm.x").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_commit_mid_file_gets_no_ledger_row() {
    let db = pg::database().await.unwrap();
    let file = up(V1, "commits");
    let files = [(
        file.clone(),
        "CREATE TABLE y (id int); COMMIT; CREATE TABLE z (id int);",
    )];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    let ApplyError::Escaped { file: named, .. } = error else {
        panic!("expected an escaped transaction, got {error:?}");
    };
    assert_eq!(named, file);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(exists(&client, "mintswarm.y").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_commit_before_a_failure_is_not_reported_as_nothing_applied() {
    let db = pg::database().await.unwrap();
    let file = up(V1, "commits_then_fails");
    let files = [(file.clone(), "CREATE TABLE y (id int); COMMIT; SELECT 1/0;")];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    assert!(
        !error.to_string().contains("nothing of it was applied"),
        "{error}"
    );
    let ApplyError::Escaped { file: named, .. } = error else {
        panic!("expected an escaped transaction, got {error:?}");
    };
    assert_eq!(named, file);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(exists(&client, "mintswarm.y").await);
}

#[tokio::test]
async fn a_failure_before_the_files_own_commit_gets_no_ledger_row() {
    let db = pg::database().await.unwrap();
    let file = up(V1, "fails_then_commits");
    let files = [(file.clone(), "CREATE TABLE a (id int); SELECT 1/0; COMMIT;")];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    let ApplyError::Escaped { file: named, .. } = error else {
        panic!("expected an escaped transaction, got {error:?}");
    };
    assert_eq!(named, file);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(!exists(&client, "mintswarm.a").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn the_database_plan_lists_the_pending_files_and_writes_nothing() {
    let db = pg::database().await.unwrap();
    let files = [
        (up(V1, "a"), "CREATE TABLE a (id int);"),
        (up(V2, "b"), "CREATE TABLE b (id int);"),
        (up(V3, "c"), "CREATE TABLE c (id int);"),
    ];
    apply(db.config(), &tree(&files[..1])).await.unwrap();

    let client = connect(db.config()).await;
    let before = ledger(&client).await;
    let head = tree(&files);
    let report = validate(&head).unwrap();
    let plan = plan_database(pooled(db.config()).await, LIMIT, &report, &head)
        .await
        .unwrap();
    assert_eq!(
        pending_files(&plan),
        [files[1].0.clone(), files[2].0.clone()]
    );
    assert!(plan.orphans.is_empty());
    assert_eq!(ledger(&client).await, before);
}

#[tokio::test]
async fn the_plan_of_a_never_migrated_database_creates_nothing() {
    let db = pg::database().await.unwrap();
    let files = [
        (up(V1, "a"), "CREATE TABLE a (id int);"),
        (up(V2, "b"), "CREATE TABLE b (id int);"),
    ];
    let client = connect(db.config()).await;
    let head = tree(&files);
    let report = validate(&head).unwrap();
    let plan = plan_database(pooled(db.config()).await, LIMIT, &report, &head)
        .await
        .unwrap();
    assert_eq!(
        pending_files(&plan),
        [files[0].0.clone(), files[1].0.clone()]
    );
    assert!(!schema_exists(&client, LEDGER_SCHEMA).await);
}

#[tokio::test]
async fn the_plan_of_a_migrated_database_is_empty() {
    let db = pg::database().await.unwrap();
    let files = [
        (up(V1, "a"), "CREATE TABLE a (id int);"),
        (up(V2, "b"), "CREATE TABLE b (id int);"),
    ];
    let head = tree(&files);
    apply(db.config(), &head).await.unwrap();

    let report = validate(&head).unwrap();
    let plan = plan_database(pooled(db.config()).await, LIMIT, &report, &head)
        .await
        .unwrap();
    assert!(plan.pending.is_empty());
    assert!(plan.orphans.is_empty());
}

#[tokio::test]
async fn the_plan_is_what_apply_runs() {
    let db = pg::database().await.unwrap();
    let files = [
        (up(V1, "a"), "CREATE TABLE a (id int);"),
        (up(V2, "b"), "CREATE TABLE b (id int);"),
        (up(V3, "c"), "CREATE TABLE c (id int);"),
        (up(V4, "d"), "CREATE TABLE d (id int);"),
    ];
    let base_files = [files[0].clone(), files[2].clone()];
    let base = tree(&base_files);
    let head = tree(&files);
    apply(db.config(), &base).await.unwrap();

    let base_report = validate(&base).unwrap();
    let report = validate(&head).unwrap();
    let plan = plan(&report, &head, &recorded(&base_report, &base)).unwrap();
    let outcome = apply(db.config(), &head).await.unwrap();
    let applied: Vec<String> = outcome.applied.iter().map(|a| a.file.clone()).collect();
    assert_eq!(applied, pending_files(&plan));
    assert_eq!(applied, [files[1].0.clone(), files[3].0.clone()]);
}

#[tokio::test]
async fn a_no_transaction_file_runs_outside_a_transaction_and_gets_its_row() {
    let db = pg::database().await.unwrap();
    let index = format!(
        "{NO_TRANSACTION}CREATE TABLE t (id int);\nCREATE INDEX CONCURRENTLY t_idx ON t (id);\n"
    );
    let files = [
        (up(V1, "index"), index.as_str()),
        (up(V2, "after"), "CREATE TABLE after_index (id int);"),
    ];
    let outcome = apply(db.config(), &tree(&files)).await.unwrap();
    assert_eq!(outcome.applied.len(), 2);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(index_is_valid(&client, "mintswarm.t_idx").await);
    assert!(exists(&client, "mintswarm.after_index").await);
    assert!(!exists(&client, "public.after_index").await);
}

#[tokio::test]
async fn concurrent_runs_over_a_concurrent_index_both_succeed() {
    let db = pg::database().await.unwrap();
    let index = format!("{NO_TRANSACTION}CREATE INDEX CONCURRENTLY t_idx ON t (id);\n");
    let files = [
        (
            up(V1, "table"),
            "CREATE TABLE t (id int); SELECT pg_sleep(0.3);",
        ),
        (up(V2, "index"), index.as_str()),
    ];
    let files = tree(&files);
    let (one, two) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(apply(db.config(), &files), apply(db.config(), &files))
    })
    .await
    .expect("the two runs do not deadlock");
    let (one, two) = (one.unwrap(), two.unwrap());
    let mut applied: Vec<String> = one
        .applied
        .iter()
        .chain(&two.applied)
        .map(|a| a.version.clone())
        .collect();
    applied.sort();
    assert_eq!(applied, [V1, V2]);

    let client = connect(db.config()).await;
    assert_eq!(versions(&client).await, [V1, V2]);
    assert!(index_is_valid(&client, "mintswarm.t_idx").await);
}

#[tokio::test]
async fn a_failing_no_transaction_file_may_be_partly_applied_and_gets_no_row() {
    let db = pg::database().await.unwrap();
    let file = up(V1, "fails");
    let text = format!("{NO_TRANSACTION}CREATE TABLE u (id int);\nSELECT 1/0;\n");
    let error = apply(db.config(), &tree(&[(file.clone(), text.as_str())]))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("may have been applied"),
        "{error}"
    );
    let ApplyError::OutsideTransaction {
        file: named,
        reason: OutsideFailure::Statement { .. },
        ..
    } = error
    else {
        panic!("expected a failed statement outside a transaction, got {error:?}");
    };
    assert_eq!(named, file);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(exists(&client, "mintswarm.u").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_no_transaction_file_with_transaction_control_is_refused() {
    let db = pg::database().await.unwrap();
    let file = up(V1, "controls");
    let text = format!("{NO_TRANSACTION}BEGIN; CREATE TABLE v (id int); COMMIT;\n");
    let error = apply(db.config(), &tree(&[(file.clone(), text.as_str())]))
        .await
        .unwrap_err();
    assert!(
        !error.to_string().contains("may have been applied"),
        "{error}"
    );
    let ApplyError::OutsideTransaction {
        file: named,
        reason: OutsideFailure::TransactionControl,
        ..
    } = error
    else {
        panic!("expected refused transaction control, got {error:?}");
    };
    assert_eq!(named, file);

    let client = connect(db.config()).await;
    assert!(versions(&client).await.is_empty());
    assert!(!exists(&client, "mintswarm.v").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_refused_ledger_row_after_a_no_transaction_file_is_reported_as_applied_without_row() {
    let db = pg::database().await.unwrap();
    let first = (up(V1, "first"), "CREATE TABLE first (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&first)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    ledger_trigger(&client, "RAISE EXCEPTION 'refused';").await;

    let text = format!("{NO_TRANSACTION}CREATE TABLE w (id int);\n");
    let files = [first, (up(V2, "w"), text.as_str())];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    assert!(
        !error.to_string().contains("may have been applied"),
        "{error}"
    );
    assert!(
        matches!(
            error,
            ApplyError::OutsideTransaction {
                reason: OutsideFailure::Record,
                ..
            }
        ),
        "{error:?}"
    );

    assert_eq!(versions(&client).await, [V1]);
    assert!(exists(&client, "mintswarm.w").await);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn a_lost_ledger_reply_after_a_no_transaction_file_is_an_unknown_outcome() {
    let db = pg::database().await.unwrap();
    let first = (up(V1, "first"), "CREATE TABLE first (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&first)))
        .await
        .unwrap();
    let client = connect(db.config()).await;
    ledger_trigger(
        &client,
        "PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(1);",
    )
    .await;

    let file = up(V2, "w");
    let text = format!("{NO_TRANSACTION}CREATE TABLE w (id int);\n");
    let files = [first, (file.clone(), text.as_str())];
    let error = apply(db.config(), &tree(&files)).await.unwrap_err();
    assert!(
        !matches!(error, ApplyError::OutsideTransaction { .. }),
        "{error:?}"
    );
    let ApplyError::OutcomeUnknown { file: named, .. } = error else {
        panic!("expected an unknown outcome, got {error:?}");
    };
    assert_eq!(named, file);

    assert_eq!(versions(&client).await, [V1]);
}

/// The header that names change 7 as a file's code floor.
const FLOOR_7: &str = "-- migrate: code-floor #7\n";

#[tokio::test]
async fn a_headered_file_records_its_change_merge_commit_and_source() {
    let db = pg::database().await.unwrap();
    let transactional = format!("{FLOOR_7}CREATE TABLE floored (id int);\n");
    let outside = format!(
        "{NO_TRANSACTION}{FLOOR_7}CREATE INDEX CONCURRENTLY floored_idx ON floored (id);\n"
    );
    let files = [
        (up(V1, "floored"), transactional.as_str()),
        (up(V2, "floored_idx"), outside.as_str()),
    ];
    let floors = FakeMergeReads::default()
        .merged(PrNumber(7), rev('a'))
        .floors(true);
    let outcome = apply_with(db.config(), &tree(&files), &floors)
        .await
        .unwrap();
    assert_eq!(outcome.applied.len(), 2);
    assert!(
        !outcome
            .warnings
            .iter()
            .any(|warning| matches!(warning, ApplyWarning::CodeFloor(_))),
        "{:?}",
        outcome.warnings
    );
    assert_eq!(floors.reads().merge_commit_calls(), 1);

    let client = connect(db.config()).await;
    let floor = (Some(7), Some(rev('a').0), Some(FAKE_SOURCE.to_owned()));
    assert_eq!(
        code_floors(&client).await,
        [(V1.to_owned(), floor.clone()), (V2.to_owned(), floor)]
    );
}

#[tokio::test]
async fn an_up_to_date_database_makes_no_merge_read() {
    let db = pg::database().await.unwrap();
    let text = format!("{FLOOR_7}CREATE TABLE floored (id int);\n");
    let files = [(up(V1, "floored"), text.as_str())];
    let first = FakeMergeReads::default()
        .merged(PrNumber(7), rev('a'))
        .floors(true);
    apply_with(db.config(), &tree(&files), &first)
        .await
        .unwrap();
    assert_eq!(first.reads().merge_commit_calls(), 1);

    let second = FakeMergeReads::default()
        .failing_merge_commit(RepoReadError::Unexpected)
        .floors(true);
    let outcome = apply_with(db.config(), &tree(&files), &second)
        .await
        .unwrap();
    assert!(outcome.applied.is_empty());
    assert_eq!(second.reads().merge_commit_calls(), 0);
}

/// Applies V1, then runs V2, plain, and V3, headered with change 7, with `floors`, strict. The
/// run must refuse with the code floors error naming V3 before any file runs, and leave the
/// migration ledger as it was.
async fn assert_strict_refusal(floors: &CodeFloors<FakeMergeReads>, reason: UnresolvedReason) {
    let db = pg::database().await.expect("a test database");
    let first = (up(V1, "first"), "CREATE TABLE first (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&first)))
        .await
        .expect("the first file is applied");
    let client = connect(db.config()).await;
    let before = ledger(&client).await;

    let floored = up(V3, "floored");
    let text = format!("{FLOOR_7}CREATE TABLE floored (id int);\n");
    let files = [
        first,
        (up(V2, "plain"), "CREATE TABLE plain (id int);"),
        (floored.clone(), text.as_str()),
    ];
    let error = apply_with(db.config(), &tree(&files), floors)
        .await
        .expect_err("strict mode refuses the run");
    assert!(error.to_string().contains("nothing was applied"), "{error}");
    let ApplyError::CodeFloors {
        repository,
        unresolved,
    } = error
    else {
        panic!("expected a code floors refusal, got {error:?}");
    };
    assert_eq!(repository, FAKE_SOURCE);
    assert_eq!(
        unresolved,
        [UnresolvedFloor {
            file: floored,
            change: 7,
            repository: FAKE_SOURCE.to_owned(),
            reason,
        }]
    );
    assert!(!exists(&client, "mintswarm.plain").await);
    assert!(!exists(&client, "mintswarm.floored").await);
    assert_eq!(ledger(&client).await, before);
    assert!(lock_is_free(db.config()).await);
}

#[tokio::test]
async fn strict_mode_refuses_an_unmerged_change_before_any_file_runs() {
    let floors = FakeMergeReads::default()
        .not_merged(PrNumber(7))
        .floors(true);
    assert_strict_refusal(&floors, UnresolvedReason::NotMerged).await;
}

#[tokio::test]
async fn strict_mode_refuses_a_failed_or_missing_read_before_any_file_runs() {
    let limited = RepoReadError::RateLimited { retry_after: None };
    let failing = FakeMergeReads::default()
        .merged(PrNumber(7), rev('a'))
        .failing_merge_commit(limited.clone())
        .floors(true);
    assert_strict_refusal(&failing, UnresolvedReason::Read(limited)).await;

    let missing = FakeMergeReads::default().floors(true);
    assert_strict_refusal(
        &missing,
        UnresolvedReason::Read(RepoReadError::Inaccessible),
    )
    .await;
}

#[tokio::test]
async fn without_strict_mode_an_unresolved_change_is_recorded_with_no_commit() {
    let db = pg::database().await.unwrap();
    let transactional = format!("{FLOOR_7}CREATE TABLE floored (id int);\n");
    let outside = format!(
        "{NO_TRANSACTION}-- migrate: code-floor #8\nCREATE INDEX CONCURRENTLY floored_idx ON floored (id);\n"
    );
    let files = [
        (up(V1, "floored"), transactional.as_str()),
        (up(V2, "floored_idx"), outside.as_str()),
    ];
    let floors = FakeMergeReads::default()
        .not_merged(PrNumber(7))
        .floors(false);
    let outcome = apply_with(db.config(), &tree(&files), &floors)
        .await
        .unwrap();
    assert_eq!(outcome.applied.len(), 2);
    let warned: Vec<(String, i64)> = outcome
        .warnings
        .iter()
        .filter_map(|warning| match warning {
            ApplyWarning::CodeFloor(floor) => Some((floor.file.clone(), floor.change)),
            _ => None,
        })
        .collect();
    assert_eq!(warned, [(files[0].0.clone(), 7), (files[1].0.clone(), 8)]);

    let client = connect(db.config()).await;
    assert_eq!(
        code_floors(&client).await,
        [
            (V1.to_owned(), (Some(7), None, Some(FAKE_SOURCE.to_owned()))),
            (V2.to_owned(), (Some(8), None, Some(FAKE_SOURCE.to_owned()))),
        ]
    );
}

#[tokio::test]
async fn a_file_without_the_header_records_no_code_floor() {
    let db = pg::database().await.unwrap();
    let floored = format!("{FLOOR_7}CREATE TABLE floored (id int);\n");
    let files = [
        (up(V1, "plain"), "CREATE TABLE plain (id int);"),
        (up(V2, "floored"), floored.as_str()),
    ];
    let floors = FakeMergeReads::default()
        .merged(PrNumber(7), rev('a'))
        .floors(true);
    apply_with(db.config(), &tree(&files), &floors)
        .await
        .unwrap();

    let client = connect(db.config()).await;
    let rows = code_floors(&client).await;
    assert_eq!(rows[0], (V1.to_owned(), (None, None, None)));
    assert_eq!(rows[1].1.0, Some(7));
}

#[tokio::test]
async fn a_headered_narrowing_of_an_applied_table_is_applied_and_records_its_code_floor() {
    let db = pg::database().await.unwrap();
    let a = (up(V1, "create_t"), "CREATE TABLE t (id int);");
    apply(db.config(), &tree(std::slice::from_ref(&a)))
        .await
        .unwrap();

    let text = format!("{FLOOR_7}DROP TABLE t;\n");
    let files = [a, (up(ABOVE_1, "drop_t"), text.as_str())];
    let floors = floors_7();
    let outcome = apply_with(db.config(), &tree(&files), &floors)
        .await
        .unwrap();
    assert_eq!(outcome.applied.len(), 1);
    assert_eq!(floors.reads().merge_commit_calls(), 1);

    let client = connect(db.config()).await;
    assert!(!exists(&client, "mintswarm.t").await);
    assert_eq!(
        code_floors(&client).await,
        [
            (V1.to_owned(), (None, None, None)),
            (
                ABOVE_1.to_owned(),
                (Some(7), Some(rev('a').0), Some(FAKE_SOURCE.to_owned()))
            ),
        ]
    );
}
