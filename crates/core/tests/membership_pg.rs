//! The membership hook against Postgres, over the documented-payload fixtures of the `member`,
//! `membership`, `organization` and `team` deliveries: an organisation removal revokes only
//! the sessions that organisation admitted, its name differently cased, and drops only that
//! person's entries on the organisation's served repositories; each other change drops exactly
//! its key's RepoRole entries; each appends one `availability.role_changed` per affected served
//! repository in the same transaction; a change that affects nothing opens no transaction; and
//! a second run revokes nothing new and appends the events again. No real credential or network
//! is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::auth_service::{MembershipChanges, MembershipEffects};
use mintswarm_core::auth_store::{identities, repo_roles, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{MembershipChange, ROLE_CHANGED_KIND, membership_change};
use mintswarm_domain::auth::{ClientKindName, GitHubSessionFacts, Identity, Session, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProviderId, SessionId};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::watch::v1::WatchEvent;
use mintswarm_proto::watch::v1::watch_event::Body;
use prost::Message as _;
use serde_json::Value;
use tokio_postgres::{Client, NoTls};

/// The person the fixtures name.
const PERSON: i64 = 1_000_001;
/// Another member of the organisation.
const OTHER: i64 = 1_000_002;

/// The organisation's served repositories, in ASCII lower case.
const WIDGETS: &str = "placeholder-org/widgets";
const GADGETS: &str = "placeholder-org/gadgets";
/// A served repository of another owner.
const ELSEWHERE: &str = "elsewhere/tools";

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn now() -> SystemTime {
    at(1_800_000_000)
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// The delivery `tests/fixtures/webhooks/<name>.json`.
fn fixture(name: &str) -> Value {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("the fixture is JSON")
}

/// The change the fixture `name` of `event` makes.
fn change(event: &str, name: &str) -> MembershipChange {
    membership_change(event, &fixture(name)).expect("the fixture is a membership change")
}

/// The hook over the served repositories, spelt as a configuration might spell them.
fn changes() -> MembershipChanges {
    MembershipChanges::new([
        "Placeholder-Org/Widgets".to_owned(),
        GADGETS.to_owned(),
        ELSEWHERE.to_owned(),
        GADGETS.to_owned(),
    ])
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
}

/// A migrated database with two identities, their github sessions and RepoRole entries for both
/// people on every served repository.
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
    let pool = pool_on(&db);
    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    for id in ["identity-1", "identity-2"] {
        identities::insert(
            &tx,
            &Identity {
                id: IdentityId(id.to_owned()),
                display_name: format!("person {id}"),
                created_at: now(),
                disabled: false,
            },
        )
        .await
        .expect("the identity is stored");
    }
    for (id, identity, user, organisation) in [
        (
            "org-admitted",
            "identity-1",
            PERSON,
            Some("Placeholder-Org"),
        ),
        ("other-org", "identity-1", PERSON, Some("other-org")),
        ("login-list", "identity-1", PERSON, None),
        ("role", "identity-1", PERSON, None),
        ("other-person", "identity-2", OTHER, Some("placeholder-org")),
    ] {
        sessions::insert(&tx, &session(id, identity, user, organisation))
            .await
            .expect("the session is stored");
    }
    for repository in [WIDGETS, GADGETS, ELSEWHERE] {
        for user in [PERSON, OTHER] {
            repo_roles::upsert(&tx, repository, &GitHubUserId(user), RepoRole::Write, now())
                .await
                .expect("the entry is stored");
        }
    }
    tx.commit().await.expect("the transaction commits");
    World {
        _db: db,
        pool,
        admin,
    }
}

/// A github session `id` of `identity` for GitHub user `user`, admitted by `organisation` when
/// one is given.
fn session(id: &str, identity: &str, user: i64, organisation: Option<&str>) -> Session {
    Session {
        id: SessionId(id.to_owned()),
        token_hash: TokenHash::of(id.as_bytes()),
        identity: IdentityId(identity.to_owned()),
        provider: ProviderId("github".to_owned()),
        client_kind: ClientKindName("CLIENT_KIND_CLI".to_owned()),
        host: Some("laptop".to_owned()),
        created_at: now(),
        last_seen: now(),
        idle_limit: Duration::from_secs(24 * 60 * 60),
        absolute_expiry: at(1_801_000_000),
        revoked_at: None,
        login_fresh_at: Some(now()),
        admin_window_at: None,
        admin_purpose: None,
        admin_window_opener: None,
        admitted_at: Some(now()),
        interactive: true,
        github: Some(GitHubSessionFacts {
            user: GitHubUserId(user),
            login: format!("user{user}"),
            organisation: organisation.map(str::to_owned),
        }),
    }
}

impl World {
    /// Applies `change` at `at`.
    async fn apply(&self, change: &MembershipChange, at: SystemTime) -> MembershipEffects {
        changes()
            .apply(&self.pool, change, at)
            .await
            .expect("the change applies")
    }

    /// The revoked sessions, by id, with their revocation times.
    async fn revoked(&self) -> Vec<(String, SystemTime)> {
        self.admin
            .query(
                "SELECT id, revoked_at FROM mintswarm.sessions \
                 WHERE revoked_at IS NOT NULL ORDER BY id",
                &[],
            )
            .await
            .expect("the sessions read")
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
    }

    /// The RepoRole entries left, as (repository, user), in order.
    async fn entries(&self) -> Vec<(String, i64)> {
        self.admin
            .query(
                "SELECT repository, github_user FROM mintswarm.repo_roles \
                 ORDER BY repository, github_user",
                &[],
            )
            .await
            .expect("the entries read")
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
    }

    /// The repository of each `availability.role_changed` event in the watch log, in log
    /// order, decoded from its envelope.
    async fn role_events(&self) -> Vec<String> {
        self.admin
            .query(
                "SELECT envelope, delivery FROM mintswarm.watch_log WHERE kind = $1 ORDER BY id",
                &[&ROLE_CHANGED_KIND],
            )
            .await
            .expect("the watch log reads")
            .into_iter()
            .map(|row| {
                let envelope: Vec<u8> = row.get(0);
                let delivery: Option<String> = row.get(1);
                assert_eq!(delivery, None, "no delivery key");
                let event = WatchEvent::decode(envelope.as_slice()).expect("the envelope decodes");
                assert!(
                    matches!(event.body, Some(Body::RoleChanged(_))),
                    "{:?}",
                    event.body
                );
                event.subject.expect("a subject").repository
            })
            .collect()
    }

    /// How many events the watch log holds.
    async fn events(&self) -> i64 {
        self.admin
            .query_one("SELECT count(*) FROM mintswarm.watch_log", &[])
            .await
            .expect("the watch log reads")
            .get(0)
    }
}

/// Every entry but those of `user` on `repositories`.
fn all_but(user: i64, repositories: &[&str]) -> Vec<(String, i64)> {
    all_entries()
        .into_iter()
        .filter(|(repository, owner)| {
            !(*owner == user && repositories.contains(&repository.as_str()))
        })
        .collect()
}

/// Every seeded entry, in order.
fn all_entries() -> Vec<(String, i64)> {
    let mut entries: Vec<(String, i64)> = [WIDGETS, GADGETS, ELSEWHERE]
        .into_iter()
        .flat_map(|repository| [PERSON, OTHER].map(|user| (repository.to_owned(), user)))
        .collect();
    entries.sort();
    entries
}

#[tokio::test]
async fn a_removal_revokes_only_the_sessions_that_organisation_admitted() {
    let world = setup().await;
    let removal = change("organization", "organization.member_removed");
    let effects = world.apply(&removal, at(1_800_000_100)).await;
    assert_eq!(
        effects,
        MembershipEffects {
            revoked: 1,
            dropped: 2,
            repositories: vec![GADGETS.to_owned(), WIDGETS.to_owned()],
        }
    );
    assert_eq!(
        world.revoked().await,
        [("org-admitted".to_owned(), at(1_800_000_100))]
    );
    assert_eq!(world.entries().await, all_but(PERSON, &[WIDGETS, GADGETS]));
    assert_eq!(world.role_events().await, [GADGETS, WIDGETS]);

    let again = world.apply(&removal, at(1_800_000_200)).await;
    assert_eq!(again.revoked, 0, "a redelivery revokes nothing new");
    assert_eq!(again.dropped, 0);
    assert_eq!(
        world.revoked().await,
        [("org-admitted".to_owned(), at(1_800_000_100))],
        "the earlier revocation is kept"
    );
    assert_eq!(
        world.role_events().await,
        [GADGETS, WIDGETS, GADGETS, WIDGETS],
        "a redelivery appends the events again"
    );
}

#[tokio::test]
async fn a_team_membership_change_drops_the_person_on_the_organisation_and_revokes_nothing() {
    let world = setup().await;
    let effects = world
        .apply(&change("membership", "membership.removed"), now())
        .await;
    assert_eq!(effects.revoked, 0);
    assert_eq!(effects.dropped, 2);
    assert!(world.revoked().await.is_empty());
    assert_eq!(world.entries().await, all_but(PERSON, &[WIDGETS, GADGETS]));
    assert_eq!(world.role_events().await, [GADGETS, WIDGETS]);
}

#[tokio::test]
async fn a_collaborator_change_drops_its_entry_on_its_repository() {
    let world = setup().await;
    let effects = world.apply(&change("member", "member.edited"), now()).await;
    assert_eq!(effects.dropped, 1);
    assert!(world.revoked().await.is_empty());
    assert_eq!(world.entries().await, all_but(PERSON, &[WIDGETS]));
    assert_eq!(world.role_events().await, [WIDGETS]);
}

#[tokio::test]
async fn a_team_change_on_a_repository_drops_every_entry_of_it() {
    let world = setup().await;
    let effects = world
        .apply(&change("team", "team.added_to_repository"), now())
        .await;
    assert_eq!(effects.dropped, 2);
    let left: Vec<(String, i64)> = all_entries()
        .into_iter()
        .filter(|(repository, _)| repository != WIDGETS)
        .collect();
    assert_eq!(world.entries().await, left);
    assert_eq!(world.role_events().await, [WIDGETS]);
}

#[tokio::test]
async fn a_team_change_across_the_organisation_drops_every_entry_of_its_repositories() {
    let world = setup().await;
    let effects = world
        .apply(
            &MembershipChange::Organisation {
                organisation: "PLACEHOLDER-ORG".to_owned(),
            },
            now(),
        )
        .await;
    assert_eq!(effects.dropped, 4);
    let left: Vec<(String, i64)> = all_entries()
        .into_iter()
        .filter(|(repository, _)| repository == ELSEWHERE)
        .collect();
    assert_eq!(world.entries().await, left);
    assert_eq!(world.role_events().await, [GADGETS, WIDGETS]);
}

#[tokio::test]
async fn a_change_outside_the_served_repositories_changes_nothing() {
    let world = setup().await;
    let before = world.events().await;
    for change in [
        MembershipChange::Collaborator {
            repository: "placeholder-org/unserved".to_owned(),
            user: 1_000_001,
        },
        MembershipChange::Repository {
            repository: "placeholder-org/unserved".to_owned(),
        },
        MembershipChange::Organisation {
            organisation: "unserved-org".to_owned(),
        },
        MembershipChange::OrganisationMember {
            organisation: "unserved-org".to_owned(),
            user: 1_000_001,
        },
    ] {
        assert_eq!(
            world.apply(&change, now()).await,
            MembershipEffects::default(),
            "{change:?}"
        );
    }
    assert_eq!(world.entries().await, all_entries());
    assert_eq!(world.events().await, before);
}

#[tokio::test]
async fn a_removal_from_an_organisation_with_no_served_repository_still_revokes() {
    let world = setup().await;
    let effects = world
        .apply(
            &MembershipChange::OrganisationRemoval {
                organisation: "Other-Org".to_owned(),
                user: 1_000_001,
            },
            at(1_800_000_100),
        )
        .await;
    assert_eq!(
        effects,
        MembershipEffects {
            revoked: 1,
            dropped: 0,
            repositories: Vec::new(),
        }
    );
    assert_eq!(
        world.revoked().await,
        [("other-org".to_owned(), at(1_800_000_100))]
    );
    assert_eq!(world.entries().await, all_entries());
    assert!(world.role_events().await.is_empty());
}

#[tokio::test]
async fn the_hook_applies_its_change() {
    let world = setup().await;
    let hook = changes().hook(world.pool.clone());
    hook(change("organization", "organization.member_removed"))
        .await
        .expect("the hook applies the change");
    assert_eq!(world.revoked().await.len(), 1);
    assert_eq!(world.role_events().await, [GADGETS, WIDGETS]);
}
