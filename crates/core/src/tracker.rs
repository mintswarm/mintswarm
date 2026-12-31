//! The plane's tracker adapters: implementations of the capability traits of
//! [`mintswarm_domain::tracker`] over a tracker's API, design §9, and the plane's own
//! capabilities beside them: the sweep's [`Listing`] and [`BlockersListing`], and the keeper's
//! [`CheckRunPosts`] and [`PullConversations`].

pub mod github;
pub mod handles;
#[cfg(test)]
mod handles_test;
pub mod sources;

use std::future::Future;
use std::time::Duration;

use mintswarm_config::Eligibility;
use mintswarm_domain::engine::IssueFacts;
use mintswarm_domain::field::FieldError;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::retry::{Exhausted, Failure};
use mintswarm_domain::tracker::{Issue, IssueRead, Issues, LabelHistory, TrackerBase};
use mintswarm_github::{
    CheckRunContent, CheckRunState, IssueFilter, IssueList, IssueQuery, OpenIssues, PullSummary,
};
use mintswarm_proto::job::queue::AttemptFailure;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use crate::trust_permissions::TrustRule;

/// Whether `issue` passes the intake trust rule `rule`, with the setters of its trusted labels
/// read now and their roles read through the rule ([`TrustRule::judge_now`]): the one way a
/// single issue is judged. An issue that carries no trusted label fails it with no request. A
/// failed setter read is an error, never an answer; an unknown role trusts no one.
pub async fn is_eligible<T: LabelHistory>(
    tracker: &T,
    rule: &TrustRule,
    issue: &Issue,
) -> Result<bool, T::Error> {
    let carried = rule.carried(&issue.labels);
    if carried.is_empty() {
        return Ok(false);
    }
    let setters = tracker
        .read_label_setters(issue.number.clone(), &carried)
        .await?;
    let judged = rule.judge_now(&issue.labels, &setters).await;
    Ok(judged.eligibility == Eligibility::Trusted)
}

/// What the issue triggers of a pipeline run's entry match `issue` on, read now from `tracker`:
/// its type, as the tracker's raw type name gives it (empty when it has none, which no trigger
/// matches), its labels, and whether it passes the intake trust rule `rule` by
/// [`is_eligible`]. The caller reads it outside any lock, beside the pin's other reads, and
/// gives `rule` a trust with mintswarm's own logins added
/// ([`Trust::with_own`](mintswarm_config::Trust::with_own)). The stored work-item row is never the
/// source, so a type set a moment earlier is the type read. A failed read is an error.
pub async fn issue_facts<T: Issues + LabelHistory>(
    tracker: &T,
    rule: &TrustRule,
    issue: IssueNumber,
) -> Result<IssueFacts, T::Error> {
    let read = tracker.read_issue(issue, None).await?.issue;
    let trusted = is_eligible(tracker, rule, &read).await?;
    Ok(IssueFacts {
        type_: read.type_name.clone().unwrap_or_default(),
        labels: read.labels,
        trusted,
    })
}

/// Why an issue that fails intake trust is refused, with what makes it pass.
pub const UNTRUSTED_ISSUE: &str = "the issue is not trusted: a trusted actor must set its \
     trusted label, and a label that is already there must be removed and set again";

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

/// A tracker error that tells which [`ReadFailureKind`] a read ended in, and whether the failure
/// of a read or a write may clear.
pub trait ReadFailure {
    /// The kind of failure this error is.
    fn read_failure(&self) -> ReadFailureKind;

    /// Whether the same call may succeed later with nothing else changed: the tracker was not
    /// reached, kept failing until the retries ran out, limited the rate, or answered with an
    /// error that names no refusal. A refusal and an item the tracker does not have are lasting,
    /// of a write as of a read.
    fn may_clear(&self) -> bool;
}

/// A tracker error as the attempt's failure: `ATTEMPT_OUTCOME_KIND_THROTTLED` with the host's
/// wait for a rate limit, and `ATTEMPT_OUTCOME_KIND_FAILED` otherwise.
///
/// It is the plane's one producer of a throttled failure: the executor records a throttled
/// failure of an issue's job that carries a wait as a `rate_limited` fact, whose `reset` is the
/// failure's plane time plus that wait, and one with no wait as an `error` of class
/// `rate_limited` alone (`crate::executor::facts`).
pub fn attempt_failure(error: &impl ReadFailure) -> AttemptFailure {
    match error.read_failure() {
        ReadFailureKind::RateLimited { retry_after } => AttemptFailure {
            outcome: AttemptOutcomeKind::Throttled,
            retry_after,
            class: RetryClass::Retryable,
        },
        ReadFailureKind::NotFound | ReadFailureKind::Other => AttemptFailure::failed(),
    }
}

impl ReadFailure for FieldError {
    /// A call whose retries ran out on a rate limit is `RateLimited` with the wait the tracker
    /// named, and anything else is `Other`.
    fn read_failure(&self) -> ReadFailureKind {
        match self {
            Self::Exhausted(Exhausted {
                last: Failure::RateLimited { wait },
                ..
            }) => ReadFailureKind::RateLimited { retry_after: *wait },
            _ => ReadFailureKind::Other,
        }
    }

    fn may_clear(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Exhausted(exhausted) => exhausted.may_clear(),
            Self::Field(_) | Self::Refused(_) => false,
        }
    }
}

impl ReadFailure for RepoReadError {
    /// A rate limit is `RateLimited` with its wait, and anything else is `Other`: a missing
    /// repository reads as a refused credential does.
    fn read_failure(&self) -> ReadFailureKind {
        match self {
            Self::RateLimited { retry_after } => ReadFailureKind::RateLimited {
                retry_after: *retry_after,
            },
            _ => ReadFailureKind::Other,
        }
    }

    fn may_clear(&self) -> bool {
        matches!(self, Self::RateLimited { .. } | Self::Transport(_))
    }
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

/// Lists the blockers of a repository's open issues, many issues a request: what a [`Listing`]'s
/// entries only count. The same read gives who set the label the issues are listed by.
pub trait BlockersListing: Listing {
    /// The blockers of the open issues `filter` names, each with its repository and state, and
    /// who set the filter's label. An
    /// issue or a blocker the tracker does not show is missing from the reply, so a caller
    /// checks each list against its listing entry's
    /// [`blocked_by`](mintswarm_domain::tracker::Issue::blocked_by). An issue whose label's
    /// setter the reply does not show is missing from [`OpenIssues::setters`]: it was not read.
    fn list_issue_blockers(
        &self,
        filter: &IssueFilter,
    ) -> impl Future<Output = Result<OpenIssues, Self::Error>> + Send;
}

/// Reads a pull request's conversation: its issue and its conversation comments, which the
/// keeper's merge and landing read the steers and approvals from.
///
/// It is a core-side capability, beside the domain traits, as [`CheckRunPosts`] is: only the
/// plane's keeper reads a pull request's conversation under its own token set, since a host may
/// refuse an issue read's narrower token on a pull request's number.
pub trait PullConversations: TrackerBase {
    /// Reads pull request `pr`'s issue and every conversation comment on it, as
    /// [`Issues::read_issue`] reads an issue from its start.
    fn read_pull_conversation(
        &self,
        pr: PrNumber,
    ) -> impl Future<Output = Result<IssueRead, Self::Error>> + Send;
}

/// Posts a check run on a commit as the tracker's App: the keeper's skipped poster and its merge
/// write `mintswarm/landing` through it.
///
/// It is a core-side capability, beside the domain traits: only the plane's keeper tracker
/// writes check runs, and no [`mintswarm_domain::tracker::Tracker`] bound gives it.
pub trait CheckRunPosts: TrackerBase {
    /// Sets the App's check run `name` on commit `sha` to `state` with `content`: created when
    /// the App has none of the name there, updated when it has one, and left as it is when it
    /// already holds them.
    fn post_check_run(
        &self,
        sha: RevId,
        name: &str,
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Sets the App's check run `name` on commit `sha` to `state` with `content`, as
    /// [`post_check_run`](CheckRunPosts::post_check_run) does, unless the run holds anything else
    /// than the `expected` state and content, looked up again after every wait of the call.
    /// `true`: the run now holds `state` and `content`, or already did. `false`: it held
    /// something else, and was left as it is.
    fn replace_check_run(
        &self,
        sha: RevId,
        name: &str,
        expected: (CheckRunState, &CheckRunContent),
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Whether a post that failed with `error` was refused for good, so no later attempt of the
    /// same post can land, as [`Merges::may_have_landed`](mintswarm_domain::tracker::Merges::may_have_landed)
    /// tells a merge's fate from its error.
    fn refused_for_good(error: &Self::Error) -> bool;

    /// The wait the host named, when a post that failed with `error` ended on a rate limit, sent
    /// or not; `None` for any other failure. A caller whose post no later run makes waits it out
    /// and posts again, which is safe since a post reads the run first.
    fn rate_limit_wait(error: &Self::Error) -> Option<Duration>;
}
