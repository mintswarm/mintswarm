//! [`TrustPermissionCache`] on a migrated database: a first lookup reads once with the tracker's
//! installation and a second within 15 minutes reads nothing, a later one reads again and
//! replaces the entry, projects sharing a tracker key keep their own entries, a 404 is stored as
//! no access, a failed read and an unreadable table are unknown and store nothing, a failed
//! write still returns the read, logins compare ignoring ASCII case, and a changed or removed
//! tracker drops its entries.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::auth_service::Clock;
use mintswarm_core::migrations;
use mintswarm_core::projects;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::parts;
use mintswarm_core::trust_permissions::{
    InstallationPermissionReader, PermissionRead, PermissionReadError, TrackerPermissionReader,
    TrustPermissionCache,
};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, ProjectId, TrackerKey};
use mintswarm_domain::project::{AppRole, Installation, ProjectRecord, Tracker};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{RetryPolicy, SecretBytes, TokenClient};
use tokio_postgres::{Client, NoTls};

/// The App's id.
const APP_ID: u64 = 4242;
/// The installation both trackers name.
const INSTALLATION: i64 = 77;
/// 2026-11-26T12:00:00Z, the time the token client mints at.
const MINT_NOW: u64 = 1_795_694_400;
/// The minted token.
const TOKEN: &str = "ghs_trustPermissi0nCacheT0ken";
/// `p1`'s tracker.
const P1_LOCATOR: &str = "acme/p1-issues";
/// `p2`'s tracker.
const P2_LOCATOR: &str = "acme/p2-issues";
/// The key both trackers share.
const KEY: &str = "issues";

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("trust-permissions-pg")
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

/// The record of project `id` with one code repository and the tracker [`KEY`] on `locator`,
/// naming [`INSTALLATION`].
fn record(id: &str, locator: &str) -> ProjectRecord {
    let code = format!("acme/{id}-code");
    let mut parts = parts(id, &[(code.as_str(), "main")], locator);
    let key = TrackerKey::new(KEY).expect("a tracker key");
    parts.trackers[0].tracker_key = key.clone();
    parts.trackers[0].installation_id = Some(InstallationId(INSTALLATION));
    parts.decision_tracker = key;
    parts.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(INSTALLATION),
        account: Login("acme".to_owned()),
        role: AppRole::Keeper,
    }];
    ProjectRecord::new(parts).expect("a valid project record")
}

/// The tracker [`KEY`] of `record`.
fn tracker_of(record: &ProjectRecord) -> Tracker {
    record.trackers()[0].clone()
}

/// A settable clock.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(MINT_NOW),
        )))
    }

    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().expect("the lock is not poisoned");
        *now += by;
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().expect("the lock is not poisoned")
    }

    fn clock(&self) -> Clock {
        let now = Arc::clone(&self.0);
        Arc::new(move || *now.lock().expect("the lock is not poisoned"))
    }
}

/// The world a test runs in: projects `p1` and `p2`, each with tracker [`KEY`].
struct World {
    db: TestDatabase,
    pool: Pool,
    admin: Client,
    p1: ProjectRecord,
    p2: ProjectRecord,
    clock: TestClock,
}

async fn world() -> World {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies");
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let p1 = record("p1", P1_LOCATOR);
    let p2 = record("p2", P2_LOCATOR);
    projects::reconcile(&pool, &[p1.clone(), p2.clone()])
        .await
        .expect("the projects are written");
    World {
        db,
        pool,
        admin,
        p1,
        p2,
        clock: TestClock::new(),
    }
}

impl World {
    fn cache(&self, reader: Arc<dyn TrackerPermissionReader>) -> TrustPermissionCache {
        TrustPermissionCache::new(self.pool.clone(), reader, self.clock.clock())
    }

    /// Every stored entry: project, tracker key, login, permission and read time, in order.
    async fn rows(&self) -> Vec<(String, String, String, String, SystemTime)> {
        self.admin
            .query(
                "SELECT project_id, tracker_key, login, permission, read_at \
                 FROM mintswarm.trust_permissions ORDER BY project_id, tracker_key, login",
                &[],
            )
            .await
            .expect("the entries read")
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
            .collect()
    }
}

/// A scripted [`TrackerPermissionReader`] that counts its reads, records what it was given, and
/// may run a statement while it reads.
struct FakeReader {
    replies: Mutex<VecDeque<RepoRole>>,
    calls: AtomicUsize,
    seen: Mutex<Vec<(String, String, String)>>,
    during: Option<(Arc<Client>, String)>,
}

impl FakeReader {
    fn new(replies: impl IntoIterator<Item = RepoRole>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            during: None,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl TrackerPermissionReader for FakeReader {
    fn read_permission<'a>(&'a self, tracker: &'a Tracker, login: &'a Login) -> PermissionRead<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen.lock().expect("the lock is not poisoned").push((
                tracker.tracker_key.as_str().to_owned(),
                tracker.locator.clone(),
                login.0.clone(),
            ));
            if let Some((client, statement)) = &self.during {
                client
                    .batch_execute(statement)
                    .await
                    .expect("the statement runs");
            }
            self.replies
                .lock()
                .expect("the lock is not poisoned")
                .pop_front()
                .ok_or(PermissionReadError::NoInstallation)
        })
    }
}

/// A reader minting from `tokens_base` and reading at `api_base`.
fn installation_reader(tokens_base: &str, api_base: &str) -> Arc<InstallationPermissionReader> {
    let tokens = Arc::new(
        TokenClient::with_app_key(
            tokens_base.to_owned(),
            APP_ID,
            SecretBytes::new(private_key().to_vec()),
            mintswarm_github::Clock::from_fn(|| MINT_NOW),
            mintswarm_github::Sources::from_records([]),
        )
        .expect("the test App key builds a client")
        .with_retry(single_attempt()),
    );
    Arc::new(InstallationPermissionReader::new(api_base, tokens).with_retry(single_attempt()))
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

fn permission_reply(role: &str) -> String {
    format!(
        r#"{{"permission": "{role}", "role_name": "{role}", "user": {{"login": "octocat", "id": 1}}}}"#
    )
}

fn octocat() -> Login {
    Login("octocat".to_owned())
}

fn p1() -> ProjectId {
    ProjectId("p1".to_owned())
}

fn p2() -> ProjectId {
    ProjectId("p2".to_owned())
}

/// A base URL on a loopback port nothing listens on.
fn closed_base() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("bound").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

#[tokio::test]
async fn a_first_lookup_reads_once_with_the_trackers_installation_and_a_second_within_15_minutes_reads_nothing()
 {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, P1_LOCATOR);
    github.reply(200, permission_reply("write"));
    let cache = world.cache(installation_reader(&github.base, &github.base));
    let tracker = tracker_of(&world.p1);

    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::Write)
    );
    let sent: Vec<String> = github
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        sent,
        [
            format!("POST /app/installations/{INSTALLATION}/access_tokens"),
            "GET /repos/acme/p1-issues/collaborators/octocat/permission".to_owned(),
        ]
    );

    world.clock.advance(Duration::from_secs(14 * 60 + 59));
    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::Write)
    );
    assert_eq!(github.requests().len(), 2, "the second lookup sent nothing");
    assert_eq!(world.rows().await.len(), 1);
}

#[tokio::test]
async fn a_lookup_after_15_minutes_reads_again_and_replaces_the_entry() {
    let world = world().await;
    let reader = FakeReader::new([RepoRole::Write, RepoRole::Read]);
    let cache = world.cache(reader.clone());
    let tracker = tracker_of(&world.p1);

    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::Write)
    );
    world.clock.advance(Duration::from_secs(15 * 60 + 1));
    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::Read)
    );
    assert_eq!(reader.calls(), 2);
    let rows = world.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].3, "read");
    assert_eq!(rows[0].4, world.clock.now());
}

#[tokio::test]
async fn projects_sharing_a_tracker_key_keep_separate_entries() {
    let world = world().await;
    let reader = FakeReader::new([RepoRole::Admin, RepoRole::Triage]);
    let cache = world.cache(reader.clone());
    let first = tracker_of(&world.p1);
    let second = tracker_of(&world.p2);

    assert_eq!(
        cache.permission(&p1(), &first, &octocat()).await,
        Some(RepoRole::Admin)
    );
    assert_eq!(
        cache.permission(&p2(), &second, &octocat()).await,
        Some(RepoRole::Triage)
    );
    let rows = world.rows().await;
    let keys: Vec<(&str, &str, &str, &str)> = rows
        .iter()
        .map(|(project, key, login, permission, _)| {
            (
                project.as_str(),
                key.as_str(),
                login.as_str(),
                permission.as_str(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("p1", KEY, "octocat", "admin"),
            ("p2", KEY, "octocat", "triage"),
        ]
    );
    assert_eq!(
        reader
            .seen
            .lock()
            .expect("the lock is not poisoned")
            .clone(),
        [
            (KEY.to_owned(), P1_LOCATOR.to_owned(), "octocat".to_owned()),
            (KEY.to_owned(), P2_LOCATOR.to_owned(), "octocat".to_owned()),
        ]
    );

    assert_eq!(
        cache.permission(&p1(), &first, &octocat()).await,
        Some(RepoRole::Admin)
    );
    assert_eq!(
        cache.permission(&p2(), &second, &octocat()).await,
        Some(RepoRole::Triage)
    );
    assert_eq!(reader.calls(), 2, "the later lookups read nothing");
}

#[tokio::test]
async fn a_404_is_stored_as_no_access() {
    let world = world().await;
    let github = Responder::start().await;
    script_mint(&github, P1_LOCATOR);
    github.reply(404, mintswarm_github::test_fixtures::reads::PERMISSION_NONE);
    let cache = world.cache(installation_reader(&github.base, &github.base));
    let tracker = tracker_of(&world.p1);

    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::NoAccess)
    );
    let rows = world.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].3, "no_access");
    let sent = github.requests().len();
    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::NoAccess)
    );
    assert_eq!(
        github.requests().len(),
        sent,
        "the second lookup sent nothing"
    );
}

#[tokio::test]
async fn a_failed_read_is_unknown_and_stores_nothing() {
    let world = world().await;
    let tracker = tracker_of(&world.p1);

    // A 500 permission reply.
    let github = Responder::start().await;
    script_mint(&github, P1_LOCATOR);
    github.reply(500, r#"{"message": "Server Error"}"#);
    let cache = world.cache(installation_reader(&github.base, &github.base));
    assert_eq!(cache.permission(&p1(), &tracker, &octocat()).await, None);
    assert!(world.rows().await.is_empty(), "a 500 stores nothing");

    // A transport error: the read goes to a port nothing listens on.
    let github = Responder::start().await;
    script_mint(&github, P1_LOCATOR);
    let cache = world.cache(installation_reader(&github.base, &closed_base()));
    assert_eq!(cache.permission(&p1(), &tracker, &octocat()).await, None);
    assert!(
        world.rows().await.is_empty(),
        "a transport error stores nothing"
    );

    // A refused mint.
    let github = Responder::start().await;
    github.reply(404, r#"{"message": "Not Found"}"#);
    let cache = world.cache(installation_reader(&github.base, &github.base));
    assert_eq!(cache.permission(&p1(), &tracker, &octocat()).await, None);
    assert!(
        world.rows().await.is_empty(),
        "a refused mint stores nothing"
    );

    // A tracker without an installation.
    let github = Responder::start().await;
    let cache = world.cache(installation_reader(&github.base, &github.base));
    let mut uninstalled = tracker.clone();
    uninstalled.installation_id = None;
    assert_eq!(
        cache.permission(&p1(), &uninstalled, &octocat()).await,
        None
    );
    assert!(github.requests().is_empty());
    assert!(
        world.rows().await.is_empty(),
        "no installation stores nothing"
    );
}

#[tokio::test]
async fn a_failed_store_write_returns_the_read_and_stores_nothing() {
    let world = world().await;
    let (client, connection) = world
        .db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let reader = Arc::new(FakeReader {
        replies: Mutex::new(VecDeque::from([RepoRole::Write])),
        calls: AtomicUsize::new(0),
        seen: Mutex::new(Vec::new()),
        during: Some((
            Arc::new(client),
            "DELETE FROM mintswarm.project_trackers \
             WHERE project_id = 'p1' AND tracker_key = 'issues'"
                .to_owned(),
        )),
    });
    let cache = world.cache(reader.clone());
    assert_eq!(
        cache
            .permission(&p1(), &tracker_of(&world.p1), &octocat())
            .await,
        Some(RepoRole::Write)
    );
    assert_eq!(reader.calls(), 1);
    assert!(world.rows().await.is_empty());
}

#[tokio::test]
async fn an_unreadable_table_is_unknown_with_no_read() {
    let world = world().await;
    let reader = FakeReader::new([RepoRole::Write]);
    let cache = world.cache(reader.clone());
    world
        .admin
        .batch_execute("ALTER TABLE mintswarm.trust_permissions RENAME TO trust_permissions_away")
        .await
        .expect("the table is renamed");
    assert_eq!(
        cache
            .permission(&p1(), &tracker_of(&world.p1), &octocat())
            .await,
        None
    );
    assert_eq!(reader.calls(), 0);
    world
        .admin
        .batch_execute("ALTER TABLE mintswarm.trust_permissions_away RENAME TO trust_permissions")
        .await
        .expect("the table is renamed back");
}

#[tokio::test]
async fn logins_compare_ignoring_ascii_case() {
    let world = world().await;
    let reader = FakeReader::new([RepoRole::Maintain]);
    let cache = world.cache(reader.clone());
    let tracker = tracker_of(&world.p1);
    assert_eq!(
        cache
            .permission(&p1(), &tracker, &Login("OctoCat".to_owned()))
            .await,
        Some(RepoRole::Maintain)
    );
    assert_eq!(
        cache.permission(&p1(), &tracker, &octocat()).await,
        Some(RepoRole::Maintain)
    );
    assert_eq!(reader.calls(), 1);
    let rows = world.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, "octocat");
}

#[tokio::test]
async fn a_changed_or_removed_tracker_drops_its_entries() {
    let world = world().await;
    let reader = FakeReader::new([RepoRole::Write, RepoRole::Read, RepoRole::Admin]);
    let cache = world.cache(reader.clone());
    assert_eq!(
        cache
            .permission(&p1(), &tracker_of(&world.p1), &octocat())
            .await,
        Some(RepoRole::Write)
    );
    assert_eq!(
        cache
            .permission(&p2(), &tracker_of(&world.p2), &octocat())
            .await,
        Some(RepoRole::Read)
    );
    assert_eq!(world.rows().await.len(), 2);

    // `p1`'s tracker keeps its key and moves to a locator no repository of `p2` names.
    const MOVED: &str = "acme/p1-tracker";
    let mut changed = parts("p1", &[("acme/p1-code", "main")], P1_LOCATOR);
    let key = TrackerKey::new(KEY).expect("a tracker key");
    changed.trackers[0].tracker_key = key.clone();
    changed.trackers[0].locator = MOVED.to_owned();
    changed.trackers[0].installation_id = Some(InstallationId(INSTALLATION));
    changed.decision_tracker = key;
    changed.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(INSTALLATION),
        account: Login("acme".to_owned()),
        role: AppRole::Keeper,
    }];
    let changed = ProjectRecord::new(changed).expect("a valid project record");
    projects::reconcile(&world.pool, std::slice::from_ref(&changed))
        .await
        .expect("the changed project is written");

    let locator: String = world
        .admin
        .query_one(
            "SELECT locator FROM mintswarm.project_trackers \
             WHERE project_id = 'p1' AND tracker_key = 'issues'",
            &[],
        )
        .await
        .expect("the tracker is still there")
        .get(0);
    assert_eq!(locator, MOVED, "the reconcile changed the tracker");
    let rows = world.rows().await;
    let projects: Vec<&str> = rows.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(projects, ["p2"], "p2's entry stays and p1's is gone");

    assert_eq!(
        cache
            .permission(&p1(), &tracker_of(&changed), &octocat())
            .await,
        Some(RepoRole::Admin)
    );
    assert_eq!(reader.calls(), 3, "p1's next lookup reads again");
    assert_eq!(world.rows().await.len(), 2);

    world
        .admin
        .execute(
            "DELETE FROM mintswarm.project_trackers \
             WHERE project_id = 'p1' AND tracker_key = 'issues'",
            &[],
        )
        .await
        .expect("the tracker is deleted");
    let rows = world.rows().await;
    let projects: Vec<&str> = rows.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(projects, ["p2"], "the removed tracker's entry is gone");
}
