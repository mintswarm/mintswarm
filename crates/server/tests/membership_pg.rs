//! The membership webhook end to end, against Postgres: the documented `organization`
//! `member_removed` delivery, with placeholder accounts, signed with the shared webhook secret
//! and posted to `serve::routes`, drained by `serve::host_when_open` over a `MemoryWatchLog`
//! with the membership hook over routes that serve `placeholder-org/widgets`. On the keeper's
//! path it is stored and changes nothing; on the envoy's path it revokes the session that
//! organisation admitted, drops the person's RepoRole entry on the served repository and
//! appends one `availability.role_changed` for it. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(feature = "pg-tests")]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_core::auth_service::MembershipChanges;
use mintswarm_core::auth_store::{identities, repo_roles, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::plane::{self, Readiness};
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::watch::{
    AppendOutcome, Cursor, Filter, MemoryWatchLog, Page, ProjectSenders, Pruned, ROLE_CHANGED_KIND,
    Retention, Senders, StoreFailure, WEBHOOK_KIND, WatchError, WatchLog,
};
use mintswarm_domain::auth::{ClientKindName, GitHubSessionFacts, Identity, Session, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProviderId, SessionId};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::watch::v1::watch_event::Body as EventBody;
use mintswarm_proto::watch::v1::{WatchEvent, WatchFilter};
use mintswarm_server::serve::{ApiListener, IngestHooks, host_when_open, routes};
use mintswarm_server::webhooks::{Limits, Receiver, Secret};
use prost_reflect::prost::Message as _;
use sha2::Sha256;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_postgres::{Client, NoTls};
use tower::ServiceExt as _;
use uuid::Uuid;

/// The documented delivery, with placeholder accounts.
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/webhooks/organization.member_removed.json"
);

/// The shared webhook secret the receiver verifies every path with.
const SECRET: &[u8] = b"a membership test secret";

/// The served repository the organisation owns.
const WIDGETS: &str = "placeholder-org/widgets";

/// The session the organisation admitted.
const SESSION: &str = "org-admitted";

/// How long the test waits for the host to drain a delivery.
const WAIT: Duration = Duration::from_secs(10);

/// The documented delivery's body and the removed person's GitHub user id.
fn documented() -> (Vec<u8>, i64) {
    let body = std::fs::read(FIXTURE).expect("the fixture reads");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("the fixture is JSON");
    assert_eq!(payload["action"], "member_removed");
    let user = payload["membership"]["user"]["id"]
        .as_i64()
        .expect("the fixture names the member's id");
    (body, user)
}

/// The `sha256=` signature of `body` with `key`.
fn signature(key: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256={hex}")
}

/// A watch log the host and the test share: the host opens it, the test reads it.
struct Shared(Arc<MemoryWatchLog>);

impl WatchLog for Shared {
    type Error = WatchError;

    fn failure(error: &WatchError) -> StoreFailure {
        MemoryWatchLog::failure(error)
    }

    async fn append(
        &self,
        event: WatchEvent,
        payload: Vec<u8>,
        delivery: Option<String>,
        at: SystemTime,
    ) -> Result<AppendOutcome, WatchError> {
        self.0.append(event, payload, delivery, at).await
    }

    fn epoch(&self) -> Uuid {
        self.0.epoch()
    }

    async fn read_after(
        &self,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, WatchError> {
        self.0
            .read_after(after, filter, limit, include_payload)
            .await
    }

    async fn head(&self) -> Result<Option<Cursor>, WatchError> {
        self.0.head().await
    }

    async fn oldest(&self) -> Result<Option<Cursor>, WatchError> {
        self.0.oldest().await
    }

    async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, WatchError> {
        self.0.prune(retention, now).await
    }
}

/// The plane under test: the database, an admin connection, the routes the deliveries are
/// posted to, and the watch log the host ingests into.
struct Plane {
    _db: TestDatabase,
    admin: Client,
    routes: Router,
    log: Arc<MemoryWatchLog>,
}

/// Seeds an identity with a github session of `user` admitted by `Placeholder-Org`, and the
/// person's RepoRole entry on [`WIDGETS`].
async fn seed(db: &TestDatabase, user: i64) {
    let pool = plane::open_pool(db.config()).expect("a pool");
    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let identity = IdentityId("identity-1".to_owned());
    identities::insert(
        &tx,
        &Identity {
            id: identity.clone(),
            display_name: identity.0.clone(),
            created_at: now,
            disabled: false,
        },
    )
    .await
    .expect("the identity is stored");
    sessions::insert(
        &tx,
        &Session {
            id: SessionId(SESSION.to_owned()),
            token_hash: TokenHash::of(SESSION.as_bytes()),
            identity,
            provider: ProviderId("github".to_owned()),
            client_kind: ClientKindName("CLIENT_KIND_CLI".to_owned()),
            host: None,
            created_at: now,
            last_seen: now,
            idle_limit: Duration::from_secs(86_400),
            absolute_expiry: now + Duration::from_secs(14 * 86_400),
            revoked_at: None,
            login_fresh_at: Some(now),
            admin_window_at: None,
            admin_purpose: None,
            admin_window_opener: None,
            admitted_at: Some(now),
            interactive: true,
            github: Some(GitHubSessionFacts {
                user: GitHubUserId(user),
                login: "person".to_owned(),
                organisation: Some("Placeholder-Org".to_owned()),
            }),
        },
    )
    .await
    .expect("the session is stored");
    repo_roles::upsert(&tx, WIDGETS, &GitHubUserId(user), RepoRole::Write, now)
        .await
        .expect("the entry is stored");
    tx.commit().await.expect("the seed commits");
}

/// The plane with [`seed`] for `user`, its host draining the receiver's queue.
async fn setup(user: i64) -> Plane {
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    seed(&db, user).await;

    let hook = MembershipChanges::new([WIDGETS.to_owned()])
        .hook(plane::open_pool(db.config()).expect("a pool"));
    let project_routes = ProjectRoutes::new(&[record("project", &[(WIDGETS, "main")], WIDGETS)])
        .expect("one project");
    let secret = Secret::new(SECRET.to_vec()).expect("a secret");
    let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
    let (_ready, readiness) = watch::channel(Readiness::default());
    let log = Arc::new(MemoryWatchLog::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let opened = Arc::clone(&log);
    tokio::spawn(host_when_open(
        async move { Shared(opened) },
        ProjectSenders::new(Senders::default(), project_routes),
        deliveries,
        ApiListener::watch_only(listener),
        Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
        IngestHooks {
            membership_changes: Some(hook),
            ..IngestHooks::default()
        },
        |_| {},
    ));
    Plane {
        _db: db,
        admin,
        routes: routes(readiness, receiver),
        log,
    }
}

impl Plane {
    /// Posts `body` as `event` delivery `delivery` to `path`, signed with the shared secret: the
    /// status.
    async fn post(&self, path: &str, event: &str, delivery: &str, body: &[u8]) -> u16 {
        let request = Request::post(path)
            .header("x-github-event", event)
            .header("x-github-delivery", delivery)
            .header("x-hub-signature-256", signature(SECRET, body))
            .body(Body::from(body.to_vec()))
            .expect("a request");
        self.routes
            .clone()
            .oneshot(request)
            .await
            .expect("the router answers")
            .status()
            .as_u16()
    }

    /// Posts a signed `ping` as delivery `delivery` to `path` and waits until the host stored
    /// it: the drain ingests one delivery at a time, hooks included, so every delivery queued
    /// before it is done.
    async fn ping_through(&self, path: &str, delivery: &str) {
        let body = br#"{"zen":"Keep it simple."}"#;
        assert_eq!(self.post(path, "ping", delivery, body).await, 202);
        timeout(WAIT, async {
            while !self.stored(delivery).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the host drains the ping");
    }

    /// Whether the watch log holds the delivery `delivery`.
    async fn stored(&self, delivery: &str) -> bool {
        let filter = Filter::new(WatchFilter {
            kinds: vec![WEBHOOK_KIND.to_owned()],
            ..WatchFilter::default()
        })
        .expect("a valid filter");
        let page = self
            .log
            .read_after(None, &filter, usize::MAX, false)
            .await
            .expect("the watch log reads");
        page.events.iter().any(|event| {
            matches!(&event.body, Some(EventBody::GithubWebhook(webhook)) if webhook.delivery == delivery)
        })
    }

    /// Whether the organisation's session is revoked.
    async fn revoked(&self) -> bool {
        self.admin
            .query_one(
                "SELECT revoked_at IS NOT NULL FROM mintswarm.sessions WHERE id = $1",
                &[&SESSION],
            )
            .await
            .expect("the session is stored")
            .get(0)
    }

    /// How many RepoRole entries are left.
    async fn entries(&self) -> i64 {
        self.admin
            .query_one("SELECT count(*) FROM mintswarm.repo_roles", &[])
            .await
            .expect("the entries count")
            .get(0)
    }

    /// The repository each stored `availability.role_changed` event names, in log order.
    async fn role_events(&self) -> Vec<String> {
        self.admin
            .query(
                "SELECT envelope FROM mintswarm.watch_log WHERE kind = $1 ORDER BY id",
                &[&ROLE_CHANGED_KIND],
            )
            .await
            .expect("the watch log reads")
            .into_iter()
            .map(|row| {
                let envelope: Vec<u8> = row.get(0);
                let event = WatchEvent::decode(envelope.as_slice()).expect("the envelope decodes");
                event.subject.expect("a subject").repository
            })
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_documented_removal_ends_the_admitted_session_on_the_envoys_path_only() {
    let (body, user) = documented();
    let plane = setup(user).await;
    let event = "organization";

    // The keeper's path: stored, and asserted only once a later ping is drained.
    assert_eq!(
        plane
            .post("/github/webhook/keeper", event, "d-keeper", &body)
            .await,
        202
    );
    plane.ping_through("/github/webhook/keeper", "p-1").await;
    assert!(plane.stored("d-keeper").await);
    assert!(!plane.revoked().await);
    assert_eq!(plane.entries().await, 1);
    assert!(plane.role_events().await.is_empty());

    // The envoy's path.
    assert_eq!(
        plane
            .post("/github/webhook/envoy", event, "d-envoy", &body)
            .await,
        202
    );
    timeout(WAIT, async {
        while !plane.revoked().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session is revoked within the wait");
    plane.ping_through("/github/webhook/envoy", "p-2").await;
    assert!(plane.stored("d-envoy").await);
    assert_eq!(plane.entries().await, 0);
    assert_eq!(plane.role_events().await, [WIDGETS]);
}
