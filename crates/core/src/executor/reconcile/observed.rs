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
//! [`observe`] asks the engine writer for the open call first, and makes no other read when
//! there is none.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_config::{ActionTrust, People};
use mintswarm_domain::approval::{self, ApprovalGroup};
use mintswarm_domain::codeowners;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::interaction::{Answerer, InteractionEnding};
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_domain::ownership::Client;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Login, RepoRole, Review, is_bot};
use mintswarm_rules::approver::{self, Approver};

use super::pull::PullReads;
use crate::engine_writer::{GivenAnswer, OpenCall, ReviewedCalls, WriterError, Written};
use crate::keeper::checks::deciding;
use crate::watch::AdmissionSettings;

/// The outcome `approve` of an `approve_pr` call.
pub(crate) const APPROVE: &str = "approve";
/// The outcome `change_request` of an `approve_pr` call.
pub(crate) const CHANGE_REQUEST: &str = "change_request";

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

/// The pull row [`observe`] runs for: its key, its linked item, its head and its reviews.
pub(crate) struct Reviewed<'a> {
    /// The pull row's key.
    pub(crate) key: &'a PullKey,
    /// The item the row is linked to.
    pub(crate) item: &'a ItemKey,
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
    /// The engine writer failed.
    Writer(WriterError),
}

/// Ends the open `approve_pr` call of `reviewed`'s pull request, if the reviews decide it, with
/// `calls` and the tracker reads `reads` under `settings`; gives what it did, for the run's
/// usage: `none`, the outcome, or the name of what the writer gave instead.
///
/// It asks `calls` for the call first and reads nothing more without one. Otherwise it reads the
/// CODEOWNERS file at the candidate's base, the changed files and the role of each review author
/// who is not a bot, builds the approval groups, and on a decision answers the call as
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
        head,
        reviews,
    } = reviewed;
    let call = calls
        .open_call(item, key.number().clone())
        .await
        .map_err(ObserveError::Writer)?;
    let Some(OpenCall {
        interaction,
        opened_at,
        candidate,
    }) = call
    else {
        return Ok("none".to_owned());
    };
    let repository = key.repository();
    let owners = reads
        .read_codeowners(repository, settings, RevId(candidate.base.clone()))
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
    let approve_pr = settings.actions.get(mintswarm_config::Action::ApprovePr);
    let Some(observed) = decide(reviews, against, &groups, &roles, approve_pr) else {
        return Ok("none".to_owned());
    };
    let body = observed.review.body.trim();
    let given = GivenAnswer {
        interaction,
        outcome: observed.outcome.to_owned(),
        text: (!body.is_empty()).then(|| observed.review.body.clone()),
        review_url: Some(observed.review.url.clone()),
        subject_sha256: None,
        answerer: Answerer::Login {
            login: observed.review.author.0.clone(),
            client: Client::Tracker,
        },
        ending: InteractionEnding::Observed,
    };
    let written = calls.answer(given).await.map_err(ObserveError::Writer)?;
    Ok(match written {
        Written::Committed { .. } => observed.outcome.to_owned(),
        Written::Refused(refusal) => refusal.name().unwrap_or("NOT_FOUND").to_owned(),
        Written::NoActiveRun => "no_active_run".to_owned(),
        Written::Closing => "closing".to_owned(),
        Written::OutputFailed(_) => "output_failed".to_owned(),
    })
}
