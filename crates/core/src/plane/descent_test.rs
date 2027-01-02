//! The descent gate on real databases: through the gated [`migrations::apply`] that bare
//! `migrate` and the leader's start run, through [`migrations::descend`] that `serve` runs before
//! it uses the database and after it applies, and through [`start_tree`], the start over a tree
//! with code-floor headers, which the embedded tree lacks.
//!
//! Each ledger is seeded through ungated floors, as an earlier binary recorded it, and each
//! check runs on floors built with the gate.

use std::time::Duration;

use mintswarm_domain::hosting::{Ancestry, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};
use tokio::sync::watch;
use tokio_postgres::{Client, Config, NoTls};

use super::{Intervals, Readiness, StartError, start_tree};
use crate::migrations::{
    self, ApplyError, CodeFloors, DescentReason, MIGRATION_LOCK_KEY, UnresolvedReason,
};
use crate::testing::merge_reads::FakeMergeReads;
use crate::testing::pg;

/// A file with the code-floor header of change 7.
const FLOORED: &str = "mintswarm/migrations/20990101000000_floored.up.sql";
/// A file with the code-floor header of change 8.
const FLOORED_8: &str = "mintswarm/migrations/20990101000100_floored_8.up.sql";
/// A file with the code-floor header of change 9.
const FLOORED_9: &str = "mintswarm/migrations/20990101000200_floored_9.up.sql";
/// A file without the header, pending after the seeded ones.
const PLAIN: &str = "mintswarm/migrations/20990102000000_plain.up.sql";

const FLOORED_SQL: &str = "-- migrate: code-floor #7\nCREATE TABLE descent_floored (id int);\n";
const FLOORED_8_SQL: &str = "-- migrate: code-floor #8\nCREATE TABLE descent_floored_8 (id int);\n";
const FLOORED_9_SQL: &str = "-- migrate: code-floor #9\nCREATE TABLE descent_floored_9 (id int);\n";
const PLAIN_SQL: &str = "CREATE TABLE descent_plain (id int);\n";

/// How long a test waits for a check that must end.
const WITHIN: Duration = Duration::from_secs(30);

fn rev(c: char) -> RevId {
    RevId(c.to_string().repeat(40))
}

/// The embedded tree with `extra` added, leaked to `'static` for [`start_tree`].
fn tree(extra: &[(&'static str, &'static str)]) -> &'static [(&'static str, &'static [u8])] {
    let mut files: Vec<(&'static str, &'static [u8])> = migrations::embedded().to_vec();
    files.extend(extra.iter().map(|(path, text)| (*path, text.as_bytes())));
    files.sort_by_key(|(path, _)| *path);
    Box::leak(files.into_boxed_slice())
}

/// The version of the up file `path`.
fn version(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or_default();
    name.split('_').next().unwrap_or_default()
}

/// A fresh database with `files` applied through ungated floors on `reads`.
async fn seeded(reads: FakeMergeReads, files: &[(&'static str, &'static str)]) -> pg::TestDatabase {
    let db = pg::database().await.expect("the test database is created");
    migrations::apply(db.config(), tree(files), &reads.floors(false))
        .await
        .expect("the ledger is seeded");
    db
}

/// The gated floors of `reads` for the build commit `b`.
fn gated(reads: FakeMergeReads) -> CodeFloors<FakeMergeReads> {
    reads.floors(false).with_gate(Some(rev('b')))
}

async fn connect(config: &Config) -> Client {
    let (client, connection) = config
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// The `floor_commit` of the ledger row of `path`'s version, `None` when it is empty; panics
/// when there is no row.
async fn floor_commit(client: &Client, path: &str) -> Option<String> {
    client
        .query_one(
            "SELECT floor_commit FROM mintswarm_migrations.ledger WHERE version = $1",
            &[&version(path)],
        )
        .await
        .expect("the row exists")
        .get(0)
}

/// Whether the ledger has a row for `path`'s version.
async fn recorded(client: &Client, path: &str) -> bool {
    client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM mintswarm_migrations.ledger WHERE version = $1)",
            &[&version(path)],
        )
        .await
        .expect("the ledger is read")
        .get(0)
}

/// Whether the table `mintswarm.<name>` exists.
async fn table(client: &Client, name: &str) -> bool {
    client
        .query_one(
            "SELECT to_regclass($1) IS NOT NULL",
            &[&format!("mintswarm.{name}")],
        )
        .await
        .expect("the catalogue is read")
        .get(0)
}

/// [`start_tree`] on `config` with no projects.
async fn start_with(
    config: &Config,
    floors: &CodeFloors<FakeMergeReads>,
    tree: &'static [(&'static str, &'static [u8])],
) -> Result<super::Leader, StartError> {
    let (readiness, _seen) = watch::channel(Readiness::default());
    tokio::time::timeout(
        WITHIN,
        start_tree(config, &[], &readiness, Intervals::default(), floors, tree),
    )
    .await
    .expect("the start ends")
}

/// The refusal's reason of a refused apply or descend.
fn reason(error: ApplyError) -> DescentReason {
    match error {
        ApplyError::Descent(refusal) => refusal.reason,
        other => panic!("expected a descent refusal, got {other:?}"),
    }
}

/// The refusal's reason of a refused start.
fn start_reason(error: StartError) -> DescentReason {
    match error {
        StartError::Migrate(error) => reason(error),
        other => panic!("expected a refused migration, got {other:?}"),
    }
}

#[tokio::test]
async fn no_code_floor_row_passes_without_a_build_commit() {
    let db = pg::database().await.expect("the test database is created");
    let floors = FakeMergeReads::default().floors(false).with_gate(None);
    migrations::descend(db.config(), &floors)
        .await
        .expect("a database without a ledger passes");
    let leader = start_with(db.config(), &floors, migrations::embedded())
        .await
        .expect("the start passes without a ledger");
    drop(leader);
    migrations::apply(db.config(), migrations::embedded(), &floors)
        .await
        .expect("a ledger without a code floor row passes");
    let leader = start_with(db.config(), &floors, migrations::embedded())
        .await
        .expect("the start passes again");
    drop(leader);
    assert_eq!(floors.reads().merge_commit_calls(), 0);
    assert_eq!(floors.reads().ancestry_calls(), 0);
}

#[tokio::test]
async fn a_descendant_build_migrates_and_starts() {
    let db = seeded(
        FakeMergeReads::default().merged(PrNumber(7), rev('a')),
        &[(FLOORED, FLOORED_SQL)],
    )
    .await;
    let floors =
        gated(FakeMergeReads::default().with_ancestry(rev('b'), rev('a'), Ancestry::Descends));
    let next = tree(&[(FLOORED, FLOORED_SQL), (PLAIN, PLAIN_SQL)]);
    let outcome = migrations::apply(db.config(), next, &floors)
        .await
        .expect("a descendant build migrates");
    assert_eq!(outcome.applied.len(), 1);
    let leader = start_with(db.config(), &floors, next)
        .await
        .expect("a descendant build starts");
    drop(leader);
    let client = connect(db.config()).await;
    assert!(recorded(&client, PLAIN).await);
}

#[tokio::test]
async fn a_non_descendant_build_refuses_and_applies_nothing() {
    let db = seeded(
        FakeMergeReads::default().merged(PrNumber(7), rev('a')),
        &[(FLOORED, FLOORED_SQL)],
    )
    .await;
    let floors = gated(FakeMergeReads::default().with_ancestry(
        rev('b'),
        rev('a'),
        Ancestry::DoesNotDescend,
    ));
    let next = tree(&[(FLOORED, FLOORED_SQL), (PLAIN, PLAIN_SQL)]);
    let refused = migrations::apply(db.config(), next, &floors)
        .await
        .expect_err("a non-descendant build refuses to migrate");
    assert_eq!(reason(refused), DescentReason::DoesNotDescend);
    let refused = start_with(db.config(), &floors, next)
        .await
        .expect_err("a non-descendant build refuses to start");
    assert_eq!(start_reason(refused), DescentReason::DoesNotDescend);
    let client = connect(db.config()).await;
    assert!(!recorded(&client, PLAIN).await);
    assert!(!table(&client, "descent_plain").await);
}

#[tokio::test]
async fn a_row_applied_after_a_first_check_is_still_refused() {
    let db = seeded(FakeMergeReads::default(), &[]).await;
    let floors = gated(FakeMergeReads::default().with_ancestry(
        rev('b'),
        rev('a'),
        Ancestry::DoesNotDescend,
    ));
    migrations::descend(db.config(), &floors)
        .await
        .expect("the first check finds no code floor row");
    // Another binary applies a code floor row after the first check.
    migrations::apply(
        db.config(),
        tree(&[(FLOORED, FLOORED_SQL)]),
        &FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .floors(false),
    )
    .await
    .expect("the other binary applies its row");
    let refused = migrations::apply(
        db.config(),
        tree(&[(FLOORED, FLOORED_SQL), (PLAIN, PLAIN_SQL)]),
        &floors,
    )
    .await
    .expect_err("the check under the lock sees the new row");
    assert_eq!(reason(refused), DescentReason::DoesNotDescend);
    let client = connect(db.config()).await;
    assert!(!recorded(&client, PLAIN).await);
}

#[tokio::test]
async fn an_empty_floor_commit_is_filled_in_and_then_passes() {
    let unmerged = || FakeMergeReads::default().not_merged(PrNumber(7));
    let resolving = || {
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends)
    };

    // Through the check under the lock.
    let db = seeded(unmerged(), &[(FLOORED, FLOORED_SQL)]).await;
    let client = connect(db.config()).await;
    assert_eq!(floor_commit(&client, FLOORED).await, None);
    let floors = gated(resolving());
    migrations::apply(
        db.config(),
        tree(&[(FLOORED, FLOORED_SQL), (PLAIN, PLAIN_SQL)]),
        &floors,
    )
    .await
    .expect("the resolved row passes");
    assert_eq!(floor_commit(&client, FLOORED).await, Some(rev('a').0));
    assert!(recorded(&client, PLAIN).await);

    // Through the check on its own connection.
    let db = seeded(unmerged(), &[(FLOORED, FLOORED_SQL)]).await;
    let client = connect(db.config()).await;
    let floors = gated(resolving());
    migrations::descend(db.config(), &floors)
        .await
        .expect("the resolved row passes");
    assert_eq!(floor_commit(&client, FLOORED).await, Some(rev('a').0));
    assert_eq!(floors.reads().merge_commit_calls(), 1);
}

#[tokio::test]
async fn an_unresolvable_row_refuses_to_migrate_and_start() {
    let db = seeded(
        FakeMergeReads::default().not_merged(PrNumber(7)),
        &[(FLOORED, FLOORED_SQL)],
    )
    .await;
    let next = tree(&[(FLOORED, FLOORED_SQL), (PLAIN, PLAIN_SQL)]);
    let floors = gated(FakeMergeReads::default().not_merged(PrNumber(7)));
    let refused = migrations::apply(db.config(), next, &floors)
        .await
        .expect_err("the unresolved row refuses the migration");
    assert_eq!(
        reason(refused),
        DescentReason::Unresolved(UnresolvedReason::NotMerged)
    );
    let refused = start_with(db.config(), &floors, next)
        .await
        .expect_err("the unresolved row refuses the start");
    assert_eq!(
        start_reason(refused),
        DescentReason::Unresolved(UnresolvedReason::NotMerged)
    );
    let failing = gated(
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .failing_ancestry(RepoReadError::Unexpected),
    );
    let refused = migrations::descend(db.config(), &failing)
        .await
        .expect_err("a failed ancestry read refuses");
    assert_eq!(
        reason(refused),
        DescentReason::Ancestry(RepoReadError::Unexpected)
    );
    let client = connect(db.config()).await;
    assert!(!recorded(&client, PLAIN).await);
}

#[tokio::test]
async fn one_start_asks_each_commit_once() {
    let files = [
        (FLOORED, FLOORED_SQL),
        (FLOORED_8, FLOORED_8_SQL),
        (FLOORED_9, FLOORED_9_SQL),
    ];
    let db = seeded(
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .merged(PrNumber(8), rev('a'))
            .merged(PrNumber(9), rev('c')),
        &files,
    )
    .await;
    let floors = gated(
        FakeMergeReads::default()
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends)
            .with_ancestry(rev('b'), rev('c'), Ancestry::Descends),
    );
    // serve's order: the gate task's check, then the start's check under the lock and its check
    // after applying.
    migrations::descend(db.config(), &floors)
        .await
        .expect("the first check passes");
    assert_eq!(floors.reads().ancestry_calls(), 2);
    assert_eq!(floors.reads().merge_commit_calls(), 0);
    let leader = start_with(db.config(), &floors, tree(&files))
        .await
        .expect("the start passes");
    drop(leader);
    assert_eq!(floors.reads().ancestry_calls(), 2);
    assert_eq!(floors.reads().merge_commit_calls(), 0);
}

#[tokio::test]
async fn start_refuses_after_applying_a_row_it_does_not_descend_from() {
    let db = pg::database().await.expect("the test database is created");
    let floors = gated(
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::DoesNotDescend),
    );
    let refused = start_with(db.config(), &floors, tree(&[(FLOORED, FLOORED_SQL)]))
        .await
        .expect_err("the check after applying refuses");
    assert_eq!(start_reason(refused), DescentReason::DoesNotDescend);
    let client = connect(db.config()).await;
    assert_eq!(floor_commit(&client, FLOORED).await, Some(rev('a').0));
    assert!(table(&client, "descent_floored").await);
}

#[tokio::test]
async fn descend_waits_for_the_migration_lock_without_holding_the_memo() {
    let db = seeded(
        FakeMergeReads::default().not_merged(PrNumber(7)),
        &[(FLOORED, FLOORED_SQL)],
    )
    .await;
    let holder = connect(db.config()).await;
    holder
        .execute("SELECT pg_advisory_lock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .expect("the migration lock is free");
    let floors = gated(
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends),
    );
    let descending = migrations::descend(db.config(), &floors);
    tokio::pin!(descending);
    let resolved = async {
        while floors.reads().merge_commit_calls() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Several of the lock's polls, with the write-back still waiting for it.
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    tokio::select! {
        ended = &mut descending => panic!("descend ended while the lock was held: {ended:?}"),
        () = resolved => {}
    }
    assert!(
        floors.memo.try_lock().is_ok(),
        "the memo is free while descend waits for the migration lock"
    );
    let client = connect(db.config()).await;
    assert_eq!(floor_commit(&client, FLOORED).await, None);
    holder
        .execute("SELECT pg_advisory_unlock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .expect("the lock is released");
    tokio::time::timeout(WITHIN, descending)
        .await
        .expect("descend ends once the lock is free")
        .expect("the resolved row passes");
    assert_eq!(floor_commit(&client, FLOORED).await, Some(rev('a').0));
}

#[tokio::test]
async fn a_concurrent_apply_and_descend_on_one_start_both_end() {
    let db = seeded(
        FakeMergeReads::default().not_merged(PrNumber(7)),
        &[(FLOORED, FLOORED_SQL)],
    )
    .await;
    let floors = gated(
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends),
    );
    let next = tree(&[(FLOORED, FLOORED_SQL), (PLAIN, PLAIN_SQL)]);
    let (applied, descended) = tokio::time::timeout(WITHIN, async {
        tokio::join!(
            migrations::apply(db.config(), next, &floors),
            migrations::descend(db.config(), &floors),
        )
    })
    .await
    .expect("neither waits on the other for good");
    applied.expect("the apply passes");
    descended.expect("the descend passes");
    assert_eq!(floors.reads().merge_commit_calls(), 1);
    assert_eq!(floors.reads().ancestry_calls(), 1);
    let client = connect(db.config()).await;
    assert_eq!(floor_commit(&client, FLOORED).await, Some(rev('a').0));
    assert!(recorded(&client, PLAIN).await);
}
