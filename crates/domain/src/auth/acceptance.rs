//! The ownership rule: which commits move a branch's accepted state forward under the ownership
//! policy, and the state of each review of a merged change as it stood at the merge.
//!
//! [`advance`] walks the branch's first-parent commits since the accepted state, oldest first,
//! each as a [`BranchCommit`] with its CODEOWNERS change flag, its [`MergedChange`] and the config
//! owners under the state before it, and returns the new accepted commit with the first commit
//! that did not count. [`reviews_at_merge`] folds a pull request's timed review timeline into each review's
//! state at its merge, as GitHub reported it. The rule makes no read and never compares a
//! review's commit with a head.

use crate::hosting::CODEOWNERS_PATHS;
use crate::ids::{PrNumber, RevId};
use crate::time::parse_utc_seconds;
use crate::tracker::Login;

use super::{AcceptancePolicy, AcceptedBranch, OwnershipChanges};

/// A review's state when its pull request merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeReviewState {
    Approved,
    Dismissed,
    /// Any other state, as GitHub names it, such as `commented`.
    Other(String),
}

impl MergeReviewState {
    /// The state GitHub names `state`, ignoring ASCII case.
    fn parse(state: &str) -> Self {
        if state.eq_ignore_ascii_case("approved") {
            Self::Approved
        } else if state.eq_ignore_ascii_case("dismissed") {
            Self::Dismissed
        } else {
            Self::Other(state.to_owned())
        }
    }
}

/// One review of a merged pull request, with its state at the merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewAtMerge {
    /// The review's id.
    pub review: u64,
    pub reviewer: Login,
    pub state: MergeReviewState,
}

/// The merged pull request whose merge commit a commit is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedChange {
    pub pull: PrNumber,
    /// The pull request's opener; `None` when the account was deleted.
    pub author: Option<Login>,
    /// The login that merged it; `None` when the account was deleted.
    pub merged_by: Option<Login>,
    /// The reviews submitted before the merge, each with its state at the merge.
    pub reviews: Vec<ReviewAtMerge>,
}

/// A review or a dismissal on a pull request's timeline, with its time as
/// `YYYY-MM-DDTHH:MM:SSZ`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimedReviewEvent {
    /// A review, with its state as the timeline reports it now.
    Reviewed {
        review: u64,
        reviewer: Login,
        state: String,
        submitted_at: String,
    },
    /// The dismissal of review `review`, whose state was `was` before it.
    Dismissed {
        review: u64,
        was: String,
        at: String,
    },
}

/// Each review of `events` submitted at or before `merged_at`, in timeline order, with its state
/// at the merge.
///
/// A review is [`MergeReviewState::Dismissed`] when a dismissal of it is at or before the merge.
/// Otherwise its state is the one the timeline reports, except that a review reported dismissed
/// by a dismissal after the merge takes the dismissal's earlier state. A review reported
/// dismissed with no dismissal stays dismissed, and a dismissal whose time does not parse counts
/// as before the merge. A review whose time does not parse is left out, and so is every review
/// when `merged_at` does not parse.
#[must_use]
pub fn reviews_at_merge(events: &[TimedReviewEvent], merged_at: &str) -> Vec<ReviewAtMerge> {
    let Some(merged) = parse_utc_seconds(merged_at) else {
        return Vec::new();
    };
    let dismissal = |id: u64| {
        events.iter().find_map(|event| match event {
            TimedReviewEvent::Dismissed { review, was, at } if *review == id => {
                Some((was, parse_utc_seconds(at).is_none_or(|at| at <= merged)))
            }
            _ => None,
        })
    };
    events
        .iter()
        .filter_map(|event| {
            let TimedReviewEvent::Reviewed {
                review,
                reviewer,
                state,
                submitted_at,
            } = event
            else {
                return None;
            };
            if parse_utc_seconds(submitted_at)? > merged {
                return None;
            }
            let state = match (MergeReviewState::parse(state), dismissal(*review)) {
                (_, Some((_, true))) => MergeReviewState::Dismissed,
                (MergeReviewState::Dismissed, Some((was, false))) => MergeReviewState::parse(was),
                (state, _) => state,
            };
            Some(ReviewAtMerge {
                review: *review,
                reviewer: reviewer.clone(),
                state,
            })
        })
        .collect()
}

/// Whether any of `paths` is one of [`CODEOWNERS_PATHS`], so a commit that changes them is a
/// CODEOWNERS change.
pub fn touches_codeowners<'a>(paths: impl IntoIterator<Item = &'a str>) -> bool {
    paths
        .into_iter()
        .any(|path| CODEOWNERS_PATHS.contains(&path))
}

/// One commit of a branch's first-parent history since its accepted state, with what the rule
/// needs of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchCommit {
    pub commit: RevId,
    /// Whether it adds, changes or removes a file at any of [`CODEOWNERS_PATHS`].
    pub codeowners_change: bool,
    /// The merged pull request whose merge commit it is; `None` for a direct push, and for a
    /// commit that a merged pull request introduced but that is not its merge commit, such as
    /// any but the last commit of a rebase merge. A `None` change never counts under
    /// [`OwnershipChanges::Reviewed`].
    pub change: Option<MergedChange>,
    /// The config owners under the state before the commit.
    pub owners: Vec<Login>,
}

/// Where the rule leaves a branch's accepted state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advance {
    /// The new accepted commit.
    pub commit: RevId,
    /// The first commit that did not count; `None` is no drift.
    pub drift: Option<RevId>,
}

/// The accepted state of `branch` after `commits`, its first-parent history since `accepted`,
/// oldest first, under `policy`.
///
/// Under [`OwnershipChanges::Github`] the last commit is accepted, with no drift. Under
/// [`OwnershipChanges::Reviewed`] a commit on the settings branch, or a CODEOWNERS change, counts
/// only when it is a merged change with an approval at the merge by one of its prior owners other
/// than its author, or, with `bypass_by_owner`, when its author or merger is a prior owner; any
/// other commit counts. The state stops before the first commit that does not count, which is
/// the drift. Logins compare ignoring ASCII case.
#[must_use]
pub fn advance(
    accepted: &RevId,
    branch: AcceptedBranch,
    policy: AcceptancePolicy,
    commits: &[BranchCommit],
) -> Advance {
    let mut current = accepted;
    if policy.changes == OwnershipChanges::Reviewed {
        for commit in commits {
            let needs_sign_off = branch == AcceptedBranch::Settings || commit.codeowners_change;
            if needs_sign_off && !signed_off(commit, policy.bypass_by_owner) {
                return Advance {
                    commit: current.clone(),
                    drift: Some(commit.commit.clone()),
                };
            }
            current = &commit.commit;
        }
    }
    Advance {
        commit: commits.last().map_or(current, |last| &last.commit).clone(),
        drift: None,
    }
}

/// Whether `commit` has an owner's sign-off: an approval by a prior owner who is not the author,
/// or, with `bypass`, an author or merger who is a prior owner.
fn signed_off(commit: &BranchCommit, bypass: bool) -> bool {
    let Some(change) = &commit.change else {
        return false;
    };
    let owner = |login: &Login| commit.owners.iter().any(|owner| same(owner, login));
    let approved = change.reviews.iter().any(|review| {
        review.state == MergeReviewState::Approved
            && owner(&review.reviewer)
            && !change
                .author
                .as_ref()
                .is_some_and(|author| same(author, &review.reviewer))
    });
    approved
        || (bypass
            && [&change.author, &change.merged_by]
                .into_iter()
                .flatten()
                .any(owner))
}

fn same(left: &Login, right: &Login) -> bool {
    left.0.eq_ignore_ascii_case(&right.0)
}
