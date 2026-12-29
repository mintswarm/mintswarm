//! The work-item DAG specification, `mintswarm_core::testing::item_dag`, run against
//! `PgItemDag`, and the Postgres store's own guarantees: the migration's keys, foreign keys and
//! index, the cascades, the `item_sources` migration's down and up, every write path waiting
//! for `JOB_QUEUE_LOCK_KEY`, the lock-free reads not waiting for it, `append_events` waiting
//! for `WATCH_LOG_LOCK_KEY` under the queue's lock wait, and each locked transaction reporting
//! its lock wait.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::item_dag::sources::SourceItem;
use mintswarm_core::item_dag::{
    ItemCursor, ItemDag, ItemFilter, ItemQuery, ItemSelect, ItemWrite, LockedItems, PgItemDag,
    PullCursor, PullFilter, PullQuery, TrackedItems, TrackedItemsError,
};
use mintswarm_core::migrations;
use mintswarm_core::observe::{TIMESTAMPTZ_MAX_MICROS, TIMESTAMPTZ_MIN_MICROS};
use mintswarm_core::queue::{JOB_QUEUE_LOCK_KEY, LockReport, LockWait, PgJobQueue};
use mintswarm_core::store::RowVersion;
use mintswarm_core::testing::item_dag::{
    self as spec, ITEMS_PAGE_SQL, OTHER_PROJECT, PROJECT, PULL_ONE_SQL, PULLS_PAGE_SQL, full_row,
    key,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{Filter, ITEM_CHANGED_KIND, PgWatchLog, WATCH_LOG_LOCK_KEY, WatchLog};
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{PullKey, PullPhase};
use mintswarm_domain::item_dag::{Edge, EdgeKind, ItemRow, ItemState, NodeKind, RowWrite};
use mintswarm_proto::watch::v1::{Subject, WatchEvent, WatchFilter};
use tokio_postgres::{Client, NoTls};

const DEADLINE: Duration = Duration::from_secs(10);

/// The statement every locked transaction waits in.
const LOCK_STATEMENT: &str = "SELECT pg_advisory_xact_lock($1)";

async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A fresh migrated database holding the project, with its decision tracker and code
/// repository, the DAG on it, and an admin connection.
async fn setup() -> (TestDatabase, PgItemDag, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = admin(&db).await;
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'o/r', 'tracking', 'default'); \
             INSERT INTO mintswarm.project_repositories (project_id, repo_key, host, repository) \
             VALUES ('{PROJECT}', 'code', 'github', 'o/r');"
        ))
        .await
        .expect("the test database answers");
    let pool = pool(&db);
    (db, PgItemDag::new(pool), admin)
}

async fn postgres() -> PgItemDag {
    setup().await.1
}

/// The DAG on a database from [`setup`] that holds the second project too, for the sweep's
/// project-wide cases; the other cases read the projects, so their database holds only the one.
async fn postgres_with_other_project() -> PgItemDag {
    let (_, dag, admin) = setup().await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&OTHER_PROJECT],
        )
        .await
        .expect("the test database answers");
    dag
}

#[tokio::test]
async fn item_reads_fields_and_edges() {
    spec::item_reads_fields_and_edges(postgres).await;
}

#[tokio::test]
async fn item_reads_a_stub() {
    spec::item_reads_a_stub(postgres).await;
}

#[tokio::test]
async fn node_kinds_and_issue_type_read_back() {
    spec::node_kinds_and_issue_type_read_back(postgres).await;
}

#[tokio::test]
async fn stubs_and_demoted_rows_hold_no_issue_type() {
    spec::stubs_and_demoted_rows_hold_no_issue_type(postgres).await;
}

#[tokio::test]
async fn tracker_fields_read_back() {
    spec::tracker_fields_read_back(postgres).await;
}

#[tokio::test]
async fn tracker_marks_stamp_keep_and_clear() {
    spec::tracker_marks_stamp_keep_and_clear(postgres).await;
}

#[tokio::test]
async fn stubs_and_demoted_rows_hold_no_tracker_fields() {
    spec::stubs_and_demoted_rows_hold_no_tracker_fields(postgres).await;
}

#[tokio::test]
async fn a_tracker_only_update_raises_row_version() {
    spec::a_tracker_only_update_raises_row_version(postgres).await;
}

#[tokio::test]
async fn item_of_an_absent_key_is_none() {
    spec::item_of_an_absent_key_is_none(postgres).await;
}

#[tokio::test]
async fn open_blockers_counts_open_and_unknown_plus_unread() {
    spec::open_blockers_counts_open_and_unknown_plus_unread(postgres).await;
}

#[tokio::test]
async fn lock_free_reads_see_committed_state_only() {
    spec::lock_free_reads_see_committed_state_only(postgres).await;
}

#[tokio::test]
async fn full_row_write_creates_stubs_for_absent_targets() {
    spec::full_row_write_creates_stubs_for_absent_targets(postgres).await;
}

#[tokio::test]
async fn stub_no_edge_points_at_is_deleted() {
    spec::stub_no_edge_points_at_is_deleted(postgres).await;
}

#[tokio::test]
async fn demoted_row_pointed_at_becomes_a_stub() {
    spec::demoted_row_pointed_at_becomes_a_stub(postgres).await;
}

#[tokio::test]
async fn demoted_row_nobody_points_at_is_deleted() {
    spec::demoted_row_nobody_points_at_is_deleted(postgres).await;
}

#[tokio::test]
async fn update_upgrades_a_stub_in_place() {
    spec::update_upgrades_a_stub_in_place(postgres).await;
}

#[tokio::test]
async fn update_writes_bookkeeping_by_its_mark() {
    spec::update_writes_bookkeeping_by_its_mark(postgres).await;
}

#[tokio::test]
async fn admitted_permission_is_kept_beside_judged_with_and_cleared_on_demotion() {
    spec::admitted_permission_is_kept_beside_judged_with_and_cleared_on_demotion(postgres).await;
}

#[tokio::test]
async fn unchanged_write_stamps_the_row() {
    spec::unchanged_write_stamps_the_row(postgres).await;
}

#[tokio::test]
async fn stale_row_version_conflicts_and_leaves_the_row() {
    spec::stale_row_version_conflicts_and_leaves_the_row(postgres).await;
}

#[tokio::test]
async fn insert_of_a_taken_key_conflicts() {
    spec::insert_of_a_taken_key_conflicts(postgres).await;
}

#[tokio::test]
async fn update_of_a_missing_row_is_not_found() {
    spec::update_of_a_missing_row_is_not_found(postgres).await;
}

#[tokio::test]
async fn conflict_leaves_the_transaction_usable() {
    spec::conflict_leaves_the_transaction_usable(postgres).await;
}

#[tokio::test]
async fn dropped_transaction_leaves_nothing() {
    spec::dropped_transaction_leaves_nothing(postgres).await;
}

#[tokio::test]
async fn sources_add_once_and_read_back() {
    spec::sources_add_once_and_read_back(postgres).await;
}

#[tokio::test]
async fn sources_need_a_full_row() {
    spec::sources_need_a_full_row(postgres).await;
}

#[tokio::test]
async fn sources_survive_a_demotion_and_go_with_the_row() {
    spec::sources_survive_a_demotion_and_go_with_the_row(postgres).await;
}

#[tokio::test]
async fn dropped_transaction_leaves_no_sources() {
    spec::dropped_transaction_leaves_no_sources(postgres).await;
}

#[tokio::test]
async fn malformed_writes_are_invalid() {
    spec::malformed_writes_are_invalid(postgres).await;
}

#[tokio::test]
async fn pull_rows_read_back_and_write_by_version() {
    spec::pull_rows_read_back_and_write_by_version(postgres).await;
}

#[tokio::test]
async fn pull_marks_stamp_and_keep() {
    spec::pull_marks_stamp_and_keep(postgres).await;
}

#[tokio::test]
async fn a_full_row_insert_links_pulls_naming_it() {
    spec::a_full_row_insert_links_pulls_naming_it(postgres).await;
}

#[tokio::test]
async fn a_stub_promoted_to_full_links_pulls_naming_it() {
    spec::a_stub_promoted_to_full_links_pulls_naming_it(postgres).await;
}

#[tokio::test]
async fn a_demotion_to_a_stub_clears_pull_links() {
    spec::a_demotion_to_a_stub_clears_pull_links(postgres).await;
}

#[tokio::test]
async fn a_demotion_that_deletes_the_row_clears_pull_links() {
    spec::a_demotion_that_deletes_the_row_clears_pull_links(postgres).await;
}

#[tokio::test]
async fn a_link_to_no_full_row_is_invalid_and_delete_pull_reports_the_row() {
    spec::a_link_to_no_full_row_is_invalid_and_delete_pull_reports_the_row(postgres).await;
}

#[tokio::test]
async fn item_writes_report_the_pull_rows_they_link_and_unlink() {
    spec::item_writes_report_the_pull_rows_they_link_and_unlink(postgres).await;
}

/// A pool of up to four connections to `db`.
fn pool(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// The DAG of [`setup`] and a watch log on the same database.
async fn postgres_with_watch_log() -> (PgItemDag, Arc<PgWatchLog>) {
    let (db, dag, _) = setup().await;
    let log = PgWatchLog::new(pool(&db))
        .await
        .expect("the watch log opens");
    (dag, Arc::new(log))
}

#[tokio::test]
async fn appended_events_reach_the_watch_log_on_commit_only() {
    spec::appended_events_reach_the_watch_log_on_commit_only(postgres_with_watch_log).await;
}

#[tokio::test]
async fn projects_list_and_page() {
    spec::projects_list_and_page(postgres).await;
}

#[tokio::test]
async fn list_returns_full_rows_newest_first_with_edges_and_pulls() {
    spec::list_returns_full_rows_newest_first_with_edges_and_pulls(postgres).await;
}

#[tokio::test]
async fn list_refs_carry_state_and_depth() {
    spec::list_refs_carry_state_and_depth(postgres).await;
}

#[tokio::test]
async fn list_filters_narrow_and_combine() {
    spec::list_filters_narrow_and_combine(postgres).await;
}

#[tokio::test]
async fn list_pages_repeat_no_row_under_inserts() {
    spec::list_pages_repeat_no_row_under_inserts(postgres).await;
}

#[tokio::test]
async fn pulls_filter_order_and_page() {
    spec::pulls_filter_order_and_page(postgres).await;
}

#[tokio::test]
async fn lock_free_pull_matches_the_locked_read() {
    spec::lock_free_pull_matches_the_locked_read(postgres).await;
}

#[tokio::test]
async fn reads_of_an_unknown_project_or_key_find_nothing() {
    spec::reads_of_an_unknown_project_or_key_find_nothing(postgres).await;
}

/// The column names of `array`, a catalogue query's one `text[]` result.
async fn names(client: &Client, query: &str) -> Vec<Vec<String>> {
    client
        .query(query, &[])
        .await
        .expect("the catalogue answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn migration_creates_item_dag_tables_keys_and_index() {
    let (_db, _dag, admin) = setup().await;
    let constraint_columns = |table: &str, kind: &str| {
        format!(
            "SELECT array_agg(a.attname::text ORDER BY k.ord) FROM pg_constraint c \
             CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum \
             WHERE c.conrelid = 'mintswarm.{table}'::regclass AND c.contype = '{kind}' \
             GROUP BY c.oid ORDER BY 1"
        )
    };
    assert_eq!(
        names(&admin, &constraint_columns("item_dag_nodes", "p")).await,
        [["project_id", "repository", "issue"]]
    );
    assert_eq!(
        names(&admin, &constraint_columns("item_dag_edges", "p")).await,
        [[
            "project_id",
            "kind",
            "src_repository",
            "src_issue",
            "dst_repository",
            "dst_issue"
        ]]
    );
    assert_eq!(
        names(&admin, &constraint_columns("item_dag_nodes", "f")).await,
        [["project_id"]]
    );
    let foreign = admin
        .query(
            "SELECT c.confrelid::regclass::text, c.confdeltype::text, \
             array_agg(a.attname::text ORDER BY k.ord) FROM pg_constraint c \
             CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum \
             WHERE c.conrelid = 'mintswarm.item_dag_edges'::regclass AND c.contype = 'f' \
             GROUP BY c.oid, c.confrelid, c.confdeltype ORDER BY 3",
            &[],
        )
        .await
        .expect("the catalogue answers");
    let foreign: Vec<(String, String, Vec<String>)> = foreign
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let nodes = "mintswarm.item_dag_nodes".to_owned();
    let cascade = "c".to_owned();
    let columns = |end: &str| {
        vec![
            "project_id".to_owned(),
            format!("{end}_repository"),
            format!("{end}_issue"),
        ]
    };
    assert_eq!(
        foreign,
        [
            (nodes.clone(), cascade.clone(), columns("dst")),
            (nodes, cascade, columns("src")),
        ]
    );
    assert_eq!(
        names(
            &admin,
            "SELECT array_agg(a.attname::text ORDER BY k.ord) FROM pg_index i \
             JOIN pg_class c ON c.oid = i.indexrelid \
             CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) \
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
             WHERE c.relname = 'item_dag_edges_dst' \
             AND i.indrelid = 'mintswarm.item_dag_edges'::regclass GROUP BY c.oid"
        )
        .await,
        [["project_id", "dst_repository", "dst_issue", "kind"]]
    );
}

/// The down migration of `20261212141759_item_dag_issue_type`.
const ISSUE_TYPE_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261212141759_item_dag_issue_type.down.sql");

#[tokio::test]
async fn down_migration_clears_goal_and_idea_kinds() {
    let (_db, dag, admin) = setup().await;
    let rows = [
        (1, "Task", NodeKind::Implementation),
        (2, "Goal", NodeKind::Goal),
        (3, "Idea", NodeKind::Idea),
    ];
    let mut tx = dag.begin().await.expect("begin");
    for (issue, issue_type, kind) in rows {
        let row = ItemRow {
            issue_type: Some(issue_type.to_owned()),
            kind: Some(kind),
            admissible: kind.work().is_some(),
            ..full_row(key(issue))
        };
        tx.write(ItemWrite::new(key(issue), RowWrite::Insert(row), None))
            .await
            .expect("a seed write");
    }
    tx.commit().await.expect("commit of the seed");

    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {ISSUE_TYPE_DOWN} COMMIT;"
        ))
        .await
        .expect("the down migration applies");
    let column: bool = admin
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = 'item_dag_nodes' \
             AND column_name = 'issue_type')",
            &[],
        )
        .await
        .expect("the catalogue answers")
        .get(0);
    assert!(!column, "the down migration drops issue_type");
    let kinds: Vec<(i64, Option<String>)> = admin
        .query(
            "SELECT issue, kind FROM mintswarm.item_dag_nodes ORDER BY issue",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        kinds,
        [(1, Some("implementation".to_owned())), (2, None), (3, None)]
    );
}

fn blocked_by(issue: u64) -> Edge {
    Edge {
        kind: EdgeKind::BlockedBy,
        to: key(issue),
    }
}

fn insert(issue: u64, edges: impl IntoIterator<Item = Edge>) -> ItemWrite {
    ItemWrite::new(key(issue), RowWrite::Insert(full_row(key(issue))), None)
        .with_edges(edges.into_iter().collect())
}

/// Applies `writes` in one locked transaction and commits it.
async fn seed(dag: &PgItemDag, writes: impl IntoIterator<Item = ItemWrite>) {
    let mut tx = dag.begin().await.expect("begin");
    for write in writes {
        tx.write(write).await.expect("a seed write");
    }
    tx.commit().await.expect("commit of a seed");
}

/// The number of edges, and of edges naming a row that is not there.
async fn edges(admin: &Client) -> (i64, i64) {
    let row = admin
        .query_one(
            "SELECT count(*), count(*) FILTER (WHERE NOT EXISTS (\
             SELECT 1 FROM mintswarm.item_dag_nodes n WHERE n.project_id = e.project_id \
             AND n.repository = e.src_repository AND n.issue = e.src_issue) OR NOT EXISTS (\
             SELECT 1 FROM mintswarm.item_dag_nodes n WHERE n.project_id = e.project_id \
             AND n.repository = e.dst_repository AND n.issue = e.dst_issue)) \
             FROM mintswarm.item_dag_edges e",
            &[],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn deleted_rows_take_their_edges_by_cascade() {
    let (_db, dag, admin) = setup().await;
    seed(
        &dag,
        [
            insert(5, [blocked_by(6)]),
            insert(1, [blocked_by(2), blocked_by(3)]),
            insert(4, [blocked_by(3), blocked_by(5)]),
        ],
    )
    .await;
    assert_eq!(edges(&admin).await, (5, 0));
    // The store's deletion: #1 goes with its two edges, and #2 with it.
    seed(
        &dag,
        [ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        )],
    )
    .await;
    assert_eq!(edges(&admin).await, (3, 0));
    // The schema's cascade: deleting #5 takes the edge to it and the edge from it.
    admin
        .execute(
            "DELETE FROM mintswarm.item_dag_nodes \
             WHERE project_id = $1 AND repository = 'o/r' AND issue = 5",
            &[&PROJECT],
        )
        .await
        .unwrap();
    assert_eq!(edges(&admin).await, (1, 0));
}

/// The migration that adds `item_sources`.
const ITEM_SOURCES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261228235511_item_sources.up.sql");
const ITEM_SOURCES_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261228235511_item_sources.down.sql");

/// The pairs `item_sources` holds, as `(issue, source repository, source issue)`, in order.
async fn source_rows(admin: &Client) -> Vec<(i64, String, i64)> {
    admin
        .query(
            "SELECT issue, source_repository, source_issue FROM mintswarm.item_sources \
             ORDER BY issue, source_repository, source_issue",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

/// Adds the source `up/stream#<source>` to the row of `issue`, and commits.
async fn add_source(dag: &PgItemDag, issue: u64, source: u64) -> u64 {
    let mut tx = dag.begin().await.expect("begin");
    let added = tx
        .add_sources(
            &key(issue),
            &BTreeSet::from([SourceItem::new("up/stream", IssueNumber(source))]),
        )
        .await
        .expect("an add");
    tx.commit().await.expect("commit");
    added
}

#[tokio::test]
async fn item_sources_migration_reverts_and_applies_again() {
    let (_db, dag, admin) = setup().await;
    seed(&dag, [insert(1, [blocked_by(2)]), insert(3, [])]).await;
    assert_eq!(add_source(&dag, 1, 7).await, 1);

    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {ITEM_SOURCES_DOWN} COMMIT;"
        ))
        .await
        .expect("the down migration applies");
    let table: Option<String> = admin
        .query_one("SELECT to_regclass('mintswarm.item_sources')::text", &[])
        .await
        .expect("the catalogue answers")
        .get(0);
    assert_eq!(table, None, "the down migration drops item_sources");
    assert_eq!(edges(&admin).await, (1, 0));
    let nodes: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.item_dag_nodes", &[])
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(nodes, 3, "the node rows stay");

    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {ITEM_SOURCES_UP} COMMIT;"
        ))
        .await
        .expect("the up migration applies over the node rows");
    assert!(source_rows(&admin).await.is_empty());
    assert_eq!(add_source(&dag, 3, 8).await, 1);
    assert_eq!(source_rows(&admin).await, [(3, "up/stream".to_owned(), 8)]);
}

#[tokio::test]
async fn deleting_a_node_row_deletes_its_sources() {
    let (_db, dag, admin) = setup().await;
    seed(&dag, [insert(1, []), insert(2, [])]).await;
    add_source(&dag, 1, 7).await;
    add_source(&dag, 2, 8).await;
    admin
        .execute(
            "DELETE FROM mintswarm.item_dag_nodes \
             WHERE project_id = $1 AND repository = 'o/r' AND issue = 1",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    assert_eq!(source_rows(&admin).await, [(2, "up/stream".to_owned(), 8)]);
}

#[tokio::test]
async fn item_sources_refuse_an_upper_case_source_repository() {
    let (_db, dag, admin) = setup().await;
    seed(&dag, [insert(1, [])]).await;
    let refused = admin
        .execute(
            "INSERT INTO mintswarm.item_sources \
             (project_id, repository, issue, source_repository, source_issue) \
             VALUES ($1, 'o/r', 1, 'Up/Stream', 7)",
            &[&PROJECT],
        )
        .await;
    assert!(
        refused.is_err(),
        "the CHECK keeps the repository lower case"
    );
}

/// Holds the key on `admin` in an open transaction.
async fn hold(admin: &Client) {
    admin
        .batch_execute(&format!(
            "BEGIN; SELECT pg_advisory_xact_lock({JOB_QUEUE_LOCK_KEY})"
        ))
        .await
        .expect("the test database answers");
}

async fn release(admin: &Client) {
    admin
        .batch_execute("ROLLBACK")
        .await
        .expect("the test database answers");
}

/// The session waiting on the advisory lock in the lock statement, once there is one, seen from
/// `observer`, a connection outside the holder's transaction.
async fn waiter(observer: &Client) -> i32 {
    let begun = Instant::now();
    loop {
        let row = observer
            .query_opt(
                "SELECT pid FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND wait_event = 'advisory' AND query = $1",
                &[&LOCK_STATEMENT],
            )
            .await
            .expect("the test database answers");
        if let Some(row) = row {
            return row.get(0);
        }
        assert!(begun.elapsed() < DEADLINE, "no session waits on the key");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Everything the two tables hold, as text, to see whether a write touched them.
async fn tables(observer: &Client) -> String {
    observer
        .query_one(
            "SELECT coalesce((SELECT string_agg(n::text, ';' ORDER BY n::text) \
             FROM mintswarm.item_dag_nodes n), '') || '|' || \
             coalesce((SELECT string_agg(e::text, ';' ORDER BY e::text) \
             FROM mintswarm.item_dag_edges e), '')",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

type Call = Pin<Box<dyn Future<Output = Result<(), TrackedItemsError>> + Send>>;

/// A locked transaction applying `write` and committing.
fn call(dag: &PgItemDag, write: ItemWrite) -> Call {
    let dag = dag.clone();
    Box::pin(async move {
        let mut tx = dag.begin().await?;
        tx.write(write).await?;
        tx.commit().await
    })
}

#[tokio::test]
async fn every_write_path_waits_for_the_queue_lock() {
    let (db, dag, admin) = setup().await;
    let observer = self::admin(&db).await;
    seed(
        &dag,
        [insert(1, [blocked_by(2)]), insert(3, []), insert(4, [])],
    )
    .await;
    let mut updated = full_row(key(1));
    updated.state = ItemState::Closed;
    let calls = [
        ("insert", insert(9, [blocked_by(10)])),
        (
            "update",
            ItemWrite::new(key(1), RowWrite::Update(updated), Some(RowVersion::FIRST)),
        ),
        (
            "demotion",
            ItemWrite::new(
                key(3),
                RowWrite::Demote {
                    state: ItemState::Closed,
                },
                Some(RowVersion::FIRST),
            ),
        ),
        (
            "edge-only write",
            ItemWrite::new(key(4), RowWrite::Unchanged, Some(RowVersion::FIRST))
                .with_edges(BTreeSet::from([blocked_by(1)])),
        ),
    ];
    for (name, write) in calls {
        hold(&admin).await;
        let before = tables(&observer).await;
        let handle = tokio::spawn(call(&dag, write));
        let pid = waiter(&observer).await;
        let touched: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation \
                 WHERE l.pid = $1 AND c.relname IN ('item_dag_nodes', 'item_dag_edges')",
                &[&pid],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(touched, 0, "the {name} touched a DAG table before the lock");
        assert_eq!(
            tables(&observer).await,
            before,
            "the {name} wrote before the lock"
        );
        assert!(!handle.is_finished(), "the {name} did not wait");
        release(&admin).await;
        tokio::time::timeout(DEADLINE, handle)
            .await
            .unwrap_or_else(|_| panic!("the {name} did not finish"))
            .unwrap()
            .unwrap_or_else(|error| panic!("the {name} failed: {error:?}"));
        assert_ne!(tables(&observer).await, before, "the {name} wrote nothing");
    }
}

#[tokio::test]
async fn lock_free_reads_do_not_wait_for_the_queue_lock() {
    let (db, dag, admin) = setup().await;
    let observer = self::admin(&db).await;
    seed(&dag, [insert(1, [blocked_by(2)])]).await;
    let before = tables(&observer).await;
    hold(&admin).await;
    let item = tokio::time::timeout(DEADLINE, dag.item(&key(1)))
        .await
        .expect("item does not wait for the key")
        .unwrap()
        .expect("the row is read");
    assert_eq!(item.item.blockers.len(), 1);
    let open = tokio::time::timeout(DEADLINE, dag.open_blockers(&key(1)))
        .await
        .expect("open_blockers does not wait for the key")
        .unwrap();
    assert_eq!(open, Some(1));
    release(&admin).await;
    assert_eq!(tables(&observer).await, before, "a lock-free read wrote");
}

#[tokio::test]
async fn lock_wait_running_out_is_retryable() {
    let (_db, dag, admin) = setup().await;
    let (report, seen) = capture();
    let bound = Duration::from_millis(100);
    let bounded = dag
        .with_lock_report(report)
        .with_lock_bounds(bound, Duration::from_secs(5));
    hold(&admin).await;
    let result = tokio::time::timeout(DEADLINE, bounded.begin())
        .await
        .expect("the wait gives up");
    match result {
        Err(error) => {
            assert!(matches!(error, TrackedItemsError::Lock(_)), "{error:?}");
            assert!(error.is_retryable());
        }
        Ok(_) => panic!("a transaction began while the key was held"),
    }
    let [wait] = waits(&seen)[..] else {
        panic!("one report: {:?}", waits(&seen));
    };
    assert!(!wait.granted);
    assert!(wait.waited >= bound, "{:?}", wait.waited);
    release(&admin).await;
    let tx = tokio::time::timeout(DEADLINE, bounded.begin())
        .await
        .expect("the key is free")
        .unwrap();
    tx.rollback().await.unwrap();
}

/// A report that keeps every wait, and the waits it kept.
fn capture() -> (LockReport, Arc<Mutex<Vec<LockWait>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let report = LockReport::new(move |wait| sink.lock().expect("no report panicked").push(wait));
    (report, seen)
}

fn waits(seen: &Mutex<Vec<LockWait>>) -> Vec<LockWait> {
    seen.lock().expect("no report panicked").clone()
}

#[tokio::test]
async fn a_dag_reports_each_lock_wait_whether_built_from_a_queue_or_given_a_report() {
    let (db, _, _admin) = setup().await;
    let (queue_report, queue_seen) = capture();
    let (own_report, own_seen) = capture();
    let dags = [
        PgJobQueue::new(pool(&db))
            .with_lock_report(queue_report)
            .item_dag(),
        PgItemDag::new(pool(&db)).with_lock_report(own_report),
    ];
    for (dag, seen) in dags.iter().zip([&queue_seen, &own_seen]) {
        let tx = tokio::time::timeout(DEADLINE, dag.begin())
            .await
            .expect("the key is free")
            .unwrap();
        tx.rollback().await.unwrap();
        let [wait] = waits(seen)[..] else {
            panic!("one report: {:?}", waits(seen));
        };
        assert!(wait.granted);
    }
}

#[tokio::test]
async fn active_set_holds_admitted_admissible_and_blocking_stubs() {
    spec::active_set_holds_admitted_admissible_and_blocking_stubs(postgres_with_other_project)
        .await;
}

#[tokio::test]
async fn pull_stamps_give_each_pull_row_with_its_times_and_link() {
    spec::pull_stamps_give_each_pull_row_with_its_times_and_link(postgres_with_other_project).await;
}

/// The session waiting on a lock in the query `text`, holding a snapshot, once there is one.
///
/// `pg_stat_activity.query` is cut at `track_activity_query_size`, 1024 bytes by default, and
/// the page queries are longer, so an exact match would never hit: the poll matches the shown
/// text as a prefix of the full one. `backend_xmin` shows only that the session holds a
/// snapshot; the prefix match is what pins the wait to the query.
async fn query_waiter(observer: &Client, text: &str) -> i32 {
    let begun = Instant::now();
    loop {
        let row = observer
            .query_opt(
                "SELECT pid FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND query <> '' AND starts_with($1, query) AND backend_xmin IS NOT NULL",
                &[&text],
            )
            .await
            .expect("the test database answers");
        if let Some(row) = row {
            return row.get(0);
        }
        assert!(begun.elapsed() < DEADLINE, "no reader waits in {text}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A list read takes its snapshot with its first query, the project query, which names no DAG
/// table. An admin holding `item_dag_edges` makes the reader wait in the page query, which names
/// it; the admin then retitles a row, adds an edge and a linked pull row, and commits. The page,
/// edge and pull queries all run after that commit, and the answer still shows the moment
/// before it throughout. If the project query came to name `item_dag_edges`, the reader would
/// wait there instead and the poll would run out, failing rather than passing vacuously.
#[tokio::test]
async fn list_reads_one_snapshot() {
    let (db, dag, admin) = setup().await;
    let observer = self::admin(&db).await;
    seed(&dag, [insert(1, []), insert(2, [])]).await;
    let read = ItemQuery {
        project: ProjectId(PROJECT.to_owned()),
        select: ItemSelect::Page {
            filter: ItemFilter::default(),
            after: None,
            limit: 10,
        },
        incoming: true,
    };
    admin
        .batch_execute("BEGIN; LOCK TABLE mintswarm.item_dag_edges IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the test database answers");
    let reader = {
        let dag = dag.clone();
        let read = read.clone();
        tokio::spawn(async move { dag.list(&read).await })
    };
    query_waiter(&observer, ITEMS_PAGE_SQL).await;
    assert!(!reader.is_finished(), "the reader did not wait");
    admin
        .batch_execute(&format!(
            "UPDATE mintswarm.item_dag_nodes SET title = 'Retitled' \
             WHERE project_id = '{PROJECT}' AND issue = 1; \
             INSERT INTO mintswarm.item_dag_edges \
             (project_id, kind, src_repository, src_issue, dst_repository, dst_issue) \
             VALUES ('{PROJECT}', 'blocked_by', 'o/r', 2, 'o/r', 1); \
             INSERT INTO mintswarm.item_dag_pulls (project_id, repository, number, title, \
             head_branch, head_sha, state, draft, head_item, item_repository, item_issue, \
             phase, phase_since, reconciled_at, row_version) \
             VALUES ('{PROJECT}', 'o/r', 5, 'A pull', 'feat/1-x', 'abc', 'open', false, 1, \
             'o/r', 1, 'ready', timestamptz 'epoch', timestamptz 'epoch', 1); \
             COMMIT"
        ))
        .await
        .expect("the admin's writes commit");
    let listed = tokio::time::timeout(DEADLINE, reader)
        .await
        .expect("the reader finishes once the lock goes")
        .unwrap()
        .expect("the list read");
    let first = listed
        .rows
        .iter()
        .find(|item| item.stored.item.row.key == key(1))
        .expect("#1 is listed");
    let second = listed
        .rows
        .iter()
        .find(|item| item.stored.item.row.key == key(2))
        .expect("#2 is listed");
    let title = |item: &mintswarm_core::item_dag::ListedItem| {
        item.stored
            .item
            .row
            .tracker
            .as_ref()
            .map(|tracker| tracker.title.clone())
    };
    assert_eq!(
        title(first).as_deref(),
        Some("A title"),
        "the title mixes moments"
    );
    assert!(first.blocking.is_empty(), "the new edge was seen");
    assert!(
        second.stored.item.blockers.is_empty(),
        "the new edge was seen"
    );
    assert!(first.pulls.is_empty(), "the new pull row was seen");

    // The writes are there for the next read, so the first one saw the earlier moment.
    let after = dag.list(&read).await.expect("a second list read");
    let first = after
        .rows
        .iter()
        .find(|item| item.stored.item.row.key == key(1))
        .expect("#1 is listed");
    assert_eq!(title(first).as_deref(), Some("Retitled"));
    assert_eq!(first.blocking.len(), 1);
    assert_eq!(first.pulls.len(), 1);
}

/// The state of node row #1 and the phase of pull #5 as `pulls` (`one` false) or `pull` (`one`
/// true) read them.
async fn pull_moment(dag: &PgItemDag, one: bool) -> (Option<ItemState>, PullPhase) {
    let listed = if one {
        dag.pull(&PullKey::new(
            ProjectId(PROJECT.to_owned()),
            "o/r",
            PrNumber(5),
        ))
        .await
    } else {
        dag.pulls(&PullQuery {
            project: ProjectId(PROJECT.to_owned()),
            filter: PullFilter::default(),
            after: None,
            limit: 10,
        })
        .await
    }
    .expect("a pull read");
    let pull = listed.rows.first().expect("pull #5 is read");
    (
        pull.item.as_ref().map(|item| item.state),
        pull.stored.row.phase,
    )
}

/// `pulls` and `pull` read one snapshot, as `list` does: an admin holding `item_dag_pulls` makes
/// the reader wait in its pull query, after the project query fixed its snapshot; the admin
/// then closes the linked node row and moves the pull to draft, and commits. The pull query and
/// the linked rows' query both run after that commit, and the answer still shows the open row
/// and the ready pull.
#[tokio::test]
async fn pull_reads_read_one_snapshot() {
    let (db, dag, admin) = setup().await;
    let observer = self::admin(&db).await;
    seed(&dag, [insert(1, [])]).await;
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.item_dag_pulls (project_id, repository, number, title, \
             head_branch, head_sha, state, draft, head_item, item_repository, item_issue, \
             phase, phase_since, reconciled_at, row_version) \
             VALUES ('{PROJECT}', 'o/r', 5, 'A pull', 'feat/1-x', 'abc', 'open', false, 1, \
             'o/r', 1, 'ready', timestamptz 'epoch', timestamptz 'epoch', 1)"
        ))
        .await
        .expect("the pull row is seeded");
    for (one, text) in [(false, PULLS_PAGE_SQL), (true, PULL_ONE_SQL)] {
        assert_eq!(
            pull_moment(&dag, one).await,
            (Some(ItemState::Open), PullPhase::Ready)
        );
        admin
            .batch_execute("BEGIN; LOCK TABLE mintswarm.item_dag_pulls IN ACCESS EXCLUSIVE MODE")
            .await
            .expect("the test database answers");
        let reader = {
            let dag = dag.clone();
            tokio::spawn(async move { pull_moment(&dag, one).await })
        };
        query_waiter(&observer, text).await;
        assert!(!reader.is_finished(), "the reader did not wait");
        admin
            .batch_execute(&format!(
                "UPDATE mintswarm.item_dag_nodes SET state = 'closed' \
                 WHERE project_id = '{PROJECT}' AND issue = 1; \
                 UPDATE mintswarm.item_dag_pulls SET phase = 'draft' \
                 WHERE project_id = '{PROJECT}' AND number = 5; \
                 COMMIT"
            ))
            .await
            .expect("the admin's writes commit");
        let read = tokio::time::timeout(DEADLINE, reader)
            .await
            .expect("the reader finishes once the lock goes")
            .unwrap();
        assert_eq!(
            read,
            (Some(ItemState::Open), PullPhase::Ready),
            "the answer mixes moments"
        );
        // The writes are there for the next read, so the first one saw the earlier moment.
        assert_eq!(
            pull_moment(&dag, one).await,
            (Some(ItemState::Closed), PullPhase::Draft)
        );
        admin
            .batch_execute(&format!(
                "UPDATE mintswarm.item_dag_nodes SET state = 'open' \
                 WHERE project_id = '{PROJECT}' AND issue = 1; \
                 UPDATE mintswarm.item_dag_pulls SET phase = 'ready' \
                 WHERE project_id = '{PROJECT}' AND number = 5"
            ))
            .await
            .expect("the rows are reset");
    }
}

/// The ends of the times `ObserveService` passes on, as filters and as cursors, are each a time
/// the store's page reads convert to a `timestamptz`.
#[tokio::test]
async fn page_reads_take_the_ends_of_the_time_range() {
    let dag = postgres().await;
    let project = ProjectId(PROJECT.to_owned());
    for micros in [TIMESTAMPTZ_MIN_MICROS, TIMESTAMPTZ_MAX_MICROS] {
        let magnitude = Duration::from_micros(micros.unsigned_abs());
        let at = if micros < 0 {
            SystemTime::UNIX_EPOCH - magnitude
        } else {
            SystemTime::UNIX_EPOCH + magnitude
        };
        dag.list(&ItemQuery {
            project: project.clone(),
            select: ItemSelect::Page {
                filter: ItemFilter {
                    updated_after: Some(at),
                    ..ItemFilter::default()
                },
                after: Some(ItemCursor {
                    updated_at: Some(micros),
                    issue: key(1).issue().clone(),
                }),
                limit: 10,
            },
            incoming: true,
        })
        .await
        .unwrap_or_else(|error| panic!("the item page at {micros}: {error}"));
        dag.pulls(&PullQuery {
            project: project.clone(),
            filter: PullFilter {
                updated_after: Some(at),
                ..PullFilter::default()
            },
            after: Some(PullCursor {
                updated_at: Some(micros),
                repository: "o/r".to_owned(),
                number: PrNumber(1),
            }),
            limit: 10,
        })
        .await
        .unwrap_or_else(|error| panic!("the pull page at {micros}: {error}"));
    }
}

/// How many sessions hold or wait for [`WATCH_LOG_LOCK_KEY`], seen from `admin`.
async fn lock_holders(admin: &Client) -> i64 {
    let key = WATCH_LOG_LOCK_KEY as u64;
    let high = i64::try_from(key >> 32).expect("the high half fits");
    let low = i64::try_from(key & 0xffff_ffff).expect("the low half fits");
    admin
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' \
             AND classid::bigint = $1 AND objid::bigint = $2 AND objsubid = 1",
            &[&high, &low],
        )
        .await
        .expect("pg_locks is readable")
        .get(0)
}

async fn take_lock(admin: &Client) {
    admin
        .execute("SELECT pg_advisory_lock($1)", &[&WATCH_LOG_LOCK_KEY])
        .await
        .expect("the lock is taken");
}

async fn release_lock(admin: &Client) {
    admin
        .execute("SELECT pg_advisory_unlock($1)", &[&WATCH_LOG_LOCK_KEY])
        .await
        .expect("the lock is released");
}

/// A `plane.item_changed` event of issue `issue` in the project's repository.
fn item_event(issue: u64) -> WatchEvent {
    WatchEvent {
        kind: ITEM_CHANGED_KIND.to_owned(),
        subject: Some(Subject {
            repository: "o/r".to_owned(),
            number: issue,
            ..Subject::default()
        }),
        ..WatchEvent::default()
    }
}

/// A locked transaction of `dag` appending `event` and committing.
fn append_call(dag: &PgItemDag, event: WatchEvent) -> Call {
    let dag = dag.clone();
    Box::pin(async move {
        let mut tx = dag.begin().await?;
        tx.append_events(vec![event], SystemTime::now()).await?;
        tx.commit().await
    })
}

#[tokio::test]
async fn append_events_waits_for_the_watch_log_lock_under_the_queue_lock_wait() {
    let (db, dag, admin) = setup().await;
    let observer = self::admin(&db).await;
    let log = PgWatchLog::new(pool(&db))
        .await
        .expect("the watch log opens");
    let all = Filter::new(WatchFilter {
        kinds: vec![ITEM_CHANGED_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");

    take_lock(&admin).await;
    let handle = tokio::spawn(append_call(&dag, item_event(1)));
    let begun = Instant::now();
    while lock_holders(&observer).await < 2 {
        assert!(begun.elapsed() < DEADLINE, "the append never waits");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let page = log.read_after(None, &all, 10, false).await.expect("a read");
    assert!(page.events.is_empty(), "the append ran past the lock");
    release_lock(&admin).await;
    handle
        .await
        .expect("the append task ends")
        .expect("the append commits once the lock is free");
    let page = log.read_after(None, &all, 10, false).await.expect("a read");
    assert_eq!(page.events.len(), 1);

    // The queue's lock wait bounds the watch log's lock too: the borrowed append sets none of
    // its own, so it fails well before the watch log's 10 s default.
    let bounded = dag.with_lock_bounds(Duration::from_millis(200), Duration::from_secs(5));
    take_lock(&admin).await;
    let begun = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(5), append_call(&bounded, item_event(2)))
        .await
        .expect("the append gives up in time");
    assert!(
        matches!(result, Err(TrackedItemsError::Lock(_))),
        "expected a lock wait that ran out, got {result:?}"
    );
    assert!(begun.elapsed() < Duration::from_secs(2), "waited too long");
    release_lock(&admin).await;
    let page = log.read_after(None, &all, 10, false).await.expect("a read");
    assert_eq!(page.events.len(), 1, "the failed append left an event");
}
