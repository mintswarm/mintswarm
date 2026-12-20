//! From a normalised delivery to the issues and pull requests approvals and the keeper
//! evaluate, design #548 §5.
//!
//! The reduction is pure: it reads only the event, never the tracker. Its entries go into the
//! number's one `evaluate` job, beside the state-sync causes
//! [`item_dag::trigger`](crate::item_dag::trigger) gives. An issue gets an approvals cause,
//! a pull request the PR cause; both share the repository's number space.
//!
//! The plane's own comments and reviews, a `SELF` sender's, plan nothing, with two exceptions:
//! a newly posted approval package plans its issue with [`ApprovalCause::Opened`], so the wait
//! opens on that delivery, and a dismissed review plans its pull request whoever sent it, since
//! the sender of a dismissal caused by a push is the pusher, often the bee. Other `SELF`
//! deliveries (labels, pushes, check suites, review threads) plan as any sender's do. The bee
//! resolves most review threads, and the keeper's evaluation writes to none, so a thread
//! delivery never follows from the evaluation it plans.
//!
//! A `labeled` delivery of the `plan approved` label also carries its [`Sender`] on the entry,
//! so the evaluation can judge who set the value by hand: the delivery's actor, and the time the
//! plane received it. An `unlabeled` delivery, or one without an actor or a time, carries none.

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1;
use mintswarm_rules::command;

use crate::keeper::checks::HOLD_LABEL;
use crate::state_sync::queue::Entry;
use crate::watch::WEBHOOK_KIND;

/// Why an issue's approvals are evaluated; the later cause is the stronger one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ApprovalCause {
    /// A delivery that may hold or change a decision: a comment, a close or reopen, or a
    /// `plan approved` label.
    Triggered,
    /// The plane posted a new approval package on the issue.
    Opened,
}

impl ApprovalCause {
    /// The cause as its line names it: `triggered` or `opened`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Triggered => "triggered",
            Self::Opened => "opened",
        }
    }
}

/// Who added the `plan approved` label, as a `labeled` delivery names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    /// The delivery's actor.
    pub login: Login,
    /// Whether the actor is anything but a person's account.
    pub is_bot: bool,
    /// When the plane received the delivery, in RFC 3339 to the whole second, as a comment's
    /// `created_at` is given: the receipt time, an upper bound on when the label was set.
    pub at: String,
}

/// The sender of `event`: its actor, a bot unless typed as a user, and its time with the
/// nanoseconds dropped; `None` without an actor, with an empty login or without a time.
fn sender(event: &v1::WatchEvent) -> Option<Sender> {
    let actor = event
        .actor
        .as_ref()
        .filter(|actor| !actor.login.is_empty())?;
    let at = event.at.as_ref()?;
    let at = Timestamp {
        seconds: at.seconds,
        nanos: 0,
    };
    Some(Sender {
        login: Login(actor.login.clone()),
        is_bot: actor.r#type() != v1::ActorType::User,
        at: at.to_string(),
    })
}

/// The entries `event` gives in `repository` (`owner/name`, compared ASCII
/// case-insensitively) for approvals and the keeper; empty for any event that concerns
/// neither there.
///
/// `plan_approved_label` is the label of the `plan approved` value in labels mode, and `None`
/// in field mode, where no label is a value.
///
/// - `issue_comment` `created` or `edited` gives its issue with [`ApprovalCause::Triggered`],
///   or its pull request with the PR cause.
/// - `issues` `closed` or `reopened` gives the issue; `labeled` or `unlabeled` gives it only
///   for `plan_approved_label`, compared ASCII case-insensitively. A `labeled` one carries its
///   [`Sender`] ([`Entry::labeled`]) when the event has an actor with a login and a time.
/// - `pull_request_review` `submitted` or `dismissed`, and every `pull_request_review_comment`,
///   give the pull request.
/// - every `pull_request_review_thread`, a thread resolved or reopened, gives the pull request,
///   whoever sent it and whatever its action is called.
/// - `pull_request` `opened`, `reopened`, `synchronize` and `ready_for_review`, `edited` only
///   with the `base_changed` detail (a retarget), and `labeled` or `unlabeled` with
///   [`HOLD_LABEL`], give the pull request, so the keeper evaluates it and its skipped poster
///   sees it.
/// - `check_suite` `completed` gives each pull request its `pull_requests` detail names.
///
/// A `SELF` comment, review or review comment gives nothing, with two exceptions: an
/// `issue_comment` `created` on an issue whose body is an approval package, current or not, gives
/// the issue with [`ApprovalCause::Opened`], and a `pull_request_review` `dismissed` gives its
/// pull request whoever sent it. Number 0 is never planned.
pub fn reduce(
    event: &v1::WatchEvent,
    repository: &str,
    plan_approved_label: Option<&str>,
) -> Vec<(IssueNumber, Entry)> {
    if event.kind != WEBHOOK_KIND {
        return Vec::new();
    }
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &event.body else {
        return Vec::new();
    };
    let Some(subject) = event
        .subject
        .as_ref()
        .filter(|subject| subject.repository.eq_ignore_ascii_case(repository))
    else {
        return Vec::new();
    };
    let own = event
        .actor
        .as_ref()
        .is_some_and(|actor| actor.class() == v1::ActorClass::Self_);
    let action = webhook.action.as_str();
    let kind = subject.item_kind();
    let number = (subject.number != 0).then_some(IssueNumber(subject.number));
    let issue = |entry: Entry| {
        number
            .clone()
            .filter(|_| kind == v1::ItemKind::Issue)
            .map(|number| (number, entry))
    };
    let pull = || {
        number
            .clone()
            .filter(|_| kind == v1::ItemKind::PullRequest)
            .map(|number| (number, Entry::pull()))
    };
    let detail = |key: &str| webhook.detail.get(key).map(|text| text.text.as_str());
    let found = match (webhook.event.as_str(), action) {
        ("issue_comment", "created" | "edited") => match kind {
            v1::ItemKind::Issue if own => {
                let package = webhook
                    .body
                    .as_ref()
                    .and_then(|body| command::package(&body.text));
                if action == "created" && package.is_some() {
                    issue(Entry::approvals(ApprovalCause::Opened))
                } else {
                    None
                }
            }
            v1::ItemKind::Issue => issue(Entry::approvals(ApprovalCause::Triggered)),
            _ if own => None,
            _ => pull(),
        },
        ("issues", "closed" | "reopened") => issue(Entry::approvals(ApprovalCause::Triggered)),
        ("issues", "labeled" | "unlabeled") => {
            let named = detail("label").zip(plan_approved_label);
            if named.is_some_and(|(label, wanted)| label.eq_ignore_ascii_case(wanted)) {
                let sender = sender(event).filter(|_| action == "labeled");
                issue(sender.map_or_else(
                    || Entry::approvals(ApprovalCause::Triggered),
                    Entry::labeled,
                ))
            } else {
                None
            }
        }
        ("pull_request_review", "dismissed") => pull(),
        ("pull_request_review", "submitted") | ("pull_request_review_comment", _) if !own => pull(),
        ("pull_request_review_thread", _) => pull(),
        ("pull_request", "opened" | "reopened" | "synchronize" | "ready_for_review") => pull(),
        ("pull_request", "edited") => {
            if detail("base_changed").is_some_and(|changed| changed == "true") {
                pull()
            } else {
                None
            }
        }
        ("pull_request", "labeled" | "unlabeled") => {
            if detail("label").is_some_and(|label| label.eq_ignore_ascii_case(HOLD_LABEL)) {
                pull()
            } else {
                None
            }
        }
        ("check_suite", "completed") => {
            return detail("pull_requests")
                .into_iter()
                .flat_map(|numbers| numbers.split(','))
                .filter_map(|number| number.parse::<u64>().ok())
                .filter(|number| *number != 0)
                .map(|number| (IssueNumber(number), Entry::pull()))
                .collect();
        }
        _ => None,
    };
    found.into_iter().collect()
}
