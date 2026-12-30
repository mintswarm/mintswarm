//! The envoy's grants cache and the availability the Control API's item and pull reads carry,
//! against Postgres with fake user tokens, role reads and installation reads: a miss then a
//! hit, the TTL on installations and on repository rows, a refused installation beside a stored
//! one, the refusal drop, a suspended installation, an unknown level, and a fill that read
//! before a drop storing nothing; then a token-provider session hidden, an unlinked session
//! served every item and pull with every action Open on GitHub, and an installation event
//! through `Ingest` turning a removed permission, and a removed repository, into
//! `app_permission_missing`; and the loaded facts carrying the caller's admin window, the
//! plane's window length and the time of the read. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    Action, ActionTable, ActionTrust, GitHubAdmission, People, ProviderKind, ProviderSettings,
    Trust, TrustPermission,
};
use mintswarm_core::auth_service::repo_roles::{RepoRoleCache, RoleRead, RoleReader};
use mintswarm_core::auth_service::{AuthServiceImpl, Caller, Clock, GitHubLogin};
use mintswarm_core::auth_store::{identities, links, login_tokens, repo_roles, sessions};
use mintswarm_core::availability::grants::{
    APP_GRANTS_TTL, AppGrants, InstallationRead, InstallationReads, drop_installation,
};
use mintswarm_core::availability::load::{
    Availability, AvailabilityParts, AvailabilityRest, TokenRead, UserTokenSource,
};
use mintswarm_core::availability::never_confirm;
use mintswarm_core::availability::ownership::NoAcceptedState;
use mintswarm_core::ext::{PgTx, SingleTenant, TenantId};
use mintswarm_core::item_dag::{
    ItemDag, ItemWrite, LockedItems, Mark, MemoryItemDag, ProjectView, PullWrite, TrackedItems,
};
use mintswarm_core::migrations;
use mintswarm_core::observe::ObserveService;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::item_dag::{PROJECT, full_row, key};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::watch::{
    AdmissionSettings, Ingest, InstallationChanges, MemoryWatchLog, ProjectActions,
    ProjectAdmission, ProjectSenders, Senders,
};
use mintswarm_domain::auth::{
    AdminPurpose, AdminWindowOpener, AdminWindowState, ClientKindName, GitHubLink,
    GitHubSessionFacts, Identity, LinkStateName, LoginToken, SecretRef, Session, SessionLimits,
    TokenHash,
};
use mintswarm_domain::hosting::{GitHost, Host};
use mintswarm_domain::ids::{
    GitHubUserId, IdentityId, PrNumber, ProjectId, ProviderId, RevId, SessionId,
};
use mintswarm_domain::item_dag::RowWrite;
use mintswarm_domain::item_dag::pull::{PullFacts, PullKey, PullRow, PullRowWrite, PullState};
use mintswarm_domain::tracker::{Kinds, Login, RepoRole};
use mintswarm_github::{Permissions, ReadError, Token, UserInstallation, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    ActionAvailability, ActionKind, AvailabilityReason, AvailabilityState, ClientKind,
    CompleteLoginRequest,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::control::v1 as pb;
use serde_json::json;
use tokio::sync::watch;
use tokio_postgres::NoTls;
use tonic::Request;
use tonic::metadata::MetadataValue;

/// The envoy's App id.
const ENVOY: u64 = 3003;
/// Another App's id, whose installations the cache never keeps.
const BEE: u64 = 3001;
/// The project's tracker and first code repository, as `testing::item_dag` names it.
const REPO: &str = "o/r";
/// The project's second code repository.
const SECOND: &str = "o/s";
/// The linked person's GitHub login and id.
const PERSON: &str = "zmij";
const PERSON_ID: i64 = 583_231;
/// The token provider's id and its static token.
const TOKEN_PROVIDER: &str = "ci";
const CI_TOKEN: &str = "ci-static-token-for-availability";

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(at(1_800_000_000))))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) += by;
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clock(&self) -> Clock {
        let inner = Arc::clone(&self.0);
        Arc::new(move || *inner.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Installation reads the test scripts: the installations listed, each one's repositories or a
/// 404, and a count of every call. A hook may run inside `list`, as a drop racing a fill.
#[derive(Default)]
struct FakeInstallations {
    installations: Mutex<Vec<UserInstallation>>,
    repositories: Mutex<BTreeMap<u64, Option<Vec<String>>>>,
    calls: Mutex<usize>,
    during_list: Mutex<Option<(Pool, u64)>>,
}

impl FakeInstallations {
    fn set(&self, installations: Vec<UserInstallation>) {
        *self
            .installations
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = installations;
    }

    fn set_repositories(&self, id: u64, repositories: Option<&[&str]>) {
        self.repositories
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                id,
                repositories.map(|names| names.iter().map(|name| (*name).to_owned()).collect()),
            );
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self) {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
    }
}

impl InstallationReads for FakeInstallations {
    fn list<'a>(&'a self, _token: &'a Token) -> InstallationRead<'a, Vec<UserInstallation>> {
        Box::pin(async move {
            self.count();
            let during = self
                .during_list
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some((pool, installation)) = during {
                drop_installation(&pool, installation)
                    .await
                    .expect("the racing drop commits");
            }
            Ok(self
                .installations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone())
        })
    }

    fn repositories<'a>(&'a self, _token: &'a Token, id: u64) -> InstallationRead<'a, Vec<String>> {
        Box::pin(async move {
            self.count();
            let listed = self
                .repositories
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&id)
                .cloned()
                .flatten();
            listed.ok_or_else(|| ReadError::NotFound {
                endpoint: format!("GET /user/installations/{id}/repositories"),
            })
        })
    }
}

/// An installation of `app_id` granted `permissions`, by name and level.
fn installation(id: u64, app_id: u64, permissions: &[(&str, &str)]) -> UserInstallation {
    UserInstallation {
        id,
        app_id,
        permissions: permissions
            .iter()
            .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
            .collect(),
        suspended: false,
    }
}

/// What the envoy is granted in these tests: issues and pull requests write, metadata read.
const GRANTED: [(&str, &str); 3] = [
    ("issues", "write"),
    ("pull_requests", "write"),
    ("metadata", "read"),
];

fn user_token() -> Token {
    Token::new("ghu_fakeUserTokenForTests".to_owned(), 0)
}

async fn database() -> (TestDatabase, Pool) {
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, pool)
}

/// The cache over `pool` with `reads`, on `clock`.
fn grants(pool: &Pool, reads: &Arc<FakeInstallations>, clock: &TestClock) -> AppGrants {
    AppGrants::new(
        pool.clone(),
        Arc::clone(reads) as Arc<dyn InstallationReads>,
        ENVOY,
        clock.clock(),
    )
}

#[tokio::test]
async fn a_miss_reads_and_a_hit_reads_nothing_more() {
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    reads.set(vec![
        installation(9001, ENVOY, &GRANTED),
        installation(9002, BEE, &[("contents", "write")]),
    ]);
    reads.set_repositories(9001, Some(&["O/R", SECOND]));
    let cache = grants(&pool, &reads, &clock);
    let granted = cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read")
        .expect("the envoy covers the repository");
    assert_eq!(
        Permissions::write(["issues", "pull_requests"])
            .and(Permissions::read(["metadata"]))
            .outside(&granted),
        None
    );
    assert_eq!(reads.calls(), 2, "the list and the envoy's repositories");
    let again = cache
        .granted(SECOND, &user_token())
        .await
        .expect("the grants read");
    assert!(again.is_some());
    assert_eq!(reads.calls(), 2, "a hit reads nothing");
    assert!(
        cache
            .granted("o/elsewhere", &user_token())
            .await
            .expect("the grants read")
            .is_none(),
        "no envoy installation covers it"
    );
    assert_eq!(reads.calls(), 4, "no negative entry is kept");
}

#[tokio::test]
async fn an_installation_past_the_ttl_is_read_again() {
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    reads.set(vec![installation(9001, ENVOY, &GRANTED)]);
    reads.set_repositories(9001, Some(&[REPO]));
    let cache = grants(&pool, &reads, &clock);
    cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read");
    clock.advance(APP_GRANTS_TTL - Duration::from_secs(1));
    cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read");
    assert_eq!(reads.calls(), 2);
    clock.advance(Duration::from_secs(2));
    cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read");
    assert_eq!(
        reads.calls(),
        4,
        "past the TTL the installation is read again"
    );
}

#[tokio::test]
async fn a_repository_a_later_fill_no_longer_lists_expires_although_the_installation_was_refilled()
{
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    reads.set(vec![installation(9001, ENVOY, &GRANTED)]);
    reads.set_repositories(9001, Some(&[REPO, SECOND]));
    let cache = grants(&pool, &reads, &clock);
    assert!(
        cache
            .granted(SECOND, &user_token())
            .await
            .expect("the grants read")
            .is_some()
    );
    // Half a TTL later a miss refills the installation, which no longer lists the second.
    clock.advance(APP_GRANTS_TTL / 2);
    reads.set_repositories(9001, Some(&[REPO]));
    assert!(
        cache
            .granted("o/elsewhere", &user_token())
            .await
            .expect("the grants read")
            .is_none()
    );
    assert!(
        cache
            .granted(SECOND, &user_token())
            .await
            .expect("the grants read")
            .is_some(),
        "its row is still fresh"
    );
    let before = reads.calls();
    clock.advance(APP_GRANTS_TTL / 2 + Duration::from_secs(1));
    assert!(
        cache
            .granted(SECOND, &user_token())
            .await
            .expect("the grants read")
            .is_none(),
        "its row expired, and the read no longer lists it"
    );
    assert_eq!(reads.calls(), before + 2);
}

#[tokio::test]
async fn a_refused_installation_beside_a_stored_one_leaves_the_stored_one_hit() {
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    reads.set(vec![
        installation(9001, ENVOY, &GRANTED),
        installation(9002, ENVOY, &GRANTED),
    ]);
    reads.set_repositories(9001, None);
    reads.set_repositories(9002, Some(&[REPO]));
    let cache = grants(&pool, &reads, &clock);
    assert!(
        cache
            .granted(REPO, &user_token())
            .await
            .expect("the grants read")
            .is_some()
    );
    assert_eq!(reads.calls(), 3);
    assert!(
        cache
            .granted(REPO, &user_token())
            .await
            .expect("the grants read")
            .is_some()
    );
    assert_eq!(reads.calls(), 3, "the stored installation is hit");
}

#[tokio::test]
async fn a_refusal_drops_the_grants_and_the_role_entry() {
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    reads.set(vec![installation(9001, ENVOY, &GRANTED)]);
    reads.set_repositories(9001, Some(&[REPO]));
    let cache = grants(&pool, &reads, &clock);
    cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read");
    let user = GitHubUserId(PERSON_ID);
    let tx = PgTx::begin(&pool).await.expect("a transaction");
    repo_roles::upsert(&tx, REPO, &user, RepoRole::Write, clock.now())
        .await
        .expect("the store call succeeds");
    tx.commit().await.expect("the transaction commits");
    cache.refused(REPO, &user).await.expect("the refusal drops");
    let tx = PgTx::begin(&pool).await.expect("a transaction");
    let roles = repo_roles::fresh_for_user(&tx, &user, &[REPO.to_owned()], at(1))
        .await
        .expect("the store call succeeds");
    tx.rollback().await.expect("the transaction rolls back");
    assert!(roles.is_empty(), "the role entry is dropped");
    cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read");
    assert_eq!(reads.calls(), 4, "the grants are read again");
}

#[tokio::test]
async fn a_suspended_installation_grants_nothing() {
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    let mut suspended = installation(9001, ENVOY, &GRANTED);
    suspended.suspended = true;
    reads.set(vec![suspended]);
    reads.set_repositories(9001, Some(&[REPO]));
    let cache = grants(&pool, &reads, &clock);
    let granted = cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read");
    assert_eq!(granted, Some(Permissions::default()));
    assert_eq!(
        cache
            .granted(REPO, &user_token())
            .await
            .expect("the grants read"),
        Some(Permissions::default()),
        "the cached suspended installation grants nothing too"
    );
}

#[tokio::test]
async fn an_unknown_level_is_missing_and_the_rest_stand() {
    let (_db, pool) = database().await;
    let clock = TestClock::new();
    let reads = Arc::new(FakeInstallations::default());
    reads.set(vec![installation(
        9001,
        ENVOY,
        &[("issues", "write"), ("contents", "admin")],
    )]);
    reads.set_repositories(9001, Some(&[REPO]));
    let cache = grants(&pool, &reads, &clock);
    let granted = cache
        .granted(REPO, &user_token())
        .await
        .expect("the grants read")
        .expect("an envoy installation covers it");
    assert_eq!(Permissions::write(["issues"]).outside(&granted), None);
    assert_eq!(
        Permissions::read(["contents"]).outside(&granted),
        Some("contents")
    );
}

#[tokio::test]
async fn a_fill_that_read_before_a_drop_stores_nothing_and_the_next_call_reads_again() {
    for _ in 0..3 {
        let (_db, pool) = database().await;
        let clock = TestClock::new();
        let reads = Arc::new(FakeInstallations::default());
        reads.set(vec![installation(9001, ENVOY, &GRANTED)]);
        reads.set_repositories(9001, Some(&[REPO]));
        *reads
            .during_list
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((pool.clone(), 9001));
        let cache = grants(&pool, &reads, &clock);
        assert!(
            cache
                .granted(REPO, &user_token())
                .await
                .expect("the grants read")
                .is_some(),
            "the fill answers from what it read"
        );
        assert_eq!(reads.calls(), 2);
        cache
            .granted(REPO, &user_token())
            .await
            .expect("the grants read");
        assert_eq!(reads.calls(), 4, "the voided fill stored nothing");
        cache
            .granted(REPO, &user_token())
            .await
            .expect("the grants read");
        assert_eq!(reads.calls(), 4, "the next fill stored");
    }
}

// The Control API reads.

/// A role reader that gives every person `admin`.
struct Admins;

impl RoleReader for Admins {
    fn read_role<'a>(
        &'a self,
        _repository: &'a str,
        _login: &'a Login,
        _user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        Box::pin(async { Ok(RepoRole::Admin) })
    }
}

/// User tokens that are always given.
struct Tokens;

impl UserTokenSource for Tokens {
    fn user_token<'a>(&'a self, _caller: &'a Caller) -> TokenRead<'a> {
        Box::pin(async { Ok(user_token()) })
    }
}

/// The token and github providers: the github one admits `zmij` by the login list.
fn providers() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([
        (
            ProviderId(TOKEN_PROVIDER.to_owned()),
            ProviderSettings {
                kind: ProviderKind::Token,
                session_limits: SessionLimits::default(),
            },
        ),
        (
            ProviderId("github".to_owned()),
            ProviderSettings {
                kind: ProviderKind::GitHub(GitHubAdmission {
                    organisations: Vec::new(),
                    logins: vec![PERSON.to_owned()],
                    role: None,
                }),
                session_limits: SessionLimits::default(),
            },
        ),
    ])
}

/// The project's admission settings, trusting the issue's owner with the approvals.
fn settings() -> AdmissionSettings {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    AdmissionSettings {
        trust: Trust::default(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ProjectActions::uniform(
            ActionTable::default()
                .with(Action::ApprovePlan, owner.clone())
                .with(Action::ApproveDesign, owner.clone())
                .with(Action::ApproveDecomposition, owner),
        ),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
    }
}

/// The project with its two code repositories.
fn project_view() -> ProjectView {
    ProjectView {
        project: ProjectId(PROJECT.to_owned()),
        tracker_locator: REPO.to_owned(),
        repositories: vec![
            (Host::Github, REPO.to_owned()),
            (Host::Github, SECOND.to_owned()),
        ],
    }
}

/// An open pull request's facts.
fn pull_facts() -> PullFacts {
    PullFacts {
        title: "A pull".to_owned(),
        head_branch: "feat/1-a".to_owned(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        state: PullState::Open,
        draft: false,
        requested_reviewers: Vec::new(),
        requested_teams: Vec::new(),
        approved_by: Vec::new(),
        changes_requested_by: Vec::new(),
        created_at: Some(at(1_000)),
        updated_at: Some(at(2_000)),
        merged_at: None,
        closed_at: None,
    }
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    clock: TestClock,
    auth: AuthServiceImpl,
    reads: Arc<FakeInstallations>,
    observe: ObserveService<MemoryItemDag, PgJobQueue>,
}

impl World {
    async fn new(act_as_user: bool) -> Self {
        let (db, pool) = database().await;
        let clock = TestClock::new();
        let roles = RepoRoleCache::new(
            pool.clone(),
            Arc::new(Admins),
            vec![REPO.to_owned(), SECOND.to_owned()],
            clock.clock(),
        );
        let login = GitHubLogin {
            users: Arc::new(
                UserTokenClient::new("http://127.0.0.1:9", "http://127.0.0.1:9", "Iv23liTest")
                    .expect("the client builds"),
            ),
            roles,
        };
        let auth = AuthServiceImpl::serving(pool.clone(), &providers(), Some(login), clock.clock());
        let reads = Arc::new(FakeInstallations::default());
        reads.set(vec![installation(9001, ENVOY, &GRANTED)]);
        reads.set_repositories(9001, Some(&[REPO, SECOND]));
        let availability = Availability::new(AvailabilityParts {
            pool: pool.clone(),
            check: auth.session_check().clone(),
            roles: auth.repo_roles().cloned(),
            tokens: Arc::new(Tokens),
            grants: Some(grants(&pool, &reads, &clock)),
            act_as_user,
            accepted: Arc::new(NoAcceptedState),
            codeowners: BTreeMap::new(),
            confirm: never_confirm(),
            git: GitHost::default(),
            admin_window: auth.admin_window(),
        });
        let dag = MemoryItemDag::new().with_project(project_view());
        seed(&dag).await;
        let admission = ProjectAdmission::default();
        admission.set(&ProjectId(PROJECT.to_owned()), settings());
        admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
        let observe = ObserveService::new(
            dag,
            PgJobQueue::new(pool.clone()),
            mintswarm_proto::job::queue::RetrySettings::default(),
            admission,
            GitHost::default(),
        )
        .with_availability(Arc::new(availability));
        Self {
            _db: db,
            pool,
            clock,
            auth,
            reads,
            observe,
        }
    }

    /// A github session of `identity`, with or without an active link, and its Bearer token.
    async fn github_session(&self, identity: &str, linked: bool) -> String {
        let token = format!("session-token-of-{identity}");
        let now = self.clock.now();
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        identities::insert(
            &tx,
            &Identity {
                id: IdentityId(identity.to_owned()),
                display_name: identity.to_owned(),
                created_at: now,
                disabled: false,
            },
        )
        .await
        .expect("the store call succeeds");
        sessions::insert(
            &tx,
            &Session {
                id: SessionId(format!("session-{identity}")),
                token_hash: TokenHash::of(token.as_bytes()),
                identity: IdentityId(identity.to_owned()),
                provider: ProviderId("github".to_owned()),
                client_kind: ClientKindName("CLIENT_KIND_WEB".to_owned()),
                host: None,
                created_at: now,
                last_seen: now,
                idle_limit: Duration::from_secs(24 * 60 * 60),
                absolute_expiry: now + Duration::from_secs(14 * 24 * 60 * 60),
                revoked_at: None,
                login_fresh_at: Some(now),
                admin_window_at: None,
                admin_purpose: None,
                admin_window_opener: None,
                admitted_at: Some(now),
                interactive: true,
                github: Some(GitHubSessionFacts {
                    user: GitHubUserId(PERSON_ID),
                    login: PERSON.to_owned(),
                    organisation: None,
                }),
            },
        )
        .await
        .expect("the store call succeeds");
        if linked {
            links::insert(
                &tx,
                &TenantId(SingleTenant::TENANT.to_owned()),
                &GitHubLink {
                    identity: IdentityId(identity.to_owned()),
                    github_user: GitHubUserId(PERSON_ID),
                    login: PERSON.to_owned(),
                    app_id: ENVOY,
                    token_ref: SecretRef(format!("github-link/{identity}")),
                    authorised_at: now,
                    state: LinkStateName("LINK_STATE_ACTIVE".to_owned()),
                },
            )
            .await
            .expect("the store call succeeds");
        }
        tx.commit().await.expect("the transaction commits");
        token
    }

    /// A token-provider session, opened through `CompleteLogin`, and its Bearer token.
    async fn token_session(&self) -> String {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: "ci".to_owned(),
                provider: ProviderId(TOKEN_PROVIDER.to_owned()),
                token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
                created_at: self.clock.now(),
                expires_at: self.clock.now() + Duration::from_secs(30 * 24 * 60 * 60),
                revoked_at: None,
            },
        )
        .await
        .expect("the store call succeeds");
        tx.commit().await.expect("the transaction commits");
        let grant = self
            .auth
            .complete_login(Request::new(CompleteLoginRequest {
                provider: TOKEN_PROVIDER.to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: "ci".to_owned(),
                credentials: Some(Credentials::Token(Secret {
                    value: CI_TOKEN.to_owned(),
                })),
            }))
            .await
            .expect("the token login opens a session")
            .into_inner()
            .session
            .expect("the login grants a session");
        grant.token.expect("the grant carries its token").value
    }

    async fn get_item(&self, token: Option<&str>, number: u64) -> pb::Item {
        self.observe
            .get_item(with_bearer(
                pb::GetItemRequest {
                    project: PROJECT.to_owned(),
                    number,
                    view: pb::ItemView::Unspecified as i32,
                },
                token,
            ))
            .await
            .expect("a GetItem answer")
            .into_inner()
    }

    async fn list_items(&self, token: Option<&str>) -> Vec<pb::Item> {
        self.observe
            .list_items(with_bearer(
                pb::ListItemsRequest {
                    project: PROJECT.to_owned(),
                    ..Default::default()
                },
                token,
            ))
            .await
            .expect("a ListItems answer")
            .into_inner()
            .items
    }

    async fn get_pull(&self, token: Option<&str>, repository: &str, number: u64) -> pb::Pull {
        let (owner, repo) = repository.split_once('/').expect("owner/name");
        self.observe
            .get_pull(with_bearer(
                pb::GetPullRequest {
                    project: PROJECT.to_owned(),
                    owner: owner.to_owned(),
                    repo: repo.to_owned(),
                    number,
                },
                token,
            ))
            .await
            .expect("a GetPull answer")
            .into_inner()
    }

    async fn list_pulls(&self, token: Option<&str>) -> Vec<pb::Pull> {
        self.observe
            .list_pulls(with_bearer(
                pb::ListPullsRequest {
                    project: PROJECT.to_owned(),
                    ..Default::default()
                },
                token,
            ))
            .await
            .expect("a ListPulls answer")
            .into_inner()
            .pulls
    }
}

/// Items 1 and 2 in the tracker repository, and a pull request in each code repository.
async fn seed(dag: &MemoryItemDag) {
    let mut tx = dag.begin().await.expect("begin");
    for issue in [1, 2] {
        let row = full_row(key(issue));
        tx.write(ItemWrite::new(row.key.clone(), RowWrite::Insert(row), None))
            .await
            .expect("an item insert");
    }
    for (repository, number) in [(REPO, 10), (SECOND, 20)] {
        let pull_key = PullKey::new(ProjectId(PROJECT.to_owned()), repository, PrNumber(number));
        tx.write_pull(PullWrite {
            key: pull_key.clone(),
            row: PullRowWrite::Insert(PullRow::new(pull_key, pull_facts(), None)),
            expected: None,
            phase_since: Mark::Now,
            ready_at: Mark::Keep,
        })
        .await
        .expect("a pull insert");
    }
    tx.commit().await.expect("commit of the seed");
}

fn with_bearer<T>(message: T, token: Option<&str>) -> Request<T> {
    let mut request = Request::new(message);
    if let Some(token) = token {
        request.metadata_mut().insert(
            "authorization",
            MetadataValue::try_from(format!("Bearer {token}")).expect("valid metadata"),
        );
    }
    request
}

/// The availability of `action` in `list`.
fn of(list: &[ActionAvailability], action: ActionKind) -> &ActionAvailability {
    list.iter()
        .find(|availability| availability.action == action as i32)
        .unwrap_or_else(|| panic!("{action:?} is listed"))
}

fn state(availability: &ActionAvailability) -> (i32, i32) {
    (availability.state, availability.reason)
}

const ACT: (i32, i32) = (
    AvailabilityState::Act as i32,
    AvailabilityReason::Unspecified as i32,
);

fn open(reason: AvailabilityReason) -> (i32, i32) {
    (AvailabilityState::OpenOnGithub as i32, reason as i32)
}

#[tokio::test]
async fn a_token_provider_session_is_hidden_for_every_action() {
    for act_as_user in [true, false] {
        let world = World::new(act_as_user).await;
        let token = world.token_session().await;
        let item = world.get_item(Some(&token), 1).await;
        assert_eq!(item.availability.len(), 8);
        for availability in &item.availability {
            assert_eq!(
                state(availability),
                (
                    AvailabilityState::Hidden as i32,
                    AvailabilityReason::NonInteractiveSession as i32
                )
            );
            assert!(availability.url.is_empty());
        }
    }
}

#[tokio::test]
async fn a_read_without_a_session_is_served_with_its_lists_empty() {
    let world = World::new(true).await;
    let item = world.get_item(None, 1).await;
    assert!(item.availability.is_empty());
    let refused = world.get_item(Some("no-such-session"), 1).await;
    assert_eq!(refused.number, 1, "a refused session still reads");
    assert!(refused.availability.is_empty());
}

#[tokio::test]
async fn the_loaded_facts_carry_the_callers_admin_window_and_the_plane_length() {
    let world = World::new(true).await;
    let length = Duration::from_secs(45 * 60);
    let auth = world.auth.clone().with_admin_window(length);
    let availability = Availability::new(AvailabilityParts::of(
        world.pool.clone(),
        &auth,
        AvailabilityRest {
            grants: None,
            act_as_user: true,
            accepted: Arc::new(NoAcceptedState),
            codeowners: BTreeMap::new(),
            confirm: never_confirm(),
            git: GitHost::default(),
        },
    ));
    let token = world.github_session("windowed", false).await;
    let opened_at = world.clock.now();
    let tx = PgTx::begin(&world.pool).await.expect("a transaction");
    let purpose = AdminPurpose("ACTION_KIND_RULESETS".to_owned());
    assert!(
        sessions::open_admin_window(
            &tx,
            &SessionId("session-windowed".to_owned()),
            AdminWindowOpener::GithubFreshSignIn,
            Some(&purpose),
            opened_at,
        )
        .await
        .expect("the window opens")
    );
    tx.commit().await.expect("the transaction commits");
    world.clock.advance(Duration::from_secs(60));

    let request = with_bearer((), Some(&token));
    let caller = availability
        .caller(request.metadata())
        .await
        .expect("the session check admits the caller");
    let facts = availability
        .facts(
            &caller,
            &ProjectId(PROJECT.to_owned()),
            REPO,
            &[ActionKind::Rulesets],
            None,
        )
        .await
        .expect("the facts load");
    assert_eq!(
        facts.admin_window,
        AdminWindowState {
            at: Some(opened_at),
            purpose: Some(purpose),
            opener: Some(AdminWindowOpener::GithubFreshSignIn),
        }
    );
    assert_eq!(facts.admin_window_length, length);
    assert_eq!(facts.now, world.clock.now());
}

#[tokio::test]
async fn an_unlinked_session_reads_every_repository_and_opens_github_for_every_write() {
    for (act_as_user, reason) in [
        (true, AvailabilityReason::NoLink),
        (false, AvailabilityReason::ActingDisabled),
    ] {
        let world = World::new(act_as_user).await;
        let token = world.github_session("unlinked", false).await;
        let items = world.list_items(Some(&token)).await;
        let mut numbers: Vec<u64> = items.iter().map(|item| item.number).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, [1, 2]);
        let item = world.get_item(Some(&token), 2).await;
        let pulls = world.list_pulls(Some(&token)).await;
        let mut repositories: Vec<&str> =
            pulls.iter().map(|pull| pull.repository.as_str()).collect();
        repositories.sort_unstable();
        assert_eq!(repositories, [REPO, SECOND]);
        let pull = world.get_pull(Some(&token), SECOND, 20).await;
        let lists = items
            .iter()
            .map(|item| &item.availability)
            .chain([&item.availability])
            .chain(pulls.iter().map(|pull| &pull.availability))
            .chain([&pull.availability]);
        for list in lists {
            assert!(!list.is_empty());
            for availability in list {
                assert_eq!(state(availability), open(reason), "{availability:?}");
                assert!(!availability.url.is_empty());
            }
        }
        assert_eq!(
            world.reads.calls(),
            0,
            "an unlinked session reads no grants"
        );
    }
}

/// Delivers `event` with `action` on installation 9001 through an ingest that awaits the drop.
async fn deliver(world: &World, delivery: &str, event: &str, action: &str) {
    let store = Arc::new(MemoryWatchLog::new());
    let (head, _watched) = watch::channel(None);
    let routes =
        ProjectRoutes::new(&[record(PROJECT, &[(REPO, "main")], REPO)]).expect("one project");
    let pool = world.pool.clone();
    let hook: InstallationChanges = Arc::new(move |installation| {
        let pool = pool.clone();
        Box::pin(async move {
            drop_installation(&pool, installation)
                .await
                .map_err(|error| error.to_string())
        })
    });
    let ingest = Ingest::new(
        store,
        Arc::new(head),
        ProjectSenders::new(Senders::new(&Trust::default(), Vec::new()), routes),
    )
    .with_installation_changes(hook);
    let body = serde_json::to_vec(&json!({
        "action": action,
        "installation": { "id": 9001, "app_id": ENVOY },
        "sender": { "login": PERSON, "type": "User" },
    }))
    .expect("serialises");
    ingest
        .ingest(delivery, event, body, SystemTime::now(), None)
        .await
        .expect("the delivery is stored");
}

#[tokio::test]
async fn an_installation_event_turns_a_removed_permission_and_a_removed_repository_into_app_permission_missing()
 {
    let world = World::new(true).await;
    let token = world.github_session("linked", true).await;
    let item = world.get_item(Some(&token), 1).await;
    assert_eq!(state(of(&item.availability, ActionKind::AddLabel)), ACT);
    assert_eq!(state(of(&item.availability, ActionKind::ApprovePlan)), ACT);
    let pull = world.get_pull(Some(&token), SECOND, 20).await;
    assert_eq!(state(of(&pull.availability, ActionKind::Review)), ACT);

    // The installation loses issues; until the event, the cached grants still answer.
    world.reads.set(vec![installation(
        9001,
        ENVOY,
        &[("pull_requests", "write"), ("metadata", "read")],
    )]);
    let item = world.get_item(Some(&token), 1).await;
    assert_eq!(state(of(&item.availability, ActionKind::AddLabel)), ACT);
    deliver(&world, "d-1", "installation", "new_permissions_accepted").await;
    let item = world.get_item(Some(&token), 1).await;
    let add_label = of(&item.availability, ActionKind::AddLabel);
    assert_eq!(
        state(add_label),
        open(AvailabilityReason::AppPermissionMissing)
    );
    assert_eq!(add_label.url, "https://github.com/o/r/issues/1");

    // The second repository leaves the installation.
    world.reads.set(vec![installation(9001, ENVOY, &GRANTED)]);
    world.reads.set_repositories(9001, Some(&[REPO]));
    deliver(&world, "d-2", "installation_repositories", "removed").await;
    let pull = world.get_pull(Some(&token), SECOND, 20).await;
    for availability in &pull.availability {
        let expected = if availability.action == ActionKind::Merge as i32 {
            open(AvailabilityReason::NotTrusted)
        } else {
            open(AvailabilityReason::AppPermissionMissing)
        };
        assert_eq!(state(availability), expected, "{availability:?}");
    }
    let pull = world.get_pull(Some(&token), REPO, 10).await;
    assert_eq!(state(of(&pull.availability, ActionKind::Review)), ACT);
}
