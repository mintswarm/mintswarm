//! The keeper's evaluation of one pull request from fresh reads, run by the number's `evaluate`
//! job on the PR cause:
//!
//! 1. Read the pull request once. A pull request that is not found is skipped, and a failed
//!    read is tried again.
//! 2. With the bee's logins known, a pull request that is not a pipeline pull request
//!    ([`is_pipeline_pull`]) goes to the skipped poster ([`skipped::post`]), which ends the
//!    evaluation. With none known the poster is off, and every pull request goes on.
//! 3. A pull request whose head branch names no issue ([`checks::linked_issue`]), a glossary
//!    branch among them, is skipped. Only an open, non-draft pipeline pull request among them is
//!    read further: step 6's rule runs on its own reads of the reviews, the requested reviewers
//!    and the roles it needs ([`rerequest::read_and_run`]) before the skip.
//! 4. Only a linked pull request waits as the land operation does while GitHub has not worked
//!    out whether an open one is mergeable, starting from the first read and reading again only
//!    while its mergeability is unknown.
//! 5. Read every fact the keeper's checks judge through [`merge::read`], and leave out the
//!    conversation comments created before `approvals.since` by anyone but the plane's own
//!    logins ([`Settings::counts`]).
//! 6. Ask each person with write access whose approval was dismissed to review again
//!    ([`rerequest::run`]), and count those requested among the requested reviewers the checks
//!    judge, so this run and the next one judge the same facts.
//! 7. Read the heads the approved shape joins to the pull request's head
//!    ([`HeadShapes::kept_chain`]) as `same_shape`, so an approval anchored at one of them
//!    counts; with no store, or a read that fails, the list is empty.
//! 8. Merge through [`merge::merge`], with a merge token the tracker mints for the one call
//!    ([`MergeTokens`]).
//!
//! A merge that posted a refusal passes it out as the evaluation's [`Evaluation::refusal`], and
//! a merge at the recorded head what it landed as [`Evaluation::landed`].
//!
//! Each evaluation gives one JSON line: the poster's `keeper-skipped` line, [`merge::Report::line`]
//! for a merge that ran, and otherwise `evaluator` (`keeper-merge`), `pr`, `outcome` (`skipped`
//! or `failed`) and `detail`. When step 6's rule tried anything, the line also has
//! `review_again`, one entry for each person ([`Asked::entries`]). A wait before the merge sets
//! `mintswarm/landing` back is told to the caller when it starts, before that line.

use std::time::Duration;

use mintswarm_config::Action;
use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::tracker::{Login, Reviews};
use mintswarm_domain::vcs::BranchName;
use serde_json::{Value, json};

use super::checks;
use super::land::{MergeTokens, settled_from};
use super::landing_success::OnWait;
use super::merge::{self, Config, Landed, MergeError, MergeTracker, Refusal, Request};
use super::pipeline_pull::is_pipeline_pull;
use super::rerequest::{self, Asked};
use super::shape::HeadShapes;
use super::skipped;
use crate::state_sync::Settings;
use crate::tracker::{CheckRunPosts, ReadFailure, ReadFailureKind};

/// The wait between reads of a pull request whose mergeability GitHub has not worked out, as
/// `tool land`'s default.
pub const RETRY_DELAY: Duration = Duration::from_secs(3);

/// What one keeper evaluation gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Evaluation {
    /// Whether the evaluation is tried again: a read, a write or the merge failed in a way that
    /// may clear, and the next attempt reads every fact again. Nothing landed, except when the
    /// release failed after the keeper's merge ([`merge::Report::retry`]), with
    /// [`Evaluation::landed`] set. A failed read or
    /// write of the repeated review request ([`rerequest`]) does not set it.
    pub retry: bool,
    /// The evaluation's JSON line.
    pub line: Value,
    /// The merge refusal the keeper posted; `None` on every path that posted none.
    pub refusal: Option<Refusal>,
    /// What the keeper's merge landed ([`merge::Report::landed`]); `None` on every other path.
    pub landed: Option<Landed>,
}

/// Evaluates pull request `pr` of `settings.repository` against `work_branch`, the branch
/// factory pull requests merge into, `required_ci`, the repository's required CI check names,
/// and `bees`, the bee's logins the pipeline pull request rule compares the author with, with the
/// approved shape's chain read from `head_shapes` when given, as the module doc describes,
/// waiting `retry_delay` between reads of a pull request whose mergeability is not known yet, and
/// telling `on_wait` of each wait before `mintswarm/landing` is set back.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one input the evaluation reads"
)]
pub async fn evaluate<T>(
    tracker: &T,
    settings: &Settings,
    pr: PrNumber,
    work_branch: &BranchName,
    required_ci: &[String],
    bees: &[Login],
    head_shapes: Option<&dyn HeadShapes>,
    retry_delay: Duration,
    on_wait: OnWait<'_>,
) -> Evaluation
where
    T: MergeTracker + MergeTokens<T> + CheckRunPosts,
    T::Error: ReadFailure,
{
    let stop = |outcome: &str, detail: String, retry: bool| Evaluation {
        retry,
        refusal: None,
        landed: None,
        line: json!({
            "evaluator": "keeper-merge",
            "pr": pr.0,
            "outcome": outcome,
            "detail": detail,
        }),
    };
    let first = match Reviews::read_pull(tracker, pr.clone()).await {
        Ok(pull) => pull,
        Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
            return stop("skipped", "the pull request is not found".to_owned(), false);
        }
        Err(error) => return stop("failed", format!("pull request read: {error}"), true),
    };
    if !bees.is_empty() && !is_pipeline_pull(&first, bees) {
        return skipped::post(tracker, settings, &first, work_branch).await;
    }
    let Some(linked) = checks::linked_issue(&first.branch) else {
        let asked = rerequest::read_and_run(tracker, &first, bees).await;
        let detail = format!("the head branch {} names no issue", first.branch.0);
        return with_review_again(stop("skipped", detail, false), asked);
    };
    let pull = match settled_from(tracker, first, &pr, retry_delay).await {
        Ok(pull) => pull,
        Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
            return stop("skipped", "the pull request is not found".to_owned(), false);
        }
        Err(error) => return stop("failed", format!("pull request read: {error}"), true),
    };
    let state = settings.state.field_ref();
    let mut read = match merge::read(
        tracker,
        pull,
        Some(linked),
        &state,
        &settings.trust,
        work_branch,
    )
    .await
    {
        Ok(read) => read,
        Err(error) => return failed(&pr, &error),
    };
    read.comments.retain(|comment| settings.counts(comment));
    let asked = rerequest::run(
        tracker,
        &read.pull,
        &read.reviews,
        &read.requested,
        &read.roles,
        bees,
    )
    .await;
    asked.add_to(&mut read.requested.users);
    let config = Config {
        repo: &settings.repository,
        base: work_branch,
        required_ci,
        approve_pr: settings.actions.get(Action::ApprovePr),
        merge: settings.actions.get(Action::Merge),
    };
    let same_shape = match head_shapes {
        Some(store) => store
            .kept_chain(&settings.repository, &read.pull.branch.0, &read.pull.head)
            .await
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let request = Request {
        facts: read.facts(config, &same_shape),
        keeper: &settings.bot,
        state: &state,
        trust: &settings.trust,
        base_rev: &read.base_rev,
        retry_delay,
        bees,
        on_wait,
    };
    let evaluation = match merge::merge(tracker, tracker, &request).await {
        Ok(report) => Evaluation {
            retry: report.retry,
            line: report.line,
            refusal: report.refusal,
            landed: report.landed,
        },
        Err(error) => failed(&pr, &error),
    };
    with_review_again(evaluation, asked)
}

/// `evaluation` with `asked`'s entries as its line's `review_again`; unchanged when nothing was
/// tried.
fn with_review_again(mut evaluation: Evaluation, asked: Asked) -> Evaluation {
    if !asked.entries.is_empty() {
        evaluation.line["review_again"] = Value::Array(asked.entries);
    }
    evaluation
}

/// The line of a merge that could not finish: tried again for every error but a head no record
/// can name and a message whose default template does not render, which no later attempt
/// changes.
fn failed<E: std::error::Error + 'static>(pr: &PrNumber, error: &MergeError<E>) -> Evaluation {
    Evaluation {
        retry: !matches!(
            error,
            MergeError::UnrecordableHead { .. } | MergeError::Render { .. }
        ),
        refusal: None,
        landed: None,
        line: json!({
            "evaluator": "keeper-merge",
            "pr": pr.0,
            "outcome": "failed",
            "detail": error.to_string(),
        }),
    }
}
