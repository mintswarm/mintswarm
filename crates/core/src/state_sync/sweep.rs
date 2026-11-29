//! The reconcile sweep, design §10: closes and links missed while the plane was down, or lost
//! in a watch-log gap, are still applied.
//!
//! A [`Sweeper`] runs one sweep per trigger: at plane start and on every watch-log gap. Triggers
//! that arrive during a sweep give exactly one follow-up. A sweep lists the trusted issues
//! through a [`Listing`] in the order [`queries`] gives, queues each on the repository's one
//! queue with cause [`Cause::Sweep`](super::rule::Cause::Sweep) and evaluates nothing itself.
//! It then waits for the worker to report the final outcome of every issue it queued, the
//! pending set's included, and only when none was `failed` or `deferred`, and every listing
//! answered, stores the first listing's `Date` as the repository's checkpoint through a
//! [`CheckpointStore`].

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use mintswarm_config::{Trust, TrustMatch};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{IssueList, IssueQuery, IssueState};
use tokio::sync::Notify;

use super::queue::StateSync;
use super::store::CheckpointStore;

/// Lists a repository's issues.
pub trait Listing: Send + Sync {
    /// Why a listing failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// The issues `query` asks for, with the tracker's clock at the first reply.
    fn list_issues(
        &self,
        query: &IssueQuery,
    ) -> impl Future<Output = Result<IssueList, Self::Error>> + Send;
}

/// The listings of one sweep under `trust`, in order, with the checkpoint `since`.
///
/// Each trusted label is one listing, and under `match: any` so is each trusted author, after
/// the labels; under `match: all` there are labels only, and the evaluation's trust check
/// filters the authors. With a checkpoint, the `state=open` listings come first, then the same
/// listings with `state=all` since the checkpoint. Without one there are only the `state=all`
/// listings with no `since`, which hold every open issue too. An empty trust list gives none.
pub fn queries(trust: &Trust, since: Option<&str>) -> Vec<IssueQuery> {
    let mut filters: Vec<(Vec<String>, Option<Login>)> = trust
        .labels
        .iter()
        .map(|label| (vec![label.clone()], None))
        .collect();
    if trust.r#match == TrustMatch::Any {
        filters.extend(
            trust
                .authors
                .iter()
                .map(|author| (Vec::new(), Some(author.clone()))),
        );
    }
    let listing = |state: IssueState, since: Option<&str>| {
        filters
            .iter()
            .map(move |(labels, creator)| IssueQuery {
                state,
                since: since.map(str::to_owned),
                labels: labels.clone(),
                creator: creator.clone(),
            })
            .collect::<Vec<_>>()
    };
    match since {
        Some(since) => {
            let mut queries = listing(IssueState::Open, None);
            queries.extend(listing(IssueState::All, Some(since)));
            queries
        }
        None => listing(IssueState::All, None),
    }
}

/// What one sweep did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SweepOutcome {
    /// How many distinct issues the listings gave.
    pub listed: usize,
    /// Whether every listing answered, every evaluation completed and the checkpoint, if any
    /// was due, was stored.
    pub clean: bool,
    /// The checkpoint stored; `None` when none was.
    pub stored: Option<String>,
}

/// Starts a sweep; cloned for each source of triggers.
#[derive(Clone, Debug)]
pub struct SweepTrigger {
    notify: Arc<Notify>,
}

impl SweepTrigger {
    /// Asks for a sweep. However many arrive during a sweep, they give one follow-up.
    pub fn trigger(&self) {
        self.notify.notify_one();
    }
}

/// The sweep of one repository's queue.
pub struct Sweeper<L, C> {
    handle: StateSync,
    listing: Arc<L>,
    store: Arc<C>,
    trust: Trust,
    notify: Arc<Notify>,
}

impl<L: Listing, C: CheckpointStore> Sweeper<L, C> {
    /// The sweeper of `handle`'s repository, listing through `listing` the issues `trust`
    /// trusts and keeping its checkpoint in `store`, and the trigger that starts its sweeps.
    pub fn new(
        handle: StateSync,
        listing: Arc<L>,
        store: Arc<C>,
        trust: Trust,
    ) -> (SweepTrigger, Self) {
        let notify = Arc::new(Notify::new());
        let trigger = SweepTrigger {
            notify: Arc::clone(&notify),
        };
        let sweeper = Self {
            handle,
            listing,
            store,
            trust,
            notify,
        };
        (trigger, sweeper)
    }

    /// Runs one sweep per trigger, for ever. A trigger during a sweep keeps one permit, so it
    /// gives exactly one follow-up.
    pub async fn run(self) {
        loop {
            self.notify.notified().await;
            self.sweep_once().await;
        }
    }

    /// Lists, queues and waits for one sweep, then stores the first listing's `Date` when the
    /// sweep was clean.
    ///
    /// A failed checkpoint read lists with no `since`. A listing error, a store error or a
    /// sweep that never hears back each make the sweep not clean; the issues already listed
    /// are still queued.
    pub async fn sweep_once(&self) -> SweepOutcome {
        let repository = self.handle.repository().to_owned();
        let mut clean = true;
        let since = match self.store.load(&repository).await {
            Ok(since) => since,
            Err(error) => {
                tracing::warn!(target: "state_sync", repository, %error,
                    "the sweep's checkpoint cannot be read, so it lists everything");
                clean = false;
                None
            }
        };
        let mut date = None;
        let mut seen = HashSet::new();
        let mut issues: Vec<IssueNumber> = Vec::new();
        for query in queries(&self.trust, since.as_deref()) {
            match self.listing.list_issues(&query).await {
                Ok(list) => {
                    date.get_or_insert(list.date);
                    for issue in list.issues {
                        if seen.insert(issue.number.0) {
                            issues.push(issue.number);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(target: "state_sync", repository, ?query, %error,
                        "a sweep listing failed, so the checkpoint is not moved");
                    clean = false;
                }
            }
        }
        let listed = issues.len();
        let completed = self.handle.begin_sweep(issues).await.unwrap_or(false);
        if !completed {
            tracing::warn!(target: "state_sync", repository,
                "a sweep evaluation did not complete, so the checkpoint is not moved");
            clean = false;
        }
        let mut stored = None;
        if clean && let Some(date) = date {
            match self.store.advance(&repository, &date).await {
                Ok(()) => stored = Some(date),
                Err(error) => {
                    tracing::warn!(target: "state_sync", repository, %error,
                        "the sweep's checkpoint cannot be stored");
                    clean = false;
                }
            }
        }
        SweepOutcome {
            listed,
            clean,
            stored,
        }
    }
}
