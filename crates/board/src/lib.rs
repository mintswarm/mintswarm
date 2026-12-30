//! `mintswarm-board`: a read-only departures board of one repository's work items, served from
//! tracker state and the repository config's merge row and component labels, and held in memory.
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
//! only GETs and the installation-token mint. Before its reads, each refresh loads the
//! [`KeeperChecks`](reconcile::KeeperChecks) from the repository config's merge row, which the
//! checks count skips keeper runs by, and the [`ItemComponents`](view::ItemComponents) from its
//! component labels and component names, which name items' components. A config that is absent
//! empties both; one that does not load keeps the last ones loaded. Either logs one warning with its class, and neither fails
//! the refresh. [`Handle::settled`] waits until every refresh asked
//! for before the call has finished.
//!
//! The routes are in [`http`], the response's shape in [`view`] and the events in [`events`].

pub mod config;
pub mod events;
pub mod http;
pub mod reconcile;
pub mod state;
pub mod view;

use std::collections::BTreeSet;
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
use mintswarm_core::watch::LoadTrustError;
use mintswarm_github::Token;

use crate::reconcile::{
    KeeperChecks, Listings, ReadPlan, Reader, ReaderError, RefreshError, Snapshot,
};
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
    tokio::spawn(tick(
        handle.clone(),
        Duration::from_secs(config.poll_secs),
        Duration::from_secs(config.full_secs),
    ));
    tokio::spawn(drive(
        handle.clone(),
        Board {
            reader,
            projection,
            clock,
            handle: handle.clone(),
            keeper: KeeperChecks::default(),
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

    /// Marks every request up to `covered` finished; never moves backwards.
    fn finish(&self, covered: u64) {
        self.shared
            .done
            .send_if_modified(|done| (covered > *done).then(|| *done = covered).is_some());
    }

    /// The pending scope, when it is narrower than a full re-read, and the number of the last
    /// request it covers; a pending full re-read stays pending.
    fn take_narrow(&self) -> Option<(Scope, u64)> {
        let mut slot = self.slot();
        if matches!(slot.pending, None | Some(Scope::All)) {
            return None;
        }
        let requested = slot.requested;
        slot.pending.take().map(|scope| (scope, requested))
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

/// The timer task: asks for a refresh of the changed items every `poll` and a full re-read
/// every `full`, each first due one interval after the start. It runs apart from the refresh
/// task, so a poll is asked for, and served between batches, while a long re-read reads.
async fn tick(handle: Handle, poll: Duration, full: Duration) {
    let mut polls = tokio::time::interval_at(Instant::now() + poll, poll);
    polls.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut fulls = tokio::time::interval_at(Instant::now() + full, full);
    fulls.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = polls.tick() => handle.request(Scope::changed()),
            _ = fulls.tick() => handle.request(Scope::All),
        }
    }
}

/// The refresh task: the refreshes `handle` asks for, one at a time.
async fn drive(handle: Handle, mut refresher: impl Refresh) {
    loop {
        handle.shared.wake.notified().await;
        while let Some((scope, covered)) = handle.take() {
            if let Some(body) = refresher.refresh(scope).await {
                handle.publish(body);
            }
            handle.finish(covered);
        }
    }
}

/// The board's refresher: the reader, the projection and the clock, the handle it publishes
/// partial views through while a long refresh reads, and the keeper checks last loaded.
struct Board {
    reader: Reader,
    projection: Projection,
    clock: Clock,
    handle: Handle,
    keeper: KeeperChecks,
}

/// `listings` without the issues a projection does not show yet (`tracks` is false) and a
/// read has not reached yet (not in `read`): until its last batch, such an issue is left out,
/// rather than shown without its state or dropped as gone.
fn partial(listings: &Listings, read: &BTreeSet<u64>, tracks: impl Fn(u64) -> bool) -> Listings {
    Listings {
        issues: listings
            .issues
            .iter()
            .filter(|issue| read.contains(&issue.number.0) || tracks(issue.number.0))
            .cloned()
            .collect(),
        pulls: listings.pulls.clone(),
        merged_prs: listings.merged_prs,
    }
}

/// The most issues one batch of a refresh reads before the board is published again.
const BATCH: usize = 20;

/// `plan` split into batches of at most [`BATCH`] issues, the most recently updated first, so
/// a long refresh (the first one reads every listed issue) shows active work within seconds.
/// The first batch also carries every review, checks and mergeability read and the recent listing; there is
/// always at least one batch.
fn batches(listings: &Listings, plan: ReadPlan) -> Vec<ReadPlan> {
    let mut order = listings
        .issues
        .iter()
        .filter(|issue| plan.issues.contains_key(&issue.number.0))
        .map(|issue| (issue.updated_at.clone(), issue.number.0))
        .collect::<Vec<_>>();
    order.sort_by(|a, b| b.cmp(a));
    let mut batches = order
        .chunks(BATCH)
        .map(|chunk| ReadPlan {
            issues: chunk
                .iter()
                .map(|(_, number)| (*number, plan.issues[number]))
                .collect(),
            ..ReadPlan::default()
        })
        .collect::<Vec<_>>();
    if batches.is_empty() {
        batches.push(ReadPlan::default());
    }
    batches[0].reviews = plan.reviews;
    batches[0].checks = plan.checks;
    batches[0].mergeable = plan.mergeable;
    batches[0].recent = plan.recent;
    batches
}

impl Board {
    /// Loads the keeper checks and the item components from the repository config with
    /// `token`. An absent config empties them, and a config that cannot be read, is not text or
    /// is not valid keeps the last ones; each logs one warning with its class, and the refresh
    /// goes on.
    async fn load_keeper(&mut self, token: &Token) {
        let error = match self.reader.repo_settings(token).await {
            Ok(settings) => {
                self.keeper = settings.keeper;
                self.projection.set_components(settings.components);
                return;
            }
            Err(error) => error,
        };
        let class = match error {
            LoadTrustError::Missing => {
                self.keeper = KeeperChecks::default();
                self.projection.set_components(Default::default());
                "config_missing"
            }
            LoadTrustError::Read(_) => "config_read",
            LoadTrustError::NotText => "config_not_text",
            LoadTrustError::Config(_) => "config_invalid",
        };
        tracing::warn!(
            class,
            %error,
            "the repository config did not load; the refresh goes on"
        );
    }

    /// Refreshes the narrow scopes asked for while a long refresh reads, between its batches,
    /// so a delivery shows within one batch rather than after the whole read.
    async fn serve_narrow(&mut self) {
        while let Some((scope, covered)) = self.handle.take_narrow() {
            // Boxed, as it may come back here between its own batches.
            if let Ok(()) = Box::pin(self.try_refresh(scope)).await {
                self.handle.publish(self.projection.publish());
            }
            // The counter is one sequence, so this also counts the long refresh's own request
            // as finished: a waiter on it may return while its later batches still read.
            self.handle.finish(covered);
        }
    }

    /// A full re-read of a board already serving: read into a fresh projection on the side,
    /// serving the polls and deliveries asked for meanwhile on the served one, then swap it in
    /// whole and ask for a poll to pick up what changed during the read.
    async fn re_read(&mut self) -> Result<(), RefreshError> {
        let now = self.clock.now();
        let token = self.reader.token().await?;
        self.load_keeper(&token).await;
        let listings = self.reader.list(&token, now).await?;
        let mut shadow = self.projection.shadow(now);
        let plan = shadow.plan(&listings, &Scope::All);
        let batches = batches(&listings, plan);
        let last = batches.len() - 1;
        let mut read = BTreeSet::new();
        for (index, batch) in batches.into_iter().enumerate() {
            read.extend(batch.issues.keys().copied());
            let reads = self.reader.read(&token, &batch, &self.keeper, now).await?;
            let listed = if index == last {
                listings.clone()
            } else {
                partial(&listings, &read, |number| shadow.tracks(number))
            };
            shadow.apply(
                Snapshot {
                    listings: listed,
                    reads,
                },
                &Scope::All,
                self.clock.now(),
            );
            if index != last {
                self.serve_narrow().await;
            }
        }
        self.projection.adopt(shadow, self.clock.now());
        self.handle.request(Scope::changed());
        Ok(())
    }

    async fn try_refresh(&mut self, scope: Scope) -> Result<(), RefreshError> {
        if scope == Scope::All && self.projection.is_ready() {
            return self.re_read().await;
        }
        let now = self.clock.now();
        let token = self.reader.token().await?;
        self.load_keeper(&token).await;
        let listings = self.reader.list(&token, now).await?;
        let plan = self.projection.plan(&listings, &scope);
        let batches = batches(&listings, plan);
        let last = batches.len() - 1;
        let mut read = BTreeSet::new();
        for (index, batch) in batches.into_iter().enumerate() {
            read.extend(batch.issues.keys().copied());
            let reads = self.reader.read(&token, &batch, &self.keeper, now).await?;
            // Each batch confirms the view when it is applied, not when the read began: a full
            // re-read takes minutes, and the page judges the board stale by `generated_at`.
            let applied = self.clock.now();
            if index == last {
                self.projection
                    .apply(Snapshot { listings, reads }, &scope, applied);
                break;
            }
            let listed = partial(&listings, &read, |number| self.projection.tracks(number));
            self.projection.apply(
                Snapshot {
                    listings: listed,
                    reads,
                },
                &scope,
                applied,
            );
            self.handle.publish(self.projection.publish());
            self.serve_narrow().await;
        }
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

    use std::collections::BTreeMap;

    use mintswarm_domain::ids::IssueNumber;
    use mintswarm_github::IssueSummary;

    use super::*;

    fn listed(numbers: &[(u64, &str)]) -> Listings {
        Listings {
            issues: numbers
                .iter()
                .map(|(number, updated_at)| IssueSummary {
                    number: IssueNumber(*number),
                    open: true,
                    labels: Vec::new(),
                    person_assigned: false,
                    cut_title: String::new(),
                    updated_at: (*updated_at).to_owned(),
                    closed_at: None,
                    blocked_by: *number % 2,
                    sub_issues: 0,
                    sub_issues_done: 0,
                })
                .collect(),
            pulls: Vec::new(),
            merged_prs: None,
        }
    }

    #[test]
    fn batches_read_the_most_recently_updated_first_and_carry_reviews_once() {
        let numbers = (1..=45)
            .map(|n| (n, format!("2026-12-01T00:{:02}:00Z", n % 60)))
            .collect::<Vec<_>>();
        let pairs = numbers
            .iter()
            .map(|(n, t)| (*n, t.as_str()))
            .collect::<Vec<_>>();
        let listings = listed(&pairs);
        let plan = ReadPlan {
            issues: (1..=45)
                .filter(|n| n % 9 != 0)
                .map(|n| (n, n % 2))
                .collect(),
            reviews: [7, 8].into(),
            checks: BTreeMap::new(),
            mergeable: BTreeSet::new(),
            recent: true,
        };
        let batches = batches(&listings, plan.clone());
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].issues.len(), BATCH);
        assert!(batches[0].issues.contains_key(&44));
        assert!(!batches[0].issues.contains_key(&1));
        assert_eq!(batches[0].reviews, plan.reviews);
        assert!(batches[0].recent);
        assert!(batches[1].reviews.is_empty() && !batches[1].recent);
        let all = batches
            .iter()
            .flat_map(|batch| batch.issues.clone())
            .collect::<BTreeMap<_, _>>();
        assert_eq!(all, plan.issues);
    }

    #[test]
    fn an_empty_plan_is_one_batch_with_its_reviews() {
        let plan = ReadPlan {
            reviews: [3].into(),
            ..ReadPlan::default()
        };
        let batches = batches(&listed(&[(1, "2026-12-01T00:00:00Z")]), plan);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].reviews, [3].into());
    }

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
