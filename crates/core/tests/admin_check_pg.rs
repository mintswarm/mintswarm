//! The admin check against Postgres, over a config of two projects, `acme/widgets` the config
//! repository and `acme/gadgets`, with a github, a token and an oidc login provider and one
//! bootstrap operator entry of each kind: each entry matched through its own provider's session
//! and refused for another identity, another kind with the same subject and a GitHub link alone;
//! the bootstrap fallback in force with no accepted state, under a team-only rule and under a
//! login that cannot write, and over once a config owner resolves; a repository administrator's
//! actions; config owners with a `revoked` or `refresh_failed` link holding no role; `confirm`
//! outside the admin window; the recompute before each answer; no read before a refusal of the
//! request; installation-wide actions resting on the config repository's project alone; and
//! unavailable reads answering unavailable with every row as it was. The ownership reads are a scripted `FakeOwnership`; no real credential or network is
//! used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{PlaneConfig, load_plane_config};
use mintswarm_core::accepted_states::{DefaultNames, PlacementReads};
use mintswarm_core::admin_check::{AdminAnswer, AdminCheck, AdminRefusal, FallbackState, Via};
use mintswarm_core::admin_window::purpose;
use mintswarm_core::auth_store::{accepted, bindings, identities, links, sessions};
use mintswarm_core::ext::{PgTx, SingleTenant, TenantId};
use mintswarm_core::migrations;
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, AdminWindowOpener,
    ClientKindName, GitHubLink, Identity, LinkStateName, LoginBinding, OwnershipChanges, SecretRef,
    Session, TokenHash,
};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProjectId, ProviderId, RevId, SessionId};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::auth::v1::{ActionKind, AvailabilityState};
use tokio_postgres::{Client, NoTls};

const WIDGETS: &str = "acme/widgets";
const GADGETS: &str = "acme/gadgets";
const MAIN: &str = "main";
const GITHUB_PROVIDER: &str = "gh";
const TOKEN_PROVIDER: &str = "ci";
const OIDC_PROVIDER: &str = "sso";

const CONFIG: &str = "\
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
  admin_window: 1800
providers:
  gh:
    kind: github
    admission: { role: write }
  ci:
    kind: token
  sso:
    kind: oidc
    issuer: https://idp.example
    client_id: mintswarm
    admission: { claims: { groups: [ops] } }
bootstrap_operators:
  - github:12345
  - token:ops
  - oidc:https://idp.example#ops-sub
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

const GITHUB_POLICY: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};

/// The five plane administration values.
const PLANE: [ActionKind; 5] = [
    ActionKind::AcceptOwners,
    ActionKind::RunnerRegistrationToken,
    ActionKind::LoginToken,
    ActionKind::RevokeAnySession,
    ActionKind::PlaneSettings,
];

const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn now() -> SystemTime {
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

fn config() -> PlaneConfig {
    load_plane_config(CONFIG, |_| None).expect("the settings load")
}

/// A repository whose default branch `main` is at its root `c(1)`, whose CODEOWNERS is
/// `codeowners`.
fn repo(codeowners: &str) -> Arc<FakeOwnership> {
    let repo = Arc::new(FakeOwnership::new(MAIN));
    repo.line(None, &[c(1)])
        .codeowners(&c(1), codeowners)
        .head(MAIN, &c(1));
    repo
}

fn reads(repo: &Arc<FakeOwnership>) -> PlacementReads {
    PlacementReads {
        default: Arc::clone(repo) as _,
        settings: Arc::clone(repo) as _,
    }
}

/// The test's database, pool and plain connection, with both projects stored and the
/// repositories' fake reads.
struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    widgets: Arc<FakeOwnership>,
    gadgets: Arc<FakeOwnership>,
}

async fn setup() -> World {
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
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let widgets = repo("* @bob\n");
    widgets.role("bob", RepoRole::Write);
    let gadgets = repo("* @carol\n");
    gadgets.role("carol", RepoRole::Write);
    World {
        _db: db,
        pool,
        admin,
        widgets,
        gadgets,
    }
}

/// How a test person signs in.
struct Person<'a> {
    id: &'a str,
    provider: &'a str,
    subject: &'a str,
    /// The GitHub link's user id and login, when the person is linked.
    link: Option<(i64, &'a str)>,
}

impl World {
    /// The check with both projects' reads.
    fn check(&self) -> AdminCheck {
        self.check_with(BTreeMap::from([
            (widgets(), reads(&self.widgets)),
            (gadgets(), reads(&self.gadgets)),
        ]))
    }

    fn check_with(&self, reads: BTreeMap<ProjectId, PlacementReads>) -> AdminCheck {
        AdminCheck::new(self.pool.clone(), &config(), DefaultNames::default(), reads)
    }

    async fn begin(&self) -> PgTx {
        PgTx::begin(&self.pool).await.expect("a transaction begins")
    }

    /// Stores `project`'s default row at `commit` under `github`.
    async fn accept(&self, project: ProjectId, commit: &RevId) {
        let tx = self.begin().await;
        accepted::upsert(
            &tx,
            &AcceptedState {
                project,
                branch: AcceptedBranch::Default,
                commit: commit.clone(),
                origin: AcceptanceOrigin::Onboarding {
                    operator: "root".to_owned(),
                },
                policy: GITHUB_POLICY,
                drift: None,
            },
        )
        .await
        .expect("the state is stored");
        tx.commit().await.expect("the transaction commits");
    }

    /// Stores `person`'s identity, binding, link and a session whose admin window opened a
    /// minute ago for every purpose; the session as stored.
    async fn sign_in(&self, person: &Person<'_>) -> Session {
        let identity = IdentityId(person.id.to_owned());
        let tx = self.begin().await;
        identities::insert(
            &tx,
            &Identity {
                id: identity.clone(),
                display_name: person.id.to_owned(),
                created_at: now() - DAY,
                disabled: false,
            },
        )
        .await
        .expect("the identity is stored");
        bindings::insert(
            &tx,
            &LoginBinding {
                provider: ProviderId(person.provider.to_owned()),
                subject: person.subject.to_owned(),
                identity: identity.clone(),
            },
        )
        .await
        .expect("the binding is stored");
        if let Some((user, login)) = person.link {
            links::insert(
                &tx,
                &TenantId(SingleTenant::TENANT.to_owned()),
                &GitHubLink {
                    identity: identity.clone(),
                    github_user: GitHubUserId(user),
                    login: login.to_owned(),
                    app_id: 42,
                    token_ref: SecretRef(format!("github-link/{}", person.id)),
                    authorised_at: now() - DAY,
                    state: LinkStateName("LINK_STATE_ACTIVE".to_owned()),
                },
            )
            .await
            .expect("the link is stored");
        }
        let session = Session {
            id: SessionId(format!("session-{}", person.id)),
            token_hash: TokenHash::of(person.id.as_bytes()),
            identity,
            provider: ProviderId(person.provider.to_owned()),
            client_kind: ClientKindName("CLIENT_KIND_CLI".to_owned()),
            host: None,
            created_at: now() - DAY,
            last_seen: now(),
            idle_limit: DAY,
            absolute_expiry: now() + DAY,
            revoked_at: None,
            login_fresh_at: Some(now() - MINUTE),
            admin_window_at: Some(now() - MINUTE),
            admin_purpose: None,
            admin_window_opener: Some(AdminWindowOpener::HostConfirmation),
            admitted_at: Some(now()),
            interactive: person.provider != TOKEN_PROVIDER,
            github: None,
        };
        sessions::insert(&tx, &session)
            .await
            .expect("the session is stored");
        tx.commit().await.expect("the transaction commits");
        session
    }

    /// The stored session `id`.
    async fn session(&self, id: &SessionId) -> Session {
        let tx = self.begin().await;
        let found = sessions::find(&tx, id)
            .await
            .expect("the session reads")
            .expect("the session is stored");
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

    /// Sets the state of `person`'s link to `state`, a `LINK_STATE_` value name.
    async fn set_link_state(&self, person: &Person<'_>, state: &str) {
        let updated = self
            .admin
            .execute(
                "UPDATE mintswarm.github_links SET state = $2 WHERE identity = $1",
                &[&person.id, &state],
            )
            .await
            .expect("the link updates");
        assert_eq!(updated, 1, "{} has a link", person.id);
    }

    /// The default row of `project`.
    async fn default_row(&self, project: &ProjectId) -> Option<AcceptedState> {
        let tx = self.begin().await;
        let found = accepted::find(&tx, project, AcceptedBranch::Default)
            .await
            .expect("the state reads");
        tx.commit().await.expect("the transaction commits");
        found
    }
}

/// The three bootstrap operators, each through its own provider.
const OPERATORS: [Person<'static>; 3] = [
    Person {
        id: "gh-ops",
        provider: GITHUB_PROVIDER,
        subject: "12345",
        link: Some((12345, "ops-user")),
    },
    Person {
        id: "token-ops",
        provider: TOKEN_PROVIDER,
        subject: "ops",
        link: None,
    },
    Person {
        id: "oidc-ops",
        provider: OIDC_PROVIDER,
        subject: "https://idp.example#ops-sub",
        link: None,
    },
];

const BOB: Person<'static> = Person {
    id: "bob",
    provider: GITHUB_PROVIDER,
    subject: "111",
    link: Some((111, "Bob")),
};

const CAROL: Person<'static> = Person {
    id: "carol",
    provider: GITHUB_PROVIDER,
    subject: "222",
    link: Some((222, "carol")),
};

const DAVE: Person<'static> = Person {
    id: "dave",
    provider: GITHUB_PROVIDER,
    subject: "333",
    link: Some((333, "dave")),
};

async fn answer(
    check: &AdminCheck,
    session: &Session,
    action: ActionKind,
    repository: &str,
) -> AdminAnswer {
    check
        .check(session, action, repository, Via::PlaneRecord, now())
        .await
        .expect("the check answers")
}

const NOT_ADMINISTRATOR: AdminAnswer = AdminAnswer::Refused(AdminRefusal::NotAdministrator);

#[tokio::test]
async fn each_bootstrap_operator_kind_is_allowed_through_its_own_provider_with_no_accepted_state() {
    let world = setup().await;
    let check = world.check();
    for person in &OPERATORS {
        let session = world.sign_in(person).await;
        for action in PLANE {
            assert_eq!(
                answer(&check, &session, action, WIDGETS).await,
                AdminAnswer::Allowed,
                "{} {action:?}",
                person.id
            );
        }
        for action in PLANE.into_iter().filter(|a| *a != ActionKind::AcceptOwners) {
            assert_eq!(
                answer(&check, &session, action, GADGETS).await,
                AdminAnswer::Allowed,
                "{} {action:?} on gadgets",
                person.id
            );
        }
        assert_eq!(
            answer(&check, &session, ActionKind::AcceptOwners, GADGETS).await,
            NOT_ADMINISTRATOR,
            "{} accept_owners on gadgets",
            person.id
        );
    }
    assert_eq!(world.widgets.calls(), Vec::<String>::new());
    assert_eq!(world.gadgets.calls(), Vec::<String>::new());
    assert_eq!(world.table().await, Vec::<String>::new());
    assert_eq!(
        check.bootstrap_fallback().await.expect("it answers"),
        FallbackState::InForce
    );
}

#[tokio::test]
async fn another_identity_or_kind_or_a_link_alone_is_no_bootstrap_operator() {
    let strangers = [
        Person {
            id: "gh-other",
            provider: GITHUB_PROVIDER,
            subject: "67890",
            link: Some((67890, "other")),
        },
        Person {
            id: "token-other",
            provider: TOKEN_PROVIDER,
            subject: "other",
            link: None,
        },
        Person {
            id: "oidc-other",
            provider: OIDC_PROVIDER,
            subject: "https://idp.example#other",
            link: None,
        },
        // Another kind with the github entry's subject.
        Person {
            id: "token-12345",
            provider: TOKEN_PROVIDER,
            subject: "12345",
            link: None,
        },
        Person {
            id: "oidc-12345",
            provider: OIDC_PROVIDER,
            subject: "12345",
            link: None,
        },
    ];
    let world = setup().await;
    let check = world.check();
    for person in &strangers {
        let session = world.sign_in(person).await;
        for action in PLANE {
            assert_eq!(
                answer(&check, &session, action, WIDGETS).await,
                NOT_ADMINISTRATOR,
                "{} {action:?}",
                person.id
            );
        }
    }
    // A GitHub link with the github entry's user id, on a session of another kind. One world
    // each, since a GitHub user links to one identity.
    for (id, provider, subject) in [
        ("oidc-linked", OIDC_PROVIDER, "https://idp.example#linked"),
        ("token-linked", TOKEN_PROVIDER, "linked"),
    ] {
        let world = setup().await;
        let check = world.check();
        let session = world
            .sign_in(&Person {
                id,
                provider,
                subject,
                link: Some((12345, "ops-user")),
            })
            .await;
        for action in PLANE {
            assert_eq!(
                answer(&check, &session, action, WIDGETS).await,
                NOT_ADMINISTRATOR,
                "{id} {action:?}"
            );
        }
    }
}

#[tokio::test]
async fn the_fallback_holds_under_a_team_only_rule_and_a_login_that_cannot_write() {
    for (codeowners, role) in [
        (".mintswarm/config.yaml @acme/admins\n", None),
        ("* @reader\n", Some(("reader", RepoRole::Read))),
    ] {
        let world = setup().await;
        world.widgets.codeowners(&c(1), codeowners);
        if let Some((login, role)) = role {
            world.widgets.role(login, role);
        }
        world.accept(widgets(), &c(1)).await;
        let check = world.check();
        let session = world.sign_in(&OPERATORS[0]).await;
        for action in PLANE {
            assert_eq!(
                answer(&check, &session, action, WIDGETS).await,
                AdminAnswer::Allowed,
                "{codeowners:?} {action:?}"
            );
        }
        assert_eq!(
            check.bootstrap_fallback().await.expect("it answers"),
            FallbackState::InForce
        );
    }
}

#[tokio::test]
async fn a_bootstrap_operator_is_allowed_with_no_reads_and_no_accepted_state() {
    let world = setup().await;
    let check = world.check_with(BTreeMap::new());
    let session = world.sign_in(&OPERATORS[0]).await;
    for action in PLANE {
        assert_eq!(
            answer(&check, &session, action, WIDGETS).await,
            AdminAnswer::Allowed,
            "{action:?}"
        );
    }
}

#[tokio::test]
async fn a_request_refusal_reads_nothing_and_writes_nothing() {
    let world = setup().await;
    world.accept(widgets(), &c(1)).await;
    let before = world.table().await;
    let check = world.check();
    let session = world.sign_in(&BOB).await;
    assert_eq!(
        answer(&check, &session, ActionKind::Comment, WIDGETS).await,
        AdminAnswer::Refused(AdminRefusal::NotPlaneAdministration)
    );
    assert_eq!(
        answer(&check, &session, ActionKind::PlaneSettings, "acme/unknown").await,
        AdminAnswer::Refused(AdminRefusal::NotServed)
    );
    assert_eq!(world.widgets.calls(), Vec::<String>::new());
    assert_eq!(world.gadgets.calls(), Vec::<String>::new());
    assert_eq!(world.table().await, before);
}

#[tokio::test]
async fn once_a_config_owner_resolves_the_operators_are_refused_and_the_owner_allowed() {
    let world = setup().await;
    world.accept(widgets(), &c(1)).await;
    let check = world.check();
    for person in &OPERATORS {
        let session = world.sign_in(person).await;
        for action in PLANE {
            assert_eq!(
                answer(&check, &session, action, WIDGETS).await,
                NOT_ADMINISTRATOR,
                "{} {action:?}",
                person.id
            );
        }
    }
    // The link login `Bob` matches the owner `bob`, ignoring case.
    let bob = world.sign_in(&BOB).await;
    for repository in [WIDGETS, GADGETS] {
        for action in PLANE {
            assert_eq!(
                answer(&check, &bob, action, repository).await,
                AdminAnswer::Allowed,
                "{repository} {action:?}"
            );
        }
    }
    assert_eq!(
        check.bootstrap_fallback().await.expect("it answers"),
        FallbackState::Over
    );
}

#[tokio::test]
async fn a_repository_administrator_holds_its_own_repository_actions_only() {
    let world = setup().await;
    world.accept(widgets(), &c(1)).await;
    world.accept(gadgets(), &c(1)).await;
    let check = world.check();
    let carol = world.sign_in(&CAROL).await;
    for action in [
        ActionKind::AcceptOwners,
        ActionKind::RunnerRegistrationToken,
        ActionKind::PlaneSettings,
    ] {
        assert_eq!(
            answer(&check, &carol, action, GADGETS).await,
            AdminAnswer::Allowed,
            "{action:?}"
        );
    }
    for action in [ActionKind::RevokeAnySession, ActionKind::LoginToken] {
        assert_eq!(
            answer(&check, &carol, action, GADGETS).await,
            NOT_ADMINISTRATOR,
            "{action:?}"
        );
    }
    for action in PLANE {
        assert_eq!(
            answer(&check, &carol, action, WIDGETS).await,
            NOT_ADMINISTRATOR,
            "{action:?} on widgets"
        );
    }
}

#[tokio::test]
async fn an_allowed_caller_outside_its_window_gets_confirm() {
    let world = setup().await;
    world.accept(widgets(), &c(1)).await;
    let check = world.check();
    let bob = world.sign_in(&BOB).await;
    let closed = Session {
        admin_window_at: None,
        admin_window_opener: None,
        ..bob.clone()
    };
    let other = Session {
        admin_purpose: Some(purpose(ActionKind::LoginToken)),
        ..bob
    };
    for session in [&closed, &other] {
        let answered = answer(&check, session, ActionKind::PlaneSettings, WIDGETS).await;
        assert_eq!(answered, AdminAnswer::Confirm);
        assert_eq!(
            answered
                .availability(ActionKind::PlaneSettings)
                .map(|availability| availability.state),
            Some(AvailabilityState::Confirm as i32)
        );
    }
}

#[tokio::test]
async fn the_check_recomputes_so_a_removed_owner_is_refused_at_once() {
    let world = setup().await;
    world.accept(widgets(), &c(1)).await;
    let check = world.check();
    let bob = world.sign_in(&BOB).await;
    let dave = world.sign_in(&DAVE).await;
    assert_eq!(
        answer(&check, &bob, ActionKind::PlaneSettings, WIDGETS).await,
        AdminAnswer::Allowed
    );
    assert_eq!(
        answer(&check, &dave, ActionKind::PlaneSettings, WIDGETS).await,
        NOT_ADMINISTRATOR
    );
    // A counted CODEOWNERS change, with no push delivered and no loop running.
    world
        .widgets
        .line(Some(&c(1)), &[c(2)])
        .codeowners(&c(2), "* @dave\n")
        .role("dave", RepoRole::Write)
        .head(MAIN, &c(2));
    assert_eq!(
        answer(&check, &bob, ActionKind::PlaneSettings, WIDGETS).await,
        NOT_ADMINISTRATOR
    );
    assert_eq!(
        answer(&check, &dave, ActionKind::PlaneSettings, WIDGETS).await,
        AdminAnswer::Allowed
    );
    assert_eq!(
        world
            .default_row(&widgets())
            .await
            .map(|state| state.commit),
        Some(c(2))
    );
}

#[tokio::test]
async fn unavailable_reads_answer_unavailable_and_change_nothing() {
    // A failed branch head, role or CODEOWNERS read on the config repository's project, and a
    // project with no reads.
    for failing in [Some("branch_head"), Some("role"), Some("codeowners"), None] {
        let world = setup().await;
        world.accept(widgets(), &c(1)).await;
        world.accept(gadgets(), &c(1)).await;
        let check = match failing {
            Some(read) => {
                world.widgets.fail(Some(read));
                world.check()
            }
            None => world.check_with(BTreeMap::from([(gadgets(), reads(&world.gadgets))])),
        };
        let operator = world.sign_in(&OPERATORS[0]).await;
        let bob = world.sign_in(&BOB).await;
        let before = world.table().await;
        assert_eq!(before.len(), 2);
        for session in [&operator, &bob] {
            for repository in [WIDGETS, GADGETS] {
                for action in PLANE {
                    let answered = answer(&check, session, action, repository).await;
                    // Never allowed through the fallback: a failed read is no empty owner list.
                    assert!(
                        matches!(answered, AdminAnswer::Unavailable(_)),
                        "{failing:?} {:?} {action:?} on {repository}: {answered:?}",
                        session.identity
                    );
                    assert_eq!(answered.availability(action), None);
                }
            }
            assert_eq!(
                world.session(&session.id).await.admin_window_at,
                session.admin_window_at
            );
        }
        assert_eq!(world.table().await, before, "{failing:?}");
        assert!(
            matches!(
                check.bootstrap_fallback().await.expect("it answers"),
                FallbackState::Unavailable(_)
            ),
            "{failing:?}"
        );
    }
}

#[tokio::test]
async fn a_config_owner_with_a_revoked_or_refresh_failed_link_holds_no_role() {
    for state in ["LINK_STATE_REVOKED", "LINK_STATE_REFRESH_FAILED"] {
        let world = setup().await;
        world.accept(widgets(), &c(1)).await;
        world.accept(gadgets(), &c(1)).await;
        let check = world.check();
        let bob = world.sign_in(&BOB).await;
        let carol = world.sign_in(&CAROL).await;
        assert_eq!(
            answer(&check, &bob, ActionKind::PlaneSettings, WIDGETS).await,
            AdminAnswer::Allowed
        );
        assert_eq!(
            answer(&check, &carol, ActionKind::PlaneSettings, GADGETS).await,
            AdminAnswer::Allowed
        );
        world.set_link_state(&BOB, state).await;
        world.set_link_state(&CAROL, state).await;
        for repository in [WIDGETS, GADGETS] {
            for action in PLANE {
                for session in [&bob, &carol] {
                    assert_eq!(
                        answer(&check, session, action, repository).await,
                        NOT_ADMINISTRATOR,
                        "{state} {:?} {action:?} on {repository}",
                        session.identity
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn installation_wide_actions_rest_on_the_config_repository_alone() {
    // A failed branch head, role or CODEOWNERS read on the other project, and no reads for it.
    for failing in [Some("branch_head"), Some("role"), Some("codeowners"), None] {
        let world = setup().await;
        world.accept(widgets(), &c(1)).await;
        world.accept(gadgets(), &c(1)).await;
        let check = match failing {
            Some(read) => {
                world.gadgets.fail(Some(read));
                world.check()
            }
            None => world.check_with(BTreeMap::from([(widgets(), reads(&world.widgets))])),
        };
        let read = failing.unwrap_or("none");
        let bob = world.sign_in(&BOB).await;
        let carol = world.sign_in(&CAROL).await;
        let before = world.table().await;
        for action in [ActionKind::LoginToken, ActionKind::RevokeAnySession] {
            for repository in [WIDGETS, GADGETS] {
                assert_eq!(
                    answer(&check, &bob, action, repository).await,
                    AdminAnswer::Allowed,
                    "{read} {action:?} on {repository}"
                );
                assert_eq!(
                    answer(&check, &carol, action, repository).await,
                    NOT_ADMINISTRATOR,
                    "{read} {action:?} on {repository}"
                );
            }
        }
        // An action on the repository itself still rests on its project's reads.
        assert!(matches!(
            answer(&check, &bob, ActionKind::PlaneSettings, GADGETS).await,
            AdminAnswer::Unavailable(_)
        ));
        assert_eq!(world.table().await, before, "{read}");
    }
}
