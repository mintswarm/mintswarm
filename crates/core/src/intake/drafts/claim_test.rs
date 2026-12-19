//! The submit claim's fenced statements on a real database: what each writes when its fence
//! holds, and that it changes no row when it does not. Every test has a database of its own, takes
//! its transactions from [`PgJobQueue::begin_locked`] and ages a claim from an admin connection.

use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_proto::control::v1 as pb;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::{
    DraftKey, PgJobQueueError, StoredDraft, append_orphan, claim, commit, draft, insert, release,
    take_over,
};
use crate::intake::ticket::TicketContent;
use crate::migrations;
use crate::queue::{LockedTx, PgJobQueue};
use crate::testing::pg::{self, TestDatabase};

const PROJECT: &str = "p";
const IDENTITY: &str = "session:a";
const REQUEST: &str = "request-a";
const OTHER: &str = "session:b";
const OTHER_REQUEST: &str = "request-b";
const SINCE: &str = "2026-12-18T10:00:00Z";

/// A migrated database holding [`PROJECT`], the queue on it and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, PgJobQueue::new(pool), admin)
}

/// Runs `body` in one locked transaction, as a caller does: its result goes to `finish`.
async fn run<T>(
    queue: &PgJobQueue,
    body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgJobQueueError>,
) -> T {
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let result = body(&tx).await;
    tx.finish(result).await.expect("the transaction commits")
}

/// A new draft of default content, at version 1.
async fn new_draft(queue: &PgJobQueue) -> DraftKey {
    let key = DraftKey {
        project: PROJECT.to_owned(),
        id: Uuid::now_v7(),
    };
    let stored = run(queue, async |tx| {
        insert(tx, &key, &TicketContent::default(), IDENTITY).await
    })
    .await;
    assert_eq!(stored.version, 1);
    key
}

/// Draft `key` as it reads back in a locked transaction.
async fn read(queue: &PgJobQueue, key: &DraftKey) -> StoredDraft {
    run(queue, async |tx| draft(tx.client(), key).await)
        .await
        .expect("the draft exists")
}

/// Sets the age of draft `key`'s claim to `minutes`, from the admin connection's clock.
async fn age(admin: &Client, key: &DraftKey, minutes: i32) {
    let changed = admin
        .execute(
            "UPDATE mintswarm.ticket_drafts \
             SET claimed_at = now() - make_interval(mins => $3::int) \
             WHERE project_id = $1::text AND draft_id = $2::uuid",
            &[&key.project, &key.id, &minutes],
        )
        .await
        .expect("the claim is aged");
    assert_eq!(changed, 1);
}

/// Draft `key`'s `claimed_at`, read from the admin connection.
async fn claimed_at(admin: &Client, key: &DraftKey) -> SystemTime {
    admin
        .query_one(
            "SELECT claimed_at FROM mintswarm.ticket_drafts \
             WHERE project_id = $1::text AND draft_id = $2::uuid",
            &[&key.project, &key.id],
        )
        .await
        .expect("the draft is read")
        .get(0)
}

/// Claims draft `key`, at version 1, as [`IDENTITY`] with [`REQUEST`].
async fn claimed(queue: &PgJobQueue, key: &DraftKey) {
    assert!(
        run(queue, async |tx| claim(
            tx, key, 1, IDENTITY, REQUEST, SINCE
        )
        .await)
        .await,
        "the draft is claimed"
    );
}

#[tokio::test]
async fn a_draft_has_no_claim_and_a_claim_reads_back() {
    let (_db, queue, admin) = setup().await;
    let key = new_draft(&queue).await;
    let fresh = read(&queue, &key).await;
    assert_eq!(fresh.state, pb::TicketDraftState::Draft);
    assert!(fresh.claim.is_none(), "{fresh:?}");
    assert_eq!(fresh.issue, 0);

    claimed(&queue, &key).await;
    let held = read(&queue, &key).await;
    assert_eq!(held.state, pb::TicketDraftState::Submitting);
    assert_eq!(held.version, 1);
    let Some(claim) = held.claim else {
        panic!("a claimed draft has a claim: {held:?}")
    };
    assert_eq!(claim.identity, IDENTITY);
    assert_eq!(claim.request_id, REQUEST);
    assert_eq!(claim.since, SINCE);
    assert!(claim.orphans.is_empty(), "{:?}", claim.orphans);
    assert_eq!(claimed_at(&admin, &key).await, held.updated_at);
}

#[tokio::test]
async fn claim_applies_only_to_a_draft_at_its_version() {
    let (_db, queue, _admin) = setup().await;
    let key = new_draft(&queue).await;
    assert!(
        !run(&queue, async |tx| claim(
            tx, &key, 2, IDENTITY, REQUEST, SINCE
        )
        .await)
        .await,
        "another version is not claimed"
    );
    assert_eq!(read(&queue, &key).await.state, pb::TicketDraftState::Draft);

    claimed(&queue, &key).await;
    assert_eq!(
        read(&queue, &key).await.state,
        pb::TicketDraftState::Submitting
    );
    assert!(
        !run(&queue, async |tx| claim(
            tx,
            &key,
            1,
            OTHER,
            OTHER_REQUEST,
            SINCE
        )
        .await)
        .await,
        "a submitting draft is not claimed again"
    );
    let Some(claim) = read(&queue, &key).await.claim else {
        panic!("the draft keeps its claim")
    };
    assert_eq!(claim.identity, IDENTITY);
}

#[tokio::test]
async fn takeover_needs_the_old_claimer_and_a_stale_claim() {
    let (_db, queue, admin) = setup().await;
    let key = new_draft(&queue).await;
    claimed(&queue, &key).await;
    assert!(run(&queue, async |tx| append_orphan(tx, &key, 41).await).await);
    let before = read(&queue, &key).await;
    let Some(original) = before.claim.clone() else {
        panic!("a claimed draft has a claim: {before:?}")
    };

    let take = async |held: &str, held_request: &str| {
        run(&queue, async |tx| {
            take_over(tx, &key, held, held_request, OTHER, OTHER_REQUEST).await
        })
        .await
    };
    assert!(!take(IDENTITY, REQUEST).await, "a fresh claim is kept");
    age(&admin, &key, 14).await;
    assert!(!take(IDENTITY, REQUEST).await, "a 14-minute claim is kept");
    age(&admin, &key, 16).await;
    let aged = claimed_at(&admin, &key).await;
    assert!(
        !take(OTHER, REQUEST).await,
        "a takeover naming another claimer changes nothing"
    );
    assert!(
        !take(IDENTITY, OTHER_REQUEST).await,
        "a takeover naming another request changes nothing"
    );
    assert!(take(IDENTITY, REQUEST).await, "a 16-minute claim is taken");

    let after = read(&queue, &key).await;
    let Some(taken) = after.claim else {
        panic!("a taken-over draft has a claim: {after:?}")
    };
    assert_eq!(taken.identity, OTHER);
    assert_eq!(taken.request_id, OTHER_REQUEST);
    let restarted = claimed_at(&admin, &key).await;
    assert!(restarted > aged, "{restarted:?} restarts after {aged:?}");
    assert_eq!(after.state, pb::TicketDraftState::Submitting);
    assert_eq!(after.version, before.version);
    assert_eq!(taken.since, original.since);
    assert_eq!(taken.orphans, original.orphans);
    assert_eq!(taken.orphans, [41]);
}

#[tokio::test]
async fn orphans_append_only_while_submitting() {
    let (_db, queue, _admin) = setup().await;
    let key = new_draft(&queue).await;
    assert!(
        !run(&queue, async |tx| append_orphan(tx, &key, 41).await).await,
        "a draft takes no orphans"
    );
    assert!(read(&queue, &key).await.claim.is_none());

    claimed(&queue, &key).await;
    assert!(run(&queue, async |tx| append_orphan(tx, &key, 41).await).await);
    assert!(run(&queue, async |tx| append_orphan(tx, &key, 43).await).await);
    let Some(claim) = read(&queue, &key).await.claim else {
        panic!("a claimed draft has a claim")
    };
    assert_eq!(claim.orphans, [41, 43]);

    assert!(
        run(&queue, async |tx| {
            commit(tx, &key, IDENTITY, REQUEST, &[41, 43], 50).await
        })
        .await
    );
    assert!(
        !run(&queue, async |tx| append_orphan(tx, &key, 44).await).await,
        "a submitted draft takes no orphans"
    );
    let Some(claim) = read(&queue, &key).await.claim else {
        panic!("a submitted draft keeps its claim")
    };
    assert_eq!(claim.orphans, [41, 43]);
}

#[tokio::test]
async fn release_needs_this_claim_and_no_orphans() {
    let (_db, queue, _admin) = setup().await;
    let key = new_draft(&queue).await;
    claimed(&queue, &key).await;
    assert!(
        !run(&queue, async |tx| release(tx, &key, OTHER, REQUEST).await).await,
        "another claimer's release changes nothing"
    );
    assert!(
        !run(&queue, async |tx| release(
            tx,
            &key,
            IDENTITY,
            OTHER_REQUEST
        )
        .await)
        .await,
        "another request's release changes nothing"
    );

    let orphaned = new_draft(&queue).await;
    claimed(&queue, &orphaned).await;
    assert!(run(&queue, async |tx| append_orphan(tx, &orphaned, 41).await).await);
    assert!(
        !run(&queue, async |tx| release(tx, &orphaned, IDENTITY, REQUEST)
            .await)
        .await,
        "a claim with orphans is not released"
    );
    assert_eq!(
        read(&queue, &orphaned).await.state,
        pb::TicketDraftState::Submitting
    );

    assert!(
        run(&queue, async |tx| release(tx, &key, IDENTITY, REQUEST)
            .await)
        .await
    );
    let released = read(&queue, &key).await;
    assert_eq!(released.state, pb::TicketDraftState::Draft);
    assert!(released.claim.is_none(), "{released:?}");
    assert_eq!(released.version, 1);
    assert_eq!(released.issue, 0);
}

#[tokio::test]
async fn commit_needs_this_claim_and_the_orphans_read() {
    let (_db, queue, _admin) = setup().await;
    let key = new_draft(&queue).await;
    claimed(&queue, &key).await;
    assert!(
        !run(&queue, async |tx| commit(tx, &key, OTHER, REQUEST, &[], 50)
            .await)
        .await,
        "another claimer's commit changes nothing"
    );

    let Some(read_before) = read(&queue, &key).await.claim else {
        panic!("a claimed draft has a claim")
    };
    assert!(run(&queue, async |tx| append_orphan(tx, &key, 41).await).await);
    assert!(
        !run(&queue, async |tx| {
            commit(tx, &key, IDENTITY, REQUEST, &read_before.orphans, 50).await
        })
        .await,
        "a commit with orphans that have grown changes nothing"
    );
    assert_eq!(
        read(&queue, &key).await.state,
        pb::TicketDraftState::Submitting
    );

    assert!(
        run(&queue, async |tx| {
            commit(tx, &key, IDENTITY, REQUEST, &[41], 50).await
        })
        .await
    );
    let submitted = read(&queue, &key).await;
    assert_eq!(submitted.state, pb::TicketDraftState::Submitted);
    assert_eq!(submitted.issue, 50);
    assert_eq!(submitted.version, 1);
    let Some(kept) = submitted.claim else {
        panic!("a submitted draft keeps its claim: {submitted:?}")
    };
    assert_eq!(kept.identity, IDENTITY);
    assert_eq!(kept.orphans, [41]);
    assert!(
        !run(&queue, async |tx| release(tx, &key, IDENTITY, REQUEST)
            .await)
        .await,
        "a submitted draft is not released"
    );
}
