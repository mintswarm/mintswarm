//! The auth records' store in its caller's `PgTx`: the uniqueness rules of bindings, links and
//! session token hashes, a session found by its token's hash with the token never stored, the
//! auth.v1 names refused on write and on read and every value round-tripped, the broken link
//! state refused by the link insert and update, the link row lock's bounded wait, the single
//! use of pre-sessions and host confirmations and the host confirmations' unlocked read,
//! accepted states with their removal and their per-project lock, and no pre-session flow value
//! in any error or `Debug` output; the static login tokens, unique by name and hash, revoked
//! and removed, found through an identity's binding, with the token never
//! stored; the sessions of one identity, newest first, and a github session's admission facts;
//! the device logins, consumed once, with their sealed code redacted, and a web device login's
//! user code and verification URL; the pre-sessions' provider, their unlocked read and their
//! sweep of the used and expired; and the RepoRole cache's entries, fresh by their read time
//! and invalidated one by one; and the envoy's grants cache, whose stores yield to a raised
//! drop epoch, whose refused installations go without raising it, whose drops wait for a store
//! holding the epoch lock, and whose answers need a fresh repository row and installation row.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::auth_store::{
    AuthStoreError, Consumed, LINK_LOCK_WAIT, Uniqueness, accepted, actions, app_grants, bindings,
    device_logins, host_confirmations, identities, links, login_tokens, pre_sessions, repo_roles,
    sessions,
};
use mintswarm_core::ext::{PgTx, SingleTenant, TenantId};
use mintswarm_core::migrations;
use mintswarm_core::queue::LOCK_WAIT_DEFAULT;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, ActionKindName,
    ActionOutcome, ActionRecord, ActionTarget, AdminPurpose, AdminWindowOpener, ClientKindName,
    GitHubLink, GitHubSessionFacts, HostConfirmation, Identity, LinkStateName, LoginBinding,
    LoginToken, OneTimeRefusal, PreSession, PreSessionPurpose, SecretRef, Session, TokenHash,
};
use mintswarm_domain::ids::{
    ActionId, GitHubUserId, IdentityId, ProjectId, ProviderId, RevId, SessionId,
};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::auth::v1::{ActionKind, ClientKind, LinkState};
use tokio_postgres::{Client, NoTls};

/// The project the accepted states belong to.
const PROJECT: &str = "auth-project";

/// A 40-byte session token that no column may hold.
const TOKEN: &[u8; 40] = b"session-token-marker-0123456789-abcdefgh";

/// The pre-session flow values that no error or `Debug` output may show.
const STATE: &str = "state-marker-5b1f0c";
const VERIFIER: &str = "verifier-marker-9d2e47";
const NONCE: &str = "nonce-marker-3a8c61";

/// A pool on `db`. A checkout waits at most 5 seconds, so a lost permit fails instead of
/// hanging.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A fresh database with the embedded tree applied and a project, a pool on it and a plain
/// connection for checks.
async fn setup() -> (TestDatabase, Pool, Client) {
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
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default');"
        ))
        .await
        .expect("the test database answers");
    let pool = pool_on(&db);
    (db, pool, admin)
}

/// `secs` whole seconds after the epoch, which `timestamptz` keeps exactly.
fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

/// The time the records are made at.
fn now() -> SystemTime {
    at(1_800_000_000)
}

fn tenant(name: &str) -> TenantId {
    TenantId(name.to_owned())
}

fn default_tenant() -> TenantId {
    tenant(SingleTenant::TENANT)
}

fn identity(id: &str) -> Identity {
    Identity {
        id: IdentityId(id.to_owned()),
        display_name: format!("person {id}"),
        created_at: now(),
        disabled: false,
    }
}

fn session(id: &str, identity: &str, token: &[u8], client_kind: &str) -> Session {
    Session {
        id: SessionId(id.to_owned()),
        token_hash: TokenHash::of(token),
        identity: IdentityId(identity.to_owned()),
        provider: ProviderId("github".to_owned()),
        client_kind: ClientKindName(client_kind.to_owned()),
        host: Some("laptop".to_owned()),
        created_at: now(),
        last_seen: at(1_800_000_060),
        idle_limit: Duration::from_secs(24 * 60 * 60),
        absolute_expiry: at(1_801_000_000),
        revoked_at: None,
        login_fresh_at: Some(now()),
        admin_window_at: Some(at(1_800_000_030)),
        admin_purpose: Some(AdminPurpose("settings".to_owned())),
        admin_window_opener: Some(AdminWindowOpener::HostConfirmation),
        admitted_at: Some(now()),
        interactive: true,
        github: None,
    }
}

fn link(identity: &str, github_user: i64, state: &str) -> GitHubLink {
    GitHubLink {
        identity: IdentityId(identity.to_owned()),
        github_user: GitHubUserId(github_user),
        login: format!("user{github_user}"),
        app_id: 42,
        token_ref: SecretRef(format!("github-link/{identity}")),
        authorised_at: now(),
        state: LinkStateName(state.to_owned()),
    }
}

fn action(id: &str, identity: &str, session: &str, action_kind: &str) -> ActionRecord {
    ActionRecord {
        id: ActionId(id.to_owned()),
        identity: IdentityId(identity.to_owned()),
        session: SessionId(session.to_owned()),
        github_user: GitHubUserId(7),
        action_kind: ActionKindName(action_kind.to_owned()),
        target: ActionTarget("O/R#12".to_owned()),
        requested_at: now(),
        outcome: ActionOutcome::Started,
        github_object_id: None,
        echo_delivery_id: None,
        project: Some(ProjectId(PROJECT.to_owned())),
        value: None,
        echo_object_id: None,
    }
}

fn pre_session(key: &[u8]) -> PreSession {
    PreSession {
        cookie_hash: TokenHash::of(key),
        provider: ProviderId("github-enterprise".to_owned()),
        purpose: PreSessionPurpose::Login,
        state: Some(STATE.to_owned()),
        pkce_verifier: Some(VERIFIER.to_owned()),
        nonce: Some(NONCE.to_owned()),
        return_to: Some("/projects".to_owned()),
        session: None,
        created_at: now(),
        used_at: None,
        redirect_uri: None,
    }
}

fn confirmation(code: &[u8], session: &str) -> HostConfirmation {
    HostConfirmation {
        code_hash: TokenHash::of(code),
        session: SessionId(session.to_owned()),
        purpose: AdminPurpose("settings".to_owned()),
        created_at: now(),
        expires_at: HostConfirmation::expiry_for(now()),
        used_at: None,
    }
}

async fn begin(pool: &Pool) -> PgTx {
    PgTx::begin(pool).await.expect("a transaction begins")
}

/// Stores `ids` as identities, committed.
async fn seed_identities(pool: &Pool, ids: &[&str]) {
    let tx = begin(pool).await;
    for id in ids {
        identities::insert(&tx, &identity(id))
            .await
            .expect("the identity is stored");
    }
    tx.commit().await.expect("the transaction commits");
}

/// Stores identity `identity` with session `id` of token `token`, committed.
async fn seed_session(pool: &Pool, identity: &str, id: &str, token: &[u8]) {
    seed_identities(pool, &[identity]).await;
    let tx = begin(pool).await;
    sessions::insert(&tx, &session(id, identity, token, "CLIENT_KIND_WEB"))
        .await
        .expect("the session is stored");
    tx.commit().await.expect("the transaction commits");
}

/// The rows of `table`.
async fn count(admin: &Client, table: &str) -> i64 {
    admin
        .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
        .await
        .expect("the table counts its rows")
        .get(0)
}

/// Asserts that `result` is [`AuthStoreError::Conflict`] with `rule`.
fn assert_conflict<T: std::fmt::Debug>(result: Result<T, AuthStoreError>, rule: Uniqueness) {
    match result {
        Err(AuthStoreError::Conflict(got)) => assert_eq!(got, rule),
        other => panic!("expected a conflict of {rule:?}, got {other:?}"),
    }
}

/// Asserts that `result` is [`AuthStoreError::Unwritable`] for the link state `name`.
fn assert_unwritable<T: std::fmt::Debug>(result: Result<T, AuthStoreError>, name: &str) {
    match result {
        Err(AuthStoreError::Unwritable {
            column,
            name: got_name,
        }) => {
            assert_eq!(column, "github_links.state");
            assert_eq!(got_name, name);
        }
        other => panic!("expected Unwritable for {name:?}, got {other:?}"),
    }
}

/// Asserts that `result` is [`AuthStoreError::UnknownName`] for `column` and `name`.
fn assert_unknown<T: std::fmt::Debug>(result: Result<T, AuthStoreError>, column: &str, name: &str) {
    match result {
        Err(AuthStoreError::UnknownName {
            column: got_column,
            name: got_name,
        }) => {
            assert_eq!(got_column, column);
            assert_eq!(got_name, name);
        }
        other => panic!("expected UnknownName for {column} {name:?}, got {other:?}"),
    }
}

#[tokio::test]
async fn a_second_binding_with_the_same_provider_and_subject_is_refused() {
    let (_db, pool, admin) = setup().await;
    seed_identities(&pool, &["identity-1", "identity-2"]).await;
    let binding = |provider: &str, identity: &str| LoginBinding {
        provider: ProviderId(provider.to_owned()),
        subject: "12345".to_owned(),
        identity: IdentityId(identity.to_owned()),
    };
    let tx = begin(&pool).await;
    bindings::insert(&tx, &binding("github", "identity-1"))
        .await
        .expect("the first binding is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_conflict(
        bindings::insert(&tx, &binding("github", "identity-2")).await,
        Uniqueness::Binding,
    );
    tx.rollback().await.expect("the transaction rolls back");

    let tx = begin(&pool).await;
    bindings::insert(&tx, &binding("token", "identity-2"))
        .await
        .expect("the same subject under another provider is stored");
    let found = bindings::find(&tx, &ProviderId("github".to_owned()), "12345")
        .await
        .unwrap();
    assert_eq!(found, Some(binding("github", "identity-1")));
    tx.commit().await.expect("the transaction commits");
    assert_eq!(count(&admin, "login_bindings").await, 2);
}

#[tokio::test]
async fn a_second_link_for_an_identity_is_refused() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1"]).await;
    let tx = begin(&pool).await;
    links::insert(
        &tx,
        &default_tenant(),
        &link("identity-1", 7, "LINK_STATE_ACTIVE"),
    )
    .await
    .expect("the first link is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_conflict(
        links::insert(
            &tx,
            &default_tenant(),
            &link("identity-1", 8, "LINK_STATE_ACTIVE"),
        )
        .await,
        Uniqueness::LinkIdentity,
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_github_user_linked_to_a_second_identity_in_a_tenant_is_refused() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1", "identity-2"]).await;
    let tx = begin(&pool).await;
    links::insert(
        &tx,
        &default_tenant(),
        &link("identity-1", 7, "LINK_STATE_ACTIVE"),
    )
    .await
    .expect("the first link is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_conflict(
        links::insert(
            &tx,
            &default_tenant(),
            &link("identity-2", 7, "LINK_STATE_ACTIVE"),
        )
        .await,
        Uniqueness::LinkGitHubUser,
    );
    tx.rollback().await.expect("the transaction rolls back");

    let tx = begin(&pool).await;
    links::insert(
        &tx,
        &tenant("other"),
        &link("identity-2", 7, "LINK_STATE_ACTIVE"),
    )
    .await
    .expect("the same GitHub user is linked in another tenant");
    let found = links::find_by_github_user(&tx, &default_tenant(), GitHubUserId(7))
        .await
        .unwrap();
    assert_eq!(found, Some(link("identity-1", 7, "LINK_STATE_ACTIVE")));
    let found = links::find_by_github_user(&tx, &tenant("other"), GitHubUserId(7))
        .await
        .unwrap();
    assert_eq!(found, Some(link("identity-2", 7, "LINK_STATE_ACTIVE")));
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn a_session_is_found_by_the_hash_of_its_token_and_the_token_is_never_stored() {
    let (_db, pool, admin) = setup().await;
    seed_identities(&pool, &["identity-1"]).await;
    let stored = session("session-1", "identity-1", TOKEN, "CLIENT_KIND_CLI");
    let tx = begin(&pool).await;
    sessions::insert(&tx, &stored)
        .await
        .expect("the session is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    let found = sessions::find_by_token_hash(&tx, &TokenHash::of(TOKEN))
        .await
        .unwrap();
    assert_eq!(found, Some(stored));
    let other = sessions::find_by_token_hash(&tx, &TokenHash::of(b"another token"))
        .await
        .unwrap();
    assert_eq!(other, None);
    tx.rollback().await.expect("the transaction rolls back");

    let token_text = std::str::from_utf8(TOKEN).unwrap();
    let rows = admin
        .query(
            "SELECT row_to_json(s)::text, position($1::bytea IN s.token_hash), \
             s.token_hash = sha256($1::bytea) FROM mintswarm.sessions s",
            &[&TOKEN.as_slice()],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let json: String = rows[0].get(0);
    assert!(!json.contains(token_text), "{json}");
    assert_eq!(rows[0].get::<_, i32>(1), 0);
    assert!(
        rows[0].get::<_, bool>(2),
        "token_hash is the token's SHA-256"
    );
}

#[tokio::test]
async fn a_duplicate_session_token_hash_is_a_conflict() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let tx = begin(&pool).await;
    assert_conflict(
        sessions::insert(
            &tx,
            &session("session-2", "identity-1", TOKEN, "CLIENT_KIND_WEB"),
        )
        .await,
        Uniqueness::SessionToken,
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_session_is_touched_and_revoked() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let id = SessionId("session-1".to_owned());
    let tx = begin(&pool).await;
    assert!(sessions::touch(&tx, &id, at(1_800_000_500)).await.unwrap());
    assert!(sessions::revoke(&tx, &id, at(1_800_000_600)).await.unwrap());
    assert!(sessions::revoke(&tx, &id, at(1_800_000_700)).await.unwrap());
    let missing = SessionId("session-2".to_owned());
    assert!(!sessions::touch(&tx, &missing, now()).await.unwrap());
    let found = sessions::find_by_token_hash(&tx, &TokenHash::of(TOKEN))
        .await
        .unwrap()
        .expect("the session is found");
    assert_eq!(found.last_seen, at(1_800_000_500));
    assert_eq!(found.revoked_at, Some(at(1_800_000_600)));
    tx.commit().await.expect("the transaction commits");
}

/// Session `id` of `identity`, token `token`, admitted by `organisation` when one is given.
fn admitted_session(id: &str, identity: &str, token: &[u8], organisation: Option<&str>) -> Session {
    Session {
        github: Some(GitHubSessionFacts {
            user: GitHubUserId(7),
            login: "user7".to_owned(),
            organisation: organisation.map(str::to_owned),
        }),
        ..session(id, identity, token, "CLIENT_KIND_CLI")
    }
}

#[tokio::test]
async fn the_sessions_an_organisation_admitted_are_revoked_together() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1", "identity-2"]).await;
    let earlier = at(1_800_000_100);
    let tx = begin(&pool).await;
    for session in [
        admitted_session("acme", "identity-1", b"token-acme", Some("acme")),
        Session {
            revoked_at: Some(earlier),
            ..admitted_session(
                "acme-revoked",
                "identity-1",
                b"token-acme-revoked",
                Some("acme"),
            )
        },
        admitted_session("globex", "identity-1", b"token-globex", Some("globex")),
        admitted_session("login-list", "identity-1", b"token-login-list", None),
        session(
            "token-provider",
            "identity-1",
            b"token-provider",
            "CLIENT_KIND_CLI",
        ),
        admitted_session("other-identity", "identity-2", b"token-other", Some("acme")),
    ] {
        sessions::insert(&tx, &session)
            .await
            .expect("the session is stored");
    }
    tx.commit().await.expect("the transaction commits");

    let revoked_at = at(1_800_000_200);
    let tx = begin(&pool).await;
    let revoked = sessions::revoke_admitted_by(
        &tx,
        &IdentityId("identity-1".to_owned()),
        "acme",
        revoked_at,
    )
    .await
    .unwrap();
    assert_eq!(revoked, 1);
    let mut found = Vec::new();
    for identity in ["identity-1", "identity-2"] {
        for session in sessions::list_for_identity(&tx, &IdentityId(identity.to_owned()))
            .await
            .unwrap()
        {
            found.push((session.id.0, session.revoked_at));
        }
    }
    found.sort();
    assert_eq!(
        found,
        [
            ("acme".to_owned(), Some(revoked_at)),
            ("acme-revoked".to_owned(), Some(earlier)),
            ("globex".to_owned(), None),
            ("login-list".to_owned(), None),
            ("other-identity".to_owned(), None),
            ("token-provider".to_owned(), None),
        ]
    );
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn an_unknown_enum_name_is_refused_on_write() {
    let (_db, pool, admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    for name in ["NOT_A_NAME", "CLIENT_KIND_UNSPECIFIED"] {
        let tx = begin(&pool).await;
        assert_unknown(
            sessions::insert(&tx, &session("session-2", "identity-1", b"token-2", name)).await,
            "sessions.client_kind",
            name,
        );
        tx.rollback().await.expect("the transaction rolls back");
    }
    for name in ["NOT_A_NAME", "LINK_STATE_UNSPECIFIED"] {
        let tx = begin(&pool).await;
        assert_unknown(
            links::insert(&tx, &default_tenant(), &link("identity-1", 7, name)).await,
            "github_links.state",
            name,
        );
        tx.rollback().await.expect("the transaction rolls back");
    }
    for name in ["NOT_A_NAME", "ACTION_KIND_UNSPECIFIED"] {
        let tx = begin(&pool).await;
        assert_unknown(
            actions::insert(&tx, &action("action-1", "identity-1", "session-1", name)).await,
            "user_actions.action_kind",
            name,
        );
        tx.rollback().await.expect("the transaction rolls back");
    }

    // An update checks the state as well.
    let tx = begin(&pool).await;
    links::insert(
        &tx,
        &default_tenant(),
        &link("identity-1", 7, "LINK_STATE_ACTIVE"),
    )
    .await
    .unwrap();
    assert_unknown(
        links::update(&tx, &link("identity-1", 7, "LINK_STATE_UNSPECIFIED")).await,
        "github_links.state",
        "LINK_STATE_UNSPECIFIED",
    );
    tx.rollback().await.expect("the transaction rolls back");

    assert_eq!(count(&admin, "sessions").await, 1);
    assert_eq!(count(&admin, "github_links").await, 0);
    assert_eq!(count(&admin, "user_actions").await, 0);
}

#[tokio::test]
async fn an_unknown_enum_name_is_refused_on_read() {
    let (_db, pool, admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    admin
        .execute(
            "INSERT INTO mintswarm.sessions (id, token_hash, identity, provider, client_kind, \
             created_at, last_seen, idle_limit_us, absolute_expiry, interactive) \
             VALUES ('session-2', sha256('token-2'::bytea), 'identity-1', 'github', \
             'CLIENT_KIND_PHONE', now(), now(), 1000000, now(), true)",
            &[],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO mintswarm.github_links (identity, tenant, github_user, login, app_id, \
             token_ref, authorised_at, state) \
             VALUES ('identity-1', 'default', 7, 'user7', 42, 'ref', now(), \
             'LINK_STATE_UNSPECIFIED')",
            &[],
        )
        .await
        .unwrap();
    admin
        .execute(
            "INSERT INTO mintswarm.user_actions (id, identity, session, github_user, \
             action_kind, target, requested_at, outcome) \
             VALUES ('action-1', 'identity-1', 'session-1', 7, 'ACTION_KIND_FLY', 'O/R#1', \
             now(), 'started')",
            &[],
        )
        .await
        .unwrap();

    let tx = begin(&pool).await;
    assert_unknown(
        sessions::find_by_token_hash(&tx, &TokenHash::of(b"token-2")).await,
        "sessions.client_kind",
        "CLIENT_KIND_PHONE",
    );
    let identity = IdentityId("identity-1".to_owned());
    assert_unknown(
        links::find(&tx, &identity).await,
        "github_links.state",
        "LINK_STATE_UNSPECIFIED",
    );
    assert_unknown(
        links::find_by_github_user(&tx, &default_tenant(), GitHubUserId(7)).await,
        "github_links.state",
        "LINK_STATE_UNSPECIFIED",
    );
    assert_unknown(
        links::lock(&tx, &identity).await,
        "github_links.state",
        "LINK_STATE_UNSPECIFIED",
    );
    assert_unknown(
        actions::find(&tx, &ActionId("action-1".to_owned())).await,
        "user_actions.action_kind",
        "ACTION_KIND_FLY",
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn every_enum_value_round_trips_through_the_store() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-0", "session-0", TOKEN).await;
    let tx = begin(&pool).await;

    let mut client_kinds = 0;
    for value in (1..).map_while(|n| ClientKind::try_from(n).ok()) {
        let name = value.as_str_name();
        let id = format!("session-{name}");
        let stored = session(&id, "identity-0", name.as_bytes(), name);
        sessions::insert(&tx, &stored).await.unwrap();
        let found = sessions::find_by_token_hash(&tx, &stored.token_hash)
            .await
            .unwrap();
        assert_eq!(found, Some(stored), "{name}");
        client_kinds += 1;
    }
    assert_eq!(client_kinds, 3);

    // Only the active and revoked states are written by insert; the broken state is refused,
    // since only the broken-link transition writes it.
    let mut link_states = 0;
    for (value, github_user) in (1..).map_while(|n| LinkState::try_from(n).ok()).zip(100..) {
        let name = value.as_str_name();
        let id = format!("identity-{name}");
        identities::insert(&tx, &identity(&id)).await.unwrap();
        let stored = link(&id, github_user, name);
        let inserted = links::insert(&tx, &default_tenant(), &stored).await;
        if value == LinkState::RefreshFailed {
            assert_unwritable(inserted, name);
            assert_eq!(links::find(&tx, &stored.identity).await.unwrap(), None);
        } else {
            inserted.unwrap();
            let found = links::find(&tx, &stored.identity).await.unwrap();
            assert_eq!(found, Some(stored), "{name}");
        }
        link_states += 1;
    }
    assert_eq!(link_states, 3);

    let mut action_kinds = 0;
    for value in (1..).map_while(|n| ActionKind::try_from(n).ok()) {
        let name = value.as_str_name();
        let stored = action(&format!("action-{name}"), "identity-0", "session-0", name);
        actions::insert(&tx, &stored).await.unwrap();
        let found = actions::find(&tx, &stored.id).await.unwrap();
        assert_eq!(found, Some(stored), "{name}");
        action_kinds += 1;
    }
    assert_eq!(action_kinds, 23);
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn every_admin_window_opener_round_trips_through_the_store() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-0"]).await;
    let tx = begin(&pool).await;
    for opener in [
        AdminWindowOpener::GithubFreshSignIn,
        AdminWindowOpener::OidcFreshSignIn,
        AdminWindowOpener::HostConfirmation,
    ] {
        let id = format!("session-{opener:?}");
        let mut stored = session(&id, "identity-0", id.as_bytes(), "CLIENT_KIND_WEB");
        stored.admin_window_opener = Some(opener);
        sessions::insert(&tx, &stored).await.unwrap();
        let found = sessions::find(&tx, &stored.id).await.unwrap();
        assert_eq!(found, Some(stored), "{opener:?}");
    }
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn a_link_and_an_action_record_update_and_a_link_deletes() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let tx = begin(&pool).await;
    links::insert(
        &tx,
        &default_tenant(),
        &link("identity-1", 7, "LINK_STATE_ACTIVE"),
    )
    .await
    .unwrap();
    assert_unwritable(
        links::update(&tx, &link("identity-1", 7, "LINK_STATE_REFRESH_FAILED")).await,
        "LINK_STATE_REFRESH_FAILED",
    );
    let mut changed = link("identity-1", 7, "LINK_STATE_REVOKED");
    changed.login = "renamed".to_owned();
    changed.authorised_at = at(1_800_001_000);
    assert!(links::update(&tx, &changed).await.unwrap());
    assert_eq!(
        links::find(&tx, &changed.identity).await.unwrap(),
        Some(changed.clone())
    );
    assert!(links::delete(&tx, &changed.identity).await.unwrap());
    assert!(!links::delete(&tx, &changed.identity).await.unwrap());
    assert!(!links::update(&tx, &changed).await.unwrap());
    assert_eq!(links::find(&tx, &changed.identity).await.unwrap(), None);

    let mut record = action("action-1", "identity-1", "session-1", "ACTION_KIND_COMMENT");
    record.value = Some("bug".to_owned());
    actions::insert(&tx, &record).await.unwrap();
    assert_eq!(
        actions::find(&tx, &record.id).await.unwrap(),
        Some(record.clone()),
        "the project and the value are stored"
    );
    record.outcome = ActionOutcome::Done;
    record.github_object_id = Some("IC_kwDO".to_owned());
    assert!(actions::update(&tx, &record).await.unwrap());
    assert_eq!(
        actions::find(&tx, &record.id).await.unwrap(),
        Some(record.clone())
    );

    // The outcome never writes the echo columns: they are the echo linker's.
    let mut echoed = record.clone();
    echoed.echo_delivery_id = Some("delivery-1".to_owned());
    echoed.echo_object_id = Some("IC_kwDO".to_owned());
    assert!(actions::update(&tx, &echoed).await.unwrap());
    assert_eq!(
        actions::find(&tx, &record.id).await.unwrap(),
        Some(record.clone())
    );
    tx.commit().await.expect("the transaction commits");
}

/// The GitHub user of the echo records.
const ECHO_USER: GitHubUserId = GitHubUserId(7);

/// The echo window the store tests claim with.
const WINDOW: Duration = Duration::from_secs(300);

/// A record of `kind` on `target`, by [`ECHO_USER`], requested at `requested_at`, of project
/// [`PROJECT`], `outcome` with `object` as its object id and `value`.
fn echo_record(
    id: &str,
    kind: &str,
    target: &str,
    requested_at: SystemTime,
    outcome: ActionOutcome,
    object: Option<&str>,
    value: Option<&str>,
) -> ActionRecord {
    ActionRecord {
        target: ActionTarget(target.to_owned()),
        requested_at,
        outcome,
        github_object_id: object.map(str::to_owned),
        value: value.map(str::to_owned),
        ..action(id, "identity-1", "session-1", kind)
    }
}

/// A claim of `delivery` received at `received_at`, of `kinds` on `target` by [`ECHO_USER`] in
/// `project`.
fn claim<'a>(
    project: &'a ProjectId,
    delivery: &'a str,
    kinds: &'a [&'a str],
    target: &'a str,
    received_at: SystemTime,
) -> actions::EchoClaim<'a> {
    actions::EchoClaim {
        project,
        delivery,
        kinds,
        target,
        github_user: &ECHO_USER,
        received_at,
        window: WINDOW,
    }
}

fn echo_project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn id(id: &str) -> Option<ActionId> {
    Some(ActionId(id.to_owned()))
}

#[tokio::test]
async fn a_claim_by_object_takes_its_record_once() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let project = echo_project();
    let kinds = ["ACTION_KIND_COMMENT"];
    let tx = begin(&pool).await;
    let record = echo_record(
        "a-1",
        "ACTION_KIND_COMMENT",
        "O/R#12",
        now(),
        ActionOutcome::Done,
        Some("901"),
        None,
    );
    actions::insert(&tx, &record).await.unwrap();
    // Long after the window: a match by object id has none.
    let late = at(1_800_100_000);
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-1", &kinds, "o/r#12", late),
            "901",
            true,
            None
        )
        .await
        .unwrap(),
        id("a-1")
    );
    let stored = actions::find(&tx, &record.id).await.unwrap().unwrap();
    assert_eq!(stored.echo_delivery_id.as_deref(), Some("d-1"));
    assert_eq!(stored.echo_object_id.as_deref(), Some("901"));
    assert_eq!(
        actions::linked_by(&tx, &project, "d-1").await.unwrap(),
        id("a-1")
    );
    assert_eq!(
        actions::linked_by(&tx, &ProjectId("other".to_owned()), "d-1")
            .await
            .unwrap(),
        None
    );
    // Another delivery claims nothing: the record is claimed.
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-2", &kinds, "O/R#12", late),
            "901",
            true,
            None
        )
        .await
        .unwrap(),
        None
    );
    tx.commit().await.expect("the transaction commits");

    // The same delivery claiming a second record breaks the unique index.
    let tx = begin(&pool).await;
    actions::insert(
        &tx,
        &echo_record(
            "a-2",
            "ACTION_KIND_COMMENT",
            "O/R#12",
            now(),
            ActionOutcome::Done,
            Some("902"),
            None,
        ),
    )
    .await
    .unwrap();
    assert_conflict(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-1", &kinds, "O/R#12", now()),
            "902",
            true,
            None,
        )
        .await,
        Uniqueness::EchoDelivery,
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn the_pending_rule_takes_a_started_record_within_its_guards() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let project = echo_project();
    let comment = ["ACTION_KIND_COMMENT"];
    let review = ["ACTION_KIND_REVIEW"];
    let tx = begin(&pool).await;
    for record in [
        echo_record(
            "c-1",
            "ACTION_KIND_COMMENT",
            "O/R#12",
            now(),
            ActionOutcome::Started,
            None,
            None,
        ),
        echo_record(
            "r-1",
            "ACTION_KIND_REVIEW",
            "O/R#13",
            now(),
            ActionOutcome::Started,
            None,
            Some("ABC123"),
        ),
    ] {
        actions::insert(&tx, &record).await.unwrap();
    }
    let within = at(1_800_000_299);
    // The via guard is the caller's: without it the pending rule does not apply.
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-0", &comment, "O/R#12", within),
            "901",
            false,
            None
        )
        .await
        .unwrap(),
        None
    );
    // Past the window, and before the request, nothing is claimed.
    for received in [at(1_800_000_301), at(1_799_999_999)] {
        assert_eq!(
            actions::claim_by_object(
                &tx,
                &claim(&project, "d-0", &comment, "O/R#12", received),
                "901",
                true,
                None
            )
            .await
            .unwrap(),
            None
        );
    }
    // A review on another commit is not the plane's.
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-0", &review, "O/R#13", within),
            "77",
            true,
            Some("def456")
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-1", &comment, "O/R#12", within),
            "901",
            true,
            None
        )
        .await
        .unwrap(),
        id("c-1")
    );
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-2", &review, "O/R#13", within),
            "77",
            true,
            Some("abc123")
        )
        .await
        .unwrap(),
        id("r-1")
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_claimed_object_takes_no_other_pending_record_and_links_its_copies() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let project = echo_project();
    let kinds = ["ACTION_KIND_COMMENT"];
    let tx = begin(&pool).await;
    for record in [
        echo_record(
            "a",
            "ACTION_KIND_COMMENT",
            "O/R#12",
            now(),
            ActionOutcome::Started,
            None,
            None,
        ),
        echo_record(
            "b",
            "ACTION_KIND_COMMENT",
            "O/R#12",
            at(1_800_000_001),
            ActionOutcome::Started,
            None,
            None,
        ),
    ] {
        actions::insert(&tx, &record).await.unwrap();
    }
    let within = at(1_800_000_010);
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-1", &kinds, "O/R#12", within),
            "901",
            true,
            None
        )
        .await
        .unwrap(),
        id("a")
    );
    // A copy of object 901 under another delivery claims no pending record.
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-2", &kinds, "O/R#12", within),
            "901",
            true,
            None
        )
        .await
        .unwrap(),
        None
    );
    // It links to the record 901 claimed, still started with no object id.
    let a = actions::find(&tx, &ActionId("a".to_owned()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.github_object_id, None);
    assert_eq!(a.outcome, ActionOutcome::Started);
    assert_eq!(
        actions::linked_by_object(
            &tx,
            &claim(&project, "d-2", &kinds, "O/R#12", within),
            "901"
        )
        .await
        .unwrap(),
        id("a")
    );
    // Neither another object's claim, another project's record nor another kind's or item's
    // record is linked.
    let other = ProjectId("other".to_owned());
    assert_eq!(
        actions::linked_by_object(
            &tx,
            &claim(&project, "d-2", &kinds, "O/R#12", within),
            "902"
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        actions::linked_by_object(&tx, &claim(&other, "d-2", &kinds, "O/R#12", within), "901")
            .await
            .unwrap(),
        None
    );
    for (kinds, target) in [
        (&["ACTION_KIND_REVIEW"][..], "O/R#12"),
        (&kinds[..], "O/R#13"),
    ] {
        assert_eq!(
            actions::linked_by_object(&tx, &claim(&project, "d-2", kinds, target, within), "901")
                .await
                .unwrap(),
            None,
            "{kinds:?} on {target}"
        );
    }
    // B's own echo still claims B.
    assert_eq!(
        actions::claim_by_object(
            &tx,
            &claim(&project, "d-3", &kinds, "O/R#12", within),
            "902",
            true,
            None
        )
        .await
        .unwrap(),
        id("b")
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn the_tuple_and_edit_rules_take_the_oldest_unclaimed_record_in_the_window() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let project = echo_project();
    let labels = ["ACTION_KIND_ADD_LABEL", "ACTION_KIND_SET_FIELD"];
    let edits = ["ACTION_KIND_EDIT_COMMENT"];
    let edit_target = "O/R#12/comments/901";
    let tx = begin(&pool).await;
    for record in [
        echo_record(
            "l-1",
            "ACTION_KIND_ADD_LABEL",
            "O/R#12",
            now(),
            ActionOutcome::Done,
            None,
            Some("Bug"),
        ),
        echo_record(
            "l-2",
            "ACTION_KIND_ADD_LABEL",
            "O/R#12",
            at(1_800_000_002),
            ActionOutcome::Started,
            None,
            Some("bug"),
        ),
        echo_record(
            "e-1",
            "ACTION_KIND_EDIT_COMMENT",
            edit_target,
            now(),
            ActionOutcome::Done,
            Some("901"),
            None,
        ),
    ] {
        actions::insert(&tx, &record).await.unwrap();
    }
    let within = at(1_800_000_100);
    // Another value, the window's bounds and another kind take nothing.
    assert_eq!(
        actions::claim_by_tuple(
            &tx,
            &claim(&project, "d-0", &labels, "O/R#12", within),
            "wontfix"
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        actions::claim_by_tuple(
            &tx,
            &claim(&project, "d-0", &labels, "O/R#12", at(1_800_000_303)),
            "bug"
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        actions::claim_by_tuple(
            &tx,
            &claim(
                &project,
                "d-0",
                &["ACTION_KIND_REMOVE_LABEL"],
                "O/R#12",
                within
            ),
            "bug"
        )
        .await
        .unwrap(),
        None
    );
    // The oldest first, the value in another case; then the next, then none.
    for (delivery, expected) in [("d-1", id("l-1")), ("d-2", id("l-2")), ("d-3", None)] {
        assert_eq!(
            actions::claim_by_tuple(
                &tx,
                &claim(&project, delivery, &labels, "o/r#12", within),
                "BUG"
            )
            .await
            .unwrap(),
            expected,
            "{delivery}"
        );
    }
    // The edit rule: within the window, once.
    assert_eq!(
        actions::claim_edit(
            &tx,
            &claim(&project, "d-4", &edits, edit_target, at(1_800_000_301))
        )
        .await
        .unwrap(),
        None
    );
    assert_eq!(
        actions::claim_edit(&tx, &claim(&project, "d-4", &edits, edit_target, within))
            .await
            .unwrap(),
        id("e-1")
    );
    assert_eq!(
        actions::claim_edit(&tx, &claim(&project, "d-5", &edits, edit_target, within))
            .await
            .unwrap(),
        None
    );
    // Neither rule sets the echo's object.
    for record in ["l-1", "e-1"] {
        let stored = actions::find(&tx, &ActionId(record.to_owned()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.echo_object_id, None, "{record}");
    }
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn no_claim_takes_a_refused_failed_foreign_or_projectless_record() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let project = echo_project();
    let labels = ["ACTION_KIND_ADD_LABEL"];
    let comments = ["ACTION_KIND_COMMENT"];
    let tx = begin(&pool).await;
    let mut foreign = echo_record(
        "foreign",
        "ACTION_KIND_ADD_LABEL",
        "O/R#12",
        now(),
        ActionOutcome::Done,
        Some("903"),
        Some("bug"),
    );
    foreign.project = Some(ProjectId("other".to_owned()));
    let mut projectless = echo_record(
        "none",
        "ACTION_KIND_ADD_LABEL",
        "O/R#12",
        now(),
        ActionOutcome::Done,
        Some("903"),
        Some("bug"),
    );
    projectless.project = None;
    for record in [
        echo_record(
            "refused",
            "ACTION_KIND_ADD_LABEL",
            "O/R#12",
            now(),
            ActionOutcome::Refused,
            None,
            Some("bug"),
        ),
        echo_record(
            "failed",
            "ACTION_KIND_ADD_LABEL",
            "O/R#12",
            now(),
            ActionOutcome::Failed,
            None,
            Some("bug"),
        ),
        echo_record(
            "c-refused",
            "ACTION_KIND_COMMENT",
            "O/R#12",
            now(),
            ActionOutcome::Refused,
            Some("901"),
            None,
        ),
        echo_record(
            "c-failed",
            "ACTION_KIND_COMMENT",
            "O/R#12",
            now(),
            ActionOutcome::Failed,
            None,
            None,
        ),
        foreign,
        projectless,
    ] {
        actions::insert(&tx, &record).await.unwrap();
    }
    let within = at(1_800_000_010);
    assert_eq!(
        actions::claim_by_tuple(
            &tx,
            &claim(&project, "d-1", &labels, "O/R#12", within),
            "bug"
        )
        .await
        .unwrap(),
        None
    );
    for (kinds, object) in [(&comments[..], "901"), (&labels[..], "903")] {
        assert_eq!(
            actions::claim_by_object(
                &tx,
                &claim(&project, "d-1", kinds, "O/R#12", within),
                object,
                true,
                None
            )
            .await
            .unwrap(),
            None,
            "{object}"
        );
    }
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn an_app_id_above_the_bigint_range_is_unrepresentable() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1"]).await;
    let mut too_large = link("identity-1", 7, "LINK_STATE_ACTIVE");
    too_large.app_id = u64::MAX;
    let tx = begin(&pool).await;
    assert!(matches!(
        links::insert(&tx, &default_tenant(), &too_large).await,
        Err(AuthStoreError::Unrepresentable { .. })
    ));
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn the_link_lock_waits_at_most_link_lock_wait_and_then_fails_as_a_lock_timeout() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1"]).await;
    let tx = begin(&pool).await;
    links::insert(
        &tx,
        &default_tenant(),
        &link("identity-1", 7, "LINK_STATE_ACTIVE"),
    )
    .await
    .unwrap();
    tx.commit().await.expect("the transaction commits");
    let identity = IdentityId("identity-1".to_owned());

    let holder = begin(&pool).await;
    let held = links::lock(&holder, &identity).await.unwrap();
    assert_eq!(held, Some(link("identity-1", 7, "LINK_STATE_ACTIVE")));

    let waiter = begin(&pool).await;
    let started = Instant::now();
    let waited = links::lock(&waiter, &identity).await;
    let elapsed = started.elapsed();
    assert!(
        matches!(waited, Err(AuthStoreError::LockTimeout)),
        "{waited:?}"
    );
    assert!(
        elapsed >= LINK_LOCK_WAIT - Duration::from_millis(100),
        "{elapsed:?}"
    );
    assert!(
        elapsed <= LINK_LOCK_WAIT + Duration::from_secs(2),
        "{elapsed:?}"
    );
    assert!(elapsed < LOCK_WAIT_DEFAULT, "{elapsed:?}");
    let error = waited.unwrap_err();
    assert!(!error.may_have_committed());
    waiter
        .rollback()
        .await
        .expect("the session survives a lock timeout and rolls back");
    holder.rollback().await.expect("the holder rolls back");
}

#[tokio::test]
async fn consume_takes_a_one_time_record_once_and_then_refuses_it() {
    let (_db, pool, _admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let stored = pre_session(b"pre-session key");
    let code = confirmation(b"123456", "session-1");
    let tx = begin(&pool).await;
    pre_sessions::insert(&tx, &stored).await.unwrap();
    host_confirmations::insert(&tx, &code).await.unwrap();
    tx.commit().await.expect("the transaction commits");

    let used = at(1_800_000_100);
    let tx = begin(&pool).await;
    let taken = pre_sessions::consume(&tx, &stored.cookie_hash, used)
        .await
        .unwrap();
    assert_eq!(
        taken,
        Consumed::Taken(PreSession {
            used_at: Some(used),
            ..stored.clone()
        })
    );
    let taken = host_confirmations::consume(&tx, &code.code_hash, used)
        .await
        .unwrap();
    assert_eq!(
        taken,
        Consumed::Taken(HostConfirmation {
            used_at: Some(used),
            ..code.clone()
        })
    );
    tx.commit().await.expect("the transaction commits");

    let later = at(1_800_000_200);
    let tx = begin(&pool).await;
    assert_eq!(
        pre_sessions::consume(&tx, &stored.cookie_hash, later)
            .await
            .unwrap(),
        Consumed::Refused(OneTimeRefusal::Used)
    );
    assert_eq!(
        host_confirmations::consume(&tx, &code.code_hash, later)
            .await
            .unwrap(),
        Consumed::Refused(OneTimeRefusal::Used)
    );
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn consume_refuses_an_expired_one_time_record() {
    let (_db, pool, admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let stored = pre_session(b"pre-session key");
    let code = confirmation(b"123456", "session-1");
    let tx = begin(&pool).await;
    pre_sessions::insert(&tx, &stored).await.unwrap();
    host_confirmations::insert(&tx, &code).await.unwrap();
    tx.commit().await.expect("the transaction commits");

    let expired = code.expires_at;
    let tx = begin(&pool).await;
    assert_eq!(
        pre_sessions::consume(&tx, &stored.cookie_hash, expired)
            .await
            .unwrap(),
        Consumed::Refused(OneTimeRefusal::Expired)
    );
    assert_eq!(
        host_confirmations::consume(&tx, &code.code_hash, expired)
            .await
            .unwrap(),
        Consumed::Refused(OneTimeRefusal::Expired)
    );
    tx.commit().await.expect("the transaction commits");
    let unused: i64 = admin
        .query_one(
            "SELECT (SELECT count(*) FROM mintswarm.pre_sessions WHERE used_at IS NULL) \
             + (SELECT count(*) FROM mintswarm.host_confirmations WHERE used_at IS NULL)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(unused, 2);
}

#[tokio::test]
async fn consume_of_an_unknown_hash_is_missing() {
    let (_db, pool, _admin) = setup().await;
    let tx = begin(&pool).await;
    let hash = TokenHash::of(b"never stored");
    assert_eq!(
        pre_sessions::consume(&tx, &hash, now()).await.unwrap(),
        Consumed::Missing
    );
    assert_eq!(
        host_confirmations::consume(&tx, &hash, now())
            .await
            .unwrap(),
        Consumed::Missing
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn find_reads_a_host_confirmation_unlocked_and_writes_nothing() {
    let (_db, pool, admin) = setup().await;
    seed_session(&pool, "identity-1", "session-1", TOKEN).await;
    let unused = confirmation(b"unused code", "session-1");
    let used = HostConfirmation {
        used_at: Some(at(1_800_000_100)),
        ..confirmation(b"used code", "session-1")
    };
    let expired = HostConfirmation {
        created_at: at(1_700_000_000),
        expires_at: HostConfirmation::expiry_for(at(1_700_000_000)),
        ..confirmation(b"expired code", "session-1")
    };
    let tx = begin(&pool).await;
    for code in [&unused, &used, &expired] {
        host_confirmations::insert(&tx, code).await.unwrap();
    }
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    for code in [&unused, &used, &expired] {
        assert_eq!(
            host_confirmations::find(&tx, &code.code_hash)
                .await
                .unwrap()
                .as_ref(),
            Some(code)
        );
    }
    assert_eq!(
        host_confirmations::find(&tx, &TokenHash::of(b"never stored"))
            .await
            .unwrap(),
        None
    );
    tx.commit().await.expect("the transaction commits");
    let still_unused: i64 = admin
        .query_one(
            "SELECT count(*) FROM mintswarm.host_confirmations \
             WHERE code_hash = $1::bytea AND used_at IS NULL",
            &[&unused.code_hash.0.as_slice()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(still_unused, 1);
}

#[tokio::test]
async fn a_concurrent_second_consume_does_not_succeed() {
    let (_db, pool, admin) = setup().await;
    let stored = pre_session(b"pre-session key");
    let tx = begin(&pool).await;
    pre_sessions::insert(&tx, &stored).await.unwrap();
    tx.commit().await.expect("the transaction commits");

    let used = at(1_800_000_100);
    let first = begin(&pool).await;
    assert!(matches!(
        pre_sessions::consume(&first, &stored.cookie_hash, used)
            .await
            .unwrap(),
        Consumed::Taken(_)
    ));
    let second = begin(&pool).await;
    let waiting = async {
        let consumed = pre_sessions::consume(&second, &stored.cookie_hash, used)
            .await
            .unwrap();
        second.rollback().await.expect("the transaction rolls back");
        consumed
    };
    let releasing = async {
        // Commit the first use only once the second waits for its row lock.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let waits: i64 = admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waits > 0 {
                break;
            }
            assert!(Instant::now() < deadline, "the second consume never waited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        first.commit().await.expect("the first use commits");
    };
    let (consumed, ()) = tokio::join!(waiting, releasing);
    assert_eq!(consumed, Consumed::Refused(OneTimeRefusal::Used));
}

#[tokio::test]
async fn an_accepted_state_upserts_and_round_trips_for_both_origins() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1"]).await;
    let onboarding = AcceptedState {
        project: ProjectId(PROJECT.to_owned()),
        branch: AcceptedBranch::Default,
        commit: RevId("a".repeat(40)),
        origin: AcceptanceOrigin::Onboarding {
            operator: "root".to_owned(),
        },
        policy: AcceptancePolicy {
            changes: mintswarm_domain::auth::OwnershipChanges::Github,
            bypass_by_owner: false,
        },
        drift: None,
    };
    let accepted_owners = AcceptedState {
        branch: AcceptedBranch::Settings,
        origin: AcceptanceOrigin::AcceptOwners {
            by: IdentityId("identity-1".to_owned()),
        },
        policy: AcceptancePolicy {
            changes: mintswarm_domain::auth::OwnershipChanges::Reviewed,
            bypass_by_owner: true,
        },
        drift: Some(RevId("b".repeat(40))),
        ..onboarding.clone()
    };
    let project = ProjectId(PROJECT.to_owned());
    let tx = begin(&pool).await;
    for state in [&onboarding, &accepted_owners] {
        accepted::upsert(&tx, state).await.unwrap();
        assert_eq!(
            accepted::find(&tx, &project, state.branch).await.unwrap(),
            Some(state.clone())
        );
    }
    let replaced = AcceptedState {
        commit: RevId("c".repeat(40)),
        origin: AcceptanceOrigin::AcceptOwners {
            by: IdentityId("identity-1".to_owned()),
        },
        drift: Some(RevId("d".repeat(40))),
        ..onboarding.clone()
    };
    accepted::upsert(&tx, &replaced).await.unwrap();
    assert_eq!(
        accepted::find(&tx, &project, AcceptedBranch::Default)
            .await
            .unwrap(),
        Some(replaced)
    );
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn a_removed_accepted_state_is_found_no_more() {
    let (_db, pool, _admin) = setup().await;
    let project = ProjectId(PROJECT.to_owned());
    let state = AcceptedState {
        project: project.clone(),
        branch: AcceptedBranch::Settings,
        commit: RevId("a".repeat(40)),
        origin: AcceptanceOrigin::Onboarding {
            operator: "root".to_owned(),
        },
        policy: AcceptancePolicy {
            changes: mintswarm_domain::auth::OwnershipChanges::Github,
            bypass_by_owner: false,
        },
        drift: None,
    };
    let tx = begin(&pool).await;
    accepted::upsert(&tx, &state).await.unwrap();
    accepted::upsert(
        &tx,
        &AcceptedState {
            branch: AcceptedBranch::Default,
            ..state.clone()
        },
    )
    .await
    .unwrap();
    assert!(
        accepted::remove(&tx, &project, AcceptedBranch::Settings)
            .await
            .unwrap()
    );
    assert_eq!(
        accepted::find(&tx, &project, AcceptedBranch::Settings)
            .await
            .unwrap(),
        None
    );
    assert!(
        !accepted::remove(&tx, &project, AcceptedBranch::Settings)
            .await
            .unwrap(),
        "a second remove finds nothing"
    );
    assert!(
        accepted::find(&tx, &project, AcceptedBranch::Default)
            .await
            .unwrap()
            .is_some(),
        "the other branch's state stays"
    );
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn a_second_transaction_waits_for_the_projects_accepted_lock_until_the_first_ends() {
    let (_db, pool, _admin) = setup().await;
    let project = ProjectId(PROJECT.to_owned());
    let first = begin(&pool).await;
    accepted::lock(&first, &project).await.unwrap();
    // Another project's lock is not held.
    let other = begin(&pool).await;
    accepted::lock(&other, &ProjectId("another-project".to_owned()))
        .await
        .unwrap();
    other.commit().await.expect("the transaction commits");

    let second = begin(&pool).await;
    let waiting = tokio::spawn({
        let project = project.clone();
        async move {
            accepted::lock(&second, &project).await.unwrap();
            second.commit().await.expect("the transaction commits");
            Instant::now()
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished(), "the second lock waits");
    let released = Instant::now();
    first.commit().await.expect("the transaction commits");
    let granted = waiting.await.expect("the waiting task ends");
    assert!(granted >= released, "granted only once the first ended");
}

#[tokio::test]
async fn no_error_or_debug_output_of_the_pre_session_functions_shows_its_flow_values() {
    let (_db, pool, _admin) = setup().await;
    let stored = pre_session(b"pre-session key");
    let tx = begin(&pool).await;
    pre_sessions::insert(&tx, &stored).await.unwrap();
    tx.commit().await.expect("the transaction commits");

    let mut outputs = vec![format!("{stored:?}")];
    let mut errors = Vec::new();
    // A second pre-session of the same key.
    let tx = begin(&pool).await;
    errors.push(pre_sessions::insert(&tx, &stored).await.unwrap_err());
    // A statement of an aborted transaction.
    errors.push(
        pre_sessions::consume(&tx, &stored.cookie_hash, now())
            .await
            .unwrap_err(),
    );
    tx.rollback().await.expect("the transaction rolls back");
    // A pre-session of a session that does not exist.
    let tx = begin(&pool).await;
    let orphan = PreSession {
        cookie_hash: TokenHash::of(b"another key"),
        session: Some(SessionId("no-such-session".to_owned())),
        ..stored.clone()
    };
    errors.push(pre_sessions::insert(&tx, &orphan).await.unwrap_err());
    tx.rollback().await.expect("the transaction rolls back");

    let tx = begin(&pool).await;
    let taken = pre_sessions::consume(&tx, &stored.cookie_hash, now())
        .await
        .unwrap();
    assert!(matches!(taken, Consumed::Taken(_)));
    outputs.push(format!("{taken:?}"));
    tx.rollback().await.expect("the transaction rolls back");

    for error in &errors {
        outputs.push(format!("{error:?}"));
        let mut source: Option<&dyn std::error::Error> = Some(error);
        while let Some(current) = source {
            outputs.push(current.to_string());
            source = current.source();
        }
    }
    for output in &outputs {
        for secret in [STATE, VERIFIER, NONCE] {
            assert!(!output.contains(secret), "{output}");
        }
    }
}

/// A 43-character static login token that no column may hold.
const LOGIN_TOKEN: &str = "login-token-marker-0123456789-abcdefghijklm";

fn login_token(name: &str, value: &str) -> LoginToken {
    LoginToken {
        name: name.to_owned(),
        provider: ProviderId("token".to_owned()),
        token_hash: TokenHash::of(value.as_bytes()),
        created_at: now(),
        expires_at: at(1_807_776_000),
        revoked_at: None,
    }
}

#[tokio::test]
async fn a_login_token_round_trips_and_its_value_is_never_stored() {
    let (_db, pool, admin) = setup().await;
    let stored = LoginToken {
        revoked_at: Some(at(1_800_000_100)),
        ..login_token("ci", LOGIN_TOKEN)
    };
    let tx = begin(&pool).await;
    login_tokens::insert(&tx, &stored)
        .await
        .expect("the token is stored");
    login_tokens::insert(&tx, &login_token("bot", "another login token"))
        .await
        .expect("the token is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    let provider = ProviderId("token".to_owned());
    let found =
        login_tokens::find_by_token_hash(&tx, &provider, &TokenHash::of(LOGIN_TOKEN.as_bytes()))
            .await
            .unwrap();
    assert_eq!(found, Some(stored.clone()));
    let elsewhere = login_tokens::find_by_token_hash(
        &tx,
        &ProviderId("other".to_owned()),
        &TokenHash::of(LOGIN_TOKEN.as_bytes()),
    )
    .await
    .unwrap();
    assert_eq!(elsewhere, None);
    let names: Vec<String> = login_tokens::list(&tx)
        .await
        .unwrap()
        .into_iter()
        .map(|token| token.name)
        .collect();
    assert_eq!(names, ["bot", "ci"]);
    tx.rollback().await.expect("the transaction rolls back");

    let rows = admin
        .query(
            "SELECT row_to_json(t)::text, t.token_hash = sha256($1::bytea) \
             FROM mintswarm.login_tokens t WHERE t.name = 'ci'",
            &[&LOGIN_TOKEN.as_bytes()],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let json: String = rows[0].get(0);
    assert!(!json.contains(LOGIN_TOKEN), "{json}");
    assert!(
        rows[0].get::<_, bool>(1),
        "token_hash is the token's SHA-256"
    );
}

#[tokio::test]
async fn a_login_token_name_or_hash_taken_is_a_conflict() {
    let (_db, pool, _admin) = setup().await;
    let tx = begin(&pool).await;
    login_tokens::insert(&tx, &login_token("ci", LOGIN_TOKEN))
        .await
        .expect("the token is stored");
    tx.commit().await.expect("the transaction commits");
    let tx = begin(&pool).await;
    assert_conflict(
        login_tokens::insert(&tx, &login_token("ci", "a different token")).await,
        Uniqueness::LoginTokenName,
    );
    tx.rollback().await.expect("the transaction rolls back");
    let tx = begin(&pool).await;
    assert_conflict(
        login_tokens::insert(&tx, &login_token("bot", LOGIN_TOKEN)).await,
        Uniqueness::LoginTokenHash,
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_login_token_is_revoked_and_removed_and_found_through_its_binding() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1", "identity-2"]).await;
    let provider = ProviderId("token".to_owned());
    let tx = begin(&pool).await;
    login_tokens::insert(&tx, &login_token("ci", LOGIN_TOKEN))
        .await
        .expect("the token is stored");
    bindings::insert(
        &tx,
        &LoginBinding {
            provider: provider.clone(),
            subject: "ci".to_owned(),
            identity: IdentityId("identity-1".to_owned()),
        },
    )
    .await
    .expect("the binding is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    let identity = IdentityId("identity-1".to_owned());
    assert_eq!(
        login_tokens::for_identity(&tx, &provider, &identity)
            .await
            .unwrap(),
        Some(login_token("ci", LOGIN_TOKEN))
    );
    assert_eq!(
        login_tokens::for_identity(&tx, &provider, &IdentityId("identity-2".to_owned()))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        login_tokens::for_identity(&tx, &ProviderId("other".to_owned()), &identity)
            .await
            .unwrap(),
        None
    );
    assert!(
        login_tokens::revoke(&tx, "ci", at(1_800_000_600))
            .await
            .unwrap()
    );
    assert!(
        login_tokens::revoke(&tx, "ci", at(1_800_000_700))
            .await
            .unwrap()
    );
    assert!(!login_tokens::revoke(&tx, "missing", now()).await.unwrap());
    let revoked = login_tokens::for_identity(&tx, &provider, &identity)
        .await
        .unwrap()
        .expect("the token is found");
    assert_eq!(revoked.revoked_at, Some(at(1_800_000_600)));
    assert!(login_tokens::remove(&tx, "ci").await.unwrap());
    assert!(!login_tokens::remove(&tx, "ci").await.unwrap());
    assert_eq!(
        login_tokens::for_identity(&tx, &provider, &identity)
            .await
            .unwrap(),
        None
    );
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn a_session_is_found_by_id_and_listed_for_its_identity_newest_first() {
    let (_db, pool, _admin) = setup().await;
    seed_identities(&pool, &["identity-1", "identity-2"]).await;
    let older = session("session-1", "identity-1", b"token one", "CLIENT_KIND_CLI");
    let newer = Session {
        created_at: at(1_800_000_010),
        ..session(
            "session-2",
            "identity-1",
            b"token two",
            "CLIENT_KIND_CONSOLE_MCP",
        )
    };
    let other = session("session-3", "identity-2", b"token three", "CLIENT_KIND_CLI");
    let tx = begin(&pool).await;
    for stored in [&older, &newer, &other] {
        sessions::insert(&tx, stored)
            .await
            .expect("the session is stored");
    }
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_eq!(
        sessions::find(&tx, &SessionId("session-2".to_owned()))
            .await
            .unwrap(),
        Some(newer.clone())
    );
    assert_eq!(
        sessions::find(&tx, &SessionId("missing".to_owned()))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        sessions::list_for_identity(&tx, &IdentityId("identity-1".to_owned()))
            .await
            .unwrap(),
        vec![newer, older]
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_github_sessions_admission_facts_round_trip() {
    let (_db, pool, admin) = setup().await;
    seed_identities(&pool, &["identity-1"]).await;
    let by_organisation = Session {
        github: Some(GitHubSessionFacts {
            user: GitHubUserId(583_231),
            login: "octocat".to_owned(),
            organisation: Some("acme".to_owned()),
        }),
        ..session("session-1", "identity-1", b"token one", "CLIENT_KIND_CLI")
    };
    let by_login = Session {
        github: Some(GitHubSessionFacts {
            user: GitHubUserId(583_232),
            login: "hubot".to_owned(),
            organisation: None,
        }),
        ..session("session-2", "identity-1", b"token two", "CLIENT_KIND_CLI")
    };
    let tx = begin(&pool).await;
    for stored in [&by_organisation, &by_login] {
        sessions::insert(&tx, stored)
            .await
            .expect("the session is stored");
    }
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    for stored in [&by_organisation, &by_login] {
        assert_eq!(
            sessions::find(&tx, &stored.id).await.unwrap().as_ref(),
            Some(stored)
        );
    }
    tx.rollback().await.expect("the transaction rolls back");

    let refused = admin
        .execute(
            "UPDATE mintswarm.sessions SET github_login = NULL WHERE id = 'session-1'",
            &[],
        )
        .await;
    assert!(refused.is_err(), "a user without a login is refused");
}

/// A device login of handle `handle`, polled next at `next_poll_at`.
fn device_login(handle: &[u8], next_poll_at: SystemTime) -> device_logins::DeviceLogin {
    device_logins::DeviceLogin {
        handle_hash: TokenHash::of(handle),
        provider: ProviderId("github".to_owned()),
        client_kind: ClientKindName("CLIENT_KIND_CLI".to_owned()),
        host: Some("laptop".to_owned()),
        sealed_code: b"sealed-device-code-marker".to_vec(),
        nonce: [7; device_logins::NONCE_LEN],
        interval: Duration::from_secs(5),
        next_poll_at,
        expires_at: at(1_800_000_900),
        created_at: now(),
        shown: None,
    }
}

#[tokio::test]
async fn a_device_login_round_trips_is_polled_and_consumed_once() {
    let (_db, pool, admin) = setup().await;
    let stored = device_login(b"handle one", at(1_800_000_005));
    let tx = begin(&pool).await;
    device_logins::insert(&tx, &stored)
        .await
        .expect("the device login is stored");
    tx.commit().await.expect("the transaction commits");

    let debug = format!("{stored:?}");
    assert!(!debug.contains("sealed-device-code-marker"), "{debug}");
    assert!(!debug.contains("115, 101, 97, 108"), "{debug}");

    let tx = begin(&pool).await;
    assert_eq!(
        device_logins::find(&tx, &stored.handle_hash).await.unwrap(),
        Some(stored.clone())
    );
    assert_eq!(
        device_logins::find(&tx, &TokenHash::of(b"another handle"))
            .await
            .unwrap(),
        None
    );
    assert!(
        device_logins::set_poll(
            &tx,
            &stored.handle_hash,
            at(1_800_000_020),
            Duration::from_secs(10)
        )
        .await
        .unwrap()
    );
    tx.commit().await.expect("the transaction commits");

    let polled = device_logins::DeviceLogin {
        next_poll_at: at(1_800_000_020),
        interval: Duration::from_secs(10),
        ..stored.clone()
    };
    let first = begin(&pool).await;
    let second = begin(&pool).await;
    assert_eq!(
        device_logins::consume(&first, &stored.handle_hash)
            .await
            .unwrap(),
        Some(polled)
    );
    first.commit().await.expect("the transaction commits");
    assert_eq!(
        device_logins::consume(&second, &stored.handle_hash)
            .await
            .unwrap(),
        None,
        "a second consume finds nothing"
    );
    second.commit().await.expect("the transaction commits");
    assert_eq!(count(&admin, "device_logins").await, 0);
}

#[tokio::test]
async fn device_logins_are_deleted_one_by_one_and_once_expired() {
    let (_db, pool, admin) = setup().await;
    let tx = begin(&pool).await;
    let one = device_login(b"handle one", now());
    let two = device_logins::DeviceLogin {
        expires_at: at(1_800_002_000),
        ..device_login(b"handle two", now())
    };
    let three = device_login(b"handle three", now());
    for stored in [&one, &two, &three] {
        device_logins::insert(&tx, stored)
            .await
            .expect("the device login is stored");
    }
    assert!(
        device_logins::delete(&tx, &three.handle_hash)
            .await
            .unwrap()
    );
    assert!(
        !device_logins::delete(&tx, &three.handle_hash)
            .await
            .unwrap()
    );
    assert_eq!(
        device_logins::delete_expired(&tx, at(1_800_000_900))
            .await
            .unwrap(),
        1
    );
    tx.commit().await.expect("the transaction commits");
    assert_eq!(count(&admin, "device_logins").await, 1);
    let tx = begin(&pool).await;
    assert!(
        device_logins::find(&tx, &two.handle_hash)
            .await
            .unwrap()
            .is_some()
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn repo_roles_are_fresh_by_their_read_time_and_invalidated_one_by_one() {
    let (_db, pool, admin) = setup().await;
    let octocat = GitHubUserId(583_231);
    let hubot = GitHubUserId(583_232);
    let tx = begin(&pool).await;
    repo_roles::upsert(
        &tx,
        "Acme/Widgets",
        &octocat,
        RepoRole::Write,
        at(1_800_000_000),
    )
    .await
    .unwrap();
    repo_roles::upsert(
        &tx,
        "acme/gadgets",
        &octocat,
        RepoRole::Triage,
        at(1_800_000_000),
    )
    .await
    .unwrap();
    repo_roles::upsert(
        &tx,
        "acme/widgets",
        &hubot,
        RepoRole::Admin,
        at(1_800_000_000),
    )
    .await
    .unwrap();
    // An upsert replaces the role and its read time.
    repo_roles::upsert(
        &tx,
        "acme/gadgets",
        &octocat,
        RepoRole::NoAccess,
        at(1_800_000_030),
    )
    .await
    .unwrap();
    tx.commit().await.expect("the transaction commits");

    let served = vec!["ACME/widgets".to_owned(), "acme/gadgets".to_owned()];
    let tx = begin(&pool).await;
    assert_eq!(
        repo_roles::fresh_for_user(&tx, &octocat, &served, at(1_799_999_999))
            .await
            .unwrap(),
        vec![
            ("acme/gadgets".to_owned(), RepoRole::NoAccess),
            ("acme/widgets".to_owned(), RepoRole::Write),
        ]
    );
    assert_eq!(
        repo_roles::fresh_for_user(&tx, &octocat, &served, at(1_800_000_000))
            .await
            .unwrap(),
        vec![("acme/gadgets".to_owned(), RepoRole::NoAccess)],
        "an entry read at the bound is not fresh"
    );
    assert!(
        repo_roles::invalidate(&tx, "Acme/Widgets", &octocat)
            .await
            .unwrap()
    );
    assert!(
        !repo_roles::invalidate(&tx, "acme/widgets", &octocat)
            .await
            .unwrap()
    );
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_eq!(
        repo_roles::fresh_for_user(&tx, &octocat, &served, at(1_799_999_999))
            .await
            .unwrap(),
        vec![("acme/gadgets".to_owned(), RepoRole::NoAccess)]
    );
    assert_eq!(
        repo_roles::fresh_for_user(&tx, &hubot, &served, at(1_799_999_999))
            .await
            .unwrap(),
        vec![("acme/widgets".to_owned(), RepoRole::Admin)],
        "another user's entry stays"
    );
    tx.rollback().await.expect("the transaction rolls back");

    admin
        .execute(
            "UPDATE mintswarm.repo_roles SET role = 'owner' WHERE github_user = 583232",
            &[],
        )
        .await
        .unwrap();
    let tx = begin(&pool).await;
    assert!(matches!(
        repo_roles::fresh_for_user(&tx, &hubot, &served, at(1_799_999_999)).await,
        Err(AuthStoreError::Corrupt {
            column: "repo_roles.role"
        })
    ));
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_due_poll_is_claimed_once() {
    let (_db, pool, _admin) = setup().await;
    let stored = device_login(b"handle one", at(1_800_000_005));
    let tx = begin(&pool).await;
    device_logins::insert(&tx, &stored)
        .await
        .expect("the device login is stored");
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_eq!(
        device_logins::claim_poll(&tx, &stored.handle_hash, at(1_800_000_004))
            .await
            .unwrap(),
        None,
        "a poll before it is due is not claimed"
    );
    tx.rollback().await.expect("the transaction rolls back");

    let first = begin(&pool).await;
    let second = begin(&pool).await;
    let claimed = device_logins::claim_poll(&first, &stored.handle_hash, at(1_800_000_005))
        .await
        .unwrap();
    assert_eq!(
        claimed,
        Some(device_logins::DeviceLogin {
            next_poll_at: at(1_800_000_010),
            ..stored.clone()
        })
    );
    let racing = tokio::spawn(async move {
        let claimed =
            device_logins::claim_poll(&second, &TokenHash::of(b"handle one"), at(1_800_000_005))
                .await
                .unwrap();
        second.commit().await.expect("the transaction commits");
        claimed
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    first.commit().await.expect("the transaction commits");
    assert_eq!(
        racing.await.unwrap(),
        None,
        "the second claim waits for the first and then finds the poll not due"
    );
}

#[tokio::test]
async fn a_pre_session_keeps_its_provider_and_is_found_unlocked() {
    let (_db, pool, _admin) = setup().await;
    let stored = pre_session(b"provider key");
    let tx = begin(&pool).await;
    pre_sessions::insert(&tx, &stored).await.unwrap();
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    let found = pre_sessions::find(&tx, &stored.cookie_hash)
        .await
        .unwrap()
        .expect("the pre-session is found");
    assert_eq!(found, stored);
    assert_eq!(found.provider, ProviderId("github-enterprise".to_owned()));
    assert_eq!(
        pre_sessions::find(&tx, &TokenHash::of(b"another key"))
            .await
            .unwrap(),
        None
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_loopback_pre_session_keeps_its_redirect_uri() {
    let (_db, pool, _admin) = setup().await;
    let loopback = PreSession {
        return_to: None,
        redirect_uri: Some("http://127.0.0.1:49152/callback".to_owned()),
        ..pre_session(b"loopback state")
    };
    let browser = pre_session(b"browser key");
    let tx = begin(&pool).await;
    for record in [&loopback, &browser] {
        pre_sessions::insert(&tx, record).await.unwrap();
    }
    tx.commit().await.expect("the transaction commits");
    let tx = begin(&pool).await;
    for record in [&loopback, &browser] {
        assert_eq!(
            pre_sessions::find(&tx, &record.cookie_hash).await.unwrap(),
            Some(record.clone())
        );
    }
    let used = at(1_800_000_100);
    assert_eq!(
        pre_sessions::consume(&tx, &loopback.cookie_hash, used)
            .await
            .unwrap(),
        Consumed::Taken(PreSession {
            used_at: Some(used),
            ..loopback.clone()
        })
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn the_sweep_deletes_used_and_expired_pre_sessions_and_keeps_live_ones() {
    let (_db, pool, admin) = setup().await;
    let live = pre_session(b"live key");
    let used = PreSession {
        cookie_hash: TokenHash::of(b"used key"),
        used_at: Some(at(1_800_000_010)),
        ..pre_session(b"used key")
    };
    // Created exactly one lifetime before the sweep: as old as a pre-session may get.
    let expired = PreSession {
        created_at: at(1_800_000_000 - 600 + 60),
        ..pre_session(b"expired key")
    };
    let young = PreSession {
        created_at: at(1_800_000_000 - 600 + 61),
        ..pre_session(b"young key")
    };
    let tx = begin(&pool).await;
    for record in [&live, &used, &expired, &young] {
        pre_sessions::insert(&tx, record).await.unwrap();
    }
    tx.commit().await.expect("the transaction commits");

    let sweep_at = at(1_800_000_060);
    let tx = begin(&pool).await;
    assert_eq!(
        pre_sessions::delete_expired(&tx, sweep_at).await.unwrap(),
        2
    );
    tx.commit().await.expect("the transaction commits");
    let tx = begin(&pool).await;
    for (record, kept) in [
        (&live, true),
        (&used, false),
        (&expired, false),
        (&young, true),
    ] {
        let found = pre_sessions::find(&tx, &record.cookie_hash).await.unwrap();
        assert_eq!(found.is_some(), kept, "{record:?}");
    }
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(count(&admin, "pre_sessions").await, 2);
}

#[tokio::test]
async fn a_web_device_login_keeps_what_it_shows() {
    let (_db, pool, _admin) = setup().await;
    let stored = device_logins::DeviceLogin {
        client_kind: ClientKindName("CLIENT_KIND_WEB".to_owned()),
        host: None,
        shown: Some(device_logins::DeviceShown {
            user_code: "WDJB-MJHT".to_owned(),
            verification_uri: "https://github.com/login/device".to_owned(),
        }),
        ..device_login(b"web handle", at(1_800_000_005))
    };
    let tx = begin(&pool).await;
    device_logins::insert(&tx, &stored).await.unwrap();
    tx.commit().await.expect("the transaction commits");
    let tx = begin(&pool).await;
    assert_eq!(
        device_logins::find(&tx, &stored.handle_hash).await.unwrap(),
        Some(stored.clone())
    );
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn the_sweep_deletes_the_device_login_paired_with_a_swept_pre_session() {
    let (_db, pool, admin) = setup().await;
    // Ten minutes old at the sweep: one lifetime, so it goes.
    let old = PreSession {
        created_at: at(1_800_000_000),
        purpose: PreSessionPurpose::Link,
        ..pre_session(b"old key")
    };
    let live = PreSession {
        created_at: at(1_800_000_590),
        purpose: PreSessionPurpose::Link,
        ..pre_session(b"live key")
    };
    let tx = begin(&pool).await;
    for record in [&old, &live] {
        pre_sessions::insert(&tx, record).await.unwrap();
    }
    for handle in [&b"old key"[..], b"live key", b"lone handle"] {
        device_logins::insert(&tx, &device_login(handle, at(1_800_000_005)))
            .await
            .unwrap();
    }
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    assert_eq!(
        pre_sessions::delete_expired(&tx, at(1_800_000_600))
            .await
            .unwrap(),
        1,
        "the count is of pre-sessions only"
    );
    tx.commit().await.expect("the transaction commits");

    let tx = begin(&pool).await;
    for (handle, kept) in [
        (&b"old key"[..], false),
        (b"live key", true),
        (b"lone handle", true),
    ] {
        let found = device_logins::find(&tx, &TokenHash::of(handle))
            .await
            .unwrap();
        assert_eq!(
            found.is_some(),
            kept,
            "{:?}",
            String::from_utf8_lossy(handle)
        );
    }
    assert!(
        pre_sessions::find(&tx, &old.cookie_hash)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        pre_sessions::find(&tx, &live.cookie_hash)
            .await
            .unwrap()
            .is_some()
    );
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(count(&admin, "device_logins").await, 2);
}

/// An envoy installation `installation` granted issues `write`, covering `repositories`.
fn filled(installation: u64, repositories: &[&str]) -> app_grants::Filled {
    app_grants::Filled {
        grant: app_grants::Grant {
            installation,
            app_id: 3003,
            suspended: false,
            permissions: [("issues".to_owned(), "write".to_owned())].into(),
        },
        repositories: repositories.iter().map(|name| (*name).to_owned()).collect(),
    }
}

/// The epoch, read in a transaction of its own.
async fn grant_epoch(pool: &Pool) -> i64 {
    let tx = begin(pool).await;
    let epoch = app_grants::epoch(&tx).await.expect("the epoch reads");
    tx.rollback().await.expect("the transaction rolls back");
    epoch
}

/// The installations covering `repository` read after `since`.
async fn grants_of(pool: &Pool, repository: &str, since: SystemTime) -> Vec<u64> {
    let tx = begin(pool).await;
    let grants = app_grants::for_repository(&tx, repository, since)
        .await
        .expect("the grants read");
    tx.rollback().await.expect("the transaction rolls back");
    grants.iter().map(|grant| grant.installation).collect()
}

/// Stores `installations` and `refused` under `read_epoch` at `at`, committed.
async fn store_grants(
    pool: &Pool,
    installations: &[app_grants::Filled],
    refused: &[u64],
    read_epoch: i64,
    at: SystemTime,
) -> bool {
    let tx = begin(pool).await;
    let wrote = app_grants::store(&tx, installations, refused, read_epoch, at)
        .await
        .expect("the store runs");
    tx.commit().await.expect("the transaction commits");
    wrote
}

#[tokio::test]
async fn a_grants_store_with_an_unchanged_epoch_writes_and_reads_back() {
    let (_db, pool, _admin) = setup().await;
    let epoch = grant_epoch(&pool).await;
    assert_eq!(epoch, 0, "the migration seeds the epoch at 0");
    assert!(store_grants(&pool, &[filled(9001, &["Acme/Widgets"])], &[], epoch, now()).await);
    let tx = begin(&pool).await;
    let grants = app_grants::for_repository(&tx, "acme/WIDGETS", at(1_799_999_999))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(grants, vec![filled(9001, &[]).grant]);
    assert_eq!(grant_epoch(&pool).await, 0, "a store raises nothing");
}

#[tokio::test]
async fn a_grants_store_after_a_raised_epoch_writes_nothing() {
    let (_db, pool, admin) = setup().await;
    let noted = grant_epoch(&pool).await;
    let tx = begin(&pool).await;
    assert!(!app_grants::drop_installation(&tx, 9001).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(grant_epoch(&pool).await, noted + 1);
    assert!(!store_grants(&pool, &[filled(9001, &["acme/widgets"])], &[], noted, now()).await);
    assert_eq!(count(&admin, "app_grants").await, 0);
    assert_eq!(count(&admin, "app_grant_repositories").await, 0);
}

#[tokio::test]
async fn refused_installations_are_removed_and_the_epoch_stays() {
    let (_db, pool, admin) = setup().await;
    let epoch = grant_epoch(&pool).await;
    assert!(
        store_grants(
            &pool,
            &[
                filled(9001, &["acme/widgets"]),
                filled(9002, &["acme/gadgets"])
            ],
            &[],
            epoch,
            now(),
        )
        .await
    );
    assert!(
        store_grants(
            &pool,
            &[filled(9001, &["acme/widgets"])],
            &[9002],
            epoch,
            now()
        )
        .await
    );
    assert_eq!(grant_epoch(&pool).await, epoch);
    assert_eq!(count(&admin, "app_grants").await, 1);
    assert!(grants_of(&pool, "acme/gadgets", at(1)).await.is_empty());
    assert_eq!(grants_of(&pool, "acme/widgets", at(1)).await, vec![9001]);
}

#[tokio::test]
async fn a_drop_waits_for_a_store_holding_the_epoch_lock_and_removes_what_it_wrote() {
    let (_db, pool, admin) = setup().await;
    let epoch = grant_epoch(&pool).await;
    let storing = begin(&pool).await;
    assert!(
        app_grants::store(
            &storing,
            &[filled(9001, &["acme/widgets"])],
            &[],
            epoch,
            now()
        )
        .await
        .unwrap()
    );
    let dropping = {
        let pool = pool.clone();
        tokio::spawn(async move {
            let tx = PgTx::begin(&pool).await.expect("a transaction begins");
            let dropped = app_grants::drop_installation(&tx, 9001)
                .await
                .expect("the drop runs");
            tx.commit().await.expect("the drop commits");
            dropped
        })
    };
    // The drop waits on the epoch's row lock while the store holds it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!dropping.is_finished(), "the drop waits for the store");
    storing.commit().await.expect("the store commits");
    assert!(dropping.await.expect("the drop task ends"));
    assert_eq!(count(&admin, "app_grants").await, 0);
    assert_eq!(count(&admin, "app_grant_repositories").await, 0);
    assert_eq!(grant_epoch(&pool).await, epoch + 1);
}

#[tokio::test]
async fn a_dropped_repository_takes_its_installations_and_raises_the_epoch() {
    let (_db, pool, admin) = setup().await;
    let epoch = grant_epoch(&pool).await;
    assert!(
        store_grants(
            &pool,
            &[
                filled(9001, &["acme/widgets", "acme/gadgets"]),
                filled(9002, &["acme/tools"])
            ],
            &[],
            epoch,
            now(),
        )
        .await
    );
    let tx = begin(&pool).await;
    assert!(
        app_grants::drop_repository(&tx, "ACME/gadgets")
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(grant_epoch(&pool).await, epoch + 1);
    assert_eq!(count(&admin, "app_grants").await, 1);
    assert!(grants_of(&pool, "acme/widgets", at(1)).await.is_empty());
    assert_eq!(grants_of(&pool, "acme/tools", at(1)).await, vec![9002]);
}

#[tokio::test]
async fn a_grant_answers_only_with_a_fresh_repository_row_and_a_fresh_installation_row() {
    let (_db, pool, _admin) = setup().await;
    let epoch = grant_epoch(&pool).await;
    let old = at(1_800_000_000);
    let new = at(1_800_000_600);
    let since = at(1_800_000_300);
    // The installation is refilled, but no longer lists gadgets: its row stays old.
    assert!(
        store_grants(
            &pool,
            &[filled(9001, &["acme/widgets", "acme/gadgets"])],
            &[],
            epoch,
            old,
        )
        .await
    );
    assert!(store_grants(&pool, &[filled(9001, &["acme/widgets"])], &[], epoch, new).await);
    assert!(grants_of(&pool, "acme/gadgets", since).await.is_empty());
    assert_eq!(grants_of(&pool, "acme/widgets", since).await, vec![9001]);

    // The other way round: a fresh repository row of an installation read long ago.
    let (_db, pool, admin) = setup().await;
    assert!(store_grants(&pool, &[filled(9002, &["acme/tools"])], &[], epoch, old).await);
    admin
        .execute(
            "UPDATE mintswarm.app_grant_repositories SET read_at = $1",
            &[&new],
        )
        .await
        .expect("the repository row is updated");
    assert!(grants_of(&pool, "acme/tools", since).await.is_empty());
}
