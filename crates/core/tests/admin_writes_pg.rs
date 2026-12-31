//! The admin path of a person's GitHub writes against Postgres, a scripted local GitHub and fake
//! user tokens, role reads and installation reads: an unlinked caller refused with `no_link` and
//! the row's settings URL for each endpoint admin row, with nothing recorded or sent; a window
//! opened by a host confirmation or an OIDC fresh sign-in answering `confirm`, through the
//! plane's confirm hook and through the window step alike, with nothing recorded or sent; a
//! write inside a window a GitHub fresh sign-in opened sent with the user token, recorded `done`
//! and resetting `admin_window_at` to its time; a GitHub 403 inside such a window recorded
//! `refused` with the window still reset; and a window that closed after the caller's session
//! was read answering `confirm` from the window step. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{GitHubAdmission, ProviderKind, ProviderSettings, Trust, TrustPermission};
use mintswarm_core::admin_window::{self, ENDPOINT_ADMIN_ROWS};
use mintswarm_core::auth_service::repo_roles::{RepoRoleCache, RoleRead, RoleReader};
use mintswarm_core::auth_service::{AuthServiceImpl, Caller, GitHubLogin};
use mintswarm_core::auth_store::{actions, identities, links, sessions};
use mintswarm_core::availability::grants::{AppGrants, InstallationRead, InstallationReads};
use mintswarm_core::availability::load::{
    Availability, AvailabilityParts, TokenRead, UserTokenSource,
};
use mintswarm_core::availability::ownership::NoAcceptedState;
use mintswarm_core::availability::{ConfirmHook, Target, decide, never_confirm};
use mintswarm_core::ext::{PgTx, SingleTenant, TenantId};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::tracker::github::{AdminWrite, UserWrites};
use mintswarm_core::user_writes::{ACTION_REFUSED, AdminWriteRequest, AdminWritten, UserWritePath};
use mintswarm_core::watch::{AdmissionSettings, ProjectActions, ProjectAdmission};
use mintswarm_domain::auth::{
    ActionOutcome, ActionRecord, AdminWindowOpener, ClientKindName, DEFAULT_ADMIN_WINDOW,
    GitHubLink, GitHubSessionFacts, Identity, LinkStateName, SecretRef, Session, TokenHash,
};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{
    ActionId, GitHubUserId, IdentityId, ProjectId, ProviderId, RevId, SessionId,
};
use mintswarm_domain::tracker::{Kinds, Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{
    BranchProtection, Conditions, Enforcement, IssueTypeCreate, ReadError, RefNameCondition,
    RepositorySettings, Rule, Ruleset, RulesetTarget, Token, UserInstallation,
};
use mintswarm_proto::auth::v1::{ActionKind, ActionRefusal, AvailabilityReason, AvailabilityState};
use prost::{Message, Name};
use tokio_postgres::NoTls;
use tonic::{Code, Status};
use tonic_types::StatusExt;

/// The envoy's App id.
const ENVOY: u64 = 3003;
const PROJECT: &str = "p";
const REPO: &str = "acme/widgets";
/// The person's GitHub login and id.
const PERSON: &str = "octocat";
const PERSON_ID: i64 = 583_231;
const IDENTITY: &str = "identity-octocat";
const SESSION: &str = "session-octocat";
const USER_TOKEN: &str = "ghu_us3rT0kenV4lue";
/// 2026-11-26T12:00:00Z, the clock of the GitHub clients' limiters.
const NOW: u64 = 1_795_694_400;
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by integration"}"#;
const PROTECTED: &str =
    r#"{"url": "https://api.github.com/repos/acme/widgets/branches/main/protection"}"#;
const RULESET_MADE: &str = r#"{
  "id": 42, "name": "mintswarm-memories", "target": "branch", "source_type": "Repository",
  "source": "acme/widgets", "enforcement": "active", "bypass_actors": [],
  "conditions": {"ref_name": {"include": ["refs/heads/mintswarm-memories"], "exclude": []}},
  "rules": [{"type": "deletion"}]
}"#;
const UPDATED: &str = r#"{"id": 1296269, "full_name": "acme/widgets"}"#;
const TYPE_MADE: &str = r#"{"id": 410, "name": "Decision", "is_enabled": true}"#;
const FIELD_MADE: &str = r#"{"id": 101, "name": "Effort", "data_type": "text"}"#;

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

/// The time the window opens at.
fn t0() -> SystemTime {
    at(1_800_000_000)
}

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(t0())))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) += by;
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clock(&self) -> mintswarm_core::auth_service::Clock {
        let inner = Arc::clone(&self.0);
        Arc::new(move || *inner.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Role reads that give the repository's admin role.
struct Roles;

impl RoleReader for Roles {
    fn read_role<'a>(
        &'a self,
        _repository: &'a str,
        _login: &'a Login,
        _user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        Box::pin(async { Ok(RepoRole::Admin) })
    }
}

/// The envoy's one installation, covering the repository with the admin rows' permissions.
struct Installations;

impl InstallationReads for Installations {
    fn list<'a>(&'a self, _token: &'a Token) -> InstallationRead<'a, Vec<UserInstallation>> {
        Box::pin(async move {
            Ok(vec![UserInstallation {
                id: 9001,
                app_id: ENVOY,
                permissions: [
                    ("administration", "write"),
                    ("metadata", "read"),
                    ("issue_types", "write"),
                    ("issue_fields", "write"),
                ]
                .iter()
                .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
                .collect(),
                suspended: false,
            }])
        })
    }

    fn repositories<'a>(
        &'a self,
        _token: &'a Token,
        _id: u64,
    ) -> InstallationRead<'a, Vec<String>> {
        Box::pin(async move { Ok::<_, ReadError>(vec![REPO.to_owned()]) })
    }
}

/// User tokens that are always given: the link's fresh user token.
struct Tokens;

impl UserTokenSource for Tokens {
    fn user_token<'a>(&'a self, _caller: &'a Caller) -> TokenRead<'a> {
        Box::pin(async { Ok(Token::new(USER_TOKEN.to_owned(), u64::MAX)) })
    }
}

fn providers() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([(
        ProviderId("github".to_owned()),
        ProviderSettings {
            kind: ProviderKind::GitHub(GitHubAdmission {
                organisations: Vec::new(),
                logins: vec![PERSON.to_owned()],
                role: None,
            }),
            session_limits: Default::default(),
        },
    )])
}

fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust::default(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        short_title: None,
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId(HEAD.to_owned()),
        definitions_commit: RevId(HEAD.to_owned()),
    }
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    clock: TestClock,
    github: Responder,
    caller: Caller,
    availability: Arc<Availability>,
    path: UserWritePath,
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

impl World {
    /// A linked caller under the plane's confirm hook.
    async fn new() -> Self {
        Self::with(true, admin_window::confirm_hook()).await
    }

    async fn with(linked: bool, confirm: ConfirmHook) -> Self {
        let (db, pool) = database().await;
        let clock = TestClock::new();
        let roles = RepoRoleCache::new(
            pool.clone(),
            Arc::new(Roles),
            vec![REPO.to_owned()],
            clock.clock(),
        );
        let login = GitHubLogin {
            users: Arc::new(
                mintswarm_github::UserTokenClient::new(
                    "http://127.0.0.1:9",
                    "http://127.0.0.1:9",
                    "Iv23liTest",
                )
                .expect("the client builds"),
            ),
            roles,
        };
        let auth = AuthServiceImpl::serving(pool.clone(), &providers(), Some(login), clock.clock());
        let grants = AppGrants::new(pool.clone(), Arc::new(Installations), ENVOY, clock.clock());
        let availability = Arc::new(Availability::new(AvailabilityParts {
            pool: pool.clone(),
            check: auth.session_check().clone(),
            roles: auth.repo_roles().cloned(),
            tokens: Arc::new(Tokens),
            grants: Some(grants.clone()),
            act_as_user: true,
            accepted: Arc::new(NoAcceptedState),
            codeowners: BTreeMap::new(),
            confirm,
            git: GitHost::default(),
            admin_window: auth.admin_window(),
        }));
        let admission = ProjectAdmission::default();
        admission.set(&ProjectId(PROJECT.to_owned()), settings());
        admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
        let github = Responder::start().await;
        let path = UserWritePath::new(
            pool.clone(),
            Arc::clone(&availability),
            Arc::new(Tokens),
            Some(grants),
            admission,
            UserWrites::new(&github.base, mintswarm_github::Clock::from_fn(|| NOW)),
            clock.clock(),
        );
        let caller = stored_caller(&pool, clock.now(), linked).await;
        Self {
            _db: db,
            pool,
            clock,
            github,
            caller,
            availability,
            path,
        }
    }

    /// Opens the caller's admin window at `at` by `opener`, for every purpose, in the store and
    /// in the caller's session as the session check would read it.
    async fn open_window(&mut self, opener: AdminWindowOpener, at: SystemTime) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        assert!(
            sessions::open_admin_window(&tx, &self.caller.session.id, opener, None, at)
                .await
                .expect("the window opens")
        );
        tx.commit().await.expect("the transaction commits");
        self.caller.session.admin_window_at = Some(at);
        self.caller.session.admin_window_opener = Some(opener);
        self.caller.session.admin_purpose = None;
    }

    /// Sets the stored `admin_window_at` to `at`, leaving the caller's session as it was read.
    async fn move_stored_window(&self, at: SystemTime) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        assert!(
            sessions::set_admin_window_at(&tx, &self.caller.session.id, at)
                .await
                .expect("the window moves")
        );
        tx.commit().await.expect("the transaction commits");
    }

    async fn admin_write(&self, write: AdminWrite) -> Result<AdminWritten, Status> {
        self.path
            .admin_write(
                &self.caller,
                AdminWriteRequest {
                    project: ProjectId(PROJECT.to_owned()),
                    repository: REPO.to_owned(),
                    write,
                },
            )
            .await
    }

    /// The stored session's `admin_window_at`.
    async fn window_at(&self) -> Option<SystemTime> {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        let session = sessions::find(&tx, &SessionId(SESSION.to_owned()))
            .await
            .expect("the session reads")
            .expect("the session is stored");
        tx.rollback().await.expect("the transaction rolls back");
        session.admin_window_at
    }

    async fn records(&self) -> i64 {
        let client = self.pool.get().await.expect("a connection");
        client
            .query_one("SELECT count(*) FROM mintswarm.user_actions", &[])
            .await
            .expect("the count reads")
            .get(0)
    }

    async fn record(&self, action: &ActionId) -> ActionRecord {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        let record = actions::find(&tx, action)
            .await
            .expect("the record reads")
            .expect("the record is stored");
        tx.rollback().await.expect("the transaction rolls back");
        record
    }

    /// The one record there is.
    async fn only_record(&self) -> ActionRecord {
        let client = self.pool.get().await.expect("a connection");
        let rows = client
            .query("SELECT id FROM mintswarm.user_actions", &[])
            .await
            .expect("the records read");
        assert_eq!(rows.len(), 1);
        self.record(&ActionId(rows[0].get(0))).await
    }

    fn sent(&self) -> Vec<Request> {
        self.github.requests()
    }
}

/// The identity, its interactive github session with no admin window, and, when `linked`, its
/// active link, stored; and the caller.
async fn stored_caller(pool: &Pool, now: SystemTime, linked: bool) -> Caller {
    let identity = Identity {
        id: IdentityId(IDENTITY.to_owned()),
        display_name: PERSON.to_owned(),
        created_at: now,
        disabled: false,
    };
    let session = Session {
        id: SessionId(SESSION.to_owned()),
        token_hash: TokenHash::of(b"session-token-of-octocat"),
        identity: identity.id.clone(),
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
    };
    let tx = PgTx::begin(pool).await.expect("a transaction");
    identities::insert(&tx, &identity)
        .await
        .expect("the identity is stored");
    sessions::insert(&tx, &session)
        .await
        .expect("the session is stored");
    if linked {
        links::insert(
            &tx,
            &TenantId(SingleTenant::TENANT.to_owned()),
            &GitHubLink {
                identity: identity.id.clone(),
                github_user: GitHubUserId(PERSON_ID),
                login: PERSON.to_owned(),
                app_id: ENVOY,
                token_ref: SecretRef(format!("github-link/{IDENTITY}")),
                authorised_at: now,
                state: LinkStateName("LINK_STATE_ACTIVE".to_owned()),
            },
        )
        .await
        .expect("the link is stored");
    }
    tx.commit().await.expect("the transaction commits");
    Caller { session, identity }
}

fn ruleset() -> Ruleset {
    Ruleset {
        name: "mintswarm-memories".to_owned(),
        target: RulesetTarget::Branch,
        enforcement: Enforcement::Active,
        conditions: Conditions {
            ref_name: RefNameCondition {
                include: vec!["refs/heads/mintswarm-memories".to_owned()],
                exclude: Vec::new(),
            },
        },
        rules: vec![Rule::Deletion],
        bypass_actors: Vec::new(),
    }
}

/// One admin write of each endpoint admin row, in [`ENDPOINT_ADMIN_ROWS`]' order, with the
/// request each sends, GitHub's reply to it and the object id it gives.
fn every_write() -> [(AdminWrite, &'static str, &'static str, Option<&'static str>); 5] {
    [
        (
            AdminWrite::BranchProtection {
                branch: BranchName("main".to_owned()),
                protection: BranchProtection {
                    enforce_admins: Some(true),
                    ..BranchProtection::default()
                },
            },
            "PUT /repos/acme/widgets/branches/main/protection",
            PROTECTED,
            None,
        ),
        (
            AdminWrite::Rulesets { ruleset: ruleset() },
            "POST /repos/acme/widgets/rulesets",
            RULESET_MADE,
            Some("42"),
        ),
        (
            AdminWrite::RepositorySettings {
                settings: RepositorySettings {
                    allow_squash_merge: Some(true),
                    ..RepositorySettings::default()
                },
            },
            "PATCH /repos/acme/widgets",
            UPDATED,
            None,
        ),
        (
            AdminWrite::IssueTypes {
                issue_type: IssueTypeCreate {
                    name: "Decision".to_owned(),
                    description: None,
                    color: None,
                    is_enabled: true,
                },
            },
            "POST /orgs/acme/issue-types",
            TYPE_MADE,
            Some("410"),
        ),
        (
            AdminWrite::IssueFields {
                name: "Effort".to_owned(),
                options: None,
            },
            "POST /orgs/acme/issue-fields",
            FIELD_MADE,
            None,
        ),
    ]
}

/// The `ActionRefusal` of a `PERMISSION_DENIED` with an `ErrorInfo` of `ACTION_REFUSED`.
fn action_refusal(status: &Status) -> ActionRefusal {
    assert_eq!(status.code(), Code::PermissionDenied, "{status:?}");
    let info = status
        .get_details_error_info()
        .expect("the status carries an ErrorInfo");
    assert_eq!(info.reason, ACTION_REFUSED);
    let details = tonic_types::pb::Status::decode(status.details()).expect("the details decode");
    let refusal = details
        .details
        .iter()
        .find(|any| any.type_url.ends_with(&ActionRefusal::full_name()))
        .expect("the status carries an ActionRefusal");
    ActionRefusal::decode(refusal.value.as_slice()).expect("the ActionRefusal decodes")
}

/// The settings page each endpoint admin row falls back to.
fn settings_url(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::BranchProtection => "https://github.com/acme/widgets/settings/branches",
        ActionKind::Rulesets => "https://github.com/acme/widgets/settings/rules",
        ActionKind::RepositorySettings => "https://github.com/acme/widgets/settings",
        ActionKind::IssueTypes | ActionKind::IssueFields => {
            "https://github.com/organizations/acme/settings"
        }
        other => panic!("not an endpoint admin row: {other:?}"),
    }
}

#[tokio::test]
async fn an_unlinked_caller_gets_the_settings_url_for_each_row_and_nothing_is_sent() {
    assert_eq!(
        every_write().map(|(write, _, _, _)| write.kind()),
        ENDPOINT_ADMIN_ROWS
    );
    let mut world = World::with(false, admin_window::confirm_hook()).await;
    world
        .open_window(AdminWindowOpener::GithubFreshSignIn, t0())
        .await;
    world.clock.advance(Duration::from_secs(60));
    for (write, _, _, _) in every_write() {
        let kind = write.kind();
        let status = world.admin_write(write).await.unwrap_err();
        let refusal = action_refusal(&status);
        assert_eq!(refusal.action, kind as i32);
        assert_eq!(
            refusal.reason,
            AvailabilityReason::NoLink as i32,
            "{kind:?}"
        );
        assert_eq!(refusal.url, settings_url(kind));
    }
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
    assert_eq!(world.window_at().await, Some(t0()));
}

#[tokio::test]
async fn a_host_confirmation_or_oidc_window_confirms_through_the_hook_and_sends_nothing() {
    for opener in [
        AdminWindowOpener::HostConfirmation,
        AdminWindowOpener::OidcFreshSignIn,
    ] {
        let mut world = World::new().await;
        world.open_window(opener, t0()).await;
        world.clock.advance(Duration::from_secs(60));
        for (write, _, _, _) in every_write() {
            let kind = write.kind();
            assert!(
                matches!(world.admin_write(write).await, Ok(AdminWritten::Confirm)),
                "{kind:?} under {opener:?}"
            );
        }
        assert_eq!(world.records().await, 0);
        assert!(world.sent().is_empty());
        assert_eq!(world.window_at().await, Some(t0()));
    }
}

#[tokio::test]
async fn a_host_confirmation_or_oidc_window_confirms_through_the_window_step_and_sends_nothing() {
    for opener in [
        AdminWindowOpener::HostConfirmation,
        AdminWindowOpener::OidcFreshSignIn,
    ] {
        let mut world = World::with(true, never_confirm()).await;
        world.open_window(opener, t0()).await;
        world.clock.advance(Duration::from_secs(60));
        for (write, _, _, _) in every_write() {
            let kind = write.kind();
            assert!(
                matches!(world.admin_write(write).await, Ok(AdminWritten::Confirm)),
                "{kind:?} under {opener:?}"
            );
        }
        assert_eq!(world.records().await, 0);
        assert!(world.sent().is_empty());
        assert_eq!(world.window_at().await, Some(t0()));
    }
}

#[tokio::test]
async fn a_write_in_a_github_fresh_sign_in_window_is_sent_recorded_and_resets_the_window() {
    let mut world = World::new().await;
    world
        .open_window(AdminWindowOpener::GithubFreshSignIn, t0())
        .await;
    for (write, sent, reply, id) in every_write() {
        let kind = write.kind();
        world.clock.advance(Duration::from_secs(10 * 60));
        let t1 = world.clock.now();
        world.github.reply(200, reply);
        let before = world.sent().len();
        let AdminWritten::Done(written) = world.admin_write(write).await.unwrap() else {
            panic!("{kind:?} was not made");
        };
        assert_eq!(written.object_id.as_deref(), id, "{kind:?}");
        let requests = world.sent();
        let new = &requests[before..];
        assert_eq!(new.len(), 1, "{kind:?}");
        assert_eq!(format!("{} {}", new[0].method, new[0].path), sent);
        assert_eq!(
            new[0].header("authorization"),
            Some(format!("Bearer {USER_TOKEN}").as_str())
        );
        let record = world.record(&written.action).await;
        assert_eq!(record.outcome, ActionOutcome::Done, "{kind:?}");
        assert_eq!(record.action_kind.0, kind.as_str_name());
        assert_eq!(record.target.0, REPO);
        assert_eq!(record.github_object_id.as_deref(), id);
        assert_eq!(record.requested_at, t1);
        assert_eq!(world.window_at().await, Some(t1), "{kind:?}");
    }
    assert!(
        world
            .sent()
            .iter()
            .all(|request| !request.path.starts_with("/app/installations/"))
    );
}

#[tokio::test]
async fn a_github_403_in_the_window_is_refused_and_the_window_is_still_reset() {
    let mut world = World::new().await;
    world
        .open_window(AdminWindowOpener::GithubFreshSignIn, t0())
        .await;
    world.clock.advance(Duration::from_secs(5 * 60));
    let t1 = world.clock.now();
    world.github.reply(403, FORBIDDEN);
    let (write, _, _, _) = every_write().into_iter().next().unwrap();
    let status = world.admin_write(write).await.unwrap_err();
    let refusal = action_refusal(&status);
    assert_eq!(refusal.reason, AvailabilityReason::GithubRefused as i32);
    assert_eq!(refusal.url, settings_url(ActionKind::BranchProtection));
    assert_eq!(world.sent().len(), 1);
    let record = world.only_record().await;
    assert_eq!(record.outcome, ActionOutcome::Refused);
    assert_eq!(record.requested_at, t1);
    assert_eq!(world.window_at().await, Some(t1));
}

#[tokio::test]
async fn a_window_that_closed_after_the_session_was_read_confirms_and_sends_nothing() {
    let mut world = World::new().await;
    world
        .open_window(AdminWindowOpener::GithubFreshSignIn, t0())
        .await;
    world.clock.advance(Duration::from_secs(60));
    let closed = t0() - DEFAULT_ADMIN_WINDOW - Duration::from_secs(1);
    world.move_stored_window(closed).await;
    for (write, _, _, _) in every_write() {
        let kind = write.kind();
        let facts = world
            .availability
            .facts(
                &world.caller,
                &ProjectId(PROJECT.to_owned()),
                REPO,
                &[kind],
                None,
            )
            .await
            .expect("the facts read");
        let target = Target::Repository {
            repository: REPO.to_owned(),
        };
        assert_eq!(
            decide(&facts, kind, &target).expect("decided").state,
            AvailabilityState::Act as i32,
            "{kind:?}"
        );
        assert!(
            matches!(world.admin_write(write).await, Ok(AdminWritten::Confirm)),
            "{kind:?}"
        );
    }
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
    assert_eq!(world.window_at().await, Some(closed));
}

#[tokio::test]
async fn a_repository_that_is_not_owner_and_name_is_refused_before_anything() {
    let world = World::new().await;
    for repository in ["widgets", "acme/", "/widgets", "acme/widgets/more"] {
        let status = world
            .path
            .admin_write(
                &world.caller,
                AdminWriteRequest {
                    project: ProjectId(PROJECT.to_owned()),
                    repository: repository.to_owned(),
                    write: every_write().into_iter().next().unwrap().0,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(status.code(), Code::InvalidArgument, "{repository}");
    }
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
}
