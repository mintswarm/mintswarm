//! The project record's tables against Postgres, with `--features pg-tests`: the migration up
//! and down, a legacy row carried over and back on a database that holds the earlier migrations,
//! the tracker target and App role columns added onto stored rows and removed again, and
//! `projects::reconcile` writing records from a `mintswarm.yaml` text, a second run writing
//! nothing, a removed repository deleted, a changed target written, and the refusals of a shared
//! repository and of an installation given two accounts or two roles.

#![cfg(feature = "pg-tests")]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::load_plane_config;
use mintswarm_core::migrations::{self, embedded};
use mintswarm_core::plane;
use mintswarm_core::projects::{ReconcileError, Reconciled, SharedRepository, reconcile};
use mintswarm_core::testing::pg;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, ProjectId};
use mintswarm_domain::project::{AppRole, Installation, ProjectRecord};
use mintswarm_domain::tracker::Login;
use tokio_postgres::{Client, Config, NoTls};

/// The version of the project record migration.
const VERSION: &str = "20261205000000";

/// The down file of the project record migration.
const DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261205000000_project_record.down.sql");

/// The version of the tracker target and App role migration.
const TARGETS_VERSION: &str = "20261209000000";

/// The child tables the migration creates, with `projects` the five of §4.7.
const CHILDREN: [&str; 4] = [
    "installations",
    "project_repositories",
    "project_trackers",
    "project_locations",
];

/// The embedded tree without the project record migration and anything after it.
fn before() -> Vec<(&'static str, &'static [u8])> {
    before_version(VERSION)
}

/// The file name of an embedded path.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

/// The embedded tree without the migration `version` and anything after it.
fn before_version(version: &str) -> Vec<(&'static str, &'static [u8])> {
    embedded()
        .iter()
        .copied()
        .filter(|(path, _)| file_name(path) < version)
        .collect()
}

/// The embedded migration files of `version` and every later version that end in `suffix`, as
/// SQL text, in version order.
fn files_from(version: &str, suffix: &str) -> Vec<&'static str> {
    embedded()
        .iter()
        .filter(|(path, _)| file_name(path) >= version && path.ends_with(suffix))
        .map(|(_, bytes)| std::str::from_utf8(bytes).expect("a migration is UTF-8"))
        .collect()
}

/// Runs, in one transaction and the `mintswarm` schema, the down files of every embedded
/// migration later than `version`, newest first, and then `version`'s own down file.
async fn revert_from(client: &Client, version: &str) {
    let downs: Vec<&str> = files_from(version, ".down.sql").into_iter().rev().collect();
    client
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {} COMMIT;",
            downs.join("\n")
        ))
        .await
        .expect("the down migrations run");
}

/// Runs, in one transaction and the `mintswarm` schema, the up file of `version` and of every
/// later embedded migration, in version order.
async fn reapply_from(client: &Client, version: &str) {
    let ups = files_from(version, ".up.sql");
    client
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {} COMMIT;",
            ups.join("\n")
        ))
        .await
        .expect("the up migrations run");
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

fn pool(config: &Config) -> Pool {
    Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .create_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool builds")
}

/// Runs the down file in one transaction, in the `mintswarm` schema as the migrations run.
async fn migrate_down(client: &Client) {
    client
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {DOWN} COMMIT;"
        ))
        .await
        .expect("the down migration runs");
}

/// The columns of `mintswarm.<table>` as `(name, type, nullable)`, by name.
async fn columns(client: &Client, table: &str) -> Vec<(String, String, String)> {
    client
        .query(
            "SELECT column_name::text, data_type::text, is_nullable::text \
             FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = $1 ORDER BY column_name",
            &[&table],
        )
        .await
        .expect("the catalogue is readable")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

async fn exists(client: &Client, relation: &str) -> bool {
    client
        .query_one(
            "SELECT to_regclass($1) IS NOT NULL",
            &[&format!("mintswarm.{relation}")],
        )
        .await
        .expect("the catalogue is readable")
        .get(0)
}

/// The definition of the index `name`, if it exists.
async fn index(client: &Client, name: &str) -> Option<String> {
    client
        .query_opt(
            "SELECT indexdef FROM pg_indexes WHERE schemaname = 'mintswarm' AND indexname = $1",
            &[&name],
        )
        .await
        .expect("the catalogue is readable")
        .map(|row| row.get(0))
}

/// Every row of `projects` and the four child tables, as JSON text, in a fixed order.
async fn snapshot(client: &Client) -> Vec<String> {
    let mut rows = Vec::new();
    for table in ["projects"].into_iter().chain(CHILDREN) {
        let query = format!("SELECT row_to_json(t)::text FROM mintswarm.{table} t ORDER BY 1");
        for row in client.query(&query, &[]).await.expect("the table reads") {
            rows.push(format!("{table}: {}", row.get::<_, String>(0)));
        }
    }
    rows
}

async fn count(client: &Client, table: &str) -> i64 {
    client
        .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
        .await
        .expect("the table reads")
        .get(0)
}

/// A migrated database, with a client and a pool on it.
async fn migrated() -> (pg::TestDatabase, Client, Pool) {
    let db = pg::database().await.expect("a test database");
    plane::migrate(db.config()).await.expect("migrates");
    let client = connect(db.config()).await;
    let pool = pool(db.config());
    (db, client, pool)
}

#[tokio::test]
async fn migrate_creates_the_tables_and_the_down_migration_restores_projects() {
    let (previous, _) = pg::migrated_database(&before())
        .await
        .expect("the earlier tree is applied");
    let previous = columns(&connect(previous.config()).await, "projects").await;

    let (_db, client, _) = migrated().await;
    for table in ["projects"].into_iter().chain(CHILDREN) {
        assert!(exists(&client, table).await, "{table} exists");
    }
    let repositories = index(&client, "project_repositories_repository")
        .await
        .expect("the repository index exists");
    assert!(
        repositories.contains("UNIQUE") && repositories.contains("lower(repository)"),
        "{repositories}"
    );
    let trackers = index(&client, "project_trackers_locator")
        .await
        .expect("the locator index exists");
    assert!(
        trackers.contains("UNIQUE") && trackers.contains("lower(locator)"),
        "{trackers}"
    );
    assert_ne!(columns(&client, "projects").await, previous);

    migrate_down(&client).await;
    assert_eq!(columns(&client, "projects").await, previous);
    for table in CHILDREN {
        assert!(!exists(&client, table).await, "{table} is dropped");
    }
}

#[tokio::test]
async fn a_legacy_row_is_carried_over_and_back() {
    let (db, _) = pg::migrated_database(&before())
        .await
        .expect("the earlier tree is applied");
    let client = connect(db.config()).await;
    let legacy = "SELECT project_id, repo, host, installation_id, weight, row_version \
                  FROM mintswarm.projects";
    client
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, repo, host, installation_id, weight, row_version) \
             VALUES ('old', 'Acme/Old', 'github', 7, 2, 3)",
            &[],
        )
        .await
        .expect("the legacy row is inserted");
    let before: Vec<(String, String, String, i64, i32, i64)> = client
        .query(legacy, &[])
        .await
        .expect("reads")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
            )
        })
        .collect();

    // Applied onto a database that holds the earlier migrations, so the narrowing rule reads it
    // as an upgrade does.
    migrations::apply(db.config(), embedded())
        .await
        .expect("the rest of the tree is applied");
    let old: (Option<String>, Option<String>, Option<i64>) = {
        let row = client
            .query_one(
                "SELECT repo, host, installation_id FROM mintswarm.projects",
                &[],
            )
            .await
            .expect("the old columns are kept");
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(old, (None, None, None), "the old columns are emptied");
    let project = client
        .query_one(
            "SELECT name, mode, owner_kind, decision_tracker, weight, row_version \
             FROM mintswarm.projects WHERE project_id = 'old'",
            &[],
        )
        .await
        .expect("the project is kept");
    assert_eq!(project.get::<_, String>(0), "old");
    assert_eq!(project.get::<_, String>(1), "observed");
    assert_eq!(project.get::<_, Option<String>>(2), None);
    assert_eq!(project.get::<_, Option<String>>(3), None);
    assert_eq!((project.get::<_, i32>(4), project.get::<_, i64>(5)), (2, 3));
    let repository = client
        .query_one(
            "SELECT repo_key, host, repository, installation_id, work_branch \
             FROM mintswarm.project_repositories WHERE project_id = 'old'",
            &[],
        )
        .await
        .expect("one repository is carried over");
    assert_eq!(repository.get::<_, String>(0), "Acme--Old");
    assert_eq!(repository.get::<_, String>(1), "github");
    assert_eq!(repository.get::<_, String>(2), "Acme/Old");
    assert_eq!(repository.get::<_, Option<i64>>(3), Some(7));
    assert_eq!(repository.get::<_, Option<String>>(4), None);

    migrate_down(&client).await;
    let after: Vec<(String, String, String, i64, i32, i64)> = client
        .query(legacy, &[])
        .await
        .expect("reads")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
            )
        })
        .collect();
    assert_eq!(after, before);
}

/// One project of two repositories and one tracker, as `mintswarm.yaml` gives it.
const ONE_PROJECT: &str = "\
listen: 127.0.0.1:8080
database:
  url: postgres://unused/mintswarm
projects:
  - project_id: widgets
    weight: 2
    installations:
      - installation_id: 42
        account: acme
    repositories:
      - repo_key: acme--widgets
        repo: acme/widgets
        installation_id: 42
        work_branch: main
      - repo_key: acme--widgets-cli
        repo: acme/widgets-cli
        installation_id: 42
        work_branch: trunk
    trackers:
      - tracker_key: acme--widgets
        repo: acme/widgets
        installation_id: 42
        mapping: default
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
";

fn one_project() -> Vec<ProjectRecord> {
    load_plane_config(ONE_PROJECT, |_| None)
        .expect("the settings load")
        .projects
}

#[tokio::test]
async fn one_project_of_two_repositories_is_stored_and_a_second_run_changes_nothing() {
    let (_db, client, pool) = migrated().await;
    let records = one_project();
    let first = reconcile(&pool, &records).await.expect("reconciles");
    assert_eq!(
        first,
        Reconciled {
            inserted: 1,
            changed: 0
        }
    );
    assert_eq!(count(&client, "projects").await, 1);
    assert_eq!(count(&client, "project_repositories").await, 2);
    assert_eq!(count(&client, "project_trackers").await, 1);
    assert_eq!(count(&client, "project_locations").await, 3);
    assert_eq!(count(&client, "installations").await, 1);
    let row = client
        .query_one(
            "SELECT name, mode, weight, decision_tracker, row_version FROM mintswarm.projects",
            &[],
        )
        .await
        .expect("the project reads");
    assert_eq!(row.get::<_, String>(0), "widgets");
    assert_eq!(row.get::<_, String>(1), "observed");
    assert_eq!(row.get::<_, i32>(2), 2);
    assert_eq!(
        row.get::<_, Option<String>>(3).as_deref(),
        Some("acme--widgets")
    );
    assert_eq!(row.get::<_, i64>(4), 1);

    let stored = snapshot(&client).await;
    let second = reconcile(&pool, &records).await.expect("reconciles again");
    assert_eq!(second, Reconciled::default());
    assert_eq!(snapshot(&client).await, stored);
}

#[tokio::test]
async fn a_removed_repository_is_deleted_and_the_version_rises_once() {
    let (_db, client, pool) = migrated().await;
    reconcile(&pool, &one_project()).await.expect("reconciles");
    let shorter = ONE_PROJECT.replace(
        "      - repo_key: acme--widgets-cli
        repo: acme/widgets-cli
        installation_id: 42
        work_branch: trunk
",
        "",
    );
    let records = load_plane_config(&shorter, |_| None)
        .expect("the settings load")
        .projects;
    let changed = reconcile(&pool, &records).await.expect("reconciles");
    assert_eq!(
        changed,
        Reconciled {
            inserted: 0,
            changed: 1
        }
    );
    let keys: Vec<String> = client
        .query(
            "SELECT repo_key FROM mintswarm.project_repositories ORDER BY repo_key",
            &[],
        )
        .await
        .expect("reads")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(keys, ["acme--widgets"]);
    let version: i64 = client
        .query_one("SELECT row_version FROM mintswarm.projects", &[])
        .await
        .expect("reads")
        .get(0);
    assert_eq!(version, 2);
}

#[tokio::test]
async fn a_stored_mode_is_kept_and_a_moved_repository_is_written() {
    let (_db, client, pool) = migrated().await;
    let a = record("a", &[("acme/one", "main")], "acme/a");
    let b = record("b", &[("acme/two", "main")], "acme/b");
    reconcile(&pool, &[a, b]).await.expect("reconciles");
    client
        .execute(
            "UPDATE mintswarm.projects SET mode = 'owned' WHERE project_id = 'a'",
            &[],
        )
        .await
        .expect("the mode is set");
    // acme/two moves from b to a in one run.
    let a = record("a", &[("acme/one", "main"), ("acme/two", "main")], "acme/a");
    let b = record("b", &[], "acme/b");
    let moved = reconcile(&pool, &[a, b]).await.expect("reconciles");
    assert_eq!(
        moved,
        Reconciled {
            inserted: 0,
            changed: 2
        }
    );
    let owner: String = client
        .query_one(
            "SELECT project_id FROM mintswarm.project_repositories WHERE repository = 'acme/two'",
            &[],
        )
        .await
        .expect("reads")
        .get(0);
    assert_eq!(owner, "a");
    let mode: String = client
        .query_one(
            "SELECT mode FROM mintswarm.projects WHERE project_id = 'a'",
            &[],
        )
        .await
        .expect("reads")
        .get(0);
    assert_eq!(mode, "owned");
}

fn id(id: &str) -> ProjectId {
    ProjectId(id.to_owned())
}

#[tokio::test]
async fn a_shared_repository_is_refused_naming_both_and_writes_nothing() {
    let (_db, client, pool) = migrated().await;
    let widgets = record("widgets", &[("acme/widgets", "main")], "acme/widgets");
    let gadgets = record("gadgets", &[("Acme/Widgets", "main")], "acme/gadgets");
    let error = reconcile(&pool, &[widgets.clone(), gadgets.clone()])
        .await
        .expect_err("the repository is shared");
    let ReconcileError::Shared(shared) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        shared,
        &SharedRepository {
            host: Host::Github,
            repository: "Acme/Widgets".to_owned(),
            first: id("widgets"),
            second: id("gadgets"),
        }
    );
    let message = error.to_string();
    assert!(
        message.contains("\"widgets\"") && message.contains("\"gadgets\""),
        "{message}"
    );
    assert!(snapshot(&client).await.is_empty(), "nothing is written");

    // A stored project the file no longer names still holds its repositories.
    reconcile(&pool, &[widgets]).await.expect("reconciles");
    let stored = snapshot(&client).await;
    let error = reconcile(&pool, &[gadgets])
        .await
        .expect_err("a stored project holds the repository");
    let ReconcileError::Shared(shared) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        (&shared.first, &shared.second),
        (&id("widgets"), &id("gadgets"))
    );
    assert_eq!(snapshot(&client).await, stored, "nothing is written");
}

/// Project `id` on `acme/<id>` whose installation 1 is on `account`.
fn installed(id: &str, account: &str) -> ProjectRecord {
    let repository = format!("acme/{id}");
    let mut parts = parts(id, &[(&repository, "main")], &repository);
    parts.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(1),
        account: Login(account.to_owned()),
        role: None,
    }];
    ProjectRecord::new(parts).expect("a valid record")
}

#[tokio::test]
async fn an_installation_given_two_accounts_is_refused_and_a_stored_account_takes_the_files() {
    let (_db, client, pool) = migrated().await;
    let error = reconcile(&pool, &[installed("a", "acme"), installed("b", "other")])
        .await
        .expect_err("two accounts");
    assert!(
        matches!(
            &error,
            ReconcileError::InstallationAccount { first_project, second_project, .. }
                if *first_project == id("a") && *second_project == id("b")
        ),
        "{error:?}"
    );
    assert!(snapshot(&client).await.is_empty(), "nothing is written");

    reconcile(&pool, &[installed("a", "acme")])
        .await
        .expect("reconciles");
    reconcile(&pool, &[installed("a", "renamed")])
        .await
        .expect("reconciles");
    let account: String = client
        .query_one("SELECT account FROM mintswarm.installations", &[])
        .await
        .expect("reads")
        .get(0);
    assert_eq!(account, "renamed");
}

/// The names of the columns of `mintswarm.<table>`.
async fn column_names(client: &Client, table: &str) -> Vec<String> {
    columns(client, table)
        .await
        .into_iter()
        .map(|(name, _, _)| name)
        .collect()
}

#[tokio::test]
async fn the_target_and_role_columns_are_added_onto_stored_rows_and_removed_again() {
    let (db, _) = pg::migrated_database(&before_version(TARGETS_VERSION))
        .await
        .expect("the earlier tree is applied");
    let client = connect(db.config()).await;
    client
        .batch_execute(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('old', 'old', 1, 1); \
             INSERT INTO mintswarm.installations (host, installation_id, account) \
             VALUES ('github', 7, 'acme'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('old', 'upstream', 'github', 'acme/upstream', 'source', 'default');",
        )
        .await
        .expect("the stored rows are inserted");

    migrations::apply(db.config(), embedded())
        .await
        .expect("the rest of the tree is applied");
    let role: Option<String> = client
        .query_one("SELECT role FROM mintswarm.installations", &[])
        .await
        .expect("the role column exists")
        .get(0);
    assert_eq!(role, None);
    let target: Option<String> = client
        .query_one(
            "SELECT target_tracker_key FROM mintswarm.project_trackers",
            &[],
        )
        .await
        .expect("the target column exists")
        .get(0);
    assert_eq!(target, None);

    revert_from(&client, TARGETS_VERSION).await;
    assert!(
        !column_names(&client, "installations")
            .await
            .contains(&"role".to_owned())
    );
    assert!(
        !column_names(&client, "project_trackers")
            .await
            .contains(&"target_tracker_key".to_owned())
    );

    reapply_from(&client, TARGETS_VERSION).await;
    assert!(
        column_names(&client, "installations")
            .await
            .contains(&"role".to_owned())
    );
    assert!(
        column_names(&client, "project_trackers")
            .await
            .contains(&"target_tracker_key".to_owned())
    );
}

/// One project with two tracking trackers and a source tracker whose target is `target`, and an
/// installation with the role `keeper`, as `mintswarm.yaml` gives it.
fn targeted(target: &str) -> String {
    format!(
        "\
listen: 127.0.0.1:8080
database:
  url: postgres://unused/mintswarm
projects:
  - project_id: widgets
    installations:
      - installation_id: 42
        account: acme
        role: keeper
    repositories:
      - repo_key: acme--widgets
        repo: acme/widgets
        installation_id: 42
        work_branch: main
    trackers:
      - tracker_key: acme--widgets
        repo: acme/widgets
        mapping: default
      - tracker_key: acme--gadgets
        repo: acme/gadgets
        mapping: default
      - tracker_key: upstream
        repo: other/upstream
        role: source
        mapping: upstream
        target: {target}
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
"
    )
}

fn targeted_records(target: &str) -> Vec<ProjectRecord> {
    load_plane_config(&targeted(target), |_| None)
        .expect("the settings load")
        .projects
}

/// The stored target of the tracker `upstream`.
async fn stored_target(client: &Client) -> Option<String> {
    client
        .query_one(
            "SELECT target_tracker_key FROM mintswarm.project_trackers \
             WHERE tracker_key = 'upstream'",
            &[],
        )
        .await
        .expect("reads")
        .get(0)
}

/// The `xmin` of every `installations` and `project_trackers` row, in a fixed order.
async fn row_versions(client: &Client) -> Vec<String> {
    client
        .query(
            "SELECT 'installations ' || installation_id || ' ' || xmin::text \
             FROM mintswarm.installations \
             UNION ALL SELECT 'project_trackers ' || tracker_key || ' ' || xmin::text \
             FROM mintswarm.project_trackers ORDER BY 1",
            &[],
        )
        .await
        .expect("reads")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn a_target_and_a_role_are_stored_and_a_changed_target_is_written() {
    let (_db, client, pool) = migrated().await;
    reconcile(&pool, &targeted_records("acme--widgets"))
        .await
        .expect("reconciles");
    assert_eq!(
        stored_target(&client).await.as_deref(),
        Some("acme--widgets")
    );
    let role: Option<String> = client
        .query_one("SELECT role FROM mintswarm.installations", &[])
        .await
        .expect("reads")
        .get(0);
    assert_eq!(role.as_deref(), Some("keeper"));
    let tracking: Vec<Option<String>> = client
        .query(
            "SELECT target_tracker_key FROM mintswarm.project_trackers \
             WHERE role = 'tracking'",
            &[],
        )
        .await
        .expect("reads")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(tracking, [None, None]);

    let records = targeted_records("acme--gadgets");
    let changed = reconcile(&pool, &records).await.expect("reconciles");
    assert_eq!(
        changed,
        Reconciled {
            inserted: 0,
            changed: 1
        }
    );
    assert_eq!(
        stored_target(&client).await.as_deref(),
        Some("acme--gadgets")
    );

    let stored = snapshot(&client).await;
    let versions = row_versions(&client).await;
    let again = reconcile(&pool, &records).await.expect("reconciles again");
    assert_eq!(again, Reconciled::default());
    assert_eq!(snapshot(&client).await, stored);
    assert_eq!(row_versions(&client).await, versions, "no row is written");
}

#[tokio::test]
async fn an_installation_given_two_roles_is_refused_and_writes_nothing() {
    let (_db, client, pool) = migrated().await;
    let mut keeper = parts("a", &[("acme/a", "main")], "acme/a");
    keeper.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(1),
        account: Login("acme".to_owned()),
        role: Some(AppRole::Keeper),
    }];
    let keeper = ProjectRecord::new(keeper).expect("a valid record");
    let error = reconcile(&pool, &[keeper, installed("b", "acme")])
        .await
        .expect_err("two roles");
    assert!(
        matches!(
            &error,
            ReconcileError::InstallationRole {
                first: Some(AppRole::Keeper),
                second: None,
                first_project,
                second_project,
                ..
            } if *first_project == id("a") && *second_project == id("b")
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("keeper") && message.contains("\"a\"") && message.contains("\"b\""),
        "{message}"
    );
    assert!(snapshot(&client).await.is_empty(), "nothing is written");
}
