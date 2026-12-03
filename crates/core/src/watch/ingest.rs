//! [`Ingest`], which brings one verified GitHub delivery into the watch log: it normalises the
//! delivery, resolves its repository to the project that names it, appends it in one store call,
//! retrying a [`StoreFailure::Retry`] error for a bounded time, and moves the head watch forward
//! (design 6.2, 6.3).
//!
//! A delivery whose repository no project names is dropped, never stored, and returned as
//! [`IngestError::Unrouted`] for its caller to log; one that names no repository, such as a
//! `ping` or an `installation` event, is stored as any other. The repository is resolved through
//! the routes of the [`ProjectSenders`], the one map from an event's repository to its project.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::Host;
use tokio::sync::watch;
use tokio::time::Instant;

use super::service::advance;
use super::store::{AppendOutcome, StoreFailure, WatchLog};
use super::{Cursor, ProjectSenders, WatchError, normalise};
use crate::projects::Route;

/// How long [`Ingest::ingest`] waits between two tries of an append that failed with a
/// [`StoreFailure::Retry`] error.
pub const APPEND_RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// How long [`Ingest::ingest`] keeps retrying an append, from its first try.
pub const APPEND_RETRY_FOR: Duration = Duration::from_secs(30);

/// Why a delivery was not stored.
#[derive(Debug, thiserror::Error)]
pub enum IngestError<E: std::error::Error + 'static> {
    /// The delivery has no delivery id or event name, or its body is not a JSON object.
    #[error(transparent)]
    Payload(WatchError),
    /// No project names the delivery's repository, so it was dropped.
    #[error("no project names the repository {repository:?}; the delivery is dropped")]
    Unrouted {
        /// The delivery's repository, as its payload gives it.
        repository: String,
    },
    /// The store failed permanently, or still failed when the retries ran out.
    #[error("the watch log store failed")]
    Store(#[source] E),
    /// The store was recreated under this instance.
    #[error("the watch log store was recreated")]
    Recreated(#[source] E),
    /// The drain deadline passed before the append was done. The event may still have been
    /// stored, in which case a redelivery is a duplicate.
    #[error("the stop deadline passed before the delivery was stored")]
    Undrained,
}

/// Ingest over the store `S`: the store, the head watch the watch service wakes on, and how
/// senders are classed, per project.
#[derive(Debug)]
pub struct Ingest<S> {
    store: Arc<S>,
    head: Arc<watch::Sender<Option<Cursor>>>,
    senders: ProjectSenders,
}

impl<S: WatchLog> Ingest<S> {
    /// Ingest into `store`, moving `head` and classing senders with `senders`, by each
    /// delivery's repository.
    pub fn new(
        store: Arc<S>,
        head: Arc<watch::Sender<Option<Cursor>>>,
        senders: ProjectSenders,
    ) -> Self {
        Self {
            store,
            head,
            senders,
        }
    }

    /// Stores the delivery `delivery` of `event` with the verified raw `body`, received at `at`.
    ///
    /// It normalises once, then resolves the event's repository through the senders' routes: an
    /// unknown one gives [`IngestError::Unrouted`] and stores nothing, and an empty or resolved
    /// one goes on to the append. It appends, retrying a [`StoreFailure::Retry`] error every
    /// [`APPEND_RETRY_INTERVAL`] for up to [`APPEND_RETRY_FOR`]. `deadline` is the drain
    /// deadline of a stop, `None` before it: each try and each wait races it, and when it wins
    /// the result is [`IngestError::Undrained`]. A dropped append either never committed, and
    /// its connection is closed, or committed, and a redelivery is then a duplicate. On
    /// [`AppendOutcome::Appended`] the head moves to the new event, never back.
    pub async fn ingest(
        &self,
        delivery: &str,
        event: &str,
        body: Vec<u8>,
        at: SystemTime,
        deadline: Option<Instant>,
    ) -> Result<AppendOutcome, IngestError<S::Error>> {
        let normalised =
            normalise(delivery, event, body, &self.senders).map_err(IngestError::Payload)?;
        let repository = normalised
            .event
            .subject
            .as_ref()
            .map_or("", |subject| subject.repository.as_str());
        if self.senders.routes().route(Host::Github, repository) == Route::Unknown {
            return Err(IngestError::Unrouted {
                repository: repository.to_owned(),
            });
        }
        let give_up = Instant::now() + APPEND_RETRY_FOR;
        loop {
            let attempt = self.store.append(
                normalised.event.clone(),
                normalised.payload.clone(),
                Some(delivery.to_owned()),
                at,
            );
            let error = match until(deadline, attempt).await {
                None => return Err(IngestError::Undrained),
                Some(Ok(outcome)) => {
                    if let AppendOutcome::Appended(id) = outcome
                        && let Ok(cursor) = Cursor::new(self.store.epoch(), id)
                    {
                        advance(&self.head, Some(cursor));
                    }
                    return Ok(outcome);
                }
                Some(Err(error)) => error,
            };
            match S::failure(&error) {
                StoreFailure::Recreated => return Err(IngestError::Recreated(error)),
                StoreFailure::Retry if Instant::now() + APPEND_RETRY_INTERVAL <= give_up => {}
                StoreFailure::Retry | StoreFailure::Permanent => {
                    return Err(IngestError::Store(error));
                }
            }
            if until(deadline, tokio::time::sleep(APPEND_RETRY_INTERVAL))
                .await
                .is_none()
            {
                return Err(IngestError::Undrained);
            }
        }
    }
}

/// `future`'s output, or `None` when `deadline` comes first.
async fn until<F: Future>(deadline: Option<Instant>, future: F) -> Option<F::Output> {
    match deadline {
        None => Some(future.await),
        Some(deadline) => tokio::time::timeout_at(deadline, future).await.ok(),
    }
}
