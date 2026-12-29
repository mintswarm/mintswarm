//! The reviews that end an `approve_pr` call (`docs/architecture/approvals.md`, "Reviews that end
//! an approve_pr call"): [`decide`] reads the outcome from a pull request's reviews, by the rule
//! the keeper merges by, and [`observe`] runs it for a pull row that `reconcile_pull` has just
//! written, ending the call through the engine writer with the ending `observed`.
//!
//! [`decide`] is pure. Each person's deciding review is the keeper's
//! ([`deciding`](crate::keeper::checks::deciding)): their latest submitted one in a deciding
//! state. Bots, flagged or with a `[bot]` login, take no part, and an `approve_pr` row whose
//! people are not `codeowners` ends nothing, as the keeper then counts no approval.
//!
//! - **`change_request`**, checked first: a deciding `CHANGES_REQUESTED` review by a person whose
//!   approval alone would satisfy one of the change's approval groups under
//!   [`approver::cover`], submitted no earlier than the call opened, in whole seconds. The
//!   earliest such review is the one recorded.
//! - **`approve`**: when the pull request's head is the candidate's head, the deciding `APPROVED`
//!   reviews by people anchored at that head cover every group. The latest counted approval is
//!   the one recorded.
//!
//! [`observe`] asks [`ReviewedCalls`] for the open call first, and makes no other read when there
//! is none. [`ReviewedCalls`] is the handler's port to the engine: the engine writer implements
//! it, and until #1253 wires it in only the tests give the handler one.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_config::{ActionTrust, People};
use mintswarm_domain::CandidateData;
use mintswarm_domain::approval::{self, ApprovalGroup};
use mintswarm_domain::codeowners;
use mintswarm_domain::ids::{InteractionId, PrNumber, RevId};
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Login, RepoRole, Review, is_bot};
use mintswarm_domain::vcs::BranchName;
use mintswarm_rules::approver::{self, Approver};

use super::pull::PullReads;
use crate::keeper::checks::deciding;
use crate::watch::AdmissionSettings;

/// The outcome `approve` of an `approve_pr` call.
pub(crate) const APPROVE: &str = "approve";
/// The outcome `change_request` of an `approve_pr` call.
pub(crate) const CHANGE_REQUEST: &str = "change_request";

/// Why a call of [`ReviewedCalls`] failed.
pub(crate) type CallError = Box<dyn std::error::Error + Send + Sync>;

/// A future of [`ReviewedCalls`], boxed so that the trait is object safe.
pub(crate) type Boxed<'a, T> = Pin<Box<dyn Future<Output = Result<T, CallError>> + Send + 'a>>;

/// The open, answerable `approve_pr` call of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenCall {
    /// Its interaction.
    pub(crate) interaction: InteractionId,
    /// When it opened.
    pub(crate) opened_at: SystemTime,
    /// The candidate it was planned with.
    pub(crate) candidate: CandidateData,
}

/// The review that ends an `approve_pr` call, as the call's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewAnswer {
    /// The call's interaction.
    pub(crate) interaction: InteractionId,
    /// [`APPROVE`] or [`CHANGE_REQUEST`].
    pub(crate) outcome: &'static str,
    /// The review's body, when it is not blank.
    pub(crate) text: Option<String>,
    /// The review's URL.
    pub(crate) review_url: String,
    /// The review's author, who answers through the client `tracker`.
    pub(crate) login: String,
}

/// What `reconcile_pull` asks of the engine: the open `approve_pr` call of a pull request, and
/// the answer that ends it with the ending `observed`.
pub(crate) trait ReviewedCalls: Send + Sync {
    /// The answerable `approve_pr` call of the active run of `item` whose candidate is the pull
    /// request `number`; `None` when there is none, or it is not answerable.
    fn open_call<'a>(&'a self, item: &'a ItemKey, number: PrNumber) -> Boxed<'a, Option<OpenCall>>;

    /// Ends the call `answer` answers, and gives what it did, for the run's usage: the outcome
    /// when it committed, and otherwise the refusal's name or why nothing was written.
    fn answer(&self, answer: ReviewAnswer) -> Boxed<'_, String>;
}

/// What the reviews decide for an `approve_pr` call: the outcome's name and the review recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Observed<'a> {
    /// [`APPROVE`] or [`CHANGE_REQUEST`].
    pub(crate) outcome: &'static str,
    /// The review that ends the call.
    pub(crate) review: &'a Review,
}

/// What the call's reviews are read against.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Against<'a> {
    /// The pull request's head as it stands.
    pub(crate) pull_head: &'a str,
    /// The candidate's head.
    pub(crate) candidate_head: &'a str,
    /// When the call opened.
    pub(crate) opened_at: SystemTime,
}

/// Whether `review` is by a person, not a bot.
fn by_person(review: &Review) -> bool {
    !review.author_is_bot && !is_bot(&review.author.0, None)
}

/// The whole seconds after the Unix epoch of `review`'s submission; `None` when it has no
/// readable time.
fn submitted(review: &Review) -> Option<u64> {
    review.submitted_at.as_deref().and_then(parse_utc_seconds)
}

/// The outcome the deciding reviews among `reviews` give an `approve_pr` call read `against` the
/// heads and its opening, with the change's approval `groups`, each author's role in `roles` and
/// the `approve_pr` row; `None` when they end nothing. See the module documentation.
pub(crate) fn decide<'a>(
    reviews: &'a [Review],
    against: Against<'_>,
    groups: &[ApprovalGroup],
    roles: &BTreeMap<Login, RepoRole>,
    approve_pr: &ActionTrust,
) -> Option<Observed<'a>> {
    if approve_pr.people != People::Codeowners {
        return None;
    }
    let opened = against
        .opened_at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let decided = deciding(reviews);
    let may_answer = |review: &Review| {
        let alone = [Approver {
            login: review.author.clone(),
            is_bot: review.author_is_bot,
        }];
        !approver::cover(groups, &alone, roles).satisfied.is_empty()
    };
    let change_request = decided
        .iter()
        .copied()
        .filter_map(|index| {
            let review = &reviews[index];
            let at = submitted(review)?;
            (review.state == "CHANGES_REQUESTED"
                && by_person(review)
                && at >= opened
                && may_answer(review))
            .then_some((at, index))
        })
        .min();
    if let Some((_, index)) = change_request {
        return Some(Observed {
            outcome: CHANGE_REQUEST,
            review: &reviews[index],
        });
    }
    if against.pull_head != against.candidate_head {
        return None;
    }
    let counted: Vec<usize> = decided
        .iter()
        .copied()
        .filter(|index| {
            let review = &reviews[*index];
            review.state == "APPROVED"
                && by_person(review)
                && review
                    .commit
                    .as_ref()
                    .is_some_and(|commit| commit.0 == against.candidate_head)
        })
        .collect();
    let approvers: Vec<Approver> = counted
        .iter()
        .map(|index| Approver {
            login: reviews[*index].author.clone(),
            is_bot: reviews[*index].author_is_bot,
        })
        .collect();
    if !approver::cover(groups, &approvers, roles).covered {
        return None;
    }
    let latest = counted
        .iter()
        .copied()
        .max_by_key(|index| (submitted(&reviews[*index]), *index))?;
    Some(Observed {
        outcome: APPROVE,
        review: &reviews[latest],
    })
}

/// The pull row [`observe`] runs for: its key, its linked item, its base branch, its head and
/// its reviews.
pub(crate) struct Reviewed<'a> {
    /// The pull row's key.
    pub(crate) key: &'a PullKey,
    /// The item the row is linked to.
    pub(crate) item: &'a ItemKey,
    /// The pull request's base branch.
    pub(crate) base: &'a BranchName,
    /// The pull request's head.
    pub(crate) head: &'a RevId,
    /// Its reviews, in host order.
    pub(crate) reviews: &'a [Review],
}

/// Why [`observe`] failed: a tracker read, or the engine writer.
#[derive(Debug)]
pub(crate) enum ObserveError<E> {
    /// A tracker read failed.
    Read(E),
    /// The engine failed.
    Calls(CallError),
}

/// Ends the open `approve_pr` call of `reviewed`'s pull request, if the reviews decide it, with
/// `calls` and the tracker reads `reads` under `settings`; gives what it did, for the run's
/// usage: `none`, or what [`ReviewedCalls::answer`] gives.
///
/// It asks `calls` for the call first and reads nothing more without one. Otherwise it reads the
/// head of the pull request's base branch and the CODEOWNERS file at that commit, as the keeper
/// merges by, the changed files and the role of each review author who is not a bot, builds the approval groups, and on a decision answers the call as
/// `observed`, by the review's author through the client `tracker`, with the review's body as
/// the text when it is not blank and the review's URL.
pub(crate) async fn observe<R: PullReads>(
    calls: &dyn ReviewedCalls,
    reads: &R,
    settings: &AdmissionSettings,
    reviewed: Reviewed<'_>,
) -> Result<String, ObserveError<R::Error>> {
    let Reviewed {
        key,
        item,
        base,
        head,
        reviews,
    } = reviewed;
    let call = calls
        .open_call(item, key.number().clone())
        .await
        .map_err(ObserveError::Calls)?;
    let Some(OpenCall {
        interaction,
        opened_at,
        candidate,
    }) = call
    else {
        return Ok("none".to_owned());
    };
    let repository = key.repository();
    let base_rev = reads
        .read_branch_head(repository, settings, base.clone())
        .await
        .map_err(ObserveError::Read)?;
    let owners = reads
        .read_codeowners(repository, settings, base_rev)
        .await
        .map_err(ObserveError::Read)?
        .map(|file| codeowners::parse(&file.text).rules)
        .unwrap_or_default();
    let files = reads
        .read_changed_files(repository, settings, key.number().clone())
        .await
        .map_err(ObserveError::Read)?;
    let groups = approval::groups(&owners, files.iter().flat_map(|file| file.paths()));
    let mut roles = BTreeMap::new();
    for review in reviews {
        if !by_person(review) || roles.contains_key(&review.author) {
            continue;
        }
        let role = reads
            .read_permission(repository, settings, review.author.clone())
            .await
            .map_err(ObserveError::Read)?;
        roles.insert(review.author.clone(), role);
    }
    let against = Against {
        pull_head: &head.0,
        candidate_head: &candidate.head,
        opened_at,
    };
    let approve_pr = settings
        .actions
        .for_repository(repository)
        .get(mintswarm_config::Action::ApprovePr);
    let Some(observed) = decide(reviews, against, &groups, &roles, approve_pr) else {
        return Ok("none".to_owned());
    };
    let body = observed.review.body.trim();
    let answer = ReviewAnswer {
        interaction,
        outcome: observed.outcome,
        text: (!body.is_empty()).then(|| observed.review.body.clone()),
        review_url: observed.review.url.clone(),
        login: observed.review.author.0.clone(),
    };
    calls.answer(answer).await.map_err(ObserveError::Calls)
}
