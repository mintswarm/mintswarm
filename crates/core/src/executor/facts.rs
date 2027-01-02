//! The executor's own facts on an issue's failed attempt: the `error`, `retry` and
//! `rate_limited` that [`super::PlaneExecutor`] adds to a failure's facts, built in the failing's
//! locked transaction from the queue's [`FailedAttempt`].
//!
//! - **Which jobs.** Only a job whose handler names an issue, by
//!   [`PlaneJobHandler::fact_issue`](super::PlaneJobHandler::fact_issue), and whose item
//!   [`FactItems`] finds. A plane-wide job, a job with no number and a pull request's job name
//!   none; a missing or stub row, a goal or an idea, a project whose settings are not loaded, or
//!   a failed read finds no item. Either way the executor writes none of its facts, and the
//!   handler's own facts are still appended.
//! - **What.** [`failure_facts`] builds one `error`, whose class is `rate_limited` for a
//!   throttled failure and otherwise the outcome's name; one `retry`, with the attempt it
//!   starts, when the queue retries the job; and, for a throttled failure with the host's wait,
//!   one `rate_limited` on `github` whose `reset` is the failure's time plus that wait.
//!   [`crate::tracker::attempt_failure`] is the plane's one producer of a throttled failure.
//! - **When.** Every fact's time is [`FailedAttempt::at`], the failing transaction's kept plane
//!   clock, and every fact attaches to the item's root.
//! - **Or a count.** The executor names a job's item once, before its handler runs, and that one
//!   answer decides both: a job whose item is named writes these facts on a failure, and a job
//!   that is not scoped to a work item and has no item named is counted instead, in
//!   [`FailureFacts::counts`] ([`crate::totals::OPERATIONAL`]). A failure is never both.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::facts::catalogue::Provenance;
use mintswarm_domain::facts::{Fact, Item, LogFact, kinds};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::{self as domain_dag, Depth, ItemKey, ItemRow, NodeKind};
use mintswarm_domain::queue::RetryDecision;
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::job::queue::{AttemptFailure, Job, JobScope};
use mintswarm_proto::otlp::{Export, Origin};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use crate::facts::plane::{plane_fact, plane_item_at};
use crate::item_dag::ItemDag;
use crate::queue::FailedAttempt;
use crate::totals::Operational;
use crate::watch::{AdmissionLookup, AdmissionSettings, ProjectAdmission};

/// The `error` class of every rate limit, with or without the host's wait.
pub const RATE_LIMITED_CLASS: &str = "rate_limited";

/// The future of [`FactItems::item`].
pub type ItemFuture<'a> = Pin<Box<dyn Future<Output = Option<Item>> + Send + 'a>>;

/// Names the item a job's failure facts are about.
pub trait FactItems: Send + Sync {
    /// The item of issue `issue`, which `job` serves, with its kind and components; `None` when
    /// it cannot be named, a failed read included, and the executor then writes none of its
    /// facts. The executor asks before the job's handler runs.
    fn item<'a>(&'a self, job: &'a Job, issue: IssueNumber) -> ItemFuture<'a>;
}

/// [`FactItems`] over the work-item DAG: the kind and labels of the issue's row, read without
/// the lock, and the components its project's admission settings read from those labels.
pub struct DagItems<D> {
    dag: D,
    admission: ProjectAdmission,
    projects: HashMap<ProjectId, String>,
}

impl<D: ItemDag> DagItems<D> {
    /// The items of `dag`, with each project's settings from `admission` and the repository,
    /// `owner/name`, whose issues each project tracks from `projects`.
    pub fn new(dag: D, admission: ProjectAdmission, projects: HashMap<ProjectId, String>) -> Self {
        Self {
            dag,
            admission,
            projects,
        }
    }

    /// The DAG key of `issue` for `job`: in the repository the job's payload names, as a
    /// `reconcile` payload does, and otherwise in its project's own repository.
    fn key(&self, job: &Job, issue: &IssueNumber) -> Option<ItemKey> {
        let JobScope::Service(scope) = &job.scope else {
            return None;
        };
        domain_dag::reconcile_target(&scope.project, issue, &job.payload).or_else(|| {
            let repository = self.projects.get(&scope.project)?;
            Some(ItemKey::new(
                scope.project.clone(),
                repository,
                issue.clone(),
            ))
        })
    }
}

impl<D: ItemDag + 'static> FactItems for DagItems<D> {
    fn item<'a>(&'a self, job: &'a Job, issue: IssueNumber) -> ItemFuture<'a> {
        Box::pin(async move {
            let key = self.key(job, &issue)?;
            let AdmissionLookup::Loaded(settings) = self.admission.get(key.project()) else {
                return None;
            };
            let stored = match self.dag.item(&key).await {
                Ok(stored) => stored?,
                Err(error) => {
                    tracing::warn!(
                        job = %job.id.0,
                        error = %error,
                        "the job's item could not be read; it writes no failure facts"
                    );
                    return None;
                }
            };
            node_item(key.repository(), issue, &stored.item.row, &settings)
        })
    }
}

/// The fact item of issue `issue` in `repository`, `owner/name`, from its node row `row`, with
/// the components `settings` read from its labels. A stub row, a row with no kind, a goal and
/// an idea give none, and so does a key that cannot be made, with a warning.
pub(crate) fn node_item(
    repository: &str,
    issue: IssueNumber,
    row: &ItemRow,
    settings: &AdmissionSettings,
) -> Option<Item> {
    if row.depth != Depth::Full {
        return None;
    }
    let kind = match row.kind? {
        NodeKind::Design => IssueType::Design,
        NodeKind::Plan => IssueType::Plan,
        NodeKind::Implementation => IssueType::Implementation,
        NodeKind::Goal | NodeKind::Idea => return None,
    };
    let components = settings.components_of(&row.labels);
    match plane_item_at(Host::Github, repository, issue.clone(), kind, components) {
        Ok(item) => Some(item),
        Err(error) => {
            tracing::warn!(
                repository,
                issue = issue.0,
                error = %error,
                "the item has no fact key; no fact is written on it"
            );
            None
        }
    }
}

/// What the executor writes its failure facts with: the plane's [`Origin`], the lookup of a
/// job's item, and the recorder of the item-less jobs' counts.
#[derive(Clone)]
pub struct FailureFacts {
    /// The plane process as the facts' writer.
    pub origin: Origin,
    /// Names the item of a job's issue.
    pub items: Arc<dyn FactItems>,
    /// Counts the dispatch, error and retry of each job with no item named.
    pub counts: Operational,
}

impl std::fmt::Debug for FailureFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FailureFacts")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// The `error` class of `outcome`: [`RATE_LIMITED_CLASS`] for a throttled one, and otherwise
/// the outcome's proto name without `ATTEMPT_OUTCOME_KIND_`, in lower case, such as `failed`
/// or `timed_out`.
pub fn error_class(outcome: AttemptOutcomeKind) -> String {
    if outcome == AttemptOutcomeKind::Throttled {
        return RATE_LIMITED_CLASS.to_owned();
    }
    let name = outcome.as_str_name();
    name.strip_prefix("ATTEMPT_OUTCOME_KIND_")
        .unwrap_or(name)
        .to_ascii_lowercase()
}

/// The executor's facts on `item` for the attempt that failed with `failure`, as the queue
/// failed it in `attempt`, written by `origin`: one `error`; one `retry` with the attempt the
/// retry starts when the queue retries; and one `rate_limited` on `github`, reset at the
/// failure's time plus the host's wait, for a throttled failure that carries one. A fact that
/// does not build is left out, with a warning.
pub fn failure_facts(
    origin: &Origin,
    item: &Item,
    failure: &AttemptFailure,
    attempt: &FailedAttempt,
) -> Vec<Export> {
    let time = unix_nanos(attempt.at);
    let mut facts = Vec::new();
    let mut push = |name: &str, make: &dyn Fn(Item, Provenance) -> Fact| match plane_fact(
        origin,
        item.clone(),
        make,
    ) {
        Ok(export) => facts.push(export),
        Err(error) => {
            tracing::warn!(fact = name, error = %error, "a failure fact did not build");
        }
    };
    let class = error_class(failure.outcome);
    push("error", &|item, provenance| {
        Fact::Error(LogFact {
            item,
            time,
            concerns: None,
            attributes: kinds::Error {
                provenance,
                class: class.clone(),
            },
        })
    });
    if let RetryDecision::Retry { .. } = attempt.decision {
        let next = attempt.attempt.saturating_add(1);
        push("retry", &|item, provenance| {
            Fact::Retry(LogFact {
                item,
                time,
                concerns: None,
                attributes: kinds::Retry {
                    provenance,
                    attempt: next,
                },
            })
        });
    }
    if failure.outcome == AttemptOutcomeKind::Throttled
        && let Some(wait) = failure.retry_after
    {
        let reset = unix_nanos(attempt.at.checked_add(wait).unwrap_or(attempt.at));
        push("rate_limited", &|item, provenance| {
            Fact::RateLimited(LogFact {
                item,
                time,
                concerns: None,
                attributes: kinds::RateLimited {
                    provenance,
                    limit: Host::Github.name().to_owned(),
                    reset,
                },
            })
        });
    }
    facts
}

/// `at` in Unix nanoseconds, saturating; zero before the epoch.
fn unix_nanos(at: SystemTime) -> u64 {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
}
