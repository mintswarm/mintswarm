//! The approval steer, and what withdraws it: the keeper's land operation lands a factory pull
//! request only on the maintainer's approval of its head, relayed as a steer by the keeper.
//!
//! A steer is any conversation comment, inline review comment or submitted review by an account
//! that is not a bot, and any comment or review by the keeper with a line that, trimmed, is
//! exactly the steer marker; a bee item is never a steer. The approval steer is a keeper comment
//! whose first three lines are the steer marker, [`APPROVAL_MARKER`] and `Approved head: SHA`:
//! the latest one naming the approved sha, by `created_at` then id, is the approval. Any other
//! steer withdraws it when it is
//!
//! - a conversation comment created after it (by `created_at`, then id), or edited after it
//!   (its `updated_at` after the approval's `created_at`);
//! - an inline review comment created at or after it, or edited after it;
//! - a review that is not pending and was submitted at or after it.
//!
//! An approval steer naming the sha never withdraws the approval. Times are compared as the
//! host's `YYYY-MM-DDTHH:MM:SSZ` strings, which order as the times do.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{Comment, Login, Review, ReviewComment};
use mintswarm_github::STEER_MARKER;

use super::{Reason, Reasons};

/// The second line of an approval steer.
pub const APPROVAL_MARKER: &str = "<!-- mintswarm: steer approval -->";

/// The steers' sources: the pull request's conversation comments, inline review comments and
/// reviews, as the caller read them.
#[derive(Clone, Copy, Debug)]
pub struct SteerFacts<'a> {
    /// The conversation comments.
    pub comments: &'a [Comment],
    /// The inline review comments.
    pub inline: &'a [ReviewComment],
    /// The reviews.
    pub reviews: &'a [Review],
}

/// The lines of `body`, split at LF, each without a trailing CR.
pub(crate) fn body_lines(body: &str) -> Vec<&str> {
    body.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// Whether `author` is `login`, compared ASCII case-insensitively, as GitHub treats logins.
pub(crate) fn same_login(author: &Login, login: &Login) -> bool {
    author.0.eq_ignore_ascii_case(&login.0)
}

/// Whether an item by `author` with `body` is a steer: any item by a person, and the keeper's
/// with the steer marker on a line of its own.
pub fn is_steer(author: &Login, author_is_bot: bool, body: &str, keeper: &Login) -> bool {
    !author_is_bot
        || (same_login(author, keeper)
            && body_lines(body)
                .iter()
                .any(|line| line.trim() == STEER_MARKER))
}

/// Whether `comment` is the keeper's approval steer of `sha`: its first three lines are the
/// steer marker, [`APPROVAL_MARKER`] and `Approved head: SHA`.
pub fn is_approval(comment: &Comment, sha: &RevId, keeper: &Login) -> bool {
    let approved = format!("Approved head: {}", sha.0);
    same_login(&comment.author, keeper)
        && body_lines(&comment.body)
            .get(..3)
            .is_some_and(|lines| lines == [STEER_MARKER, APPROVAL_MARKER, approved.as_str()])
}

/// The order of conversation comments: `created_at`, then id.
fn order(comment: &Comment) -> (&str, u64) {
    (comment.created_at.as_str(), comment.id)
}

/// Who wrote an item, for a detail sentence.
fn who(author: &Login) -> &str {
    if author.0.is_empty() {
        "a deleted user"
    } else {
        &author.0
    }
}

/// Checks the approval steer of `sha` and the steers that withdraw it, recording
/// [`Reason::NoApprovalSteer`] or one [`Reason::ApprovalWithdrawn`] per withdrawing steer.
pub(crate) fn check_approval(
    facts: &SteerFacts<'_>,
    sha: &RevId,
    keeper: &Login,
    reasons: &mut Reasons,
) {
    let steers: Vec<&Comment> = facts
        .comments
        .iter()
        .filter(|comment| {
            is_steer(
                &comment.author,
                comment.author_is_bot,
                &comment.body,
                keeper,
            )
        })
        .collect();
    let Some(approval) = steers
        .iter()
        .filter(|steer| is_approval(steer, sha, keeper))
        .max_by(|a, b| order(a).cmp(&order(b)))
    else {
        reasons.refuse(
            Reason::NoApprovalSteer,
            format!("no approval steer by {} names the head {}", keeper.0, sha.0),
        );
        return;
    };
    let approved_at = approval.created_at.as_str();
    let withdraw = format!(
        "withdraws the approval of {}: post the approval steer again",
        sha.0
    );
    for steer in &steers {
        if is_approval(steer, sha, keeper) {
            continue;
        }
        let by = who(&steer.author);
        if order(steer) > order(approval) {
            reasons.refuse(
                Reason::ApprovalWithdrawn,
                format!("a later steer by {by} {withdraw}"),
            );
        } else if steer.updated_at.as_str() > approved_at {
            reasons.refuse(
                Reason::ApprovalWithdrawn,
                format!("a steer by {by} edited after the approval {withdraw}"),
            );
        }
    }
    for comment in facts.inline.iter().filter(|comment| {
        is_steer(
            &comment.author,
            comment.author_is_bot,
            &comment.body,
            keeper,
        )
    }) {
        let by = who(&comment.author);
        if comment.created_at.as_str() >= approved_at {
            reasons.refuse(
                Reason::ApprovalWithdrawn,
                format!("a later inline review comment by {by} {withdraw}"),
            );
        } else if comment.updated_at.as_str() > approved_at {
            reasons.refuse(
                Reason::ApprovalWithdrawn,
                format!("an inline review comment by {by} edited after the approval {withdraw}"),
            );
        }
    }
    for review in facts.reviews {
        let Some(submitted) = review.submitted_at.as_deref() else {
            continue;
        };
        if review.state == "PENDING"
            || !is_steer(&review.author, review.author_is_bot, &review.body, keeper)
        {
            continue;
        }
        if submitted >= approved_at {
            reasons.refuse(
                Reason::ApprovalWithdrawn,
                format!(
                    "a later review by {} ({}) {withdraw}",
                    who(&review.author),
                    review.state
                ),
            );
        }
    }
}

/// Checks that no steer is on a glossary PR, recording one [`Reason::SteerOnGlossaryPr`] per
/// steer: a person who comments or reviews takes the PR out of the glossary workflow, and it is
/// proposed again (`.mintswarm/dogfood/github/README.md`, Session procedure, step 18.3). A
/// pending review is not counted.
pub(crate) fn check_no_steer(facts: &SteerFacts<'_>, keeper: &Login, reasons: &mut Reasons) {
    for author in steer_authors(facts, keeper, None) {
        reasons.refuse(
            Reason::SteerOnGlossaryPr,
            format!(
                "a steer by {} is on the PR: it is out of the glossary workflow and is proposed again",
                who(author)
            ),
        );
    }
}

/// Checks that no steer but the keeper's approval steer of `sha` is on a PR the keeper approves
/// in the maintainer's place, recording one [`Reason::SteerOnJudgedPr`] per steer: a person who
/// comments or reviews, or a steer the keeper relayed, takes the PR to the maintainer. A pending
/// review is not counted; an approval steer of `sha` is the keeper's own, left by an earlier
/// judged run.
pub(crate) fn check_judged(
    facts: &SteerFacts<'_>,
    sha: &RevId,
    keeper: &Login,
    reasons: &mut Reasons,
) {
    for author in steer_authors(facts, keeper, Some(sha)) {
        reasons.refuse(
            Reason::SteerOnJudgedPr,
            format!(
                "a steer by {} is on the PR: the maintainer decides it, not a judged landing",
                who(author)
            ),
        );
    }
}

/// The author of each steer on the PR, pending reviews left out, and with `approved` the
/// keeper's approval steers of that sha left out too.
fn steer_authors<'a>(
    facts: &SteerFacts<'a>,
    keeper: &Login,
    approved: Option<&RevId>,
) -> Vec<&'a Login> {
    let mut authors: Vec<&Login> = Vec::new();
    authors.extend(
        facts
            .comments
            .iter()
            .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
            .filter(|item| !approved.is_some_and(|sha| is_approval(item, sha, keeper)))
            .map(|item| &item.author),
    );
    authors.extend(
        facts
            .inline
            .iter()
            .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
            .map(|item| &item.author),
    );
    authors.extend(
        facts
            .reviews
            .iter()
            .filter(|item| item.state != "PENDING")
            .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
            .map(|item| &item.author),
    );
    authors
}
