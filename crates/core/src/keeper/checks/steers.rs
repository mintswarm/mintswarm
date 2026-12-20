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
//! An approval steer naming the sha never withdraws the approval.
//!
//! A landing the keeper approves in the maintainer's place also holds the steers against those the
//! landing judge read ([`JudgedSteers`]): one that is new, edited, gone or withdraws the work
//! refuses it. Times are compared as the host's `YYYY-MM-DDTHH:MM:SSZ` strings, which order as the
//! times do.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{JudgedSteer, Ruling};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Comment, Login, Review, ReviewComment};
use mintswarm_github::STEER_MARKER;
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{self, Command, PackageKind, Reading};
use mintswarm_rules::render::decision::{self, Marker};

use super::{Reason, Reasons, deciding};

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
    for steer in steers_on_pr(facts, None, keeper) {
        reasons.refuse(
            Reason::SteerOnGlossaryPr,
            format!(
                "a steer by {} is on the PR: it is out of the glossary workflow and is proposed again",
                who(steer.author)
            ),
        );
    }
}

/// What a judged landing holds the live steers against, from the landing decision record.
#[derive(Clone, Copy, Debug)]
pub struct JudgedSteers<'a> {
    /// The steers the landing judge read, each bound to its text.
    pub steers: &'a [JudgedSteer],
    /// When the plan was approved, as the record has it: the steers on the issue count from then.
    pub approved_at: Option<&'a str>,
}

/// A live steer, wherever it was given.
struct Live<'a> {
    /// What it is, for a detail sentence.
    what: &'static str,
    author: &'a Login,
    body: &'a str,
    url: &'a str,
    /// A review's state.
    state: Option<&'a str>,
}

/// Checks the live steers of a PR the keeper approves in the maintainer's place against those the
/// landing judge read, recording one [`Reason::SteerOnJudgedPr`] per thing that is wrong:
///
/// - a steer on the PR, of any age, or on the issue, made or edited at or after the plan's
///   approval, that the record does not list or lists with another text: the judge did not read
///   it as it stands;
/// - a steer of the record that is there no more, or a review in another state than the judge
///   read, as once it is dismissed: its author or the maintainer took back what the judge relied
///   on;
/// - one of those that withdraws the work, whatever its verdict says: a `reject` command, a line
///   that starts with `reject` but is no full command, or the keeper's record of a rejection;
/// - a person whose deciding review still requests changes;
/// - a record without a readable time of the plan's approval.
///
/// A pending review is not counted. Two steers are the keeper's own and are left out: its approval
/// steers of `sha`, left by this or an earlier judged run, and on the issue its record of the
/// plan's approval at exactly that time. The record may list an approval steer that an earlier
/// judged run left, so one that is still on the PR is not gone.
pub(crate) fn check_judged(
    facts: &SteerFacts<'_>,
    issue_comments: &[Comment],
    judged: &JudgedSteers<'_>,
    sha: &RevId,
    keeper: &Login,
    reasons: &mut Reasons,
) {
    let mut live = steers_on_pr(facts, Some(sha), keeper);
    match judged
        .approved_at
        .filter(|at| parse_utc_seconds(at).is_some())
    {
        Some(approved_at) => {
            live.extend(steers_on_issue(issue_comments, approved_at, keeper));
            check_gone(facts, &live, judged.steers, sha, keeper, reasons);
        }
        None => reasons.refuse(
            Reason::SteerOnJudgedPr,
            "the landing record has no readable time of the plan's approval, so the steers on the \
             issue cannot be checked"
                .to_owned(),
        ),
    }
    for steer in live {
        let named = format!("{} by {} ({})", steer.what, who(steer.author), steer.url);
        let mut refuse = |why: &str| {
            reasons.refuse(Reason::SteerOnJudgedPr, format!("{named} {why}"));
        };
        match judged.steers.iter().find(|read| read.url == steer.url) {
            None => refuse("is not in the landing record: the landing judge did not read it"),
            Some(read) if read.sha256 != digest(steer.body.as_bytes()) => {
                refuse("was edited since the landing judge read it");
            }
            Some(read) if read.state.as_deref() != steer.state => refuse(&format!(
                "is now {}: the landing judge read it as {}",
                steer.state.unwrap_or("no review"),
                read.state.as_deref().unwrap_or("no review")
            )),
            Some(_) => {}
        }
        if rejects(steer.author, steer.body, keeper) {
            refuse("rejects the work: a person decides it, not a judged landing");
        }
    }
    for index in deciding(facts.reviews) {
        let review = &facts.reviews[index];
        if review.state == "CHANGES_REQUESTED"
            && is_steer(&review.author, review.author_is_bot, &review.body, keeper)
        {
            reasons.refuse(
                Reason::SteerOnJudgedPr,
                format!(
                    "the review by {} ({}) still requests changes",
                    who(&review.author),
                    review.url
                ),
            );
        }
    }
}

/// Refuses each of the `judged` steers that is none of `live`, the keeper's approval steers of
/// `sha` left out.
fn check_gone(
    facts: &SteerFacts<'_>,
    live: &[Live<'_>],
    judged: &[JudgedSteer],
    sha: &RevId,
    keeper: &Login,
    reasons: &mut Reasons,
) {
    let approval = |url: &str| {
        facts
            .comments
            .iter()
            .any(|item| item.url == url && is_approval(item, sha, keeper))
    };
    for read in judged {
        if !live.iter().any(|steer| steer.url == read.url) && !approval(&read.url) {
            reasons.refuse(
                Reason::SteerOnJudgedPr,
                format!(
                    "the steer by {} ({}) is no longer there: the landing judge relied on it",
                    who(&Login(read.author.clone())),
                    read.url
                ),
            );
        }
    }
}

/// Whether a steer's text withdraws the work: the `reject` command, a line that starts with the
/// word but is no full command, or `keeper`'s record of a rejection.
fn rejects(author: &Login, body: &str, keeper: &Login) -> bool {
    let command = match command::read(body) {
        Some(Reading::Command { command, .. } | Reading::Partial { command, .. }) => {
            command == Command::Reject
        }
        Some(Reading::Hint(_)) | None => false,
    };
    let record = same_login(author, keeper)
        && matches!(
            decision::read(body),
            Some(Marker::Decision {
                ruling: Ruling::Rejected,
                ..
            })
        );
    command || record
}

/// The steers of `comments`, an issue's, made or edited at or after `approved_at`, without the
/// keeper's unedited record of the plan's approval made at that time.
fn steers_on_issue<'a>(
    comments: &'a [Comment],
    approved_at: &str,
    keeper: &Login,
) -> Vec<Live<'a>> {
    let (created, updated) = (
        |item: &Comment| item.created_at.as_str() >= approved_at,
        |item: &Comment| item.updated_at.as_str() >= approved_at,
    );
    let approval = |item: &Comment| {
        same_login(&item.author, keeper)
            && item.created_at == approved_at
            && item.updated_at == approved_at
            && matches!(
                decision::read(&item.body),
                Some(Marker::Decision {
                    kind: PackageKind::Plan,
                    ruling: Ruling::Approved,
                    ..
                })
            )
    };
    comments
        .iter()
        .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
        .filter(|item| (created(item) || updated(item)) && !approval(item))
        .map(|item| Live {
            what: "a comment on the issue",
            author: &item.author,
            body: &item.body,
            url: &item.url,
            state: None,
        })
        .collect()
}

/// The steers on the PR, without pending reviews and, with `approved`, the keeper's approval steers
/// of that sha.
fn steers_on_pr<'a>(
    facts: &SteerFacts<'a>,
    approved: Option<&RevId>,
    keeper: &Login,
) -> Vec<Live<'a>> {
    let comments = facts
        .comments
        .iter()
        .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
        .filter(|item| !approved.is_some_and(|sha| is_approval(item, sha, keeper)))
        .map(|item| Live {
            what: "a comment",
            author: &item.author,
            body: &item.body,
            url: &item.url,
            state: None,
        });
    let inline = facts
        .inline
        .iter()
        .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
        .map(|item| Live {
            what: "an inline review comment",
            author: &item.author,
            body: &item.body,
            url: &item.url,
            state: None,
        });
    let reviews = facts
        .reviews
        .iter()
        .filter(|item| item.state != "PENDING")
        .filter(|item| is_steer(&item.author, item.author_is_bot, &item.body, keeper))
        .map(|item| Live {
            what: "a review",
            author: &item.author,
            body: &item.body,
            url: &item.url,
            state: Some(&item.state),
        });
    comments.chain(inline).chain(reviews).collect()
}
