//! Echo linking over Postgres (design #634 §11.2, §11.3, B8, W8): the ingest hook that matches a
//! routed webhook delivery to the user action record of the write it echoes, within the
//! delivery's project, before the delivery is appended.
//!
//! [`EchoLinks::link`] reads the delivery's [`echo_query`], then runs these steps in one
//! transaction, each claim one statement of [`actions`]:
//!
//! 1. **Own claim.** A record this delivery already claimed is the match, so a redelivery links
//!    again and claims nothing new.
//! 2. **Object id or pending record.** For a created comment or a submitted review, the record of
//!    the kinds, item and user that holds the object id, or one still `started`, with no object
//!    id, within [`ECHO_WINDOW`], while no record of the project, kinds and item names the object
//!    as its echo's: for a comment only when it names the sign-in App, and for a review only when
//!    the record's commit is the review's. A write's outcome that names another object than its
//!    record's claim clears the claim ([`actions::update`]).
//! 3. **Another copy of the same object.** If step 2 claims nothing, the record of the project,
//!    kinds and item whose echo's object is this one, without claiming it: one GitHub event can
//!    arrive as several deliveries, one per App path.
//! 4. **Comment edit.** The oldest unclaimed record of an edit of the comment within the window.
//! 5. **Tuple.** The oldest unclaimed record of the kinds, item, value and user within the
//!    window.
//! 6. **No match.** [`EchoLink::Unmatched`] for a created comment via the sign-in App, and
//!    nothing for every other delivery.
//!
//! A claim that breaks the unique `echo_delivery_id` index, two instances handling one delivery
//! at once, rolls the transaction back, and it runs once more, when step 1 finds the other's
//! claim.

use std::sync::Arc;

use deadpool_postgres::Pool;

use crate::auth_store::{AuthStoreError, Uniqueness, actions};
use crate::ext::PgTx;
use crate::watch::{ECHO_WINDOW, EchoDelivery, EchoLink, EchoQuery, EchoRule, echo_query};

/// The echo linker over the store's pool, with the sign-in App's id.
#[derive(Debug, Clone)]
pub struct EchoLinks {
    pool: Pool,
    sign_in_app: u64,
}

impl EchoLinks {
    /// The linker on `pool`, whose created comments via the App `sign_in_app` can be flagged.
    pub fn new(pool: Pool, sign_in_app: u64) -> Self {
        Self { pool, sign_in_app }
    }

    /// Links `delivery`, as the module docs set out: the record it echoes,
    /// [`EchoLink::Unmatched`] for a created comment via the sign-in App that no record matched,
    /// or `None`.
    ///
    /// # Errors
    ///
    /// [`AuthStoreError`] when the transaction or one of its statements fails, the second run
    /// after a unique violation included; nothing is then committed.
    pub async fn link(&self, delivery: &EchoDelivery) -> Result<Option<EchoLink>, AuthStoreError> {
        let Some(query) = echo_query(&delivery.event, &delivery.payload, self.sign_in_app) else {
            return Ok(None);
        };
        match self.link_once(delivery, &query).await {
            Err(AuthStoreError::Conflict(Uniqueness::EchoDelivery)) => {
                self.link_once(delivery, &query).await
            }
            linked => linked,
        }
    }

    /// The ingest hook that links each delivery. A failure is the error's text, which ingest
    /// retries and then logs.
    pub fn hook(self) -> crate::watch::EchoLinks {
        let links = Arc::new(self);
        Arc::new(move |delivery| {
            let links = Arc::clone(&links);
            Box::pin(async move {
                links
                    .link(&delivery)
                    .await
                    .map_err(|error| crate::watch::chain(&error))
            })
        })
    }

    /// One run of the steps for `delivery` and its `query`, in a transaction of its own.
    async fn link_once(
        &self,
        delivery: &EchoDelivery,
        query: &EchoQuery,
    ) -> Result<Option<EchoLink>, AuthStoreError> {
        let tx = PgTx::begin(&self.pool).await.map_err(AuthStoreError::Tx)?;
        match steps(&tx, delivery, query).await {
            Ok(linked) => {
                tx.commit().await.map_err(AuthStoreError::Tx)?;
                Ok(linked)
            }
            Err(error) => {
                if let Err(rollback) = tx.rollback().await {
                    tracing::warn!(error = %rollback, "an echo link's transaction did not roll back");
                }
                Err(error)
            }
        }
    }
}

/// Steps 1 to 6 of the module docs in `tx`.
async fn steps(
    tx: &PgTx,
    delivery: &EchoDelivery,
    query: &EchoQuery,
) -> Result<Option<EchoLink>, AuthStoreError> {
    if let Some(action) = actions::linked_by(tx, &delivery.project, &delivery.delivery).await? {
        return Ok(Some(EchoLink::Matched(action)));
    }
    let claim = actions::EchoClaim {
        project: &delivery.project,
        delivery: &delivery.delivery,
        kinds: query.kinds,
        target: &query.target,
        github_user: &query.github_user,
        received_at: delivery.received_at,
        window: ECHO_WINDOW,
    };
    let matched = match &query.rule {
        EchoRule::Object {
            object_id,
            pending,
            commit,
        } => match actions::claim_by_object(tx, &claim, object_id, *pending, commit.as_deref())
            .await?
        {
            Some(action) => Some(action),
            None => actions::linked_by_object(tx, &claim, object_id).await?,
        },
        EchoRule::Edit => actions::claim_edit(tx, &claim).await?,
        EchoRule::Tuple { value } => actions::claim_by_tuple(tx, &claim, value).await?,
    };
    Ok(match matched {
        Some(action) => Some(EchoLink::Matched(action)),
        None if query.flaggable => Some(EchoLink::Unmatched),
        None => None,
    })
}
