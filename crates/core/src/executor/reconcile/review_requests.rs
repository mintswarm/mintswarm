//! `reconcile_pull`'s review requests: it opens one review request job for each person or team
//! a pull request's review is requested from, and ends them once the host no longer lists the
//! request, by the rule of [`review_request_diff`].
//!
//! - **Reads, outside any lock.** After the pull request's reads, the pull request's open review
//!   request jobs are read without the lock, and the members of each team whose job is ending
//!   ([`teams_to_read`]). A members read that fails, a team the host does not find included,
//!   leaves that team unread and never takes the pull request for gone; the reads stop at a rate
//!   limit.
//! - **Write, under the lock.** In the pull row's `LockedTx`, the open jobs are read again and
//!   [`review_request_diff`] gives what to open and how to end the rest: each new job is
//!   inserted with its record, which names the pull request and no work item, each verdict ends
//!   its job as `observed` by the review's author through the tracker, and the rest are deleted
//!   as `withdrawn` with their reason. A team job that would end without its members read, as
//!   when its read failed or another writer opened it after the lock-free read, stays open with
//!   no outcome, and everything else is written all the same.
//! - **After the commit.** A run that left a team unread fails as retryable, or throttled for a
//!   rate limit, once the pull row, the other review requests and the `approve_pr` observation
//!   are done. Until the team reads again, or the pull request closes, merges or becomes a
//!   draft, every run fails so, and later deliveries for the pull request merge into the failed
//!   job and run on its retry schedule; each run still writes the pull row and the other review
//!   requests.

use std::collections::BTreeMap;
use std::time::Duration;

use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{IssueNumber, JobId};
use mintswarm_domain::interaction::{EndingRule, Extent, InteractionEnding};
use mintswarm_domain::item_dag::pull::{PullFacts, PullKey};
use mintswarm_domain::item_dag::review_request::{
    OpenRequest, RequestEnding, ReviewRequestSubject, review_request_diff, teams_to_read,
};
use mintswarm_domain::ownership::Client;
use mintswarm_domain::tracker::{Login, Review};
use mintswarm_proto::job::interaction::{InteractionPull, NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{AttemptFailure, NewJob, NewJobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, InteractionKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::pull::PullReads;
use crate::item_dag::TrackedItemsError;
use crate::queue::{
    ChargedJob, InteractionOutcome, LockedTx, OpenReviewRequest, PgJobQueue, PgJobQueueError,
    TxError, TxFailure,
};
use crate::tracker::attempt_failure;
use crate::watch::AdmissionSettings;

/// What the locked write of a `reconcile_pull` run reads and writes the review requests from:
/// the pull request's facts, `None` when the tracker does not find it, its reviews in host
/// order, and the members read of the teams whose jobs end, by team name; a team whose read
/// failed is not among them.
pub(super) struct RequestInputs {
    pub(super) facts: Option<PullFacts>,
    pub(super) reviews: Vec<Review>,
    pub(super) members: BTreeMap<String, Vec<Login>>,
}

/// How many review request jobs a run opened, ended as observed and withdrew, and how many
/// teams' jobs it left open because their members were not read, which the usage leaves out:
/// a run with one fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RequestCounts {
    pub(super) opened: usize,
    pub(super) observed: usize,
    pub(super) withdrawn: usize,
    pub(super) unread: usize,
}

impl RequestCounts {
    /// The counts as the run's usage names them.
    pub(super) fn usage(self) -> Value {
        json!({
            "opened": self.opened,
            "observed": self.observed,
            "withdrawn": self.withdrawn,
        })
    }
}

/// Why the locked write of a `reconcile_pull` run failed: the pull row's write or the queue's.
/// Each fails the run after rollback.
#[derive(Debug, thiserror::Error)]
pub(super) enum PullWriteError {
    #[error(transparent)]
    Items(#[from] TrackedItemsError),
    #[error(transparent)]
    Queue(#[from] PgJobQueueError),
}

impl From<TxError> for PullWriteError {
    fn from(error: TxError) -> Self {
        Self::Queue(error.into())
    }
}

impl TxFailure for PullWriteError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Items(error) => error.keeps_session(),
            Self::Queue(error) => error.keeps_session(),
        }
    }
}

/// `open` as the rule's open requests; a subject the rule cannot read is the queue's error.
fn open_requests(open: Vec<OpenReviewRequest>) -> Result<Vec<OpenRequest<JobId>>, PgJobQueueError> {
    open.into_iter()
        .map(|request| {
            let subject = ReviewRequestSubject::from_json(&request.subject).ok_or_else(|| {
                PgJobQueueError::OutOfRange(format!(
                    "the review request of job {} has no reviewer",
                    request.job.0
                ))
            })?;
            Ok(OpenRequest {
                job: request.job,
                subject,
            })
        })
        .collect()
}

/// The reads of `key`'s review requests outside any lock: its open review request jobs, then the
/// members of the teams whose jobs end, given its `facts` (`None` when the tracker does not find
/// it).
pub(super) async fn read<R: PullReads>(
    queue: &PgJobQueue,
    reads: &R,
    settings: &AdmissionSettings,
    key: &PullKey,
    facts: Option<&PullFacts>,
) -> Result<TeamReads, AttemptFailure> {
    let open = queue
        .review_requests_of_pull(key.project(), key.repository(), key.number())
        .await
        .and_then(open_requests)
        .map_err(|_| AttemptFailure::failed())?;
    let mut teams = TeamReads::default();
    for team in teams_to_read(key, facts, &open) {
        let Some(slug) = team.slug() else {
            continue;
        };
        // A failure, a team the host does not find included, leaves the team unread and fails
        // the attempt after the write; it never takes the pull request for gone.
        match reads
            .read_team_members(key.repository(), settings, slug)
            .await
        {
            Ok(read) => {
                teams.members.insert(team.name().to_owned(), read);
            }
            Err(error) => {
                let failed = attempt_failure(&error);
                if failed.outcome == AttemptOutcomeKind::Throttled {
                    // A rate limit's wait wins over an earlier plain failure.
                    teams.failed = Some(failed);
                    break;
                }
                teams.failed.get_or_insert(failed);
            }
        }
    }
    Ok(teams)
}

/// What the members reads before the lock gave: the members of each team read, by team name,
/// and the attempt's failure when a read failed: a rate limit's, which ends the reads, or else
/// the first one's.
#[derive(Debug, Default)]
pub(super) struct TeamReads {
    pub(super) members: BTreeMap<String, Vec<Login>>,
    pub(super) failed: Option<AttemptFailure>,
}

/// The review request job of `key` for the subject `subject`, keyed `coalesce_key`, with its
/// record.
fn new_request(key: &PullKey, coalesce_key: String, subject: &ReviewRequestSubject) -> RecordedJob {
    let job = NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: key.project().clone(),
            issue: Some(IssueNumber(key.number().0)),
        }),
        kind: Kind::Interaction(InteractionKind::ReviewRequest),
        executor: Executor::Interactive,
        requirements: Value::Object(serde_json::Map::new()),
        payload: Value::Object(serde_json::Map::new()),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(coalesce_key),
    };
    let record = NewInteraction {
        subject: subject.to_json(),
        pull: Some(InteractionPull {
            repository: key.repository().to_owned(),
            number: key.number().clone(),
        }),
        ..NewInteraction::default()
    };
    RecordedJob {
        job,
        record: Some(record),
    }
}

/// The ending `observed` of a review request by `review`, with the outcome `outcome`.
fn observed(outcome: &str, review: &Review) -> InteractionOutcome {
    let body = review.body.trim();
    InteractionOutcome {
        outcome: Some(outcome.to_owned()),
        answer: if body.is_empty() {
            Value::Null
        } else {
            json!({ "text": review.body })
        },
        login: Some(review.author.0.clone()),
        client: Some(Client::Tracker),
        source_url: Some(review.url.clone()),
        ..InteractionOutcome::of(InteractionEnding::Observed)
    }
}

/// The locked part of `key`'s review requests, in `tx`: opens and ends its review request jobs
/// from `inputs`, as the module documentation says.
pub(super) async fn write_in(
    tx: &LockedTx,
    key: &PullKey,
    inputs: RequestInputs,
) -> Result<RequestCounts, PullWriteError> {
    let open =
        PgJobQueue::review_requests_of_pull_in(tx, key.project(), key.repository(), key.number())
            .await?;
    let open = open_requests(open)?;
    let diff = review_request_diff(
        key,
        inputs.facts.as_ref(),
        &inputs.reviews,
        open,
        &inputs.members,
    );
    let mut counts = RequestCounts {
        opened: diff.open.len(),
        unread: diff.unread.len(),
        ..RequestCounts::default()
    };
    let jobs = diff
        .open
        .iter()
        .map(|new| ChargedJob::from(new_request(key, new.key.clone(), &new.subject)))
        .collect();
    PgJobQueue::insert_in(tx, jobs, Vec::new()).await?;
    let mut withdrawn: BTreeMap<&'static str, Vec<JobId>> = BTreeMap::new();
    for (job, ending) in diff.endings {
        match ending {
            RequestEnding::Observed { verdict, review } => {
                let outcome = observed(verdict.outcome(), &review);
                PgJobQueue::end_interaction_in(tx, &job, &outcome, Vec::new(), Vec::new()).await?;
                counts.observed += 1;
            }
            RequestEnding::Withdrawn { reason } => withdrawn.entry(reason).or_default().push(job),
        }
    }
    for (reason, jobs) in withdrawn {
        let rule = EndingRule {
            ending: DeletionReason::Withdrawn,
            reason: reason.to_owned(),
            extent: Extent::Item,
        };
        PgJobQueue::delete_unleased_in(tx, &jobs, &rule).await?;
        counts.withdrawn += jobs.len();
    }
    Ok(counts)
}
