//! Echo linking end to end, against Postgres: the derived via-sign-in comment, a copy of the
//! recorded `issue_comment` `created` delivery whose `performed_via_github_app` names a
//! placeholder sign-in App and not a recording, signed with the shared webhook secret and posted
//! to `serve::routes`, drained by `serve::host_when_open` over a `MemoryWatchLog` with the echo
//! linking hook in its `IngestHooks`. The stored event carries the action reference of the
//! seeded `done` comment record. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(feature = "pg-tests")]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::Request;
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_core::auth_store::{actions, identities, sessions};
use mintswarm_core::echo_links::EchoLinks;
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::plane::{self, Readiness};
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::watch::{
    AppendOutcome, Cursor, Filter, MemoryWatchLog, Page, ProjectSenders, Pruned, Retention,
    Senders, StoreFailure, WEBHOOK_KIND, WatchError, WatchLog,
};
use mintswarm_domain::auth::{
    ActionKindName, ActionOutcome, ActionRecord, ActionTarget, ClientKindName, Identity, Session,
    TokenHash,
};
use mintswarm_domain::ids::{ActionId, GitHubUserId, IdentityId, ProjectId, ProviderId, SessionId};
use mintswarm_proto::watch::v1::watch_event::Body as EventBody;
use mintswarm_proto::watch::v1::{WatchEvent, WatchFilter};
use mintswarm_server::serve::{ApiListener, IngestHooks, host_when_open, routes};
use mintswarm_server::webhooks::{Limits, Receiver, Secret};
use sha2::Sha256;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::timeout;
use tower::ServiceExt as _;
use uuid::Uuid;

/// The derived delivery, a byte-identical copy of the core fixture of the same name.
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/webhooks/issue_comment.created.via_sign_in.json"
);

/// The shared webhook secret the receiver verifies every path with.
const SECRET: &[u8] = b"an echo linking test secret";

/// The placeholder sign-in App's id the fixture's comment names.
const SIGN_IN_APP: u64 = 2_000_001;

const PROJECT: &str = "project";
const REPO: &str = "mintswarm/mintswarm";
const ACTION: &str = "019b0000-0000-7000-8000-000000000001";

/// How long the test waits for the host to drain a delivery.
const WAIT: Duration = Duration::from_secs(10);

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

/// Seeds the sender's identity and session and a `done` comment record of the fixture's comment.
async fn seed(db: &TestDatabase, payload: &serde_json::Value) {
    let pool = plane::open_pool(db.config()).expect("a pool");
    let now = SystemTime::now();
    let identity = IdentityId("identity-maintainer".to_owned());
    let session = SessionId("session-maintainer".to_owned());
    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    identities::insert(
        &tx,
        &Identity {
            id: identity.clone(),
            display_name: "maintainer".to_owned(),
            created_at: now,
            disabled: false,
        },
    )
    .await
    .expect("the identity is stored");
    sessions::insert(
        &tx,
        &Session {
            id: session.clone(),
            token_hash: TokenHash::of(b"session-token"),
            identity: identity.clone(),
            provider: ProviderId("github".to_owned()),
            client_kind: ClientKindName("CLIENT_KIND_WEB".to_owned()),
            host: None,
            created_at: now,
            last_seen: now,
            idle_limit: Duration::from_secs(3600),
            absolute_expiry: now + Duration::from_secs(86_400),
            revoked_at: None,
            login_fresh_at: None,
            admin_window_at: None,
            admin_purpose: None,
            admin_window_opener: None,
            admitted_at: None,
            interactive: true,
            github: None,
        },
    )
    .await
    .expect("the session is stored");
    let number = payload["issue"]["number"]
        .as_u64()
        .expect("an issue number");
    actions::insert(
        &tx,
        &ActionRecord {
            id: ActionId(ACTION.to_owned()),
            identity,
            session,
            github_user: GitHubUserId(payload["sender"]["id"].as_i64().expect("a sender id")),
            action_kind: ActionKindName("ACTION_KIND_COMMENT".to_owned()),
            target: ActionTarget(format!("{REPO}#{number}")),
            requested_at: now,
            outcome: ActionOutcome::Done,
            github_object_id: Some(payload["comment"]["id"].to_string()),
            echo_delivery_id: None,
            project: Some(ProjectId(PROJECT.to_owned())),
            value: None,
            echo_object_id: None,
        },
    )
    .await
    .expect("the record is stored");
    tx.commit().await.expect("the seed commits");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_via_sign_in_comment_carries_its_records_action_reference() {
    let body = std::fs::read(FIXTURE).expect("the fixture reads");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("the fixture is JSON");
    assert_eq!(
        payload["comment"]["performed_via_github_app"]["id"],
        SIGN_IN_APP
    );
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    seed(&db, &payload).await;

    let hook = EchoLinks::new(plane::open_pool(db.config()).expect("a pool"), SIGN_IN_APP).hook();
    let project_routes =
        ProjectRoutes::new(&[record(PROJECT, &[(REPO, "main")], REPO)]).expect("one project");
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
            echo_links: Some(hook),
            ..IngestHooks::default()
        },
        |_| {},
    ));
    let router = routes(readiness, receiver);

    let request = Request::post("/github/webhook/keeper")
        .header("x-github-event", "issue_comment")
        .header("x-github-delivery", "d-echo")
        .header("x-hub-signature-256", signature(SECRET, &body))
        .body(Body::from(body.clone()))
        .expect("a request");
    let status = router
        .oneshot(request)
        .await
        .expect("the router answers")
        .status();
    assert_eq!(status.as_u16(), 202);

    let filter = Filter::new(WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    let event = timeout(WAIT, async {
        loop {
            let page = log
                .read_after(None, &filter, usize::MAX, false)
                .await
                .expect("the watch log reads");
            if let Some(event) = page.events.into_iter().find(|event| {
                matches!(&event.body, Some(EventBody::GithubWebhook(webhook)) if webhook.delivery == "d-echo")
            }) {
                break event;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host drains the delivery");
    assert_eq!(
        event.action.map(|action| action.action_id).as_deref(),
        Some(ACTION)
    );
    assert!(!event.attributes.contains_key("echo"));
}
