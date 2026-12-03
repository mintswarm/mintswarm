//! The plane's tracker adapters: implementations of the capability traits of
//! [`mintswarm_domain::tracker`] over a tracker's API, design §9.

pub mod github;

use std::time::Duration;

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
