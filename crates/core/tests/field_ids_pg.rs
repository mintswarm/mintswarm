//! [`FieldIdCache`] on a migrated database, against a scripted GitHub that refuses the
//! organisation's field listing to installation tokens: the mapping's field-mode fields resolve
//! from an issue that shows them and a second lookup at the same settings commit sends nothing, a
//! field on no issue is unresolved and stores nothing, a labels-mode field asks for nothing, ids
//! are kept under the tracker's field account, or else its locator's owner, trackers of one
//! account share one entry per field, a new settings commit or a refused write resolves again,
//! and a lookup without an issue reads the tracker's admitted item.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::MappingDocument;
use mintswarm_core::field_ids::{
    FieldIdCache, InstallationFieldIdResolver, Unresolved, field_account,
};
use mintswarm_core::migrations;
use mintswarm_core::projects;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::parts;
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRef, FieldSource};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{
    InstallationId, IssueNumber, MappingName, ProjectId, RevId, TrackerKey,
};
use mintswarm_domain::project::{AppRole, Installation, ProjectRecord, Tracker, TrackerRole};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{FieldClient, RetryPolicy, SecretBytes, Token, TokenClient};
use serde_json::json;
use tokio_postgres::{Client, NoTls};

/// The App's id.
const APP_ID: u64 = 4242;
/// The installation every tracker names.
const INSTALLATION: i64 = 77;
/// 2026-11-26T12:00:00Z, the time the token client mints at.
const MINT_NOW: u64 = 1_795_694_400;
/// The minted token.
const TOKEN: &str = "ghs_fieldIdCacheT0ken";
/// The project's tracker.
const WIDGETS: &str = "acme/widgets";
/// A second tracker on the same account.
const GADGETS: &str = "acme/gadgets";
/// The issue that shows the fields.
const ISSUE: u64 = 7;
/// How GitHub refuses the organisation's field listing to an installation token.
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by integration"}"#;
/// The repository's issue fields refused, as GitHub's GraphQL API answers a token that may not
/// read them.
const REPO_REFUSED: &str = r#"{"data":{"repository":null},"errors":[{"type":"FORBIDDEN","path":["repository"],"message":"Resource not accessible by integration"}]}"#;

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("field-ids-pg")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).expect("the key directory is created");
        let path = dir.join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&path)
            .arg("2048")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key, and is missing");
        assert!(status.success(), "openssl genrsa failed");
        let key = std::fs::read(&path).expect("the private key reads");
        let _ = std::fs::remove_dir_all(&dir);
        key
    })
}

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// The record of project `p1` with one code repository and the tracker [`WIDGETS`], naming
/// [`INSTALLATION`].
fn record() -> ProjectRecord {
    let mut parts = parts("p1", &[("acme/p1-code", "main")], WIDGETS);
    parts.trackers[0].installation_id = Some(InstallationId(INSTALLATION));
    parts.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(INSTALLATION),
        account: Login("acme".to_owned()),
        role: AppRole::Keeper,
    }];
    ProjectRecord::new(parts).expect("a valid project record")
}

/// A tracking tracker on `locator`, naming [`INSTALLATION`] and the mapping `default`, with
/// `field_account` when one is given.
fn tracker(locator: &str, field_account: Option<&str>) -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new(locator.replace('/', "-")).expect("a tracker key"),
        kind: Host::Github,
        locator: locator.to_owned(),
        field_account: field_account.map(|account| Login(account.to_owned())),
        installation_id: Some(InstallationId(INSTALLATION)),
        role: TrackerRole::Tracking,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: None,
    }
}

/// The ten state options a state block must list.
fn state_options() -> serde_json::Value {
    json!([
        {"name": "none"}, {"name": "queued"}, {"name": "blocked"}, {"name": "planning"},
        {"name": "awaiting approval"}, {"name": "implementing"}, {"name": "in review"},
        {"name": "awaiting merge"}, {"name": "escalated"}, {"name": "done"}
    ])
}

/// The mapping: `fields.size` as the field `Effort`, `state` as the field `msw-state`,
/// `components` as the field `Component`, and `short_title` in labels mode.
fn mapping() -> MappingDocument {
    serde_json::from_value(json!({
        "state": {
            "source": "field",
            "field": "msw-state",
            "label": "msw-state:{option}",
            "status": "off",
            "options": state_options(),
        },
        "short_title": {"source": "labels", "label": "msw-short-title:{option}"},
        "components": {"source": "field", "field": "Component"},
        "fields": {
            "size": {
                "source": "field",
                "field": "Effort",
                "label": "effort:{option}",
                "default": "M",
                "options": {
                    "XS": {"range": "XS"}, "S": {"range": "S"}, "M": {"range": "M"},
                    "L": {"range": "L"}, "XL": {"range": "XL"}, "2XL": {"range": "2XL"},
                    "3XL": {"range": "3XL"}, "4XL": {"range": "4XL"},
                },
            },
        },
    }))
    .expect("a mapping document")
}

/// A mapping whose only field is a labels-mode `short_title`.
fn labels_only() -> MappingDocument {
    serde_json::from_value(json!({
        "short_title": {"source": "labels", "label": "msw-short-title:{option}"},
    }))
    .expect("a mapping document")
}

/// The world a test runs in: project `p1`.
struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
}

async fn world() -> World {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies");
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    projects::reconcile(&pool, &[record()])
        .await
        .expect("the project is written");
    World {
        _db: db,
        pool,
        admin,
    }
}

impl World {
    /// A cache resolving against `github`, with a token client of its own.
    fn cache(&self, github: &Responder) -> FieldIdCache {
        let tokens = Arc::new(
            TokenClient::with_app_key(
                github.base.clone(),
                APP_ID,
                SecretBytes::new(private_key().to_vec()),
                mintswarm_github::Clock::from_fn(|| MINT_NOW),
                mintswarm_github::Sources::from_records([]),
            )
            .expect("the test App key builds a client")
            .with_retry(single_attempt()),
        );
        let resolver =
            InstallationFieldIdResolver::new(&github.base, tokens).with_retry(single_attempt());
        FieldIdCache::new(self.pool.clone(), Arc::new(resolver))
    }

    /// Every stored entry: host, field account, field name, id and settings commit, in order.
    async fn rows(&self) -> Vec<(String, String, String, i64, String)> {
        self.admin
            .query(
                "SELECT host, field_account, field_name, field_id, settings_commit \
                 FROM mintswarm.field_ids WHERE project_id = 'p1' \
                 ORDER BY host, field_account, field_name",
                &[],
            )
            .await
            .expect("the entries read")
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
            .collect()
    }
}

/// Scripts one mint on `github` for `locator`.
fn script_mint(github: &Responder, locator: &str) {
    github.reply(
        201,
        format!(
            r#"{{"token": "{TOKEN}", "expires_at": "2027-01-15T09:00:00Z",
                "repositories": [{{"full_name": "{locator}"}}]}}"#
        ),
    );
}

/// Scripts an issue's field values: one entry per `(name, id)`.
fn script_values(github: &Responder, fields: &[(&str, u64)]) {
    let entries: Vec<serde_json::Value> = fields
        .iter()
        .map(|(name, id)| {
            json!({
                "issue_field_id": id,
                "issue_field_name": name,
                "data_type": "text",
                "value": "x",
            })
        })
        .collect();
    github.reply(200, serde_json::Value::Array(entries).to_string());
}

/// Scripts `count` lookups that find nothing: each a refused repository read, then a refused
/// organisation listing.
fn script_refused_listings(github: &Responder, count: usize) {
    for _ in 0..count {
        github.reply(200, REPO_REFUSED);
        github.reply(403, FORBIDDEN);
    }
}

/// The requests `github` received, as `METHOD path`.
fn sent(github: &Responder) -> Vec<String> {
    github
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

fn p1() -> ProjectId {
    ProjectId("p1".to_owned())
}

fn commit(name: &str) -> RevId {
    RevId(name.repeat(40 / name.len()))
}

/// The three ids every issue-values script gives.
const ALL: [(&str, u64); 3] = [("Effort", 101), ("msw-state", 202), ("Component", 303)];

fn rows_at(account: &str, at: &RevId) -> Vec<(String, String, String, i64, String)> {
    [("Component", 303), ("Effort", 101), ("msw-state", 202)]
        .iter()
        .map(|(name, id)| {
            (
                "github".to_owned(),
                account.to_owned(),
                (*name).to_owned(),
                *id,
                at.0.clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn field_mode_fields_resolve_from_an_issue_and_a_second_call_makes_no_request() {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &ALL);
    let cache = world.cache(&github);
    let widgets = tracker(WIDGETS, None);
    let at = commit("a");

    let ids = cache
        .ids(&p1(), &widgets, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    assert!(ids.unresolved.is_empty(), "{:?}", ids.unresolved);
    assert_eq!(
        ids.ids.into_iter().collect::<Vec<_>>(),
        [
            ("Component".to_owned(), 303),
            ("Effort".to_owned(), 101),
            ("msw-state".to_owned(), 202),
        ]
    );
    assert_eq!(
        sent(&github),
        [
            format!("POST /app/installations/{INSTALLATION}/access_tokens"),
            format!("GET /repos/acme/widgets/issues/{ISSUE}/issue-field-values"),
        ]
    );
    assert_eq!(world.rows().await, rows_at("acme", &at));

    let again = cache
        .ids(&p1(), &widgets, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    assert_eq!(again.ids.len(), 3);
    assert_eq!(github.requests().len(), 2, "the second lookup sent nothing");
}

#[tokio::test]
async fn a_field_on_no_issue_with_the_listing_refused_is_unresolved_and_not_cached() {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &[("Effort", 101), ("msw-state", 202)]);
    script_refused_listings(&github, 1);
    let cache = world.cache(&github);
    let at = commit("a");

    let ids = cache
        .ids(
            &p1(),
            &tracker(WIDGETS, None),
            &mapping(),
            &at,
            Some(IssueNumber(ISSUE)),
        )
        .await
        .expect("the mapping types");
    assert_eq!(
        ids.unresolved.into_iter().collect::<Vec<_>>(),
        [("Component".to_owned(), Unresolved::NotFound)]
    );
    assert_eq!(ids.ids.len(), 2);
    assert_eq!(
        sent(&github).last().map(String::as_str),
        Some("GET /orgs/acme/issue-fields?per_page=100&page=1")
    );
    let names: Vec<String> = world.rows().await.into_iter().map(|row| row.2).collect();
    assert_eq!(
        names,
        ["Effort", "msw-state"],
        "nothing is stored for Component"
    );
}

#[tokio::test]
async fn a_labels_mode_field_sends_no_request_and_gets_no_row() {
    let world = world().await;
    let github = Responder::start().await;
    let cache = world.cache(&github);

    let ids = cache
        .ids(
            &p1(),
            &tracker(WIDGETS, None),
            &labels_only(),
            &commit("a"),
            Some(IssueNumber(ISSUE)),
        )
        .await
        .expect("the mapping types");
    assert_eq!(ids, Default::default());
    assert!(github.requests().is_empty());
    assert!(world.rows().await.is_empty());
}

#[tokio::test]
async fn a_tracker_without_field_account_resolves_under_its_locator_owner() {
    let world = world().await;
    let at = commit("a");

    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &[]);
    script_refused_listings(&github, 3);
    let widgets = tracker(WIDGETS, None);
    assert_eq!(field_account(&widgets), Login("acme".to_owned()));
    let _ = world
        .cache(&github)
        .ids(&p1(), &widgets, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    let listings: Vec<String> = sent(&github)
        .into_iter()
        .filter(|request| request.contains("issue-fields?"))
        .collect();
    assert_eq!(listings.len(), 3);
    assert!(
        listings
            .iter()
            .all(|request| request.starts_with("GET /orgs/acme/")),
        "{listings:?}"
    );

    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &ALL);
    let _ = world
        .cache(&github)
        .ids(&p1(), &widgets, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    assert_eq!(world.rows().await, rows_at("acme", &at));

    let contrast = tracker(GADGETS, Some("Mintswarm"));
    assert_eq!(field_account(&contrast), Login("mintswarm".to_owned()));
    let github = Responder::start().await;
    script_mint(&github, GADGETS);
    script_values(&github, &[("Effort", 101), ("msw-state", 202)]);
    github.reply(200, REPO_REFUSED);
    github.reply(200, r#"[{"id": 303, "name": "Component"}]"#);
    let ids = world
        .cache(&github)
        .ids(&p1(), &contrast, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    assert!(ids.unresolved.is_empty(), "{:?}", ids.unresolved);
    assert_eq!(
        sent(&github).last().map(String::as_str),
        Some("GET /orgs/mintswarm/issue-fields?per_page=100&page=1")
    );
    let mintswarm: Vec<_> = world
        .rows()
        .await
        .into_iter()
        .filter(|row| row.1 == "mintswarm")
        .collect();
    assert_eq!(mintswarm, rows_at("mintswarm", &at));
}

#[tokio::test]
async fn two_trackers_on_one_account_share_one_row_per_field() {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &ALL);
    let cache = world.cache(&github);
    let at = commit("a");

    let _ = cache
        .ids(
            &p1(),
            &tracker(WIDGETS, None),
            &mapping(),
            &at,
            Some(IssueNumber(ISSUE)),
        )
        .await
        .expect("the mapping types");
    let requests = github.requests().len();
    let gadgets = cache
        .ids(
            &p1(),
            &tracker(GADGETS, None),
            &mapping(),
            &at,
            Some(IssueNumber(ISSUE)),
        )
        .await
        .expect("the mapping types");
    assert_eq!(gadgets.ids.len(), 3);
    assert_eq!(
        github.requests().len(),
        requests,
        "acme/gadgets sent nothing"
    );
    assert_eq!(world.rows().await, rows_at("acme", &at));
}

#[tokio::test]
async fn a_new_settings_commit_resolves_again() {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &ALL);
    let cache = world.cache(&github);
    let widgets = tracker(WIDGETS, None);

    let _ = cache
        .ids(
            &p1(),
            &widgets,
            &mapping(),
            &commit("a"),
            Some(IssueNumber(ISSUE)),
        )
        .await
        .expect("the mapping types");
    assert_eq!(github.requests().len(), 2);

    // The token is cached, so the new commit reads only the issue's values again.
    script_values(&github, &ALL);
    let ids = cache
        .ids(
            &p1(),
            &widgets,
            &mapping(),
            &commit("b"),
            Some(IssueNumber(ISSUE)),
        )
        .await
        .expect("the mapping types");
    assert_eq!(ids.ids.len(), 3);
    assert_eq!(
        sent(&github).last().map(String::as_str),
        Some(format!("GET /repos/acme/widgets/issues/{ISSUE}/issue-field-values").as_str())
    );
    assert_eq!(world.rows().await, rows_at("acme", &commit("b")));
}

#[tokio::test]
async fn a_refused_write_forgets_the_id_and_the_next_call_resolves_again() {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &ALL);
    let cache = world.cache(&github);
    let widgets = tracker(WIDGETS, None);
    let at = commit("a");

    let ids = cache
        .ids(&p1(), &widgets, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    let effort = ids.ids["Effort"];

    github.reply(422, r#"{"message":"Validation Failed"}"#);
    let writer = FieldClient::new(&github.base, "acme", "widgets")
        .expect("a field client")
        .with_retry(single_attempt());
    let field = FieldRef {
        source: FieldSource::Field {
            name: "Effort".to_owned(),
        },
        options: vec!["M".to_owned()],
    };
    let error = writer
        .pass(&Token::new(TOKEN.to_owned(), u64::MAX))
        .set_field(IssueNumber(ISSUE), &field, Some(effort), Some("M"))
        .await
        .expect_err("the write is refused");
    assert_eq!(error, FieldError::Field(FieldFinding::WriteRejected));
    cache
        .forget_on(&p1(), &widgets, "Effort", effort, &error)
        .await;
    let names: Vec<String> = world.rows().await.into_iter().map(|row| row.2).collect();
    assert_eq!(
        names,
        ["Component", "msw-state"],
        "the refused id is forgotten"
    );

    let requests = github.requests().len();
    script_values(&github, &[("Effort", 111)]);
    let ids = cache
        .ids(&p1(), &widgets, &mapping(), &at, Some(IssueNumber(ISSUE)))
        .await
        .expect("the mapping types");
    assert_eq!(ids.ids["Effort"], 111);
    assert_eq!(
        github.requests().len(),
        requests + 1,
        "only Effort is read again"
    );
    let effort_rows: Vec<_> = world
        .rows()
        .await
        .into_iter()
        .filter(|row| row.2 == "Effort")
        .collect();
    assert_eq!(
        effort_rows,
        [(
            "github".to_owned(),
            "acme".to_owned(),
            "Effort".to_owned(),
            111,
            at.0.clone()
        )]
    );
}

#[tokio::test]
async fn a_lookup_without_an_issue_resolves_from_an_admitted_item() {
    let world = world().await;
    world
        .admin
        .batch_execute(
            "INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, admitted, row_version) \
             VALUES ('p1', 'acme/widgets', 9, 'full', 'open', true, 1), \
                    ('p1', 'acme/widgets', 12, 'full', 'open', false, 1)",
        )
        .await
        .expect("the items are written");
    let github = Responder::start().await;
    script_mint(&github, WIDGETS);
    script_values(&github, &ALL);
    let cache = world.cache(&github);

    let ids = cache
        .ids(
            &p1(),
            &tracker(WIDGETS, None),
            &mapping(),
            &commit("a"),
            None,
        )
        .await
        .expect("the mapping types");
    assert_eq!(ids.ids.len(), 3);
    assert_eq!(
        sent(&github)[1],
        "GET /repos/acme/widgets/issues/9/issue-field-values"
    );
}
