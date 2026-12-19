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
//!    is no bot.
//! 3. The pull request's timeline shows that review dismissed from the state `approved`.
//! 4. No request of the person's review comes after that dismissal in the timeline, and their
//!    review is not requested now. Timeline order decides, never times, so a person who removed
//!    the request is not asked again for the same dismissal.
//!
//! The timeline is read only when somebody passes 2 and is not requested now. A dismissal it does
//! not show yet asks nobody; the next evaluation decides.
//!
//! Each person is requested in a call of their own, so one refusal does not stop the others, and
//! then one comment ([`review_again`]) says why. A failed request posts no comment, and is made
//! again at the next evaluation; a failed comment is not posted later, because the timeline then
//! shows the request as made. Every failure is an entry of [`Asked::entries`] and nothing more.

use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{
    Login, PullDetail, RequestedReviewers, Review, ReviewTimelineEvent, is_bot,
};
use mintswarm_rules::render::decision::review_again;
use serde_json::{Value, json};

use super::checks::deciding;
use super::merge::MergeTracker;
use super::pipeline_pull::is_pipeline_pull;

/// The earlier state of a dismissed approval, as the timeline spells it.
const APPROVED: &str = "approved";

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

/// [`run`] on its own reads of the reviews and the requested reviewers, made only when the rule
/// [`applies`] to `pull`.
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
    run(tracker, pull, &reviews, &requested, bees).await
}

/// Asks each person whose approval of `pull` was dismissed to review again, as the module doc
/// describes, from `reviews`, every review in host order, and `requested`, the reviewers
/// requested now, with `bees`, the bee's logins.
pub async fn run<T: MergeTracker>(
    tracker: &T,
    pull: &PullDetail,
    reviews: &[Review],
    requested: &RequestedReviewers,
    bees: &[Login],
) -> Asked {
    let mut asked = Asked::default();
    if !applies(pull, bees) {
        return asked;
    }
    let dismissed: Vec<&Review> = deciding(reviews)
        .into_iter()
        .map(|index| &reviews[index])
        .filter(|review| review.state == "DISMISSED")
        .filter(|review| !review.author_is_bot && !is_bot(&review.author.0, None))
        .filter(|review| !holds(&requested.users, &review.author))
        .collect();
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
            review.id,
            &login,
            review.commit.as_ref(),
            dismissing.as_ref(),
        );
        asked.requested.push(login);
        asked.entries.push(
            match tracker.post_comment(IssueNumber(pull.number.0), body).await {
                Ok(_) => entry(Some(review), "requested", None),
                Err(error) => entry(
                    Some(review),
                    "comment_failed",
                    Some(format!("comment: {error}")),
                ),
            },
        );
    }
    asked
}

/// The commit that dismissed `review`, itself `None` when no push did, when `timeline` shows the
/// review dismissed as an approval and no later request of its author; `None` otherwise.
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
    let asked_since = timeline[at + 1..].iter().any(|event| {
        matches!(event, ReviewTimelineEvent::Requested { login }
            if login.0.eq_ignore_ascii_case(&review.author.0))
    });
    (!asked_since).then_some(dismissing)
}
