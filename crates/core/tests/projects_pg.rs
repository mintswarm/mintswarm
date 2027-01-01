//! The project record's tables against Postgres, with `--features pg-tests`: the tables and
//! indexes the migration creates, and `projects::reconcile` writing records from a
//! `mintswarm.yaml` text, a second run writing nothing, a removed repository deleted, a changed
//! target written, the required CI checks stored with an absent key kept apart from an empty
//! list, and the refusals of a shared repository and of an installation given two
//! accounts or two roles. `projects::project_observed` answers from the stored mode and the probe
//! verdict. The migration that keeps `installations.role` from being null applies where every
//! installation has a role, and fails naming a roleless one, leaving the schema unchanged.

#![cfg(feature = "pg-tests")]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::load_plane_config;
use mintswarm_core::migrations::{self, ApplyError};
use mintswarm_core::plane;
use mintswarm_core::probe::{ProbeVerdict, ProbeVerdicts};
use mintswarm_core::projects::{
    ReconcileError, Reconciled, SharedRepository, StoredTracker, StoredTrackersError,
    project_observed, reconcile, stored_trackers,
};
use mintswarm_core::testing::merge_reads::unscripted_floors;
use mintswarm_core::testing::pg;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, ProjectId, TrackerKey};
use mintswarm_domain::project::{AppRole, Installation, ProjectRecord, TrackerRole};
use mintswarm_domain::tracker::Login;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Config, NoTls};

/// The child tables the migration creates, with `projects` the five of §4.7.
const CHILDREN: [&str; 4] = [
    "installations",
    "project_repositories",
    "project_trackers",
    "project_locations",
];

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
    plane::migrate(db.config(), &unscripted_floors())
        .await
        .expect("migrates");
    let client = connect(db.config()).await;
    let pool = pool(db.config());
    (db, client, pool)
}

#[tokio::test]
async fn migrate_creates_the_tables_and_indexes() {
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
}

/// One project of two repositories and one tracker, as `mintswarm.yaml` gives it.
const ONE_PROJECT: &str = "\
listen: 127.0.0.1:8080
database:
  url: postgres://unused/mintswarm
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
installation:
  config_repository: acme/widgets
projects:
  - project_id: widgets
    weight: 2
    installations:
      - installation_id: 42
        account: acme
        role: keeper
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

/// Project `id` on `acme/<id>` whose installation 1 is on `account`, with the role `bee`.
fn installed(id: &str, account: &str) -> ProjectRecord {
    let repository = format!("acme/{id}");
    let mut parts = parts(id, &[(&repository, "main")], &repository);
    parts.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(1),
        account: Login(account.to_owned()),
        role: AppRole::Bee,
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

/// One project with two tracking trackers and a source tracker whose target is `target`, and an
/// installation with the role `keeper`, as `mintswarm.yaml` gives it.
fn targeted(target: &str) -> String {
    format!(
        "\
listen: 127.0.0.1:8080
database:
  url: postgres://unused/mintswarm
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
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
    let role: String = client
        .query_one("SELECT role FROM mintswarm.installations", &[])
        .await
        .expect("reads")
        .get(0);
    assert_eq!(role, "keeper");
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
async fn the_stored_trackers_read_back_with_their_roles() {
    let (db, _client, pool) = migrated().await;
    reconcile(&pool, &targeted_records("acme--widgets"))
        .await
        .expect("reconciles");
    let stored = stored_trackers(db.config()).await.expect("reads");
    let tracker = |key: &str, locator: &str, role| StoredTracker {
        project_id: id("widgets"),
        tracker_key: TrackerKey::new(key).expect("a tracker key"),
        kind: Host::Github,
        locator: locator.to_owned(),
        role,
    };
    assert_eq!(
        stored,
        [
            tracker("acme--gadgets", "acme/gadgets", TrackerRole::Tracking),
            tracker("acme--widgets", "acme/widgets", TrackerRole::Tracking),
            tracker("upstream", "other/upstream", TrackerRole::Source),
        ]
    );
}

#[tokio::test]
async fn the_stored_trackers_of_a_store_nobody_listens_on_are_refused() {
    let config: Config = "host=127.0.0.1 port=1 user=nobody dbname=none connect_timeout=5"
        .parse()
        .expect("a connection string");
    let error = stored_trackers(&config).await.expect_err("nothing listens");
    assert!(
        matches!(
            error,
            StoredTrackersError::Connect(_) | StoredTrackersError::Unanswered(_)
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_installation_given_two_roles_is_refused_and_writes_nothing() {
    let (_db, client, pool) = migrated().await;
    let mut keeper = parts("a", &[("acme/a", "main")], "acme/a");
    keeper.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(1),
        account: Login("acme".to_owned()),
        role: AppRole::Keeper,
    }];
    let keeper = ProjectRecord::new(keeper).expect("a valid record");
    let error = reconcile(&pool, &[keeper, installed("b", "acme")])
        .await
        .expect_err("two roles");
    assert!(
        matches!(
            &error,
            ReconcileError::InstallationRole {
                first: AppRole::Keeper,
                second: AppRole::Bee,
                first_project,
                second_project,
                ..
            } if *first_project == id("a") && *second_project == id("b")
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("keeper")
            && message.contains("bee")
            && message.contains("\"a\"")
            && message.contains("\"b\""),
        "{message}"
    );
    assert!(snapshot(&client).await.is_empty(), "nothing is written");
}

/// [`ONE_PROJECT`] with a third repository, `acme--widgets-docs`, of which the first lists no
/// required CI checks, the second lists none at all and the third lists `ci_names`.
fn required_ci_records(ci_names: &str) -> Vec<ProjectRecord> {
    let docs = format!(
        "        work_branch: trunk
        required_ci: []
      - repo_key: acme--widgets-docs
        repo: acme/widgets-docs
        installation_id: 42
        work_branch: main
        required_ci: {ci_names}
"
    );
    let text = ONE_PROJECT.replace("        work_branch: trunk\n", &docs);
    load_plane_config(&text, |_| None)
        .expect("the settings load")
        .projects
}

/// Each stored repository's key, `required_ci` and `xmin`, by repo key.
async fn stored_required_ci(client: &Client) -> Vec<(String, Option<Vec<String>>, String)> {
    client
        .query(
            "SELECT repo_key, required_ci, xmin::text FROM mintswarm.project_repositories \
             ORDER BY repo_key",
            &[],
        )
        .await
        .expect("reads")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

#[tokio::test]
async fn the_required_ci_is_stored_apart_from_absent_and_a_reordered_list_writes_one_row() {
    let (_db, client, pool) = migrated().await;
    let records = required_ci_records("[ci, gates]");
    reconcile(&pool, &records).await.expect("reconciles");
    let stored = stored_required_ci(&client).await;
    let lists: Vec<(String, Option<Vec<String>>)> = stored
        .iter()
        .map(|(key, list, _)| (key.clone(), list.clone()))
        .collect();
    assert_eq!(
        lists,
        [
            ("acme--widgets".to_owned(), None),
            ("acme--widgets-cli".to_owned(), Some(Vec::new())),
            (
                "acme--widgets-docs".to_owned(),
                Some(vec!["ci".to_owned(), "gates".to_owned()])
            ),
        ]
    );

    let again = reconcile(&pool, &records).await.expect("reconciles again");
    assert_eq!(again, Reconciled::default());
    assert_eq!(
        stored_required_ci(&client).await,
        stored,
        "no row is written"
    );

    let reordered = reconcile(&pool, &required_ci_records("[gates, ci]"))
        .await
        .expect("reconciles the reordered list");
    assert_eq!(
        reordered,
        Reconciled {
            inserted: 0,
            changed: 1
        }
    );
    let after = stored_required_ci(&client).await;
    assert_eq!(after[..2], stored[..2], "the other rows are not written");
    assert_eq!(after[2].1, Some(vec!["gates".to_owned(), "ci".to_owned()]));
    assert_ne!(after[2].2, stored[2].2, "the reordered row is written");
}

#[tokio::test]
async fn a_project_is_observed_only_when_stored_observed_and_its_probe_passed() {
    let (db, client, pool) = migrated().await;
    reconcile(&pool, &one_project()).await.expect("reconciles");
    let project = one_project()[0].id().clone();
    let verdicts = ProbeVerdicts::default();
    let observed = || async {
        project_observed(db.config(), &project, &verdicts)
            .await
            .expect("answers")
    };
    assert!(!observed().await, "no verdict yet");
    verdicts.record(&project, ProbeVerdict::Held);
    assert!(!observed().await, "held");
    verdicts.record(&project, ProbeVerdict::Passed);
    assert!(observed().await, "passed");

    client
        .execute(
            "UPDATE mintswarm.projects SET mode = 'owned' WHERE project_id = $1",
            &[&project.0],
        )
        .await
        .expect("updates the mode");
    verdicts.record(&project, ProbeVerdict::Held);
    assert!(!observed().await, "owned and held");
    verdicts.record(&project, ProbeVerdict::Passed);
    assert!(!observed().await, "owned and passed");

    let unknown = id("unknown");
    verdicts.record(&unknown, ProbeVerdict::Passed);
    assert!(
        !project_observed(db.config(), &unknown, &verdicts)
            .await
            .expect("answers"),
        "no stored row"
    );
}

/// The migration that keeps `installations.role` from being null, by its file stem.
const ROLE_REQUIRED: &str = "20261230104833_installation_role_required";
const ROLE_REQUIRED_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261230104833_installation_role_required.down.sql"
);

/// The embedded files of the migrations before the one with file stem `stem`.
fn tree_before(stem: &str) -> Vec<(&'static str, &'static [u8])> {
    let version = &stem[..14];
    migrations::embedded()
        .iter()
        .copied()
        .filter(|(path, _)| {
            let file = path.rsplit('/').next().unwrap_or(path);
            file.get(..14)
                .unwrap_or_else(|| panic!("{path} starts with a version"))
                < version
        })
        .collect()
}

/// Whether `mintswarm.installations` takes a row without a role, tried in a transaction that is
/// rolled back.
async fn takes_a_roleless_row(client: &mut Client) -> bool {
    let transaction = client.transaction().await.expect("a transaction begins");
    let inserted = transaction
        .execute(
            "INSERT INTO mintswarm.installations (host, installation_id, account, role) \
             VALUES ('github', 99, 'acme', NULL)",
            &[],
        )
        .await;
    transaction
        .rollback()
        .await
        .expect("the transaction rolls back");
    match inserted {
        Ok(_) => true,
        Err(error) if error.code() == Some(&SqlState::CHECK_VIOLATION) => false,
        Err(error) => panic!("the insert fails otherwise: {error:?}"),
    }
}

/// A database migrated up to [`ROLE_REQUIRED`], holding the installation rows `rows`, each a
/// `(host, installation_id, account, role)` tuple of SQL text.
async fn before_role_required(rows: &str) -> (pg::TestDatabase, Client) {
    let (db, _) = pg::migrated_database(&tree_before(ROLE_REQUIRED))
        .await
        .expect("the test database is migrated up to the role migration");
    let client = connect(db.config()).await;
    client
        .batch_execute(&format!(
            "INSERT INTO mintswarm.installations (host, installation_id, account, role) \
             VALUES {rows}"
        ))
        .await
        .expect("the rows are stored");
    (db, client)
}

#[tokio::test]
async fn the_role_migration_applies_where_every_installation_has_a_role() {
    let (db, mut client) = before_role_required("('github', 1, 'acme', 'keeper')").await;
    assert!(takes_a_roleless_row(&mut client).await);
    migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .expect("the migrations apply");
    assert!(!takes_a_roleless_row(&mut client).await);
    client
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {ROLE_REQUIRED_DOWN} COMMIT;"
        ))
        .await
        .expect("the down migration runs");
    assert!(takes_a_roleless_row(&mut client).await);
}

#[tokio::test]
async fn the_role_migration_fails_naming_a_roleless_installation_and_changes_nothing() {
    let (db, mut client) =
        before_role_required("('github', 1, 'acme', 'keeper'), ('github', 7, 'acme', NULL)").await;
    let error = migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .expect_err("a roleless installation");
    let ApplyError::Failed { file, source } = &error else {
        panic!("the role migration fails: {error:?}");
    };
    assert!(file.contains(ROLE_REQUIRED), "{file}");
    let message = source
        .as_db_error()
        .map(|db_error| db_error.message().to_owned())
        .unwrap_or_default();
    assert!(
        message.contains("github/7") && !message.contains("github/1"),
        "{message}"
    );
    assert!(takes_a_roleless_row(&mut client).await);
    let recorded: i64 = client
        .query_one(
            "SELECT count(*) FROM mintswarm_migrations.ledger WHERE version = $1",
            &[&&ROLE_REQUIRED[..14]],
        )
        .await
        .expect("reads")
        .get(0);
    assert_eq!(recorded, 0);
}
