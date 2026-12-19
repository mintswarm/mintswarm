//! What a piece of work costs on GitHub's API: the requests sent and the quota left, counted by
//! the one sender every request passes.
//!
//! A [`Meter`] counts only inside [`Meter::scope`], a task-local scope: every request the scoped
//! future sends on its own task is counted, retries included, and nothing outside a scope is. A
//! task spawned inside the scope is not part of it.
//!
//! The quota is what GitHub's `x-ratelimit-remaining`, `x-ratelimit-limit` and
//! `x-ratelimit-resource` headers say. Each resource has a quota of its own, `core` for REST and
//! `graphql` for GraphQL, and so has each installation; the meter keeps the lowest remaining
//! count per resource, with the limit beside it.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The rate limit resource of GitHub's REST API.
pub const CORE_RESOURCE: &str = "core";
/// The rate limit resource of GitHub's GraphQL API.
pub const GRAPHQL_RESOURCE: &str = "graphql";

tokio::task_local! {
    static METER: Meter;
}

/// What is left of one resource's hourly quota.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    /// The requests, or GraphQL points, left until the quota's reset.
    pub remaining: u64,
    /// The whole quota; `None` when the reply named none.
    pub limit: Option<u64>,
}

/// What a [`Meter`] has counted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metered {
    /// The REST requests sent, retries and 304 replies included.
    pub rest: u64,
    /// The GraphQL requests sent, retries included.
    pub graphql: u64,
    /// The requests answered 304, which cost no quota.
    pub not_modified: u64,
    /// The lowest quota left seen per resource, by the resource's name.
    pub quotas: BTreeMap<String, Quota>,
}

/// Counts the requests of the work run in its scope. A clone is a handle on the same counts.
#[derive(Clone, Debug, Default)]
pub struct Meter {
    counted: Arc<Mutex<Metered>>,
}

impl Meter {
    /// A meter that has counted nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `work` with every request it sends counted by this meter. A scope inside another
    /// counts on its own meter only.
    pub async fn scope<F: Future>(&self, work: F) -> F::Output {
        METER.scope(self.clone(), work).await
    }

    /// What the meter has counted so far.
    pub fn read(&self) -> Metered {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Metered> {
        // The counts are plain numbers, so a panic elsewhere leaves nothing half-written.
        self.counted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The rate limit headers of one reply, as sent.
#[derive(Debug, Default)]
pub(crate) struct QuotaHeaders {
    pub remaining: Option<String>,
    pub limit: Option<String>,
    pub resource: Option<String>,
}

/// Counts one request sent, to GraphQL or to REST, on the scope's meter; nothing outside a scope.
pub(crate) fn count_sent(graphql: bool) {
    let _ = METER.try_with(|meter| {
        let mut counted = meter.lock();
        if graphql {
            counted.graphql += 1;
        } else {
            counted.rest += 1;
        }
    });
}

/// Notes one reply on the scope's meter: whether it was a 304, and the quota its `headers` name.
/// A reply with no readable remaining count leaves the quotas as they are, and one that names
/// no resource counts under its API's own.
pub(crate) fn note_reply(graphql: bool, not_modified: bool, headers: QuotaHeaders) {
    let _ = METER.try_with(|meter| {
        let mut counted = meter.lock();
        if not_modified {
            counted.not_modified += 1;
        }
        let number = |text: Option<String>| text.and_then(|text| text.trim().parse::<u64>().ok());
        let Some(remaining) = number(headers.remaining) else {
            return;
        };
        let quota = Quota {
            remaining,
            limit: number(headers.limit),
        };
        let resource = headers.resource.unwrap_or_else(|| {
            let own = if graphql {
                GRAPHQL_RESOURCE
            } else {
                CORE_RESOURCE
            };
            own.to_owned()
        });
        counted
            .quotas
            .entry(resource)
            .and_modify(|lowest| {
                if quota.remaining < lowest.remaining {
                    *lowest = quota;
                }
            })
            .or_insert(quota);
    });
}
