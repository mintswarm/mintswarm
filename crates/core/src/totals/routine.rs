//! The routine counters (#2602): the plane's polls by source and result, and the latency of its
//! GitHub requests in a fixed-bucket histogram by operation class and outcome. Every label value
//! is one of a fixed enum's names, and neither series has a project label. Inside the item-less
//! scope the observer also counts each rate-limited request in [`super::OPERATIONAL`], under its
//! resource.

use std::sync::Arc;

use mintswarm_github::observe::{Observed, Outcome, RequestObserver};

use super::operational::{Operational, OperationalClass, itemless_source};
use super::{Counter, Histogram, Labels, Totals};

/// The latency of each GitHub request attempt, in seconds, labelled `operation` and `outcome`.
pub static REQUEST_DURATION: Histogram = Histogram {
    name: "mintswarm.github.request.duration",
    bounds: &[
        0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0, 30.0,
    ],
};

/// Every histogram in code, the bounds [`PgTotals::read`](super::PgTotals::read) pairs stored
/// histograms with.
pub static HISTOGRAMS: &[&Histogram] = &[&REQUEST_DURATION];

/// The plane's polls, labelled `source` and `result`.
pub static POLLS: Counter = Counter {
    name: "mintswarm.poll",
};

/// What polls: one of the plane's routine loops.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PollSource {
    /// The `github_status_poll` job, one read of GitHub's status page.
    GithubStatusPoll,
    /// One run of a project's probes.
    ProjectProbe,
    /// One check of the settings branch's head by the trust loop.
    TrustLoop,
}

impl PollSource {
    /// Every source, in this order.
    pub const ALL: [Self; 3] = [Self::GithubStatusPoll, Self::ProjectProbe, Self::TrustLoop];

    /// The source's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GithubStatusPoll => "github_status_poll",
            Self::ProjectProbe => "project_probe",
            Self::TrustLoop => "trust_loop",
        }
    }
}

/// What one poll found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PollResult {
    /// Something changed since the poll before.
    Changed,
    /// Nothing changed.
    Unchanged,
    /// The poll could not find out.
    Failed,
}

impl PollResult {
    /// Every result, in this order.
    pub const ALL: [Self; 3] = [Self::Changed, Self::Unchanged, Self::Failed];

    /// The result's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Unchanged => "unchanged",
            Self::Failed => "failed",
        }
    }
}

/// The request observer over an instance's totals: each attempt is one observation of
/// [`REQUEST_DURATION`], and a rate-limited attempt with its resource, made inside the item-less
/// scope ([`super::itemless`]), also counts one `rate_limited` in [`super::OPERATIONAL`] under
/// that resource and the scope's source.
#[derive(Clone, Debug)]
pub struct TotalsObserver(Arc<Totals>);

impl TotalsObserver {
    /// An observer recording into `totals`.
    pub fn new(totals: Arc<Totals>) -> Self {
        Self(totals)
    }
}

impl RequestObserver for TotalsObserver {
    fn observe(&self, observed: &Observed) {
        self.0.observe(
            &REQUEST_DURATION,
            Labels::new([
                ("operation", observed.operation.as_str()),
                ("outcome", observed.outcome.as_str()),
            ]),
            observed.elapsed.as_secs_f64(),
        );
        if observed.outcome == Outcome::RateLimited
            && let Some(resource) = observed.resource
            && let Some(source) = itemless_source()
        {
            Operational::new(Arc::clone(&self.0))
                .rate_limited(source, OperationalClass::of_resource(resource));
        }
    }
}

/// Counts polls into an instance's totals. A clone counts into the same totals.
#[derive(Clone, Debug)]
pub struct Polls(Arc<Totals>);

impl Polls {
    /// A recorder counting into `totals`.
    pub fn new(totals: Arc<Totals>) -> Self {
        Self(totals)
    }

    /// Counts one poll of `source` that found `result`.
    pub fn record(&self, source: PollSource, result: PollResult) {
        self.0.add(
            &POLLS,
            Labels::new([("source", source.as_str()), ("result", result.as_str())]),
            1,
        );
    }

    /// The item-less counts' recorder over the same totals.
    pub fn operational(&self) -> Operational {
        Operational::new(Arc::clone(&self.0))
    }
}
