//! The plane's tracker adapters: implementations of the capability traits of
//! [`mintswarm_domain::tracker`] over a tracker's API, design §9.

pub mod github;

use std::future::Future;
use std::time::Duration;

use mintswarm_github::{IssueList, IssueQuery, PullSummary};

/// What kind of failure a tracker read ended in, as a caller that reads the tracker on the
/// plane's behalf must tell apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFailureKind {
    /// The tracker has no such item, or does not show it to the reader.
    NotFound,
    /// The tracker refused the read for a rate limit, with the wait it asked for, if any.
    RateLimited {
        /// The host's wait.
        retry_after: Option<Duration>,
    },
    /// Any other failure.
    Other,
}

/// A tracker error that tells which [`ReadFailureKind`] a read ended in.
pub trait ReadFailure {
    /// The kind of failure this error is.
    fn read_failure(&self) -> ReadFailureKind;
}

/// Lists a repository's issues and open pull requests.
pub trait Listing: Send + Sync {
    /// Why a listing failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// The issues `query` asks for, with the tracker's clock at the first reply.
    fn list_issues(
        &self,
        query: &IssueQuery,
    ) -> impl Future<Output = Result<IssueList, Self::Error>> + Send;

    /// The open pull requests, most recently updated first, from at most
    /// [`MAX_PAGES`](mintswarm_github::MAX_PAGES) pages.
    fn list_open_pulls(&self)
    -> impl Future<Output = Result<Vec<PullSummary>, Self::Error>> + Send;
}
