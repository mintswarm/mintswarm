//! The settings provider reader against Postgres, over a config whose config repository is
//! `acme/widgets`, with the server config's token provider `ci`: the providers of
//! `installation.yaml` at the settings location's accepted commit listed by `ListProviders` and
//! admitting logins under their own rules, an oidc one end to end through the fake issuer with
//! its client secret under `oidc-clients/` resolved on every read, a secret outside that prefix
//! never read, a provider added past a drifted accepted state not listed, no, an empty or a
//! refused document listing only the server config's providers, the bootstrap fallback, a
//! settings entry with a file provider's id skipped as a provider conflict, the in-tree and the
//! separate settings locations, unavailable reads keeping the last set, the wake, and the watch
//! and the fact feed following the served set on each call and ending a sessionless stream on
//! the swap. The ownership reads are a scripted `FakeOwnership` and the issuer the in-process
//! `FakeIssuer` on 127.0.0.1; no real GitHub, issuer, credential or token is used.
//!
//! Runs only with `--features pg-tests,test-fixtures` and a local Postgres.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{PlaneConfig, load_plane_config};
use mintswarm_core::accepted_states::{
    DefaultNames, Placement, PlacementFiles, PlacementReads, PlacementRules, StoredAcceptedStates,
    recompute,
};
use mintswarm_core::auth_service::{
    AcceptedReads, AuthServiceImpl, Clock, IssuerHttp, ProviderConflict, SettingsProviders,
    SettingsRead,
};
use mintswarm_core::auth_store::{accepted, login_tokens};
use mintswarm_core::availability::ownership::{AcceptedStateSource, Read};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::facts::{FactsServiceImpl, PgFacts};
use mintswarm_core::migrations;
use mintswarm_core::telemetry_sink::MemoryTelemetrySink;
use mintswarm_core::testing::oidc_issuer::{CLIENT_SECRET, ClientAuth, FakeIssuer, TokenSpec};
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::totals::PgTotals;
use mintswarm_core::watch::{
    AppendOutcome, Cursor, MemoryWatchLog, Retention, WEBHOOK_KIND, WatchLog, WatchService,
};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, LoginToken,
    OwnershipChanges, SecretRef, TokenHash,
};
use mintswarm_domain::ids::{ProjectId, ProviderId, RevId};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, CompleteLoginRequest, GetSessionRequest, ListProvidersRequest,
    LoopbackRedirect, ProviderKind as WireKind, SessionGrant,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::facts::v1::ListFactsRequest;
use mintswarm_proto::facts::v1::facts_service_server::FactsService as _;
use mintswarm_proto::watch::v1::watch_service_server::WatchService as _;
use mintswarm_proto::watch::v1::{
    ListWatchEventsRequest, MarkKind, StartAt, SubscribeRequest, SubscribeResponse, WatchEvent,
    subscribe_request, subscribe_response,
};
use serde_json::json;
use tokio::sync::{Notify, watch};
use tokio::time::timeout;
use tokio_postgres::NoTls;
use tonic::codegen::BoxStream;
use tonic::codegen::tokio_stream::StreamExt as _;
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};

const MAIN: &str = "main";
/// The installation document of the in-tree settings location.
const IN_TREE: &str = ".mintswarm/installation.yaml";
/// The settings branch of the separate settings location, and its document.
const SETTINGS_BRANCH: &str = "mintswarm-settings";
const AT_ROOT: &str = "installation.yaml";
/// The server config's token provider.
const CI: &str = "ci";
/// The listener a CLI opened.
const LISTENER: &str = "http://127.0.0.1:49152/callback";
/// The static login token of `ops`, and that of `ci`.
const OPS_TOKEN: &str = "ops-login-token-marker-5c1e";
const CI_TOKEN: &str = "ci-login-token-marker-9a3d";
/// How long a stream may take to end on the swap.
const ENDS_WITHIN: Duration = Duration::from_secs(5);

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const HOUR: Duration = Duration::from_secs(60 * 60);

const GITHUB_POLICY: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};
const REVIEWED_POLICY: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Reviewed,
    bypass_by_owner: false,
};

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// Commit `n` of the repository.
fn c(n: u32) -> RevId {
    RevId(format!("{n:040x}"))
}

fn id(name: &str) -> ProviderId {
    ProviderId(name.to_owned())
}

fn widgets() -> ProjectId {
    ProjectId("widgets".to_owned())
}

/// The plane config with `providers` (a `providers:` block, or empty) and the settings
/// location `settings` (its `ref` and `path`).
fn config_text(providers: &str, settings_ref: &str, settings_path: &str) -> String {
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
installation:
  config_repository: acme/widgets
{providers}projects:
  - project_id: widgets
    weight: 1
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
        installation_id: 42
        mapping: default
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/widgets
        ref: {settings_ref}
        path: \"{settings_path}\"
    decision_tracker: acme--widgets
"
    )
}

/// The file providers: the token provider `ci`.
const FILE_PROVIDERS: &str = "providers:\n  ci:\n    kind: token\n";

/// The config with `ci` and the settings at `.mintswarm` on the default branch.
fn in_tree_config() -> PlaneConfig {
    load_plane_config(&config_text(FILE_PROVIDERS, MAIN, ".mintswarm"), |_| None)
        .expect("the settings load")
}

/// The config with `ci` and the settings at the root of a separate settings branch.
fn separate_config() -> PlaneConfig {
    load_plane_config(&config_text(FILE_PROVIDERS, SETTINGS_BRANCH, ""), |_| None)
        .expect("the settings load")
}

/// The config with no file providers.
fn no_providers_config() -> PlaneConfig {
    load_plane_config(&config_text("", MAIN, ".mintswarm"), |_| None).expect("the settings load")
}

/// An installation document with the token provider `ops`, and `extra` entries.
fn ops_and(extra: &str) -> String {
    format!("providers:\n  ops:\n    kind: token\n{extra}")
}

/// An oidc entry `corp` at `issuer`, admitting the group `engineers`, whose client secret is
/// named `secret`.
fn corp(issuer: &str, secret: &str) -> String {
    format!(
        "  corp:\n    kind: oidc\n    issuer: {issuer}\n    client_id: mintswarm-plane\n    client_secret: {secret}\n    admission:\n      claims: {{ groups: [engineers] }}\n"
    )
}

/// The fixed test clock.
fn clock() -> Clock {
    Arc::new(now)
}

/// The store of secrets under a test key.
async fn test_store() -> PgSecretStore {
    use base64::Engine as _;
    let settings = mintswarm_config::SecretStoreSettings {
        key: mintswarm_config::KeySource::Given(mintswarm_config::Secret::new(
            base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
        )),
    };
    PgSecretStore::open(
        &settings,
        &mintswarm_github::Tools::default(),
        Err(mintswarm_github::KeyStoreError::NoHome),
    )
    .await
    .expect("a given key of 32 bytes opens the store")
}

/// An accepted-state source whose settings-location read fails while `failing` is set.
struct FailingSource {
    inner: Arc<StoredAcceptedStates>,
    failing: AtomicBool,
}

impl AcceptedStateSource for FailingSource {
    fn default_branch<'a>(&'a self, project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        self.inner.default_branch(project)
    }

    fn settings_location<'a>(&'a self, project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        if self.failing.load(Ordering::SeqCst) {
            return Box::pin(async { Err("scripted failure".to_owned()) });
        }
        self.inner.settings_location(project)
    }
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    config: PlaneConfig,
    repo: Arc<FakeOwnership>,
    placement: Placement,
    source: Arc<FailingSource>,
    auth: AuthServiceImpl,
    store: PgSecretStore,
    issuer: FakeIssuer,
}

/// A world over `config`: the repository's default branch `main` at its root `c(1)`, whose
/// CODEOWNERS names `bob` with write access, the auth service over `config`'s providers, the
/// store of secrets and the fake issuer.
async fn setup(config: PlaneConfig) -> World {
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
        .batch_execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('widgets', 'widgets', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('widgets', 'issues', 'github', 'acme/widgets', 'tracking', 'default');",
        )
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(6)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let repo = Arc::new(FakeOwnership::new(MAIN));
    repo.line(None, &[c(1)])
        .codeowners(&c(1), "* @bob\n")
        .head(MAIN, &c(1))
        .role("bob", RepoRole::Write);
    let placement = config
        .projects
        .iter()
        .find_map(Placement::of)
        .expect("a placement");
    let reads = BTreeMap::from([(widgets(), reads_of(&repo))]);
    let inner = Arc::new(StoredAcceptedStates::new(
        pool.clone(),
        Arc::new(BTreeMap::from([(widgets(), placement.clone())])),
        DefaultNames::default(),
        reads,
    ));
    let source = Arc::new(FailingSource {
        inner,
        failing: AtomicBool::new(false),
    });
    let auth = AuthServiceImpl::with_clock(pool.clone(), &config.providers, clock());
    let issuer = FakeIssuer::start(false, ClientAuth::Basic);
    issuer.set_now(now());
    World {
        _db: db,
        pool,
        config,
        repo,
        placement,
        source,
        auth,
        store: test_store().await,
        issuer,
    }
}

fn reads_of(repo: &Arc<FakeOwnership>) -> PlacementReads {
    PlacementReads {
        default: Arc::clone(repo) as _,
        settings: Arc::clone(repo) as _,
    }
}

fn accepted_reads_of(repo: &Arc<FakeOwnership>) -> AcceptedReads {
    AcceptedReads {
        ownership: reads_of(repo),
        rules: PlacementRules {
            default: Arc::clone(repo) as _,
            settings: Arc::clone(repo) as _,
        },
        files: PlacementFiles {
            default: Arc::clone(repo) as _,
            settings: Arc::clone(repo) as _,
        },
    }
}

fn begin_request(provider: &str) -> BeginLoginRequest {
    BeginLoginRequest {
        provider: provider.to_owned(),
        client_kind: ClientKind::Cli as i32,
        host: "laptop".to_owned(),
        loopback_redirect_uri: LISTENER.to_owned(),
    }
}

fn token_login(provider: &str, token: &str) -> CompleteLoginRequest {
    CompleteLoginRequest {
        provider: provider.to_owned(),
        client_kind: ClientKind::Cli as i32,
        host: "laptop".to_owned(),
        credentials: Some(Credentials::Token(Secret {
            value: token.to_owned(),
        })),
    }
}

fn with_bearer<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.metadata_mut().insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {token}")).expect("the value is valid metadata"),
    );
    request
}

fn session_token(grant: &SessionGrant) -> String {
    grant
        .token
        .as_ref()
        .expect("the grant carries its token")
        .value
        .clone()
}

/// The value of `name` in the query of `url`.
fn query_value(url: &str, name: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// An engineer of `sub`, or a person of another group.
fn person(sub: &str, group: &str) -> TokenSpec {
    TokenSpec::of(sub, json!({"groups": [group], "name": "Ada"}))
}

impl World {
    /// The reader over the world's source, reads, store and issuer client.
    fn reader(&self) -> SettingsProviders {
        SettingsProviders::of(
            &self.config,
            self.auth.login_providers(),
            Arc::clone(&self.source) as Arc<dyn AcceptedStateSource>,
            &BTreeMap::from([(widgets(), accepted_reads_of(&self.repo))]),
            Some((self.store.clone(), self.pool.clone())),
            Some(IssuerHttp::new().expect("the issuer client builds")),
        )
        .expect("the config repository has a reader")
    }

    async fn begin(&self) -> PgTx {
        PgTx::begin(&self.pool).await.expect("a transaction begins")
    }

    /// Stores `branch`'s row at `commit` with `drift`, under `policy`.
    async fn accept_with(
        &self,
        branch: AcceptedBranch,
        commit: &RevId,
        drift: Option<RevId>,
        policy: AcceptancePolicy,
    ) {
        let tx = self.begin().await;
        accepted::upsert(
            &tx,
            &AcceptedState {
                project: widgets(),
                branch,
                commit: commit.clone(),
                origin: AcceptanceOrigin::Onboarding {
                    operator: "root".to_owned(),
                },
                policy,
                drift,
            },
        )
        .await
        .expect("the state is stored");
        tx.commit().await.expect("the transaction commits");
    }

    /// Stores the default row at `commit` under `github`.
    async fn accept(&self, commit: &RevId) {
        self.accept_with(AcceptedBranch::Default, commit, None, GITHUB_POLICY)
            .await;
    }

    /// The default row as stored.
    async fn default_row(&self) -> Option<AcceptedState> {
        let tx = self.begin().await;
        let row = accepted::find(&tx, &widgets(), AcceptedBranch::Default)
            .await
            .expect("the row reads");
        tx.commit().await.expect("the transaction commits");
        row
    }

    /// Recomputes the rows, under the policy they recorded.
    async fn recompute(&self) {
        recompute(
            &self.pool,
            &reads_of(&self.repo),
            &self.placement,
            None,
            &DefaultNames::default(),
        )
        .await
        .expect("the recompute runs");
    }

    /// Adds `commit` as the child of `parent` on `main` and points `main` at it.
    fn push(&self, parent: u32, commit: u32) {
        self.repo
            .line(Some(&c(parent)), &[c(commit)])
            .head(MAIN, &c(commit));
    }

    /// The listed providers, as id and kind.
    async fn listed(&self) -> Vec<(String, WireKind)> {
        self.auth
            .list_providers(Request::new(ListProvidersRequest {}))
            .await
            .expect("the providers list")
            .into_inner()
            .providers
            .into_iter()
            .map(|provider| {
                let kind = WireKind::try_from(provider.kind).expect("a known kind");
                (provider.id, kind)
            })
            .collect()
    }

    /// The listed providers' ids.
    async fn ids(&self) -> Vec<String> {
        self.listed().await.into_iter().map(|(id, _)| id).collect()
    }

    /// Stores the static login token `value` named `name` of `provider`.
    async fn store_token(&self, name: &str, provider: &str, value: &str) {
        let tx = self.begin().await;
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: name.to_owned(),
                provider: id(provider),
                token_hash: TokenHash::of(value.as_bytes()),
                created_at: now() - DAY,
                expires_at: now() + 90 * DAY,
                revoked_at: None,
            },
        )
        .await
        .expect("the token is stored");
        tx.commit().await.expect("the transaction commits");
    }

    /// Logs in through `provider` with the static login token `value`.
    async fn login(&self, provider: &str, value: &str) -> Result<SessionGrant, Status> {
        self.auth
            .complete_login(Request::new(token_login(provider, value)))
            .await
            .map(|response| response.into_inner().session.expect("a session"))
    }

    /// Writes `value` as the store of secrets' entry `name`.
    async fn set_secret(&self, name: &str, value: &str) {
        let tx = self.begin().await;
        self.store
            .write(&tx, &SecretRef(name.to_owned()), value.as_bytes())
            .await
            .expect("the secret is written");
        tx.commit().await.expect("the transaction commits");
    }

    /// Deletes the store of secrets' entry `name`.
    async fn delete_secret(&self, name: &str) {
        let tx = self.begin().await;
        self.store
            .delete(&tx, &SecretRef(name.to_owned()))
            .await
            .expect("the secret is deleted");
        tx.commit().await.expect("the transaction commits");
    }

    /// A loopback login through the oidc provider `provider`, whose issuer issues `spec`.
    async fn oidc_login(&self, provider: &str, spec: TokenSpec) -> Result<SessionGrant, Status> {
        self.issuer.set_token(spec);
        let url = match self
            .auth
            .begin_login(Request::new(begin_request(provider)))
            .await?
            .into_inner()
            .start
        {
            Some(Start::Redirect(redirect)) => redirect.url,
            other => panic!("expected a redirect, got {other:?}"),
        };
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("the client builds");
        let response = client.get(&url).send().await.expect("the issuer answers");
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("a redirect names its location")
            .to_owned();
        let code = query_value(&location, "code").expect("a code");
        let state = query_value(&location, "state").expect("a state");
        self.auth
            .complete_login(Request::new(CompleteLoginRequest {
                provider: provider.to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: "laptop".to_owned(),
                credentials: Some(Credentials::Redirect(LoopbackRedirect {
                    code: Some(Secret { value: code }),
                    state,
                })),
            }))
            .await
            .map(|response| response.into_inner().session.expect("a session"))
    }

    /// The session check's answer for `token`.
    async fn get_session(&self, token: &str) -> Result<(), Code> {
        self.auth
            .get_session(with_bearer(GetSessionRequest {}, token))
            .await
            .map(drop)
            .map_err(|status| status.code())
    }
}

fn served(commit: u32, refused: &[&str]) -> SettingsRead {
    SettingsRead::Served {
        commit: c(commit),
        refused: refused.iter().map(|name| id(name)).collect(),
    }
}

#[tokio::test]
async fn a_settings_oidc_provider_logs_in_end_to_end() {
    let world = setup(in_tree_config()).await;
    world.set_secret("oidc-clients/corp", CLIENT_SECRET).await;
    let document = format!(
        "providers:\n{}",
        corp(world.issuer.issuer(), "oidc-clients/corp")
    );
    world.repo.file(&c(1), IN_TREE, &document);
    world.accept(&c(1)).await;
    assert_eq!(world.reader().reread().await, served(1, &[]));
    assert_eq!(
        world.listed().await,
        vec![
            (CI.to_owned(), WireKind::Token),
            ("corp".to_owned(), WireKind::Oidc),
        ]
    );
    let grant = world
        .oidc_login("corp", person("u-1", "engineers"))
        .await
        .expect("the settings oidc provider logs in");
    assert_eq!(world.get_session(&session_token(&grant)).await, Ok(()));
    let refused = world
        .oidc_login("corp", person("u-2", "visitors"))
        .await
        .expect_err("the claim rule refuses");
    assert_eq!(refused.code(), Code::PermissionDenied, "{refused:?}");
}

#[tokio::test]
async fn a_settings_token_provider_admits_only_its_tokens() {
    let world = setup(in_tree_config()).await;
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.accept(&c(1)).await;
    world.reader().reread().await;
    world.store_token("ops-token", "ops", OPS_TOKEN).await;
    world.store_token("ci-token", CI, CI_TOKEN).await;
    let grant = world
        .login("ops", OPS_TOKEN)
        .await
        .expect("an ops token logs in through ops");
    assert_eq!(world.get_session(&session_token(&grant)).await, Ok(()));
    let refused = world
        .login("ops", CI_TOKEN)
        .await
        .expect_err("a ci token does not log in through ops");
    assert_eq!(refused.code(), Code::Unauthenticated, "{refused:?}");
}

#[tokio::test]
async fn a_settings_oidc_provider_follows_its_secret_with_the_document_unchanged() {
    let world = setup(in_tree_config()).await;
    let document = format!(
        "providers:\n{}",
        corp(world.issuer.issuer(), "oidc-clients/corp")
    );
    world.repo.file(&c(1), IN_TREE, &document);
    world.accept(&c(1)).await;
    let reader = world.reader();
    reader.reread().await;
    assert_eq!(world.ids().await, vec![CI], "no secret: corp is left out");
    world.set_secret("oidc-clients/corp", CLIENT_SECRET).await;
    reader.reread().await;
    assert_eq!(world.ids().await, vec![CI, "corp"]);
    world
        .oidc_login("corp", person("u-1", "engineers"))
        .await
        .expect("the stored secret logs in");
    world
        .set_secret("oidc-clients/corp", "a-rotated-secret")
        .await;
    reader.reread().await;
    world
        .oidc_login("corp", person("u-1", "engineers"))
        .await
        .expect_err("the next login sends the rotated secret, which the issuer refuses");
    world.set_secret("oidc-clients/corp", CLIENT_SECRET).await;
    reader.reread().await;
    world
        .oidc_login("corp", person("u-1", "engineers"))
        .await
        .expect("the secret rotated back logs in");
    world.delete_secret("oidc-clients/corp").await;
    reader.reread().await;
    assert_eq!(
        world.ids().await,
        vec![CI],
        "a deleted secret leaves corp out"
    );
}

#[tokio::test]
async fn a_settings_github_entry_without_a_file_github_provider_is_left_out() {
    let world = setup(in_tree_config()).await;
    let document = ops_and("  gh:\n    kind: github\n    admission: { role: write }\n");
    world.repo.file(&c(1), IN_TREE, &document);
    world.accept(&c(1)).await;
    assert_eq!(world.reader().reread().await, served(1, &[]));
    assert_eq!(world.ids().await, vec![CI, "ops"]);
}

#[tokio::test]
async fn a_settings_oidc_secret_outside_the_prefix_is_never_read() {
    let world = setup(in_tree_config()).await;
    world
        .set_secret("apps-sign-in-client-secret", CLIENT_SECRET)
        .await;
    let document = format!(
        "providers:\n{}",
        corp(world.issuer.issuer(), "apps-sign-in-client-secret")
    );
    world.repo.file(&c(1), IN_TREE, &document);
    world.accept(&c(1)).await;
    assert_eq!(
        world.reader().reread().await,
        SettingsRead::Refused {
            path: "providers.corp.client_secret".to_owned()
        }
    );
    assert_eq!(world.ids().await, vec![CI]);
    let refused = world
        .auth
        .begin_login(Request::new(begin_request("corp")))
        .await
        .expect_err("corp is not served");
    assert_eq!(refused.code(), Code::InvalidArgument, "{refused:?}");
    assert_eq!(
        world.issuer.token_requests(),
        0,
        "the issuer sees no request"
    );
    assert!(world.issuer.authorise_requests().is_empty());
}

#[tokio::test]
async fn a_provider_added_past_a_drifted_accepted_state_is_not_listed() {
    let world = setup(in_tree_config()).await;
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.push(1, 2);
    world
        .repo
        .file(&c(2), IN_TREE, &ops_and("  late:\n    kind: token\n"));
    world
        .accept_with(AcceptedBranch::Default, &c(1), Some(c(2)), REVIEWED_POLICY)
        .await;
    world.recompute().await;
    assert_eq!(world.reader().reread().await, served(1, &[]));
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    assert_eq!(
        world.default_row().await.map(|row| (row.commit, row.drift)),
        Some((c(1), Some(c(2)))),
        "the row stays at the drifted state"
    );
}

#[tokio::test]
async fn no_or_an_empty_installation_yaml_lists_only_the_file_providers() {
    let world = setup(in_tree_config()).await;
    world.accept(&c(1)).await;
    let reader = world.reader();
    assert_eq!(reader.reread().await, SettingsRead::NoDocument);
    assert_eq!(world.ids().await, vec![CI]);
    world.push(1, 2);
    world.repo.file(&c(2), IN_TREE, "~\n");
    world.accept(&c(2)).await;
    assert_eq!(reader.reread().await, served(2, &[]));
    assert_eq!(world.ids().await, vec![CI]);
    // A settings provider served before is dropped when the document goes.
    world.push(2, 3);
    world.repo.file(&c(3), IN_TREE, &ops_and(""));
    world.accept(&c(3)).await;
    reader.reread().await;
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    world.push(3, 4);
    world.repo.remove_file(&c(4), IN_TREE);
    world.accept(&c(4)).await;
    assert_eq!(reader.reread().await, SettingsRead::NoDocument);
    assert_eq!(world.ids().await, vec![CI]);
}

#[tokio::test]
async fn a_refused_installation_yaml_lists_only_the_file_providers() {
    let world = setup(in_tree_config()).await;
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.accept(&c(1)).await;
    let reader = world.reader();
    reader.reread().await;
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    world.push(1, 2);
    world
        .repo
        .file(&c(2), IN_TREE, &format!("{}bogus: 1\n", ops_and("")));
    world.accept(&c(2)).await;
    assert_eq!(
        reader.reread().await,
        SettingsRead::Refused {
            path: "bogus".to_owned()
        }
    );
    assert_eq!(world.ids().await, vec![CI]);
    world.push(2, 3);
    let outside = ops_and(&corp(world.issuer.issuer(), "oidc-sso-client"));
    world.repo.file(&c(3), IN_TREE, &outside);
    world.accept(&c(3)).await;
    assert_eq!(
        reader.reread().await,
        SettingsRead::Refused {
            path: "providers.corp.client_secret".to_owned()
        }
    );
    assert_eq!(world.ids().await, vec![CI]);
}

#[tokio::test]
async fn while_the_bootstrap_fallback_is_in_force_only_the_file_providers_are_listed() {
    let world = setup(in_tree_config()).await;
    world
        .repo
        .codeowners(&c(1), "* @eve\n")
        .role("eve", RepoRole::Read);
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.accept(&c(1)).await;
    let reader = world.reader();
    assert_eq!(reader.reread().await, SettingsRead::Fallback);
    assert_eq!(world.ids().await, vec![CI]);
    world.push(1, 2);
    world.repo.codeowners(&c(2), "* @bob\n");
    world.accept(&c(2)).await;
    assert_eq!(reader.reread().await, served(2, &[]));
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    world.store_token("ops-token", "ops", OPS_TOKEN).await;
    let session = session_token(&world.login("ops", OPS_TOKEN).await.expect("ops logs in"));
    assert_eq!(world.get_session(&session).await, Ok(()));
    world.repo.role("bob", RepoRole::Read);
    assert_eq!(reader.reread().await, SettingsRead::Fallback);
    assert_eq!(world.ids().await, vec![CI]);
    assert_eq!(
        world.get_session(&session).await,
        Err(Code::Unauthenticated),
        "a session of a provider no longer served is refused"
    );
}

#[tokio::test]
async fn a_settings_entry_with_a_file_provider_id_is_skipped_as_a_provider_conflict() {
    let world = setup(in_tree_config()).await;
    let document = ops_and("  ci:\n    kind: github\n    admission: { role: write }\n");
    world.repo.file(&c(1), IN_TREE, &document);
    world.accept(&c(1)).await;
    let reader = world.reader();
    let providers = world.auth.login_providers();
    assert_eq!(reader.reread().await, served(1, &[CI]));
    assert_eq!(
        world.listed().await,
        vec![
            (CI.to_owned(), WireKind::Token),
            ("ops".to_owned(), WireKind::Token),
        ]
    );
    world.store_token("ci-token", CI, CI_TOKEN).await;
    world
        .login(CI, CI_TOKEN)
        .await
        .expect("the file's ci still logs in");
    let conflict = |commit| {
        Some(ProviderConflict {
            commit: c(commit),
            ids: vec![id(CI)],
        })
    };
    assert_eq!(providers.conflict(), conflict(1));
    assert_eq!(
        world.default_row().await.map(|row| (row.commit, row.drift)),
        Some((c(1), None)),
        "the row is not flagged"
    );
    // A commit past it still moves the row.
    world.push(1, 2);
    world.recompute().await;
    assert_eq!(world.default_row().await.map(|row| row.commit), Some(c(2)));
    assert_eq!(reader.reread().await, served(2, &[CI]));
    assert_eq!(providers.conflict(), conflict(2));
    // An unavailable read keeps it.
    world.repo.fail(Some("file_text"));
    assert_eq!(reader.reread().await, SettingsRead::Kept);
    assert_eq!(providers.conflict(), conflict(2));
    world.repo.fail(None);
    // Dropping the entry clears it.
    world.push(2, 3);
    world.repo.file(&c(3), IN_TREE, &ops_and(""));
    world.recompute().await;
    assert_eq!(reader.reread().await, served(3, &[]));
    assert_eq!(providers.conflict(), None);
    // So does a read that serves no settings provider.
    world.push(3, 4);
    world.repo.file(&c(4), IN_TREE, &document);
    world.recompute().await;
    assert_eq!(reader.reread().await, served(4, &[CI]));
    assert_eq!(providers.conflict(), conflict(4));
    world.repo.role("bob", RepoRole::Read);
    assert_eq!(reader.reread().await, SettingsRead::Fallback);
    assert_eq!(providers.conflict(), None);
}

#[tokio::test]
async fn an_in_tree_settings_location_reads_at_the_default_rows_commit() {
    let world = setup(in_tree_config()).await;
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.push(1, 2);
    world
        .repo
        .file(&c(2), IN_TREE, "providers:\n  late:\n    kind: token\n");
    world.accept(&c(1)).await;
    assert_eq!(world.reader().reread().await, served(1, &[]));
    assert_eq!(world.ids().await, vec![CI, "ops"]);
}

#[tokio::test]
async fn a_separate_settings_branch_reads_at_its_own_rows_commit() {
    let world = setup(separate_config()).await;
    // The default branch's root holds a document too, which is not the settings location's.
    world
        .repo
        .file(&c(1), AT_ROOT, "providers:\n  late:\n    kind: token\n");
    world
        .repo
        .line(None, &[c(101)])
        .head(SETTINGS_BRANCH, &c(101))
        .file(&c(101), AT_ROOT, &ops_and(""));
    world.accept(&c(1)).await;
    world
        .accept_with(AcceptedBranch::Settings, &c(101), None, GITHUB_POLICY)
        .await;
    assert_eq!(world.reader().reread().await, served(101, &[]));
    assert_eq!(world.ids().await, vec![CI, "ops"]);
}

#[tokio::test]
async fn an_unavailable_read_keeps_the_last_set() {
    let world = setup(in_tree_config()).await;
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.accept(&c(1)).await;
    let reader = world.reader();
    assert_eq!(
        world.ids().await,
        vec![CI],
        "before any read only ci is served"
    );
    reader.reread().await;
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    world.push(1, 2);
    world.repo.remove_file(&c(2), IN_TREE);
    world.accept(&c(2)).await;
    for read in ["codeowners", "file_text"] {
        world.repo.fail(Some(read));
        assert_eq!(reader.reread().await, SettingsRead::Kept, "{read}");
        assert_eq!(world.ids().await, vec![CI, "ops"], "{read}");
    }
    world.repo.fail(None);
    // A document that is not text, or too large to read inline, is no answer either.
    world.repo.binary_file(&c(2), IN_TREE);
    assert_eq!(reader.reread().await, SettingsRead::Kept);
    world.repo.too_large_file(&c(2), IN_TREE);
    assert_eq!(reader.reread().await, SettingsRead::Kept);
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    world.repo.remove_file(&c(2), IN_TREE);
    world.source.failing.store(true, Ordering::SeqCst);
    assert_eq!(reader.reread().await, SettingsRead::Kept);
    assert_eq!(world.ids().await, vec![CI, "ops"]);
    world.source.failing.store(false, Ordering::SeqCst);
    assert_eq!(reader.reread().await, SettingsRead::NoDocument);
    assert_eq!(world.ids().await, vec![CI]);
}

#[tokio::test]
async fn a_wake_rereads_the_providers() {
    let world = setup(in_tree_config()).await;
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.accept(&c(1)).await;
    let wake = Arc::new(Notify::new());
    let task = world.reader().spawn(Arc::clone(&wake));
    assert_eq!(world.ids().await, vec![CI], "nothing is read before a wake");
    wake.notify_one();
    timeout(ENDS_WITHIN, async {
        while world.ids().await != vec![CI, "ops"] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the wake serves ops");
    task.abort();
}

/// The watch, its store and head, and the fact feed, each with the auth service's check.
struct Feeds {
    watch: WatchService<MemoryWatchLog>,
    store: Arc<MemoryWatchLog>,
    head: watch::Sender<Option<Cursor>>,
    facts: FactsServiceImpl,
}

impl Feeds {
    fn of(world: &World) -> Self {
        let store = Arc::new(MemoryWatchLog::new());
        let (head, head_rx) = watch::channel(None);
        let retention =
            Retention::new(Duration::from_secs(7 * 24 * 3600), 10_000).expect("valid retention");
        let check = world.auth.session_check().clone();
        Self {
            watch: WatchService::new(Arc::clone(&store), retention, head_rx)
                .with_sessions(check.clone(), HOUR),
            store,
            head,
            facts: FactsServiceImpl::new(
                PgFacts::new(world.pool.clone()),
                PgTotals::new(world.pool.clone()),
                Arc::new(MemoryTelemetrySink::new()),
            )
            .with_sessions(check),
        }
    }

    /// Appends a webhook event and moves the head.
    async fn append(store: &MemoryWatchLog, head: &watch::Sender<Option<Cursor>>) {
        let event = WatchEvent {
            kind: WEBHOOK_KIND.to_owned(),
            summary: WEBHOOK_KIND.to_owned(),
            ..WatchEvent::default()
        };
        let outcome = store
            .append(event, Vec::new(), None, SystemTime::now())
            .await
            .expect("the event is appended");
        assert!(matches!(outcome, AppendOutcome::Appended(_)));
        head.send_replace(store.head().await.expect("the head is read"));
    }

    async fn subscribe(
        &self,
        request: Request<SubscribeRequest>,
    ) -> Result<BoxStream<SubscribeResponse>, Status> {
        self.watch
            .subscribe(request)
            .await
            .map(tonic::Response::into_inner)
    }

    async fn list_events(&self, request: Request<ListWatchEventsRequest>) -> Result<(), Code> {
        self.watch
            .list_watch_events(request)
            .await
            .map(drop)
            .map_err(|status| status.code())
    }

    async fn list_facts(&self, request: Request<ListFactsRequest>) -> Result<(), Code> {
        self.facts
            .list_facts(request)
            .await
            .map(drop)
            .map_err(|status| status.code())
    }
}

fn from_oldest() -> SubscribeRequest {
    SubscribeRequest {
        start: Some(subscribe_request::Start::StartAt(StartAt::Oldest as i32)),
        ..SubscribeRequest::default()
    }
}

/// The next message of `stream`, which must come in time.
async fn next_message(stream: &mut BoxStream<SubscribeResponse>) -> subscribe_response::Message {
    timeout(ENDS_WITHIN, stream.next())
        .await
        .expect("the stream sends in time")
        .expect("the stream is open")
        .expect("the stream has not failed")
        .message
        .expect("the response carries a message")
}

/// Reads `stream` until it ends, within [`ENDS_WITHIN`]: its status and the events it gave.
async fn ended(stream: &mut BoxStream<SubscribeResponse>) -> (Status, usize) {
    timeout(ENDS_WITHIN, async {
        let mut events = 0;
        loop {
            match stream.next().await {
                Some(Ok(SubscribeResponse {
                    message: Some(subscribe_response::Message::Event(_)),
                })) => events += 1,
                Some(Ok(_)) => {}
                Some(Err(status)) => return (status, events),
                None => panic!("the stream ended without a status"),
            }
        }
    })
    .await
    .expect("the stream ends on the swap, far inside the re-check interval")
}

#[tokio::test]
async fn the_watch_and_the_fact_feed_need_a_session_once_a_settings_provider_is_served() {
    let world = setup(no_providers_config()).await;
    let feeds = Feeds::of(&world);
    let reader = world.reader();
    world.repo.file(&c(1), IN_TREE, &ops_and(""));
    world.accept(&c(1)).await;
    assert_eq!(world.ids().await, Vec::<String>::new());
    assert_eq!(
        feeds
            .list_events(Request::new(ListWatchEventsRequest::default()))
            .await,
        Ok(())
    );
    assert_eq!(
        feeds
            .list_facts(Request::new(ListFactsRequest::default()))
            .await,
        Ok(())
    );
    // The idle stream, caught up on an idle log.
    let mut idle = feeds
        .subscribe(Request::new(SubscribeRequest::default()))
        .await
        .expect("a sessionless stream opens");
    assert!(matches!(
        next_message(&mut idle).await,
        subscribe_response::Message::Mark(mark) if mark.kind == MarkKind::CaughtUp as i32
    ));
    // The catching-up stream, over 1,000 events, read one message at a time.
    for _ in 0..1_000 {
        Feeds::append(&feeds.store, &feeds.head).await;
    }
    let mut catching_up = feeds
        .subscribe(Request::new(from_oldest()))
        .await
        .expect("a sessionless stream opens");
    next_message(&mut catching_up).await;
    // The appending stream, caught up, read as fast as it sends while appends keep coming.
    let mut appending = feeds
        .subscribe(Request::new(SubscribeRequest::default()))
        .await
        .expect("a sessionless stream opens");
    next_message(&mut appending).await;
    let stop = Arc::new(AtomicBool::new(false));
    let appender = {
        let (store, head, stop) = (
            Arc::clone(&feeds.store),
            feeds.head.clone(),
            Arc::clone(&stop),
        );
        tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                Feeds::append(&store, &head).await;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    };
    let reading = tokio::spawn(async move { ended(&mut appending).await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(reader.reread().await, served(1, &[]));
    assert_eq!(world.ids().await, vec!["ops"]);
    for (stream, name) in [(&mut idle, "idle"), (&mut catching_up, "catching up")] {
        let (status, events) = ended(stream).await;
        assert_eq!(status.code(), Code::Unauthenticated, "{name}: {status:?}");
        if name == "catching up" {
            assert!(events < 1_000, "it ended while catching up: {events}");
        }
    }
    let (status, _) = reading.await.expect("the reader runs");
    assert_eq!(
        status.code(),
        Code::Unauthenticated,
        "appending: {status:?}"
    );
    stop.store(true, Ordering::SeqCst);
    appender.await.expect("the appender runs");

    let refused = feeds
        .subscribe(Request::new(SubscribeRequest::default()))
        .await
        .err()
        .map(|status| status.code());
    assert_eq!(refused, Some(Code::Unauthenticated));
    assert_eq!(
        feeds
            .list_events(Request::new(ListWatchEventsRequest::default()))
            .await,
        Err(Code::Unauthenticated)
    );
    assert_eq!(
        feeds
            .list_facts(Request::new(ListFactsRequest::default()))
            .await,
        Err(Code::Unauthenticated)
    );
    world.store_token("ops-token", "ops", OPS_TOKEN).await;
    let session = session_token(&world.login("ops", OPS_TOKEN).await.expect("ops logs in"));
    drop(
        feeds
            .subscribe(with_bearer(SubscribeRequest::default(), &session))
            .await
            .expect("a stream with a session opens"),
    );
    assert_eq!(
        feeds
            .list_facts(with_bearer(ListFactsRequest::default(), &session))
            .await,
        Ok(())
    );

    world.push(1, 2);
    world.repo.remove_file(&c(2), IN_TREE);
    world.accept(&c(2)).await;
    assert_eq!(reader.reread().await, SettingsRead::NoDocument);
    drop(
        feeds
            .subscribe(Request::new(SubscribeRequest::default()))
            .await
            .expect("a sessionless stream opens again"),
    );
    assert_eq!(
        feeds
            .list_facts(Request::new(ListFactsRequest::default()))
            .await,
        Ok(())
    );
}
