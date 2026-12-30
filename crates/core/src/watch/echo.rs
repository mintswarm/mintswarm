//! What echo linking looks for in a delivery (design #634 §11.2, §11.3, R10): [`echo_query`]
//! reads, with no store, which rule matches a delivery to the user action record of the write it
//! echoes, and what that rule matches on.
//!
//! - **By object** ([`EchoRule::Object`]): an `issue_comment` `created`, which echoes a comment
//!   or one of the three approvals, by the comment's id, and a `pull_request_review`
//!   `submitted`, which echoes a review, by the review's id. The object id names one GitHub event,
//!   so a record still `started` may be matched too: for a comment only when the comment's
//!   `performed_via_github_app.id` is the sign-in App's id, and for a review only when the
//!   record's commit is the review's `commit_id`.
//! - **A comment edit** ([`EchoRule::Edit`]): an `issue_comment` `edited`, by the comment's
//!   target, `owner/name#N/comments/ID`, since every edit of one comment has the same id.
//! - **By tuple** ([`EchoRule::Tuple`]): an `issues` or `pull_request` `labeled` or `unlabeled`
//!   by the label's name, and an `issues` `field_added` or `field_removed` by the field's
//!   `<name>=<option>`, or `<name>=` for a removal.
//!
//! Every rule matches the item, the kinds and the sender's GitHub user id, `sender.id`. The
//! `performed_via_github_app` key plays no part in the object-id or tuple matches: GitHub's
//! review, label and field payloads carry none for the change they report. Only an
//! `issue_comment` `created` whose comment names the sign-in App can be flagged unmatched, since
//! only there does the key say who made the change the delivery reports.

use std::time::Duration;

use mintswarm_domain::ids::{ActionId, GitHubUserId};
use serde_json::Value;

/// How long after a write's request its echo may be received for a window rule to match it:
/// the tuple, the comment-edit and the still-`started` rules. A match by the object id of a
/// created comment, an approval or a review has no window.
pub const ECHO_WINDOW: Duration = Duration::from_secs(5 * 60);

/// What echo linking found for a delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EchoLink {
    /// The delivery echoes the write of this user action record.
    Matched(ActionId),
    /// The delivery was made via the sign-in App and no record matched it.
    Unmatched,
}

/// Which rule matches a delivery to its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EchoRule {
    /// By the GitHub object id: a created comment or a submitted review.
    Object {
        /// The comment's or review's id.
        object_id: String,
        /// Whether a record still `started`, with no object id, may be matched: a review, and a
        /// comment whose via key names the sign-in App.
        pending: bool,
        /// The review's `commit_id`, which a `started` record must hold as its value; `None` for
        /// a comment.
        commit: Option<String>,
    },
    /// A comment edit, by the comment's target within the window.
    Edit,
    /// By the value within the window: a label's name, or a field's `<name>=<option>`.
    Tuple {
        /// The value the record must hold.
        value: String,
    },
}

/// What echo linking looks for in one delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EchoQuery {
    /// The rule and its key.
    pub rule: EchoRule,
    /// The `ActionKind` value names of the writes the delivery can echo.
    pub kinds: &'static [&'static str],
    /// The record's target: `owner/name#N`, or `owner/name#N/comments/ID` for an edit.
    pub target: String,
    /// The sender's GitHub user id.
    pub github_user: GitHubUserId,
    /// Whether the comment's `performed_via_github_app.id` is the sign-in App's.
    pub via_sign_in: bool,
    /// Whether the delivery is flagged unmatched when no record matches it: a created comment
    /// via the sign-in App.
    pub flaggable: bool,
}

/// The kinds a created comment echoes, by their `ActionKind` value names.
const COMMENT_KINDS: &[&str] = &[
    "ACTION_KIND_COMMENT",
    "ACTION_KIND_APPROVE_DESIGN",
    "ACTION_KIND_APPROVE_PLAN",
    "ACTION_KIND_APPROVE_DECOMPOSITION",
];
/// The kinds an edited comment echoes.
const EDIT_KINDS: &[&str] = &["ACTION_KIND_EDIT_COMMENT"];
/// The kinds a submitted review echoes.
const REVIEW_KINDS: &[&str] = &["ACTION_KIND_REVIEW"];
/// The kinds an added label echoes: a label, or a field in labels mode.
const LABELED_KINDS: &[&str] = &["ACTION_KIND_ADD_LABEL", "ACTION_KIND_SET_FIELD"];
/// The kinds a removed label echoes.
const UNLABELED_KINDS: &[&str] = &["ACTION_KIND_REMOVE_LABEL"];
/// The kinds a field change echoes.
const FIELD_KINDS: &[&str] = &["ACTION_KIND_SET_FIELD"];

/// What echo linking looks for in a delivery of `event` with `payload`, given the sign-in App's
/// id `sign_in_app`, as the module docs set out; `None` for any other event or action, and for a
/// payload that lacks a key the rule needs.
pub fn echo_query(event: &str, payload: &Value, sign_in_app: u64) -> Option<EchoQuery> {
    let action = payload.get("action")?.as_str()?;
    let repository = payload.get("repository")?.get("full_name")?.as_str()?;
    let github_user = GitHubUserId(payload.get("sender")?.get("id")?.as_i64()?);
    let item = |key: &str| -> Option<String> {
        let number = payload.get(key)?.get("number")?.as_u64()?;
        Some(format!("{repository}#{number}"))
    };
    let query = |rule, kinds, target, via_sign_in, flaggable| EchoQuery {
        rule,
        kinds,
        target,
        github_user: github_user.clone(),
        via_sign_in,
        flaggable,
    };
    match (event, action) {
        ("issue_comment", "created" | "edited") => {
            let comment = payload.get("comment")?;
            let id = comment.get("id")?.as_u64()?;
            let via_sign_in = comment
                .get("performed_via_github_app")
                .and_then(|app| app.get("id"))
                .and_then(Value::as_u64)
                == Some(sign_in_app);
            let target = item("issue")?;
            if action == "created" {
                let rule = EchoRule::Object {
                    object_id: id.to_string(),
                    pending: via_sign_in,
                    commit: None,
                };
                Some(query(rule, COMMENT_KINDS, target, via_sign_in, via_sign_in))
            } else {
                let target = format!("{target}/comments/{id}");
                Some(query(
                    EchoRule::Edit,
                    EDIT_KINDS,
                    target,
                    via_sign_in,
                    false,
                ))
            }
        }
        ("pull_request_review", "submitted") => {
            let review = payload.get("review")?;
            let rule = EchoRule::Object {
                object_id: review.get("id")?.as_u64()?.to_string(),
                pending: true,
                commit: Some(review.get("commit_id")?.as_str()?.to_owned()),
            };
            Some(query(
                rule,
                REVIEW_KINDS,
                item("pull_request")?,
                false,
                false,
            ))
        }
        ("issues" | "pull_request", "labeled" | "unlabeled") => {
            let key = if event == "issues" {
                "issue"
            } else {
                "pull_request"
            };
            let value = payload.get("label")?.get("name")?.as_str()?.to_owned();
            let kinds = if action == "labeled" {
                LABELED_KINDS
            } else {
                UNLABELED_KINDS
            };
            Some(query(
                EchoRule::Tuple { value },
                kinds,
                item(key)?,
                false,
                false,
            ))
        }
        ("issues", "field_added" | "field_removed") => {
            let name = payload.get("issue_field")?.get("name")?.as_str()?;
            let value = if action == "field_added" {
                let option = payload
                    .get("issue_field_value")?
                    .get("option")?
                    .get("name")?
                    .as_str()?;
                format!("{name}={option}")
            } else {
                format!("{name}=")
            };
            Some(query(
                EchoRule::Tuple { value },
                FIELD_KINDS,
                item("issue")?,
                false,
                false,
            ))
        }
        _ => None,
    }
}
