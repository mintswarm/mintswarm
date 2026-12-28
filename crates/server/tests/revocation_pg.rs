//! The revocation webhook end to end, against Postgres: the recorded `github_app_authorization`
//! `revoked` delivery, signed with the shared webhook secret and posted to `serve::routes`,
//! drained by `serve::host_when_open` over a `MemoryWatchLog` with the revocation hook `serve`
//! builds. On the keeper's path it revokes nothing, with a bad signature it is refused, and on the
//! envoy's path it sets the sender's link `revoked`, deletes its entry and appends one
//! `availability.link_changed`, leaving another person's link as it is; a redelivery adds no
//! second event. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(feature = "pg-tests")]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::{KeySource, Secret as ConfigSecret, SecretStoreSettings};
use mintswarm_core::auth_service::GitHubLinks;
use mintswarm_core::auth_store::{identities, links};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _, SingleTenant, TenantId};
use mintswarm_core::migrations;
use mintswarm_core::plane::{self, Readiness};
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{
    AppendOutcome, Cursor, Filter, LINK_CHANGED_KIND, MemoryWatchLog, Page, ProjectSenders, Pruned,
    Retention, Senders, StoreFailure, WEBHOOK_KIND, WatchError, WatchLog,
};
use mintswarm_domain::auth::{GitHubLink, Identity, LinkStateName, SecretRef};
use mintswarm_domain::ids::{GitHubUserId, IdentityId};
use mintswarm_github::{KeyStoreError, Tools};
use mintswarm_proto::auth::v1::LinkState;
use mintswarm_proto::watch::v1::watch_event::Body as EventBody;
use mintswarm_proto::watch::v1::{LinkChanged, WatchEvent, WatchFilter};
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

/// The recorded delivery, stripped of the person's login, id, node id and avatar.
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/webhooks/github_app_authorization.revoked.json"
);

/// The shared webhook secret the receiver verifies every path with.
const SECRET: &[u8] = b"a revocation test secret";

/// The key of the store of secrets, the base64 of 32 zero bytes.
const STORE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// The sign-in App's id, which the links name.
const APP_ID: u64 = 103;

/// The second person's GitHub user id, whose link no delivery names.
const OTHER_USER: i64 = 7_001;

/// How long the test waits for the host to drain a delivery.
const WAIT: Duration = Duration::from_secs(10);

/// The recorded delivery's body and its sender's GitHub user id, read from the fixture.
fn recorded() -> (Vec<u8>, i64) {
    let body = std::fs::read(FIXTURE).expect("the fixture reads");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("the fixture is JSON");
    assert_eq!(payload["action"], "revoked");
    let sender = payload["sender"]["id"]
        .as_i64()
        .expect("the fixture names its sender's id");
    (body, sender)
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

/// The identity linked to GitHub user `github_user`.
fn identity_of(github_user: i64) -> IdentityId {
    IdentityId(format!("identity-{github_user}"))
}

/// The name of the link entry of GitHub user `github_user`'s identity.
fn entry_of(github_user: i64) -> SecretRef {
    SecretRef(format!("github-link/{}", identity_of(github_user).0))
}

/// Seeds an active link of the sign-in App for each of `github_users`, with an entry each.
async fn seed_links(db: &TestDatabase, secrets: &PgSecretStore, github_users: &[i64]) {
    let pool = plane::open_pool(db.config()).expect("a pool");
    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    for &github_user in github_users {
        let identity = identity_of(github_user);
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
        secrets
            .write(&tx, &entry_of(github_user), br#"{"access": "not-a-token"}"#)
            .await
            .expect("the entry is written");
        links::insert(
            &tx,
            &TenantId(SingleTenant::TENANT.to_owned()),
            &GitHubLink {
                identity,
                github_user: GitHubUserId(github_user),
                login: format!("user-{github_user}"),
                app_id: APP_ID,
                token_ref: entry_of(github_user),
                authorised_at: now,
                state: LinkStateName(LinkState::Active.as_str_name().to_owned()),
            },
        )
        .await
        .expect("the link is stored");
    }
    tx.commit().await.expect("the seed commits");
}

/// The plane with links seeded for `github_users`, its host draining the receiver's queue.
async fn setup(github_users: &[i64]) -> Plane {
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
    let secrets = PgSecretStore::open(
        &SecretStoreSettings {
            key: KeySource::Given(ConfigSecret::new(STORE_KEY)),
        },
        &Tools::default(),
        Err(KeyStoreError::NoHome),
    )
    .await
    .expect("the test key opens the store");
    seed_links(&db, &secrets, github_users).await;

    let hook = GitHubLinks::new(secrets, APP_ID, None)
        .revocations(plane::open_pool(db.config()).expect("a pool"));
    let secret = Secret::new(SECRET.to_vec()).expect("a secret");
    let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
    let (_ready, readiness) = watch::channel(Readiness::default());
    let log = Arc::new(MemoryWatchLog::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let opened = Arc::clone(&log);
    tokio::spawn(host_when_open(
        async move { Shared(opened) },
        ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
        deliveries,
        ApiListener::watch_only(listener),
        Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
        IngestHooks {
            authorisation_revoked: Some(hook),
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
    /// Posts `body` as `event` delivery `delivery` to `path`, signed with `key`: the status.
    async fn post(&self, path: &str, event: &str, delivery: &str, body: &[u8], key: &[u8]) -> u16 {
        let request = Request::post(path)
            .header("x-github-event", event)
            .header("x-github-delivery", delivery)
            .header("x-hub-signature-256", signature(key, body))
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
        assert_eq!(self.post(path, "ping", delivery, body, SECRET).await, 202);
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

    /// The stored state of GitHub user `github_user`'s link.
    async fn state_of(&self, github_user: i64) -> String {
        self.admin
            .query_one(
                "SELECT state FROM mintswarm.github_links WHERE github_user = $1",
                &[&github_user],
            )
            .await
            .expect("the link is stored")
            .get(0)
    }

    /// How many versions GitHub user `github_user`'s link entry has.
    async fn versions(&self, github_user: i64) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.secret_versions WHERE name = $1",
                &[&entry_of(github_user).0],
            )
            .await
            .expect("the versions count")
            .get(0)
    }

    /// The identity each stored `availability.link_changed` event names, in log order.
    async fn link_events(&self) -> Vec<String> {
        self.admin
            .query(
                "SELECT envelope FROM mintswarm.watch_log WHERE kind = $1 ORDER BY id",
                &[&LINK_CHANGED_KIND],
            )
            .await
            .expect("the watch log reads")
            .into_iter()
            .map(|row| {
                let envelope: Vec<u8> = row.get(0);
                let event = WatchEvent::decode(envelope.as_slice()).expect("the envelope decodes");
                match event.body {
                    Some(EventBody::LinkChanged(LinkChanged { identity_id })) => identity_id,
                    other => panic!("a link_changed event carries LinkChanged, not {other:?}"),
                }
            })
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recorded_revocation_revokes_the_senders_link_on_the_envoys_path_only() {
    let (body, sender) = recorded();
    assert_ne!(sender, OTHER_USER);
    let plane = setup(&[sender, OTHER_USER]).await;
    let event = "github_app_authorization";
    let active = LinkState::Active.as_str_name();

    // The keeper's path: stored, and asserted only once a later ping is drained.
    assert_eq!(
        plane
            .post("/github/webhook/keeper", event, "d-keeper", &body, SECRET)
            .await,
        202
    );
    plane.ping_through("/github/webhook/keeper", "p-1").await;
    assert!(plane.stored("d-keeper").await);
    assert_eq!(plane.state_of(sender).await, active);
    assert!(plane.link_events().await.is_empty());

    // A bad signature on the envoy's path is refused.
    assert_eq!(
        plane
            .post(
                "/github/webhook/envoy",
                event,
                "d-bad",
                &body,
                b"another secret"
            )
            .await,
        401
    );
    plane.ping_through("/github/webhook/envoy", "p-2").await;
    assert_eq!(plane.state_of(sender).await, active);
    assert!(plane.link_events().await.is_empty());

    // The envoy's path, signed with the shared secret.
    assert_eq!(
        plane
            .post("/github/webhook/envoy", event, "d-envoy", &body, SECRET)
            .await,
        202
    );
    timeout(WAIT, async {
        while plane.state_of(sender).await == active {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the link is revoked within the wait");
    assert_eq!(
        plane.state_of(sender).await,
        LinkState::Revoked.as_str_name()
    );
    assert_eq!(
        plane.versions(sender).await,
        0,
        "the entry has no version left"
    );
    assert_eq!(plane.link_events().await, [identity_of(sender).0]);
    assert_eq!(plane.state_of(OTHER_USER).await, active);
    assert_eq!(plane.versions(OTHER_USER).await, 1);

    // A redelivery is a duplicate and adds no second event.
    assert_eq!(
        plane
            .post("/github/webhook/envoy", event, "d-envoy", &body, SECRET)
            .await,
        202
    );
    plane.ping_through("/github/webhook/envoy", "p-3").await;
    assert_eq!(plane.link_events().await, [identity_of(sender).0]);
    assert_eq!(
        plane.state_of(sender).await,
        LinkState::Revoked.as_str_name()
    );
}
