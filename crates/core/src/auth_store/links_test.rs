//! The link row lock against a migrated database: once [`links::lock`] or
//! [`links::lock_within`] holds the lock, the transaction's lock wait is the [`PgTx`]'s own
//! again, and [`links::lock_within`] gives up after its own shorter wait.

use std::time::{Duration, Instant, SystemTime};

use mintswarm_domain::auth::{GitHubLink, Identity, LinkStateName, SecretRef};
use mintswarm_domain::ids::{GitHubUserId, IdentityId};

use super::{AuthStoreError, LINK_LOCK_WAIT, identities, links};
use crate::ext::{PgTx, SingleTenant, TenantId};
use crate::migrations;
use crate::queue::LockBounds;
use crate::testing::pg::silent::pool;
use crate::testing::pg::{self};

/// The transaction's current `lock_timeout`, as the server shows it.
async fn lock_timeout(tx: &PgTx) -> String {
    tx.limited()
        .query_one("SELECT current_setting('lock_timeout')", &[])
        .await
        .expect("the database answers")
        .get(0)
}

#[tokio::test]
async fn a_held_link_lock_restores_the_transactions_own_lock_wait() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let pool = pool(db.config());
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let identity = IdentityId("identity-1".to_owned());
    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    identities::insert(
        &tx,
        &Identity {
            id: identity.clone(),
            display_name: "Ada".to_owned(),
            created_at: at,
            disabled: false,
        },
    )
    .await
    .expect("the identity is stored");
    links::insert(
        &tx,
        &TenantId(SingleTenant::TENANT.to_owned()),
        &GitHubLink {
            identity: identity.clone(),
            github_user: GitHubUserId(7),
            login: "ada".to_owned(),
            app_id: 1,
            token_ref: SecretRef("github-link/identity-1".to_owned()),
            authorised_at: at,
            state: LinkStateName("LINK_STATE_ACTIVE".to_owned()),
        },
    )
    .await
    .expect("the link is stored");
    // The server shows the setting in its own units, so the wait `begin` set is read back.
    let own = lock_timeout(&tx).await;
    let own_ms: u64 = LockBounds::default().lock_wait().parse().unwrap();
    assert!(LINK_LOCK_WAIT < Duration::from_millis(own_ms), "{own}");
    let locked = links::lock(&tx, &identity).await.expect("the lock is free");
    assert!(locked.is_some());
    assert_eq!(lock_timeout(&tx).await, own);
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn a_shorter_lock_wait_runs_out_and_a_granted_one_restores_the_transactions_own() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let pool = pool(db.config());
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let identity = IdentityId("identity-1".to_owned());
    let seed = PgTx::begin(&pool).await.expect("a transaction begins");
    identities::insert(
        &seed,
        &Identity {
            id: identity.clone(),
            display_name: "Ada".to_owned(),
            created_at: at,
            disabled: false,
        },
    )
    .await
    .expect("the identity is stored");
    links::insert(
        &seed,
        &TenantId(SingleTenant::TENANT.to_owned()),
        &GitHubLink {
            identity: identity.clone(),
            github_user: GitHubUserId(7),
            login: "ada".to_owned(),
            app_id: 1,
            token_ref: SecretRef("github-link/identity-1".to_owned()),
            authorised_at: at,
            state: LinkStateName("LINK_STATE_ACTIVE".to_owned()),
        },
    )
    .await
    .expect("the link is stored");
    seed.commit().await.expect("the seed commits");

    let wait = Duration::from_millis(200);
    let holder = PgTx::begin(&pool).await.expect("a transaction begins");
    let held = links::lock(&holder, &identity)
        .await
        .expect("the lock is free");
    assert!(held.is_some());
    let waiter = PgTx::begin(&pool).await.expect("a transaction begins");
    let started = Instant::now();
    let waited = links::lock_within(&waiter, &identity, wait).await;
    let elapsed = started.elapsed();
    assert!(
        matches!(waited, Err(AuthStoreError::LockTimeout)),
        "{waited:?}"
    );
    assert!(elapsed >= wait - Duration::from_millis(50), "{elapsed:?}");
    assert!(elapsed < LINK_LOCK_WAIT, "{elapsed:?}");
    waiter
        .rollback()
        .await
        .expect("the session survives a lock timeout and rolls back");
    holder.rollback().await.expect("the holder rolls back");

    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    let own = lock_timeout(&tx).await;
    let locked = links::lock_within(&tx, &identity, wait)
        .await
        .expect("the lock is free");
    assert!(locked.is_some());
    assert_eq!(lock_timeout(&tx).await, own);
    tx.rollback().await.expect("the transaction rolls back");
}
