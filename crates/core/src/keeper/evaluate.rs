//! The keeper's evaluation of one pull request from fresh reads, run by the number's `evaluate`
//! job on the PR cause:
//!
//! 1. Read the pull request, waiting as the land operation does while GitHub has not worked out
//!    whether an open one is mergeable. A pull request that is not found, or whose head branch
//!    names no issue ([`checks::linked_issue`]), a glossary branch among them, is skipped, and
//!    nothing else is read or written.
//! 2. Read every fact the keeper's checks judge through [`merge::read`], and leave out the
//!    conversation comments created before `approvals.since` by anyone but the plane's own
//!    logins ([`Settings::counts`]).
//! 3. Merge through [`merge::merge`], with a merge token the tracker mints for the one call
//!    ([`MergeTokens`]).
//!
//! Each evaluation gives one JSON line: [`merge::Report::line`] for a merge that ran, and
//! otherwise `evaluator` (`keeper-merge`), `pr`, `outcome` (`skipped` or `failed`) and `detail`.

use std::time::Duration;

use mintswarm_config::Action;
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::vcs::BranchName;
use serde_json::{Value, json};

use super::checks;
use super::land::{MergeTokens, settled};
use super::merge::{self, Config, MergeError, MergeTracker, Request};
use crate::state_sync::Settings;
use crate::tracker::{ReadFailure, ReadFailureKind};

/// The wait between reads of a pull request whose mergeability GitHub has not worked out, as
/// `tool land`'s default.
pub const RETRY_DELAY: Duration = Duration::from_secs(3);

/// What one keeper evaluation gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Evaluation {
    /// Whether the evaluation is tried again: a read, a write or the merge failed in a way that
    /// may clear. Nothing landed, and the next attempt reads every fact again.
    pub retry: bool,
    /// The evaluation's JSON line.
    pub line: Value,
}

/// Evaluates pull request `pr` of `settings.repository` against `work_branch`, the branch
/// factory pull requests merge into, and `required_ci`, the repository's required CI check
/// names, as the module doc describes, waiting `retry_delay` between reads of a pull request
/// whose mergeability is not known yet.
pub async fn evaluate<T>(
    tracker: &T,
    settings: &Settings,
    pr: PrNumber,
    work_branch: &BranchName,
    required_ci: &[String],
    retry_delay: Duration,
) -> Evaluation
where
    T: MergeTracker + MergeTokens<T>,
    T::Error: ReadFailure,
{
    let stop = |outcome: &str, detail: String, retry: bool| Evaluation {
        retry,
        line: json!({
            "evaluator": "keeper-merge",
            "pr": pr.0,
            "outcome": outcome,
            "detail": detail,
        }),
    };
    let pull = match settled(tracker, &pr, retry_delay).await {
        Ok(pull) => pull,
        Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
            return stop("skipped", "the pull request is not found".to_owned(), false);
        }
        Err(error) => return stop("failed", format!("pull request read: {error}"), true),
    };
    let Some(linked) = checks::linked_issue(&pull.branch) else {
        return stop(
            "skipped",
            format!("the head branch {} names no issue", pull.branch.0),
            false,
        );
    };
    let state = settings.state.field_ref();
    let mut read = match merge::read(tracker, pull, Some(linked), &state, work_branch).await {
        Ok(read) => read,
        Err(error) => return failed(&pr, &error),
    };
    read.comments.retain(|comment| settings.counts(comment));
    let config = Config {
        repo: &settings.repository,
        base: work_branch,
        required_ci,
        ingest: &settings.trust,
        approve_pr: settings.actions.get(Action::ApprovePr),
        merge: settings.actions.get(Action::Merge),
    };
    let request = Request {
        facts: read.facts(config),
        keeper: &settings.bot,
        state: &state,
        base_rev: &read.base_rev,
        retry_delay,
    };
    match merge::merge(tracker, tracker, &request).await {
        Ok(report) => Evaluation {
            retry: false,
            line: report.line,
        },
        Err(error) => failed(&pr, &error),
    }
}

/// The line of a merge that could not finish: tried again for every error but a head no record
/// can name, which no later attempt changes.
fn failed<E: std::error::Error + 'static>(pr: &PrNumber, error: &MergeError<E>) -> Evaluation {
    Evaluation {
        retry: !matches!(error, MergeError::UnrecordableHead { .. }),
        line: json!({
            "evaluator": "keeper-merge",
            "pr": pr.0,
            "outcome": "failed",
            "detail": error.to_string(),
        }),
    }
}
