//! `mintswarm-board`: a read-only departures board of one repository's work items, served from
//! tracker state alone and held in memory.
//!
//! One refresh task owns all of the board's state, a [`Projection`](state::Projection) holding
//! the one item graph, and after each refresh publishes the `/api/board` body, which the HTTP
//! handlers only read. A refresh runs on start, then every `BOARD_POLL_SECS`, and whenever a
//! verified webhook delivery asks for one: the delivery is answered `202` at once and its
//! [`Scope`] put into one pending slot, so a burst of deliveries during a refresh runs as one
//! further refresh. Refreshes never overlap. A refresh that fails keeps the last view and logs
//! one warning with the error's class.
//!
//! Every refresh runs the [`reconcile`] listings and the per-item reads its scope needs, using
//! only GETs and the installation-token mint. [`Handle::settled`] waits until every refresh asked
//! for before the call has finished.
//!
//! The routes are in [`http`], the response's shape in [`view`] and the events in [`events`].

pub mod config;
pub mod events;
pub mod http;
pub mod reconcile;
pub mod state;
pub mod view;

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use mintswarm_github::Clock;
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, MissedTickBehavior};

use crate::config::Config;
use crate::reconcile::{Reader, ReaderError, RefreshError, Snapshot};
use crate::state::Projection;

pub use crate::reconcile::Scope;

/// Why the board could not start.
#[derive(Debug, thiserror::Error)]
pub enum BoardError {
    /// The GitHub clients could not be built.
    #[error(transparent)]
    Reader(#[from] ReaderError),
}

/// A started board: its routes and a handle on its refresh task.
#[derive(Debug)]
pub struct Running {
    /// The routes, ready to serve.
    pub router: Router,
    /// The handle on the refresh task.
    pub handle: Handle,
}

/// Starts the board for `config` against the GitHub API at `api_base`, reading time from
/// `clock`: spawns the refresh task, with a first full refresh already asked for.
///
/// It must be called within a Tokio runtime.
pub fn start(config: Config, api_base: &str, clock: Clock) -> Result<Running, BoardError> {
    let reader = Reader::new(&config, api_base, clock.clone())?;
    let projection = Projection::new(&config.repository(), config.poll_secs, clock.now());
    let handle = Handle::new();
    handle.request(Scope::All);
    tokio::spawn(drive(
        handle.clone(),
        Duration::from_secs(config.poll_secs),
        Board {
            reader,
            projection,
            clock,
        },
    ));
    let router = http::router(
        handle.clone(),
        config.webhook_secret.clone(),
        config.repository(),
    );
    Ok(Running { router, handle })
}

/// A handle on the refresh task: asks for refreshes, waits for them, and reads what the last
/// one published. A clone is a handle on the same task.
#[derive(Clone)]
pub struct Handle {
    shared: Arc<Shared>,
}

struct Shared {
    slot: Mutex<Slot>,
    wake: Notify,
    /// The number of the last request whose refresh has finished.
    done: watch::Sender<u64>,
    published: RwLock<Option<Bytes>>,
}

/// The pending scope and the number of requests made so far.
#[derive(Default)]
struct Slot {
    pending: Option<Scope>,
    requested: u64,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("ready", &self.is_ready())
            .finish_non_exhaustive()
    }
}

impl Handle {
    fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                slot: Mutex::new(Slot::default()),
                wake: Notify::new(),
                done: watch::Sender::new(0),
                published: RwLock::new(None),
            }),
        }
    }

    /// Asks for a refresh of `scope`. It joins the pending scope, if one waits, so requests
    /// made while a refresh runs make one further refresh.
    pub fn request(&self, scope: Scope) {
        {
            let mut slot = self.slot();
            slot.requested += 1;
            slot.pending = Some(match slot.pending.take() {
                Some(pending) => pending.merge(scope),
                None => scope,
            });
        }
        self.shared.wake.notify_one();
    }

    /// Asks for a full refresh.
    pub fn reconcile_now(&self) {
        self.request(Scope::All);
    }

    /// Waits until every refresh asked for before this call has finished, whether it succeeded
    /// or not.
    pub async fn settled(&self) {
        let target = self.slot().requested;
        let mut done = self.shared.done.subscribe();
        // The sender lives in the shared state this handle holds, so it is never dropped here.
        let _ = done.wait_for(|done| *done >= target).await;
    }

    /// Whether a refresh has finished and published a view.
    pub fn is_ready(&self) -> bool {
        self.board().is_some()
    }

    /// The `/api/board` body the last successful refresh published.
    pub fn board(&self) -> Option<Bytes> {
        self.shared
            .published
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn publish(&self, body: Vec<u8>) {
        *self
            .shared
            .published
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Bytes::from(body));
    }

    /// The pending scope and the number of the last request it covers.
    fn take(&self) -> Option<(Scope, u64)> {
        let mut slot = self.slot();
        let requested = slot.requested;
        slot.pending.take().map(|scope| (scope, requested))
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.shared
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// One refresh of a scope, giving the body to publish when it succeeded.
trait Refresh: Send + 'static {
    fn refresh(&mut self, scope: Scope) -> impl Future<Output = Option<Vec<u8>>> + Send;
}

/// The refresh task: a full refresh every `poll`, the first one `poll` after the start, and the
/// refreshes `handle` asks for, one at a time.
async fn drive(handle: Handle, poll: Duration, mut refresher: impl Refresh) {
    let mut interval = tokio::time::interval_at(Instant::now() + poll, poll);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = handle.shared.wake.notified() => {}
            _ = interval.tick() => handle.request(Scope::All),
        }
        while let Some((scope, covered)) = handle.take() {
            if let Some(body) = refresher.refresh(scope).await {
                handle.publish(body);
            }
            handle.shared.done.send_replace(covered);
        }
    }
}

/// The board's refresher: the reader, the projection and the clock.
struct Board {
    reader: Reader,
    projection: Projection,
    clock: Clock,
}

impl Board {
    async fn try_refresh(&mut self, scope: Scope) -> Result<(), RefreshError> {
        let now = self.clock.now();
        let token = self.reader.token().await?;
        let listings = self.reader.list(&token, now).await?;
        let plan = self.projection.plan(&listings, &scope);
        let reads = self.reader.read(&token, &plan, now).await?;
        self.projection
            .apply(Snapshot { listings, reads }, &scope, now);
        Ok(())
    }
}

impl Refresh for Board {
    async fn refresh(&mut self, scope: Scope) -> Option<Vec<u8>> {
        match self.try_refresh(scope).await {
            Ok(()) => Some(self.projection.publish()),
            Err(error) => {
                tracing::warn!(
                    class = error.class(),
                    %error,
                    "the refresh failed; the board keeps its last view"
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Semaphore;

    use super::*;

    /// A refresher that records each scope and waits for a permit before it finishes.
    struct Gated {
        scopes: Arc<Mutex<Vec<Scope>>>,
        gate: Arc<Semaphore>,
        started: Arc<AtomicUsize>,
        entered: Arc<Notify>,
    }

    impl Refresh for Gated {
        async fn refresh(&mut self, scope: Scope) -> Option<Vec<u8>> {
            self.scopes.lock().unwrap().push(scope);
            self.started.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_one();
            self.gate.acquire().await.unwrap().forget();
            Some(b"{}".to_vec())
        }
    }

    #[tokio::test]
    async fn requests_during_a_refresh_run_as_one_more() {
        let handle = Handle::new();
        let scopes = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(Semaphore::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        handle.request(Scope::All);
        tokio::spawn(drive(
            handle.clone(),
            Duration::from_secs(3600),
            Gated {
                scopes: Arc::clone(&scopes),
                gate: Arc::clone(&gate),
                started: Arc::clone(&started),
                entered: Arc::clone(&entered),
            },
        ));
        entered.notified().await;
        assert!(!handle.is_ready());

        handle.request(Scope::Named([1].into()));
        handle.request(Scope::Named([2].into()));
        handle.request(Scope::Named([3].into()));
        gate.add_permits(2);
        handle.settled().await;

        assert!(handle.is_ready());
        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(
            *scopes.lock().unwrap(),
            [Scope::All, Scope::Named([1, 2, 3].into())]
        );
    }

    #[tokio::test]
    async fn settled_returns_at_once_with_nothing_asked() {
        Handle::new().settled().await;
    }
}
