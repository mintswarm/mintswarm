//! The `availability.item_changed` event: an item's labels, assignees or open or closed state
//! changed, so the availability clients hold for it may be stale (design #634 §9, W6). [`event`]
//! builds it from an `issues` or `pull_request` delivery whose action is `labeled`,
//! `unlabeled`, `assigned`, `unassigned`, `closed` or `reopened`, naming the item in its subject
//! and nothing else. [`Ingest`](super::Ingest) appends it after each such delivery it stores or
//! finds a duplicate.
//!
//! It has no delivery key, and its actor is the plane.

use mintswarm_proto::watch::v1;

use super::Normalised;
use super::github::identifier;

/// The kind of an item's availability change event.
pub const AVAILABILITY_ITEM_CHANGED_KIND: &str = "availability.item_changed";

/// The actions of an `issues` or `pull_request` delivery that change an item's labels,
/// assignees or state.
const ACTIONS: &[&str] = &[
    "labeled",
    "unlabeled",
    "assigned",
    "unassigned",
    "closed",
    "reopened",
];

/// The `availability.item_changed` event of a delivery of `event` normalised as `normalised`:
/// the plane as its actor, the subject's repository, item kind and number, the summary
/// `availability.item_changed <owner/name>#<n>`, and the empty `ItemChanged` body. `None` for
/// any other event or action, and for a subject without a repository, an item kind or a number.
pub fn event(event: &str, normalised: &Normalised) -> Option<v1::WatchEvent> {
    if !matches!(event, "issues" | "pull_request") {
        return None;
    }
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &normalised.event.body else {
        return None;
    };
    if !ACTIONS.contains(&webhook.action.as_str()) {
        return None;
    }
    let subject = normalised.event.subject.as_ref()?;
    if subject.repository.is_empty()
        || subject.number == 0
        || subject.item_kind == i32::from(v1::ItemKind::None)
    {
        return None;
    }
    Some(v1::WatchEvent {
        kind: AVAILABILITY_ITEM_CHANGED_KIND.to_owned(),
        subject: Some(v1::Subject {
            repository: subject.repository.clone(),
            item_kind: subject.item_kind,
            number: subject.number,
            ..v1::Subject::default()
        }),
        actor: Some(v1::Actor {
            r#type: v1::ActorType::Plane.into(),
            class: v1::ActorClass::Plane.into(),
            ..v1::Actor::default()
        }),
        summary: format!(
            "{AVAILABILITY_ITEM_CHANGED_KIND} {}#{}",
            identifier(&subject.repository),
            subject.number
        ),
        body: Some(v1::watch_event::Body::ItemChanged(v1::ItemChanged {})),
        ..v1::WatchEvent::default()
    })
}
