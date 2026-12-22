//! The keeper's repeated review request: a person whose approval of a pipeline pull request was
//! dismissed is asked to review again, once for each dismissal, whatever pushed the commit that
//! dismissed it.
//!
//! [`run`] decides from fresh reads and stores nothing. A person is asked again when all of these
//! hold:
//!
//! 1. The pull request [`applies`]: it is open, not a draft, and a pipeline pull request
//!    ([`is_pipeline_pull`]).
//! 2. The person's deciding review, as the keeper's checks pick it, is `DISMISSED`, and its author
//!    is no bot and has write access to the repository, without which their approval cannot
//!    count.
//! 3. The pull request's timeline shows that review dismissed from the state `approved`.
//! 4. Nothing after that dismissal in the timeline answers it, and the person's review is not
//!    requested now. A later request of their review answers it, so a person who removed the
//!    request is not asked again for the same dismissal. So does their later approval or change
//!    request, which the timeline can show although the reviews, read before it, do not.
//!    Timeline order decides, never times.
//!
//! The timeline is read only when somebody passes 2 and is not requested now. A dismissal it does
//! not show yet asks nobody; the next evaluation decides.
//!
//! Each person is requested in a call of their own, so one refusal does not stop the others, and
//! then one comment ([`review_again`]) says why. A failed request posts no comment, and is made
//! again at the next evaluation; a failed comment is not posted later, because the timeline then
//! shows the request as made. Every failure is an entry of [`Asked::entries`] and nothing more.

use std::collections::BTreeMap;

use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{
    Login, PullDetail, RepoRole, RequestedReviewers, Review, ReviewTimelineEvent, is_bot,
};
use mintswarm_rules::render::decision::review_again;
use mintswarm_rules::render::message::Messages;
use serde_json::{Value, json};

use super::checks::deciding;
use super::merge::MergeTracker;
use super::pipeline_pull::is_pipeline_pull;

/// The earlier state of a dismissed approval, as the timeline spells it.
const APPROVED: &str = "approved";
/// The state of a review that asks for changes, as the timeline spells it.
const CHANGES_REQUESTED: &str = "changes_requested";

/// What [`run`] did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Asked {
    /// One entry for each person tried, for the evaluation's JSON line: `login`, `review` (the
    /// dismissed review's id), `outcome` (`requested`, `comment_failed` or `failed`) and `detail`
    /// (the failure, else `null`). A failed read gives one `failed` entry whose `login` and
    /// `review` are `null`.
    pub entries: Vec<Value>,
    /// The logins requested successfully, one whose comment then failed included.
    pub requested: Vec<Login>,
}

impl Asked {
    /// The outcome of a read, named `what`, that failed with `error`.
    fn unread(what: &str, error: &impl std::error::Error) -> Self {
        Self {
            entries: vec![entry(None, "failed", Some(format!("{what} read: {error}")))],
            requested: Vec::new(),
        }
    }

    /// Adds each requested login to `users`, unless it is there already, ignoring ASCII case.
    pub fn add_to(&self, users: &mut Vec<Login>) {
        for login in &self.requested {
            if !holds(users, login) {
                users.push(login.clone());
            }
        }
    }
}

/// One entry of [`Asked::entries`], about the dismissed `review` when there is one.
fn entry(review: Option<&Review>, outcome: &str, detail: Option<String>) -> Value {
    json!({
        "login": review.map(|review| &review.author.0),
        "review": review.map(|review| review.id),
        "outcome": outcome,
        "detail": detail,
    })
}

/// Whether `users` holds `login`, ignoring ASCII case.
fn holds(users: &[Login], login: &Login) -> bool {
    users
        .iter()
        .any(|user| user.0.eq_ignore_ascii_case(&login.0))
}

/// Whether the rule covers `pull`: it is open, not a draft, and a pipeline pull request of one of
/// `bees`.
pub fn applies(pull: &PullDetail, bees: &[Login]) -> bool {
    pull.state == "open" && !pull.draft && is_pipeline_pull(pull, bees)
}

/// The deciding reviews that are `DISMISSED`, of people whose review is not requested now.
fn dismissed<'r>(reviews: &'r [Review], requested: &RequestedReviewers) -> Vec<&'r Review> {
    deciding(reviews)
        .into_iter()
        .map(|index| &reviews[index])
        .filter(|review| review.state == "DISMISSED")
        .filter(|review| !review.author_is_bot && !is_bot(&review.author.0, None))
        .filter(|review| !holds(&requested.users, &review.author))
        .collect()
}

/// [`run`] on its own reads of the reviews, the requested reviewers and the role of each person
/// with a dismissed review who is not requested now, made only when the rule [`applies`] to
/// `pull`.
pub async fn read_and_run<T: MergeTracker>(
    tracker: &T,
    pull: &PullDetail,
    bees: &[Login],
) -> Asked {
    if !applies(pull, bees) {
        return Asked::default();
    }
    let reviews = match tracker.read_reviews(pull.number.clone()).await {
        Ok(reviews) => reviews,
        Err(error) => return Asked::unread("review", &error),
    };
    let requested = match tracker.read_requested_reviewers(pull.number.clone()).await {
        Ok(requested) => requested,
        Err(error) => return Asked::unread("requested reviewers", &error),
    };
    let mut roles = BTreeMap::new();
    for review in dismissed(&reviews, &requested) {
        match tracker.read_permission(review.author.clone()).await {
            Ok(role) => roles.insert(review.author.clone(), role),
            Err(error) => return Asked::unread("permission", &error),
        };
    }
    run(tracker, pull, &reviews, &requested, &roles, bees).await
}

/// Asks each person whose approval of `pull` was dismissed to review again, as the module doc
/// describes, from `reviews`, every review in host order, `requested`, the reviewers requested
/// now, and `roles`, each reviewer's role, with `bees`, the bee's logins. A login missing from
/// `roles` has [`RepoRole::NoAccess`].
pub async fn run<T: MergeTracker>(
    tracker: &T,
    pull: &PullDetail,
    reviews: &[Review],
    requested: &RequestedReviewers,
    roles: &BTreeMap<Login, RepoRole>,
    bees: &[Login],
) -> Asked {
    let mut asked = Asked::default();
    if !applies(pull, bees) {
        return asked;
    }
    let mut dismissed = dismissed(reviews, requested);
    dismissed.retain(|review| {
        roles
            .get(&review.author)
            .is_some_and(|role| role.can_write())
    });
    if dismissed.is_empty() {
        return asked;
    }
    let timeline = match tracker.read_review_timeline(pull.number.clone()).await {
        Ok(timeline) => timeline,
        Err(error) => return Asked::unread("review timeline", &error),
    };
    for review in dismissed {
        let Some(dismissing) = unanswered_dismissal(&timeline, review) else {
            continue;
        };
        let login = review.author.clone();
        if let Err(error) = tracker
            .request_reviewers(pull.number.clone(), vec![login.clone()])
            .await
        {
            let detail = format!("review request: {error}");
            asked
                .entries
                .push(entry(Some(review), "failed", Some(detail)));
            continue;
        }
        let body = review_again(
            &Messages::builtin(),
            review.id,
            &login,
            review.commit.as_ref(),
            dismissing.as_ref(),
        );
        asked.requested.push(login);
        let posted = match body {
            Ok(body) => tracker
                .post_comment(IssueNumber(pull.number.0), body.text)
                .await
                .map(drop)
                .map_err(|error| format!("comment: {error}")),
            Err(fault) => Err(format!("comment render: {fault}")),
        };
        asked.entries.push(match posted {
            Ok(()) => entry(Some(review), "requested", None),
            Err(detail) => entry(Some(review), "comment_failed", Some(detail)),
        });
    }
    asked
}

/// The commit that dismissed `review`, itself `None` when no push did, when `timeline` shows the
/// review dismissed as an approval and nothing later that answers it: a request of its author's
/// review, or their own approval or change request. `None` otherwise.
fn unanswered_dismissal<'t>(
    timeline: &'t [ReviewTimelineEvent],
    review: &Review,
) -> Option<&'t Option<RevId>> {
    let (at, dismissing) =
        timeline
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, event)| match event {
                ReviewTimelineEvent::Dismissed {
                    review: id,
                    was,
                    commit,
                } if *id == review.id && was.eq_ignore_ascii_case(APPROVED) => Some((at, commit)),
                _ => None,
            })?;
    let answered = timeline[at + 1..].iter().any(|event| {
        let login = match event {
            ReviewTimelineEvent::Requested { login } => login,
            ReviewTimelineEvent::Reviewed { login, state }
                if [APPROVED, CHANGES_REQUESTED]
                    .iter()
                    .any(|answer| state.eq_ignore_ascii_case(answer)) =>
            {
                login
            }
            ReviewTimelineEvent::Reviewed { .. } | ReviewTimelineEvent::Dismissed { .. } => {
                return false;
            }
        };
        login.0.eq_ignore_ascii_case(&review.author.0)
    });
    (!answered).then_some(dismissing)
}
