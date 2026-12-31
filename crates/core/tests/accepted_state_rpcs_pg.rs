//! `GetAcceptedState` and `AcceptOwners` against Postgres, called in process with
//! `tonic::Request` metadata and a moveable clock, over the config of two projects,
//! `acme/widgets` the config repository and `acme/gadgets`, a `ci` token provider and the
//! `token:ops` bootstrap operator: each branch's rules read from GitHub, stated or neither, with
//! the Code Owners review warning for installation administrators only; a drifted branch's
//! accepted commit, drift and CODEOWNERS diff; a separate settings branch's state, its diff of
//! CODEOWNERS and the settings files, and its accept; accept owners by a config owner and by a
//! repository administrator; refusals and `confirm` recording nothing; a first state's resulting
//! owners and its record by an installation administrator; the window sliding on a performed
//! accept; a window that closes while the write waits for the accepted-state lock; unavailable
//! reads, a commit other than the head, an unspecified branch, and the answers without the
//! keeper; the settings location's provider conflict, set by serving a settings `ci` entry,
//! shown on the default entry or on a separate settings branch's entry, and unset for another
//! project and after `clear_settings`. The ownership reads are a scripted `FakeOwnership`; no real credential or network is
//! used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{PlaneConfig, ProviderKind, ProviderSettings, load_plane_config};
use mintswarm_core::accepted_states::{
    DefaultNames, Placement, PlacementFiles, PlacementReads, PlacementRules, StoredAcceptedStates,
};
use mintswarm_core::admin_window;
use mintswarm_core::auth_service::{AcceptedReads, AcceptedStates, AuthServiceImpl, Clock};
use mintswarm_core::auth_store::accepted::{self, ACCEPTED_LOCK_CLASS};
use mintswarm_core::auth_store::{bindings, links, login_tokens, sessions};
use mintswarm_core::availability::ownership::AcceptedStateSource as _;
use mintswarm_core::ext::{PgTx, SingleTenant, TenantId};
use mintswarm_core::migrations;
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::user_writes::{ACTION_REFUSED, refusal};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, GitHubLink, LinkStateName,
    LoginToken, OwnershipChanges, SecretRef, SessionLimits, TokenHash,
};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProjectId, ProviderId, RevId, SessionId};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_github::{BranchRule as GitHubRule, PullRequestRule, Rule};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptedBranch as WireBranch, AcceptedBranchState, ActionKind,
    ActionRefusal, AvailabilityReason, AvailabilityState, BeginHostConfirmRequest, BranchRule,
    BranchRuleKind, ClientKind, CompleteLoginRequest, GetAcceptedStateRequest,
    GetAcceptedStateResponse, GetSessionRequest, OwnershipChanges as WireChanges, ProviderConflict,
    RuleSource, pending_change,
};
use mintswarm_proto::common::v1::Secret;
use prost::{Message, Name};
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

const WIDGETS: &str = "acme/widgets";
const GADGETS: &str = "acme/gadgets";
const MAIN: &str = "main";
const PROVIDER: &str = "ci";
const CODEOWNERS: &str = ".github/CODEOWNERS";
/// The ref of a settings location on its own branch.
const SETTINGS: &str = "settings";
/// The settings file whose CODEOWNERS rule names the settings owners.
const INSTALLATION: &str = ".mintswarm/installation.yaml";

const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// `installation.admin_window` in the config.
const WINDOW: Duration = Duration::from_secs(1800);

const PROJECTS: &str = "\
providers:
  ci:
    kind: token
bootstrap_operators:
  - token:ops
projects:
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
        ref: main
        path: .mintswarm
    decision_tracker: acme--widgets
  - project_id: gadgets
    weight: 1
    installations:
      - installation_id: 42
        account: acme
        role: keeper
    repositories:
      - repo_key: acme--gadgets
        repo: acme/gadgets
        installation_id: 42
        work_branch: main
    trackers:
      - tracker_key: acme--gadgets
        repo: acme/gadgets
        installation_id: 42
        mapping: default
    locations:
      definitions:
        repo: acme/gadgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/gadgets
        ref: main
        path: .mintswarm
    decision_tracker: acme--gadgets
";

const REVIEWED: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Reviewed,
    bypass_by_owner: false,
};

const GITHUB_POLICY: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};

/// The plane config, with `ownership` as the `installation.ownership` block's lines, or none.
fn config(ownership: &str) -> PlaneConfig {
    let text = format!(
        "listen: 127.0.0.1:8080
database:
  url: postgres://unused/mintswarm
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
installation:
  config_repository: acme/widgets
  admin_window: 1800
{ownership}{PROJECTS}"
    );
    load_plane_config(&text, |_| None).expect("the settings load")
}

/// The plane config with `acme/widgets`'s settings location on its own ref, `settings`.
fn config_with_settings_ref() -> PlaneConfig {
    let text = format!(
        "listen: 127.0.0.1:8080
database:
  url: postgres://unused/mintswarm
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
installation:
  config_repository: acme/widgets
  admin_window: 1800
{}",
        PROJECTS.replacen(
            "settings:\n        repo: acme/widgets\n        ref: main",
            &format!("settings:\n        repo: acme/widgets\n        ref: {SETTINGS}"),
            1
        )
    );
    let config = load_plane_config(&text, |_| None).expect("the settings load");
    assert_eq!(
        Placement::of(&config.projects[0])
            .expect("widgets has a placement")
            .settings
            .git_ref
            .0,
        SETTINGS,
        "the settings location is on its own ref"
    );
    config
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// Commit `n` of a repository.
fn c(n: u32) -> RevId {
    RevId(format!("{n:040x}"))
}

fn widgets() -> ProjectId {
    ProjectId("widgets".to_owned())
}

fn gadgets() -> ProjectId {
    ProjectId("gadgets".to_owned())
}

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn advance(&self, by: Duration) {
        *self.0.lock().expect("the clock is not poisoned") += by;
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().expect("the clock is not poisoned")
    }

    fn clock(&self) -> Clock {
        let inner = self.0.clone();
        Arc::new(move || *inner.lock().expect("the clock is not poisoned"))
    }
}

/// A `pull_request` ruleset rule with the two facts.
fn pull_request(code_owner_review: bool, dismiss_stale: bool) -> GitHubRule {
    GitHubRule {
        rule: Rule::PullRequest(PullRequestRule {
            required_approving_review_count: 1,
            dismiss_stale_reviews_on_push: dismiss_stale,
            require_code_owner_review: code_owner_review,
            require_last_push_approval: false,
            required_review_thread_resolution: false,
        }),
        ruleset_id: 42,
        source_type: "Repository".to_owned(),
        source: WIDGETS.to_owned(),
    }
}

fn accepted_reads(repo: &Arc<FakeOwnership>) -> AcceptedReads {
    AcceptedReads {
        ownership: PlacementReads {
            default: Arc::clone(repo) as _,
            settings: Arc::clone(repo) as _,
        },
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

/// A person signed in through the `ci` token provider.
struct Person {
    identity: IdentityId,
    session: SessionId,
    token: String,
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    config: PlaneConfig,
    widgets: Arc<FakeOwnership>,
    gadgets: Arc<FakeOwnership>,
    service: AuthServiceImpl,
}

/// The world over `config`, with both repositories' reads when `keeper` holds, and none
/// otherwise.
async fn setup_with(config: PlaneConfig, keeper: bool) -> World {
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
    for project in ["widgets", "gadgets"] {
        admin
            .batch_execute(&format!(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version, decision_tracker) \
                 VALUES ('{project}', '{project}', 1, 1, 'issues'); \
                 INSERT INTO mintswarm.project_trackers \
                 (project_id, tracker_key, kind, locator, role, mapping) \
                 VALUES ('{project}', 'issues', 'github', 'acme/{project}', 'tracking', 'default');"
            ))
            .await
            .expect("the test database answers");
    }
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let clock = TestClock(Arc::new(Mutex::new(t0())));
    let widgets_repo = Arc::new(FakeOwnership::new(MAIN));
    for login in ["alice", "carol", "erin", "mallory"] {
        widgets_repo.role(login, RepoRole::Write);
    }
    let gadgets_repo = Arc::new(FakeOwnership::new(MAIN));
    gadgets_repo.role("bob", RepoRole::Write);
    let reads = if keeper {
        BTreeMap::from([
            (widgets(), accepted_reads(&widgets_repo)),
            (gadgets(), accepted_reads(&gadgets_repo)),
        ])
    } else {
        BTreeMap::new()
    };
    let service = AuthServiceImpl::with_clock(pool.clone(), &config.providers, clock.clock())
        .with_admin_window(config.installation.admin_window)
        .with_accepted_states(AcceptedStates::new(
            pool.clone(),
            &config,
            DefaultNames::default(),
            reads,
        ));
    World {
        _db: db,
        pool,
        admin,
        clock,
        config,
        widgets: widgets_repo,
        gadgets: gadgets_repo,
        service,
    }
}

async fn setup() -> World {
    setup_with(config(""), true).await
}

/// `message` with the Bearer session token `token`.
fn with_bearer<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.metadata_mut().insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {token}")).expect("the value is valid metadata"),
    );
    request
}

impl World {
    async fn begin(&self) -> PgTx {
        PgTx::begin(&self.pool).await.expect("a transaction begins")
    }

    /// Signs `name` in with a static login token named `name`, and links it to the GitHub
    /// login `name` when `linked` holds.
    async fn sign_in(&self, name: &str, linked: bool) -> Person {
        let value = format!("{name}-login-token-5c1e9a");
        let tx = self.begin().await;
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: name.to_owned(),
                provider: ProviderId(PROVIDER.to_owned()),
                token_hash: TokenHash::of(value.as_bytes()),
                created_at: self.clock.now(),
                expires_at: self.clock.now() + 90 * DAY,
                revoked_at: None,
            },
        )
        .await
        .expect("the token is stored");
        tx.commit().await.expect("the transaction commits");
        let grant = self
            .service
            .complete_login(Request::new(CompleteLoginRequest {
                provider: PROVIDER.to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: "laptop".to_owned(),
                credentials: Some(Credentials::Token(Secret { value })),
            }))
            .await
            .expect("the token logs in")
            .into_inner()
            .session
            .expect("a login returns its session");
        let tx = self.begin().await;
        let identity = bindings::find(&tx, &ProviderId(PROVIDER.to_owned()), name)
            .await
            .expect("the binding reads")
            .expect("the login bound the token")
            .identity;
        if linked {
            let user = name.bytes().map(i64::from).sum::<i64>();
            links::insert(
                &tx,
                &TenantId(SingleTenant::TENANT.to_owned()),
                &GitHubLink {
                    identity: identity.clone(),
                    github_user: GitHubUserId(user),
                    login: name.to_owned(),
                    app_id: 42,
                    token_ref: SecretRef(format!("github-link/{name}")),
                    authorised_at: self.clock.now(),
                    state: LinkStateName("LINK_STATE_ACTIVE".to_owned()),
                },
            )
            .await
            .expect("the link is stored");
        }
        tx.commit().await.expect("the transaction commits");
        Person {
            identity,
            session: SessionId(grant.session_id),
            token: grant.token.expect("the grant carries its token").value,
        }
    }

    /// Opens `person`'s admin window for `accept_owners` through a host confirmation, now.
    async fn open_window(&self, person: &Person) {
        let code = self
            .service
            .begin_host_confirm(with_bearer(
                BeginHostConfirmRequest {
                    purpose: ActionKind::AcceptOwners as i32,
                },
                &person.token,
            ))
            .await
            .expect("the code is issued")
            .into_inner()
            .code;
        let tx = self.begin().await;
        let opened = admin_window::open_by_host_confirmation(
            &tx,
            &TokenHash::of(code.as_bytes()),
            self.clock.now(),
        )
        .await
        .expect("the code is used");
        assert!(
            matches!(opened, admin_window::HostConfirmed::Opened(_)),
            "{opened:?}"
        );
        tx.commit().await.expect("the transaction commits");
    }

    /// Stores `project`'s default row at `commit` under `policy`, with `drift`.
    async fn accept(
        &self,
        project: ProjectId,
        commit: &RevId,
        policy: AcceptancePolicy,
        drift: Option<RevId>,
    ) {
        self.accept_branch(project, AcceptedBranch::Default, commit, policy, drift)
            .await;
    }

    /// Stores `project`'s row of `branch` at `commit` under `policy`, with `drift`.
    async fn accept_branch(
        &self,
        project: ProjectId,
        branch: AcceptedBranch,
        commit: &RevId,
        policy: AcceptancePolicy,
        drift: Option<RevId>,
    ) {
        let tx = self.begin().await;
        accepted::upsert(
            &tx,
            &AcceptedState {
                project,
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

    /// Widgets at `c(1)` whose CODEOWNERS names alice, its head, accepted there under `github`.
    async fn steady_widgets(&self) {
        self.widgets
            .line(None, &[c(1)])
            .codeowners(&c(1), "* @alice\n")
            .head(MAIN, &c(1));
        self.accept(widgets(), &c(1), GITHUB_POLICY, None).await;
    }

    /// Widgets accepted at `c(1)`, whose CODEOWNERS names alice, under `reviewed` with drift
    /// `c(2)`, and its head `c(3)`, whose CODEOWNERS is `head_owners`.
    async fn drifted_widgets(&self, head_owners: &str) {
        self.widgets
            .line(None, &[c(1), c(2), c(3)])
            .codeowners(&c(1), "* @alice\n")
            .codeowners(&c(3), head_owners)
            .head(MAIN, &c(3));
        self.accept(widgets(), &c(1), REVIEWED, Some(c(2))).await;
    }

    /// The default row of `project`.
    async fn default_row(&self, project: &ProjectId) -> Option<AcceptedState> {
        self.row(project, AcceptedBranch::Default).await
    }

    /// The row of `project`'s `branch`.
    async fn row(&self, project: &ProjectId, branch: AcceptedBranch) -> Option<AcceptedState> {
        let tx = self.begin().await;
        let found = accepted::find(&tx, project, branch)
            .await
            .expect("the state reads");
        tx.commit().await.expect("the transaction commits");
        found
    }

    /// Every row of `accepted_states`, as text, in order.
    async fn table(&self) -> Vec<String> {
        self.admin
            .query(
                "SELECT a::text FROM mintswarm.accepted_states a ORDER BY project, branch",
                &[],
            )
            .await
            .expect("the table reads")
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    /// `person`'s stored `admin_window_at`.
    async fn window_at(&self, person: &Person) -> Option<SystemTime> {
        let tx = self.begin().await;
        let session = sessions::find(&tx, &person.session)
            .await
            .expect("the session reads")
            .expect("the session is stored");
        tx.commit().await.expect("the transaction commits");
        session.admin_window_at
    }

    async fn get(
        &self,
        person: &Person,
        repository: &str,
    ) -> Result<GetAcceptedStateResponse, Status> {
        self.service
            .get_accepted_state(with_bearer(
                GetAcceptedStateRequest {
                    repository: repository.to_owned(),
                },
                &person.token,
            ))
            .await
            .map(tonic::Response::into_inner)
    }

    async fn accept_owners(
        &self,
        person: &Person,
        repository: &str,
        branch: WireBranch,
        commit: &RevId,
    ) -> Result<(), Status> {
        self.service
            .accept_owners(with_bearer(
                AcceptOwnersRequest {
                    repository: repository.to_owned(),
                    branch: branch as i32,
                    commit: commit.0.clone(),
                },
                &person.token,
            ))
            .await
            .map(drop)
    }

    /// Serves the installation document's settings read at `commit` with a `ci` token entry,
    /// whose id the server config's `providers` already defines, so the plane holds the conflict.
    fn serve_conflicting_settings(&self, commit: &RevId) {
        let settings = BTreeMap::from([(
            ProviderId(PROVIDER.to_owned()),
            ProviderSettings {
                kind: ProviderKind::Token,
                session_limits: SessionLimits::default(),
            },
        )]);
        let refused = self.service.login_providers().serve_settings(
            &settings,
            None,
            &BTreeMap::new(),
            commit,
        );
        assert_eq!(refused, [ProviderId(PROVIDER.to_owned())]);
    }

    /// The closing time `GetSession` reports for `person`'s window.
    async fn closes_at(&self, person: &Person) -> SystemTime {
        let session = self
            .service
            .get_session(with_bearer(GetSessionRequest {}, &person.token))
            .await
            .expect("the session reads")
            .into_inner()
            .session
            .expect("the session is returned");
        let closes_at = session
            .admin_window
            .expect("the session reports its window")
            .closes_at
            .expect("the window is open");
        SystemTime::try_from(closes_at).expect("the time is representable")
    }
}

/// The default branch of `response`.
fn default_branch(response: &GetAcceptedStateResponse) -> &AcceptedBranchState {
    assert_eq!(response.branches.len(), 1, "{response:?}");
    let branch = &response.branches[0];
    assert_eq!(branch.branch, WireBranch::Default as i32);
    branch
}

fn rule(kind: BranchRuleKind, required: bool, source: RuleSource) -> BranchRule {
    BranchRule {
        rule: kind as i32,
        required,
        source: source as i32,
    }
}

/// The `ErrorInfo` metadata and the `ActionRefusal` of a `PERMISSION_DENIED` with an
/// `ErrorInfo` of `ACTION_REFUSED`.
fn action_refusal(status: &Status) -> (std::collections::HashMap<String, String>, ActionRefusal) {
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
    let refusal =
        ActionRefusal::decode(refusal.value.as_slice()).expect("the ActionRefusal decodes");
    assert_eq!(refusal.action, ActionKind::AcceptOwners as i32);
    assert_eq!(refusal.url, "", "a plane record has no GitHub page");
    (info.metadata, refusal)
}

/// Asserts that `status` is the `confirm` refusal of `accept_owners`.
fn assert_confirm(status: &Status) {
    let (metadata, refusal) = action_refusal(status);
    assert_eq!(refusal.reason, AvailabilityReason::Unspecified as i32);
    assert_eq!(metadata.get("state").map(String::as_str), Some("confirm"));
}

/// Asserts that `status` refuses `accept_owners` for an insufficient role.
fn assert_insufficient_role(status: &Status) {
    let (metadata, refusal) = action_refusal(status);
    assert_eq!(refusal.reason, AvailabilityReason::InsufficientRole as i32);
    assert!(metadata.is_empty(), "{metadata:?}");
}

#[tokio::test]
async fn rules_read_from_github_are_marked_github_and_warn_only_installation_administrators() {
    let world = setup().await;
    world.steady_widgets().await;
    world.widgets.rules(MAIN, vec![pull_request(false, true)]);
    let alice = world.sign_in("alice", true).await;
    let bob = world.sign_in("bob", true).await;
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let branch = default_branch(&shown);
    assert_eq!(
        branch.rules,
        [
            rule(BranchRuleKind::CodeOwnerReview, false, RuleSource::Github),
            rule(
                BranchRuleKind::DismissStaleApprovals,
                true,
                RuleSource::Github
            ),
        ]
    );
    assert!(
        branch.code_owner_review_warning,
        "alice is an installation administrator"
    );
    let shown = world.get(&bob, WIDGETS).await.expect("bob reads the state");
    let branch = default_branch(&shown);
    assert_eq!(branch.rules.len(), 2);
    assert!(
        !branch.code_owner_review_warning,
        "bob is not an installation administrator"
    );
    world.widgets.rules(MAIN, vec![pull_request(true, true)]);
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    assert!(
        !default_branch(&shown).code_owner_review_warning,
        "the rule is required"
    );
}

#[tokio::test]
async fn rules_stated_by_the_operator_are_marked_operator_and_never_warn() {
    let world = setup_with(
        config(
            "  ownership:\n    changes: github\n    stated:\n      default_branch: \
             { code_owner_review: false, dismiss_stale_approvals: true }\n",
        ),
        true,
    )
    .await;
    world.steady_widgets().await;
    let alice = world.sign_in("alice", true).await;
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let branch = default_branch(&shown);
    assert_eq!(
        branch.rules,
        [
            rule(BranchRuleKind::CodeOwnerReview, false, RuleSource::Operator),
            rule(
                BranchRuleKind::DismissStaleApprovals,
                true,
                RuleSource::Operator
            ),
        ]
    );
    assert!(!branch.code_owner_review_warning, "stated rules never warn");
}

#[tokio::test]
async fn rules_neither_read_nor_stated_are_left_out() {
    let world = setup().await;
    world.steady_widgets().await;
    let alice = world.sign_in("alice", true).await;
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let branch = default_branch(&shown);
    assert!(branch.rules.is_empty(), "{branch:?}");
    assert!(!branch.code_owner_review_warning);
}

#[tokio::test]
async fn a_drifted_branch_shows_its_accepted_commit_drift_and_codeowners_diff() {
    let world = setup().await;
    world.drifted_widgets("* @alice @erin\n").await;
    let alice = world.sign_in("alice", true).await;
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let policy = shown.policy.expect("the policy is served");
    assert_eq!(policy.changes, WireChanges::Reviewed as i32);
    let branch = default_branch(&shown);
    assert_eq!(branch.branch_name, MAIN);
    assert_eq!(branch.accepted_commit, c(1).0);
    assert_eq!(branch.drift, c(2).0);
    assert_eq!(
        branch.owners.as_ref().expect("owners are served").logins,
        ["alice"]
    );
    let pending = branch.pending.as_ref().expect("a change is pending");
    assert_eq!(pending.commit, c(3).0);
    let Some(pending_change::Change::Diff(diff)) = &pending.change else {
        panic!("a drifted branch shows a diff: {pending:?}");
    };
    assert!(
        diff.text.contains(&format!("--- a/{CODEOWNERS}\n")),
        "{}",
        diff.text
    );
    assert!(
        diff.text.contains("-* @alice\n+* @alice @erin\n"),
        "{}",
        diff.text
    );
    assert!(!diff.truncated);
}

#[tokio::test]
async fn a_separate_settings_branch_shows_its_state_and_accepts_its_head() {
    let world = setup_with(config_with_settings_ref(), true).await;
    // The default branch, steady at c(1) under `reviewed`; the settings branch forks from it,
    // is accepted at c(11), whose CODEOWNERS names carol, drifted at c(12), and has its head at
    // c(13), which adds erin and changes the installation file.
    world
        .widgets
        .line(None, &[c(1)])
        .codeowners(&c(1), "* @alice\n")
        .head(MAIN, &c(1))
        .line(Some(&c(1)), &[c(11), c(12), c(13)])
        .codeowners(&c(11), "* @carol\n")
        .file(&c(11), INSTALLATION, "a: 1\n")
        .codeowners(&c(13), "* @carol @erin\n")
        .file(&c(13), INSTALLATION, "a: 2\n")
        .file(&c(13), "src/main.rs", "fn main() {}\n")
        .head(SETTINGS, &c(13));
    world.accept(widgets(), &c(1), REVIEWED, None).await;
    world
        .accept_branch(
            widgets(),
            AcceptedBranch::Settings,
            &c(11),
            REVIEWED,
            Some(c(12)),
        )
        .await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;

    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    assert_eq!(shown.branches.len(), 2, "{shown:?}");
    let default = &shown.branches[0];
    assert_eq!(default.branch, WireBranch::Default as i32);
    assert_eq!(default.branch_name, MAIN);
    assert_eq!(default.accepted_commit, c(1).0);
    assert_eq!(
        default.owners.as_ref().expect("owners are served").logins,
        ["alice"]
    );
    assert_eq!(default.pending, None, "the default branch is steady");
    let settings = &shown.branches[1];
    assert_eq!(settings.branch, WireBranch::Settings as i32);
    assert_eq!(settings.branch_name, SETTINGS);
    assert_eq!(settings.accepted_commit, c(11).0);
    assert_eq!(settings.drift, c(12).0);
    assert_eq!(
        settings.owners.as_ref().expect("owners are served").logins,
        ["carol"],
        "the owners of the installation file at the accepted commit"
    );
    let pending = settings.pending.as_ref().expect("a change is pending");
    assert_eq!(pending.commit, c(13).0);
    let Some(pending_change::Change::Diff(diff)) = &pending.change else {
        panic!("a drifted settings branch shows a diff: {pending:?}");
    };
    assert!(
        diff.text.contains("-* @carol\n+* @carol @erin\n"),
        "the CODEOWNERS change is shown: {}",
        diff.text
    );
    assert!(
        diff.text
            .contains(&format!("--- a/{INSTALLATION}\n+++ b/{INSTALLATION}\n")),
        "{}",
        diff.text
    );
    assert!(diff.text.contains("-a: 1\n+a: 2\n"), "{}", diff.text);
    assert!(!diff.text.contains("src/main.rs"), "{}", diff.text);
    assert!(!diff.truncated);

    world
        .accept_owners(&alice, WIDGETS, WireBranch::Settings, &c(13))
        .await
        .expect("alice accepts the settings owners");
    let row = world
        .row(&widgets(), AcceptedBranch::Settings)
        .await
        .expect("the settings row is kept");
    assert_eq!(row.commit, c(13));
    assert_eq!(
        row.origin,
        AcceptanceOrigin::AcceptOwners {
            by: alice.identity.clone()
        }
    );
    assert_eq!(row.policy, REVIEWED, "the policy of the default row");
    assert_eq!(row.drift, None);
    let default_row = world
        .default_row(&widgets())
        .await
        .expect("the default row is kept");
    assert_eq!(default_row.commit, c(1), "the default row is untouched");
}

#[tokio::test]
async fn accept_owners_by_a_config_owner_records_the_shown_commit() {
    let world = setup().await;
    world.drifted_widgets("* @carol\n").await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let head = RevId(
        default_branch(&shown)
            .pending
            .as_ref()
            .expect("a change is pending")
            .commit
            .clone(),
    );
    assert_eq!(head, c(3));
    world
        .accept_owners(&alice, WIDGETS, WireBranch::Default, &head)
        .await
        .expect("alice accepts the owners");
    let row = world
        .default_row(&widgets())
        .await
        .expect("the row is kept");
    assert_eq!(row.commit, c(3));
    assert_eq!(
        row.origin,
        AcceptanceOrigin::AcceptOwners {
            by: alice.identity.clone()
        }
    );
    assert_eq!(row.drift, None);
    assert_eq!(row.policy, REVIEWED);
    let config = &world.config;
    let placements: BTreeMap<_, _> = config
        .projects
        .iter()
        .filter_map(Placement::of)
        .map(|placement| (placement.project.clone(), placement))
        .collect();
    let source = StoredAcceptedStates::new(
        world.pool.clone(),
        Arc::new(placements),
        DefaultNames::default(),
        BTreeMap::new(),
    );
    assert_eq!(
        source
            .default_branch(&widgets())
            .await
            .expect("the source reads"),
        Some(c(3)),
        "availability reads ownership at the accepted head"
    );
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let branch = default_branch(&shown);
    assert_eq!(branch.accepted_commit, c(3).0);
    assert_eq!(branch.drift, "");
    assert_eq!(branch.pending, None);
    assert_eq!(
        branch.owners.as_ref().expect("owners are served").logins,
        ["carol"]
    );
}

#[tokio::test]
async fn accept_owners_by_a_repository_administrator_records_a_drifted_row() {
    let world = setup().await;
    world.steady_widgets().await;
    world
        .gadgets
        .line(None, &[c(1), c(2), c(3)])
        .codeowners(&c(1), "* @bob\n")
        .head(MAIN, &c(3));
    world.accept(gadgets(), &c(1), REVIEWED, Some(c(2))).await;
    let bob = world.sign_in("bob", true).await;
    world.open_window(&bob).await;
    world
        .accept_owners(&bob, GADGETS, WireBranch::Default, &c(3))
        .await
        .expect("bob accepts the owners");
    let row = world
        .default_row(&gadgets())
        .await
        .expect("the row is kept");
    assert_eq!(row.commit, c(3));
    assert_eq!(
        row.origin,
        AcceptanceOrigin::AcceptOwners { by: bob.identity }
    );
    assert_eq!(row.drift, None);
}

#[tokio::test]
async fn a_refused_caller_and_a_closed_window_record_nothing() {
    let world = setup().await;
    world.drifted_widgets("* @alice @erin\n").await;
    let before = world.table().await;
    let mallory = world.sign_in("mallory", true).await;
    world.open_window(&mallory).await;
    let refused = world
        .accept_owners(&mallory, WIDGETS, WireBranch::Default, &c(3))
        .await
        .expect_err("mallory holds no role");
    assert_insufficient_role(&refused);
    let github_refusal = refusal(
        ActionKind::AcceptOwners,
        AvailabilityReason::InsufficientRole,
        String::new(),
    );
    assert_ne!(
        refused.message(),
        github_refusal.message(),
        "a plane record's refusal names no GitHub page"
    );
    assert_eq!(world.table().await, before);
    let alice = world.sign_in("alice", true).await;
    let confirm = world
        .accept_owners(&alice, WIDGETS, WireBranch::Default, &c(3))
        .await
        .expect_err("alice's window is closed");
    assert_confirm(&confirm);
    assert_eq!(world.table().await, before);
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    let availability = default_branch(&shown)
        .accept_owners
        .as_ref()
        .expect("the availability is served");
    assert_eq!(availability.state, AvailabilityState::Confirm as i32);
    assert_eq!(world.window_at(&alice).await, None);
}

#[tokio::test]
async fn a_first_state_shows_resulting_owners_and_an_installation_administrator_records_it() {
    let world = setup().await;
    world.steady_widgets().await;
    world
        .gadgets
        .line(None, &[c(1)])
        .codeowners(&c(1), "* @bob\n")
        .head(MAIN, &c(1));
    let alice = world.sign_in("alice", true).await;
    let bob = world.sign_in("bob", true).await;
    world.open_window(&alice).await;
    world.open_window(&bob).await;
    let shown = world
        .get(&alice, GADGETS)
        .await
        .expect("alice reads the state");
    let branch = default_branch(&shown);
    assert_eq!(branch.accepted_commit, "");
    let pending = branch.pending.as_ref().expect("a first state is pending");
    assert_eq!(pending.commit, c(1).0);
    let Some(pending_change::Change::ResultingOwners(owners)) = &pending.change else {
        panic!("a first state shows its resulting owners: {pending:?}");
    };
    assert_eq!(owners.logins, ["bob"]);
    let refused = world
        .accept_owners(&bob, GADGETS, WireBranch::Default, &c(1))
        .await
        .expect_err("bob is no administrator before a first state");
    assert_insufficient_role(&refused);
    assert_eq!(world.default_row(&gadgets()).await, None);
    world
        .accept_owners(&alice, GADGETS, WireBranch::Default, &c(1))
        .await
        .expect("alice records the first state");
    let row = world
        .default_row(&gadgets())
        .await
        .expect("the row is kept");
    assert_eq!(row.commit, c(1));
    assert_eq!(
        row.origin,
        AcceptanceOrigin::AcceptOwners { by: alice.identity }
    );
}

#[tokio::test]
async fn a_performed_accept_owners_slides_the_window() {
    let world = setup().await;
    world.drifted_widgets("* @carol\n").await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;
    let before = world.closes_at(&alice).await;
    assert_eq!(before, t0() + WINDOW);
    world.clock.advance(10 * MINUTE);
    world
        .accept_owners(&alice, WIDGETS, WireBranch::Default, &c(3))
        .await
        .expect("alice accepts the owners");
    assert_eq!(world.window_at(&alice).await, Some(t0() + 10 * MINUTE));
    let after = world.closes_at(&alice).await;
    assert_eq!(after, t0() + 10 * MINUTE + WINDOW);
    assert!(after > before);
}

/// Waiting advisory locks on the lock the holding connection holds, as seen by that connection.
const WAITERS_ON_HELD: &str = "SELECT count(*) FROM pg_locks w JOIN pg_locks h \
     ON h.locktype = 'advisory' AND h.granted AND h.pid = pg_backend_pid() \
     AND w.classid = h.classid AND w.objid = h.objid AND w.objsubid = h.objsubid \
     WHERE w.locktype = 'advisory' AND NOT w.granted";

/// Every waiting advisory lock.
const ADVISORY_WAITERS: &str =
    "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted";

#[tokio::test]
async fn a_window_that_closes_while_the_write_waits_answers_confirm() {
    let world = setup().await;
    world.drifted_widgets("* @carol\n").await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;
    let before = world.table().await;
    let window_at = world.window_at(&alice).await;
    // The test holds widgets' accepted-state lock, as a recompute writing would.
    world
        .admin
        .batch_execute("BEGIN")
        .await
        .expect("the holding transaction begins");
    world
        .admin
        .execute(
            "SELECT pg_advisory_xact_lock($1::integer, hashtext($2::text))",
            &[&ACCEPTED_LOCK_CLASS, &"widgets"],
        )
        .await
        .expect("the test takes the lock");
    // The steady drifted row: the admin check's recompute changes nothing, so it takes no
    // advisory lock, and a read through it completes while the test holds the lock.
    let read = tokio::time::timeout(Duration::from_secs(5), world.get(&alice, WIDGETS))
        .await
        .expect("the recompute takes no advisory lock");
    read.expect("alice reads the state");
    let waiting: i64 = world
        .admin
        .query_one(ADVISORY_WAITERS, &[])
        .await
        .expect("pg_locks reads")
        .get(0);
    assert_eq!(waiting, 0, "nothing waits on an advisory lock");
    let service = world.service.clone();
    let token = alice.token.clone();
    let call = tokio::spawn(async move {
        service
            .accept_owners(with_bearer(
                AcceptOwnersRequest {
                    repository: WIDGETS.to_owned(),
                    branch: WireBranch::Default as i32,
                    commit: c(3).0,
                },
                &token,
            ))
            .await
            .map(drop)
    });
    let mut waited = false;
    for _ in 0..250 {
        let on_held: i64 = world
            .admin
            .query_one(WAITERS_ON_HELD, &[])
            .await
            .expect("pg_locks reads")
            .get(0);
        if on_held > 0 {
            let all: i64 = world
                .admin
                .query_one(ADVISORY_WAITERS, &[])
                .await
                .expect("pg_locks reads")
                .get(0);
            assert_eq!((on_held, all), (1, 1), "the only wait is on the held lock");
            waited = true;
            break;
        }
        assert!(!call.is_finished(), "the call answered without waiting");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(waited, "the call waits on the lock the test holds");
    // The window closes after the admin check answered allowed, before the write.
    world.clock.advance(WINDOW + MINUTE);
    world
        .admin
        .batch_execute("COMMIT")
        .await
        .expect("the holding transaction commits");
    let answered = call.await.expect("the call runs");
    assert_confirm(&answered.expect_err("the window closed before the write"));
    assert_eq!(world.table().await, before);
    assert_eq!(world.window_at(&alice).await, window_at);
}

#[tokio::test]
async fn an_unavailable_read_answers_unavailable_and_records_nothing() {
    let world = setup().await;
    world.drifted_widgets("* @carol\n").await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;
    let before = world.table().await;
    world.widgets.fail(Some("file_text"));
    let failed = world
        .get(&alice, WIDGETS)
        .await
        .expect_err("the diff read fails");
    assert_eq!(failed.code(), Code::Unavailable, "{failed:?}");
    assert!(
        failed
            .message()
            .starts_with("a read the accepted state rests on is unavailable"),
        "{failed:?}"
    );
    world.widgets.fail(Some("branch_head"));
    let failed = world
        .accept_owners(&alice, WIDGETS, WireBranch::Default, &c(3))
        .await
        .expect_err("the head read fails");
    assert_eq!(failed.code(), Code::Unavailable, "{failed:?}");
    assert_eq!(world.table().await, before);
    assert_eq!(world.window_at(&alice).await, Some(t0()));
}

#[tokio::test]
async fn a_commit_other_than_the_head_records_nothing() {
    let world = setup().await;
    world.drifted_widgets("* @carol\n").await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;
    let before = world.table().await;
    world.clock.advance(MINUTE);
    let refused = world
        .accept_owners(&alice, WIDGETS, WireBranch::Default, &c(2))
        .await
        .expect_err("c(2) is not the head");
    assert_eq!(refused.code(), Code::FailedPrecondition, "{refused:?}");
    assert_eq!(world.table().await, before);
    assert_eq!(
        world.window_at(&alice).await,
        Some(t0()),
        "the window did not slide"
    );
}

#[tokio::test]
async fn an_unspecified_branch_is_invalid_and_a_settings_branch_on_the_default_one_is_refused() {
    let world = setup().await;
    world.drifted_widgets("* @carol\n").await;
    let alice = world.sign_in("alice", true).await;
    world.open_window(&alice).await;
    let before = world.table().await;
    let invalid = world
        .accept_owners(&alice, WIDGETS, WireBranch::Unspecified, &c(3))
        .await
        .expect_err("the branch is unspecified");
    assert_eq!(invalid.code(), Code::InvalidArgument, "{invalid:?}");
    let settings = world
        .accept_owners(&alice, WIDGETS, WireBranch::Settings, &c(3))
        .await
        .expect_err("the settings location is on the default branch");
    assert_eq!(settings.code(), Code::FailedPrecondition, "{settings:?}");
    let invalid = world
        .get(&alice, "widgets")
        .await
        .expect_err("the repository is not owner/name");
    assert_eq!(invalid.code(), Code::InvalidArgument, "{invalid:?}");
    let missing = world
        .get(&alice, "acme/elsewhere")
        .await
        .expect_err("no project serves the repository");
    assert_eq!(missing.code(), Code::NotFound, "{missing:?}");
    assert_eq!(world.table().await, before);
}

#[tokio::test]
async fn without_the_keeper_every_read_is_unavailable() {
    let world = setup_with(config(""), false).await;
    let alice = world.sign_in("alice", true).await;
    let mallory = world.sign_in("mallory", true).await;
    let ops = world.sign_in("ops", false).await;
    world.open_window(&alice).await;
    world.open_window(&mallory).await;
    world.open_window(&ops).await;
    let failed = world
        .get(&alice, WIDGETS)
        .await
        .expect_err("no read is served");
    assert_eq!(failed.code(), Code::Unavailable, "{failed:?}");
    let refused = world
        .accept_owners(&mallory, WIDGETS, WireBranch::Default, &c(1))
        .await
        .expect_err("mallory is no bootstrap operator");
    assert_insufficient_role(&refused);
    let failed = world
        .accept_owners(&ops, WIDGETS, WireBranch::Default, &c(1))
        .await
        .expect_err("the head read is unavailable");
    assert_eq!(failed.code(), Code::Unavailable, "{failed:?}");
    assert_eq!(world.table().await, Vec::<String>::new());
    world.accept(widgets(), &c(1), GITHUB_POLICY, None).await;
    let before = world.table().await;
    let failed = world
        .get(&alice, WIDGETS)
        .await
        .expect_err("no read is served");
    assert_eq!(failed.code(), Code::Unavailable, "{failed:?}");
    let failed = world
        .accept_owners(&alice, WIDGETS, WireBranch::Default, &c(1))
        .await
        .expect_err("the admin check's reads are unavailable");
    assert_eq!(failed.code(), Code::Unavailable, "{failed:?}");
    assert_eq!(world.table().await, before);
}

/// The conflict of a settings `ci` entry read at `c(5)`.
fn ci_conflict() -> ProviderConflict {
    ProviderConflict {
        commit: c(5).0,
        provider_ids: vec![PROVIDER.to_owned()],
    }
}

#[tokio::test]
async fn the_config_repositorys_project_shows_its_provider_conflict_on_the_default_entry() {
    let world = setup().await;
    world.steady_widgets().await;
    world
        .gadgets
        .line(None, &[c(1)])
        .codeowners(&c(1), "* @bob\n")
        .head(MAIN, &c(1));
    world.accept(gadgets(), &c(1), GITHUB_POLICY, None).await;
    let alice = world.sign_in("alice", true).await;
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    assert_eq!(
        default_branch(&shown).provider_conflict,
        None,
        "nothing conflicts before the read"
    );

    world.serve_conflicting_settings(&c(5));
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    assert_eq!(
        default_branch(&shown).provider_conflict,
        Some(ci_conflict()),
        "the settings location is on the default branch, whose entry carries the conflict"
    );
    let shown = world
        .get(&alice, GADGETS)
        .await
        .expect("alice reads the state");
    assert_eq!(
        default_branch(&shown).provider_conflict,
        None,
        "gadgets is not the config repository"
    );

    world.service.login_providers().clear_settings();
    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    assert_eq!(
        default_branch(&shown).provider_conflict,
        None,
        "the cleared settings hold no conflict"
    );
}

#[tokio::test]
async fn a_separate_settings_branch_carries_the_provider_conflict() {
    let world = setup_with(config_with_settings_ref(), true).await;
    world
        .widgets
        .line(None, &[c(1)])
        .codeowners(&c(1), "* @alice\n")
        .head(MAIN, &c(1))
        .line(Some(&c(1)), &[c(11)])
        .codeowners(&c(11), "* @carol\n")
        .head(SETTINGS, &c(11));
    world.accept(widgets(), &c(1), GITHUB_POLICY, None).await;
    world
        .accept_branch(
            widgets(),
            AcceptedBranch::Settings,
            &c(11),
            GITHUB_POLICY,
            None,
        )
        .await;
    let alice = world.sign_in("alice", true).await;
    world.serve_conflicting_settings(&c(5));

    let shown = world
        .get(&alice, WIDGETS)
        .await
        .expect("alice reads the state");
    assert_eq!(shown.branches.len(), 2, "{shown:?}");
    let default = &shown.branches[0];
    assert_eq!(default.branch, WireBranch::Default as i32);
    assert_eq!(
        default.provider_conflict, None,
        "the default branch does not hold the settings location"
    );
    let settings = &shown.branches[1];
    assert_eq!(settings.branch, WireBranch::Settings as i32);
    assert_eq!(settings.accepted_commit, c(11).0);
    assert_eq!(
        settings.provider_conflict,
        Some(ci_conflict()),
        "the conflict keeps its own commit"
    );
}
