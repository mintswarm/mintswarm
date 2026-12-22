//! The `plane.merge_refused` plane event: the keeper posted a merge refusal on a pull request
//! ([`Refusal`]), and [`event`] turns it into the watch event the session that holds the pull
//! request's job is told by.
//!
//! The event's delivery key is `plane.merge_refused:<owner/name>:<comment id>`, so the watch
//! log stores one event per posted refusal comment: a refusal the keeper skips as a repeat gives
//! no event, and one appended twice is a duplicate.
//!
//! [`appender`] makes the [`PlaneEvents`] the keeper's evaluation appends through, over a
//! [`WatchLog`]. It appends with no payload, retrying a [`StoreFailure::Retry`] or
//! [`StoreFailure::Unanswered`] error every [`APPEND_RETRY_INTERVAL`] for up to
//! [`APPEND_RETRY_FOR`], and an append that got no answer once more past that, as ingest does,
//! with no stop deadline. It does not move a head watch: each instance's
//! [`follow_head`](super::follow_head) picks up the append, a repeated one being a duplicate.
//!
//! [`StoreFailure::Retry`]: super::StoreFailure::Retry
//! [`StoreFailure::Unanswered`]: super::StoreFailure::Unanswered
//! [`APPEND_RETRY_FOR`]: super::APPEND_RETRY_FOR

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;

use mintswarm_domain::tracker::Login;
use mintswarm_proto::watch::v1;

use super::APPEND_RETRY_INTERVAL;
use super::github::{branch_form, identifier, sha40, untrusted};
use super::ingest::Retries;
use super::store::{AppendOutcome, WatchLog};
use crate::keeper::merge::Refusal;

/// The kind of a merge refusal's plane event.
pub const MERGE_REFUSED_KIND: &str = "plane.merge_refused";

/// A plane event and the delivery key the watch log stores it under.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaneEvent {
    /// The event.
    pub event: v1::WatchEvent,
    /// The delivery key, unique among stored events.
    pub delivery: String,
}

/// What appends a [`PlaneEvent`] to the watch log: the outcome, or the store's error as text
/// once its retries ran out.
pub type PlaneEvents = Arc<
    dyn Fn(PlaneEvent) -> Pin<Box<dyn Future<Output = Result<AppendOutcome, String>> + Send>>
        + Send
        + Sync,
>;

/// The `plane.merge_refused` event of `refusal` on `repository` (`owner/name`), posted by the
/// keeper `keeper`:
///
/// - the subject is the pull request, with its URL;
/// - the actor is the plane, `ACTOR_TYPE_PLANE` and `ACTOR_CLASS_PLANE`, with the keeper's login;
/// - the attributes are `head_sha`, when the head is 40 lower-case hex digits, `reasons`, the
///   reason names joined by `,`, and `issue`, the linked issue's number, when there is one;
/// - the summary is `plane.merge_refused <owner/name>#<pr> head <sha> by <keeper>`, built from
///   structured fields only;
/// - the body carries the same facts, with the head branch as untrusted text only when it passes
///   the branch form check, and the comment's id.
pub fn event(repository: &str, keeper: &Login, refusal: &Refusal) -> PlaneEvent {
    let head = sha40(&refusal.head.0).unwrap_or_default();
    let reasons: Vec<String> = refusal
        .reasons
        .iter()
        .map(|reason| format!("{reason:?}"))
        .collect();
    let issue = refusal.issue.as_ref().map_or(0, |issue| issue.0);
    let mut attributes = HashMap::from([("reasons".to_owned(), reasons.join(","))]);
    if !head.is_empty() {
        attributes.insert("head_sha".to_owned(), head.to_owned());
    }
    if issue != 0 {
        attributes.insert("issue".to_owned(), issue.to_string());
    }
    let mut summary = format!(
        "{MERGE_REFUSED_KIND} {}#{}",
        identifier(repository),
        refusal.pr.0
    );
    if !head.is_empty() {
        summary.push_str(" head ");
        summary.push_str(head);
    }
    summary.push_str(" by ");
    summary.push_str(identifier(&keeper.0));
    let body = v1::MergeRefused {
        head_sha: head.to_owned(),
        reasons,
        issue,
        head_branch: branch_form(&refusal.branch.0).map(untrusted),
        comment_id: refusal.comment,
    };
    let event = v1::WatchEvent {
        kind: MERGE_REFUSED_KIND.to_owned(),
        subject: Some(v1::Subject {
            repository: repository.to_owned(),
            item_kind: v1::ItemKind::PullRequest.into(),
            number: refusal.pr.0,
            url: refusal.url.clone(),
            ..v1::Subject::default()
        }),
        actor: Some(v1::Actor {
            login: keeper.0.clone(),
            r#type: v1::ActorType::Plane.into(),
            class: v1::ActorClass::Plane.into(),
            ..v1::Actor::default()
        }),
        attributes,
        summary,
        body: Some(v1::watch_event::Body::MergeRefused(body)),
        ..v1::WatchEvent::default()
    };
    PlaneEvent {
        event,
        delivery: format!("{MERGE_REFUSED_KIND}:{repository}:{}", refusal.comment),
    }
}

/// The [`PlaneEvents`] that append to `store`, as the module doc describes.
pub fn appender<S: WatchLog + 'static>(store: Arc<S>) -> PlaneEvents {
    Arc::new(move |event| {
        let store = Arc::clone(&store);
        Box::pin(async move { append(&*store, event).await })
    })
}

/// Appends `event` to `store` at the wall-clock now, retrying as the module doc describes.
async fn append<S: WatchLog>(store: &S, event: PlaneEvent) -> Result<AppendOutcome, String> {
    let mut retries = Retries::new();
    loop {
        let error = match store
            .append(
                event.event.clone(),
                Vec::new(),
                Some(event.delivery.clone()),
                SystemTime::now(),
            )
            .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(error) => error,
        };
        if !retries.again(S::failure(&error)) {
            return Err(error.to_string());
        }
        tokio::time::sleep(APPEND_RETRY_INTERVAL).await;
    }
}
