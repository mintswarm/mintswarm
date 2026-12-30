//! Echo linking over Postgres: ingest with the Postgres linker and a memory watch log, on the
//! recorded review and label fixtures and the derived `issue_comment.created.via_sign_in` and
//! `issues.field_added.by_person` copies, which are not recordings.

#![cfg(all(test, feature = "pg-tests"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::auth_store::{actions, identities, sessions};
use mintswarm_core::echo_links::EchoLinks;
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::watch::{
    AppendOutcome, ECHO_ATTRIBUTE, ECHO_WINDOW, Filter, Ingest, MemoryWatchLog, ProjectSenders,
    Senders, UNMATCHED, WEBHOOK_KIND, WatchLog,
};
use mintswarm_domain::auth::{
    ActionKindName, ActionOutcome, ActionRecord, ActionTarget, ClientKindName, Identity, Session,
    TokenHash,
};
use mintswarm_domain::ids::{ActionId, GitHubUserId, IdentityId, ProjectId, ProviderId, SessionId};
use mintswarm_domain::tracker::Login;
use mintswarm_proto::watch::v1::{ActorClass, WatchEvent, WatchFilter, watch_event};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_postgres::{Client, NoTls};

/// The placeholder sign-in App's id in the derived comment fixture.
const SIGN_IN_APP: u64 = 2_000_001;
const PROJECT: &str = "widgets";
const OTHER_PROJECT: &str = "gadgets";
const REPO: &str = "mintswarm/mintswarm";
/// The recorded `maintainer` account, every fixture's sender.
const MAINTAINER: i64 = 1_000_000;
const COMMENT: &str = "7187926184";
const REVIEW: &str = "6072533687";
const REVIEW_COMMIT: &str = "aed652497eb5ad526455e70e9507157aa587181b";
const IDENTITY: &str = "identity-maintainer";
const SESSION: &str = "session-maintainer";

/// When the records are requested.
fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// `secs` after [`t0`].
fn after(secs: u64) -> SystemTime {
    t0() + Duration::from_secs(secs)
}

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks")
        .join(format!("{name}.json"));
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).expect("the fixture is JSON")
}

fn via_sign_in() -> Value {
    fixture("issue_comment.created.via_sign_in")
}

/// The via-sign-in comment with comment id `id`.
fn comment_with_id(id: u64) -> Value {
    let mut payload = via_sign_in();
    payload["comment"]["id"] = json!(id);
    payload
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    store: Arc<MemoryWatchLog>,
    ingest: Ingest<MemoryWatchLog>,
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

impl World {
    async fn new() -> Self {
        let db = pg::migrated_database(migrations::embedded())
            .await
            .expect("the embedded tree applies")
            .0;
        let pool = pool_on(&db);
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let tx = PgTx::begin(&pool).await.expect("a transaction");
        identities::insert(
            &tx,
            &Identity {
                id: IdentityId(IDENTITY.to_owned()),
                display_name: "maintainer".to_owned(),
                created_at: t0(),
                disabled: false,
            },
        )
        .await
        .expect("the identity is stored");
        sessions::insert(
            &tx,
            &Session {
                id: SessionId(SESSION.to_owned()),
                token_hash: TokenHash::of(b"session-token"),
                identity: IdentityId(IDENTITY.to_owned()),
                provider: ProviderId("github".to_owned()),
                client_kind: ClientKindName("CLIENT_KIND_WEB".to_owned()),
                host: None,
                created_at: t0(),
                last_seen: t0(),
                idle_limit: Duration::from_secs(3600),
                absolute_expiry: after(86_400),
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
        tx.commit().await.expect("the transaction commits");

        let store = Arc::new(MemoryWatchLog::new());
        let project = record(PROJECT, &[(REPO, "main")], REPO);
        let senders = ProjectSenders::new(
            Senders::new(&Trust::default(), Vec::new()),
            ProjectRoutes::new(std::slice::from_ref(&project)).expect("one project"),
        );
        let trust = Trust {
            authors: vec![Login("maintainer".to_owned())],
            ..Trust::default()
        };
        senders.set(project.id(), &trust, TrustPermission::Off);
        let (head, _) = watch::channel(None);
        let ingest = Ingest::new(Arc::clone(&store), Arc::new(head), senders)
            .with_echo_links(EchoLinks::new(pool.clone(), SIGN_IN_APP).hook());
        Self {
            _db: db,
            pool,
            admin,
            store,
            ingest,
        }
    }

    /// Stores `record`, committed.
    async fn insert(&self, record: &ActionRecord) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        actions::insert(&tx, record)
            .await
            .expect("the record is stored");
        tx.commit().await.expect("the transaction commits");
    }

    async fn find(&self, id: &str) -> ActionRecord {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction");
        let record = actions::find(&tx, &ActionId(id.to_owned()))
            .await
            .expect("the record reads")
            .expect("the record is stored");
        tx.rollback().await.expect("the transaction rolls back");
        record
    }

    /// Ingests `payload` as delivery `delivery` of `event`, received at `at`.
    async fn deliver(
        &self,
        delivery: &str,
        event: &str,
        payload: &Value,
        at: SystemTime,
    ) -> AppendOutcome {
        self.ingest
            .ingest(
                delivery,
                event,
                serde_json::to_vec(payload).expect("the payload serialises"),
                at,
                None,
            )
            .await
            .expect("the delivery is stored")
    }

    /// The stored event of `delivery`.
    async fn event(&self, delivery: &str) -> WatchEvent {
        let filter = Filter::new(WatchFilter {
            kinds: vec![WEBHOOK_KIND.to_owned()],
            ..WatchFilter::default()
        })
        .expect("a valid filter");
        let events = self
            .store
            .read_after(None, &filter, 100, false)
            .await
            .expect("the store reads")
            .events;
        let mut matching = events.into_iter().filter(|event| match &event.body {
            Some(watch_event::Body::GithubWebhook(webhook)) => webhook.delivery == delivery,
            _ => false,
        });
        let event = matching.next().expect("the delivery is stored");
        assert!(matching.next().is_none(), "{delivery} is stored once");
        event
    }
}

/// The action id the stored event of `delivery` carries.
async fn linked(world: &World, delivery: &str) -> Option<String> {
    world
        .event(delivery)
        .await
        .action
        .map(|action| action.action_id)
}

/// Whether the stored event of `delivery` is flagged unmatched.
async fn flagged(world: &World, delivery: &str) -> bool {
    world
        .event(delivery)
        .await
        .attributes
        .get(ECHO_ATTRIBUTE)
        .map(String::as_str)
        == Some(UNMATCHED)
}

async fn class(world: &World, delivery: &str) -> i32 {
    world.event(delivery).await.actor.expect("an actor").class
}

/// A record of `kind` on `target` by the maintainer, requested at [`t0`], in [`PROJECT`].
fn record_of(
    id: &str,
    kind: &str,
    target: &str,
    outcome: ActionOutcome,
    object: Option<&str>,
    value: Option<&str>,
) -> ActionRecord {
    ActionRecord {
        id: ActionId(id.to_owned()),
        identity: IdentityId(IDENTITY.to_owned()),
        session: SessionId(SESSION.to_owned()),
        github_user: GitHubUserId(MAINTAINER),
        action_kind: ActionKindName(kind.to_owned()),
        target: ActionTarget(target.to_owned()),
        requested_at: t0(),
        outcome,
        github_object_id: object.map(str::to_owned),
        echo_delivery_id: None,
        project: Some(ProjectId(PROJECT.to_owned())),
        value: value.map(str::to_owned),
        echo_object_id: None,
    }
}

fn comment_record(id: &str, outcome: ActionOutcome, object: Option<&str>) -> ActionRecord {
    record_of(
        id,
        "ACTION_KIND_COMMENT",
        "mintswarm/mintswarm#547",
        outcome,
        object,
        None,
    )
}

#[tokio::test]
async fn a_comment_and_a_review_are_matched_by_object_id() {
    let world = World::new().await;
    world
        .insert(&comment_record(
            "comment",
            ActionOutcome::Done,
            Some(COMMENT),
        ))
        .await;
    world
        .insert(&record_of(
            "review",
            "ACTION_KIND_REVIEW",
            "mintswarm/mintswarm#551",
            ActionOutcome::Done,
            Some(REVIEW),
            Some(REVIEW_COMMIT),
        ))
        .await;
    // Long after the window: an object-id match has none.
    world
        .deliver("d-comment", "issue_comment", &via_sign_in(), after(86_400))
        .await;
    world
        .deliver(
            "d-review",
            "pull_request_review",
            &fixture("pull_request_review.submitted.approved"),
            after(86_400),
        )
        .await;
    assert_eq!(
        linked(&world, "d-comment").await.as_deref(),
        Some("comment")
    );
    assert_eq!(linked(&world, "d-review").await.as_deref(), Some("review"));
    assert!(!flagged(&world, "d-comment").await);
    for (record, delivery, object) in [
        ("comment", "d-comment", COMMENT),
        ("review", "d-review", REVIEW),
    ] {
        let stored = world.find(record).await;
        assert_eq!(stored.echo_delivery_id.as_deref(), Some(delivery));
        assert_eq!(stored.echo_object_id.as_deref(), Some(object));
    }
    for delivery in ["d-comment", "d-review"] {
        assert_eq!(
            class(&world, delivery).await,
            i32::from(ActorClass::Maintainer),
            "{delivery} keeps its sender's class"
        );
    }
}

#[tokio::test]
async fn a_label_and_a_field_are_matched_by_the_tuple() {
    let world = World::new().await;
    world
        .insert(&record_of(
            "label",
            "ACTION_KIND_ADD_LABEL",
            "mintswarm/mintswarm#598",
            ActionOutcome::Done,
            None,
            Some("Component:Domain"),
        ))
        .await;
    world
        .insert(&record_of(
            "field",
            "ACTION_KIND_SET_FIELD",
            "mintswarm/mintswarm#512",
            ActionOutcome::Started,
            None,
            Some("msw-state=queued"),
        ))
        .await;
    world
        .deliver("d-label", "issues", &fixture("issues.labeled"), after(10))
        .await;
    world
        .deliver(
            "d-field",
            "issues",
            &fixture("issues.field_added.by_person"),
            after(10),
        )
        .await;
    assert_eq!(linked(&world, "d-label").await.as_deref(), Some("label"));
    assert_eq!(linked(&world, "d-field").await.as_deref(), Some("field"));
    assert_eq!(
        world.find("label").await.echo_delivery_id.as_deref(),
        Some("d-label")
    );
    assert_eq!(world.find("field").await.echo_object_id, None);
    for delivery in ["d-label", "d-field"] {
        assert!(!flagged(&world, delivery).await);
        assert_eq!(
            class(&world, delivery).await,
            i32::from(ActorClass::Maintainer)
        );
    }
}

#[tokio::test]
async fn an_early_echo_claims_the_started_record_and_the_outcome_keeps_the_link() {
    let world = World::new().await;
    let mut record = comment_record("comment", ActionOutcome::Started, None);
    world.insert(&record).await;
    world
        .deliver("d-1", "issue_comment", &via_sign_in(), after(5))
        .await;
    assert_eq!(linked(&world, "d-1").await.as_deref(), Some("comment"));
    record.outcome = ActionOutcome::Done;
    record.github_object_id = Some(COMMENT.to_owned());
    let tx = PgTx::begin(&world.pool).await.expect("a transaction");
    assert!(
        actions::update(&tx, &record)
            .await
            .expect("the outcome is stored")
    );
    tx.commit().await.expect("the transaction commits");
    let stored = world.find("comment").await;
    assert_eq!(stored.outcome, ActionOutcome::Done);
    assert_eq!(stored.echo_delivery_id.as_deref(), Some("d-1"));
    assert_eq!(stored.echo_object_id.as_deref(), Some(COMMENT));
}

/// Waits until a backend of the test database waits on a lock.
async fn until_a_lock_wait(admin: &Client) {
    for _ in 0..200 {
        let waiting: i64 = admin
            .query_one(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
                &[],
            )
            .await
            .expect("the activity reads")
            .get(0);
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no backend waited on a lock");
}

#[tokio::test]
async fn a_claim_waits_for_an_open_outcome_and_matches_by_its_object_id() {
    let world = Arc::new(World::new().await);
    let mut record = comment_record("comment", ActionOutcome::Started, None);
    world.insert(&record).await;
    // The outcome holds the row; the echo arrives meanwhile.
    record.outcome = ActionOutcome::Done;
    record.github_object_id = Some(COMMENT.to_owned());
    let outcome = PgTx::begin(&world.pool).await.expect("a transaction");
    assert!(
        actions::update(&outcome, &record)
            .await
            .expect("the outcome is written")
    );
    let delivering = tokio::spawn({
        let world = Arc::clone(&world);
        async move {
            world
                .deliver("d-1", "issue_comment", &via_sign_in(), after(5))
                .await
        }
    });
    until_a_lock_wait(&world.admin).await;
    assert!(!delivering.is_finished(), "the claim waits for the outcome");
    outcome.commit().await.expect("the outcome commits");
    delivering.await.expect("the delivery task ends");
    assert_eq!(linked(&world, "d-1").await.as_deref(), Some("comment"));
    let stored = world.find("comment").await;
    assert_eq!(stored.outcome, ActionOutcome::Done);
    assert_eq!(stored.github_object_id.as_deref(), Some(COMMENT));
    assert_eq!(stored.echo_delivery_id.as_deref(), Some("d-1"));
}

#[tokio::test]
async fn an_outcome_that_commits_failed_while_the_claim_waits_is_skipped() {
    let world = Arc::new(World::new().await);
    let mut record = comment_record("comment", ActionOutcome::Started, None);
    world.insert(&record).await;
    record.outcome = ActionOutcome::Failed;
    let outcome = PgTx::begin(&world.pool).await.expect("a transaction");
    assert!(
        actions::update(&outcome, &record)
            .await
            .expect("the outcome is written")
    );
    let delivering = tokio::spawn({
        let world = Arc::clone(&world);
        async move {
            world
                .deliver("d-1", "issue_comment", &via_sign_in(), after(5))
                .await
        }
    });
    until_a_lock_wait(&world.admin).await;
    outcome.commit().await.expect("the outcome commits");
    delivering.await.expect("the delivery task ends");
    // The recheck sees the failed record, which no claim takes.
    assert_eq!(linked(&world, "d-1").await, None);
    assert!(flagged(&world, "d-1").await);
    assert_eq!(world.find("comment").await.echo_delivery_id, None);
}

#[tokio::test]
async fn an_edit_is_linked_within_the_window_and_a_second_edit_is_not() {
    let world = World::new().await;
    world
        .insert(&record_of(
            "edit",
            "ACTION_KIND_EDIT_COMMENT",
            "mintswarm/mintswarm#547/comments/7187926184",
            ActionOutcome::Done,
            Some(COMMENT),
            None,
        ))
        .await;
    let mut edited = via_sign_in();
    edited["action"] = json!("edited");
    world
        .deliver("d-1", "issue_comment", &edited, after(30))
        .await;
    world
        .deliver("d-2", "issue_comment", &edited, after(40))
        .await;
    assert_eq!(linked(&world, "d-1").await.as_deref(), Some("edit"));
    assert_eq!(linked(&world, "d-2").await, None);
    assert!(!flagged(&world, "d-2").await, "an edit is never flagged");
}

#[tokio::test]
async fn a_second_copy_of_a_created_comment_is_linked_and_not_flagged() {
    let world = World::new().await;
    world
        .insert(&comment_record(
            "comment",
            ActionOutcome::Done,
            Some(COMMENT),
        ))
        .await;
    world
        .deliver("d-keeper", "issue_comment", &via_sign_in(), after(5))
        .await;
    world
        .deliver("d-envoy", "issue_comment", &via_sign_in(), after(6))
        .await;
    for delivery in ["d-keeper", "d-envoy"] {
        assert_eq!(linked(&world, delivery).await.as_deref(), Some("comment"));
        assert!(!flagged(&world, delivery).await);
    }
    assert_eq!(
        world.find("comment").await.echo_delivery_id.as_deref(),
        Some("d-keeper")
    );
}

#[tokio::test]
async fn a_copy_that_arrives_while_the_claimed_record_is_started_is_linked() {
    let world = World::new().await;
    world
        .insert(&comment_record("comment", ActionOutcome::Started, None))
        .await;
    world
        .deliver("d-keeper", "issue_comment", &via_sign_in(), after(5))
        .await;
    assert_eq!(world.find("comment").await.github_object_id, None);
    world
        .deliver("d-envoy", "issue_comment", &via_sign_in(), after(6))
        .await;
    for delivery in ["d-keeper", "d-envoy"] {
        assert_eq!(linked(&world, delivery).await.as_deref(), Some("comment"));
        assert!(!flagged(&world, delivery).await);
    }
}

#[tokio::test]
async fn a_copy_of_one_comment_takes_no_other_started_record() {
    let world = World::new().await;
    world
        .insert(&comment_record("a", ActionOutcome::Started, None))
        .await;
    let mut b = comment_record("b", ActionOutcome::Started, None);
    b.requested_at = after(1);
    world.insert(&b).await;
    let a_echo = via_sign_in();
    let b_echo = comment_with_id(7_187_926_185);
    world
        .deliver("a-1", "issue_comment", &a_echo, after(5))
        .await;
    world
        .deliver("a-2", "issue_comment", &a_echo, after(6))
        .await;
    world
        .deliver("b-1", "issue_comment", &b_echo, after(7))
        .await;
    assert_eq!(linked(&world, "a-1").await.as_deref(), Some("a"));
    assert_eq!(linked(&world, "a-2").await.as_deref(), Some("a"));
    assert_eq!(linked(&world, "b-1").await.as_deref(), Some("b"));
    for delivery in ["a-1", "a-2", "b-1"] {
        assert!(!flagged(&world, delivery).await, "{delivery}");
    }
    assert_eq!(
        world.find("b").await.echo_delivery_id.as_deref(),
        Some("b-1")
    );
}

#[tokio::test]
async fn a_review_on_another_commit_leaves_the_planes_started_review() {
    let world = World::new().await;
    world
        .insert(&record_of(
            "review",
            "ACTION_KIND_REVIEW",
            "mintswarm/mintswarm#551",
            ActionOutcome::Started,
            None,
            Some("0123456789abcdef0123456789abcdef01234567"),
        ))
        .await;
    world
        .deliver(
            "d-1",
            "pull_request_review",
            &fixture("pull_request_review.submitted.approved"),
            after(5),
        )
        .await;
    assert_eq!(linked(&world, "d-1").await, None);
    assert!(!flagged(&world, "d-1").await);
    assert_eq!(world.find("review").await.echo_delivery_id, None);
}

#[tokio::test]
async fn a_review_with_a_claimed_comments_id_neither_links_to_it_nor_is_kept_from_its_own() {
    let world = World::new().await;
    // A comment on the review's pull request whose id is the review's: comment ids and review
    // ids are separate sequences.
    let mut comment = record_of(
        "comment",
        "ACTION_KIND_COMMENT",
        "mintswarm/mintswarm#551",
        ActionOutcome::Done,
        Some(REVIEW),
        None,
    );
    comment.echo_delivery_id = Some("d-comment".to_owned());
    comment.echo_object_id = Some(REVIEW.to_owned());
    world.insert(&comment).await;
    let review = fixture("pull_request_review.submitted.approved");
    world
        .deliver("d-review-1", "pull_request_review", &review, after(5))
        .await;
    assert_eq!(linked(&world, "d-review-1").await, None);
    world
        .insert(&record_of(
            "review",
            "ACTION_KIND_REVIEW",
            "mintswarm/mintswarm#551",
            ActionOutcome::Started,
            None,
            Some(REVIEW_COMMIT),
        ))
        .await;
    world
        .deliver("d-review-2", "pull_request_review", &review, after(6))
        .await;
    assert_eq!(
        linked(&world, "d-review-2").await.as_deref(),
        Some("review")
    );
    assert_eq!(
        world.find("comment").await.echo_delivery_id.as_deref(),
        Some("d-comment")
    );
}

#[tokio::test]
async fn an_outcome_of_another_object_clears_the_claim_for_the_records_own_echo() {
    let world = World::new().await;
    let mut a = comment_record("a", ActionOutcome::Started, None);
    world.insert(&a).await;
    let mut b = comment_record("b", ActionOutcome::Started, None);
    b.requested_at = after(1);
    world.insert(&b).await;
    // B's echo comes first and the pending rule takes A, the oldest.
    world
        .deliver(
            "b-1",
            "issue_comment",
            &comment_with_id(7_187_926_185),
            after(5),
        )
        .await;
    assert_eq!(linked(&world, "b-1").await.as_deref(), Some("a"));
    a.outcome = ActionOutcome::Done;
    a.github_object_id = Some(COMMENT.to_owned());
    let tx = PgTx::begin(&world.pool).await.expect("a transaction");
    assert!(
        actions::update(&tx, &a)
            .await
            .expect("the outcome is stored")
    );
    tx.commit().await.expect("the transaction commits");
    let stored = world.find("a").await;
    assert_eq!(stored.echo_delivery_id, None);
    assert_eq!(stored.echo_object_id, None);
    // A's own echo then claims A by its object id, not B.
    world
        .deliver("a-1", "issue_comment", &via_sign_in(), after(6))
        .await;
    assert_eq!(linked(&world, "a-1").await.as_deref(), Some("a"));
    let stored = world.find("a").await;
    assert_eq!(stored.echo_delivery_id.as_deref(), Some("a-1"));
    assert_eq!(stored.echo_object_id.as_deref(), Some(COMMENT));
    assert_eq!(world.find("b").await.echo_delivery_id, None);
}

#[tokio::test]
async fn an_unmatched_comment_is_flagged_and_an_unmatched_label_is_not() {
    let world = World::new().await;
    world
        .deliver("d-comment", "issue_comment", &via_sign_in(), after(5))
        .await;
    world
        .deliver("d-label", "issues", &fixture("issues.labeled"), after(5))
        .await;
    // A comment made on GitHub directly is not flagged either.
    world
        .deliver(
            "d-direct",
            "issue_comment",
            &fixture("issue_comment.created"),
            after(5),
        )
        .await;
    let event = world.event("d-comment").await;
    assert_eq!(event.action, None);
    assert!(flagged(&world, "d-comment").await);
    assert_eq!(
        event.actor.expect("an actor").login,
        "maintainer",
        "the sender's own"
    );
    assert_eq!(
        class(&world, "d-comment").await,
        i32::from(ActorClass::Maintainer)
    );
    assert!(!flagged(&world, "d-label").await);
    assert!(!flagged(&world, "d-direct").await);
}

#[tokio::test]
async fn another_projects_identical_record_is_not_matched() {
    let world = World::new().await;
    let mut foreign = comment_record("foreign", ActionOutcome::Done, Some(COMMENT));
    foreign.project = Some(ProjectId(OTHER_PROJECT.to_owned()));
    world.insert(&foreign).await;
    let mut label = record_of(
        "label",
        "ACTION_KIND_ADD_LABEL",
        "mintswarm/mintswarm#598",
        ActionOutcome::Done,
        None,
        Some("component:domain"),
    );
    label.project = None;
    world.insert(&label).await;
    world
        .deliver("d-1", "issue_comment", &via_sign_in(), after(5))
        .await;
    world
        .deliver("d-2", "issues", &fixture("issues.labeled"), after(5))
        .await;
    assert_eq!(linked(&world, "d-1").await, None);
    assert!(flagged(&world, "d-1").await);
    assert_eq!(linked(&world, "d-2").await, None);
}

#[tokio::test]
async fn the_window_bounds_the_tuple_rule() {
    let window = ECHO_WINDOW.as_secs();
    for (received, expected) in [(after(window), Some("label")), (after(window + 1), None)] {
        let world = World::new().await;
        world
            .insert(&record_of(
                "label",
                "ACTION_KIND_ADD_LABEL",
                "mintswarm/mintswarm#598",
                ActionOutcome::Done,
                None,
                Some("component:domain"),
            ))
            .await;
        world
            .deliver("d-1", "issues", &fixture("issues.labeled"), received)
            .await;
        assert_eq!(linked(&world, "d-1").await.as_deref(), expected);
    }
}

#[tokio::test]
async fn a_redelivery_appends_a_duplicate_without_a_second_claim() {
    let world = World::new().await;
    for id in ["first", "second"] {
        world
            .insert(&record_of(
                id,
                "ACTION_KIND_ADD_LABEL",
                "mintswarm/mintswarm#598",
                ActionOutcome::Done,
                None,
                Some("component:domain"),
            ))
            .await;
    }
    let payload = fixture("issues.labeled");
    assert!(matches!(
        world.deliver("d-1", "issues", &payload, after(5)).await,
        AppendOutcome::Appended(_)
    ));
    assert!(matches!(
        world.deliver("d-1", "issues", &payload, after(6)).await,
        AppendOutcome::Duplicate
    ));
    assert_eq!(linked(&world, "d-1").await.as_deref(), Some("first"));
    assert_eq!(
        world.find("first").await.echo_delivery_id.as_deref(),
        Some("d-1")
    );
    assert_eq!(world.find("second").await.echo_delivery_id, None);
}
