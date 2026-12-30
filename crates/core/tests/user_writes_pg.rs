//! The write path of a person's GitHub writes against Postgres, a scripted local GitHub and
//! fake user tokens, role reads and installation reads: a write the plane's availability does not
//! allow refused with its `ActionRefusal` and nothing recorded or sent; a successful write
//! recorded `done` with its object id and sent with the user token; GitHub's 403 and 404 recorded
//! `refused`, answering the fallback URL and dropping the cached role, with or without the
//! envoy's grants cache and when its drop fails, and the grants; a 401 breaking the link with
//! one `availability.link_changed`; a rate limit answering `UNAVAILABLE` with its retry delay and
//! never retried; an approval writing no decision and planning no job; and a mismatched target
//! refused before anything. No real credential or network is used.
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
use mintswarm_core::auth_store::{actions, identities, links, repo_roles, sessions};
use mintswarm_core::availability::grants::{AppGrants, InstallationRead, InstallationReads};
use mintswarm_core::availability::load::{
    Availability, AvailabilityParts, TokenRead, UserTokenSource,
};
use mintswarm_core::availability::ownership::NoAcceptedState;
use mintswarm_core::availability::{Target, never_confirm, urls};
use mintswarm_core::ext::{PgTx, SingleTenant, TenantId};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::tracker::github::{UserWrite, UserWrites};
use mintswarm_core::user_writes::{ACTION_REFUSED, UserWritePath, UserWriteRequest};
use mintswarm_core::watch::{
    AdmissionSettings, LINK_CHANGED_KIND, ProjectActions, ProjectAdmission,
};
use mintswarm_domain::auth::{
    ActionOutcome, ActionRecord, ClientKindName, GitHubLink, GitHubSessionFacts, Identity,
    LinkStateName, SecretRef, Session, TokenHash,
};
use mintswarm_domain::field::{FieldRef, FieldSource};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProjectId, ProviderId, RevId, SessionId};
use mintswarm_domain::tracker::{Kinds, Login, RepoRole};
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes;
use mintswarm_github::{ReadError, ReviewEvent, Token, UserInstallation};
use mintswarm_proto::auth::v1::{ActionKind, ActionRefusal, AvailabilityReason};
use mintswarm_rules::approver::IssueOwner;
use prost::{Message, Name};
use tokio_postgres::NoTls;
use tonic::{Code, Status};
use tonic_types::StatusExt;

/// The envoy's App id.
const ENVOY: u64 = 3003;
const PROJECT: &str = "p";
const REPO: &str = "acme/widgets";
const ISSUE: u64 = 7;
const PULL: u64 = 40;
const COMMENT_ID: u64 = 7_202_074_597;
/// The linked person's GitHub login and id.
const PERSON: &str = "octocat";
const PERSON_ID: i64 = 583_231;
const IDENTITY: &str = "identity-octocat";
const USER_TOKEN: &str = "ghu_us3rT0kenV4lue";
/// 2026-11-26T12:00:00Z, the clock of the GitHub clients' probes.
const NOW: u64 = 1_795_694_400;
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const POSTED: &str = r#"{
  "id": 9201, "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9201",
  "user": {"login": "octocat", "id": 583231, "type": "User"},
  "body": "Approved.",
  "created_at": "2026-11-26T12:00:02Z", "updated_at": "2026-11-26T12:00:02Z"
}"#;
const REVIEWED: &str = r#"{
  "id": 3301, "user": {"login": "octocat", "id": 583231, "type": "User"},
  "body": "Reviewed.", "state": "COMMENTED", "submitted_at": "2026-11-26T12:00:03Z",
  "commit_id": "0123456789abcdef0123456789abcdef01234567",
  "html_url": "https://github.com/acme/widgets/pull/40#pullrequestreview-3301"
}"#;
const LABELS: &str = r#"[{"id": 11, "name": "mintswarm"}]"#;
const NOT_FOUND: &str = r#"{"message":"Not Found"}"#;
const UNAUTHORISED: &str = r#"{"message":"Bad credentials"}"#;
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by personal access token"}"#;
const VALUES_PATH: &str = "/repos/acme/widgets/issues/7/issue-field-values";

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

/// Role reads that give the role the test sets.
struct Roles(Arc<Mutex<RepoRole>>);

impl RoleReader for Roles {
    fn read_role<'a>(
        &'a self,
        _repository: &'a str,
        _login: &'a Login,
        _user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        let role = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Box::pin(async move { Ok(role) })
    }
}

/// The envoy's one installation, covering the repository with issues and pull requests write.
struct Installations;

impl InstallationReads for Installations {
    fn list<'a>(&'a self, _token: &'a Token) -> InstallationRead<'a, Vec<UserInstallation>> {
        Box::pin(async move {
            Ok(vec![UserInstallation {
                id: 9001,
                app_id: ENVOY,
                permissions: [
                    ("issues", "write"),
                    ("pull_requests", "write"),
                    ("metadata", "read"),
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

/// The project's settings: each approval counts the issue's owner.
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
        settings_commit: RevId(HEAD.to_owned()),
        definitions_commit: RevId(HEAD.to_owned()),
    }
}

/// Which envoy grants cache the write path is given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathGrants {
    /// The one availability reads.
    Served,
    /// None: the plane serves no `apps.sign-in` to the path.
    Absent,
    /// One over a database that never answers, so its drop fails.
    Failing,
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    clock: TestClock,
    role: Arc<Mutex<RepoRole>>,
    github: Responder,
    caller: Caller,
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

/// A pool on a port nothing listens on: every transaction fails to begin.
fn unreachable_pool() -> Pool {
    let mut config = tokio_postgres::Config::new();
    config
        .host("127.0.0.1")
        .port(9)
        .user("nobody")
        .dbname("nothing")
        .connect_timeout(Duration::from_millis(200));
    Pool::builder(Manager::new(config, NoTls))
        .max_size(1)
        .wait_timeout(Some(Duration::from_millis(500)))
        .create_timeout(Some(Duration::from_millis(500)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

impl World {
    async fn new(act_as_user: bool) -> Self {
        Self::with(act_as_user, PathGrants::Served).await
    }

    async fn with(act_as_user: bool, path_grants: PathGrants) -> Self {
        let (db, pool) = database().await;
        let clock = TestClock::new();
        let role = Arc::new(Mutex::new(RepoRole::Write));
        let roles = RepoRoleCache::new(
            pool.clone(),
            Arc::new(Roles(Arc::clone(&role))),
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
        let availability = Availability::new(AvailabilityParts {
            pool: pool.clone(),
            check: auth.session_check().clone(),
            roles: auth.repo_roles().cloned(),
            tokens: Arc::new(Tokens),
            grants: Some(grants.clone()),
            act_as_user,
            accepted: Arc::new(NoAcceptedState),
            codeowners: BTreeMap::new(),
            confirm: never_confirm(),
            git: GitHost::default(),
            admin_window: auth.admin_window(),
        });
        let admission = ProjectAdmission::default();
        admission.set(&ProjectId(PROJECT.to_owned()), settings());
        admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
        let github = Responder::start().await;
        let path_grants = match path_grants {
            PathGrants::Served => Some(grants),
            PathGrants::Absent => None,
            PathGrants::Failing => Some(AppGrants::new(
                unreachable_pool(),
                Arc::new(Installations),
                ENVOY,
                clock.clock(),
            )),
        };
        let path = UserWritePath::new(
            pool.clone(),
            Arc::new(availability),
            Arc::new(Tokens),
            path_grants,
            admission,
            UserWrites::new(&github.base, mintswarm_github::Clock::from_fn(|| NOW)),
            clock.clock(),
        );
        let caller = linked_caller(&pool, clock.now()).await;
        Self {
            _db: db,
            pool,
            clock,
            role,
            github,
            caller,
            path,
        }
    }

    async fn write(&self, target: Target, write: UserWrite) -> Result<Written, Status> {
        self.path
            .write(
                &self.caller,
                UserWriteRequest {
                    project: ProjectId(PROJECT.to_owned()),
                    target,
                    write,
                },
            )
            .await
            .map(|written| Written {
                action: written.action.0,
                object_id: written.object_id,
            })
    }

    async fn query_count(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> i64 {
        let client = self.pool.get().await.expect("a connection");
        client
            .query_one(sql, params)
            .await
            .expect("the count reads")
            .get(0)
    }

    async fn records(&self) -> i64 {
        self.query_count("SELECT count(*) FROM mintswarm.user_actions", &[])
            .await
    }

    async fn outcome(&self, action: &str) -> (ActionOutcome, Option<String>) {
        let record = self.record(action).await;
        (record.outcome, record.github_object_id)
    }

    async fn record(&self, action: &str) -> ActionRecord {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        let record = actions::find(&tx, &mintswarm_domain::ids::ActionId(action.to_owned()))
            .await
            .expect("the record reads")
            .expect("the record is stored");
        tx.rollback().await.expect("the transaction rolls back");
        record
    }

    /// The outcome of the one record there is.
    async fn only_outcome(&self) -> ActionOutcome {
        let client = self.pool.get().await.expect("a connection");
        let rows = client
            .query("SELECT outcome FROM mintswarm.user_actions", &[])
            .await
            .expect("the records read");
        assert_eq!(rows.len(), 1);
        match rows[0].get::<_, String>(0).as_str() {
            "started" => ActionOutcome::Started,
            "done" => ActionOutcome::Done,
            "refused" => ActionOutcome::Refused,
            "failed" => ActionOutcome::Failed,
            other => panic!("not an outcome: {other}"),
        }
    }

    async fn role_rows(&self) -> i64 {
        self.query_count(
            "SELECT count(*) FROM mintswarm.repo_roles WHERE repository = $1 AND github_user = $2",
            &[&REPO, &PERSON_ID],
        )
        .await
    }

    async fn grant_rows(&self) -> i64 {
        self.query_count(
            "SELECT count(*) FROM mintswarm.app_grant_repositories WHERE repository = $1",
            &[&REPO],
        )
        .await
    }

    async fn link_state(&self) -> String {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        let link = links::find(&tx, &IdentityId(IDENTITY.to_owned()))
            .await
            .expect("the link reads")
            .expect("the link is stored");
        tx.rollback().await.expect("the transaction rolls back");
        link.state.0
    }

    async fn link_events(&self) -> i64 {
        self.query_count(
            "SELECT count(*) FROM mintswarm.watch_log WHERE kind = $1",
            &[&LINK_CHANGED_KIND],
        )
        .await
    }

    async fn jobs(&self) -> i64 {
        self.query_count("SELECT count(*) FROM mintswarm.jobs", &[])
            .await
    }

    /// Stores the person's role on the repository, fresh, so availability reads it from the
    /// cache, and checks it is there.
    async fn seed_role(&self) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        repo_roles::upsert(
            &tx,
            REPO,
            &GitHubUserId(PERSON_ID),
            RepoRole::Write,
            self.clock.now(),
        )
        .await
        .expect("the role is stored");
        tx.commit().await.expect("the transaction commits");
        assert_eq!(self.role_rows().await, 1);
    }

    fn sent(&self) -> Vec<Request> {
        self.github.requests()
    }
}

/// What a write gave, with its action id as text.
#[derive(Debug)]
struct Written {
    action: String,
    object_id: Option<String>,
}

/// The identity, its interactive github session and its active link, stored; and the caller.
async fn linked_caller(pool: &Pool, now: SystemTime) -> Caller {
    let identity = Identity {
        id: IdentityId(IDENTITY.to_owned()),
        display_name: PERSON.to_owned(),
        created_at: now,
        disabled: false,
    };
    let session = Session {
        id: SessionId("session-octocat".to_owned()),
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
    tx.commit().await.expect("the transaction commits");
    Caller { session, identity }
}

fn item(owner: Option<IssueOwner>) -> Target {
    Target::Item {
        repository: REPO.to_owned(),
        number: ISSUE,
        owner,
    }
}

/// Issue 7, owned by the linked person.
fn own_item() -> Target {
    item(Some(IssueOwner::Person(Login(PERSON.to_owned()))))
}

fn pull() -> Target {
    Target::Pull {
        repository: REPO.to_owned(),
        number: PULL,
    }
}

fn comment_target() -> Target {
    Target::Comment {
        repository: REPO.to_owned(),
        number: ISSUE,
        comment: COMMENT_ID,
    }
}

fn comment() -> UserWrite {
    UserWrite::Comment {
        body: "Approved.".to_owned(),
    }
}

fn set_effort() -> UserWrite {
    UserWrite::SetField {
        field: FieldRef {
            source: FieldSource::Field {
                name: "Effort".into(),
            },
            options: ["S", "M", "L"].map(String::from).to_vec(),
        },
        option: Some("L".to_owned()),
    }
}

fn fallback(kind: ActionKind, target: &Target) -> String {
    urls::fallback_url(&GitHost::default(), kind, target)
}

/// The `ActionRefusal` of a `PERMISSION_DENIED` with an `ErrorInfo` of `ACTION_REFUSED`.
fn action_refusal(status: &Status) -> ActionRefusal {
    assert_eq!(status.code(), Code::PermissionDenied, "{status:?}");
    let info = status
        .get_details_error_info()
        .expect("the status carries an ErrorInfo");
    assert_eq!(info.reason, ACTION_REFUSED);
    assert_eq!(info.domain, "mintswarm.dev");
    let details = tonic_types::pb::Status::decode(status.details()).expect("the details decode");
    let refusal = details
        .details
        .iter()
        .find(|any| any.type_url.ends_with(&ActionRefusal::full_name()))
        .expect("the status carries an ActionRefusal");
    ActionRefusal::decode(refusal.value.as_slice()).expect("the ActionRefusal decodes")
}

fn assert_refused_as(
    status: &Status,
    kind: ActionKind,
    reason: AvailabilityReason,
    target: &Target,
) {
    let refusal = action_refusal(status);
    assert_eq!(refusal.action, kind as i32);
    assert_eq!(refusal.reason, reason as i32, "{refusal:?}");
    assert_eq!(refusal.url, fallback(kind, target));
}

fn assert_user_token(requests: &[Request]) {
    assert!(!requests.is_empty());
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {USER_TOKEN}").as_str()),
            "{} {}",
            request.method,
            request.path
        );
    }
}

fn posts(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "POST")
        .collect()
}

#[tokio::test]
async fn refused_when_acting_disabled() {
    let world = World::new(false).await;
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_refused_as(
        &status,
        ActionKind::Comment,
        AvailabilityReason::ActingDisabled,
        &own_item(),
    );
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
}

#[tokio::test]
async fn refused_below_role() {
    let world = World::new(true).await;
    *world.role.lock().unwrap() = RepoRole::Read;
    let write = UserWrite::AddLabel {
        label: "mintswarm".to_owned(),
    };
    let status = world.write(own_item(), write).await.unwrap_err();
    assert_refused_as(
        &status,
        ActionKind::AddLabel,
        AvailabilityReason::InsufficientRole,
        &own_item(),
    );
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
}

#[tokio::test]
async fn refused_when_not_trusted() {
    let world = World::new(true).await;
    let theirs = item(Some(IssueOwner::Person(Login("someone-else".to_owned()))));
    let write = UserWrite::ApprovePlan {
        body: "Approved.".to_owned(),
    };
    let status = world.write(theirs.clone(), write).await.unwrap_err();
    assert_refused_as(
        &status,
        ActionKind::ApprovePlan,
        AvailabilityReason::NotTrusted,
        &theirs,
    );
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
}

#[tokio::test]
async fn comment_done_with_id() {
    let world = World::new(true).await;
    world.github.reply(201, POSTED);
    let written = world.write(own_item(), comment()).await.expect("written");
    assert_eq!(written.object_id.as_deref(), Some("9201"));
    assert_eq!(
        world.outcome(&written.action).await,
        (ActionOutcome::Done, Some("9201".to_owned()))
    );
    assert_user_token(&world.sent());
}

#[tokio::test]
async fn react_done_with_reaction_id() {
    let world = World::new(true).await;
    world.github.reply(201, writes::REACTION);
    let written = world
        .write(comment_target(), UserWrite::React)
        .await
        .expect("written");
    assert_eq!(written.object_id.as_deref(), Some("485182647"));
    assert_eq!(
        world.outcome(&written.action).await,
        (ActionOutcome::Done, Some("485182647".to_owned()))
    );
    let client = world.pool.get().await.expect("a connection");
    let target: String = client
        .query_one("SELECT target FROM mintswarm.user_actions", &[])
        .await
        .expect("the record reads")
        .get(0);
    assert_eq!(target, "acme/widgets#7/comments/7202074597");
    assert_user_token(&world.sent());
}

#[tokio::test]
async fn review_done_with_id() {
    let world = World::new(true).await;
    world.github.reply(200, REVIEWED);
    let write = UserWrite::Review {
        commit: RevId(HEAD.to_owned()),
        event: ReviewEvent::Comment,
        body: "Reviewed.".to_owned(),
        comments: Vec::new(),
    };
    let written = world.write(pull(), write).await.expect("written");
    assert_eq!(
        world.outcome(&written.action).await,
        (ActionOutcome::Done, Some("3301".to_owned()))
    );
    assert_user_token(&world.sent());
}

#[tokio::test]
async fn label_done_without_id() {
    let world = World::new(true).await;
    world.github.reply(200, LABELS);
    let write = UserWrite::AddLabel {
        label: "mintswarm".to_owned(),
    };
    let written = world.write(pull(), write).await.expect("written");
    assert_eq!(written.object_id, None);
    assert_eq!(
        world.outcome(&written.action).await,
        (ActionOutcome::Done, None)
    );
    assert_user_token(&world.sent());
}

#[test]
fn a_write_value_is_what_its_echo_names() {
    let labels = |option: Option<&str>| UserWrite::SetField {
        field: FieldRef {
            source: FieldSource::Labels {
                label: "effort:{option}".into(),
            },
            options: ["S", "M", "L"].map(String::from).to_vec(),
        },
        option: option.map(str::to_owned),
    };
    let cleared = UserWrite::SetField {
        field: FieldRef {
            source: FieldSource::Field {
                name: "Effort".into(),
            },
            options: Vec::new(),
        },
        option: None,
    };
    assert_eq!(set_effort().value().as_deref(), Some("Effort=L"));
    assert_eq!(cleared.value().as_deref(), Some("Effort="));
    assert_eq!(labels(Some("M")).value().as_deref(), Some("effort:M"));
    assert_eq!(labels(None).value(), None);
    assert_eq!(
        UserWrite::RemoveLabel {
            label: "bug".to_owned()
        }
        .value()
        .as_deref(),
        Some("bug")
    );
    assert_eq!(comment().value(), None);
    assert_eq!(UserWrite::React.value(), None);
}

#[tokio::test]
async fn label_and_review_records_hold_their_project_and_value() {
    let world = World::new(true).await;
    world.github.reply(200, LABELS);
    let label = UserWrite::AddLabel {
        label: "mintswarm".to_owned(),
    };
    let written = world.write(pull(), label).await.expect("written");
    let record = world.record(&written.action).await;
    assert_eq!(record.project, Some(ProjectId(PROJECT.to_owned())));
    assert_eq!(record.value.as_deref(), Some("mintswarm"));
    assert_eq!(record.echo_delivery_id, None);
    assert_eq!(record.echo_object_id, None);

    world.github.reply(200, REVIEWED);
    let review = UserWrite::Review {
        commit: RevId(HEAD.to_owned()),
        event: ReviewEvent::Comment,
        body: "Reviewed.".to_owned(),
        comments: Vec::new(),
    };
    let written = world.write(pull(), review).await.expect("written");
    let record = world.record(&written.action).await;
    assert_eq!(record.project, Some(ProjectId(PROJECT.to_owned())));
    assert_eq!(record.value.as_deref(), Some(HEAD));
}

/// Asserts a GitHub refusal of a comment: the record refused, the refusal answered, and the
/// role dropped; and whether the grants were dropped too.
async fn assert_github_refused(world: &World, status: &Status, grants_dropped: bool) {
    assert_refused_as(
        status,
        ActionKind::Comment,
        AvailabilityReason::GithubRefused,
        &own_item(),
    );
    assert_eq!(world.only_outcome().await, ActionOutcome::Refused);
    assert_eq!(world.role_rows().await, 0, "the cached role is dropped");
    assert_eq!(world.grant_rows().await == 0, grants_dropped);
}

#[tokio::test]
async fn forbidden_is_refused() {
    let world = World::new(true).await;
    world.seed_role().await;
    world.github.reply(403, writes::REFUSED);
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_github_refused(&world, &status, true).await;
}

#[tokio::test]
async fn not_found_is_refused() {
    let world = World::new(true).await;
    world.seed_role().await;
    world.github.reply(404, NOT_FOUND);
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_github_refused(&world, &status, true).await;
}

#[tokio::test]
async fn a_refusal_drops_the_role_without_a_grants_cache() {
    let world = World::with(true, PathGrants::Absent).await;
    world.github.reply(403, writes::REFUSED);
    world.seed_role().await;
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_github_refused(&world, &status, false).await;
}

#[tokio::test]
async fn a_refusal_drops_the_role_when_the_grants_drop_fails() {
    let world = World::with(true, PathGrants::Failing).await;
    world.seed_role().await;
    world.github.reply(404, NOT_FOUND);
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_github_refused(&world, &status, false).await;
}

#[tokio::test]
async fn field_forbidden_is_refused() {
    let world = World::new(true).await;
    world.seed_role().await;
    world.github.reply(403, FORBIDDEN);
    let status = world.write(own_item(), set_effort()).await.unwrap_err();
    assert_refused_as(
        &status,
        ActionKind::SetField,
        AvailabilityReason::GithubRefused,
        &own_item(),
    );
    let sent = world.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (sent[0].method.as_str(), sent[0].path.as_str()),
        ("GET", VALUES_PATH)
    );
    assert_eq!(world.only_outcome().await, ActionOutcome::Refused);
    assert_eq!(world.role_rows().await, 0);
    assert_eq!(world.grant_rows().await, 0);
}

#[tokio::test]
async fn unauthorised_breaks_the_link() {
    let world = World::new(true).await;
    world.github.reply(401, UNAUTHORISED);
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_refused_as(
        &status,
        ActionKind::Comment,
        AvailabilityReason::LinkBroken,
        &own_item(),
    );
    assert_eq!(world.link_state().await, "LINK_STATE_REFRESH_FAILED");
    assert_eq!(world.link_events().await, 1);
    assert_eq!(world.only_outcome().await, ActionOutcome::Failed);
}

#[tokio::test]
async fn field_unauthorised_breaks_the_link() {
    let world = World::new(true).await;
    world.github.reply(401, UNAUTHORISED);
    let status = world.write(own_item(), set_effort()).await.unwrap_err();
    assert_refused_as(
        &status,
        ActionKind::SetField,
        AvailabilityReason::LinkBroken,
        &own_item(),
    );
    assert!(posts(&world.sent()).is_empty());
    assert_eq!(world.link_state().await, "LINK_STATE_REFRESH_FAILED");
    assert_eq!(world.link_events().await, 1);
    assert_eq!(world.only_outcome().await, ActionOutcome::Failed);
}

#[tokio::test]
async fn rate_limit_is_unavailable() {
    let world = World::new(true).await;
    world.github.reply_with(
        429,
        &[("retry-after", "60")],
        r#"{"message":"API rate limit exceeded"}"#,
    );
    let status = world.write(own_item(), comment()).await.unwrap_err();
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    let retry = status
        .get_details_retry_info()
        .expect("the status carries a RetryInfo");
    assert_eq!(retry.retry_delay, Some(Duration::from_secs(60)));
    assert_eq!(world.only_outcome().await, ActionOutcome::Failed);
    assert_eq!(world.sent().len(), 1);
    world.clock.advance(Duration::from_secs(120));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        world.sent().len(),
        1,
        "nothing is retried in the background"
    );
}

#[tokio::test]
async fn approval_writes_no_decision() {
    let world = World::new(true).await;
    world.github.reply(201, POSTED);
    let write = UserWrite::ApprovePlan {
        body: "Approved.".to_owned(),
    };
    world.write(own_item(), write).await.expect("written");
    let sent = world.sent();
    assert_eq!(sent.len(), 1, "only the person's comment is sent");
    assert_eq!(
        (sent[0].method.as_str(), sent[0].path.as_str()),
        ("POST", "/repos/acme/widgets/issues/7/comments")
    );
    assert_eq!(world.jobs().await, 0, "no job is planned");
    assert_eq!(world.only_outcome().await, ActionOutcome::Done);
}

#[tokio::test]
async fn mismatched_target_is_invalid() {
    let world = World::new(true).await;
    let status = world.write(own_item(), UserWrite::React).await.unwrap_err();
    assert_eq!(status.code(), Code::InvalidArgument);
    let info = status
        .get_details_error_info()
        .expect("the status carries an ErrorInfo");
    assert_eq!(info.reason, "REQUEST_INVALID");
    assert_eq!(
        info.metadata.get("field").map(String::as_str),
        Some("target")
    );
    assert_eq!(world.records().await, 0);
    assert!(world.sent().is_empty());
}

/// The placeholder sign-in App's id the derived via-sign-in comment fixture names.
const SIGN_IN_APP: u64 = 2_000_001;

/// The webhook fixture `name`, a derived copy or a recording, moved onto the world's
/// repository and issue and sent by the linked person.
fn echo_of(name: &str) -> serde_json::Value {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut payload: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
    payload["repository"]["full_name"] = serde_json::json!(REPO);
    payload["issue"]["number"] = serde_json::json!(ISSUE);
    payload["sender"]["login"] = serde_json::json!(PERSON);
    payload["sender"]["id"] = serde_json::json!(PERSON_ID);
    payload
}

/// The stored event's action id after ingesting `payload` as `event` through the Postgres
/// echo linker, received at `at`.
async fn echo_action(
    world: &World,
    event: &str,
    payload: &serde_json::Value,
    at: SystemTime,
) -> Option<String> {
    use mintswarm_core::echo_links::EchoLinks;
    use mintswarm_core::projects::ProjectRoutes;
    use mintswarm_core::testing::project::record;
    use mintswarm_core::watch::{
        Filter, Ingest, MemoryWatchLog, ProjectSenders, Senders, WEBHOOK_KIND, WatchLog,
    };
    use mintswarm_proto::watch::v1::WatchFilter;

    let store = Arc::new(MemoryWatchLog::new());
    let routes =
        ProjectRoutes::new(&[record(PROJECT, &[(REPO, "main")], REPO)]).expect("one project");
    let (head, _) = tokio::sync::watch::channel(None);
    let ingest = Ingest::new(
        Arc::clone(&store),
        Arc::new(head),
        ProjectSenders::new(Senders::default(), routes),
    )
    .with_echo_links(EchoLinks::new(world.pool.clone(), SIGN_IN_APP).hook());
    ingest
        .ingest(
            "d-echo",
            event,
            serde_json::to_vec(payload).expect("serialises"),
            at,
            None,
        )
        .await
        .expect("the echo is stored");
    let filter = Filter::new(WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    let events = store
        .read_after(None, &filter, 10, false)
        .await
        .expect("the store reads")
        .events;
    assert_eq!(events.len(), 1);
    events[0]
        .action
        .as_ref()
        .map(|action| action.action_id.clone())
}

#[tokio::test]
async fn a_written_comments_echo_carries_the_written_action_id() {
    let world = World::new(true).await;
    let payload = echo_of("issue_comment.created.via_sign_in");
    let posted = serde_json::json!({
        "id": payload["comment"]["id"],
        "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-7187926184",
        "user": {"login": PERSON, "id": PERSON_ID, "type": "User"},
        "body": "Approve",
        "created_at": "2026-11-26T12:00:02Z", "updated_at": "2026-11-26T12:00:02Z"
    });
    world.github.reply(201, posted.to_string());
    let written = world.write(own_item(), comment()).await.expect("written");
    assert_eq!(
        written.object_id.as_deref(),
        Some(payload["comment"]["id"].to_string().as_str())
    );
    world.clock.advance(Duration::from_secs(3));
    assert_eq!(
        echo_action(&world, "issue_comment", &payload, world.clock.now()).await,
        Some(written.action.clone())
    );
    assert_eq!(
        world
            .record(&written.action)
            .await
            .echo_delivery_id
            .as_deref(),
        Some("d-echo")
    );
}

#[tokio::test]
async fn a_written_labels_echo_carries_the_written_action_id() {
    let world = World::new(true).await;
    world.github.reply(200, LABELS);
    let mut payload = echo_of("issues.labeled");
    payload["label"]["name"] = serde_json::json!("mintswarm");
    let write = UserWrite::AddLabel {
        label: "mintswarm".to_owned(),
    };
    let written = world.write(own_item(), write).await.expect("written");
    assert_eq!(written.object_id, None);
    world.clock.advance(Duration::from_secs(3));
    assert_eq!(
        echo_action(&world, "issues", &payload, world.clock.now()).await,
        Some(written.action.clone())
    );
}
