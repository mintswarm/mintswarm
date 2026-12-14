//! `PgHeadShapes` against a real database: a report of the same head again replaces its row, a
//! kept chain of three heads, a chain cut by a changed row or a missing one, a cycle, the
//! repository compared in lower case, and rows kept apart by project and branch.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::keeper::shape::{HeadShape, HeadShapes, PgHeadShapes};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::ids::{ProjectId, RevId};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const OTHER: &str = "q";
const REPOSITORY: &str = "Acme/Widgets";
const BRANCH: &str = "mintswarm/1-change";

fn sha(c: char) -> RevId {
    RevId(std::iter::repeat_n(c, 40).collect())
}

struct Setup {
    _db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
}

impl Setup {
    async fn new() -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        for project in [PROJECT, OTHER] {
            admin
                .execute(
                    "INSERT INTO mintswarm.projects \
                     (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                    &[&project],
                )
                .await
                .expect("the test database answers");
        }
        let pool: Pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
            .max_size(4)
            .wait_timeout(Some(Duration::from_secs(5)))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        Self {
            _db: db,
            admin,
            queue: PgJobQueue::new(pool),
        }
    }

    fn shapes(&self, project: &str) -> PgHeadShapes {
        PgHeadShapes::new(self.queue.clone(), ProjectId(project.to_owned()))
    }

    async fn rows(&self) -> i64 {
        self.admin
            .query_one("SELECT count(*) FROM mintswarm.pull_head_shapes", &[])
            .await
            .expect("the test database answers")
            .get(0)
    }
}

/// Records the push of `branch` from `previous` to `head`, kept as `kept` says.
async fn push(shapes: &PgHeadShapes, branch: &str, previous: char, head: char, kept: bool) {
    shapes
        .record(HeadShape {
            repository: REPOSITORY.to_owned(),
            branch: branch.to_owned(),
            head: sha(head).0,
            previous_head: sha(previous).0,
            shape_kept: kept,
        })
        .await
        .expect("the row is written");
}

async fn chain(shapes: &PgHeadShapes, head: char) -> Vec<RevId> {
    shapes
        .kept_chain("acme/widgets", BRANCH, &sha(head))
        .await
        .expect("the chain is read")
}

#[tokio::test]
async fn a_report_of_the_same_head_again_replaces_its_row() {
    let setup = Setup::new().await;
    let shapes = setup.shapes(PROJECT);
    push(&shapes, BRANCH, 'a', 'b', false).await;
    push(&shapes, BRANCH, 'a', 'b', true).await;
    assert_eq!(setup.rows().await, 1);
    assert_eq!(chain(&shapes, 'b').await, [sha('a')]);
    let stored: String = setup
        .admin
        .query_one("SELECT repository FROM mintswarm.pull_head_shapes", &[])
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(stored, "acme/widgets");
}

#[tokio::test]
async fn a_kept_chain_of_three_heads_is_read_back_from_the_head() {
    let setup = Setup::new().await;
    let shapes = setup.shapes(PROJECT);
    push(&shapes, BRANCH, 'a', 'b', true).await;
    push(&shapes, BRANCH, 'b', 'c', true).await;
    push(&shapes, BRANCH, 'c', 'd', true).await;
    assert_eq!(chain(&shapes, 'd').await, [sha('c'), sha('b'), sha('a')]);
}

#[tokio::test]
async fn a_changed_or_missing_row_cuts_the_chain() {
    let setup = Setup::new().await;
    let shapes = setup.shapes(PROJECT);
    push(&shapes, BRANCH, 'a', 'b', true).await;
    push(&shapes, BRANCH, 'b', 'c', false).await;
    push(&shapes, BRANCH, 'c', 'd', true).await;
    assert_eq!(chain(&shapes, 'd').await, [sha('c')]);
    // No row for `e`: nothing joins it.
    push(&shapes, BRANCH, 'e', 'f', true).await;
    push(&shapes, BRANCH, 'f', '9', true).await;
    assert_eq!(chain(&shapes, '9').await, [sha('f'), sha('e')]);
    assert_eq!(chain(&shapes, '8').await, []);
}

#[tokio::test]
async fn a_cycle_ends_the_chain() {
    let setup = Setup::new().await;
    let shapes = setup.shapes(PROJECT);
    push(&shapes, BRANCH, 'a', 'b', true).await;
    push(&shapes, BRANCH, 'b', 'a', true).await;
    assert_eq!(chain(&shapes, 'b').await, [sha('a')]);
}

#[tokio::test]
async fn rows_of_another_project_or_branch_are_not_read() {
    let setup = Setup::new().await;
    push(&setup.shapes(OTHER), BRANCH, 'a', 'b', true).await;
    push(&setup.shapes(PROJECT), "mintswarm/2-other", 'a', 'b', true).await;
    assert_eq!(chain(&setup.shapes(PROJECT), 'b').await, []);
    assert_eq!(chain(&setup.shapes(OTHER), 'b').await, [sha('a')]);
}
