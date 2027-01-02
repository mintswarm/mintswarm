//! Runner directives on [`PgJobQueue`]: the `mintswarm.directives` rows of what the plane asks a
//! serve-mode runner to do outside its claims (design §7.4 of #155). A directive is issued in the
//! caller's [`LockedTx`], with `NOTIFY msw_directives`, which Postgres delivers only on commit, so
//! a rolled-back directive is neither stored nor heard. The runner link's feed hands it to the
//! runner's stream with [`PgJobQueue::send_runner_directive`], and a receipt settles it with
//! [`PgJobQueue::settle_runner_directive`]; the first receipt settles it and later ones change
//! nothing. A directive reads as delivered only once it is settled: `sent_at` alone never means
//! delivered.
//!
//! Neither the feed's `sent_at` stamp nor the settle takes the queue's lock: each is one guarded
//! single-row statement, since a directive is not queue state. Their SQL texts are in `sql.rs`.

use mintswarm_domain::ids::{DirectiveId, RunnerId};
use mintswarm_proto::runner::v1::{Directive, DirectiveDisposition, DirectiveReceipt, directive};
use prost::Message;
use uuid::Uuid;

use super::locked::LockedTx;
use super::postgres::{PgJobQueue, PgJobQueueError, pg};
use super::rows::{get, to_bigint};
use super::sql;

/// How a runner directive stands for its delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerDirectiveDelivery {
    /// No receipt has settled it: it is not delivered, whether a feed handed it to a stream
    /// (`sent`) or not.
    Pending {
        /// Whether a feed handed it to a stream at least once.
        sent: bool,
    },
    /// A receipt settled it with this disposition.
    Delivered(DirectiveDisposition),
    /// Hello-reconcile voided it: the runner no longer holds its attempt.
    Void,
}

/// What a directive receipt did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerReceiptSettled {
    /// It settled the directive with its disposition.
    Settled,
    /// The directive was settled already; nothing changed.
    AlreadySettled,
    /// The runner has no directive of that id; nothing changed.
    Unknown,
}

/// A directive's stored fence: its attempt and that attempt's lease epoch.
type StoredFence = (String, i64);

/// The stored name of a directive's kind, and its fence, the attempt and its lease epoch, when
/// the kind has one.
fn kind_columns(
    kind: &directive::Kind,
) -> Result<(&'static str, Option<StoredFence>), PgJobQueueError> {
    let fence = |attempt: &str, epoch: u64| -> Result<_, PgJobQueueError> {
        Ok(Some((attempt.to_owned(), to_bigint(epoch, "lease epoch")?)))
    };
    Ok(match kind {
        directive::Kind::Cancel(cancel) => {
            ("cancel", fence(&cancel.attempt_id, cancel.lease_epoch)?)
        }
        directive::Kind::Interrupt(interrupt) => (
            "interrupt",
            fence(&interrupt.attempt_id, interrupt.lease_epoch)?,
        ),
        directive::Kind::Deliver(deliver) => {
            ("deliver", fence(&deliver.attempt_id, deliver.lease_epoch)?)
        }
        directive::Kind::Drain(_) => ("drain", None),
        directive::Kind::Upgrade(_) => ("upgrade", None),
        directive::Kind::ProposeMemoryRemoval(_) => ("propose_memory_removal", None),
    })
}

/// The stored id of `id`, `None` when it is not a UUID and so names no directive.
fn stored_id(id: &DirectiveId) -> Option<Uuid> {
    Uuid::parse_str(&id.0).ok()
}

/// The disposition stored as `name`.
fn disposition(name: &str) -> Result<DirectiveDisposition, PgJobQueueError> {
    DirectiveDisposition::from_str_name(name)
        .filter(|disposition| *disposition != DirectiveDisposition::Unspecified)
        .ok_or_else(|| PgJobQueueError::OutOfRange(format!("a directive disposition {name:?}")))
}

impl PgJobQueue {
    /// Issues the directive `kind` to `runner` in the caller's locked transaction `tx`, and
    /// notifies `msw_directives`, which wakes the feeds once `tx` commits, on any commit. Gives
    /// the new directive's id, a UUIDv7. A runner that is not registered fails the insert, and so
    /// the transaction.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(dead_code, reason = "the lifecycle operations of #812 call it")
    )]
    pub(crate) async fn issue_runner_directive_in(
        tx: &LockedTx,
        runner: &RunnerId,
        kind: directive::Kind,
    ) -> Result<DirectiveId, PgJobQueueError> {
        let id = Uuid::now_v7();
        let (name, fence) = kind_columns(&kind)?;
        let (attempt, epoch) = fence.unzip();
        let body = Directive {
            directive_id: String::new(),
            kind: Some(kind),
        }
        .encode_to_vec();
        tx.execute(
            sql::RUNNER_DIRECTIVE_INSERT,
            &[&id, &runner.0, &name, &body, &attempt, &epoch],
        )
        .await?;
        tx.batch(sql::NOTIFY_RUNNER_DIRECTIVES).await?;
        Ok(DirectiveId(id.to_string()))
    }

    /// The ids of `runner`'s unsettled directives, in issue order. Lock-free.
    pub(crate) async fn unsettled_runner_directives(
        &self,
        runner: &RunnerId,
    ) -> Result<Vec<DirectiveId>, PgJobQueueError> {
        let client = self.single().await?;
        let statement = client
            .prepare_cached(sql::RUNNER_DIRECTIVES_UNSETTLED)
            .await
            .map_err(pg)?;
        client
            .query(&statement, &[&runner.0])
            .await
            .map_err(pg)?
            .iter()
            .map(|row| Ok(DirectiveId(get::<Uuid>(row, 0)?.to_string())))
            .collect()
    }

    /// The directive `id` with its `directive_id` filled in, stamped as handed to a stream now,
    /// unless it is settled; the error of a body that does not decode, which is not stamped,
    /// since no stream is handed it; `None` for a settled or a missing directive. Lock-free: one
    /// read of the body, which never changes, then one guarded stamp that matches no settled row.
    pub(crate) async fn send_runner_directive(
        &self,
        id: &DirectiveId,
    ) -> Result<Option<Result<Directive, prost::DecodeError>>, PgJobQueueError> {
        let Some(stored) = stored_id(id) else {
            return Ok(None);
        };
        let client = self.single().await?;
        let statement = client
            .prepare_cached(sql::RUNNER_DIRECTIVE_BODY)
            .await
            .map_err(pg)?;
        let Some(row) = client.query_opt(&statement, &[&stored]).await.map_err(pg)? else {
            return Ok(None);
        };
        let body: Vec<u8> = get(&row, 0)?;
        let mut directive = match Directive::decode(body.as_slice()) {
            Ok(directive) => directive,
            Err(error) => return Ok(Some(Err(error))),
        };
        let statement = client
            .prepare_cached(sql::RUNNER_DIRECTIVE_SEND)
            .await
            .map_err(pg)?;
        let stamped = client
            .autocommit(client.execute(&statement, &[&stored]))
            .await
            .map_err(pg)?;
        if stamped == 0 {
            // Settled since the read.
            return Ok(None);
        }
        directive.directive_id = id.0.clone();
        Ok(Some(Ok(directive)))
    }

    /// How `runner`'s directive `id` stands for its delivery; `None` when the runner has no such
    /// directive. Lock-free.
    pub(crate) async fn runner_directive_delivery(
        &self,
        runner: &RunnerId,
        id: &DirectiveId,
    ) -> Result<Option<RunnerDirectiveDelivery>, PgJobQueueError> {
        let Some(stored) = stored_id(id) else {
            return Ok(None);
        };
        let client = self.single().await?;
        let statement = client
            .prepare_cached(sql::RUNNER_DIRECTIVE_STATE)
            .await
            .map_err(pg)?;
        let Some(row) = client
            .query_opt(&statement, &[&stored, &runner.0])
            .await
            .map_err(pg)?
        else {
            return Ok(None);
        };
        let sent: bool = get(&row, 0)?;
        let settled: bool = get(&row, 1)?;
        let named: Option<String> = get(&row, 2)?;
        let void: bool = get(&row, 3)?;
        Ok(Some(match (void, settled, named) {
            (true, _, _) => RunnerDirectiveDelivery::Void,
            (false, true, Some(name)) => RunnerDirectiveDelivery::Delivered(disposition(&name)?),
            (false, true, None) => {
                return Err(PgJobQueueError::OutOfRange(
                    "a settled directive with no disposition".to_owned(),
                ));
            }
            (false, false, _) => RunnerDirectiveDelivery::Pending { sent },
        }))
    }

    /// Settles `runner`'s directive named by `receipt` with the receipt's disposition, unless it
    /// is settled already: [`RunnerReceiptSettled::Settled`] when this receipt settled it,
    /// [`RunnerReceiptSettled::AlreadySettled`] when an earlier receipt, or a void, did, and
    /// [`RunnerReceiptSettled::Unknown`] when the runner has no such directive. A disposition that
    /// is unspecified or unknown is [`PgJobQueueError::OutOfRange`], before any write.
    ///
    /// Lock-free: one guarded update, and on a miss one read, which need no shared transaction,
    /// since a settled directive never becomes unsettled again.
    pub(crate) async fn settle_runner_directive(
        &self,
        runner: &RunnerId,
        receipt: &DirectiveReceipt,
    ) -> Result<RunnerReceiptSettled, PgJobQueueError> {
        let disposition = DirectiveDisposition::try_from(receipt.disposition)
            .ok()
            .filter(|disposition| *disposition != DirectiveDisposition::Unspecified)
            .ok_or_else(|| {
                PgJobQueueError::OutOfRange(format!(
                    "a directive receipt's disposition {}",
                    receipt.disposition
                ))
            })?;
        let id = DirectiveId(receipt.directive_id.clone());
        let Some(stored) = stored_id(&id) else {
            return Ok(RunnerReceiptSettled::Unknown);
        };
        let client = self.single().await?;
        let statement = client
            .prepare_cached(sql::RUNNER_DIRECTIVE_SETTLE)
            .await
            .map_err(pg)?;
        let updated = client
            .autocommit(client.execute(
                &statement,
                &[&stored, &runner.0, &disposition.as_str_name()],
            ))
            .await
            .map_err(pg)?;
        if updated > 0 {
            return Ok(RunnerReceiptSettled::Settled);
        }
        let statement = client
            .prepare_cached(sql::RUNNER_DIRECTIVE_STATE)
            .await
            .map_err(pg)?;
        let found = client
            .query_opt(&statement, &[&stored, &runner.0])
            .await
            .map_err(pg)?;
        Ok(if found.is_some() {
            RunnerReceiptSettled::AlreadySettled
        } else {
            RunnerReceiptSettled::Unknown
        })
    }
}
