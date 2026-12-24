//! The link row lock against a migrated database: once [`links::lock`] holds the lock, the
//! transaction's lock wait is the [`PgTx`]'s own again.

use std::time::{Duration, SystemTime};

use mintswarm_domain::auth::{GitHubLink, Identity, LinkStateName, SecretRef};
use mintswarm_domain::ids::{GitHubUserId, IdentityId};

use super::{LINK_LOCK_WAIT, identities, links};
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
