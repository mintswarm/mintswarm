//! From a normalised delivery to the issues it concerns, design §6.
//!
//! The reduction is pure: it reads only the event, never the tracker. A close or reopen of an
//! issue gives that issue, marked for fan-out, so its evaluation reads the issues it blocks.
//! A dependency change gives the blocked issue, with the blocker, its repository and the change
//! as its cause, so a blocker in another repository is named as one too. Only blocked issues in
//! the plane's own repository are kept.
//!
//! [`pick_up`] reduces the write that sets an issue to `queued`, which the rule then evaluates
//! with no step of the session's own; it reads the raw payload for a field's name and option,
//! which the normalised event does not carry.

use mintswarm_config::QUEUED;
use mintswarm_domain::field::{FieldSource, LabelPattern};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_proto::watch::v1;
use serde_json::Value;

use super::queue::Entry;
use super::rule::{BlockerChange, BlockerChangeKind};
use crate::watch::{Normalised, WEBHOOK_KIND};

/// The entries `event` gives in `repository` (`owner/name`, compared ASCII
/// case-insensitively), each with its issue; empty for any event that concerns no issue there.
///
/// - An `issues` event with `closed` or `reopened` on an issue gives that issue, marked for
///   fan-out, with a triggered cause that carries no blocker change.
/// - An `issue_dependencies` event with `blocked_by_added`, `blocked_by_removed`,
///   `blocking_added` or `blocking_removed` gives the blocked issue, with the blocking issue
///   added or removed as its cause, named with its own repository, which is `repository` when
///   the payload gives none.
pub fn reduce(event: &v1::WatchEvent, repository: &str) -> Vec<(IssueNumber, Entry)> {
    if event.kind != WEBHOOK_KIND {
        return Vec::new();
    }
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &event.body else {
        return Vec::new();
    };
    match webhook.event.as_str() {
        "issues" => issue_event(event, &webhook.action, repository),
        "issue_dependencies" => dependency_event(webhook, repository),
        _ => None,
    }
    .into_iter()
    .collect()
}

/// A close or reopen of an issue in `repository`.
fn issue_event(
    event: &v1::WatchEvent,
    action: &str,
    repository: &str,
) -> Option<(IssueNumber, Entry)> {
    if action != "closed" && action != "reopened" {
        return None;
    }
    let subject = event.subject.as_ref()?;
    if subject.item_kind() != v1::ItemKind::Issue
        || subject.number == 0
        || !subject.repository.eq_ignore_ascii_case(repository)
    {
        return None;
    }
    let mut entry = Entry::triggered(Vec::new());
    entry.fan_out = true;
    Some((IssueNumber(subject.number), entry))
}

/// A dependency added or removed on a blocked issue in `repository`.
fn dependency_event(webhook: &v1::GitHubWebhook, repository: &str) -> Option<(IssueNumber, Entry)> {
    let change = match webhook.action.as_str() {
        "blocked_by_added" | "blocking_added" => BlockerChangeKind::Added,
        "blocked_by_removed" | "blocking_removed" => BlockerChangeKind::Removed,
        _ => return None,
    };
    let dependency = webhook.dependency.as_ref()?;
    let blocked = dependency.blocked.as_ref()?;
    let blocking = dependency.blocking.as_ref()?;
    if blocked.number == 0
        || blocking.number == 0
        || !blocked.repository.eq_ignore_ascii_case(repository)
    {
        return None;
    }
    let blocker_repository = if blocking.repository.is_empty() {
        repository
    } else {
        &blocking.repository
    };
    let entry = Entry::triggered(vec![BlockerChange {
        blocker: IssueNumber(blocking.number),
        repository: blocker_repository.to_owned(),
        change,
    }]);
    Some((IssueNumber(blocked.number), entry))
}

/// The entry a pick-up gives: the issue set to `queued` in `repository` (`owner/name`, compared
/// ASCII case-insensitively), under the state source `source`, by anyone but `keeper`, with a
/// triggered cause that carries no blocker change; empty for any other delivery.
///
/// - In field mode, an `issues` `field_added` delivery whose payload's `issue_field.name` is
///   the field's name, compared ASCII case-insensitively, and whose
///   `issue_field_value.option.name` is `queued`.
/// - In labels mode, an `issues` `labeled` delivery of the `queued` label, compared ASCII
///   case-insensitively.
///
/// A delivery whose actor is `keeper`, compared ASCII case-insensitively, gives nothing: the
/// plane's own releases to `queued` need no evaluation more.
pub fn pick_up(
    delivery: &Normalised,
    repository: &str,
    source: &FieldSource,
    keeper: &Login,
) -> Vec<(IssueNumber, Entry)> {
    let event = &delivery.event;
    if event.kind != WEBHOOK_KIND {
        return Vec::new();
    }
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &event.body else {
        return Vec::new();
    };
    let Some(subject) = event.subject.as_ref() else {
        return Vec::new();
    };
    if webhook.event != "issues"
        || subject.item_kind() != v1::ItemKind::Issue
        || subject.number == 0
        || !subject.repository.eq_ignore_ascii_case(repository)
    {
        return Vec::new();
    }
    let by_keeper = event
        .actor
        .as_ref()
        .is_some_and(|actor| actor.login.eq_ignore_ascii_case(&keeper.0));
    if by_keeper {
        return Vec::new();
    }
    let queued = match (source, webhook.action.as_str()) {
        (FieldSource::Field { name }, "field_added") => {
            field_set_to_queued(&delivery.payload, name)
        }
        (FieldSource::Labels { label }, "labeled") => {
            let wanted = LabelPattern::new(label).map(|pattern| pattern.label(QUEUED));
            let given = webhook.detail.get("label").map(|text| text.text.as_str());
            wanted
                .zip(given)
                .is_some_and(|(wanted, given)| given.eq_ignore_ascii_case(&wanted))
        }
        _ => false,
    };
    if queued {
        vec![(IssueNumber(subject.number), Entry::triggered(Vec::new()))]
    } else {
        Vec::new()
    }
}

/// Whether the raw `payload` of a `field_added` delivery sets the field `name` to `queued`.
fn field_set_to_queued(payload: &[u8], name: &str) -> bool {
    let Ok(payload) = serde_json::from_slice::<Value>(payload) else {
        return false;
    };
    let field = payload.pointer("/issue_field/name").and_then(Value::as_str);
    let option = payload
        .pointer("/issue_field_value/option/name")
        .and_then(Value::as_str);
    field.is_some_and(|field| field.eq_ignore_ascii_case(name)) && option == Some(QUEUED)
}
